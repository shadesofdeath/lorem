//! Phase 10 preparation: lyrics sources (embedded tags, local files), the lyrics
//! cache and offsets in the library database, the per-host rate limiter and the
//! README §13.1 resolution order against a mock LRCLIB. Every file is generated
//! under the temp folder; nothing touches the network or an audio device.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::id3::v2::{
    AttachedPictureFrame, BinaryFrame, Frame, FrameId, Id3v2Tag, Id3v2Version,
    UnsynchronizedTextFrame,
};
use lofty::iff::wav::WavFile;
use lofty::mpeg::MpegFile;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::{Accessor, TagExt};
use lofty::tag::TagType;
use lofty::TextEncoding;

use lorem::audio::fixtures::{write_wav, write_wav_tagged, InfoTags, Pcm};
use lorem::library::db::Db;
use lorem::lyrics::embedded;
use lorem::lyrics::local::{self, LocalKind};
use lorem::lyrics::lrc::{self, Lyrics};
use lorem::lyrics::resolve::{self, Options, Outcome, Query, Resolution, Source};
use lorem::lyrics::{key, CachedLyrics, LyricsCache};
use lorem::net::http::{Http, MockHttp, NetError, Request};
use lorem::net::limit::{LimitedHttp, ManualClock, RateLimiter};

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;
const SEC: Duration = Duration::from_secs(1);
const GET: &str = "https://lrclib.net/api/get?";
const SEARCH: &str = "https://lrclib.net/api/search?";
const SYNCED: &str = "[00:12.00]Salt on the window\n[00:19.00]\n[00:24.50]Harbour lights are low\n";
const PLAIN: &str = "Salt on the window\n\nHarbour lights are low";
const KARAOKE: &str = "[ar:Northern Static]\n\
    [00:12.00]<00:12.00>Salt <00:12.50>on <00:12.80>the <00:13.10>window\n\
    [00:19.00]\n\
    [00:24.50]Harbour lights are low\n";

// -- Helpers ----------------------------------------------------------------------------

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-lyrics-{tag}-{}", std::process::id()));
        clear_readonly(&dir);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        clear_readonly(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Sets or clears the read-only attribute.
#[allow(clippy::permissions_set_readonly_false)] // Windows: FILE_ATTRIBUTE_READONLY only
fn set_readonly(path: &Path, on: bool) {
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_readonly(on);
    fs::set_permissions(path, perms).expect("set permissions");
}

fn clear_readonly(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            clear_readonly(&path);
        } else if fs::metadata(&path).is_ok_and(|m| m.permissions().readonly()) {
            set_readonly(&path, false);
        }
    }
}

fn silence() -> Vec<f32> {
    vec![0.0; 4_410 * 2]
}

fn silent_wav(path: &Path) {
    write_wav(path, 44_100, 2, Pcm::I16, &silence()).expect("wav");
}

/// 40 silent MPEG-1 layer III frames (128 kbps, 44.1 kHz, joint stereo).
fn silent_mp3(path: &Path) {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x64]);
    let bytes: Vec<u8> = frame.iter().copied().cycle().take(417 * 40).collect();
    fs::write(path, bytes).expect("mp3");
}

/// Stands in for the audio frames of the FLAC fixture.
const FLAC_AUDIO: &[u8] = b"\xFF\xF8 not really FLAC frames";

/// A FLAC file: STREAMINFO (44.1 kHz, stereo, 16 bit, 1 s), a Vorbis comment
/// block with `comments`, a 1 KiB PADDING block, then [`FLAC_AUDIO`].
fn flac_bytes(comments: &[&str]) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    out.extend_from_slice(&[0x00, 0x00, 0x00, 34]);
    out.extend_from_slice(&4096u16.to_be_bytes());
    out.extend_from_slice(&4096u16.to_be_bytes());
    out.extend_from_slice(&[0; 6]);
    let info: u32 = (44_100 << 12) | (1 << 9) | (15 << 4);
    out.extend_from_slice(&info.to_be_bytes());
    out.extend_from_slice(&44_100u32.to_be_bytes());
    out.extend_from_slice(&[0; 16]);
    let mut block = Vec::new();
    let vendor = b"lorem-test";
    block.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    block.extend_from_slice(vendor);
    block.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for comment in comments {
        block.extend_from_slice(&(comment.len() as u32).to_le_bytes());
        block.extend_from_slice(comment.as_bytes());
    }
    out.push(4);
    out.extend_from_slice(&(block.len() as u32).to_be_bytes()[1..]);
    out.extend_from_slice(&block);
    out.extend_from_slice(&[0x81, 0x00, 0x04, 0x00]);
    out.extend_from_slice(&[0; 1024]);
    out.extend_from_slice(FLAC_AUDIO);
    out
}

const COVER: &[u8] = &[0x89, b'P', b'N', b'G', 1, 2, 3];

fn cover(description: Option<String>) -> Picture {
    Picture::new_unchecked(
        PictureType::CoverFront,
        Some(MimeType::Png),
        description,
        COVER.to_vec(),
    )
}

fn wav_id3(path: &Path) -> Id3v2Tag {
    let mut file = fs::File::open(path).expect("open");
    let mut wav = WavFile::read_from(&mut file, ParseOptions::new()).expect("read wav");
    wav.remove_id3v2().expect("id3v2 tag")
}

fn mp3_id3(path: &Path) -> Id3v2Tag {
    let mut file = fs::File::open(path).expect("open");
    let mut mp3 = MpegFile::read_from(&mut file, ParseOptions::new()).expect("read mp3");
    mp3.remove_id3v2().expect("id3v2 tag")
}

