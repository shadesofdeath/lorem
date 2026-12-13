//! Chapter marks: MP4 (Nero `chpl`, QuickTime chapter track), ID3v2 `CHAP`,
//! Vorbis comments `CHAPTERxxx`.
//!
//! Only container structure is read: MP4 boxes, ID3v2 frames, FLAC metadata blocks and
//! Ogg pages are walked header by header with seeks, and only what holds chapters is
//! loaded, every piece with a size cap, so memory stays bounded whatever a file claims
//! and audio data is never read. A damaged or truncated file gives the chapters read
//! before the damage (often none); nothing panics or loops.
//!
//! - MP4 / M4A / M4B: a QuickTime chapter track (a text track that a `tref/chap` box of
//!   an audio track points to; its samples are the titles and its `stts` times, in the
//!   track's `mdhd` timescale, the starts) is preferred over Nero's `moov/udta/chpl`.
//! - MP3 (any file starting with an ID3v2.3 or v2.4 tag): `CHAP` frames with their
//!   embedded `TIT2` titles; unsynchronisation and v2.4 synchsafe sizes are handled.
//! - FLAC (also behind an ID3v2 tag), Ogg Vorbis, Opus, Ogg FLAC and Speex:
//!   `CHAPTER001=00:00:00.000` / `CHAPTER001NAME=Intro` comments.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Most chapters taken from one file; later ones are dropped.
pub const MAX_CHAPTERS: usize = 10_000;

/// Longest kept title, in bytes of UTF-8 (cut at a character boundary).
pub const MAX_TITLE_BYTES: usize = 1024;

/// Raw title bytes decoded at most: enough for [`MAX_TITLE_BYTES`] in any encoding.
const TITLE_INPUT: usize = 2 * MAX_TITLE_BYTES + 4;

/// MP4 boxes visited per file.
const MAX_BOXES: u32 = 100_000;

/// MP4 tracks looked at.
const MAX_TRACKS: usize = 64;

/// Bytes of an ID3v2 `TIT2` frame read for a chapter title: header extras (grouping
/// byte, data length), the encoding byte and [`TITLE_INPUT`] bytes of text.
const TEXT_FRAME_READ: u64 = 5 + 1 + TITLE_INPUT as u64;

/// ID3v2 frames looked at.
const MAX_FRAMES: u32 = 100_000;

/// ID3v2 `CTOC` frames kept.
const MAX_TOCS: usize = 256;

/// Longest ID3v2 element ID.
const MAX_ELEMENT_ID: usize = 255;

/// FLAC metadata blocks looked at.
const MAX_BLOCKS: u32 = 1024;

/// Ogg pages read while looking for the comment header.
const MAX_PAGES: u32 = 10_000;

/// Bytes of a Vorbis comment read to recognise a chapter key (`CHAPTER` + digits +
/// `NAME` + `=`).
const KEY_PEEK: usize = 32;

/// Longest skip made by reading rather than seeking.
const SHORT_SKIP: u64 = 4096;

/// A chapter mark.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Chapter {
    /// Start, in milliseconds from the beginning of the audio.
    pub start_ms: u64,
    /// Title; empty when the file gives none.
    pub title: String,
}

/// Chapters of an audio file, sorted by start and de-duplicated ([`normalize`]);
/// empty when the file has none or cannot be read.
pub fn read(path: &Path) -> Vec<Chapter> {
    match File::open(path) {
        Ok(f) => read_from(&mut BufReader::new(f)),
        Err(_) => Vec::new(),
    }
}

/// [`read`] over a whole file in a reader; the format is recognised by content.
pub fn read_from<R: Read + Seek>(r: &mut R) -> Vec<Chapter> {
    let mut head = [0u8; 8];
    if r.seek(SeekFrom::Start(0)).is_err() || r.read_exact(&mut head).is_err() {
        return Vec::new();
    }
    let raw = match &head {
        // FLAC behind an ID3v2 tag keeps its chapters in the Vorbis comments.
        [b'I', b'D', b'3', ..] => {
            let flac = parse_flac(r);
            if flac.is_empty() {
                parse_id3v2(r)
            } else {
                flac
            }
        }
        [b'f', b'L', b'a', b'C', ..] => parse_flac(r),
        [b'O', b'g', b'g', b'S', ..] => parse_ogg(r),
        [_, _, _, _, kind @ ..] if is_mp4_top_level(kind) => parse_mp4(r),
        _ => Vec::new(),
    };
    normalize(raw)
}

/// Chapters sorted by start (a stable sort: equal starts keep their order), one per
/// start: the first of those sharing it, with the first non-empty title among them;
/// at most [`MAX_CHAPTERS`].
pub fn normalize(mut chapters: Vec<Chapter>) -> Vec<Chapter> {
    chapters.sort_by_key(|c| c.start_ms);
    let mut out: Vec<Chapter> = Vec::with_capacity(chapters.len());
    for c in chapters {
        match out.last_mut() {
            Some(last) if last.start_ms == c.start_ms => {
                if last.title.is_empty() {
                    last.title = c.title;
                }
            }
            _ => out.push(c),
        }
    }
    out.truncate(MAX_CHAPTERS);
    out
}

fn is_mp4_top_level(kind: &[u8; 4]) -> bool {
    matches!(
        kind,
        b"ftyp" | b"moov" | b"mdat" | b"free" | b"skip" | b"wide" | b"pnot"
    )
}

fn eof() -> io::Error {
    io::Error::from(io::ErrorKind::UnexpectedEof)
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        b.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

fn synchsafe(b: &[u8]) -> u32 {
    b.iter()
        .take(4)
        .fold(0, |acc, x| (acc << 7) | u32::from(x & 0x7F))
}

/// The first bytes of a raw title, as many as [`title`] can keep in any encoding.
fn cut(b: &[u8]) -> &[u8] {
    b.get(..TITLE_INPUT).unwrap_or(b)
}

/// A title for display: white space and NULs trimmed, at most [`MAX_TITLE_BYTES`].
fn title(s: &str) -> String {
    let t = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    let mut end = t.len().min(MAX_TITLE_BYTES);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t.get(..end).unwrap_or_default().to_string()
}

fn utf8_title(b: &[u8]) -> String {
    title(&String::from_utf8_lossy(cut(b)))
}

fn latin1_title(b: &[u8]) -> String {
    title(&cut(b).iter().map(|&c| char::from(c)).collect::<String>())
}

fn utf16_title(b: &[u8], big_endian: bool) -> String {
    let units = cut(b).chunks_exact(2).map(|p| {
        let pair = [
            p.first().copied().unwrap_or(0),
            p.get(1).copied().unwrap_or(0),
        ];
        if big_endian {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        }
    });
    let s: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    title(&s)
}

// ---------------------------------------------------------------------------------
// MP4

/// An MP4 box: its type and the byte range of its body.
#[derive(Clone, Copy, Debug)]
struct Atom {
    kind: [u8; 4],
    body: u64,
    end: u64,
}

/// Walks MP4 boxes with seeks, visiting at most [`MAX_BOXES`] of them.
struct Boxes<'a, R> {
    r: &'a mut R,
    budget: u32,
}

