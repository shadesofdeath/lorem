//! Lyrics stored in the audio file's tags (README §13.1 step 1, §13.4 "Embed in
//! tags"). Blocking file I/O: call it from a worker thread (reading: the lyrics
//! worker; writing: the tag writer thread, which defers writes to the playing
//! file, README §11).
//!
//! **Reading** follows §13.1: an ID3v2 `SYLT` frame (synchronised lyrics) wins;
//! otherwise the text fields — `USLT` (ID3v2), `LYRICS` / `UNSYNCEDLYRICS`
//! (Vorbis comments), `©lyr` (MP4), `Lyrics` (APE) — are used, and a text in LRC
//! format ([`lrc::is_lrc`]) counts as synced; within a tag the first synced
//! candidate wins, else the first plain one. The format's primary tag decides
//! when it has lyrics, other tags are only a fallback (so what [`write`] stores
//! is what [`read`] finds). Tags read: ID3v2 in MP3/WAV/AIFF/AAC, APE in
//! APE/MP3/Musepack/WavPack, Vorbis comments in FLAC/Ogg/Opus/Speex, MP4
//! `ilst`; a tag a format only carries read-only (ID3v2 in FLAC) is ignored.
//!
//! `SYLT` frames are decoded here (lofty keeps them as binary frames, and its
//! own parser panics on UTF-16 frames whose description has no BOM).
//! Millisecond and MPEG-frame timestamps are understood; content types 0–2
//! (other, lyrics, transcription) count as lyrics, type 1 preferred. Entries
//! that start with a line break begin a new line and the others continue it as
//! timed words (karaoke style); without any line break every entry is a line.
//!
//! **Writing** uses lofty only where lofty 0.21.1 writes safely: ID3v2 in
//! MP3/WAV/AIFF, Vorbis comments in Ogg Vorbis/Opus/Speex and MP4 files that
//! already have an `ilst` atom (when lofty has to create `udta`/`meta` it does
//! not update the chunk offsets). FLAC goes through the tags module's own FLAC
//! writer (lofty can damage the first audio frame): the Vorbis comment block is
//! rewritten with the new `LYRICS`. Everything else — APE-tagged formats, AAC,
//! MP4 without `ilst` — is `unsupported format`; ID3v1 is never written. The primary tag's lyrics are replaced; every other field, picture
//! and tag is kept. ID3v2 is edited frame by frame in its original version (2.3
//! stays 2.3): all `USLT` / `SYLT` frames are replaced by one `USLT` (language
//! `XXX`, empty description) and, for synced lyrics, one `SYLT` (UTF-16,
//! milliseconds, content type "lyrics"; word timings of enhanced LRC are kept
//! as karaoke entries). Vorbis comments get `LYRICS` (and lose
//! `UNSYNCEDLYRICS`), MP4 gets `©lyr`.

use std::borrow::Cow;
use std::fs::File;
use std::io;
use std::path::Path;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::error::{ErrorKind, LoftyError};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::id3::v2::{
    BinaryFrame, Frame, FrameId, Id3v2Tag, Id3v2Version, UnsynchronizedTextFrame,
};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mpeg::MpegFile;
use lofty::prelude::{ItemKey, TagExt};
use lofty::probe::Probe;
use lofty::tag::{Tag, TagType};
use lofty::TextEncoding;

use super::lrc::{self, LyricLine, Lyrics, Word};
use crate::t;

/// Lyrics found in a file's tags.
#[derive(Debug, Clone, PartialEq)]
pub struct Embedded {
    /// From `SYLT`, or a text field in LRC format.
    pub synced: bool,
    /// Parsed lines (with times when synced).
    pub lyrics: Lyrics,
    /// The text: the field's content, or for `SYLT` the lines as LRC.
    pub text: String,
}