fn sylt_frames(tag: &Id3v2Tag) -> usize {
    tag.into_iter()
        .filter(|f| matches!(f, Frame::Binary(b) if b.id().as_str() == "SYLT"))
        .count()
}

/// Data of every `APIC` frame.
fn pictures(tag: &Id3v2Tag) -> Vec<Vec<u8>> {
    tag.into_iter()
        .filter_map(|f| match f {
            Frame::Picture(p) => Some(p.picture.data().to_vec()),
            _ => None,
        })
        .collect()
}

fn times(lyrics: &Lyrics) -> Vec<Option<u32>> {
    lyrics.lines.iter().map(|l| l.time_ms).collect()
}

fn utf16_bom(text: &str, big_endian: bool) -> Vec<u8> {
    let mut out = if big_endian {
        vec![0xFE, 0xFF]
    } else {
        vec![0xFF, 0xFE]
    };
    for unit in text.encode_utf16() {
        let bytes = if big_endian {
            unit.to_be_bytes()
        } else {
            unit.to_le_bytes()
        };
        out.extend_from_slice(&bytes);
    }
    out
}

// -- Embedded lyrics ----------------------------------------------------------------------

#[test]
fn embedded_wav_round_trip_keeps_other_tags_and_version() {
    let t = Temp::new("embed-wav");
    let wav = t.path("song.wav");
    let info = InfoTags {
        title: "Info Title".into(),
        artist: "Info Artist".into(),
        ..InfoTags::default()
    };
    write_wav_tagged(&wav, 44_100, 2, Pcm::I16, &silence(), &info).expect("wav");
    let mut id3 = Id3v2Tag::default();
    id3.set_title("Harbour Lights".into());
    id3.set_artist("Northern Static".into());
    id3.insert_user_text("MOOD".into(), "calm".into());
    // A UTF-16 cover without description, as other taggers write it (lofty
    // would corrupt it when rewriting the tag, see embedded::protect_pictures).
    id3.insert(Frame::Picture(AttachedPictureFrame::new(
        TextEncoding::UTF16,
        cover(Some(String::new())),
    )));
    id3.save_to_path(&wav, WriteOptions::default().use_id3v23(true))
        .expect("id3v2.3");
    assert_eq!(pictures(&wav_id3(&wav)), [COVER], "fixture readable");
    assert!(embedded::read(&wav).is_none());

    // Synced: SYLT (with the enhanced-LRC word times) + USLT with the LRC text.
    let synced = lrc::parse(KARAOKE);
    embedded::write(&wav, &synced, true, "").expect("write synced");
    let e = embedded::read(&wav).expect("embedded lyrics");
    assert!(e.synced);
    assert_eq!(e.lyrics.lines, synced.lines);
    assert_eq!(e.lyrics.lines[0].words.len(), 4);

    let id3 = wav_id3(&wav);
    assert_eq!(id3.original_version(), Id3v2Version::V3, "version kept");
    assert_eq!(id3.title().as_deref(), Some("Harbour Lights"));
    assert_eq!(id3.artist().as_deref(), Some("Northern Static"));
    assert_eq!(id3.get_user_text("MOOD"), Some("calm"));
    assert_eq!(pictures(&id3), [COVER], "cover intact");
    assert_eq!(sylt_frames(&id3), 1);
    let uslt: Vec<&UnsynchronizedTextFrame<'_>> = id3.unsync_text().collect();
    assert_eq!(uslt.len(), 1);
    assert_eq!(uslt[0].description, "");
    assert_eq!(lrc::parse(&uslt[0].content).lines, synced.lines);
    let tagged = lofty::read_from_path(&wav).expect("read");
    let riff = tagged.tag(TagType::RiffInfo).expect("RIFF INFO kept");
    assert_eq!(riff.title().as_deref(), Some("Info Title"));

    // Plain text replaces both frames; line ends become LF.
    let plain = "Salt on the window\r\nHarbour lights are low";
    embedded::write(&wav, &synced, false, plain).expect("write plain");
    let e = embedded::read(&wav).expect("embedded lyrics");
    assert!(!e.synced);
    assert_eq!(e.text, "Salt on the window\nHarbour lights are low");
    let id3 = wav_id3(&wav);
    assert_eq!((sylt_frames(&id3), id3.unsync_text().count()), (0, 1));

    // The offset goes into the SYLT times and into the text as [offset:].
    let mut shifted = lrc::parse("[00:10.00]ten\n[00:20.00]twenty\n");
    shifted.meta.offset_ms = 1_500;
    embedded::write(&wav, &shifted, true, "").expect("write shifted");
    let e = embedded::read(&wav).expect("embedded lyrics");
    assert_eq!(times(&e.lyrics), [Some(8_500), Some(18_500)]);
    let id3 = wav_id3(&wav);
    let text = &id3.unsync_text().next().expect("USLT").content;
    assert!(text.contains("[offset:+1500]"), "{text}");
    assert_eq!(lrc::parse(text).meta.offset_ms, 1_500);

    // Nothing to write removes the lyrics and nothing else.
    embedded::write(&wav, &Lyrics::default(), false, "  ").expect("remove");
    assert!(embedded::read(&wav).is_none());
    let id3 = wav_id3(&wav);
    assert_eq!((sylt_frames(&id3), id3.unsync_text().count()), (0, 0));
    assert_eq!(id3.title().as_deref(), Some("Harbour Lights"));
    assert_eq!(pictures(&id3), [COVER]);
}

