//! CD-Text (Red Book annex J, as `IOCTL_CDROM_READ_TOC_EX` format 5 returns
//! it): a 4-byte header, then 18-byte packs — pack type, track number,
//! sequence number, block/character position, 12 text bytes and a CRC-16.
//!
//! Each pack type (title, performer, songwriter, …) is a run of
//! NUL-terminated strings, the album's first (track 0) and then one per
//! track; a lone TAB repeats the previous string. Only block 0 (the first
//! language) is read. The character set comes from the size information pack
//! (`0x8F`): ISO-8859-1, ASCII or MS-JIS (double-byte, through code page 932).
//! Packs whose CRC does not match are skipped; a CRC of zero (drives that do
//! not pass it on) is accepted.

use std::collections::BTreeMap;

const PACK: usize = 18;

const TITLE: u8 = 0x80;
const PERFORMER: u8 = 0x81;
const SONGWRITER: u8 = 0x82;
const COMPOSER: u8 = 0x83;
const ARRANGER: u8 = 0x84;
const MESSAGE: u8 = 0x85;
const GENRE: u8 = 0x87;
const CODE: u8 = 0x8E;
const SIZE_INFO: u8 = 0x8F;

/// The texts of the album (track 0) or of one track.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextItem {
    pub title: String,
    pub performer: String,
    pub songwriter: String,
    pub composer: String,
    pub arranger: String,
    pub message: String,
    /// UPC/EAN for the album, ISRC for a track.
    pub code: String,
}

impl TextItem {
    fn slot(&mut self, kind: u8) -> Option<&mut String> {
        Some(match kind {
            TITLE => &mut self.title,
            PERFORMER => &mut self.performer,
            SONGWRITER => &mut self.songwriter,
            COMPOSER => &mut self.composer,
            ARRANGER => &mut self.arranger,
            MESSAGE => &mut self.message,
            CODE => &mut self.code,
            _ => return None,
        })
    }
}

/// A disc's CD-Text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CdText {
    /// Track 0.
    pub album: TextItem,
    /// By track number.
    pub tracks: BTreeMap<u8, TextItem>,
    /// The genre pack's text (after its 2-byte genre code), if any.
    pub genre: String,
    /// Packs dropped for a CRC mismatch.
    pub bad_packs: usize,
}

impl CdText {
    pub fn is_empty(&self) -> bool {
        self.album == TextItem::default()
            && self.tracks.values().all(|t| *t == TextItem::default())
            && self.genre.is_empty()
    }

    pub fn track(&self, number: u8) -> Option<&TextItem> {
        self.tracks.get(&number)
    }
}

/// Character sets of the size information pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charset {
    Latin1,
    Ascii,
    MsJis,
}

/// CRC-16/CCITT (polynomial 0x1021, initial 0) of a pack's first 16 bytes,
/// inverted, as CD-Text stores it (big-endian in bytes 16–17).
pub fn pack_crc(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    !crc
}

fn crc_ok(pack: &[u8]) -> bool {
    let stored = u16::from_be_bytes([pack[16], pack[17]]);
    stored == 0 || stored == pack_crc(&pack[..16])
}

/// Parses the buffer of `READ_TOC_EX` format 5 (header included).
pub fn parse(buf: &[u8]) -> CdText {
    if buf.len() < 4 {
        return CdText::default();
    }
    let length = usize::from(u16::from_be_bytes([buf[0], buf[1]]));
    let end = (length + 2).min(buf.len());
    parse_packs(buf.get(4..end).unwrap_or_default())
}