impl<R: Read + Seek> Boxes<'_, R> {
    /// The box at `pos` inside a parent that ends at `limit`. Sizes past the parent
    /// are cut to it; size 0 runs to its end; size 1 takes a 64-bit size.
    fn at(&mut self, pos: u64, limit: u64) -> Option<Atom> {
        if self.budget == 0 || pos.checked_add(8)? > limit {
            return None;
        }
        self.budget -= 1;
        self.r.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 8];
        self.r.read_exact(&mut h).ok()?;
        let [s0, s1, s2, s3, k0, k1, k2, k3] = h;
        let (size, header) = match u32::from_be_bytes([s0, s1, s2, s3]) {
            0 => (limit - pos, 8),
            1 => {
                let mut large = [0u8; 8];
                self.r.read_exact(&mut large).ok()?;
                (u64::from_be_bytes(large), 16)
            }
            n => (u64::from(n), 8),
        };
        if size < header || pos + header > limit {
            return None;
        }
        Some(Atom {
            kind: [k0, k1, k2, k3],
            body: pos + header,
            end: pos.saturating_add(size).min(limit),
        })
    }

    /// The box at `*pos` (inside a parent ending at `end`); moves `pos` past it.
    fn next(&mut self, pos: &mut u64, end: u64) -> Option<Atom> {
        let atom = self.at(*pos, end)?;
        *pos = atom.end;
        Some(atom)
    }

    /// The first child of `parent` of type `kind`.
    fn find(&mut self, parent: &Atom, kind: &[u8; 4]) -> Option<Atom> {
        let mut pos = parent.body;
        while let Some(atom) = self.next(&mut pos, parent.end) {
            if &atom.kind == kind {
                return Some(atom);
            }
        }
        None
    }

    /// Up to `max` bytes of the body of `atom`.
    fn body(&mut self, atom: &Atom, max: usize) -> Option<Vec<u8>> {
        let len = usize::try_from(atom.end - atom.body).unwrap_or(usize::MAX);
        self.bytes_at(atom.body, len.min(max))
    }

    /// Up to `len` bytes from `pos` (fewer at the end of the file).
    fn bytes_at(&mut self, pos: u64, len: usize) -> Option<Vec<u8>> {
        self.r.seek(SeekFrom::Start(pos)).ok()?;
        let mut out = Vec::new();
        Read::take(&mut *self.r, len as u64)
            .read_to_end(&mut out)
            .ok()?;
        Some(out)
    }
}

/// Chapters of an MP4 file in `r` (from its start): the QuickTime chapter track when
/// it gives any, else Nero's `chpl`. In file order, not normalized.
pub fn parse_mp4<R: Read + Seek>(r: &mut R) -> Vec<Chapter> {
    let Ok(len) = r.seek(SeekFrom::End(0)) else {
        return Vec::new();
    };
    let mut boxes = Boxes {
        r,
        budget: MAX_BOXES,
    };
    let file = Atom {
        kind: *b"file",
        body: 0,
        end: len,
    };
    let Some(moov) = boxes.find(&file, b"moov") else {
        return Vec::new();
    };
    let chapters = quicktime_chapters(&mut boxes, &moov);
    if !chapters.is_empty() {
        return chapters;
    }
    let chpl = boxes
        .find(&moov, b"udta")
        .and_then(|udta| boxes.find(&udta, b"chpl"));
    chpl.and_then(|chpl| boxes.body(&chpl, 9 + MAX_CHAPTERS * (9 + 255)))
        .map(|body| parse_chpl(&body))
        .unwrap_or_default()
}

/// Chapters of a Nero `chpl` box body (what follows the box header): version and
/// flags, a chapter count (one byte in version 0; in version 1 a reserved byte and four
/// bytes, which also reads the common "four zero bytes, one-byte count" layout), then
/// per chapter its start in 100 ns units and a title of up to 255 bytes of UTF-8 with a
/// one-byte length.
pub fn parse_chpl(body: &[u8]) -> Vec<Chapter> {
    let mut out = Vec::new();
    let Some(&version) = body.first() else {
        return out;
    };
    let (count, mut pos) = if version == 0 {
        (body.get(4).map(|&c| u32::from(c)), 5)
    } else {
        (be32(body, 5), 9)
    };
    for _ in (0..count.unwrap_or(0)).take(MAX_CHAPTERS) {
        let (Some(start), Some(&len)) = (be64(body, pos), body.get(pos + 8)) else {
            break;
        };
        let end = pos + 9 + usize::from(len);
        let Some(text) = body.get(pos + 9..end) else {
            break;
        };
        out.push(Chapter {
            start_ms: start / 10_000,
            title: utf8_title(text),
        });
        pos = end;
    }
    out
}

/// What a `trak` box says about itself.
#[derive(Default)]
struct Track {
    id: u32,
    handler: [u8; 4],
    /// Track IDs in its `tref/chap` box.
    chapter_tracks: Vec<u32>,
    mdia: Option<Atom>,
}

fn tracks<R: Read + Seek>(b: &mut Boxes<'_, R>, moov: &Atom) -> Vec<Track> {
    let mut out = Vec::new();
    let mut pos = moov.body;
    while let Some(trak) = b.next(&mut pos, moov.end) {
        if &trak.kind != b"trak" {
            continue;
        }
        if out.len() == MAX_TRACKS {
            break;
        }
        let mut track = Track::default();
        let mut p = trak.body;
        while let Some(atom) = b.next(&mut p, trak.end) {
            match &atom.kind {
                b"tkhd" => {
                    // Version 1 has 64-bit creation and modification times.
                    let head = b.body(&atom, 24).unwrap_or_default();
                    let at = if head.first() == Some(&1) { 20 } else { 12 };
                    track.id = be32(&head, at).unwrap_or(0);
                }
                b"tref" => {
                    if let Some(chap) = b.find(&atom, b"chap") {
                        let ids = b.body(&chap, 4 * 64).unwrap_or_default();
                        track.chapter_tracks = ids
                            .chunks_exact(4)
                            .filter_map(|c| be32(c, 0))
                            .filter(|&id| id != 0)
                            .collect();
                    }
                }
                b"mdia" => {
                    // hdlr: version and flags, pre-defined, handler type.
                    let hdlr = b.find(&atom, b"hdlr").and_then(|h| b.body(&h, 12));
                    track.handler = hdlr
                        .and_then(|h| h.get(8..12)?.try_into().ok())
                        .unwrap_or_default();
                    track.mdia = Some(atom);
                }
                _ => {}
            }
        }
        out.push(track);
    }
    out
}

/// Chapters from the text track an audio track (or failing that, any track) points to
/// with `tref/chap`.
fn quicktime_chapters<R: Read + Seek>(b: &mut Boxes<'_, R>, moov: &Atom) -> Vec<Chapter> {
    let tracks = tracks(b, moov);
    let audio = tracks.iter().filter(|t| &t.handler == b"soun");
    let others = tracks.iter().filter(|t| &t.handler != b"soun");
    let mut referenced: Vec<u32> = Vec::new();
    for track in audio.chain(others) {
        for &id in &track.chapter_tracks {
            if !referenced.contains(&id) {
                referenced.push(id);
            }
        }
    }
    for id in referenced {
        let text = tracks
            .iter()
            .find(|t| t.id == id && matches!(&t.handler, b"text" | b"sbtl" | b"subt"));
        let Some(mdia) = text.and_then(|t| t.mdia) else {
            continue;
        };
        let chapters = text_track(b, &mdia);
        if !chapters.is_empty() {
            return chapters;
        }
    }
    Vec::new()
}