#[test]
fn embedded_mp3_foreign_sylt_and_rewrite() {
    let t = Temp::new("embed-mp3");
    let mp3 = t.path("song.mp3");
    silent_mp3(&mp3);
    // A SYLT frame as other taggers write it: MPEG-frame timestamps, language
    // "eng", a UTF-16 description without BOM (lofty's own parser panics here).
    let mut data = vec![1, b'e', b'n', b'g', 1, 1, 0, 0];
    for (text, frame) in [("first", 100u32), ("second", 200)] {
        data.extend_from_slice(&utf16_bom(text, false));
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&frame.to_be_bytes());
    }
    let mut id3 = Id3v2Tag::default();
    id3.set_title("Relay".into());
    id3.insert_picture(cover(None));
    id3.insert(Frame::Binary(BinaryFrame::new(
        FrameId::Valid("SYLT".into()),
        data,
    )));
    id3.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
        TextEncoding::UTF8,
        *b"eng",
        String::new(),
        "plain words".into(),
    )));
    id3.save_to_path(&mp3, WriteOptions::default())
        .expect("id3");

    let e = embedded::read(&mp3).expect("embedded lyrics");
    assert!(e.synced, "SYLT beats USLT");
    // 100 frames × 1152 samples at 44.1 kHz = 2612 ms.
    assert_eq!(times(&e.lyrics), [Some(2_612), Some(5_224)]);
    assert_eq!(e.lyrics.lines[1].text, "second");
    assert!(e.text.starts_with("[00:02.612]first\n"), "{}", e.text);

    // Writing replaces every USLT/SYLT frame and keeps the rest.
    embedded::write(&mp3, &Lyrics::default(), false, "new plain").expect("write plain");
    let id3 = mp3_id3(&mp3);
    assert_eq!(sylt_frames(&id3), 0);
    let uslt: Vec<&UnsynchronizedTextFrame<'_>> = id3.unsync_text().collect();
    assert_eq!(uslt.len(), 1);
    assert_eq!(uslt[0].content, "new plain");
    assert_eq!(id3.title().as_deref(), Some("Relay"));
    assert_eq!(pictures(&id3), [COVER]);
    assert_eq!(id3.original_version(), Id3v2Version::V4);
    let e = embedded::read(&mp3).expect("embedded lyrics");
    assert_eq!((e.synced, e.text.as_str()), (false, "new plain"));

    let synced = lrc::parse(SYNCED);
    embedded::write(&mp3, &synced, true, "ignored").expect("write synced");
    let e = embedded::read(&mp3).expect("embedded lyrics");
    assert!(e.synced);
    assert_eq!(e.lyrics.lines, synced.lines);
}

#[test]
fn embedded_flac_is_read_and_written_by_the_tags_flac_writer() {
    let t = Temp::new("embed-flac");
    let flac = t.path("song.flac");
    fs::write(
        &flac,
        flac_bytes(&["TITLE=Song", "UNSYNCEDLYRICS=old plain words"]),
    )
    .expect("flac");
    let e = embedded::read(&flac).expect("UNSYNCEDLYRICS");
    assert_eq!((e.synced, e.text.as_str()), (false, "old plain words"));

    // LYRICS in LRC format counts as synced and beats the plain field.
    let lyrics_field = format!("LYRICS={SYNCED}");
    let original = flac_bytes(&["UNSYNCEDLYRICS=old plain words", &lyrics_field]);
    fs::write(&flac, &original).expect("flac");
    let e = embedded::read(&flac).expect("LYRICS");
    assert!(e.synced);
    assert_eq!(e.lyrics.lines, lrc::parse(SYNCED).lines);

    // FLAC is written by the tags module's FLAC writer, not through lofty: one
    // LYRICS comment replaces both fields, the audio stays byte for byte.
    let with_title = flac_bytes(&["TITLE=Song", "UNSYNCEDLYRICS=old plain words"]);
    fs::write(&flac, &with_title).expect("flac");
    embedded::write(&flac, &lrc::parse(SYNCED), true, "").expect("flac write");
    let e = embedded::read(&flac).expect("LYRICS");
    assert!(e.synced);
    assert_eq!(e.lyrics.lines, lrc::parse(SYNCED).lines);
    let bytes = fs::read(&flac).expect("bytes");
    let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
    assert!(has(b"TITLE=Song"), "other comments kept");
    assert!(!has(b"UNSYNCEDLYRICS"), "plain field replaced");
    assert!(bytes.ends_with(FLAC_AUDIO), "audio frames untouched");
    // Plain text, then an empty text removes the lyrics.
    embedded::write(&flac, &lrc::Lyrics::default(), false, "just words").expect("plain");
    let e = embedded::read(&flac).expect("plain LYRICS");
    assert_eq!((e.synced, e.text.as_str()), (false, "just words"));
    embedded::write(&flac, &lrc::Lyrics::default(), false, "").expect("remove");
    assert!(embedded::read(&flac).is_none());
    assert!(fs::read(&flac).expect("bytes").ends_with(FLAC_AUDIO));
    let _ = original;

    // An ID3v2 tag in front of a FLAC stream is read-only there: ignored.
    let mut id3 = Id3v2Tag::default();
    id3.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
        TextEncoding::UTF8,
        *b"eng",
        String::new(),
        "id3 words".into(),
    )));
    let mut bytes = Vec::new();
    id3.dump_to(&mut bytes, WriteOptions::default())
        .expect("dump");
    bytes.extend_from_slice(&flac_bytes(&["TITLE=Song"]));
    fs::write(&flac, &bytes).expect("flac");
    assert!(lofty::read_from_path(&flac)
        .expect("read")
        .tag(TagType::Id3v2)
        .is_some());
    assert!(embedded::read(&flac).is_none());
}

