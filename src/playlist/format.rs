//! M3U / M3U8 / PLS import and export (README §14.1, §15 "M3U/M3U8/PLS",
//! §15 "Saklama").
//!
//! Readers accept a UTF-8 BOM and LF / CRLF / CR line ends, skip blank lines
//! and comments, and resolve every location with [`resolve_location`]
//! (relative paths against the playlist folder, `file:` URLs to paths). An
//! `#EXTINF` line applies to the next location only. URL entries without a
//! duration get `-1`. Writers use CRLF. Paths follow Windows rules (`\` and `/`
//! both separate, drive letters and UNC shares, case-insensitive comparison)
//! regardless of the host OS.
//!
//! CUE sheet tracks (§9 "her track sanal öğe `path#N`") are written as their image's
//! location followed by `#N` and read back from that form (a `#` and digits after a
//! file name with an extension). M3U also keeps their region in a
//! `#EXTLOREM-REGION:<start_ms>,<end_ms>` line before the location (an empty end
//! means "to the end of the file"); like `#EXTINF` it applies to the next location.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// One playlist entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// Absolute local path or URL (a virtual track's image file).
    pub location: String,
    pub title: Option<String>,
    /// Duration in seconds; `-1` for streams and unknown durations.
    pub duration_s: Option<i64>,
    /// Virtual track number (CUE sheet tracks, `path#N`); 0 = the whole file.
    pub subsong: u32,
    /// A virtual track's region in its file (M3U only; 0 / `None` when unknown).
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

/// M3U line holding a virtual track's region.
const REGION_TAG: &str = "#EXTLOREM-REGION:";

/// Parses an M3U / M3U8 playlist (extended or plain).
pub fn parse_m3u(text: &str, base_dir: Option<&Path>) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut info: Option<(Option<i64>, Option<String>)> = None;
    let mut region: Option<(u64, Option<u64>)> = None;
    for raw in split_lines(text) {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('#') {
            if let Some(rest) = strip_prefix_ci(line, "#EXTINF:") {
                info = Some(parse_extinf(rest));
            } else if let Some(rest) = strip_prefix_ci(line, REGION_TAG) {
                region = parse_region(rest);
            }
            continue;
        }
        let (duration_s, title) = info.take().unwrap_or_default();
        let mut e = make_entry(resolve_location(line, base_dir), title, duration_s);
        if let Some((start, end)) = region.take().filter(|_| e.subsong > 0) {
            e.start_ms = start;
            e.end_ms = end;
        }
        entries.push(e);
    }
    entries
}

/// Parses a PLS playlist (`FileN=`, `TitleN=`, `LengthN=`; keys are
/// case-insensitive, entries are ordered by `N`, entries without `FileN` are
/// dropped).
pub fn parse_pls(text: &str, base_dir: Option<&Path>) -> Vec<Entry> {
    #[derive(Default)]
    struct Slot {
        file: Option<String>,
        title: Option<String>,
        length: Option<i64>,
    }
    enum Key {
        File,
        Title,
        Length,
    }
    let mut slots: BTreeMap<u64, Slot> = BTreeMap::new();
    for raw in split_lines(text) {
        let Some((key, value)) = raw.trim().split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        let (kind, num) = if let Some(n) = key.strip_prefix("file") {
            (Key::File, n)
        } else if let Some(n) = key.strip_prefix("title") {
            (Key::Title, n)
        } else if let Some(n) = key.strip_prefix("length") {
            (Key::Length, n)
        } else {
            continue;
        };
        if !is_digits(num) {
            continue;
        }
        let Ok(n) = num.parse::<u64>() else {
            continue;
        };
        let slot = slots.entry(n).or_default();
        let owned = (!value.is_empty()).then(|| value.to_string());
        match kind {
            Key::File => slot.file = owned,
            Key::Title => slot.title = owned,
            Key::Length => slot.length = parse_seconds(value),
        }
    }
    slots
        .into_values()
        .filter_map(|s| {
            let file = s.file?;
            Some(make_entry(
                resolve_location(&file, base_dir),
                s.title,
                s.length,
            ))
        })
        .collect()
}

/// Parses by extension (`.m3u`, `.m3u8`, `.pls`, case-insensitive; a URL's
/// query and fragment are ignored), else by content: a `[playlist]` header or
/// `FileN=` lines mean PLS, anything else is read as M3U.
pub fn detect_and_parse(file_name: &str, text: &str, base_dir: Option<&Path>) -> Vec<Entry> {
    match extension(file_name).as_deref() {
        Some("pls") => parse_pls(text, base_dir),
        Some("m3u" | "m3u8") => parse_m3u(text, base_dir),
        _ if looks_like_pls(text) => parse_pls(text, base_dir),
        _ => parse_m3u(text, base_dir),
    }
}

