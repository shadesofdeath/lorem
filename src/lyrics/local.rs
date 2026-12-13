//! Lyrics files on disk (README §13.1 step 2, §13.4 "Save as .lrc"): the
//! same-name `.lrc` next to the audio file, then the same-name `.txt`, then
//! `<Artist> - <Title>.lrc` in the global lyrics folder (Preferences › Lyrics).
//! Blocking file I/O: call from a worker thread.
//!
//! Files are decoded as UTF-8 (with or without BOM) or UTF-16 LE/BE with BOM;
//! anything else is legacy ANSI text in the system's ANSI code page
//! ([`crate::sys::text::system_code_page`]: 1254 on Turkish Windows; the
//! process's own `CP_ACP` is UTF-8 through the manifest). A file counts as
//! synced when it is in LRC format ([`lrc::is_lrc`]), whatever its extension.
//!
//! [`save_lrc`] writes UTF-8 with a BOM, so that Windows tools which would
//! otherwise assume the ANSI code page read it right; [`find`] accepts both.

use std::io;
use std::path::{Path, PathBuf};

use super::lrc::{self, Lyrics};
use crate::t;

/// Larger files are not lyrics and are ignored.
pub const MAX_FILE_BYTES: u64 = 1 << 20;
/// Longest file name stem written to the global folder (keeps paths short).
const MAX_STEM_CHARS: usize = 180;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Where local lyrics were found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalKind {
    /// `<audio name>.lrc` next to the audio file.
    Lrc,
    /// `<audio name>.txt` next to the audio file.
    Txt,
    /// `<Artist> - <Title>.lrc` in the global lyrics folder.
    Global,
}

/// A lyrics file found by [`find`].
#[derive(Clone, Debug, PartialEq)]
pub struct LocalLyrics {
    pub kind: LocalKind,
    pub path: PathBuf,
    /// In LRC format.
    pub synced: bool,
    pub lyrics: Lyrics,
    /// The decoded file content.
    pub text: String,
}

/// The candidate files in lookup order. `audio` is the track's own file
/// (`None` for CUE sub-tracks, whose image file is shared, and for streams).
pub fn candidates(
    audio: Option<&Path>,
    artist: &str,
    title: &str,
    global_dir: Option<&Path>,
) -> Vec<(LocalKind, PathBuf)> {
    let mut out = Vec::with_capacity(3);
    if let Some(audio) = audio {
        out.push((LocalKind::Lrc, audio.with_extension("lrc")));
        out.push((LocalKind::Txt, audio.with_extension("txt")));
    }
    if let (Some(dir), Some(name)) = (usable_dir(global_dir), global_file_name(artist, title)) {
        out.push((LocalKind::Global, dir.join(name)));
    }
    out
}

/// Looks for lyrics files (see the module docs): the first synced one wins,
/// else the first plain one. Missing, empty, unreadable and oversized files
/// are skipped.
pub fn find(
    audio: Option<&Path>,
    artist: &str,
    title: &str,
    global_dir: Option<&Path>,
) -> Option<LocalLyrics> {
    let mut plain: Option<LocalLyrics> = None;
    for (kind, path) in candidates(audio, artist, title, global_dir) {
        let Some(text) = read_text_file(&path) else {
            continue;
        };
        let lyrics = lrc::parse(&text);
        let found = LocalLyrics {
            kind,
            path,
            synced: lyrics.synced,
            lyrics,
            text,
        };
        if found.synced {
            return Some(found);
        }
        if plain.is_none() {
            plain = Some(found);
        }
    }
    plain
}

/// The decoded content of a lyrics file; `None` when it is missing, not a
/// file, larger than [`MAX_FILE_BYTES`], unreadable or blank.
pub fn read_text_file(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let text = decode(&std::fs::read(path).ok()?);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.trim().is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Text of a lyrics file (see the module docs for the encodings).
pub fn decode(bytes: &[u8]) -> String {
    decode_with_code_page(bytes, crate::sys::text::system_code_page())
}

/// [`decode`] with legacy text in Windows code page `cp`.
pub fn decode_with_code_page(bytes: &[u8], cp: u32) -> String {
    if let Some(rest) = bytes.strip_prefix(&UTF8_BOM) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, false);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, true);
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => crate::sys::text::decode_code_page(bytes, cp),
    }
}