#[test]
fn embedded_write_errors_are_short() {
    let t = Temp::new("embed-errors");
    let lyrics = lrc::parse(SYNCED);
    assert_eq!(
        embedded::write(&t.path("missing.mp3"), &lyrics, true, ""),
        Err("file not found".to_string())
    );
    let ro = t.path("ro.wav");
    silent_wav(&ro);
    set_readonly(&ro, true);
    assert_eq!(
        embedded::write(&ro, &lyrics, true, ""),
        Err("file is read-only".to_string())
    );
    set_readonly(&ro, false);
    embedded::write(&ro, &lyrics, true, "").expect("writable again");
    let txt = t.path("notes.txt");
    fs::write(&txt, "hello").expect("txt");
    assert_eq!(
        embedded::write(&txt, &lyrics, false, "x"),
        Err("unsupported format".to_string())
    );
    assert!(embedded::read(&txt).is_none());
    assert!(embedded::read(&t.path("missing.flac")).is_none());
    assert_eq!(
        embedded::write(&t.0, &lyrics, false, "x"),
        Err("unsupported format".to_string()),
        "a folder"
    );
}

// -- Local files ----------------------------------------------------------------------------

#[test]
fn local_lookup_order_and_encodings() {
    let t = Temp::new("local");
    let audio = t.path("Song.flac");
    let global = t.path("global");
    fs::create_dir_all(&global).expect("global");
    let find = || {
        local::find(
            Some(&audio),
            "Northern Static",
            "Harbour Lights",
            Some(&global),
        )
    };
    let kind = |f: &local::LocalLyrics| (f.kind, f.synced);
    assert!(find().is_none());

    // Same-name .txt (UTF-16 LE with BOM): plain.
    fs::write(
        t.path("Song.txt"),
        utf16_bom("Işık plain\r\nline two", false),
    )
    .expect("txt");
    let f = find().expect("txt");
    assert_eq!(kind(&f), (LocalKind::Txt, false));
    assert_eq!(f.text, "Işık plain\r\nline two");
    assert_eq!(f.path, t.path("Song.txt"));

    // A synced file in the global folder beats the earlier plain one.
    let global_file = global.join("Northern Static - Harbour Lights.lrc");
    fs::write(&global_file, "[00:01.00]global").expect("global lrc");
    assert_eq!(kind(&find().expect("global")), (LocalKind::Global, true));

    // The same-name .lrc (UTF-8 with BOM) comes first.
    fs::write(t.path("Song.lrc"), b"\xEF\xBB\xBF[00:02.00]next to").expect("lrc");
    let f = find().expect("lrc");
    assert_eq!(kind(&f), (LocalKind::Lrc, true));
    assert_eq!(f.lyrics.lines[0].text, "next to");

    // A plain .lrc does not stop the search for a synced one ...
    fs::write(t.path("Song.lrc"), "just words").expect("lrc");
    assert_eq!(kind(&find().expect("global")), (LocalKind::Global, true));
    // ... and is the first plain one when there is none.
    fs::remove_file(&global_file).expect("remove");
    assert_eq!(kind(&find().expect("lrc")), (LocalKind::Lrc, false));

    // UTF-16 BE with BOM and legacy ANSI (Windows-1254) text.
    fs::write(t.path("Song.lrc"), utf16_bom("[00:03.00]büyük", true)).expect("lrc");
    assert_eq!(find().expect("lrc").lyrics.lines[0].text, "büyük");
    fs::write(t.path("Song.lrc"), b"[00:04.00]I\xFE\xFDk \xE7ay \x93q\x94").expect("lrc");
    assert_eq!(
        find().expect("lrc").lyrics.lines[0].text,
        "Işık çay \u{201C}q\u{201D}"
    );
    // A .txt in LRC format counts as synced.
    fs::write(t.path("Song.lrc"), " \r\n").expect("blank lrc");
    fs::write(t.path("Song.txt"), "[00:05.00]timed txt").expect("txt");
    assert_eq!(
        kind(&find().expect("txt")),
        (LocalKind::Txt, true),
        "blank .lrc skipped"
    );

    // No own audio file (CUE sub-track): only the global folder.
    assert!(local::find(None, "Northern Static", "Harbour Lights", Some(&global)).is_none());
    fs::write(&global_file, "global words").expect("global");
    let f = local::find(None, "Northern Static", "Harbour Lights", Some(&global)).expect("global");
    assert_eq!(kind(&f), (LocalKind::Global, false));
}

#[test]
fn global_folder_names_are_file_safe() {
    let t = Temp::new("global-names");
    assert_eq!(
        local::global_file_name("AC/DC", "Back? in Black").as_deref(),
        Some("AC_DC - Back_ in Black.lrc")
    );
    assert_eq!(
        local::global_file_name("", "Solo").as_deref(),
        Some("Solo.lrc")
    );
    assert_eq!(local::global_file_name("Artist", " ").as_deref(), None);
    fs::write(t.path("AC_DC - Back_ in Black.lrc"), "[00:01.00]x").expect("lrc");
    let f = local::find(None, "AC/DC", "Back? in Black", Some(&t.0)).expect("found");
    assert_eq!(f.path, t.path("AC_DC - Back_ in Black.lrc"));
    assert!(local::find(None, "AC/DC", "Back? in Black", None).is_none());
}