const SYLT: &str = "SYLT";
const USLT: &str = "USLT";
/// Vorbis / APE field names for unsynchronised lyrics besides `LYRICS`.
const UNSYNCED_KEYS: [&str; 2] = ["UNSYNCEDLYRICS", "UNSYNCED LYRICS"];
/// `unsupported format` in the interface language (§18).
fn unsupported() -> &'static str {
    t!("lyrics_msg.unsupported_format")
}

/// Reads the embedded lyrics of `path` (README §13.1 order, see the module
/// docs). `None` when there are none or the file cannot be read.
pub fn read(path: &Path) -> Option<Embedded> {
    let probe = Probe::open(path)
        .ok()?
        .options(ParseOptions::new().read_cover_art(false))
        .guess_file_type()
        .ok()?;
    let file_type = probe.file_type()?;
    let mut tagged = probe.read().ok()?;
    let sample_rate = tagged.properties().sample_rate().unwrap_or(0);
    let primary = file_type.primary_tag_type();
    let mut types: Vec<TagType> = tagged
        .tags()
        .iter()
        .map(Tag::tag_type)
        .filter(|&t| readable(file_type, t))
        .collect();
    types.sort_by_key(|&t| t != primary);
    types
        .into_iter()
        .find_map(|tag_type| from_tag(tagged.remove(tag_type)?, sample_rate))
}

/// The lyrics of one tag: a `SYLT` frame (content type "lyrics" first), else
/// the first text field in LRC format, else the first text field.
fn from_tag(tag: Tag, sample_rate: u32) -> Option<Embedded> {
    let mut sylt: Vec<(u8, Lyrics)> = Vec::new();
    let mut texts: Vec<String> = Vec::new();
    if tag.tag_type() == TagType::Id3v2 {
        let id3 = Id3v2Tag::from(tag);
        for frame in &id3 {
            if let Frame::Binary(binary) = frame {
                if binary.id().as_str() == SYLT {
                    sylt.extend(sylt_lyrics(&binary.data, sample_rate));
                }
            }
        }
        for uslt in id3.unsync_text() {
            push_text(&mut texts, &uslt.content);
        }
    } else {
        for text in tag.get_strings(&ItemKey::Lyrics) {
            push_text(&mut texts, text);
        }
        for item in tag.items() {
            if let ItemKey::Unknown(name) = item.key() {
                if is_unsynced_key(name) {
                    if let Some(text) = item.value().text() {
                        push_text(&mut texts, text);
                    }
                }
            }
        }
    }

    let first = |found: bool| found.then_some(0);
    if let Some(i) = sylt
        .iter()
        .position(|(content_type, _)| *content_type == 1)
        .or_else(|| first(!sylt.is_empty()))
    {
        let (_, lyrics) = sylt.swap_remove(i);
        let text = lrc::to_lrc_string(&lyrics, 0);
        return Some(Embedded {
            synced: true,
            lyrics,
            text,
        });
    }
    let chosen = texts
        .iter()
        .position(|t| lrc::is_lrc(t))
        .or_else(|| first(!texts.is_empty()))?;
    let text = texts.swap_remove(chosen);
    let lyrics = lrc::parse(&text);
    Some(Embedded {
        synced: lyrics.synced,
        lyrics,
        text,
    })
}

