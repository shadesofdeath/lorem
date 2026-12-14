//! A minimal ZIP archive writer and reader (Faz 37 backups): stored entries
//! only (method 0, no compression), CRC-32 checked, UTF-8 names, no ZIP64
//! (an entry and the archive stay below 4 GiB). Enough for Lorem's own
//! `.lorembackup` files, which any ZIP tool can also open.
//!
//! Layout (APPNOTE 4.3): for each entry a local header, then its bytes; then
//! the central directory and its end record. The writer streams an entry and
//! patches the local header's CRC and sizes afterwards, so it needs `Seek`;
//! the reader trusts the central directory, cross-checks every local header
//! and verifies each entry's CRC-32 while copying it out.

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const END_SIG: u32 = 0x0605_4b50;
const LOCAL_LEN: u64 = 30;
const CENTRAL_LEN: usize = 46;
const END_LEN: usize = 22;
/// Version 2.0: what stored entries need.
const VERSION: u16 = 20;
/// General purpose flag bit 11: the name is UTF-8.
const UTF8: u16 = 0x0800;
/// Bit 0: encrypted; bit 3: sizes in a data descriptor (not written here).
const ENCRYPTED: u16 = 0x0001;
/// Longest entry name kept (bytes).
const NAME_MAX: usize = 1024;
/// At most this many entries (a backup has a few hundred files).
const ENTRIES_MAX: usize = 65_535;

/// CRC-32 (ISO-HDLC, as ZIP and PNG use it: reflected 0xEDB88320).
#[derive(Clone, Copy, Debug)]
pub struct Crc32(u32);

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

impl Default for Crc32 {
    fn default() -> Crc32 {
        Crc32::new()
    }
}

impl Crc32 {
    pub fn new() -> Crc32 {
        Crc32(0xFFFF_FFFF)
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.0;
        for &b in data {
            c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
        }
        self.0 = c;
    }

    pub fn finish(self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

/// The CRC-32 of `data`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(data);
    c.finish()
}

/// Why an archive cannot be read or written.
#[derive(Debug)]
pub enum ZipError {
    Io(io::Error),
    /// No end of central directory record: not a ZIP file, or cut short.
    NotZip,
    /// The structure is inconsistent (what is wrong).
    Corrupt(&'static str),
    /// Compressed, encrypted or ZIP64 entries.
    Unsupported(&'static str),
    /// An entry's bytes do not match its CRC-32.
    BadCrc(String),
    /// An entry or the archive would reach 4 GiB.
    TooLarge,
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZipError::Io(e) => write!(f, "{e}"),
            ZipError::NotZip => f.write_str("not a ZIP archive"),
            ZipError::Corrupt(what) => write!(f, "damaged archive: {what}"),
            ZipError::Unsupported(what) => write!(f, "unsupported archive: {what}"),
            ZipError::BadCrc(name) => write!(f, "damaged entry {name}: CRC mismatch"),
            ZipError::TooLarge => f.write_str("entry larger than 4 GiB"),
        }
    }
}

impl std::error::Error for ZipError {}

impl From<io::Error> for ZipError {
    fn from(e: io::Error) -> ZipError {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            ZipError::Corrupt("cut short")
        } else {
            ZipError::Io(e)
        }
    }
}

/// MS-DOS date and time of the entries (the archive's creation time).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DosTime {
    pub time: u16,
    pub date: u16,
}

impl DosTime {
    /// From a calendar date and a time of day (years before 1980 give 1980).
    pub fn new(year: u16, month: u16, day: u16, hour: u16, minute: u16, second: u16) -> DosTime {
        let y = year.clamp(1980, 2107) - 1980;
        DosTime {
            date: (y << 9) | ((month.clamp(1, 12)) << 5) | day.clamp(1, 31),
            time: (hour.min(23) << 11) | (minute.min(59) << 5) | (second.min(59) / 2),
        }
    }
}

struct Written {
    name: String,
    crc: u32,
    size: u32,
    offset: u32,
}

/// Writes a ZIP archive of stored entries to `out`.
pub struct ZipWriter<W: Write + Seek> {
    out: W,
    when: DosTime,
    entries: Vec<Written>,
}

fn u32_of(n: u64) -> Result<u32, ZipError> {
    u32::try_from(n)
        .ok()
        .filter(|&n| n != u32::MAX)
        .ok_or(ZipError::TooLarge)
}

fn check_name(name: &str) -> Result<(), ZipError> {
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(ZipError::Corrupt("bad entry name"));
    }
    Ok(())
}