/// Sample table boxes of a track (bodies, version and flags included).
#[derive(Default)]
struct SampleTables {
    stts: Vec<u8>,
    stsz: Vec<u8>,
    stz2: Vec<u8>,
    stsc: Vec<u8>,
    stco: Vec<u8>,
    co64: Vec<u8>,
}

/// One chapter per sample of a text track: the sample's text and its start time.
fn text_track<R: Read + Seek>(b: &mut Boxes<'_, R>, mdia: &Atom) -> Vec<Chapter> {
    // mdhd: version 1 has 64-bit creation and modification times before the timescale.
    let mdhd = b.find(mdia, b"mdhd").and_then(|m| b.body(&m, 24));
    let timescale = mdhd.and_then(|h| be32(&h, if h.first() == Some(&1) { 20 } else { 12 }));
    let Some(timescale) = timescale.filter(|&t| t > 0) else {
        return Vec::new();
    };
    let stbl = b
        .find(mdia, b"minf")
        .and_then(|minf| b.find(&minf, b"stbl"));
    let Some(stbl) = stbl else {
        return Vec::new();
    };
    let mut t = SampleTables::default();
    let mut pos = stbl.body;
    while let Some(atom) = b.next(&mut pos, stbl.end) {
        let (table, entry) = match &atom.kind {
            b"stts" => (&mut t.stts, 8),
            b"stsz" => (&mut t.stsz, 4),
            b"stz2" => (&mut t.stz2, 2),
            b"stsc" => (&mut t.stsc, 12),
            b"stco" => (&mut t.stco, 4),
            b"co64" => (&mut t.co64, 8),
            _ => continue,
        };
        *table = b.body(&atom, 12 + entry * MAX_CHAPTERS).unwrap_or_default();
    }
    let times = sample_times(&t.stts);
    let sizes = sample_sizes(&t.stsz, &t.stz2);
    let chunks = chunk_offsets(&t.stco, &t.co64);
    let offsets = sample_offsets(&t.stsc, &chunks, &sizes);
    let mut out = Vec::new();
    for ((&time, &size), &offset) in times.iter().zip(&sizes).zip(&offsets) {
        let len = usize::try_from(size)
            .unwrap_or(usize::MAX)
            .min(2 + TITLE_INPUT);
        let title = b
            .bytes_at(offset, len)
            .map(|s| text_sample(&s))
            .unwrap_or_default();
        let ms = u128::from(time) * 1000 / u128::from(timescale);
        out.push(Chapter {
            start_ms: u64::try_from(ms).unwrap_or(u64::MAX),
            title,
        });
    }
    out
}

/// Start time of each sample (track units) from an `stts` body: runs of samples with
/// the same duration.
fn sample_times(stts: &[u8]) -> Vec<u64> {
    let count = be32(stts, 4).unwrap_or(0) as usize;
    let entries = stts
        .get(8..)
        .unwrap_or_default()
        .chunks_exact(8)
        .take(count);
    let mut out = Vec::new();
    let mut t = 0u64;
    for entry in entries {
        let (Some(n), Some(delta)) = (be32(entry, 0), be32(entry, 4)) else {
            break;
        };
        for _ in 0..n {
            if out.len() == MAX_CHAPTERS {
                return out;
            }
            out.push(t);
            t = t.saturating_add(u64::from(delta));
        }
    }
    out
}

/// Size of each sample from an `stsz` body (one size for all, or one each) or, when
/// there is none, a compact `stz2` body (4-, 8- or 16-bit sizes).
fn sample_sizes(stsz: &[u8], stz2: &[u8]) -> Vec<u32> {
    if !stsz.is_empty() {
        let (Some(size), Some(count)) = (be32(stsz, 4), be32(stsz, 8)) else {
            return Vec::new();
        };
        let count = (count as usize).min(MAX_CHAPTERS);
        if size != 0 {
            return vec![size; count];
        }
        let sizes = stsz.get(12..).unwrap_or_default().chunks_exact(4);
        return sizes.take(count).filter_map(|c| be32(c, 0)).collect();
    }
    let (Some(&field), Some(count)) = (stz2.get(7), be32(stz2, 8)) else {
        return Vec::new();
    };
    let count = (count as usize).min(MAX_CHAPTERS);
    let data = stz2.get(12..).unwrap_or_default();
    match field {
        4 => data
            .iter()
            .flat_map(|&b| [u32::from(b >> 4), u32::from(b & 0x0F)])
            .take(count)
            .collect(),
        8 => data.iter().take(count).map(|&b| u32::from(b)).collect(),
        16 => data
            .chunks_exact(2)
            .take(count)
            .filter_map(|c| be16(c, 0).map(u32::from))
            .collect(),
        _ => Vec::new(),
    }
}

/// File offset of each chunk from an `stco` (32-bit) or `co64` (64-bit) body.
fn chunk_offsets(stco: &[u8], co64: &[u8]) -> Vec<u64> {
    if !stco.is_empty() {
        let count = be32(stco, 4).unwrap_or(0) as usize;
        let entries = stco.get(8..).unwrap_or_default().chunks_exact(4);
        return entries
            .take(count.min(MAX_CHAPTERS))
            .filter_map(|c| be32(c, 0).map(u64::from))
            .collect();
    }
    let count = be32(co64, 4).unwrap_or(0) as usize;
    let entries = co64.get(8..).unwrap_or_default().chunks_exact(8);
    entries
        .take(count.min(MAX_CHAPTERS))
        .filter_map(|c| be64(c, 0))
        .collect()
}

/// File offset of each sample. A chunk holds consecutive samples; each `stsc` entry
/// (first chunk, samples per chunk, description) applies from its first chunk on.
fn sample_offsets(stsc: &[u8], chunks: &[u64], sizes: &[u32]) -> Vec<u64> {
    let count = be32(stsc, 4).unwrap_or(0) as usize;
    let runs: Vec<(u32, u32)> = stsc
        .get(8..)
        .unwrap_or_default()
        .chunks_exact(12)
        .take(count)
        .filter_map(|e| Some((be32(e, 0)?, be32(e, 4)?)))
        .collect();
    let mut out = Vec::with_capacity(sizes.len());
    let mut run = 0;
    for (i, &chunk) in chunks.iter().enumerate() {
        let number = u32::try_from(i + 1).unwrap_or(u32::MAX);
        while runs.get(run + 1).is_some_and(|&(first, _)| first <= number) {
            run += 1;
        }
        let per_chunk = runs.get(run).map_or(1, |&(_, n)| n);
        let mut offset = chunk;
        for _ in 0..per_chunk {
            let Some(&size) = sizes.get(out.len()) else {
                return out;
            };
            out.push(offset);
            offset = offset.saturating_add(u64::from(size));
        }
    }
    out
}

/// Title in a QuickTime or 3GPP text sample: a 16-bit length, then UTF-8 text, or
/// UTF-16 text after a byte-order mark (extension boxes may follow).
fn text_sample(b: &[u8]) -> String {
    let Some(len) = be16(b, 0) else {
        return String::new();
    };
    let text = b.get(2..).unwrap_or_default();
    let text = text.get(..usize::from(len)).unwrap_or(text);
    match text {
        [0xFE, 0xFF, rest @ ..] => utf16_title(rest, true),
        [0xFF, 0xFE, rest @ ..] => utf16_title(rest, false),
        _ => utf8_title(text),
    }
}

