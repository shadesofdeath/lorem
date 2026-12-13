//! Ogg page writer (RFC 3533): lacing, granule positions, CRC.
//!
//! [`OggWriter`] packs the packets of one logical stream into pages. Every packet is laced
//! into 255-byte segments ended by one shorter segment (possibly empty); a packet that does
//! not fit on a page continues on the next one (flag 0x01). The first page carries the
//! beginning-of-stream flag (0x02), the last one, written by [`OggWriter::finish`], the
//! end-of-stream flag (0x04). A page's granule position is that of the last packet
//! completed on it, −1 when none ends there.
//!
//! A page is closed once it holds [`PAGE_TARGET`] bytes, its packets span
//! [`OggWriter::set_max_span`] granule units or its segment table is full, but it is only
//! written when the next packet arrives: the final page therefore always has packets to
//! carry the end-of-stream flag and the stream's last granule position (which an Ogg Opus
//! file uses to trim its end). A packet that would overflow the segment table starts on a
//! fresh page unless it is too long for any single page.

use std::io::{self, Write};

/// Page body size (bytes) after which a page is closed.
pub const PAGE_TARGET: usize = 4096;

/// Granule position of a page on which no packet ends.
const NO_GRANULE: u64 = u64::MAX;

const FLAG_CONTINUED: u8 = 0x01;
const FLAG_BOS: u8 = 0x02;
const FLAG_EOS: u8 = 0x04;

/// CRC lookup table: polynomial 0x04C11DB7, most significant bit first.
const CRC_TABLE: [u32; 256] = crc_table();

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// The Ogg CRC-32 of `data` (polynomial 0x04C11DB7, initial value 0, not reflected, no
/// final XOR), computed over a whole page whose checksum field is zero.
pub fn crc32(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |crc, &b| {
        (crc << 8) ^ CRC_TABLE[usize::from((crc >> 24) as u8 ^ b)]
    })
}

/// A stream serial number derived from `seed` (FNV-1a): "random" across different
/// outputs, yet the same seed always gives the same number, so encoding the same input to
/// the same path produces an identical file.
pub fn stream_serial(seed: &[u8]) -> u32 {
    let h = crate::util::text::fnv1a32(seed);
    // One extra mixing round so that seeds differing only in their last byte still differ
    // in the high bits.
    (h ^ (h >> 16)).wrapping_mul(0x7FEB_352D) ^ 0x4C4F_5245
}

/// Writes the pages of one logical Ogg stream to `W`.
pub struct OggWriter<W: Write> {
    out: W,
    serial: u32,
    sequence: u32,
    /// Segment table and body of the page being assembled.
    lacing: Vec<u8>,
    body: Vec<u8>,
    /// Granule position of the last packet completed on the current page.
    granule: Option<u64>,
    /// The current page begins with the rest of a packet from the previous page.
    continued: bool,
    /// Granule position of the last written page that completed a packet.
    last_granule: u64,
    /// The current page is complete: it is written before the next packet is added.
    closed: bool,
    max_span: u64,
    /// Assembled page (header, segment table, body) being written.
    page: Vec<u8>,
}

impl<W: Write> OggWriter<W> {
    /// Starts a logical stream with serial number `serial`; the first page written gets
    /// the beginning-of-stream flag.
    pub fn new(out: W, serial: u32) -> OggWriter<W> {
        OggWriter {
            out,
            serial,
            sequence: 0,
            lacing: Vec::with_capacity(255),
            body: Vec::with_capacity(PAGE_TARGET + 1024),
            granule: None,
            continued: false,
            last_granule: 0,
            closed: false,
            max_span: u64::MAX,
            page: Vec::with_capacity(PAGE_TARGET + 1024 + 27 + 255),
        }
    }

    /// Also closes a page once its packets span `granules` granule units since the
    /// previous page (48 000 = one second of Opus), which bounds the seek granularity of
    /// low-bitrate streams.
    pub fn set_max_span(&mut self, granules: u64) {
        self.max_span = granules.max(1);
    }