impl<W: Write + Seek> ZipWriter<W> {
    /// An archive whose entries carry the date `when`, written from the
    /// current position of `out` (its start).
    pub fn new(out: W, when: DosTime) -> ZipWriter<W> {
        ZipWriter {
            out,
            when,
            entries: Vec::new(),
        }
    }

    fn local_header(&self, name: &str, crc: u32, size: u32) -> Vec<u8> {
        let mut h = Vec::with_capacity(LOCAL_LEN as usize + name.len());
        h.extend(LOCAL_SIG.to_le_bytes());
        h.extend(VERSION.to_le_bytes());
        h.extend(UTF8.to_le_bytes());
        h.extend(0u16.to_le_bytes()); // stored
        h.extend(self.when.time.to_le_bytes());
        h.extend(self.when.date.to_le_bytes());
        h.extend(crc.to_le_bytes());
        h.extend(size.to_le_bytes());
        h.extend(size.to_le_bytes());
        h.extend((name.len() as u16).to_le_bytes());
        h.extend(0u16.to_le_bytes()); // no extra field
        h.extend(name.as_bytes());
        h
    }

    /// Adds entry `name` (`/`-separated) with the bytes `data` gives;
    /// returns their CRC-32 and size.
    pub fn add(&mut self, name: &str, data: &mut dyn Read) -> Result<(u32, u64), ZipError> {
        check_name(name)?;
        if self.entries.len() >= ENTRIES_MAX {
            return Err(ZipError::TooLarge);
        }
        let start = self.out.stream_position()?;
        let offset = u32_of(start)?;
        self.out.write_all(&self.local_header(name, 0, 0))?;
        let mut crc = Crc32::new();
        let mut size: u64 = 0;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = match data.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(ZipError::Io(e)),
            };
            crc.update(&buf[..n]);
            self.out.write_all(&buf[..n])?;
            size += n as u64;
            u32_of(size)?;
        }
        let end = self.out.stream_position()?;
        u32_of(end)?;
        let (crc, size) = (crc.finish(), u32_of(size)?);
        // CRC and sizes into the local header (14 bytes in).
        self.out.seek(SeekFrom::Start(start + 14))?;
        let mut patch = Vec::with_capacity(12);
        patch.extend(crc.to_le_bytes());
        patch.extend(size.to_le_bytes());
        patch.extend(size.to_le_bytes());
        self.out.write_all(&patch)?;
        self.out.seek(SeekFrom::Start(end))?;
        self.entries.push(Written {
            name: name.to_string(),
            crc,
            size,
            offset,
        });
        Ok((crc, u64::from(size)))
    }

    /// Adds entry `name` with `bytes`.
    pub fn add_bytes(&mut self, name: &str, mut bytes: &[u8]) -> Result<(u32, u64), ZipError> {
        self.add(name, &mut bytes)
    }

    /// Writes the central directory; gives the output back.
    pub fn finish(mut self) -> Result<W, ZipError> {
        let start = self.out.stream_position()?;
        let mut cd = Vec::new();
        for e in &self.entries {
            cd.extend(CENTRAL_SIG.to_le_bytes());
            cd.extend(VERSION.to_le_bytes()); // made by: MS-DOS, 2.0
            cd.extend(VERSION.to_le_bytes());
            cd.extend(UTF8.to_le_bytes());
            cd.extend(0u16.to_le_bytes());
            cd.extend(self.when.time.to_le_bytes());
            cd.extend(self.when.date.to_le_bytes());
            cd.extend(e.crc.to_le_bytes());
            cd.extend(e.size.to_le_bytes());
            cd.extend(e.size.to_le_bytes());
            cd.extend((e.name.len() as u16).to_le_bytes());
            cd.extend([0u8; 8]); // extra, comment, disk, internal attributes
            cd.extend(0u32.to_le_bytes()); // external attributes
            cd.extend(e.offset.to_le_bytes());
            cd.extend(e.name.as_bytes());
        }
        let count = self.entries.len() as u16;
        let mut end = Vec::with_capacity(END_LEN);
        end.extend(END_SIG.to_le_bytes());
        end.extend([0u8; 4]); // disk numbers
        end.extend(count.to_le_bytes());
        end.extend(count.to_le_bytes());
        end.extend(u32_of(cd.len() as u64)?.to_le_bytes());
        end.extend(u32_of(start)?.to_le_bytes());
        end.extend(0u16.to_le_bytes()); // no comment
        u32_of(start + cd.len() as u64 + END_LEN as u64)?;
        self.out.write_all(&cd)?;
        self.out.write_all(&end)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// An entry of an archive being read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// As stored (`/`-separated, not checked for safety: see the caller).
    pub name: String,
    pub size: u64,
    pub crc: u32,
    /// Where its bytes start.
    data: u64,
}

