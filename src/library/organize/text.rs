//! Sheets and playlists the organizer rewrites: decoded as their readers decode them,
//! edited line by line (other lines, line ends and indentation stay byte for byte)
//! and encoded back the way they came; ANSI text, which cannot always hold the new
//! names, becomes UTF-8 with a BOM.

use super::{fs_key, Rewrite};
use crate::playlist::format::{relative_path, resolve_location};
use std::path::Path;

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// How a text file was stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    /// The system's ANSI code page.
    Ansi,
}

/// The text of `bytes`: UTF-8 with or without a BOM, UTF-16 with a BOM, else the
/// system's ANSI code page (as the CUE and playlist readers do).
pub(super) fn decode(bytes: &[u8]) -> (String, Encoding) {
    if let Some(rest) = bytes.strip_prefix(UTF8_BOM) {
        return (
            String::from_utf8_lossy(rest).into_owned(),
            Encoding::Utf8Bom,
        );
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        return (utf16(rest, u16::from_le_bytes), Encoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        return (utf16(rest, u16::from_be_bytes), Encoding::Utf16Be);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => (s.to_owned(), Encoding::Utf8),
        Err(_) => (crate::sys::text::ansi_to_string(bytes), Encoding::Ansi),
    }
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes
        .chunks_exact(2)
        .filter_map(|pair| <[u8; 2]>::try_from(pair).ok())
        .map(unit);
    char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// `text` stored as `encoding` (ANSI as UTF-8 with a BOM).
pub(super) fn encode(text: &str, encoding: Encoding) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf8Bom | Encoding::Ansi => [UTF8_BOM, text.as_bytes()].concat(),
        Encoding::Utf16Le => [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect(),
        Encoding::Utf16Be => [0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect(),
    }
}

/// The file with `refs` applied, or `None` when no line changes.
pub(super) fn rewrite(bytes: &[u8], kind: Rewrite, refs: &[(String, String)]) -> Option<Vec<u8>> {
    let (text, encoding) = decode(bytes);
    let new = match kind {
        Rewrite::Cue => rewrite_cue(&text, refs),
        Rewrite::Playlist => rewrite_playlist(&text, refs),
    }?;
    Some(encode(&new, encoding))
}

/// Lines with their line ends, split as the CUE parser splits (on `\n`, else `\r`).
fn lines(text: &str) -> Vec<&str> {
    if text.contains('\n') {
        text.split_inclusive('\n').collect()
    } else {
        text.split_inclusive('\r').collect()
    }
}

/// (content, line end) of a line.
fn split_end(line: &str) -> (&str, &str) {
    let content = line.trim_end_matches(['\r', '\n']);
    (content, line.get(content.len()..).unwrap_or_default())
}

/// A sheet whose `FILE` lines naming a key of `refs` (as written) name the new file:
/// `FILE "new name" TYPE`, indentation and type kept. `None` when nothing changes.
pub(super) fn rewrite_cue(text: &str, refs: &[(String, String)]) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 64);
    let mut changed = false;
    for line in lines(text) {
        let (content, end) = split_end(line);
        if let Some((indent, name, kind)) = cue_file_line(content) {
            if let Some((_, new)) = refs.iter().find(|(old, _)| *old == name) {
                out.push_str(indent);
                out.push_str("FILE \"");
                out.push_str(new);
                out.push('"');
                if !kind.is_empty() {
                    out.push(' ');
                    out.push_str(kind);
                }
                out.push_str(end);
                changed = true;
                continue;
            }
        }
        out.push_str(line);
    }
    changed.then_some(out)
}

/// (indentation, file name, type) of a `FILE` line, the name read as the CUE parser
/// reads it (`"quoted name" TYPE`, `bare.flac TYPE` or a bare name).
pub(super) fn cue_file_line(content: &str) -> Option<(&str, String, &str)> {
    let trimmed = content.trim_start();
    let indent = content
        .get(..content.len() - trimmed.len())
        .unwrap_or_default();
    let trimmed = trimmed.trim_end();
    let (keyword, args) = match trimmed.split_once(char::is_whitespace) {
        Some((k, a)) => (k, a.trim()),
        None => (trimmed, ""),
    };
    if !keyword.eq_ignore_ascii_case("FILE") {
        return None;
    }
    if let Some(inner) = args.strip_prefix('"') {
        return Some(match inner.split_once('"') {
            Some((path, rest)) => (
                indent,
                path.to_owned(),
                rest.split_whitespace().next().unwrap_or_default(),
            ),
            None => (indent, inner.trim().to_owned(), ""),
        });
    }
    Some(match args.rsplit_once(char::is_whitespace) {
        // A last word with a dot is part of the file name, not a type.
        Some((path, kind)) if !kind.contains('.') => (indent, path.trim().to_owned(), kind),
        _ => (indent, args.to_owned(), ""),
    })
}

/// A playlist whose entry lines equal to a key of `refs` (trimmed) become the new
/// entry. `None` when nothing changes.
pub(super) fn rewrite_playlist(text: &str, refs: &[(String, String)]) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 64);
    let mut changed = false;
    for line in lines(text) {
        let (content, end) = split_end(line);
        let entry = content.trim();
        if !entry.is_empty() && !entry.starts_with('#') {
            if let Some((_, new)) = refs.iter().find(|(old, _)| old == entry) {
                out.push_str(new);
                out.push_str(end);
                changed = true;
                continue;
            }
        }
        out.push_str(line);
    }
    changed.then_some(out)
}