// ---------------------------------------------------------------------------------
// Streams of tag bytes

/// A byte stream that can skip ahead.
trait Source: Read {
    fn skip(&mut self, n: u64) -> io::Result<()>;
}

impl<S: Source + ?Sized> Source for &mut S {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        (**self).skip(n)
    }
}

/// Skips `n` bytes of a seekable reader. Short skips read through, which keeps the
/// buffer of a buffered reader (a seek always drops it); longer ones seek.
fn skip_ahead<R: Read + Seek>(r: &mut R, n: u64) -> io::Result<()> {
    if n <= SHORT_SKIP {
        let skipped = io::copy(&mut Read::take(&mut *r, n), &mut io::sink())?;
        return if skipped == n { Ok(()) } else { Err(eof()) };
    }
    let step = i64::try_from(n).map_err(|_| invalid())?;
    r.seek(SeekFrom::Current(step)).map(drop)
}

/// A seekable reader as a [`Source`].
struct Seeking<'a, R>(&'a mut R);

impl<R: Read> Read for Seeking<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl<R: Read + Seek> Source for Seeking<'_, R> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        skip_ahead(self.0, n)
    }
}

/// The next `left` bytes of a source.
struct Limited<S> {
    inner: S,
    left: u64,
}

impl<S: Read> Read for Limited<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let max = usize::try_from(self.left).unwrap_or(usize::MAX);
        let Some(buf) = buf.get_mut(..max.min(buf.len())) else {
            return Ok(0);
        };
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        self.left = self.left.saturating_sub(n as u64);
        Ok(n)
    }
}

impl<S: Source> Source for Limited<S> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        if n > self.left {
            return Err(eof());
        }
        self.inner.skip(n)?;
        self.left -= n;
        Ok(())
    }
}

/// Undoes ID3v2 unsynchronisation of a stream: drops each 0x00 that follows a 0xFF.
/// It never reads ahead of what it returns.
struct Unsync<S> {
    inner: S,
    after_ff: bool,
}

impl<S: Read> Read for Unsync<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let n = self.inner.read(buf)?;
            if n == 0 {
                return Ok(0);
            }
            // Drop the stuffed zeros in place; read again if that was all there was.
            let mut kept = 0;
            for i in 0..n {
                let Some(&b) = buf.get(i) else {
                    break;
                };
                if self.after_ff && b == 0 {
                    self.after_ff = false;
                    continue;
                }
                self.after_ff = b == 0xFF;
                if let Some(slot) = buf.get_mut(kept) {
                    *slot = b;
                }
                kept += 1;
            }
            if kept > 0 {
                return Ok(kept);
            }
        }
    }
}

impl<S: Read> Source for Unsync<S> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        let skipped = io::copy(&mut Read::take(&mut *self, n), &mut io::sink())?;
        if skipped < n {
            return Err(eof());
        }
        Ok(())
    }
}

/// Undoes ID3v2 unsynchronisation of a buffer.
fn deunsync(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut after_ff = false;
    for &c in b {
        if after_ff && c == 0 {
            after_ff = false;
            continue;
        }
        after_ff = c == 0xFF;
        out.push(c);
    }
    out
}

/// A NUL-terminated string of at most `max` bytes (the NUL is read, not returned).
fn read_cstr(s: &mut dyn Source, max: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        s.read_exact(&mut byte)?;
        match byte {
            [0] => return Ok(out),
            [b] if out.len() < max => out.push(b),
            _ => return Err(invalid()),
        }
    }
}

// ---------------------------------------------------------------------------------
// ID3v2

/// A `CHAP` frame.
struct Chap {
    id: Vec<u8>,
    start_ms: u64,
    title: String,
}

/// A `CTOC` frame.
struct Toc {
    id: Vec<u8>,
    top_level: bool,
    ordered: bool,
    children: Vec<Vec<u8>>,
}

#[derive(Default)]
struct Id3Chapters {
    chaps: Vec<Chap>,
    tocs: Vec<Toc>,
}

/// Version and tag-wide unsynchronisation of an ID3v2 tag.
#[derive(Clone, Copy)]
struct TagInfo {
    major: u8,
    unsync: bool,
}

/// What the flags of a frame say about its content.
struct FrameFlags {
    /// Compressed or encrypted: not readable here.
    opaque: bool,
    /// Bytes between the frame header and the content (grouping ID, data length).
    extra: u64,
    /// Everything after the frame header is unsynchronised.
    unsync: bool,
}

impl FrameFlags {
    fn new(tag: TagInfo, flags: u8) -> FrameFlags {
        if tag.major == 4 {
            // %0h00kmnp: grouping byte (h), compression (k), encryption (m),
            // unsynchronisation (n), data length indicator (p, four bytes).
            FrameFlags {
                opaque: flags & 0x0C != 0,
                extra: u64::from(flags & 0x40 != 0) + 4 * u64::from(flags & 0x01 != 0),
                unsync: tag.unsync || flags & 0x02 != 0,
            }
        } else {
            // %ijk00000: compression (i), encryption (j), grouping byte (k); v2.3
            // unsynchronises the whole tag instead.
            FrameFlags {
                opaque: flags & 0xC0 != 0,
                extra: u64::from(flags & 0x20 != 0),
                unsync: false,
            }
        }
    }
}

/// Chapters of the ID3v2.3 / v2.4 tag at the start of `r`: the `CHAP` frames, in the
/// order of the top-level table of contents (`CTOC`, nested ones flattened) when it is
/// ordered, else by start time; frames the table does not list follow, by start time.
/// Not normalized.
pub fn parse_id3v2<R: Read + Seek>(r: &mut R) -> Vec<Chapter> {
    let mut found = Id3Chapters::default();
    // Whatever was read before an error stays.
    let _ = id3_frames(r, &mut found);
    found.into_chapters()
}

fn id3_frames<R: Read + Seek>(r: &mut R, out: &mut Id3Chapters) -> io::Result<()> {
    r.seek(SeekFrom::Start(0))?;
    let mut h = [0u8; 10];
    r.read_exact(&mut h)?;
    let [i, d, three, major, _, flags, s0, s1, s2, s3] = h;
    let size = [s0, s1, s2, s3];
    if [i, d, three] != *b"ID3" || !matches!(major, 3 | 4) || size.iter().any(|b| b & 0x80 != 0) {
        return Ok(());
    }
    let tag = TagInfo {
        major,
        unsync: flags & 0x80 != 0,
    };
    let mut body = Limited {
        inner: Seeking(r),
        left: u64::from(synchsafe(&size)),
    };
    // v2.3 unsynchronises the whole tag, frame headers included; v2.4 each frame.
    if major == 3 && tag.unsync {
        let mut plain = Unsync {
            inner: &mut body,
            after_ff: false,
        };
        frames(&mut plain, tag, flags, out)
    } else {
        frames(&mut body, tag, flags, out)
    }
}

/// Frame size: synchsafe in v2.4, except from writers (old iTunes) that wrote plain
/// sizes there, recognisable when a byte has its top bit set.
fn frame_size(major: u8, b: [u8; 4]) -> u64 {
    if major == 4 && b.iter().all(|x| x & 0x80 == 0) {
        u64::from(synchsafe(&b))
    } else {
        u64::from(u32::from_be_bytes(b))
    }
}