#[test]
fn save_lrc_falls_back_to_the_global_folder() {
    let t = Temp::new("save");
    let audio = t.path("Track.mp3");
    let global = t.path("global"); // created on demand
    let next_to = local::save_lrc(Some(&audio), "A", "T", "[00:01.00]one\n", Some(&global))
        .expect("saved next to the audio file");
    assert_eq!(next_to, t.path("Track.lrc"));
    let bytes = fs::read(&next_to).expect("bytes");
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]), "UTF-8 BOM");
    assert_eq!(
        local::read_text_file(&next_to).as_deref(),
        Some("[00:01.00]one\n")
    );
    assert!(!global.exists());

    // Not writable next to the audio file: the global folder.
    set_readonly(&next_to, true);
    let fallback = local::save_lrc(Some(&audio), "A/B", "T", "[00:02.00]two\n", Some(&global))
        .expect("saved in the global folder");
    assert_eq!(fallback, global.join("A_B - T.lrc"));
    assert_eq!(
        local::read_text_file(&fallback).as_deref(),
        Some("[00:02.00]two\n")
    );
    assert_eq!(
        local::read_text_file(&next_to).as_deref(),
        Some("[00:01.00]one\n"),
        "read-only file untouched"
    );
    assert_eq!(
        local::save_lrc(Some(&audio), "A", "T", "x", None),
        Err("access denied".to_string())
    );
    set_readonly(&next_to, false);

    // A folder that is gone: the global folder too.
    let gone = t.path("gone").join("x.mp3");
    assert_eq!(
        local::save_lrc(Some(&gone), "A", "Gone", "x", Some(&global)),
        Ok(global.join("A - Gone.lrc"))
    );
    // No own audio file (CUE sub-track): straight to the global folder.
    assert_eq!(
        local::save_lrc(None, "", "Solo", "x", Some(&global)),
        Ok(global.join("Solo.lrc"))
    );
    assert_eq!(
        local::save_lrc(None, "A", "", "x", Some(&global)),
        Err("no title".to_string())
    );
    assert_eq!(
        local::save_lrc(None, "A", "T", "x", None),
        Err("no lyrics folder".to_string())
    );
}

// -- Cache and offsets ----------------------------------------------------------------------

#[test]
fn cache_put_get_replace_and_expiry() {
    let db = Db::open_in_memory().expect("db");
    let k = key("Northern Static", "Harbour Lights", "Low Tide Radio", 296);
    assert_eq!(db.lyrics_cached(&k).expect("get"), None);
    let entry = CachedLyrics {
        source: "LRCLIB".into(),
        synced: Some(SYNCED.into()),
        plain: Some(PLAIN.into()),
        instrumental: false,
        not_found: false,
        fetched_at: NOW,
    };
    db.put_lyrics(&k, &entry).expect("put");
    assert_eq!(db.lyrics_cached(&k).expect("get"), Some(entry.clone()));
    let variant = key("northern  static", " HARBOUR LIGHTS", "low tide radio", 296);
    assert_eq!(variant, k, "case and spacing do not matter");
    assert_ne!(
        key("Northern Static", "Harbour Lights", "Low Tide Radio", 297),
        k
    );

    let negative = CachedLyrics::not_found(NOW);
    db.put_lyrics(&k, &negative).expect("replace");
    let got = db.lyrics_cached(&k).expect("get").expect("entry");
    assert_eq!(got, negative);
    assert!(!got.is_expired(NOW + 7 * DAY - 1));
    assert!(got.is_expired(NOW + 7 * DAY));
    assert!(
        !entry.is_expired(NOW + 3_650 * DAY),
        "positive entries stay"
    );

    let cache: &dyn LyricsCache = &db;
    cache.put("other", &entry).expect("put");
    assert_eq!(cache.get("other").expect("get"), Some(entry));
    assert_eq!(db.clear_lyrics_cache().expect("clear"), 2);
    assert_eq!(db.lyrics_cached(&k).expect("get"), None);
}

#[test]
fn preferences_clear_cache_goes_through_the_lyrics_thread() {
    let t = Temp::new("loader-clear");
    let path = t.path("library.db");
    {
        let db = Db::open(&path).expect("db");
        db.put_lyrics("a", &CachedLyrics::not_found(NOW))
            .expect("put");
        db.put_lyrics("b", &CachedLyrics::not_found(NOW))
            .expect("put");
    }
    let loader = lorem::app::lyricist::LyricsLoader::start(
        None,
        Some(path.clone()),
        None,
        Arc::new(RateLimiter::new(Duration::ZERO)),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    loader.clear_cache(Box::new(move |r| {
        let _ = tx.send(r);
    }));
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(Ok(2)));
    loader.stop();
    let db = Db::open(&path).expect("db");
    assert_eq!(db.lyrics_cached("a").expect("get"), None);
}