/// Writes an extended M3U (`#EXTM3U`, CRLF; encode as UTF-8 without BOM).
/// Each entry gets an `#EXTINF:<seconds>,<title>` line when it has a duration
/// or title, and always when it is a URL (`#EXTINF:-1,<name>` for streams);
/// an unknown duration is written as `-1`. With `relative` and a `base_dir`,
/// local paths on the same drive / share are written relative to it. Virtual
/// tracks get their region line and `#N` after the location.
pub fn write_m3u8(entries: &[Entry], base_dir: Option<&Path>, relative: bool) -> String {
    let mut out = String::from("#EXTM3U\r\n");
    for e in entries {
        let url = is_any_url(&e.location);
        if url || e.title.is_some() || e.duration_s.is_some() {
            let title = e.title.as_deref().map(one_line).unwrap_or_default();
            let _ = write!(out, "#EXTINF:{},{title}\r\n", e.duration_s.unwrap_or(-1));
        }
        let virtual_track = e.subsong > 0 && !url;
        if virtual_track {
            let end = e.end_ms.map(|v| v.to_string()).unwrap_or_default();
            let _ = write!(out, "{REGION_TAG}{},{end}\r\n", e.start_ms);
        }
        let location = match base_dir {
            Some(base) if relative && !url => relative_path(Path::new(&e.location), base)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| e.location.clone()),
            _ => e.location.clone(),
        };
        out.push_str(&one_line(&location));
        if virtual_track {
            let _ = write!(out, "#{}", e.subsong);
        }
        out.push_str("\r\n");
    }
    out
}

/// Writes a PLS playlist (version 2, CRLF). `TitleN` is omitted when there is
/// no title; `LengthN` is `-1` when the duration is unknown.
pub fn write_pls(entries: &[Entry]) -> String {
    let mut out = String::from("[playlist]\r\n");
    for (i, e) in entries.iter().enumerate() {
        let n = i + 1;
        let _ = write!(out, "File{n}={}", one_line(&e.location));
        if e.subsong > 0 && !is_any_url(&e.location) {
            let _ = write!(out, "#{}", e.subsong);
        }
        out.push_str("\r\n");
        if let Some(title) = &e.title {
            let _ = write!(out, "Title{n}={}\r\n", one_line(title));
        }
        let _ = write!(out, "Length{n}={}\r\n", e.duration_s.unwrap_or(-1));
    }
    let _ = write!(out, "NumberOfEntries={}\r\nVersion=2\r\n", entries.len());
    out
}

/// Whether an M3U text is an HLS playlist (contains any `#EXT-X-` tag).
pub fn is_hls(text: &str) -> bool {
    split_lines(text).any(|l| strip_prefix_ci(l.trim_start(), "#EXT-X-").is_some())
}

/// Whether `s` is a stream URL: `http://`, `https://` or `icy://`
/// (case-insensitive).
pub fn is_url(s: &str) -> bool {
    let s = s.trim_start();
    ["http://", "https://", "icy://"]
        .iter()
        .any(|p| strip_prefix_ci(s, p).is_some())
}

/// `target` relative to the directory `base`, using `..\` and comparing
/// components case-insensitively. Both must be absolute on the same drive or
/// UNC share, otherwise `None`; equal paths give `.`.
pub fn relative_path(target: &Path, base: &Path) -> Option<PathBuf> {
    let t = WinPath::parse(&target.to_string_lossy());
    let b = WinPath::parse(&base.to_string_lossy());
    if !t.is_absolute() || !b.is_absolute() || !eq_ci(&t.prefix, &b.prefix) {
        return None;
    }
    let common = t
        .parts
        .iter()
        .zip(&b.parts)
        .take_while(|(x, y)| eq_ci(x, y))
        .count();
    let mut parts: Vec<&str> = vec![".."; b.parts.len().saturating_sub(common)];
    parts.extend(t.parts.iter().skip(common).map(String::as_str));
    if parts.is_empty() {
        return Some(PathBuf::from("."));
    }
    Some(PathBuf::from(parts.join("\\")))
}

/// Turns a playlist location into an absolute path or URL. URLs (any
/// `scheme://` except `file:`) are returned unchanged; `file:` URLs become
/// paths (percent-decoded); `/` becomes `\`; `.` and `..` are resolved;
/// relative and root-relative (`\dir\x`) paths are joined to `base_dir`.
/// Without `base_dir` a relative path stays relative. Surrounding whitespace
/// and double quotes are removed.
pub fn resolve_location(raw: &str, base_dir: Option<&Path>) -> String {
    let s = raw.trim();
    let s = s
        .strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(s)
        .trim();
    if s.is_empty() {
        return String::new();
    }
    if let Some(path) = file_url_to_path(s) {
        return WinPath::parse(&path).render();
    }
    if is_any_url(s) {
        return s.to_string();
    }
    let p = WinPath::parse(s);
    if p.is_absolute() {
        return p.render();
    }
    let Some(base) = base_dir else {
        return p.render();
    };
    let mut b = WinPath::parse(&base.to_string_lossy());
    if p.rooted {
        // `\dir\x.mp3`: from the root of the base's drive.
        b.parts.clear();
        b.rooted = true;
    } else if !p.prefix.is_empty() && !eq_ci(&p.prefix, &b.prefix) {
        // `D:x.mp3` with a base on another drive: take it from D:'s root.
        return WinPath { rooted: true, ..p }.render();
    }
    for part in &p.parts {
        b.push_components(part);
    }
    b.render()
}