fn utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.chunks_exact(2).map(|p| {
        if big_endian {
            u16::from_be_bytes([p[0], p[1]])
        } else {
            u16::from_le_bytes([p[0], p[1]])
        }
    });
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// File name in the global lyrics folder: `<Artist> - <Title>.lrc`, or
/// `<Title>.lrc` without an artist; `None` without a title. Characters Windows
/// forbids in file names (`< > : " / \ | ? *`, control characters) become
/// `_`, trailing dots and spaces are dropped, the stem is cut to 180
/// characters and device names (`CON`, `NUL`, `COM1` …) get a `_` prefix.
pub fn global_file_name(artist: &str, title: &str) -> Option<String> {
    let title = clean_name_part(title);
    if title.is_empty() {
        return None;
    }
    let artist = clean_name_part(artist);
    let stem = if artist.is_empty() {
        title
    } else {
        format!("{artist} - {title}")
    };
    let mut stem: String = stem.chars().take(MAX_STEM_CHARS).collect();
    while stem.ends_with(['.', ' ']) {
        stem.pop();
    }
    if stem.is_empty() {
        return None;
    }
    if is_device_name(&stem) {
        stem.insert(0, '_');
    }
    Some(format!("{stem}.lrc"))
}

fn clean_name_part(s: &str) -> String {
    let replaced: String = s
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or_default().trim_end();
    matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit()
            && base.as_bytes()[3] != b'0')
}

fn usable_dir(dir: Option<&Path>) -> Option<&Path> {
    dir.filter(|d| !d.as_os_str().is_empty())
}

/// Saves LRC `text` (README §13.4 "Save as .lrc"; include the user's offset as
/// `[offset:]` in the text) as `<audio name>.lrc` next to `audio`. When that
/// is not allowed (access denied, read-only file or medium, folder gone) or
/// there is no `audio` (CUE sub-track), it goes to
/// `<global_dir>\<Artist> - <Title>.lrc` (the folder is created). Writes
/// UTF-8 with BOM, the text unchanged; replaces an existing file. Returns the
/// path written.
///
/// Errors are short reasons: `access denied`, `read-only drive`,
/// `folder not found`, `file in use`, `disk full`, `write error`,
/// `no lyrics folder` (neither an audio file nor a global folder) and
/// `no title` (no audio file, and the global file name needs a title).
///
/// Note: a read-only `.lrc` next to the audio file stays where it is and is
/// still found first by [`find`].
pub fn save_lrc(
    audio: Option<&Path>,
    artist: &str,
    title: &str,
    text: &str,
    global_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let mut first_error: Option<String> = None;
    if let Some(audio) = audio {
        let path = audio.with_extension("lrc");
        match write_lrc(&path, text) {
            Ok(()) => return Ok(path),
            Err(e) if falls_back(&e) => first_error = Some(io_reason(&e).to_string()),
            Err(e) => return Err(io_reason(&e).to_string()),
        }
    }
    let Some(dir) = usable_dir(global_dir) else {
        return Err(first_error.unwrap_or_else(|| t!("lyrics_msg.no_lyrics_folder").to_string()));
    };
    // Without a title there is no global file name; then the first failure
    // explains more than "no title".
    let name = global_file_name(artist, title)
        .ok_or_else(|| first_error.unwrap_or_else(|| t!("lyrics_msg.no_title").to_string()))?;
    std::fs::create_dir_all(dir).map_err(|e| io_reason(&e).to_string())?;
    let path = dir.join(name);
    write_lrc(&path, text).map_err(|e| io_reason(&e).to_string())?;
    Ok(path)
}

/// Rewrites the lyrics file `path` (Edit lyrics… on lyrics read from a file),
/// UTF-8 with a BOM like [`save_lrc`].
pub fn save_text(path: &Path, text: &str) -> Result<(), String> {
    write_lrc(path, text).map_err(|e| io_reason(&e).to_string())
}

fn write_lrc(path: &Path, text: &str) -> io::Result<()> {
    let mut bytes = Vec::with_capacity(text.len() + UTF8_BOM.len());
    bytes.extend_from_slice(&UTF8_BOM);
    bytes.extend_from_slice(text.strip_prefix('\u{feff}').unwrap_or(text).as_bytes());
    std::fs::write(path, bytes)
}

/// Errors after which the global folder is tried.
fn falls_back(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(19 | 3))
        || matches!(
            e.kind(),
            io::ErrorKind::PermissionDenied
                | io::ErrorKind::ReadOnlyFilesystem
                | io::ErrorKind::NotFound
        )
}