/// Embeds lyrics in `path` (README §13.4 "Embed in tags"): `synced` writes
/// `lyrics` as LRC text (its `meta.offset_ms` included as `[offset:]`) plus an
/// ID3v2 `SYLT` frame with the offset applied to the times; otherwise
/// `plain_text` is written (or, if it is blank, the lines of `lyrics`). An
/// empty text removes the embedded lyrics. Line ends become LF.
///
/// Errors are short reasons for `Cannot write tags: <file> (<reason>)`:
/// `file not found`, `file is read-only`, `access denied`, `file in use`,
/// `disk full`, `unsupported format` (see the module docs), `unreadable tags`,
/// `write error`.
pub fn write(path: &Path, lyrics: &Lyrics, synced: bool, plain_text: &str) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| io_reason(&e).to_string())?;
    if meta.is_dir() {
        return Err(unsupported().into());
    }
    if meta.permissions().readonly() {
        return Err(t!("lyrics_msg.file_read_only").into());
    }
    let synced = synced && lyrics.synced;
    let raw = if synced {
        lrc::to_lrc_string(lyrics, lyrics.meta.offset_ms)
    } else if !plain_text.trim().is_empty() {
        plain_text.to_string()
    } else {
        lyrics
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_end();

    let probe = Probe::open(path)
        .map_err(|e| lofty_reason(&e))?
        .guess_file_type()
        .map_err(|e| io_reason(&e).to_string())?;
    let file_type = probe.file_type().ok_or_else(unsupported)?;
    if file_type == FileType::Flac {
        return write_flac(path, text);
    }
    let tag_type = writable_tag(file_type).ok_or_else(unsupported)?;
    if tag_type == TagType::Id3v2 {
        return write_id3v2(path, file_type, text, synced.then_some(lyrics));
    }
    let mut tagged = probe.read().map_err(|e| lofty_reason(&e))?;
    let existing = tagged.remove(tag_type);
    if tag_type == TagType::Mp4Ilst && existing.is_none() {
        return Err(unsupported().into());
    }
    let mut tag = existing.unwrap_or_else(|| Tag::new(tag_type));
    tag.remove_key(&ItemKey::Lyrics);
    tag.retain(|item| !matches!(item.key(), ItemKey::Unknown(k) if is_unsynced_key(k)));
    if !text.is_empty() && !tag.insert_text(ItemKey::Lyrics, text.to_string()) {
        return Err(unsupported().into());
    }
    tag.save_to_path(path, WriteOptions::default())
        .map_err(|e| lofty_reason(&e))
}

/// FLAC: the Vorbis comment block is rewritten by the tags module's own FLAC
/// writer (lofty 0.21.1 can damage the first audio frame); `LYRICS` replaces
/// every lyrics comment, the other comments, pictures and audio stay as they are.
fn write_flac(path: &Path, text: &str) -> Result<(), String> {
    let mut file = File::open(path).map_err(|e| io_reason(&e).to_string())?;
    let opts = ParseOptions::new().read_properties(false);
    let mut flac =
        lofty::flac::FlacFile::read_from(&mut file, opts).map_err(|e| lofty_reason(&e))?;
    drop(file);
    let mut vc = flac.remove_vorbis_comments().unwrap_or_default();
    for key in ["LYRICS"].iter().chain(UNSYNCED_KEYS.iter()) {
        let _ = vc.remove(key).count();
    }
    if !text.is_empty() {
        vc.push("LYRICS".to_string(), text.to_string());
    }
    crate::tags::flac::write_comments(path, &vc).map_err(|e| io_reason(&e).to_string())
}

/// Tag types whose lyrics are read in files of `file_type`.
fn readable(file_type: FileType, tag_type: TagType) -> bool {
    use FileType as F;
    match tag_type {
        TagType::Id3v2 => matches!(file_type, F::Aac | F::Aiff | F::Mpeg | F::Wav),
        TagType::Ape => matches!(file_type, F::Ape | F::Mpeg | F::Mpc | F::WavPack),
        TagType::VorbisComments => matches!(file_type, F::Flac | F::Opus | F::Speex | F::Vorbis),
        TagType::Mp4Ilst => matches!(file_type, F::Mp4),
        _ => false,
    }
}

/// The tag lyrics are written to in files of `file_type` (only where lofty
/// 0.21.1 writes safely, see the module docs); always the primary tag.
fn writable_tag(file_type: FileType) -> Option<TagType> {
    use FileType as F;
    match file_type {
        F::Mpeg | F::Wav | F::Aiff => Some(TagType::Id3v2),
        F::Vorbis | F::Opus | F::Speex => Some(TagType::VorbisComments),
        F::Mp4 => Some(TagType::Mp4Ilst),
        _ => None,
    }
}