    /// The stream's serial number.
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// Pages written so far.
    pub fn pages(&self) -> u32 {
        self.sequence
    }

    /// Appends a packet whose last sample has granule position `granule` (positions must
    /// not decrease from packet to packet).
    pub fn write_packet(&mut self, packet: &[u8], granule: u64) -> io::Result<()> {
        if self.closed {
            self.write_page(false)?;
        }
        let need = packet.len() / 255 + 1;
        if !self.lacing.is_empty() && self.lacing.len() + need > 255 && need <= 255 {
            // Start the packet on a fresh page rather than splitting it.
            self.write_page(false)?;
        }
        let mut rest = packet;
        while rest.len() / 255 + 1 > 255 - self.lacing.len() {
            // The rest does not fit: fill this page with full segments, continue on the next.
            let free = 255 - self.lacing.len();
            let (head, tail) = rest.split_at(free * 255);
            self.lacing.resize(255, 255);
            self.body.extend_from_slice(head);
            rest = tail;
            self.write_page(false)?;
            self.continued = true;
        }
        self.lacing
            .extend(std::iter::repeat_n(255u8, rest.len() / 255));
        self.lacing.push((rest.len() % 255) as u8);
        self.body.extend_from_slice(rest);
        self.granule = Some(granule);
        if self.body.len() >= PAGE_TARGET
            || self.lacing.len() == 255
            || granule.saturating_sub(self.last_granule) >= self.max_span
        {
            self.closed = true;
        }
        Ok(())
    }

    /// Writes the current page now, if it holds anything (e.g. after header packets that
    /// must end their page).
    pub fn flush_page(&mut self) -> io::Result<()> {
        if self.lacing.is_empty() {
            return Ok(());
        }
        self.write_page(false)
    }

    /// Writes the last page with the end-of-stream flag, flushes and returns the output.
    pub fn finish(mut self) -> io::Result<W> {
        if self.lacing.is_empty() && self.granule.is_none() && self.sequence > 0 {
            // Everything was flushed already: an empty end-of-stream page that repeats the
            // last granule position.
            self.granule = Some(self.last_granule);
        }
        self.write_page(true)?;
        self.out.flush()?;
        Ok(self.out)
    }