fn make_entry(location: String, title: Option<String>, duration_s: Option<i64>) -> Entry {
    let duration_s = match duration_s {
        None if is_any_url(&location) => Some(-1),
        d => d,
    };
    let (location, subsong) = split_subsong(location);
    Entry {
        location,
        title,
        duration_s,
        subsong,
        ..Entry::default()
    }
}

/// `C:\x\album.flac#3` → (`C:\x\album.flac`, 3): the location of a virtual track.
/// URLs, and anything but `#` and 1–9 digits (not 0) after a file name with a short
/// alphanumeric extension, stay whole.
fn split_subsong(location: String) -> (String, u32) {
    if is_any_url(&location) {
        return (location, 0);
    }
    let parsed = location.rsplit_once('#').and_then(|(path, n)| {
        if !is_digits(n) || n.len() > 9 {
            return None;
        }
        let number = n.parse::<u32>().ok().filter(|&n| n > 0)?;
        let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
        let (stem, ext) = name.rsplit_once('.')?;
        let ext_ok = (1..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric());
        (ext_ok && !stem.is_empty()).then(|| (path.to_string(), number))
    });
    parsed.unwrap_or((location, 0))
}

/// `<start_ms>,<end_ms>` of a region line; an empty end is `None`.
fn parse_region(rest: &str) -> Option<(u64, Option<u64>)> {
    let (start, end) = rest.split_once(',')?;
    let start = start.trim().parse().ok()?;
    let end = end.trim();
    if end.is_empty() {
        return Some((start, None));
    }
    let end: u64 = end.parse().ok()?;
    (end > start).then_some((start, Some(end)))
}

/// `<seconds>[ attributes],<title>`; a comma inside quoted attributes does not
/// end the attributes.
fn parse_extinf(rest: &str) -> (Option<i64>, Option<String>) {
    let mut in_quotes = false;
    let comma = rest.char_indices().find_map(|(i, c)| {
        if c == '"' {
            in_quotes = !in_quotes;
        }
        (c == ',' && !in_quotes).then_some(i)
    });
    let (head, title) = match comma {
        Some(i) => (
            rest.get(..i).unwrap_or_default(),
            rest.get(i + 1..).unwrap_or_default(),
        ),
        None => (rest, ""),
    };
    let duration = head.split_whitespace().next().and_then(parse_seconds);
    let title = title.trim();
    (duration, (!title.is_empty()).then(|| title.to_string()))
}

/// Integer seconds; fractional values are rounded.
fn parse_seconds(s: &str) -> Option<i64> {
    if let Ok(v) = s.parse::<i64>() {
        return Some(v);
    }
    let f = s.parse::<f64>().ok().filter(|f| f.is_finite())?;
    // `as` saturates out-of-range values.
    Some(f.round() as i64)
}

/// Lowercase extension of a file name, path or URL.
fn extension(name: &str) -> Option<String> {
    let mut path = name.trim();
    if path.contains("://") {
        path = path.split(['?', '#']).next().unwrap_or(path);
    }
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let (_, ext) = file.rsplit_once('.')?;
    Some(ext.to_ascii_lowercase())
}

fn looks_like_pls(text: &str) -> bool {
    let first = split_lines(text).map(str::trim).find(|l| !l.is_empty());
    if first.is_some_and(|l| l.eq_ignore_ascii_case("[playlist]")) {
        return true;
    }
    split_lines(text).any(|l| {
        l.trim()
            .split_once('=')
            .is_some_and(|(key, _)| strip_prefix_ci(key.trim(), "file").is_some_and(is_digits))
    })
}

/// URL check used for locations: stream URLs plus any other `scheme://`.
fn is_any_url(s: &str) -> bool {
    is_url(s) || has_scheme(s)
}

/// `scheme://…` with a scheme of at least two characters (so `C://x` is a path).
fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.trim_start().split_once("://") else {
        return false;
    };
    scheme.len() >= 2
        && scheme
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// `file:` URL → Windows path text (not yet normalized); `None` for other input.
fn file_url_to_path(s: &str) -> Option<String> {
    let rest = strip_prefix_ci(s, "file:")?;
    let slashes = rest
        .bytes()
        .take_while(|&b| b == b'/' || b == b'\\')
        .count();
    let after = rest.get(slashes..).unwrap_or_default();
    let path = match slashes {
        2 => {
            // file://host/path
            let (host, path) = after.split_once(['/', '\\']).unwrap_or((after, ""));
            let host = percent_decode(host);
            let path = percent_decode(path);
            if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
                path
            } else if has_drive(&host) && host.len() == 2 {
                format!("{host}\\{path}")
            } else {
                format!("\\\\{host}\\{path}")
            }
        }
        n if n >= 4 => format!("\\\\{}", percent_decode(after)),
        3 => {
            let path = percent_decode(after);
            if has_drive(&path) || path.get(..2).is_some_and(|d| d.ends_with('|')) {
                path
            } else {
                format!("\\{path}")
            }
        }
        _ => percent_decode(after),
    };
    // `C|` is an old spelling of `C:`.
    let bytes = path.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b'|') {
        let drive = path.get(..1).unwrap_or_default();
        return Some(format!("{drive}:{}", path.get(2..).unwrap_or_default()));
    }
    Some(path)
}