fn is_frame_id(id: &[u8]) -> bool {
    id.iter()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// Walks the frames of a tag, reading `CHAP` and `CTOC` frames as they stream past;
/// everything else (pictures included, also inside chapter frames) is skipped.
fn frames<S: Source>(s: &mut S, tag: TagInfo, flags: u8, out: &mut Id3Chapters) -> io::Result<()> {
    if flags & 0x40 != 0 {
        // Extended header: v2.3 gives its size without these four bytes, v2.4 a
        // synchsafe size with them.
        let mut b = [0u8; 4];
        s.read_exact(&mut b)?;
        let rest = if tag.major == 4 {
            u64::from(synchsafe(&b)).saturating_sub(4)
        } else {
            u64::from(u32::from_be_bytes(b))
        };
        s.skip(rest)?;
    }
    for _ in 0..MAX_FRAMES {
        let mut h = [0u8; 10];
        if s.read_exact(&mut h).is_err() {
            break;
        }
        let [i0, i1, i2, i3, z0, z1, z2, z3, _, frame_flags] = h;
        let id = [i0, i1, i2, i3];
        // Padding (zeros) or garbage ends the frames.
        if !is_frame_id(&id) {
            break;
        }
        let mut frame = Limited {
            inner: &mut *s,
            left: frame_size(tag.major, [z0, z1, z2, z3]),
        };
        let (mut chap, mut toc) = (None, None);
        match &id {
            b"CHAP" if out.chaps.len() < MAX_CHAPTERS => {
                chap = frame_content(&mut frame, tag, frame_flags, |s| chap_frame(s, tag.major))
                    .ok()
                    .flatten();
            }
            b"CTOC" if out.tocs.len() < MAX_TOCS => {
                toc = frame_content(&mut frame, tag, frame_flags, toc_frame)
                    .ok()
                    .flatten();
            }
            _ => {}
        }
        // The rest of the frame. One running past the tag ends it and is left out, as
        // is a chapter frame that cannot be read.
        let rest = frame.left;
        s.skip(rest)?;
        out.chaps.extend(chap);
        out.tocs.extend(toc);
    }
    Ok(())
}

/// Reads the content of a frame with `read`, unsynchronisation undone and the bytes
/// between header and content skipped; `None` for compressed or encrypted frames.
fn frame_content<S: Source, T>(
    s: &mut S,
    tag: TagInfo,
    flags: u8,
    read: impl FnOnce(&mut dyn Source) -> io::Result<T>,
) -> io::Result<Option<T>> {
    let f = FrameFlags::new(tag, flags);
    if f.opaque {
        return Ok(None);
    }
    if f.unsync {
        let mut plain = Unsync {
            inner: s,
            after_ff: false,
        };
        plain.skip(f.extra)?;
        read(&mut plain).map(Some)
    } else {
        s.skip(f.extra)?;
        read(s).map(Some)
    }
}

/// [`frame_content`] of a frame held in a buffer.
fn frame_data(body: &[u8], tag: TagInfo, flags: u8) -> Option<Vec<u8>> {
    let f = FrameFlags::new(tag, flags);
    if f.opaque {
        return None;
    }
    let data = if f.unsync {
        deunsync(body)
    } else {
        body.to_vec()
    };
    data.get(usize::try_from(f.extra).ok()?..)
        .map(<[u8]>::to_vec)
}

/// `CHAP`: element ID, start and end time (ms), start and end offset, embedded frames
/// (the title is in `TIT2`).
fn chap_frame(s: &mut dyn Source, major: u8) -> io::Result<Chap> {
    let id = read_cstr(s, MAX_ELEMENT_ID)?;
    let mut times = [0u8; 16];
    s.read_exact(&mut times)?;
    let [t0, t1, t2, t3, ..] = times;
    Ok(Chap {
        id,
        start_ms: u64::from(u32::from_be_bytes([t0, t1, t2, t3])),
        // Without a readable title the chapter stays, untitled.
        title: embedded_title(s, major).unwrap_or_default(),
    })
}

/// `CTOC`: element ID, flags (top-level 2, ordered 1), entry count, child element IDs
/// (as many as can be read), embedded frames (not used).
fn toc_frame(s: &mut dyn Source) -> io::Result<Toc> {
    let id = read_cstr(s, MAX_ELEMENT_ID)?;
    let mut head = [0u8; 2];
    s.read_exact(&mut head)?;
    let [flags, count] = head;
    let mut children = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        let Ok(child) = read_cstr(s, MAX_ELEMENT_ID) else {
            break;
        };
        children.push(child);
    }
    Ok(Toc {
        id,
        top_level: flags & 0x02 != 0,
        ordered: flags & 0x01 != 0,
        children,
    })
}

/// The `TIT2` text among the frames embedded in a `CHAP` frame; the others (often
/// pictures) are skipped.
fn embedded_title(s: &mut dyn Source, major: u8) -> io::Result<String> {
    let tag = TagInfo {
        major,
        unsync: false,
    };
    for _ in 0..MAX_FRAMES {
        let mut h = [0u8; 10];
        s.read_exact(&mut h)?;
        let [i0, i1, i2, i3, z0, z1, z2, z3, _, flags] = h;
        let id = [i0, i1, i2, i3];
        if !is_frame_id(&id) {
            break;
        }
        let size = frame_size(major, [z0, z1, z2, z3]);
        if &id == b"TIT2" {
            let mut body = Vec::new();
            Read::take(&mut *s, size.min(TEXT_FRAME_READ)).read_to_end(&mut body)?;
            return Ok(frame_data(&body, tag, flags)
                .map(|data| text_frame(&data))
                .unwrap_or_default());
        }
        s.skip(size)?;
    }
    Ok(String::new())
}

/// The first value of an ID3v2 text frame (encoding byte, then text).
fn text_frame(data: &[u8]) -> String {
    let Some((&encoding, text)) = data.split_first() else {
        return String::new();
    };
    let text = cut(text);
    let first_8bit =
        |b: &[u8]| -> Vec<u8> { b.split(|&c| c == 0).next().unwrap_or_default().to_vec() };
    let first_16bit = |b: &[u8]| -> Vec<u8> {
        let end = b
            .chunks_exact(2)
            .position(|p| p == [0, 0])
            .map_or(b.len() & !1, |i| 2 * i);
        b.get(..end).unwrap_or_default().to_vec()
    };
    match encoding {
        0 => latin1_title(&first_8bit(text)),
        1 => match text {
            [0xFE, 0xFF, rest @ ..] => utf16_title(&first_16bit(rest), true),
            [0xFF, 0xFE, rest @ ..] => utf16_title(&first_16bit(rest), false),
            // No byte-order mark: little-endian, as Windows writers leave it.
            _ => utf16_title(&first_16bit(text), false),
        },
        2 => utf16_title(&first_16bit(text), true),
        3 => utf8_title(&first_8bit(text)),
        _ => String::new(),
    }
}