fn is_unsynced_key(name: &str) -> bool {
    UNSYNCED_KEYS
        .iter()
        .any(|k| k.eq_ignore_ascii_case(name.trim()))
}

fn push_text(texts: &mut Vec<String>, text: &str) {
    if !text.trim().is_empty() {
        texts.push(text.to_string());
    }
}

// -- ID3v2 ----------------------------------------------------------------------------

fn frame_id(id: &'static str) -> FrameId<'static> {
    FrameId::Valid(Cow::Borrowed(id))
}

/// Replaces the lyrics frames of the file's ID3v2 tag (created if missing).
fn write_id3v2(
    path: &Path,
    file_type: FileType,
    text: &str,
    synced: Option<&Lyrics>,
) -> Result<(), String> {
    let mut id3 = read_id3v2(path, file_type)?.unwrap_or_default();
    let v23 = id3.original_version() == Id3v2Version::V3;
    id3.remove(&frame_id(USLT)).for_each(drop);
    id3.remove(&frame_id(SYLT)).for_each(drop);
    if !text.is_empty() {
        id3.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
            TextEncoding::UTF8,
            *b"XXX",
            String::new(),
            text.to_string(),
        )));
        if let Some(data) = synced.and_then(sylt_bytes) {
            id3.insert(Frame::Binary(BinaryFrame::new(frame_id(SYLT), data)));
        }
    }
    protect_pictures(&mut id3);
    id3.save_to_path(path, WriteOptions::default().use_id3v23(v23))
        .map_err(|e| lofty_reason(&e))
}

/// lofty 0.21 writes the empty description of an `APIC` frame as one 0 byte
/// whatever the text encoding, which corrupts UTF-16 frames (and, in ID3v2.3,
/// UTF-8 ones, which it turns into UTF-16): the picture becomes unreadable.
/// An empty description needs no encoding, so such frames are switched to
/// Latin-1 before saving (they move to the end of the tag).
fn protect_pictures(id3: &mut Id3v2Tag) {
    let pictures: Vec<Frame<'static>> = id3.remove(&frame_id("APIC")).collect();
    for mut frame in pictures {
        if let Frame::Picture(apic) = &mut frame {
            if apic.picture.description().is_none_or(str::is_empty) {
                apic.encoding = TextEncoding::Latin1;
            }
        }
        id3.insert(frame);
    }
}

/// The file's ID3v2 tag with every frame as stored (the generic tag view would
/// rewrite frames it understands).
fn read_id3v2(path: &Path, file_type: FileType) -> Result<Option<Id3v2Tag>, String> {
    let mut file = File::open(path).map_err(|e| io_reason(&e).to_string())?;
    let options = ParseOptions::new().read_properties(false);
    let tag = match file_type {
        FileType::Mpeg => MpegFile::read_from(&mut file, options).map(|mut f| f.remove_id3v2()),
        FileType::Wav => WavFile::read_from(&mut file, options).map(|mut f| f.remove_id3v2()),
        FileType::Aiff => AiffFile::read_from(&mut file, options).map(|mut f| f.remove_id3v2()),
        _ => return Err(unsupported().into()),
    };
    tag.map_err(|e| lofty_reason(&e))
}

// -- SYLT -------------------------------------------------------------------------------

/// A decoded `SYLT` frame.
struct SyltFrame {
    /// 1 = MPEG frames, 2 = milliseconds.
    timestamp_format: u8,
    content_type: u8,
    entries: Vec<(u32, String)>,
}