/// Parses the 18-byte packs of block 0.
pub fn parse_packs(data: &[u8]) -> CdText {
    let mut out = CdText::default();
    let mut packs: Vec<&[u8]> = Vec::new();
    for p in data.chunks_exact(PACK) {
        if !crc_ok(p) {
            out.bad_packs += 1;
            continue;
        }
        let block = (p[3] >> 4) & 0x07;
        if block == 0 {
            packs.push(p);
        }
    }
    packs.sort_by_key(|p| p[2]);
    let charset = packs
        .iter()
        .find(|p| p[0] == SIZE_INFO)
        .map_or(Charset::Latin1, |p| match p[4] {
            0x01 => Charset::Ascii,
            0x80 => Charset::MsJis,
            _ => Charset::Latin1,
        });
    for kind in [
        TITLE, PERFORMER, SONGWRITER, COMPOSER, ARRANGER, MESSAGE, GENRE, CODE,
    ] {
        let of_kind: Vec<&&[u8]> = packs.iter().filter(|p| p[0] == kind).collect();
        let Some(first) = of_kind.first() else {
            continue;
        };
        let double = first[3] & 0x80 != 0;
        let mut text: Vec<u8> = Vec::new();
        for p in &of_kind {
            text.extend_from_slice(&p[4..16]);
        }
        if kind == GENRE {
            // Two bytes of genre code, then the text.
            let words = split(text.get(2..).unwrap_or_default(), double);
            if let Some(w) = words.first() {
                out.genre = decode(w, charset, double);
            }
            continue;
        }
        let start = first[1] & 0x7F;
        let mut previous = String::new();
        for (i, w) in split(&text, double).into_iter().enumerate() {
            let Some(track) = u8::try_from(usize::from(start) + i)
                .ok()
                .filter(|&n| n <= 99)
            else {
                break;
            };
            let is_tab = if double { w == [9, 9] } else { w == [9] };
            let value = if is_tab {
                previous.clone()
            } else {
                // Codes (ISRC, UPC) are always ASCII.
                let set = if kind == CODE {
                    Charset::Ascii
                } else {
                    charset
                };
                decode(w, set, double && kind != CODE)
            };
            previous = value.clone();
            let item = if track == 0 {
                &mut out.album
            } else {
                out.tracks.entry(track).or_default()
            };
            if let Some(slot) = item.slot(kind) {
                *slot = value.trim().to_string();
            }
        }
    }
    out
}

/// The NUL-terminated strings of `text` (a trailing unterminated piece, cut
/// at the pack end, is dropped).
fn split(text: &[u8], double: bool) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    if double {
        let mut i = 0;
        while i + 1 < text.len() {
            if text[i] == 0 && text[i + 1] == 0 {
                out.push(&text[start..i]);
                start = i + 2;
            }
            i += 2;
        }
    } else {
        for (i, &b) in text.iter().enumerate() {
            if b == 0 {
                out.push(&text[start..i]);
                start = i + 1;
            }
        }
    }
    out
}

fn decode(bytes: &[u8], charset: Charset, double: bool) -> String {
    match charset {
        Charset::MsJis if double => crate::sys::text::decode_code_page(bytes, 932),
        Charset::Ascii => bytes
            .iter()
            .map(|&b| if b < 0x80 { char::from(b) } else { '?' })
            .collect(),
        // ISO-8859-1 maps byte for byte onto U+0000–U+00FF.
        _ => bytes.iter().map(|&b| char::from(b)).collect(),
    }
}

/// Packs for `items` (index 0 = album) of one pack type, with CRCs: the
/// encoder the tests and the mock drive use.
pub fn build_packs(kind: u8, items: &[&[u8]], seq: &mut u8) -> Vec<u8> {
    let mut stream = Vec::new();
    let mut owners = Vec::new();
    for (track, item) in items.iter().enumerate() {
        for &b in item.iter().chain(std::iter::once(&0u8)) {
            stream.push(b);
            owners.push(u8::try_from(track).unwrap_or(0));
        }
    }
    let mut out = Vec::new();
    for (chunk_no, chunk) in stream.chunks(12).enumerate() {
        let at = chunk_no * 12;
        let track = owners[at];
        // Characters of this track already given in earlier packs (max 15).
        let pos = owners[..at]
            .iter()
            .rev()
            .take_while(|&&o| o == track)
            .count();
        let mut pack = vec![kind, track, *seq, u8::try_from(pos.min(15)).unwrap_or(15)];
        let mut text = chunk.to_vec();
        text.resize(12, 0);
        pack.extend_from_slice(&text);
        let crc = pack_crc(&pack);
        pack.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&pack);
        *seq = seq.wrapping_add(1);
    }
    out
}

/// A size information pack declaring `charset` (first of the three).
pub fn size_info_pack(charset: u8, first: u8, last: u8, seq: &mut u8) -> Vec<u8> {
    let mut pack = vec![SIZE_INFO, 0, *seq, 0, charset, first, last, 0];
    pack.resize(16, 0);
    let crc = pack_crc(&pack);
    pack.extend_from_slice(&crc.to_be_bytes());
    *seq = seq.wrapping_add(1);
    pack
}

/// The whole `READ_TOC_EX` format 5 buffer around `packs`.
pub fn with_header(packs: &[u8]) -> Vec<u8> {
    let length = u16::try_from(packs.len() + 2).unwrap_or(u16::MAX);
    let mut out = length.to_be_bytes().to_vec();
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(packs);
    out
}