/// Decodes `%XX` escapes as UTF-8 (lossy); malformed escapes stay as text.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%' {
            let value = bytes
                .get(i + 1..i + 3)
                .filter(|h| h.iter().all(u8::is_ascii_hexdigit))
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(v) = value {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A Windows path split into prefix, root flag and normalized components.
struct WinPath {
    /// `C:` or `\\server\share`; empty for relative and root-relative paths.
    prefix: String,
    /// Starts at the root (`C:\…`, `\\server\share\…`, `\…`).
    rooted: bool,
    /// Components without `.`, with `..` resolved where possible.
    parts: Vec<String>,
}

impl WinPath {
    fn parse(input: &str) -> WinPath {
        let s = input.replace('/', "\\");
        let mut rest = s.as_str();
        let mut unc = false;
        if let Some(r) = strip_prefix_ci(rest, "\\\\?\\UNC\\") {
            rest = r;
            unc = true;
        } else if let Some(r) = rest
            .strip_prefix("\\\\?\\")
            .or_else(|| rest.strip_prefix("\\\\.\\"))
        {
            rest = r;
        } else if let Some(r) = rest.strip_prefix("\\\\") {
            rest = r;
            unc = true;
        }
        let (prefix, rooted, body) = if unc {
            let mut it = rest.splitn(3, '\\');
            let server = it.next().unwrap_or_default();
            let share = it.next().unwrap_or_default();
            (
                format!("\\\\{server}\\{share}"),
                true,
                it.next().unwrap_or_default(),
            )
        } else if has_drive(rest) {
            let body = rest.get(2..).unwrap_or_default();
            (
                rest.get(..2).unwrap_or_default().to_string(),
                body.starts_with('\\'),
                body,
            )
        } else {
            (String::new(), rest.starts_with('\\'), rest)
        };
        let mut path = WinPath {
            prefix,
            rooted,
            parts: Vec::new(),
        };
        path.push_components(body);
        path
    }

    /// Appends the components of `body`, resolving `.` and `..`; `..` at the
    /// root of an absolute path is dropped.
    fn push_components(&mut self, body: &str) {
        for comp in body.split('\\') {
            match comp {
                "" | "." => {}
                ".." => {
                    if self.parts.last().is_some_and(|p| p != "..") {
                        self.parts.pop();
                    } else if !self.rooted {
                        self.parts.push("..".to_string());
                    }
                }
                c => self.parts.push(c.to_string()),
            }
        }
    }

    fn is_absolute(&self) -> bool {
        self.rooted && !self.prefix.is_empty()
    }

    fn render(&self) -> String {
        let mut out = self.prefix.clone();
        if self.rooted {
            out.push('\\');
        }
        out.push_str(&self.parts.join("\\"));
        out
    }
}

fn has_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':')
}

fn eq_ci(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Lines of `text` without BOM; handles LF, CRLF and lone CR.
fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    let s = text.strip_prefix('\u{feff}').unwrap_or(text);
    let sep = if s.contains('\n') { '\n' } else { '\r' };
    s.split(sep)
}

/// Replaces line breaks so a value stays on one line.
fn one_line(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(location: &str, title: Option<&str>, duration_s: Option<i64>) -> Entry {
        Entry {
            location: location.to_string(),
            title: title.map(str::to_string),
            duration_s,
            ..Entry::default()
        }
    }

    /// A virtual track entry.
    fn v(location: &str, subsong: u32, start_ms: u64, end_ms: Option<u64>) -> Entry {
        Entry {
            location: location.to_string(),
            title: Some(format!("Track {subsong}")),
            duration_s: Some(1),
            subsong,
            start_ms,
            end_ms,
        }
    }

    fn base() -> &'static Path {
        Path::new(r"C:\Music\Playlists")
    }

    fn rel(target: &str, base: &str) -> Option<String> {
        relative_path(Path::new(target), Path::new(base)).map(|p| p.to_string_lossy().into_owned())
    }

    const M3U: &str = "#EXTM3U
#EXTINF:296,Northern Static - Harbour Lights
..\\Northern Static\\Low Tide Radio\\01 Harbour Lights.flac
#EXTINF:221,Static Bloom
Low Tide Radio/02 Static Bloom.flac
# a comment