#[test]
fn offsets_are_stored_and_zero_deletes_the_row() {
    let t = Temp::new("offsets");
    let path = t.path("library.db");
    {
        let db = Db::open(&path).expect("db");
        assert_eq!(db.lyrics_offset("k").expect("get"), 0);
        db.set_lyrics_offset("k", 1_500).expect("set");
        db.set_lyrics_offset("j", -500).expect("set");
        assert_eq!(db.lyrics_offset("k").expect("get"), 1_500);
        db.set_lyrics_offset("k", -1_000).expect("set");
        assert_eq!(db.lyrics_offset("k").expect("get"), -1_000);
        db.set_lyrics_offset("k", 0).expect("reset");
        assert_eq!(db.lyrics_offset("k").expect("get"), 0);
        db.put_lyrics("j", &CachedLyrics::not_found(NOW))
            .expect("put");
        db.clear_lyrics_cache().expect("clear");
        assert_eq!(
            db.lyrics_offset("j").expect("get"),
            -500,
            "cache clear keeps offsets"
        );
    }
    let conn = rusqlite::Connection::open(&path).expect("sqlite");
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM lyrics_offsets", [], |r| r.get(0))
        .expect("count");
    assert_eq!(rows, 1);
}

// -- Rate limiter -----------------------------------------------------------------------------

#[test]
fn rate_limiter_with_injected_clock() {
    let clock = Arc::new(ManualClock::new());
    let limiter = Arc::new(RateLimiter::with_clock(SEC, clock.clone()));
    assert_eq!(limiter.acquire("lrclib.net"), Duration::ZERO);
    assert_eq!(limiter.acquire("lrclib.net"), SEC);
    assert_eq!(limiter.acquire("musicbrainz.org"), Duration::ZERO);
    assert_eq!(clock.sleeps(), [SEC]);

    // Shared between threads through an Arc: of three concurrent requests
    // only one gets the free slot; the others learn how long to wait.
    let results: Vec<Result<Duration, Duration>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..3)
            .map(|_| {
                let limiter = Arc::clone(&limiter);
                s.spawn(move || limiter.acquire_within("coverartarchive.org", Duration::ZERO))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("thread"))
            .collect()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results
        .iter()
        .filter_map(|r| r.err())
        .all(|wait| wait == SEC));
    assert_eq!(clock.sleeps(), [SEC], "acquire_within(_, 0) never sleeps");

    // 503 back-off and 429 Retry-After through the HTTP adapter.
    let mock = MockHttp::new();
    mock.on("https://musicbrainz.org/ws/2/", 503, "");
    mock.on_with_headers("https://lrclib.net/", 429, &[("Retry-After", "30")], b"");
    let http = LimitedHttp::new(&mock, &limiter, Duration::from_secs(5));
    let send = |url: &str| http.send(&Request::get(url)).expect("response");
    clock.advance(Duration::from_secs(60));
    assert_eq!(send("https://musicbrainz.org/ws/2/release").status, 503);
    assert_eq!(limiter.wait_time("musicbrainz.org"), Duration::from_secs(2));
    assert_eq!(send("https://lrclib.net/api/get?x").status, 429);
    let blocked = send("https://lrclib.net/api/get?y");
    assert_eq!((blocked.status, blocked.retry_after_s()), (429, Some(30)));
    assert_eq!(mock.request_count(), 2, "the blocked request was not sent");
}

// -- Resolution order -------------------------------------------------------------------------

struct Env {
    temp: Temp,
    db: Db,
    mock: MockHttp,
    clock: Arc<ManualClock>,
    limiter: RateLimiter,
}

impl Env {
    fn new(tag: &str) -> Env {
        let temp = Temp::new(&format!("resolve-{tag}"));
        silent_wav(&temp.path("song.wav"));
        let clock = Arc::new(ManualClock::new());
        Env {
            db: Db::open_in_memory().expect("db"),
            mock: MockHttp::new(),
            limiter: RateLimiter::with_clock(Duration::ZERO, clock.clone()),
            clock,
            temp,
        }
    }

    fn query(&self) -> Query {
        Query {
            path: Some(self.temp.path("song.wav")),
            artist: "Northern Static".into(),
            title: "Harbour Lights".into(),
            album: "Low Tide Radio".into(),
            duration_ms: 296_000,
        }
    }

    fn opts(&self, online: bool, now_unix: i64) -> Options {
        Options {
            online,
            global_dir: Some(self.temp.path("global")),
            now_unix,
            refresh: false,
        }
    }

    fn run(&self, online: bool, now_unix: i64) -> Resolution {
        resolve::resolve(
            &self.query(),
            &self.opts(online, now_unix),
            &self.db,
            Some(&self.mock as &dyn Http),
            &self.limiter,
        )
    }

    fn cached(&self) -> Option<CachedLyrics> {
        self.db.lyrics_cached(&self.query().key()).expect("cache")
    }
}

fn record(
    id: u64,
    title: &str,
    duration: f64,
    synced: Option<&str>,
    plain: Option<&str>,
    instrumental: bool,
) -> String {
    serde_json::json!({
        "id": id,
        "trackName": title,
        "artistName": "Northern Static",
        "albumName": "Low Tide Radio",
        "duration": duration,
        "instrumental": instrumental,
        "plainLyrics": plain,
        "syncedLyrics": synced,
    })
    .to_string()
}