/// Content type and lines of a `SYLT` frame that holds lyrics.
fn sylt_lyrics(data: &[u8], sample_rate: u32) -> Option<(u8, Lyrics)> {
    let frame = parse_sylt(data)?;
    if frame.content_type > 2 {
        return None;
    }
    let to_ms = |t: u32| -> Option<u32> {
        match frame.timestamp_format {
            2 => Some(t),
            1 if sample_rate > 0 => {
                // Samples per MPEG audio frame: 1152 (MPEG-1), 576 (MPEG-2/2.5 layer III).
                let per_frame: u64 = if sample_rate >= 32_000 { 1152 } else { 576 };
                u32::try_from(u64::from(t) * per_frame * 1000 / u64::from(sample_rate)).ok()
            }
            _ => None,
        }
    };
    let mut entries = Vec::with_capacity(frame.entries.len());
    for (t, text) in frame.entries {
        entries.push((to_ms(t)?, text));
    }
    let lyrics = sylt_to_lyrics(entries);
    if lyrics.lines.is_empty() {
        return None;
    }
    Some((frame.content_type, lyrics))
}

/// Decodes a `SYLT` frame body (ID3v2.3/2.4 §4.10/§4.9): encoding, language,
/// timestamp format, content type, description, then (text, 32-bit time)
/// pairs. Truncated data ends the list.
fn parse_sylt(data: &[u8]) -> Option<SyltFrame> {
    let (&encoding, rest) = data.split_first()?;
    if encoding > 3 {
        return None;
    }
    let timestamp_format = *rest.get(3)?;
    let content_type = *rest.get(4)?;
    let mut reader = TextReader {
        data: rest.get(5..)?,
        pos: 0,
        encoding,
        little_endian: true,
    };
    reader.string(); // content descriptor
    let mut entries = Vec::new();
    while reader.pos < reader.data.len() {
        let text = reader.string();
        let Some(time) = reader.u32_be() else {
            break;
        };
        entries.push((time, text));
    }
    Some(SyltFrame {
        timestamp_format,
        content_type,
        entries,
    })
}

/// Reads terminated strings of one ID3v2 text encoding.
struct TextReader<'a> {
    data: &'a [u8],
    pos: usize,
    /// 0 Latin-1, 1 UTF-16 with BOM, 2 UTF-16 BE, 3 UTF-8.
    encoding: u8,
    /// Byte order of BOM-less UTF-16 strings: the last BOM seen (LE before any).
    little_endian: bool,
}

impl TextReader<'_> {
    fn string(&mut self) -> String {
        let rest = self.data.get(self.pos..).unwrap_or_default();
        if matches!(self.encoding, 0 | 3) {
            let end = rest.iter().position(|&b| b == 0);
            let bytes = rest.get(..end.unwrap_or(rest.len())).unwrap_or_default();
            self.pos += end.map_or(rest.len(), |e| e + 1);
            return if self.encoding == 0 {
                bytes.iter().map(|&b| char::from(b)).collect()
            } else {
                String::from_utf8_lossy(bytes).into_owned()
            };
        }
        let mut units: Vec<[u8; 2]> = Vec::new();
        let mut consumed = rest.len();
        for (i, pair) in rest.chunks_exact(2).enumerate() {
            if pair == [0, 0] {
                consumed = (i + 1) * 2;
                break;
            }
            units.push([pair[0], pair.get(1).copied().unwrap_or(0)]);
        }
        self.pos += consumed;
        let mut big_endian = self.encoding == 2;
        let mut body = units.as_slice();
        if self.encoding == 1 {
            match body.first() {
                Some([0xFF, 0xFE]) => {
                    self.little_endian = true;
                    body = body.get(1..).unwrap_or_default();
                }
                Some([0xFE, 0xFF]) => {
                    self.little_endian = false;
                    body = body.get(1..).unwrap_or_default();
                }
                _ => {}
            }
            big_endian = !self.little_endian;
        }
        let units = body.iter().map(|&p| {
            if big_endian {
                u16::from_be_bytes(p)
            } else {
                u16::from_le_bytes(p)
            }
        });
        char::decode_utf16(units)
            .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    }

    fn u32_be(&mut self) -> Option<u32> {
        let bytes: [u8; 4] = self.data.get(self.pos..self.pos + 4)?.try_into().ok()?;
        self.pos += 4;
        Some(u32::from_be_bytes(bytes))
    }
}