/// Why a lyrics file cannot be written, in the interface language (§18).
fn io_reason(e: &io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(32 | 33) => return t!("lyrics_msg.file_in_use"),
        Some(39 | 112) => return t!("lyrics_msg.disk_full"),
        Some(19) => return t!("lyrics_msg.read_only_drive"),
        Some(3) => return t!("lyrics_msg.folder_not_found"),
        _ => {}
    }
    match e.kind() {
        io::ErrorKind::PermissionDenied => t!("lyrics_msg.access_denied"),
        io::ErrorKind::ReadOnlyFilesystem => t!("lyrics_msg.read_only_drive"),
        io::ErrorKind::NotFound => t!("lyrics_msg.folder_not_found"),
        io::ErrorKind::StorageFull => t!("lyrics_msg.disk_full"),
        _ => t!("lyrics_msg.write_error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bom_and_legacy_text() {
        assert_eq!(decode(b"\xEF\xBB\xBFI\xC5\x9F\xC4\xB1k"), "Işık");
        assert_eq!(decode("Işık".as_bytes()), "Işık");
        let le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("Işık".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode(&le), "Işık");
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain("Işık".encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode(&be), "Işık");
        // Legacy text in a Windows code page: Turkish 1254, Western 1252.
        assert_eq!(
            decode_with_code_page(
                b"I\xFE\xFDk \xF0\xFCzel \xE7ay \x80 \x93q\x94 \xDD\xDE\xD0",
                1254
            ),
            "Işık ğüzel çay € \u{201C}q\u{201D} İŞĞ"
        );
        assert_eq!(decode_with_code_page(b"caf\xE9 \x8E\x9E", 1252), "café Žž");
        assert!(
            !decode(b"caf\xE9").contains('\u{FFFD}'),
            "the system code page"
        );
        assert_eq!(decode(b""), "");
        // Odd UTF-16 tail is dropped, lone surrogates become U+FFFD.
        assert_eq!(decode(&[0xFF, 0xFE, 0x41, 0x00, 0x42]), "A");
        assert_eq!(decode(&[0xFF, 0xFE, 0x00, 0xD8]), "\u{FFFD}");
    }

    #[test]
    fn global_names() {
        assert_eq!(
            global_file_name("Barış Işık", "Harbour Lights").as_deref(),
            Some("Barış Işık - Harbour Lights.lrc")
        );
        assert_eq!(
            global_file_name(" AC/DC ", "What? <Live>: \"1979\" | *").as_deref(),
            Some("AC_DC - What_ _Live__ _1979_ _ _.lrc")
        );
        assert_eq!(global_file_name("", "Solo").as_deref(), Some("Solo.lrc"));
        assert_eq!(global_file_name("A", "  ").as_deref(), None);
        assert_eq!(
            global_file_name("A", "Tabs\tand\nlines").as_deref(),
            Some("A - Tabs_and_lines.lrc")
        );
        assert_eq!(
            global_file_name("", "Ends here...").as_deref(),
            Some("Ends here.lrc")
        );
        assert_eq!(global_file_name("", "con").as_deref(), Some("_con.lrc"));
        assert_eq!(global_file_name("", "COM1").as_deref(), Some("_COM1.lrc"));
        assert_eq!(global_file_name("", "nul.x").as_deref(), Some("_nul.x.lrc"));
        assert_eq!(global_file_name("", "COM0").as_deref(), Some("COM0.lrc"));
        assert_eq!(
            global_file_name("", "Console").as_deref(),
            Some("Console.lrc")
        );
        let long = global_file_name(&"a".repeat(150), &"b".repeat(150)).unwrap();
        assert_eq!(long.chars().count(), MAX_STEM_CHARS + 4);
    }

    #[test]
    fn candidates_in_order() {
        let audio = Path::new(r"C:\Music\Song.flac");
        let c = candidates(Some(audio), "A", "T", Some(Path::new(r"D:\Lyrics")));
        let kinds: Vec<LocalKind> = c.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, [LocalKind::Lrc, LocalKind::Txt, LocalKind::Global]);
        assert_eq!(c[0].1, Path::new(r"C:\Music\Song.lrc"));
        assert_eq!(c[1].1, Path::new(r"C:\Music\Song.txt"));
        assert_eq!(c[2].1, Path::new(r"D:\Lyrics\A - T.lrc"));
        assert!(candidates(None, "A", "T", Some(Path::new(""))).is_empty());
        assert!(candidates(None, "A", "", Some(Path::new(r"D:\L"))).is_empty());
    }
}