C:\\Music\\Other\\x.mp3
#EXTINF:-1,Radio Station
http://stream.example.com:8000/live
";

    #[test]
    fn parse_extended_m3u() {
        assert_eq!(
            parse_m3u(M3U, Some(base())),
            [
                e(
                    r"C:\Music\Northern Static\Low Tide Radio\01 Harbour Lights.flac",
                    Some("Northern Static - Harbour Lights"),
                    Some(296)
                ),
                e(
                    r"C:\Music\Playlists\Low Tide Radio\02 Static Bloom.flac",
                    Some("Static Bloom"),
                    Some(221)
                ),
                e(r"C:\Music\Other\x.mp3", None, None),
                e(
                    "http://stream.example.com:8000/live",
                    Some("Radio Station"),
                    Some(-1)
                ),
            ]
        );
    }

    #[test]
    fn m3u_bom_crlf_and_cr() {
        let crlf = format!("\u{feff}{}", M3U.replace('\n', "\r\n"));
        assert_eq!(parse_m3u(&crlf, Some(base())), parse_m3u(M3U, Some(base())));
        let cr = M3U.replace('\n', "\r");
        assert_eq!(parse_m3u(&cr, Some(base())), parse_m3u(M3U, Some(base())));
    }

    #[test]
    fn extinf_applies_to_next_location_only() {
        let got = parse_m3u("#EXTINF:100,A\n#EXTGRP:group\na.mp3\nb.mp3\n", None);
        assert_eq!(
            got,
            [e("a.mp3", Some("A"), Some(100)), e("b.mp3", None, None)]
        );
        let got = parse_m3u("#EXTINF:1,old\n#EXTINF:2,new\nx.mp3\n", None);
        assert_eq!(got, [e("x.mp3", Some("new"), Some(2))]);
        assert!(parse_m3u("#EXTM3U\n#EXTINF:5,dangling\n", None).is_empty());
    }

    #[test]
    fn extinf_variants() {
        let src = "#EXTINF:-1 tvg-id=\"x\" group-title=\"News, Talk\",BBC, Radio 4\nhttp://a\n\
                   #EXTINF:,Only title\nb.mp3\n#EXTINF:123\nc.mp3\n#EXTINF: 296 , Spaced \nd.mp3\n\
                   #extinf:5,lower\ne.mp3\n#EXTINF:12.6,Float\nf.mp3\n#EXTINF:abc,Bad\ng.mp3\n";
        let got = parse_m3u(src, None);
        let info: Vec<(Option<i64>, Option<&str>)> = got
            .iter()
            .map(|x| (x.duration_s, x.title.as_deref()))
            .collect();
        assert_eq!(
            info,
            [
                (Some(-1), Some("BBC, Radio 4")),
                (None, Some("Only title")),
                (Some(123), None),
                (Some(296), Some("Spaced")),
                (Some(5), Some("lower")),
                (Some(13), Some("Float")),
                (None, Some("Bad")),
            ]
        );
    }

    #[test]
    fn plain_m3u_and_stream_durations() {
        let got = parse_m3u(
            "C:/Music/a.mp3\nhttp://radio.example/stream\nicy://x\n",
            None,
        );
        assert_eq!(
            got,
            [
                e(r"C:\Music\a.mp3", None, None),
                e("http://radio.example/stream", None, Some(-1)),
                e("icy://x", None, Some(-1)),
            ]
        );
    }

    #[test]
    fn m3u_file_urls_and_relative_without_base() {
        let got = parse_m3u(
            "file:///C:/Music/Mara%20Velden/Cold%20Fruit.flac\nsub\\a.mp3\n../b.mp3\n",
            None,
        );
        assert_eq!(
            got.iter().map(|x| x.location.as_str()).collect::<Vec<_>>(),
            [
                r"C:\Music\Mara Velden\Cold Fruit.flac",
                r"sub\a.mp3",
                r"..\b.mp3"
            ]
        );
    }

    const PLS: &str = "[playlist]