/// Reads a ZIP archive of stored entries.
pub struct ZipReader<R: Read + Seek> {
    inner: R,
    entries: Vec<Entry>,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl<R: Read + Seek> ZipReader<R> {
    /// Reads the central directory and checks every entry's local header
    /// (the bytes and their CRC-32 are checked when an entry is read).
    pub fn new(mut inner: R) -> Result<ZipReader<R>, ZipError> {
        let len = inner.seek(SeekFrom::End(0))?;
        if len < END_LEN as u64 {
            return Err(ZipError::NotZip);
        }
        // The end record is the last 22 bytes plus a comment of up to 64 KiB.
        let tail_len = len.min(END_LEN as u64 + 0xFFFF);
        inner.seek(SeekFrom::Start(len - tail_len))?;
        let mut tail = vec![0u8; tail_len as usize];
        inner.read_exact(&mut tail)?;
        let at = (0..=tail.len() - END_LEN)
            .rev()
            .find(|&i| le32(&tail, i) == END_SIG)
            .ok_or(ZipError::NotZip)?;
        let end = &tail[at..];
        let end_pos = len - tail_len + at as u64;
        if le16(end, 4) != 0 || le16(end, 6) != 0 {
            return Err(ZipError::Unsupported("split archive"));
        }
        let count = usize::from(le16(end, 10));
        if count != usize::from(le16(end, 8)) {
            return Err(ZipError::Corrupt("entry counts differ"));
        }
        let cd_size = u64::from(le32(end, 12));
        let cd_start = u64::from(le32(end, 16));
        if cd_start == u64::from(u32::MAX) || count == usize::from(u16::MAX) {
            return Err(ZipError::Unsupported("ZIP64"));
        }
        if cd_start + cd_size > end_pos {
            return Err(ZipError::Corrupt("central directory out of range"));
        }
        inner.seek(SeekFrom::Start(cd_start))?;
        let mut cd = vec![0u8; cd_size as usize];
        inner.read_exact(&mut cd)?;
        let mut entries = Vec::with_capacity(count);
        let mut p = 0usize;
        for _ in 0..count {
            let h = cd
                .get(p..p + CENTRAL_LEN)
                .ok_or(ZipError::Corrupt("central directory cut short"))?;
            if le32(h, 0) != CENTRAL_SIG {
                return Err(ZipError::Corrupt("bad central directory entry"));
            }
            let flags = le16(h, 8);
            let method = le16(h, 10);
            let crc = le32(h, 16);
            let csize = le32(h, 20);
            let usize_ = le32(h, 24);
            let name_len = usize::from(le16(h, 28));
            let extra_len = usize::from(le16(h, 30));
            let comment_len = usize::from(le16(h, 32));
            let offset = le32(h, 42);
            if flags & ENCRYPTED != 0 {
                return Err(ZipError::Unsupported("encrypted entry"));
            }
            if method != 0 {
                return Err(ZipError::Unsupported("compressed entry"));
            }
            if csize != usize_ {
                return Err(ZipError::Corrupt("stored entry sizes differ"));
            }
            if csize == u32::MAX || offset == u32::MAX {
                return Err(ZipError::Unsupported("ZIP64"));
            }
            let name_bytes = cd
                .get(p + CENTRAL_LEN..p + CENTRAL_LEN + name_len)
                .ok_or(ZipError::Corrupt("central directory cut short"))?;
            let name = std::str::from_utf8(name_bytes)
                .map_err(|_| ZipError::Corrupt("entry name is not UTF-8"))?
                .to_string();
            if name.is_empty() || name.len() > NAME_MAX {
                return Err(ZipError::Corrupt("bad entry name"));
            }
            p += CENTRAL_LEN + name_len + extra_len + comment_len;
            if p > cd.len() {
                return Err(ZipError::Corrupt("central directory cut short"));
            }
            // The local header must agree with the central directory.
            let offset = u64::from(offset);
            inner.seek(SeekFrom::Start(offset))?;
            let mut lh = [0u8; LOCAL_LEN as usize];
            inner.read_exact(&mut lh)?;
            if le32(&lh, 0) != LOCAL_SIG {
                return Err(ZipError::Corrupt("bad local header"));
            }
            let local_flags = le16(&lh, 6);
            if local_flags & ENCRYPTED != 0 || le16(&lh, 8) != 0 {
                return Err(ZipError::Corrupt("local header differs"));
            }
            // A data descriptor (bit 3) leaves the local sizes at 0.
            if local_flags & 0x0008 == 0
                && (le32(&lh, 14) != crc || le32(&lh, 18) != csize || le32(&lh, 22) != csize)
            {
                return Err(ZipError::Corrupt("local header differs"));
            }
            let local_name = usize::from(le16(&lh, 26));
            let local_extra = usize::from(le16(&lh, 28));
            let data = offset + LOCAL_LEN + (local_name + local_extra) as u64;
            if data + u64::from(csize) > cd_start {
                return Err(ZipError::Corrupt("entry out of range"));
            }
            entries.push(Entry {
                name,
                size: u64::from(csize),
                crc,
                data,
            });
        }
        Ok(ZipReader { inner, entries })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The index of entry `name`.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name == name)
    }