impl Id3Chapters {
    fn into_chapters(self) -> Vec<Chapter> {
        let Id3Chapters { chaps, tocs } = self;
        let mut chap_index: HashMap<&[u8], usize> = HashMap::new();
        for (i, c) in chaps.iter().enumerate() {
            chap_index.entry(c.id.as_slice()).or_insert(i);
        }
        let mut toc_index: HashMap<&[u8], usize> = HashMap::new();
        for (i, t) in tocs.iter().enumerate() {
            toc_index.entry(t.id.as_slice()).or_insert(i);
        }
        // The top-level table, or failing a flag, one that no other table lists.
        let listed: HashSet<&[u8]> = tocs
            .iter()
            .flat_map(|t| t.children.iter().map(Vec::as_slice))
            .collect();
        let root = tocs
            .iter()
            .position(|t| t.top_level)
            .or_else(|| tocs.iter().position(|t| !listed.contains(t.id.as_slice())));
        let mut order: Vec<usize> = Vec::new();
        let mut used = vec![false; chaps.len()];
        if let Some(root) = root {
            // Depth first through nested tables, each visited once.
            let mut seen = vec![false; tocs.len()];
            let mut stack = vec![(root, 0usize)];
            if let Some(s) = seen.get_mut(root) {
                *s = true;
            }
            while let Some((toc, i)) = stack.pop() {
                let Some(child) = tocs.get(toc).and_then(|t| t.children.get(i)) else {
                    continue;
                };
                stack.push((toc, i + 1));
                if let Some(&c) = chap_index.get(child.as_slice()) {
                    if let Some(u) = used.get_mut(c).filter(|u| !**u) {
                        *u = true;
                        order.push(c);
                    }
                } else if let Some(&sub) = toc_index.get(child.as_slice()) {
                    if let Some(s) = seen.get_mut(sub).filter(|s| !**s) {
                        *s = true;
                        stack.push((sub, 0));
                    }
                }
            }
            if !tocs.get(root).is_some_and(|t| t.ordered) {
                order.sort_by_key(|&i| chaps.get(i).map_or(0, |c| c.start_ms));
            }
        }
        let mut rest: Vec<usize> = (0..chaps.len())
            .filter(|&i| !used.get(i).copied().unwrap_or(true))
            .collect();
        rest.sort_by_key(|&i| chaps.get(i).map_or(0, |c| c.start_ms));
        order.extend(rest);
        let mut chaps: Vec<Option<Chap>> = chaps.into_iter().map(Some).collect();
        order
            .into_iter()
            .filter_map(|i| chaps.get_mut(i)?.take())
            .map(|c| Chapter {
                start_ms: c.start_ms,
                title: c.title,
            })
            .collect()
    }
}

/// End of the ID3v2 tag at the start of `r` (`None` when there is none).
fn id3_end<R: Read + Seek>(r: &mut R) -> io::Result<Option<u64>> {
    r.seek(SeekFrom::Start(0))?;
    let mut h = [0u8; 10];
    if r.read_exact(&mut h).is_err() {
        return Ok(None);
    }
    let [i, d, three, _, _, flags, s0, s1, s2, s3] = h;
    if [i, d, three] != *b"ID3" {
        return Ok(None);
    }
    let footer = if flags & 0x10 != 0 { 10 } else { 0 };
    Ok(Some(10 + u64::from(synchsafe(&[s0, s1, s2, s3])) + footer))
}

// ---------------------------------------------------------------------------------
// Vorbis comments

/// Chapters gathered from `CHAPTERnnn` and `CHAPTERnnnNAME` comments, by number.
#[derive(Default)]
struct CommentChapters {
    by_number: BTreeMap<u64, (Option<u64>, Option<String>)>,
}

impl CommentChapters {
    /// Takes one comment (key and raw value); the first value of a key wins.
    fn add(&mut self, key: &[u8], value: &[u8]) {
        let Some((number, is_name)) = chapter_key(key) else {
            return;
        };
        if self.by_number.len() >= MAX_CHAPTERS && !self.by_number.contains_key(&number) {
            return;
        }
        let entry = self.by_number.entry(number).or_default();
        let value = String::from_utf8_lossy(cut(value));
        if is_name {
            if entry.1.is_none() {
                entry.1 = Some(title(&value));
            }
        } else if entry.0.is_none() {
            entry.0 = parse_time(&value);
        }
    }

    /// The chapters with a valid time, by number.
    fn into_chapters(self) -> Vec<Chapter> {
        self.by_number
            .into_values()
            .filter_map(|(start, name)| {
                Some(Chapter {
                    start_ms: start?,
                    title: name.unwrap_or_default(),
                })
            })
            .collect()
    }
}

/// `CHAPTER` + digits (+ `NAME`), in any case: the chapter number and whether the key
/// names the title.
fn chapter_key(key: &[u8]) -> Option<(u64, bool)> {
    let prefix = key.get(..7)?;
    if !prefix.eq_ignore_ascii_case(b"CHAPTER") {
        return None;
    }
    let rest = key.get(7..)?;
    let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let (number, suffix) = rest.split_at(digits);
    let number = std::str::from_utf8(number).ok()?.parse().ok()?;
    if suffix.is_empty() {
        Some((number, false))
    } else if suffix.eq_ignore_ascii_case(b"NAME") {
        Some((number, true))
    } else {
        None
    }
}

/// Chapters of `KEY=value` comments (`CHAPTER001=00:01:02.500`, `CHAPTER001NAME=…`;
/// any number of digits, keys in any case), in chapter number order; numbers without a
/// valid time are left out. Not normalized.
pub fn parse_vorbis_chapters<'a, I>(comments: I) -> Vec<Chapter>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut found = CommentChapters::default();
    for (key, value) in comments {
        found.add(key.as_bytes(), value.as_bytes());
    }
    found.into_chapters()
}

/// Milliseconds of a chapter time: `HH:MM:SS.mmm`, also `H:MM:SS`, `MM:SS` and plain
/// seconds, with any number of fraction digits (after `.` or `,`; beyond milliseconds
/// they are cut).
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let (whole, fraction) = s.split_once(['.', ',']).unwrap_or((s, ""));
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parts: Vec<&str> = whole.split(':').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut seconds: u64 = 0;
    for part in parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        seconds = seconds.checked_mul(60)?.checked_add(part.parse().ok()?)?;
    }
    let ms = fraction
        .bytes()
        .chain(std::iter::repeat(b'0'))
        .take(3)
        .fold(0, |acc, b| acc * 10 + u64::from(b - b'0'));
    seconds.checked_mul(1000)?.checked_add(ms)
}

fn read_le32<S: Read>(s: &mut S) -> io::Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

/// Reads a Vorbis comment block (vendor, count, `KEY=value` items), keeping the
/// chapter comments; other items are skipped without being loaded.
fn vorbis_comments<S: Source>(s: &mut S, out: &mut CommentChapters) -> io::Result<()> {
    let vendor = read_le32(s)?;
    s.skip(u64::from(vendor))?;
    let count = read_le32(s)?;
    for _ in 0..count {
        let len = u64::from(read_le32(s)?);
        let mut buf = [0u8; KEY_PEEK];
        let n = usize::try_from(len).unwrap_or(usize::MAX).min(KEY_PEEK);
        let head = buf.get_mut(..n).ok_or_else(invalid)?;
        s.read_exact(head)?;
        let rest = len - n as u64;
        let head = buf.get(..n).unwrap_or_default();
        let key = head
            .iter()
            .position(|&c| c == b'=')
            .and_then(|eq| Some((head.get(..eq)?, head.get(eq + 1..)?)))
            .filter(|(key, _)| chapter_key(key).is_some());
        let Some((key, start)) = key else {
            s.skip(rest)?;
            continue;
        };
        let more = rest.min(TITLE_INPUT as u64);
        let mut value = start.to_vec();
        let at = value.len();
        value.resize(at + more as usize, 0);
        s.read_exact(value.get_mut(at..).unwrap_or_default())?;
        s.skip(rest - more)?;
        out.add(key, &value);
    }
    Ok(())
}