/// Lines from `SYLT` entries (times in ms), see the module docs.
fn sylt_to_lyrics(entries: Vec<(u32, String)>) -> Lyrics {
    let line_breaks = entries.iter().any(|(_, t)| t.starts_with(['\n', '\r']));
    let mut lines = Vec::new();
    if !line_breaks {
        for (time, text) in entries {
            lines.push(LyricLine {
                time_ms: Some(time),
                text: one_line(&text).trim().to_string(),
                words: Vec::new(),
            });
        }
    } else {
        // (line, number of entries in it)
        let mut current: Option<(LyricLine, usize)> = None;
        for (time, raw) in entries {
            let starts_line = raw.starts_with(['\n', '\r']);
            let chunk = one_line(raw.trim_start_matches(['\n', '\r']));
            if starts_line || current.is_none() {
                if let Some(done) = current.take() {
                    lines.push(finish_line(done));
                }
                current = Some((
                    LyricLine {
                        time_ms: Some(time),
                        text: String::new(),
                        words: Vec::new(),
                    },
                    0,
                ));
            }
            if let Some((line, count)) = current.as_mut() {
                *count += 1;
                let start = line.text.len();
                line.text.push_str(&chunk);
                let lead = chunk.len() - chunk.trim_start().len();
                let word_len = chunk.trim().len();
                if word_len > 0 {
                    line.words.push(Word {
                        time_ms: time,
                        start: start + lead,
                        end: start + lead + word_len,
                    });
                }
            }
        }
        if let Some(done) = current.take() {
            lines.push(finish_line(done));
        }
    }
    lines.sort_by_key(|l| l.time_ms);
    Lyrics {
        meta: lrc::LrcMeta::default(),
        lines,
        synced: true,
    }
}

/// Trims a karaoke line; a line made of a single entry carries no word timing.
fn finish_line((mut line, entries): (LyricLine, usize)) -> LyricLine {
    let lead = line.text.len() - line.text.trim_start().len();
    line.text = line.text.trim().to_string();
    if entries <= 1 {
        line.words.clear();
    }
    for word in &mut line.words {
        word.start = word.start.saturating_sub(lead);
        word.end = word.end.saturating_sub(lead).min(line.text.len());
    }
    line
}

fn one_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// A `SYLT` frame body for synced `lyrics` (UTF-16 with BOM so that it is valid
/// in ID3v2.3 and 2.4; times in ms with `meta.offset_ms` applied). Lines with
/// enhanced-LRC words become karaoke entries: a line-break entry at the line
/// time, then one entry per word. `None` without timed lines.
fn sylt_bytes(lyrics: &Lyrics) -> Option<Vec<u8>> {
    let offset = i64::from(lyrics.meta.offset_ms);
    let shift =
        |t: u32| -> u32 { u32::try_from((i64::from(t) - offset).max(0)).unwrap_or(u32::MAX) };
    let timed: Vec<&LyricLine> = lyrics
        .lines
        .iter()
        .filter(|l| l.time_ms.is_some())
        .collect();
    if timed.is_empty() {
        return None;
    }
    let karaoke = timed.iter().any(|l| !l.words.is_empty());
    // UTF-16, language "XXX", milliseconds, lyrics, empty description.
    let mut out = vec![1, b'X', b'X', b'X', 2, 1];
    push_utf16(&mut out, "");
    for line in timed {
        let Some(time) = line.time_ms.map(shift) else {
            continue;
        };
        let text = one_line(&line.text);
        if !karaoke {
            push_entry(&mut out, time, &text);
            continue;
        }
        let Some(first) = line.words.first() else {
            push_entry(&mut out, time, &format!("\n{text}"));
            continue;
        };
        let lead = text.get(..first.start).unwrap_or_default();
        push_entry(&mut out, time, &format!("\n{lead}"));
        for (i, word) in line.words.iter().enumerate() {
            let end = line.words.get(i + 1).map_or(text.len(), |next| next.start);
            let chunk = text.get(word.start..end).unwrap_or_default();
            push_entry(&mut out, shift(word.time_ms), chunk);
        }
    }
    Some(out)
}