    /// Copies entry `i` to `out`; an error when its CRC-32 does not match
    /// (`out` then has the bytes up to the end).
    pub fn copy_to(&mut self, i: usize, out: &mut dyn Write) -> Result<u64, ZipError> {
        let e = self
            .entries
            .get(i)
            .cloned()
            .ok_or(ZipError::Corrupt("no such entry"))?;
        self.inner.seek(SeekFrom::Start(e.data))?;
        let mut left = e.size;
        let mut crc = Crc32::new();
        let mut buf = vec![0u8; 64 * 1024];
        while left > 0 {
            let n = left.min(buf.len() as u64) as usize;
            self.inner.read_exact(&mut buf[..n])?;
            crc.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            left -= n as u64;
        }
        if crc.finish() != e.crc {
            return Err(ZipError::BadCrc(e.name));
        }
        Ok(e.size)
    }

    /// The bytes of entry `i` (CRC-32 checked); at most `max` bytes.
    pub fn read(&mut self, i: usize, max: u64) -> Result<Vec<u8>, ZipError> {
        let size = self.entries.get(i).map_or(0, |e| e.size);
        if size > max {
            return Err(ZipError::TooLarge);
        }
        let mut out = Vec::with_capacity(size as usize);
        self.copy_to(i, &mut out)?;
        Ok(out)
    }

    /// Reads every entry once: an error at the first one whose bytes do not
    /// match their CRC-32.
    pub fn verify(&mut self) -> Result<(), ZipError> {
        for i in 0..self.entries.len() {
            self.copy_to(i, &mut io::sink())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn when() -> DosTime {
        DosTime::new(2026, 12, 14, 18, 30, 15)
    }

    fn archive(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()), when());
        for (name, data) in entries {
            w.add_bytes(name, data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn crc32_matches_the_reference_values() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
        // In pieces as at once.
        let mut c = Crc32::new();
        c.update(b"1234");
        c.update(b"56789");
        assert_eq!(c.finish(), 0xCBF4_3926);
    }

    #[test]
    fn dos_time_packs_date_and_time() {
        let t = DosTime::new(2026, 12, 14, 18, 30, 15);
        assert_eq!(t.date, (46 << 9) | (12 << 5) | 14);
        assert_eq!(t.time, (18 << 11) | (30 << 5) | 7);
        assert_eq!(DosTime::new(1970, 1, 1, 0, 0, 0).date, (1 << 5) | 1);
    }

    /// Entries of every size (empty, one byte, around the copy buffer, over
    /// a megabyte) come back byte for byte with their CRC-32.
    #[test]
    fn stored_entries_round_trip() {
        let sizes = [
            0usize, 1, 2, 1000, 65_535, 65_536, 65_537, 200_000, 1_234_567,
        ];
        let entries: Vec<(String, Vec<u8>)> = sizes
            .iter()
            .enumerate()
            .map(|(i, &n)| {
                let data = (0..n).map(|k| (k * 31 + i * 7 + k / 251) as u8).collect();
                (format!("data/dir {i}/f\u{00FC}le-{n}.bin"), data)
            })
            .collect();
        let refs: Vec<(&str, Vec<u8>)> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.clone()))
            .collect();
        let bytes = archive(&refs);
        let mut r = ZipReader::new(Cursor::new(bytes)).unwrap();
        assert_eq!(r.entries().len(), sizes.len());
        r.verify().unwrap();
        for (i, (name, data)) in entries.iter().enumerate() {
            let e = r.entries()[i].clone();
            assert_eq!(&e.name, name);
            assert_eq!(e.size, data.len() as u64);
            assert_eq!(e.crc, crc32(data));
            assert_eq!(&r.read(i, u64::MAX).unwrap(), data);
            assert_eq!(r.find(name), Some(i));
        }
        assert_eq!(r.find("missing"), None);
    }