/// (entry as written, new entry) for the entries of a playlist moving from `from_dir`
/// to `to_dir` whose target moves (`moved` gives the new path of an absolute path)
/// or, being relative, whose relative path changes with the playlist's folder.
/// Relative entries stay relative when they can; URLs are left alone.
pub(super) fn playlist_refs(
    text: &str,
    from_dir: &Path,
    to_dir: &Path,
    moved: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let same_dir = fs_key(&from_dir.to_string_lossy()) == fs_key(&to_dir.to_string_lossy());
    let mut out: Vec<(String, String)> = Vec::new();
    for line in lines(text) {
        let entry = split_end(line).0.trim();
        if entry.is_empty()
            || entry.starts_with('#')
            || entry.contains("://")
            || out.iter().any(|(old, _)| old == entry)
        {
            continue;
        }
        let bare = entry.trim_matches('"');
        let absolute = Path::new(bare).is_absolute() || bare.starts_with(['\\', '/']);
        let abs = resolve_location(entry, Some(from_dir));
        if abs.is_empty() {
            continue;
        }
        let target = match moved(&abs) {
            Some(new) => new,
            None if absolute || same_dir => continue,
            None => abs,
        };
        let new = if absolute {
            target
        } else {
            relative_path(Path::new(&target), to_dir)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or(target)
        };
        if new != entry {
            out.push((entry.to_owned(), new));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn file_lines_are_read_like_the_parser() {
        assert_eq!(
            cue_file_line(r#"  FILE "Album Image.flac" WAVE"#),
            Some(("  ", "Album Image.flac".to_owned(), "WAVE"))
        );
        assert_eq!(
            cue_file_line("file track01.wav wave"),
            Some(("", "track01.wav".to_owned(), "wave"))
        );
        assert_eq!(
            cue_file_line("FILE Album 1.flac"),
            Some(("", "Album 1.flac".to_owned(), ""))
        );
        assert_eq!(cue_file_line("  TRACK 01 AUDIO"), None);
        assert_eq!(cue_file_line("FILENAME x"), None);
    }

    #[test]
    fn sheets_change_only_the_named_file_lines() {
        let sheet = "REM GENRE Rock\r\nPERFORMER \"A\"\r\nFILE \"Old.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\nFILE other.wav WAVE\r\n";
        let refs = vec![("Old.flac".to_owned(), "02 Yeni Şarkı.flac".to_owned())];
        let new = rewrite_cue(sheet, &refs).expect("changed");
        assert_eq!(
            new,
            "REM GENRE Rock\r\nPERFORMER \"A\"\r\nFILE \"02 Yeni Şarkı.flac\" WAVE\r\n  TRACK 01 AUDIO\r\n    INDEX 01 00:00:00\r\nFILE other.wav WAVE\r\n"
        );
        assert_eq!(rewrite_cue(sheet, &[("x".into(), "y".into())]), None);
        // The parser reads the result as intended.
        let parsed = crate::playlist::cue::parse(&new).expect("sheet");
        assert_eq!(parsed.files[0].path, "02 Yeni Şarkı.flac");
        assert_eq!(parsed.files[0].file_type, "WAVE");
    }

    #[test]
    fn encodings_round_trip() {
        for enc in [
            Encoding::Utf8,
            Encoding::Utf8Bom,
            Encoding::Utf16Le,
            Encoding::Utf16Be,
        ] {
            let text = "FILE \"Işık ğ.flac\" WAVE\n";
            let (back, got) = decode(&encode(text, enc));
            assert_eq!((back.as_str(), got), (text, enc));
        }
        // ANSI text comes back as UTF-8 with a BOM.
        let bytes = encode("FILE \"ş.flac\"\n", Encoding::Ansi);
        assert!(bytes.starts_with(UTF8_BOM));
        let refs = vec![("a.flac".to_owned(), "b.flac".to_owned())];
        // 0xFE is not UTF-8: read as ANSI, written as UTF-8 with a BOM.
        let out = rewrite(
            b"FILE \"a.flac\" WAVE\nTITLE \"\xFE\"\n",
            Rewrite::Cue,
            &refs,
        )
        .expect("changed");
        assert!(out.starts_with(UTF8_BOM));
        assert!(String::from_utf8_lossy(&out).contains("FILE \"b.flac\" WAVE"));
    }

    #[test]
    fn playlist_entries_follow_moves_and_folders() {
        let list = "#EXTM3U\r\n#EXTINF:100,A\r\n01 Old.flac\r\nC:\\Music\\Album\\02.flac\r\n..\\Other\\x.flac\r\nhttp://radio/stream\r\n";
        let from = PathBuf::from(r"C:\Music\Album");
        let to = PathBuf::from(r"D:\Out\Artist\Album");
        let moved = |abs: &str| -> Option<String> {
            match abs {
                r"C:\Music\Album\01 Old.flac" => Some(r"D:\Out\Artist\Album\01 New.flac".into()),
                r"C:\Music\Album\02.flac" => Some(r"D:\Out\Artist\Album\02 Two.flac".into()),
                _ => None,
            }
        };
        let refs = playlist_refs(list, &from, &to, &moved);
        assert_eq!(
            refs,
            vec![
                ("01 Old.flac".to_owned(), "01 New.flac".to_owned()),
                (
                    r"C:\Music\Album\02.flac".to_owned(),
                    r"D:\Out\Artist\Album\02 Two.flac".to_owned()
                ),
                // Not moved, but the playlist changes drive: absolute now.
                (
                    r"..\Other\x.flac".to_owned(),
                    r"C:\Music\Other\x.flac".to_owned()
                ),
            ]
        );
        let new = rewrite_playlist(list, &refs).expect("changed");
        assert!(new.starts_with("#EXTM3U\r\n#EXTINF:100,A\r\n01 New.flac\r\n"));
        assert!(new.ends_with("http://radio/stream\r\n"));
        // Same folder and nothing moved: nothing to change.
        assert!(playlist_refs(list, &from, &from, &|_| None).is_empty());
    }
}