// ---------------------------------------------------------------------------------
// FLAC

/// Chapters in the Vorbis comments of a FLAC file in `r` (from its start; a leading
/// ID3v2 tag is skipped). In chapter number order, not normalized.
pub fn parse_flac<R: Read + Seek>(r: &mut R) -> Vec<Chapter> {
    let mut found = CommentChapters::default();
    let _ = flac_comments(r, &mut found);
    found.into_chapters()
}

fn flac_comments<R: Read + Seek>(r: &mut R, out: &mut CommentChapters) -> io::Result<()> {
    let start = id3_end(r)?.unwrap_or(0);
    r.seek(SeekFrom::Start(start))?;
    let mut marker = [0u8; 4];
    r.read_exact(&mut marker)?;
    if &marker != b"fLaC" {
        return Ok(());
    }
    for _ in 0..MAX_BLOCKS {
        let mut h = [0u8; 4];
        r.read_exact(&mut h)?;
        let [flags, l0, l1, l2] = h;
        let len = u32::from_be_bytes([0, l0, l1, l2]);
        if flags & 0x7F == 4 {
            let mut block = Limited {
                inner: Seeking(&mut *r),
                left: u64::from(len),
            };
            return vorbis_comments(&mut block, out);
        }
        if flags & 0x80 != 0 {
            break;
        }
        skip_ahead(r, u64::from(len))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------
// Ogg

/// Codecs whose second Ogg packet holds Vorbis comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Vorbis,
    Opus,
    Flac,
    Speex,
}

fn codec_of(head: &[u8]) -> Option<Codec> {
    if head.starts_with(b"\x01vorbis") {
        Some(Codec::Vorbis)
    } else if head.starts_with(b"OpusHead") {
        Some(Codec::Opus)
    } else if head.starts_with(b"\x7fFLAC") {
        Some(Codec::Flac)
    } else if head.starts_with(b"Speex   ") {
        Some(Codec::Speex)
    } else {
        None
    }
}

/// An Ogg page header and its lacing values.
struct Page {
    flags: u8,
    serial: u32,
    lacing: [u8; 255],
    segments: usize,
}

impl Page {
    fn read<R: Read>(r: &mut R) -> io::Result<Page> {
        let mut h = [0u8; 27];
        r.read_exact(&mut h)?;
        let [o, g1, g2, s, version, flags, _, _, _, _, _, _, _, _, s0, s1, s2, s3, .., segments] =
            h;
        if [o, g1, g2, s] != *b"OggS" || version != 0 {
            return Err(invalid());
        }
        let segments = usize::from(segments);
        let mut lacing = [0u8; 255];
        r.read_exact(lacing.get_mut(..segments).ok_or_else(invalid)?)?;
        Ok(Page {
            flags,
            serial: u32::from_le_bytes([s0, s1, s2, s3]),
            lacing,
            segments,
        })
    }

    fn body_len(&self) -> u64 {
        let lacing = self.lacing.get(..self.segments).unwrap_or_default();
        lacing.iter().map(|&l| u64::from(l)).sum()
    }
}

/// Chapters in the comment header of the first Vorbis, Opus, FLAC or Speex stream of
/// an Ogg file in `r` (from its start). In chapter number order, not normalized.
pub fn parse_ogg<R: Read + Seek>(r: &mut R) -> Vec<Chapter> {
    let mut found = CommentChapters::default();
    let _ = ogg_comments(r, &mut found);
    found.into_chapters()
}

fn ogg_comments<R: Read + Seek>(r: &mut R, out: &mut CommentChapters) -> io::Result<()> {
    let Some((serial, codec)) = ogg_stream(r)? else {
        return Ok(());
    };
    r.seek(SeekFrom::Start(0))?;
    let mut packets = OggPackets {
        r,
        serial,
        lacing: [0; 255],
        segments: 0,
        next: 0,
        left: 0,
        last: false,
        pending: 0,
        pages: 0,
    };
    // The identification header, then the comment header.
    packets.finish()?;
    let magic: &[u8] = match codec {
        Codec::Vorbis => b"\x03vorbis",
        Codec::Opus => b"OpusTags",
        Codec::Flac | Codec::Speex => b"",
    };
    let mut head = [0u8; 8];
    let head = head.get_mut(..magic.len()).ok_or_else(invalid)?;
    packets.read_exact(head)?;
    if head != magic {
        return Ok(());
    }
    if codec == Codec::Flac {
        // A metadata block header: VORBIS_COMMENT (type 4).
        let mut block = [0u8; 4];
        packets.read_exact(&mut block)?;
        if block[0] & 0x7F != 4 {
            return Ok(());
        }
    }
    vorbis_comments(&mut packets, out)
}

/// Serial number and codec of the first known stream among the beginning-of-stream
/// pages that open the file.
fn ogg_stream<R: Read + Seek>(r: &mut R) -> io::Result<Option<(u32, Codec)>> {
    let mut pos = 0u64;
    for _ in 0..64 {
        r.seek(SeekFrom::Start(pos))?;
        let page = Page::read(r)?;
        if page.flags & 0x02 == 0 {
            return Ok(None);
        }
        let body = page.body_len();
        let mut head = [0u8; 8];
        let n = usize::try_from(body.min(8)).unwrap_or(0);
        let head = head.get_mut(..n).ok_or_else(invalid)?;
        r.read_exact(head)?;
        if let Some(codec) = codec_of(head) {
            return Ok(Some((page.serial, codec)));
        }
        pos = r.stream_position()? - n as u64 + body;
    }
    Ok(None)
}

/// The packets of one logical Ogg stream as a byte stream: reads stop at the end of
/// the current packet; [`OggPackets::finish`] moves on to the next.
struct OggPackets<'a, R> {
    r: &'a mut R,
    serial: u32,
    lacing: [u8; 255],
    segments: usize,
    /// Next lacing value of the current page.
    next: usize,
    /// Bytes left in the current segment.
    left: usize,
    /// The current segment ends the packet.
    last: bool,
    /// Bytes skipped but not yet passed in `r`: the skips up to the next read add up
    /// to one seek.
    pending: u64,
    pages: u32,
}