    #[test]
    fn an_empty_archive_is_valid() {
        let bytes = archive(&[]);
        assert_eq!(bytes.len(), END_LEN);
        let r = ZipReader::new(Cursor::new(bytes)).unwrap();
        assert!(r.entries().is_empty());
    }

    /// The layout other tools expect: local header fields, central directory,
    /// end record (checked byte by byte for one entry).
    #[test]
    fn the_layout_follows_the_format() {
        let bytes = archive(&[("a.txt", b"hello".to_vec())]);
        assert_eq!(le32(&bytes, 0), LOCAL_SIG);
        assert_eq!(le16(&bytes, 4), 20);
        assert_eq!(le16(&bytes, 6), UTF8);
        assert_eq!(le16(&bytes, 8), 0);
        assert_eq!(le32(&bytes, 14), crc32(b"hello"));
        assert_eq!(le32(&bytes, 18), 5);
        assert_eq!(le32(&bytes, 22), 5);
        assert_eq!(le16(&bytes, 26), 5);
        assert_eq!(&bytes[30..35], b"a.txt");
        assert_eq!(&bytes[35..40], b"hello");
        assert_eq!(le32(&bytes, 40), CENTRAL_SIG);
        assert_eq!(le32(&bytes, 40 + 42), 0, "local header offset");
        let end = bytes.len() - END_LEN;
        assert_eq!(le32(&bytes, end), END_SIG);
        assert_eq!(le16(&bytes, end + 10), 1);
        assert_eq!(le32(&bytes, end + 16), 40);
    }

    #[test]
    fn damaged_archives_are_refused() {
        let good = archive(&[
            ("one.txt", b"first entry".to_vec()),
            ("two.bin", vec![7u8; 5000]),
        ]);
        assert!(ZipReader::new(Cursor::new(good.clone())).is_ok());
        // Not a ZIP at all, empty, too short.
        for bytes in [
            Vec::new(),
            b"PK".to_vec(),
            b"plain text, not an archive".to_vec(),
        ] {
            assert!(matches!(
                ZipReader::new(Cursor::new(bytes)),
                Err(ZipError::NotZip)
            ));
        }
        // Cut short anywhere: an error, never a panic.
        for cut in [
            1,
            10,
            29,
            40,
            500,
            good.len() / 2,
            good.len() - 23,
            good.len() - 1,
        ] {
            let bytes = good[..cut].to_vec();
            assert!(ZipReader::new(Cursor::new(bytes)).is_err(), "cut at {cut}");
        }
        // A flipped byte in an entry's data: found by its CRC.
        let mut flipped = good.clone();
        flipped[30 + 7 + 3] ^= 0x40;
        let mut r = ZipReader::new(Cursor::new(flipped)).unwrap();
        assert!(matches!(r.verify(), Err(ZipError::BadCrc(n)) if n == "one.txt"));
        // A local header that disagrees with the central directory.
        let mut header = good.clone();
        header[18] ^= 1;
        assert!(matches!(
            ZipReader::new(Cursor::new(header)),
            Err(ZipError::Corrupt(_))
        ));
        // A compressed entry.
        let mut deflated = good.clone();
        let cd = le32(&good, good.len() - END_LEN + 16) as usize;
        deflated[cd + 10] = 8;
        assert!(matches!(
            ZipReader::new(Cursor::new(deflated)),
            Err(ZipError::Unsupported(_))
        ));
        // Every single-byte change of the structure is an error or reads back
        // the same entries (data bytes are the CRC's job): never a panic.
        for i in (0..good.len()).step_by(7) {
            let mut b = good.clone();
            b[i] = b[i].wrapping_add(0x55);
            if let Ok(mut r) = ZipReader::new(Cursor::new(b)) {
                let _ = r.verify();
            }
        }
    }

    #[test]
    fn bad_names_are_not_written() {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()), when());
        assert!(w.add_bytes("", b"x").is_err());
        assert!(w.add_bytes(&"n".repeat(NAME_MAX + 1), b"x").is_err());
    }
}