#[test]
fn lrclib_hit_is_cached_and_served_from_the_cache() {
    let env = Env::new("hit");
    let body = record(1, "Harbour Lights", 296.0, Some(SYNCED), Some(PLAIN), false);
    env.mock.on(GET, 200, &body);
    let r = env.run(true, NOW);
    assert_eq!(r.label(), "synced · LRCLIB");
    assert_eq!((r.retry_after_s, r.error.as_deref()), (None, None));
    let found = r.outcome.found().expect("found");
    assert_eq!(found.source, Source::Lrclib);
    assert_eq!(found.text, SYNCED);
    assert_eq!(found.lyrics.lines.len(), 3);
    let reqs = env.mock.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].url.contains("duration=296"), "{}", reqs[0].url);
    assert_eq!(
        reqs[0].header_value("User-Agent"),
        Some(resolve::USER_AGENT)
    );
    let entry = env.cached().expect("cached");
    assert_eq!(entry.synced.as_deref(), Some(SYNCED));
    assert_eq!((entry.not_found, entry.fetched_at), (false, NOW));

    let r = env.run(true, NOW + 30 * DAY);
    assert_eq!(r.label(), "synced · cache");
    assert_eq!(env.mock.request_count(), 1, "no second request");
}

#[test]
fn search_after_404_matches_title_and_duration() {
    let env = Env::new("search");
    env.mock
        .on(GET, 404, r#"{"code":404,"name":"TrackNotFound"}"#);
    let records = format!(
        "[{},{}]",
        record(
            2,
            "Harbour Lights",
            310.0,
            Some("[00:01.00]wrong"),
            None,
            false
        ),
        record(3, "harbour lights!", 297.5, Some(SYNCED), None, false),
    );
    env.mock.on(SEARCH, 200, &records);
    let r = env.run(true, NOW);
    assert_eq!(r.label(), "synced · LRCLIB");
    assert_eq!(r.outcome.found().expect("found").text, SYNCED);
    let reqs = env.mock.requests();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[1].url.starts_with(SEARCH));
    // At most one request per second to lrclib.net.
    assert_eq!(env.clock.sleeps(), [SEC]);
}

#[test]
fn instrumental_is_a_distinct_result() {
    let env = Env::new("instrumental");
    env.mock.on(
        GET,
        200,
        &record(4, "Harbour Lights", 296.0, None, None, true),
    );
    let r = env.run(true, NOW);
    assert_eq!(r.outcome, Outcome::Instrumental(Source::Lrclib));
    assert_eq!(r.label(), "LRCLIB");
    assert!(env.cached().expect("cached").instrumental);
    let r = env.run(true, NOW + DAY);
    assert_eq!(r.outcome, Outcome::Instrumental(Source::Cache));
    assert_eq!(env.mock.request_count(), 1);
    // The user's own plain text wins over "instrumental".
    fs::write(env.temp.path("song.txt"), "my own words").expect("txt");
    let r = env.run(true, NOW + DAY);
    assert_eq!(r.label(), ".txt");
}

#[test]
fn rate_limited_lookups_honour_retry_after() {
    let env = Env::new("429");
    env.mock
        .on_with_headers(GET, 429, &[("Retry-After", "30")], b"");
    env.mock.on(
        GET,
        200,
        &record(5, "Harbour Lights", 296.0, Some(SYNCED), None, false),
    );
    let r = env.run(true, NOW);
    assert_eq!(
        (r.outcome.clone(), r.retry_after_s),
        (Outcome::NotFound, Some(30))
    );
    assert_eq!(env.cached(), None, "429 is not a negative answer");
    assert_eq!(env.mock.request_count(), 1);

    // Within the 30 s the limiter answers for LRCLIB: nothing is sent.
    env.clock.advance(Duration::from_secs(10));
    let r = env.run(true, NOW + 10);
    assert_eq!(r.retry_after_s, Some(20));
    assert_eq!(env.mock.request_count(), 1);
    // A wait shorter than the limit is slept through.
    env.clock.advance(Duration::from_secs(17));
    let r = env.run(true, NOW + 27);
    assert_eq!(r.label(), "synced · LRCLIB");
    assert_eq!(env.mock.request_count(), 2);
    assert_eq!(env.clock.sleeps(), [Duration::from_secs(3)]);
}

#[test]
fn online_disabled_or_no_client_sends_nothing() {
    let env = Env::new("offline");
    env.mock.on(
        GET,
        200,
        &record(6, "Harbour Lights", 296.0, Some(SYNCED), None, false),
    );
    let r = env.run(false, NOW);
    assert_eq!(r.label(), "");
    assert_eq!(r.outcome, Outcome::NotFound);
    let r = resolve::resolve(
        &env.query(),
        &env.opts(true, NOW),
        &env.db,
        None,
        &env.limiter,
    );
    assert_eq!(r.outcome, Outcome::NotFound);
    assert_eq!(env.mock.request_count(), 0);
    assert_eq!(env.cached(), None);
    // The cache is still used offline.
    env.db
        .put_lyrics(
            &env.query().key(),
            &CachedLyrics {
                source: "LRCLIB".into(),
                plain: Some(PLAIN.into()),
                fetched_at: NOW,
                ..CachedLyrics::default()
            },
        )
        .expect("put");
    assert_eq!(env.run(false, NOW).label(), "cache");
}

#[test]
fn plain_local_text_keeps_looking_for_synced_lyrics() {
    let env = Env::new("plain-then-synced");
    fs::write(env.temp.path("song.txt"), "Salt on the window").expect("txt");
    env.mock.on(
        GET,
        200,
        &record(7, "Harbour Lights", 296.0, Some(SYNCED), Some(PLAIN), false),
    );
    let r = env.run(true, NOW);
    assert_eq!(r.label(), "synced · LRCLIB");

    // When LRCLIB only has plain text, the earlier plain text is shown.
    let env = Env::new("plain-only");
    fs::write(env.temp.path("song.txt"), "Salt on the window").expect("txt");
    env.mock.on(
        GET,
        200,
        &record(8, "Harbour Lights", 296.0, None, Some(PLAIN), false),
    );
    let r = env.run(true, NOW);
    assert_eq!(r.label(), ".txt");
    assert_eq!(r.outcome.found().expect("found").text, "Salt on the window");
    assert_eq!(env.cached().expect("cached").plain.as_deref(), Some(PLAIN));
    // Without the local file the cached plain text is used.
    fs::remove_file(env.temp.path("song.txt")).expect("remove");
    assert_eq!(env.run(true, NOW).label(), "cache");
    assert_eq!(env.mock.request_count(), 1);
}