    fn write_page(&mut self, eos: bool) -> io::Result<()> {
        let mut flags = 0u8;
        if self.continued {
            flags |= FLAG_CONTINUED;
        }
        if self.sequence == 0 {
            flags |= FLAG_BOS;
        }
        if eos {
            flags |= FLAG_EOS;
        }
        let granule = self.granule.unwrap_or(NO_GRANULE);
        let page = &mut self.page;
        page.clear();
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend_from_slice(&granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(self.lacing.len() as u8);
        page.extend_from_slice(&self.lacing);
        page.extend_from_slice(&self.body);
        let crc = crc32(page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        self.out.write_all(page)?;
        self.sequence = self.sequence.wrapping_add(1);
        if let Some(g) = self.granule {
            self.last_granule = g;
        }
        self.lacing.clear();
        self.body.clear();
        self.granule = None;
        self.continued = false;
        self.closed = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One parsed page.
    #[derive(Debug)]
    struct Page {
        flags: u8,
        granule: u64,
        serial: u32,
        sequence: u32,
        lacing: Vec<u8>,
        body: Vec<u8>,
    }

    /// Splits a stream into pages, checking the capture pattern, version and CRC.
    fn parse(mut data: &[u8]) -> Vec<Page> {
        let mut pages = Vec::new();
        while !data.is_empty() {
            assert!(data.len() >= 27, "truncated page header");
            assert_eq!(&data[..4], b"OggS");
            assert_eq!(data[4], 0, "version");
            let segments = usize::from(data[26]);
            let lacing = data[27..27 + segments].to_vec();
            let body_len: usize = lacing.iter().map(|&l| usize::from(l)).sum();
            let len = 27 + segments + body_len;
            let mut copy = data[..len].to_vec();
            let stored = u32::from_le_bytes([copy[22], copy[23], copy[24], copy[25]]);
            copy[22..26].fill(0);
            assert_eq!(crc32(&copy), stored, "page CRC");
            pages.push(Page {
                flags: data[5],
                granule: u64::from_le_bytes(data[6..14].try_into().unwrap()),
                serial: u32::from_le_bytes(data[14..18].try_into().unwrap()),
                sequence: u32::from_le_bytes(data[18..22].try_into().unwrap()),
                lacing,
                body: data[27 + segments..len].to_vec(),
            });
            data = &data[len..];
        }
        pages
    }

    /// Reassembles packets, with the granule position of the page each one ends on.
    fn packets(pages: &[Page]) -> Vec<(Vec<u8>, u64)> {
        let mut out = Vec::new();
        let mut current: Option<Vec<u8>> = None;
        for p in pages {
            assert_eq!(
                p.flags & FLAG_CONTINUED != 0,
                current.is_some(),
                "flag 0x01"
            );
            let mut pos = 0;
            let mut ended = false;
            for &l in &p.lacing {
                let part = &p.body[pos..pos + usize::from(l)];
                pos += usize::from(l);
                current.get_or_insert_with(Vec::new).extend_from_slice(part);
                if l < 255 {
                    out.push((current.take().unwrap(), p.granule));
                    ended = true;
                }
            }
            if !ended {
                assert_eq!(p.granule, NO_GRANULE, "page without a packet end");
            }
        }
        assert!(current.is_none(), "unterminated packet");
        out
    }

    fn packet(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31) ^ seed)
            .collect()
    }

    #[test]
    fn crc_matches_known_values() {
        assert_eq!(crc32(b""), 0);
        // The Ogg CRC (CRC-32/MPEG-2 without the initial all-ones value and final XOR).
        assert_eq!(crc32(b"123456789"), 0x89A1_897F);
        let mut page = Vec::new();
        let mut w = OggWriter::new(&mut page, 7);
        w.write_packet(b"hello", 0).unwrap();
        w.finish().unwrap();
        assert_eq!(parse(&page).len(), 1);
    }

    #[test]
    fn packets_round_trip_with_lacing_and_flags() {
        let lens = [
            0usize, 1, 254, 255, 256, 510, 1000, 65_024, 65_025, 65_026, 200_000, 3, 0, 255,
        ];
        let input: Vec<(Vec<u8>, u64)> = lens
            .iter()
            .enumerate()
            .map(|(i, &n)| (packet(n, i as u8), (i as u64 + 1) * 100))
            .collect();
        let mut out = Vec::new();
        let mut w = OggWriter::new(&mut out, 0xDEAD_BEEF);
        for (p, g) in &input {
            w.write_packet(p, *g).unwrap();
        }
        let pages_before_finish = w.pages();
        w.finish().unwrap();
        let pages = parse(&out);
        assert_eq!(pages.len() as u32, pages_before_finish + 1);
        for (i, p) in pages.iter().enumerate() {
            assert_eq!(p.serial, 0xDEAD_BEEF);
            assert_eq!(p.sequence, i as u32);
            assert_eq!(p.flags & FLAG_BOS != 0, i == 0, "BOS on page {i}");
            assert_eq!(
                p.flags & FLAG_EOS != 0,
                i + 1 == pages.len(),
                "EOS on page {i}"
            );
            assert!(p.lacing.len() <= 255);
        }
        let got = packets(&pages);
        assert_eq!(got.len(), input.len());
        for ((a, ga), (b, gb)) in got.iter().zip(&input) {
            assert_eq!(a.len(), b.len());
            assert!(a == b, "packet content");
            // A packet's page carries the granule of the last packet ending there.
            assert!(ga >= gb, "granule {ga} < {gb}");
        }
        // The final page ends with the last packet and carries its granule position.
        assert_eq!(pages.last().unwrap().granule, input.last().unwrap().1);
        // The 200 000-byte packet spans pages, some of which complete no packet.
        assert!(pages.iter().any(|p| p.granule == NO_GRANULE));
        assert!(pages.iter().any(|p| p.flags & FLAG_CONTINUED != 0));
    }

    #[test]
    fn pages_close_at_the_size_target_and_span() {
        let mut out = Vec::new();
        let mut w = OggWriter::new(&mut out, 1);
        for i in 0..100u64 {
            w.write_packet(&packet(300, i as u8), (i + 1) * 960)
                .unwrap();
        }
        w.finish().unwrap();
        let pages = parse(&out);
        // 300-byte packets: pages close after 14 packets (4200 bytes).
        assert_eq!(pages.len(), 100usize.div_ceil(14));
        for p in &pages[..pages.len() - 1] {
            assert!(p.body.len() >= PAGE_TARGET && p.body.len() < PAGE_TARGET + 300);
            assert_eq!(p.flags & FLAG_CONTINUED, 0, "packets are not split");
        }
        // Granule positions increase page by page.
        assert!(pages.windows(2).all(|w| w[0].granule < w[1].granule));

        let mut out = Vec::new();
        let mut w = OggWriter::new(&mut out, 1);
        w.set_max_span(48_000);
        for i in 0..200u64 {
            w.write_packet(&packet(10, 0), (i + 1) * 960).unwrap();
        }
        w.finish().unwrap();
        let pages = parse(&out);
        // 50 packets of 960 = one second per page.
        assert_eq!(pages.len(), 4);
        assert_eq!(pages[0].granule, 48_000);
        assert_eq!(pages[3].granule, 192_000);
    }

    #[test]
    fn segment_table_limit_starts_packets_on_fresh_pages() {
        let mut out = Vec::new();
        let mut w = OggWriter::new(&mut out, 1);
        // 254 one-segment packets, then one that needs two segments: it moves on.
        for i in 0..254u64 {
            w.write_packet(&[1, 2, 3], i).unwrap();
        }
        w.write_packet(&packet(300, 9), 254).unwrap();
        w.finish().unwrap();
        let pages = parse(&out);
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].lacing.len(), 254);
        assert_eq!(pages[0].granule, 253);
        assert_eq!(pages[1].flags, FLAG_EOS);
        assert_eq!(packets(&pages).len(), 255);
    }

    #[test]
    fn header_pages_and_empty_end() {
        let mut out = Vec::new();
        let mut w = OggWriter::new(&mut out, 5);
        w.write_packet(b"head", 0).unwrap();
        w.flush_page().unwrap();
        w.write_packet(b"tags", 0).unwrap();
        w.flush_page().unwrap();
        w.flush_page().unwrap(); // nothing pending: no page
        w.write_packet(b"audio", 960).unwrap();
        w.flush_page().unwrap();
        w.finish().unwrap();
        let pages = parse(&out);
        assert_eq!(pages.len(), 4);
        assert_eq!(pages[0].flags, FLAG_BOS);
        assert_eq!((pages[1].flags, pages[1].granule), (0, 0));
        assert_eq!(pages[2].granule, 960);
        // Flushed before finishing: an empty end-of-stream page repeats the granule.
        assert_eq!((pages[3].flags, pages[3].granule), (FLAG_EOS, 960));
        assert!(pages[3].lacing.is_empty());
    }

    #[test]
    fn serials_are_deterministic() {
        assert_eq!(stream_serial(b"a.opus"), stream_serial(b"a.opus"));
        assert_ne!(stream_serial(b"a.opus"), stream_serial(b"b.opus"));
        assert_ne!(stream_serial(b"x1") >> 16, stream_serial(b"x2") >> 16);
    }
}