File1=http://radio.example/stream
Title1=Example Radio
Length1=-1
file2=..\\Albums\\song.mp3
title2=Song
LENGTH2=245
NumberOfEntries=2
Version=2
";

    #[test]
    fn parse_pls_basic() {
        assert_eq!(
            parse_pls(PLS, Some(base())),
            [
                e(
                    "http://radio.example/stream",
                    Some("Example Radio"),
                    Some(-1)
                ),
                e(r"C:\Music\Albums\song.mp3", Some("Song"), Some(245)),
            ]
        );
    }

    #[test]
    fn pls_order_missing_files_and_noise() {
        let src = "\u{feff}; comment\r\n[playlist]\r\n\r\nFile3 = c.mp3\r\nFile1=a.mp3\r\n\
                   Title2=orphan\r\nFileX=bad\r\nFile=bad\r\nTitle1=\r\nLength1=abc\r\n\
                   File99999999999999999999999=overflow\r\n";
        assert_eq!(
            parse_pls(src, None),
            [e("a.mp3", None, None), e("c.mp3", None, None)]
        );
    }

    #[test]
    fn detect_by_extension_and_content() {
        let m3u_text = "#EXTM3U\n#EXTINF:1,x\na.mp3\n";
        assert_eq!(detect_and_parse("list.PLS", PLS, None).len(), 2);
        assert_eq!(detect_and_parse(r"C:\x\list.m3u8", m3u_text, None).len(), 1);
        assert_eq!(detect_and_parse("list.M3U", m3u_text, None).len(), 1);
        assert_eq!(
            detect_and_parse("http://x.example/listen.pls?sid=1#top", PLS, None).len(),
            2
        );
        assert_eq!(detect_and_parse("radio", PLS, None).len(), 2);
        assert_eq!(
            detect_and_parse("radio.txt", "File1=a.mp3\n", None).len(),
            1
        );
        assert_eq!(
            detect_and_parse("radio.txt", m3u_text, None),
            parse_m3u(m3u_text, None)
        );
        assert_eq!(detect_and_parse("", "a.mp3\nb.mp3", None).len(), 2);
        // The extension wins over the content.
        assert_eq!(
            detect_and_parse("list.m3u", PLS, None)[0].location,
            "[playlist]"
        );
    }

    #[test]
    fn write_m3u8_absolute() {
        let entries = [
            e(
                r"C:\Music\a.flac",
                Some("Northern Static – Harbour Lights"),
                Some(296),
            ),
            e("http://radio.example/stream", Some("Example Radio"), None),
            e(r"D:\b.mp3", None, None),
            e(r"C:\c.mp3", None, Some(100)),
        ];
        assert_eq!(
            write_m3u8(&entries, None, false),
            "#EXTM3U\r\n#EXTINF:296,Northern Static – Harbour Lights\r\nC:\\Music\\a.flac\r\n\
             #EXTINF:-1,Example Radio\r\nhttp://radio.example/stream\r\nD:\\b.mp3\r\n\
             #EXTINF:100,\r\nC:\\c.mp3\r\n"
        );
        assert_eq!(write_m3u8(&[], None, true), "#EXTM3U\r\n");
    }

    #[test]
    fn write_m3u8_relative() {
        let entries = [
            e(r"C:\Music\Album\01.flac", None, None),
            e(r"c:\music\playlists\here.flac", None, None),
            e(r"D:\Other\x.mp3", None, None),
            e("https://radio.example/s", None, None),
        ];
        let text = write_m3u8(&entries, Some(base()), true);
        assert_eq!(
            text,
            "#EXTM3U\r\n..\\Album\\01.flac\r\nhere.flac\r\nD:\\Other\\x.mp3\r\n\
             #EXTINF:-1,\r\nhttps://radio.example/s\r\n"
        );
        // `relative == false` or no base keeps absolute paths.
        assert!(write_m3u8(&entries, Some(base()), false).contains(r"C:\Music\Album\01.flac"));
        assert!(write_m3u8(&entries, None, true).contains(r"C:\Music\Album\01.flac"));
    }

    #[test]
    fn write_m3u8_keeps_lines_intact() {
        let text = write_m3u8(
            &[e(r"C:\a.mp3", Some("two\r\nlines"), Some(1))],
            None,
            false,
        );
        assert_eq!(text, "#EXTM3U\r\n#EXTINF:1,two  lines\r\nC:\\a.mp3\r\n");
    }

    #[test]
    fn m3u8_round_trip() {
        let entries = vec![
            e(
                r"C:\Music\Northern Static\Low Tide Radio\01 Harbour Lights.flac",
                Some("Northern Static – Harbour Lights"),
                Some(296),
            ),
            e(r"C:\Music\Playlists\Çığ.flac", Some("Çığ"), Some(5)),
            e(r"E:\Elsewhere\x.mp3", None, None),
            e(
                "http://radio.example/stream",
                Some("Example Radio"),
                Some(-1),
            ),
        ];
        for relative in [false, true] {
            let text = write_m3u8(&entries, Some(base()), relative);
            assert_eq!(
                parse_m3u(&text, Some(base())),
                entries,
                "relative={relative}"
            );
        }
    }

    #[test]
    fn write_pls_format_and_round_trip() {
        let entries = vec![
            e(
                "http://radio.example/stream",
                Some("Example Radio"),
                Some(-1),
            ),
            e(r"C:\Music\song.mp3", None, Some(245)),
            e(r"C:\Music\unknown.mp3", Some("Unknown"), None),
        ];
        let text = write_pls(&entries);
        assert_eq!(
            text,
            "[playlist]\r\nFile1=http://radio.example/stream\r\nTitle1=Example Radio\r\n\
             Length1=-1\r\nFile2=C:\\Music\\song.mp3\r\nLength2=245\r\n\
             File3=C:\\Music\\unknown.mp3\r\nTitle3=Unknown\r\nLength3=-1\r\n\
             NumberOfEntries=3\r\nVersion=2\r\n"
        );
        let mut expected = entries.clone();
        expected[2].duration_s = Some(-1);
        assert_eq!(parse_pls(&text, None), expected);
        assert_eq!(
            write_pls(&[]),
            "[playlist]\r\nNumberOfEntries=0\r\nVersion=2\r\n"
        );
    }

    #[test]
    fn hls_detection() {
        assert!(is_hls("#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:10,\nseg1.ts\n"));
        assert!(is_hls("#EXTM3U\r\n  #ext-x-targetduration:10\r\n"));
        assert!(is_hls("\u{feff}#EXT-X-STREAM-INF:BANDWIDTH=1\nlow.m3u8"));
        assert!(!is_hls(
            "#EXTM3U\n#EXTINF:-1,#EXT-X- in a title\nhttp://x/s\n"
        ));
        assert!(!is_hls(""));
    }

    #[test]
    fn url_detection() {
        assert!(is_url("http://x"));
        assert!(is_url("HTTPS://X.example/a"));
        assert!(is_url("icy://radio"));
        assert!(is_url("  http://padded"));
        assert!(!is_url("ftp://x"));
        assert!(!is_url("httpx://x"));
        assert!(!is_url(r"C:\Music\a.mp3"));
        assert!(!is_url("http:/one-slash"));
        assert!(!is_url(""));
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            rel(r"C:\Music\Album\01.flac", r"C:\Music\Playlists").as_deref(),
            Some(r"..\Album\01.flac")
        );
        assert_eq!(
            rel(r"C:\Music\Playlists\a.flac", r"C:\Music\Playlists").as_deref(),
            Some("a.flac")
        );
        assert_eq!(
            rel(r"c:\music\ALBUM\x.flac", r"C:\Music\album").as_deref(),
            Some("x.flac")
        );
        assert_eq!(
            rel(r"C:\Müzik\Şarkı.flac", r"c:\MÜZIK").as_deref(),
            Some("Şarkı.flac")
        );
        assert_eq!(
            rel(r"C:\a.flac", r"C:\Music\Playlists\Deep").as_deref(),
            Some(r"..\..\..\a.flac")
        );
        assert_eq!(rel(r"C:\Music", r"C:\Music").as_deref(), Some("."));
        assert_eq!(
            rel(r"C:\Music\sub", r"C:\Music\sub\deeper").as_deref(),
            Some("..")
        );
        assert_eq!(
            rel("C:/Music/x.flac", r"C:\Music\").as_deref(),
            Some("x.flac")
        );
        assert_eq!(
            rel(
                r"C:\Music\Playlists\..\Album\.\x.flac",
                r"C:\Music\Playlists"
            )
            .as_deref(),
            Some(r"..\Album\x.flac")
        );
        assert_eq!(
            rel(r"\\nas\music\a\x.flac", r"\\NAS\Music\b").as_deref(),
            Some(r"..\a\x.flac")
        );
        assert_eq!(
            rel(r"\\?\C:\Music\x.flac", r"C:\Music").as_deref(),
            Some("x.flac")
        );
        assert_eq!(rel(r"D:\x.flac", r"C:\Music"), None);
        assert_eq!(rel(r"\\nas\other\x.flac", r"\\nas\music"), None);
        assert_eq!(rel(r"Music\x.flac", r"C:\Music"), None);
        assert_eq!(rel(r"C:\Music\x.flac", r"Music"), None);
        assert_eq!(rel(r"\Music\x.flac", r"C:\Music"), None);
    }

    #[test]
    fn resolve_relative_locations() {
        let b = Some(base());
        assert_eq!(resolve_location("a.mp3", b), r"C:\Music\Playlists\a.mp3");
        assert_eq!(resolve_location(r"..\a.mp3", b), r"C:\Music\a.mp3");
        assert_eq!(
            resolve_location(r".\sub\a.mp3", b),
            r"C:\Music\Playlists\sub\a.mp3"
        );
        assert_eq!(
            resolve_location("sub/a.mp3", b),
            r"C:\Music\Playlists\sub\a.mp3"
        );
        assert_eq!(resolve_location(r"..\..\..\..\a.mp3", b), r"C:\a.mp3");
        assert_eq!(
            resolve_location(r"\Other\a.mp3", Some(Path::new(r"D:\Lists"))),
            r"D:\Other\a.mp3"
        );
        assert_eq!(resolve_location("C:a.mp3", b), r"C:\Music\Playlists\a.mp3");
        assert_eq!(resolve_location("D:a.mp3", b), r"D:\a.mp3");
        assert_eq!(
            resolve_location("a.mp3", Some(Path::new(r"\\nas\music\lists"))),
            r"\\nas\music\lists\a.mp3"
        );
        assert_eq!(resolve_location("a.mp3", None), "a.mp3");
        assert_eq!(resolve_location(r"..\a.mp3", None), r"..\a.mp3");
        assert_eq!(resolve_location("   ", b), "");
    }

    #[test]
    fn resolve_absolute_locations() {
        let b = Some(base());
        assert_eq!(
            resolve_location("C:/Music/a.mp3", Some(Path::new(r"D:\x"))),
            r"C:\Music\a.mp3"
        );
        assert_eq!(resolve_location(r"C:\Music\..\a.mp3", None), r"C:\a.mp3");
        assert_eq!(
            resolve_location(r"C:\Music\\double\\a.mp3", None),
            r"C:\Music\double\a.mp3"
        );
        assert_eq!(
            resolve_location(r"\\nas\share\a.mp3", b),
            r"\\nas\share\a.mp3"
        );
        assert_eq!(
            resolve_location("//nas/share/a.mp3", b),
            r"\\nas\share\a.mp3"
        );
        assert_eq!(
            resolve_location(r#"  "C:\Music\a b.mp3"  "#, None),
            r"C:\Music\a b.mp3"
        );
        assert_eq!(
            resolve_location(r"\\?\C:\Music\a.mp3", None),
            r"C:\Music\a.mp3"
        );
    }

    #[test]
    fn resolve_file_urls() {
        let b = Some(base());
        assert_eq!(
            resolve_location("file:///C:/Music/a%20b%C3%A7.mp3", b),
            r"C:\Music\a bç.mp3"
        );
        assert_eq!(
            resolve_location("file://localhost/C:/x.mp3", None),
            r"C:\x.mp3"
        );
        assert_eq!(
            resolve_location("file://nas/share/x.mp3", None),
            r"\\nas\share\x.mp3"
        );
        assert_eq!(
            resolve_location("file:////nas/share/x.mp3", None),
            r"\\nas\share\x.mp3"
        );
        assert_eq!(resolve_location("FILE:///C|/x.mp3", None), r"C:\x.mp3");
        assert_eq!(resolve_location("file:/C:/x.mp3", None), r"C:\x.mp3");
        assert_eq!(resolve_location("file://C:/x.mp3", None), r"C:\x.mp3");
        assert_eq!(
            resolve_location("file:///C:/100%25%zz%4.mp3", None),
            r"C:\100%%zz%4.mp3"
        );
        assert_eq!(
            resolve_location("file:///home/user/x.mp3", None),
            r"\home\user\x.mp3"
        );
    }

    #[test]
    fn resolve_keeps_urls() {
        let b = Some(base());
        assert_eq!(
            resolve_location("http://Example.com/A B?x=1", b),
            "http://Example.com/A B?x=1"
        );
        assert_eq!(
            resolve_location("rtsp://host/stream", b),
            "rtsp://host/stream"
        );
        assert_eq!(resolve_location("icy://host:8000", b), "icy://host:8000");
        assert_eq!(resolve_location("C://Music/a.mp3", None), r"C:\Music\a.mp3");
    }

    #[test]
    fn virtual_tracks_round_trip() {
        let entries = vec![
            v(r"C:\Music\Album\image.flac", 1, 0, Some(296_000)),
            v(r"C:\Music\Album\image.flac", 2, 296_000, None),
            e(r"C:\Music\Song #1.mp3", Some("Plain"), Some(5)),
        ];
        let text = write_m3u8(&entries, Some(base()), true);
        assert_eq!(
            text,
            "#EXTM3U\r\n#EXTINF:1,Track 1\r\n#EXTLOREM-REGION:0,296000\r\n\
             ..\\Album\\image.flac#1\r\n#EXTINF:1,Track 2\r\n#EXTLOREM-REGION:296000,\r\n\
             ..\\Album\\image.flac#2\r\n#EXTINF:5,Plain\r\n..\\Song #1.mp3\r\n"
        );
        assert!(!is_hls(&text));
        for relative in [false, true] {
            let text = write_m3u8(&entries, Some(base()), relative);
            assert_eq!(
                parse_m3u(&text, Some(base())),
                entries,
                "relative={relative}"
            );
        }
        // PLS keeps the number (no region).
        let pls = write_pls(&entries);
        assert!(
            pls.contains("File2=C:\\Music\\Album\\image.flac#2\r\n"),
            "{pls}"
        );
        let read = parse_pls(&pls, None);
        assert_eq!(
            read.iter()
                .map(|x| (x.location.as_str(), x.subsong, x.start_ms, x.end_ms))
                .collect::<Vec<_>>(),
            [
                (r"C:\Music\Album\image.flac", 1, 0, None),
                (r"C:\Music\Album\image.flac", 2, 0, None),
                (r"C:\Music\Song #1.mp3", 0, 0, None),
            ]
        );
    }

    #[test]
    fn subsong_suffix_rules() {
        let split = |s: &str| split_subsong(s.to_string());
        assert_eq!(split(r"C:\a\x.flac#3"), (r"C:\a\x.flac".into(), 3));
        assert_eq!(split("x.ape#12"), ("x.ape".into(), 12));
        for whole in [
            r"C:\a\x.flac#0",
            r"C:\a\x.flac#",
            r"C:\a\x.flac#3a",
            r"C:\a\x.flac#1234567890",
            r"C:\a\Best of #2",
            r"C:\a\Vol. #2",
            r"C:\Mix #2\a.mp3",
            r"C:\a\.flac#2",
            "http://radio.example/live#1",
        ] {
            assert_eq!(split(whole), (whole.to_string(), 0), "{whole}");
        }
        // A region line only applies to the next location, and only to a virtual track.
        let got = parse_m3u(
            "#EXTLOREM-REGION:5,9\na.flac\n#EXTLOREM-REGION:1000,\nb.flac#4\n\
             #EXTLOREM-REGION:7,3\nc.flac#5\n#extlorem-region:x\nd.flac#6\ne.flac#7\n",
            None,
        );
        let regions: Vec<(u32, u64, Option<u64>)> = got
            .iter()
            .map(|x| (x.subsong, x.start_ms, x.end_ms))
            .collect();
        assert_eq!(
            regions,
            [
                (0, 0, None),
                (4, 1000, None),
                (5, 0, None),
                (6, 0, None),
                (7, 0, None)
            ]
        );
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%C3%A7%c3%a7"), "çç");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode("%2"), "%2");
        assert_eq!(percent_decode("%+1"), "%+1");
        assert_eq!(percent_decode("%FF"), "\u{FFFD}");
        assert_eq!(percent_decode("ç%41"), "çA");
    }
}