#[test]
fn not_found_is_cached_for_seven_days() {
    let env = Env::new("negative");
    env.mock.on(GET, 404, "");
    env.mock.on(SEARCH, 200, "[]");
    let r = env.run(true, NOW);
    assert_eq!(r.outcome, Outcome::NotFound);
    assert_eq!(env.mock.request_count(), 2);
    let entry = env.cached().expect("negative entry");
    assert!(entry.not_found);
    assert_eq!(entry.fetched_at, NOW);

    let r = env.run(true, NOW + 7 * DAY - 1);
    assert_eq!(r.outcome, Outcome::NotFound);
    assert_eq!(env.mock.request_count(), 2, "no request within seven days");
    env.run(true, NOW + 7 * DAY);
    assert_eq!(env.mock.request_count(), 4, "asked again after seven days");
    assert_eq!(env.cached().expect("entry").fetched_at, NOW + 7 * DAY);
}

#[test]
fn embedded_and_local_sources_come_first() {
    let env = Env::new("order");
    let wav = env.temp.path("song.wav");
    embedded::write(&wav, &Lyrics::default(), false, "embedded words").expect("embed");
    let r = env.run(false, NOW);
    assert_eq!(r.label(), "embedded");

    // A synced file in the global folder beats the embedded plain text.
    let global = env.temp.path("global");
    fs::create_dir_all(&global).expect("global");
    fs::write(global.join("Northern Static - Harbour Lights.lrc"), SYNCED).expect("lrc");
    let r = env.run(false, NOW);
    assert_eq!(r.label(), "synced · .lrc");
    assert_eq!(
        r.outcome.found().expect("found").source,
        Source::GlobalFolder
    );

    // Synced embedded lyrics end the lookup before any request.
    embedded::write(&wav, &lrc::parse(SYNCED), true, "").expect("embed");
    let r = env.run(true, NOW);
    assert_eq!(r.label(), "synced · embedded");
    assert_eq!(
        r.outcome.found().expect("found").path.as_deref(),
        Some(wav.as_path())
    );
    assert_eq!(env.mock.request_count(), 0);

    // CUE sub-tracks (no own file) skip embedded and same-name files.
    let mut q = env.query();
    q.path = None;
    let r = resolve::resolve(&q, &env.opts(false, NOW), &env.db, None, &env.limiter);
    assert_eq!(
        r.outcome.found().expect("found").source,
        Source::GlobalFolder
    );
}

#[test]
fn failures_are_reported_without_losing_other_sources() {
    struct BrokenCache;
    impl LyricsCache for BrokenCache {
        fn get(&self, _key: &str) -> Result<Option<CachedLyrics>, String> {
            Err("database error: disk I/O error".into())
        }
        fn put(&self, _key: &str, _entry: &CachedLyrics) -> Result<(), String> {
            Err("database error: disk I/O error".into())
        }
    }
    let env = Env::new("failures");
    env.mock.on(
        GET,
        200,
        &record(9, "Harbour Lights", 296.0, Some(SYNCED), None, false),
    );
    let r = resolve::resolve(
        &env.query(),
        &env.opts(true, NOW),
        &BrokenCache,
        Some(&env.mock as &dyn Http),
        &env.limiter,
    );
    assert_eq!(r.label(), "synced · LRCLIB");
    assert_eq!(r.error.as_deref(), Some("database error: disk I/O error"));

    let env = Env::new("net-error");
    env.mock.on_error(GET, NetError::Timeout);
    fs::write(env.temp.path("song.lrc"), "plain lrc").expect("lrc");
    let r = env.run(true, NOW);
    assert_eq!(r.label(), ".lrc");
    assert!(
        r.error.as_deref().is_some_and(|e| e.starts_with("LRCLIB")),
        "{:?}",
        r.error
    );
    assert_eq!(env.cached(), None, "network errors are not cached");
}

#[test]
fn manual_search_and_pick() {
    let env = Env::new("manual");
    let body = format!(
        "[{}]",
        record(
            10,
            "Harbour Lights",
            296.0,
            Some(SYNCED),
            Some(PLAIN),
            false
        )
    );
    env.mock.on("https://lrclib.net/api/search?q=", 200, &body);
    let records =
        resolve::search_manual(&env.mock, &env.limiter, "northern static harbour").expect("search");
    assert_eq!(records.len(), 1);
    assert!(env.mock.requests()[0]
        .url
        .contains("/api/search?q=northern"));
    assert!(resolve::search_manual(&env.mock, &env.limiter, "  ")
        .expect("blank")
        .is_empty());
    assert_eq!(env.mock.request_count(), 1);

    let outcome = resolve::remember(&env.db, &env.query(), &records[0], NOW).expect("remember");
    assert_eq!(outcome.label(), "synced · LRCLIB");
    assert_eq!(env.run(true, NOW).label(), "synced · cache");
    assert_eq!(env.mock.request_count(), 1);
}