/// Pack type codes for [`build_packs`].
pub mod kinds {
    pub const TITLE: u8 = super::TITLE;
    pub const PERFORMER: u8 = super::PERFORMER;
    pub const COMPOSER: u8 = super::COMPOSER;
    pub const GENRE: u8 = super::GENRE;
    pub const CODE: u8 = super::CODE;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut seq = 0;
        let mut packs = build_packs(
            TITLE,
            &[
                b"Low Tide Radio",
                b"Harbour Lights",
                b"Undertow (Long Version)",
            ],
            &mut seq,
        );
        packs.extend(build_packs(
            PERFORMER,
            &[b"Northern Static", b"Northern Static", b"\t"],
            &mut seq,
        ));
        packs.extend(size_info_pack(0x00, 1, 2, &mut seq));
        with_header(&packs)
    }

    #[test]
    fn titles_and_performers_are_read() {
        let text = parse(&sample());
        assert_eq!(text.album.title, "Low Tide Radio");
        assert_eq!(text.album.performer, "Northern Static");
        assert_eq!(text.track(1).unwrap().title, "Harbour Lights");
        assert_eq!(text.track(2).unwrap().title, "Undertow (Long Version)");
        // TAB: the same as the previous track.
        assert_eq!(text.track(2).unwrap().performer, "Northern Static");
        assert_eq!(text.bad_packs, 0);
        assert!(!text.is_empty());
    }

    #[test]
    fn crc_matches_the_known_check_value() {
        // CRC-16/XMODEM check value of "123456789" is 0x31C3; CD-Text inverts it.
        assert_eq!(pack_crc(b"123456789"), !0x31C3);
    }

    #[test]
    fn packs_with_a_bad_crc_are_skipped() {
        let mut raw = sample();
        // Corrupt a text byte of the first title pack.
        raw[4 + 5] ^= 0x20;
        let text = parse(&raw);
        assert_eq!(text.bad_packs, 1);
        assert_ne!(text.album.title, "Low Tide Radio");
        // A zeroed CRC is taken as "not given".
        let mut raw = sample();
        raw[4 + 16] = 0;
        raw[4 + 17] = 0;
        assert_eq!(parse(&raw).album.title, "Low Tide Radio");
    }

    #[test]
    fn latin1_and_ascii_charsets() {
        let mut seq = 0;
        let mut packs = build_packs(TITLE, &[b"Caf\xe9", b"Na\xefve"], &mut seq);
        packs.extend(size_info_pack(0x00, 1, 1, &mut seq));
        let text = parse(&with_header(&packs));
        assert_eq!(text.album.title, "Café");
        assert_eq!(text.track(1).unwrap().title, "Naïve");
        let mut seq = 0;
        let mut packs = build_packs(TITLE, &[b"Caf\xe9"], &mut seq);
        packs.extend(size_info_pack(0x01, 1, 1, &mut seq));
        assert_eq!(parse(&with_header(&packs)).album.title, "Caf?");
    }

    #[test]
    fn ms_jis_double_byte_text() {
        // "音楽" in Shift-JIS, double-byte packs (bit 7 of byte 3).
        let mut seq = 0;
        let mut pack = vec![TITLE, 0, seq, 0x80];
        pack.extend_from_slice(&[0x89, 0xB9, 0x8A, 0x79, 0, 0, 0x82, 0x60, 0, 0, 0, 0]);
        let crc = pack_crc(&pack);
        pack.extend_from_slice(&crc.to_be_bytes());
        seq += 1;
        pack.extend(size_info_pack(0x80, 1, 1, &mut seq));
        let text = parse(&with_header(&pack));
        assert_eq!(text.album.title, "音楽");
        assert_eq!(text.track(1).unwrap().title, "Ａ");
    }

    #[test]
    fn other_blocks_and_genre() {
        let mut seq = 0;
        let mut packs = build_packs(TITLE, &[b"Album"], &mut seq);
        // The same pack in block 1 (a second language) is ignored.
        let mut other = build_packs(TITLE, &[b"Alb\xfcm"], &mut seq);
        other[3] |= 0x10;
        let crc = pack_crc(&other[..16]);
        other[16..18].copy_from_slice(&crc.to_be_bytes());
        packs.extend(other);
        packs.extend(build_packs(GENRE, &[b"\x00\x05Jazz"], &mut seq));
        let text = parse(&with_header(&packs));
        assert_eq!(text.album.title, "Album");
        assert_eq!(text.genre, "Jazz");
        assert!(parse(&[]).is_empty());
    }
}