fn push_entry(out: &mut Vec<u8>, time: u32, text: &str) {
    push_utf16(out, text);
    out.extend_from_slice(&time.to_be_bytes());
}

fn push_utf16(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0]);
}

// -- Errors -----------------------------------------------------------------------------

// The reasons are in the interface language (§18).

fn io_reason(e: &io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(32 | 33) => return t!("lyrics_msg.file_in_use"),
        Some(39 | 112) => return t!("lyrics_msg.disk_full"),
        Some(19) => return t!("lyrics_msg.file_read_only"),
        _ => {}
    }
    match e.kind() {
        io::ErrorKind::NotFound => t!("error.file_not_found"),
        io::ErrorKind::PermissionDenied => t!("lyrics_msg.access_denied"),
        io::ErrorKind::ReadOnlyFilesystem => t!("lyrics_msg.file_read_only"),
        io::ErrorKind::StorageFull => t!("lyrics_msg.disk_full"),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData => {
            t!("lyrics_msg.unreadable_tags")
        }
        _ => t!("lyrics_msg.write_error"),
    }
}

fn lofty_reason(e: &LoftyError) -> String {
    match e.kind() {
        ErrorKind::UnknownFormat => unsupported(),
        ErrorKind::UnsupportedTag => t!("lyrics_msg.read_only_format"),
        ErrorKind::Io(io) => io_reason(io),
        _ => t!("lyrics_msg.unreadable_tags"),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(out: &mut Vec<u8>, encoding: u8, text: &str, time: u32) {
        match encoding {
            0 => {
                out.extend(text.chars().map(|c| u8::try_from(u32::from(c)).unwrap()));
                out.push(0);
            }
            3 => {
                out.extend_from_slice(text.as_bytes());
                out.push(0);
            }
            1 => push_utf16(out, text),
            _ => {
                for unit in text.encode_utf16() {
                    out.extend_from_slice(&unit.to_be_bytes());
                }
                out.extend_from_slice(&[0, 0]);
            }
        }
        out.extend_from_slice(&time.to_be_bytes());
    }

    fn frame(encoding: u8, format: u8, content: u8, entries: &[(&str, u32)]) -> Vec<u8> {
        let mut out = vec![encoding, b'e', b'n', b'g', format, content];
        match encoding {
            1 => out.extend_from_slice(&[0, 0]), // empty description without BOM
            2 => out.extend_from_slice(&[0, 0]),
            _ => out.push(0),
        }
        for (text, time) in entries {
            entry(&mut out, encoding, text, *time);
        }
        out
    }

    fn texts(l: &Lyrics) -> Vec<(Option<u32>, &str)> {
        l.lines
            .iter()
            .map(|x| (x.time_ms, x.text.as_str()))
            .collect()
    }

    #[test]
    fn sylt_in_every_encoding() {
        for encoding in 0..=3u8 {
            // Latin-1 cannot carry ş/ı.
            let first = if encoding == 0 {
                "Café"
            } else {
                "Işık 🎵"
            };
            let data = frame(encoding, 2, 1, &[(first, 1_000), ("ikinci", 2_500)]);
            let (content, lyrics) = sylt_lyrics(&data, 44_100).expect("lyrics");
            assert_eq!(content, 1);
            assert_eq!(
                texts(&lyrics),
                vec![(Some(1_000), first), (Some(2_500), "ikinci")],
                "encoding {encoding}"
            );
        }
    }

    #[test]
    fn sylt_line_breaks_make_karaoke_words() {
        let data = frame(
            1,
            2,
            1,
            &[
                ("\nSalt ", 12_000),
                ("on ", 12_500),
                ("the", 12_800),
                ("\rsecond line", 19_000),
                ("\n", 25_000),
            ],
        );
        let (_, l) = sylt_lyrics(&data, 0).expect("lyrics");
        assert_eq!(
            texts(&l),
            vec![
                (Some(12_000), "Salt on the"),
                (Some(19_000), "second line"),
                (Some(25_000), "")
            ]
        );
        let words: Vec<(u32, &str)> = l.lines[0]
            .words
            .iter()
            .map(|w| (w.time_ms, &l.lines[0].text[w.start..w.end]))
            .collect();
        assert_eq!(
            words,
            vec![(12_000, "Salt"), (12_500, "on"), (12_800, "the")]
        );
        assert!(l.lines[1].words.is_empty(), "single entry, no word timing");
    }

    #[test]
    fn sylt_mpeg_frames_and_rejections() {
        // 100 frames at 44.1 kHz × 1152 samples = 2612 ms.
        let data = frame(3, 1, 1, &[("x", 100)]);
        assert_eq!(
            sylt_lyrics(&data, 44_100).unwrap().1.lines[0].time_ms,
            Some(2_612)
        );
        assert!(sylt_lyrics(&data, 0).is_none(), "unknown sample rate");
        assert!(sylt_lyrics(&frame(3, 2, 4, &[("event", 1)]), 0).is_none());
        assert!(sylt_lyrics(&frame(3, 2, 1, &[]), 0).is_none());
        assert!(sylt_lyrics(&[3, b'e'], 0).is_none());
        assert!(sylt_lyrics(&[9, b'e', b'n', b'g', 2, 1, 0], 0).is_none());
        // Truncated time: the entry is dropped, earlier ones stay.
        let mut cut = frame(3, 2, 1, &[("a", 5), ("b", 6)]);
        cut.truncate(cut.len() - 2);
        assert_eq!(
            texts(&sylt_lyrics(&cut, 0).unwrap().1),
            vec![(Some(5), "a")]
        );
        // Odd UTF-16 length and a missing terminator never panic.
        assert!(parse_sylt(&[1, b'e', b'n', b'g', 2, 1, 0xFF]).is_some());
        assert!(parse_sylt(&[1, b'e', b'n', b'g', 2, 1, 0xFF, 0xFE, 0x41]).is_some());
    }

    #[test]
    fn sylt_round_trip_line_and_karaoke() {
        let plain = lrc::parse("[00:01.00]one\n[00:02.50]\n[00:03.00]Işık iki\n");
        let data = sylt_bytes(&plain).expect("bytes");
        assert_eq!(&data[..6], &[1, b'X', b'X', b'X', 2, 1]);
        assert_eq!(sylt_lyrics(&data, 0).unwrap().1.lines, plain.lines);

        let karaoke = lrc::parse(
            "[00:12.00]<00:12.00>Salt <00:12.50>on <00:12.80>the <00:13.10>window\n\
             [00:19.00]no words here\n[00:20.00]<00:20.40>late\n",
        );
        let back = sylt_lyrics(&sylt_bytes(&karaoke).unwrap(), 0).unwrap().1;
        assert_eq!(back.lines, karaoke.lines);

        let mut shifted = lrc::parse("[00:01.00]a\n[00:00.20]b\n");
        shifted.meta.offset_ms = 500;
        let back = sylt_lyrics(&sylt_bytes(&shifted).unwrap(), 0).unwrap().1;
        assert_eq!(texts(&back), vec![(Some(0), "b"), (Some(500), "a")]);
        assert!(sylt_bytes(&lrc::parse("plain only")).is_none());
    }
}