impl<R: Read + Seek> OggPackets<'_, R> {
    /// Moves to the next segment of the current packet; false at its end.
    fn advance(&mut self) -> io::Result<bool> {
        if self.last {
            return Ok(false);
        }
        while self.next >= self.segments {
            self.load_page()?;
        }
        let len = self.lacing.get(self.next).copied().unwrap_or(0);
        self.next += 1;
        self.left = usize::from(len);
        self.last = len < 255;
        Ok(true)
    }

    /// Reads up to the next page of this stream, skipping the pages of others.
    fn load_page(&mut self) -> io::Result<()> {
        loop {
            if self.pages >= MAX_PAGES {
                return Err(invalid());
            }
            self.pages += 1;
            self.catch_up()?;
            let page = Page::read(self.r)?;
            if page.serial == self.serial {
                self.lacing = page.lacing;
                self.segments = page.segments;
                self.next = 0;
                return Ok(());
            }
            self.pending += page.body_len();
        }
    }

    /// Passes the bytes skipped so far.
    fn catch_up(&mut self) -> io::Result<()> {
        let n = std::mem::take(&mut self.pending);
        skip_ahead(self.r, n)
    }

    /// Skips the rest of the current packet; reading continues with the next one.
    fn finish(&mut self) -> io::Result<()> {
        loop {
            self.pending += self.left as u64;
            self.left = 0;
            if !self.advance()? {
                break;
            }
        }
        self.last = false;
        Ok(())
    }
}

impl<R: Read + Seek> Read for OggPackets<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.left == 0 {
            if !self.advance()? {
                return Ok(0);
            }
        }
        self.catch_up()?;
        let n = buf.len().min(self.left);
        let got = self.r.read(buf.get_mut(..n).unwrap_or_default())?;
        if got == 0 {
            return Err(eof());
        }
        self.left -= got;
        Ok(got)
    }
}

impl<R: Read + Seek> Source for OggPackets<'_, R> {
    fn skip(&mut self, mut n: u64) -> io::Result<()> {
        while n > 0 {
            while self.left == 0 {
                if !self.advance()? {
                    return Err(eof());
                }
            }
            let step = n.min(self.left as u64);
            self.pending += step;
            self.left -= step as usize;
            n -= step;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// A reader that hands out at most `step` bytes per read.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(buf.len()).min(self.data.len());
            let (head, rest) = self.data.split_at(n);
            buf[..n].copy_from_slice(head);
            self.data = rest;
            Ok(n)
        }
    }

    fn words(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    #[test]
    fn unsync_stream_matches_buffer_at_any_read_size() {
        let data = [
            0xFF, 0x00, 0x00, 0xFF, 0x00, 0xFF, 0xFF, 0x00, 0xE0, 0x00, 0xFF, 0x00,
        ];
        let expected = deunsync(&data);
        assert_eq!(expected, [0xFF, 0x00, 0xFF, 0xFF, 0xFF, 0xE0, 0x00, 0xFF]);
        for step in 1..=data.len() {
            for buf_len in 1..=data.len() {
                let mut u = Unsync {
                    inner: Trickle { data: &data, step },
                    after_ff: false,
                };
                let mut out = Vec::new();
                let mut buf = vec![0u8; buf_len];
                loop {
                    let n = u.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    out.extend_from_slice(&buf[..n]);
                }
                assert_eq!(out, expected, "step {step}, buffer {buf_len}");
            }
        }
        let mut u = Unsync {
            inner: Trickle {
                data: &data,
                step: 3,
            },
            after_ff: false,
        };
        u.skip(5).unwrap();
        let mut rest = Vec::new();
        u.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, expected[5..]);
        assert!(u.skip(1).is_err());
    }

    #[test]
    fn compact_sample_sizes() {
        // stz2: version and flags, three reserved bytes, field size, count, entries.
        let stz2 = |field: u8, count: u32, data: &[u8]| {
            let mut b = vec![0, 0, 0, 0, 0, 0, 0, field];
            b.extend_from_slice(&count.to_be_bytes());
            b.extend_from_slice(data);
            b
        };
        assert_eq!(sample_sizes(&[], &stz2(4, 3, &[0x12, 0x30])), [1, 2, 3]);
        assert_eq!(sample_sizes(&[], &stz2(8, 2, &[7, 200])), [7, 200]);
        assert_eq!(sample_sizes(&[], &stz2(16, 2, &[1, 0, 0, 9])), [256, 9]);
        assert!(sample_sizes(&[], &stz2(12, 2, &[1, 2, 3])).is_empty());
        // stsz wins; here one size for all samples.
        let stsz = words(&[0, 5, 3]);
        assert_eq!(sample_sizes(&stsz, &stz2(8, 1, &[1])), [5, 5, 5]);
    }

    #[test]
    fn samples_are_placed_in_chunks_by_runs() {
        // Chunks 1 and 2 hold two samples each, chunk 3 on three each.
        let stsc = [words(&[0, 2]), words(&[1, 2, 1, 3, 3, 1])].concat();
        let sizes = [10, 20, 30, 40, 50, 60, 70, 80];
        assert_eq!(
            sample_offsets(&stsc, &[1000, 2000, 3000], &sizes),
            [1000, 1010, 2000, 2030, 3000, 3050, 3110]
        );
        // Without stsc every chunk holds one sample.
        assert_eq!(sample_offsets(&[], &[5, 9], &sizes), [5, 9]);
    }

    #[test]
    fn text_frame_encodings() {
        assert_eq!(text_frame(b"\x00Caf\xe9\x00second"), "Café");
        assert_eq!(text_frame(b"\x03Gr\xc3\xbc\xc3\x9fe\x00x"), "Grüße");
        let bom = [1, 0xFE, 0xFF, 0, b'h', 0, b'i', 0, 0, 0, b'x'];
        assert_eq!(text_frame(&bom), "hi");
        // No byte-order mark: little-endian.
        assert_eq!(text_frame(&[1, b'h', 0, b'i', 0]), "hi");
        assert_eq!(text_frame(&[2, 0, b'o', 0, b'k']), "ok");
        assert_eq!(text_frame(&[9, b'x']), "");
        assert_eq!(text_frame(&[]), "");
    }

    #[test]
    fn element_ids_are_bounded() {
        let mut ok = Cursor::new(b"abc\0rest".to_vec());
        assert_eq!(read_cstr(&mut Seeking(&mut ok), 3).unwrap(), b"abc");
        let mut long = Cursor::new(b"abcd\0".to_vec());
        assert!(read_cstr(&mut Seeking(&mut long), 3).is_err());
        let mut open = Cursor::new(b"ab".to_vec());
        assert!(read_cstr(&mut Seeking(&mut open), 3).is_err());
    }

    #[test]
    fn limited_sources_stop_at_their_end() {
        let mut c = Cursor::new((0u8..100).collect::<Vec<u8>>());
        let mut l = Limited {
            inner: Seeking(&mut c),
            left: 10,
        };
        l.skip(4).unwrap();
        let mut buf = [0u8; 20];
        assert_eq!(l.read(&mut buf).unwrap(), 6);
        assert_eq!(buf[..6], [4, 5, 6, 7, 8, 9]);
        assert_eq!(l.read(&mut buf).unwrap(), 0);
        assert!(l.skip(1).is_err());
    }

    #[test]
    fn titles_are_trimmed_and_cut_at_character_boundaries() {
        assert_eq!(title("\0 Intro \0\0"), "Intro");
        let cut_title = title(&"€".repeat(400));
        assert_eq!(cut_title.len(), MAX_TITLE_BYTES - MAX_TITLE_BYTES % 3);
        assert!(cut_title.chars().all(|c| c == '€'));
        assert_eq!(utf16_title(&[0x3D, 0xD8, 0x00, 0xDE], false), "😀");
        assert_eq!(utf16_title(&[0x3D, 0xD8, b'a', 0], false), "\u{FFFD}a");
    }
}
