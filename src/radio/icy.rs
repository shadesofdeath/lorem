//! Shoutcast/Icecast stream helpers (README §14.1): ICY response headers,
//! in-band metadata removal (`icy-metaint`), `StreamTitle` parsing and
//! `.pls` / `.m3u` / `.m3u8` playlist resolution (HLS is rejected).
//!
//! The stream request itself must send `Icy-MetaData: 1` ([`REQUEST_HEADER`]).

use std::fmt;

use crate::net::http::NetError;
use crate::net::url;

/// Header asking the server to interleave metadata blocks.
pub const REQUEST_HEADER: (&str, &str) = ("Icy-MetaData", "1");

/// Delay before reconnect attempt `attempt` (1-based) after a dropped stream
/// (README §14.1: three attempts after 2, 4 and 8 s, then stop → `None`).
pub fn reconnect_delay_s(attempt: u32) -> Option<u64> {
    match attempt {
        1 => Some(2),
        2 => Some(4),
        3 => Some(8),
        _ => None,
    }
}

/// Radio failure.
///
/// Kept identical to `radio::browser::RadioError` so the two can later be
/// merged into one shared type without touching callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RadioError {
    /// Transport failure.
    Net(NetError),
    /// Unexpected HTTP status.
    Status(u16),
    /// Body is not in the expected format.
    Parse(String),
    /// The server reported an error (e.g. `"ok": false`).
    Api(String),
    /// The URL is an HLS stream (README §3: not supported).
    HlsNotSupported,
    /// A playlist without any usable stream URL.
    EmptyPlaylist,
}

impl fmt::Display for RadioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RadioError::Net(e) => write!(f, "radio: {e}"),
            // In the interface language (§18): shown in the radio browser and
            // the status bar.
            RadioError::Status(status) => {
                f.write_str(&crate::t!("net.radio_http", status = status))
            }
            RadioError::Parse(msg) => f.write_str(&crate::t!("net.radio_invalid", message = msg)),
            RadioError::Api(msg) => f.write_str(&crate::t!("net.radio_error", message = msg)),
            RadioError::HlsNotSupported => f.write_str(crate::t!("net.radio_hls")),
            RadioError::EmptyPlaylist => f.write_str(crate::t!("net.radio_empty_playlist")),
        }
    }
}

impl std::error::Error for RadioError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RadioError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for RadioError {
    fn from(e: NetError) -> Self {
        RadioError::Net(e)
    }
}

/// ICY values from a stream response.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IcyHeaders {
    /// Audio bytes between metadata blocks (`icy-metaint`; 0 or invalid → `None`).
    pub metaint: Option<usize>,
    /// Station name (`icy-name`).
    pub name: Option<String>,
    /// kbit/s (`icy-br`; the first number of lists such as `128,128`).
    pub bitrate: Option<u32>,
    /// MIME type without parameters, lower-case (`content-type`).
    pub content_type: Option<String>,
}

/// Reads the ICY headers (names case-insensitive; the first occurrence wins).
pub fn parse_headers(headers: &[(String, String)]) -> IcyHeaders {
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    };
    IcyHeaders {
        metaint: get("icy-metaint")
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|n| *n > 0),
        name: get("icy-name").map(str::to_string),
        bitrate: get("icy-br").and_then(|v| {
            let first = v.split([',', ';', ' ']).next().unwrap_or("");
            first.trim().parse::<u32>().ok()
        }),
        content_type: get("content-type")
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|v| !v.is_empty()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DemuxState {
    /// Audio bytes left before the next metadata length byte.
    Audio(usize),
    /// Next byte is the metadata length (× 16).
    Length,
    /// Metadata bytes left in the current block.
    Meta(usize),
}

/// Separates ICY metadata blocks from the audio bytes of a stream, across
/// arbitrary chunk boundaries.
#[derive(Debug, Clone)]
pub struct IcyDemux {
    metaint: usize,
    state: DemuxState,
    block: Vec<u8>,
    title: Option<String>,
}

impl IcyDemux {
    /// `metaint` from [`IcyHeaders::metaint`]; 0 passes everything through as audio.
    pub fn new(metaint: usize) -> Self {
        Self {
            metaint,
            state: DemuxState::Audio(metaint),
            block: Vec::new(),
            title: None,
        }
    }

    /// The current `StreamTitle`, if any has been seen.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// Appends the audio bytes of `input` to `audio_out` and consumes the
    /// metadata. Returns the new `StreamTitle` when a block completed in this
    /// chunk changed it (an explicitly empty title is reported as `""`);
    /// blocks without `StreamTitle` and repeats of the same title return `None`.
    pub fn push(&mut self, input: &[u8], audio_out: &mut Vec<u8>) -> Option<String> {
        if self.metaint == 0 {
            audio_out.extend_from_slice(input);
            return None;
        }
        let mut changed = false;
        let mut rest = input;
        while !rest.is_empty() {
            match self.state {
                DemuxState::Audio(left) => {
                    let n = left.min(rest.len());
                    let Some((audio, tail)) = rest.split_at_checked(n) else {
                        break;
                    };
                    audio_out.extend_from_slice(audio);
                    rest = tail;
                    self.state = if n == left {
                        DemuxState::Length
                    } else {
                        DemuxState::Audio(left - n)
                    };
                }
                DemuxState::Length => {
                    let Some((&len, tail)) = rest.split_first() else {
                        break;
                    };
                    rest = tail;
                    let block_len = usize::from(len) * 16;
                    self.state = if block_len == 0 {
                        DemuxState::Audio(self.metaint)
                    } else {
                        self.block.clear();
                        DemuxState::Meta(block_len)
                    };
                }
                DemuxState::Meta(left) => {
                    let n = left.min(rest.len());
                    let Some((meta, tail)) = rest.split_at_checked(n) else {
                        break;
                    };
                    self.block.extend_from_slice(meta);
                    rest = tail;
                    if n == left {
                        if let Some(title) = parse_stream_title(&self.block) {
                            if self.title.as_deref() != Some(title.as_str()) {
                                self.title = Some(title);
                                changed = true;
                            }
                        }
                        self.block.clear();
                        self.state = DemuxState::Audio(self.metaint);
                    } else {
                        self.state = DemuxState::Meta(left - n);
                    }
                }
            }
        }
        if changed {
            self.title.clone()
        } else {
            None
        }
    }
}

/// Extracts `StreamTitle` from a metadata block such as
/// `StreamTitle='Guns N' Roses - Don't Cry';StreamUrl='';\0\0`. Quotes inside
/// the title are kept (the value ends at the `';` that is followed by the end
/// of the block or the next `Key='`); trailing NULs are ignored; the value is
/// decoded as UTF-8, else Latin-1 (with the Windows-1252 characters in
/// 0x80–0x9F, as browsers do) and trimmed. `None` if there is no `StreamTitle`.
pub fn parse_stream_title(block: &[u8]) -> Option<String> {
    const KEY: &[u8] = b"streamtitle='";
    let end = block.iter().rposition(|&b| b != 0).map_or(0, |p| p + 1);
    let data = block.get(..end)?;
    let start = data
        .windows(KEY.len())
        .position(|w| w.eq_ignore_ascii_case(KEY))?
        + KEY.len();
    let value = data.get(start..)?;
    let raw = value.get(..value_end(value))?;
    Some(decode_text(raw).trim().to_string())
}

/// Length of a quoted ICY value whose opening quote has been consumed.
fn value_end(value: &[u8]) -> usize {
    for (i, &b) in value.iter().enumerate() {
        if b != b'\'' {
            continue;
        }
        match value.get(i + 1..).and_then(<[u8]>::split_first) {
            None => return i,
            Some((&b';', after)) if is_block_tail(after) => return i,
            _ => {}
        }
    }
    value.len()
}

/// `true` if `rest` (what follows a `';`) is the end of the block or starts
/// the next `Key='…` pair.
fn is_block_tail(rest: &[u8]) -> bool {
    let rest = rest.trim_ascii_start();
    if rest.is_empty() {
        return true;
    }
    let key_len = rest
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
        .count();
    key_len > 0 && rest.get(key_len..).is_some_and(|r| r.starts_with(b"='"))
}

/// UTF-8 if valid, otherwise Latin-1 with Windows-1252's 0x80–0x9F characters.
fn decode_text(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) => s.to_string(),
        Err(_) => raw.iter().map(|&b| cp1252(b)).collect(),
    }
}

fn cp1252(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => char::from(b),
    }
}

/// Splits `Artist - Title` on the first `" - "`. Without a separator (or with
/// an empty side) the whole non-empty text is the title.
pub fn split_artist_title(s: &str) -> (Option<String>, String) {
    match s.split_once(" - ") {
        Some((artist, title)) => {
            let (artist, title) = (artist.trim(), title.trim());
            match (artist.is_empty(), title.is_empty()) {
                (false, false) => (Some(artist.to_string()), title.to_string()),
                (true, _) => (None, title.to_string()),
                (false, true) => (None, artist.to_string()),
            }
        }
        None => (None, s.trim().to_string()),
    }
}

/// Playlist formats understood by [`resolve_playlist`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistKind {
    Pls,
    M3u,
}

/// Playlist format implied by the content type or, failing that, the URL's
/// extension (`.pls`, `.m3u`, `.m3u8`).
pub fn playlist_kind(content_type: Option<&str>, url: &str) -> Option<PlaylistKind> {
    let mime = content_type
        .map(|c| {
            c.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    match mime.as_str() {
        "audio/x-scpls"
        | "audio/scpls"
        | "audio/x-pls"
        | "application/pls"
        | "application/x-scpls" => {
            return Some(PlaylistKind::Pls);
        }
        "audio/x-mpegurl"
        | "audio/mpegurl"
        | "application/x-mpegurl"
        | "application/mpegurl"
        | "application/vnd.apple.mpegurl"
        | "audio/m3u"
        | "audio/x-m3u" => {
            return Some(PlaylistKind::M3u);
        }
        _ => {}
    }
    let path = url_path_lower(url);
    if path.ends_with(".pls") {
        Some(PlaylistKind::Pls)
    } else if path.ends_with(".m3u") || path.ends_with(".m3u8") {
        Some(PlaylistKind::M3u)
    } else {
        None
    }
}

/// `true` if the URL or content type denotes a playlist to resolve rather
/// than an audio stream.
pub fn is_playlist(content_type: Option<&str>, url: &str) -> bool {
    playlist_kind(content_type, url).is_some()
}

/// URL-only HLS check: the path ends with `.m3u8`. Directory stations carry
/// an authoritative `hls` flag; for other links the fetched body decides —
/// [`resolve_playlist`] rejects real HLS playlists (`#EXT-X-` tags) and
/// resolves plain UTF-8 M3U lists normally.
pub fn is_hls_url(url: &str) -> bool {
    url_path_lower(url).ends_with(".m3u8")
}

/// Resolves a `.pls` / `.m3u` / `.m3u8` playlist body to stream URLs, in
/// playlist order, relative entries resolved against `url`, duplicates and
/// non-HTTP(S) entries dropped. The format comes from the body (`[playlist]`,
/// `#EXTM3U`), else `content_type`, else the URL extension, else M3U.
///
/// Errors: [`RadioError::HlsNotSupported`] (Display: "HLS streams are not
/// supported") for an HLS playlist (any `#EXT-X-` tag), and
/// [`RadioError::EmptyPlaylist`] when no usable URL remains.
pub fn resolve_playlist(
    content_type: Option<&str>,
    url: &str,
    body: &str,
) -> Result<Vec<String>, RadioError> {
    let body = body.strip_prefix('\u{feff}').unwrap_or(body);
    let lines: Vec<&str> = body
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.iter().any(|l| l.starts_with("#EXT-X-")) {
        return Err(RadioError::HlsNotSupported);
    }
    let sniffed = match lines.first() {
        Some(first) if first.eq_ignore_ascii_case("[playlist]") => Some(PlaylistKind::Pls),
        Some(first) if first.starts_with("#EXTM3U") => Some(PlaylistKind::M3u),
        _ => None,
    };
    let kind = sniffed
        .or_else(|| playlist_kind(content_type, url))
        .unwrap_or(PlaylistKind::M3u);
    let entries = match kind {
        PlaylistKind::Pls => pls_entries(&lines),
        PlaylistKind::M3u => lines
            .iter()
            .copied()
            .filter(|l| !l.starts_with('#'))
            .collect(),
    };
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        let resolved = url::join(url, entry);
        let is_http = url::parse(&resolved).is_some();
        if is_http && !out.contains(&resolved) {
            out.push(resolved);
        }
    }
    if out.is_empty() {
        Err(RadioError::EmptyPlaylist)
    } else {
        Ok(out)
    }
}

/// `FileN=` values of a PLS playlist ordered by N.
fn pls_entries<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let mut numbered: Vec<(u32, &str)> = lines
        .iter()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            let digits = key.get(4..)?;
            let is_file_key = key.get(..4)?.eq_ignore_ascii_case("file")
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit());
            is_file_key.then(|| (digits.parse().unwrap_or(u32::MAX), value.trim()))
        })
        .collect();
    numbered.sort_by_key(|(n, _)| *n);
    numbered.into_iter().map(|(_, v)| v).collect()
}

/// Lower-cased path of `url` without query and fragment.
fn url_path_lower(url: &str) -> String {
    let end = url.find(['?', '#']).unwrap_or(url.len());
    url.get(..end).unwrap_or(url).trim().to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn icy_headers() {
        let h = parse_headers(&headers(&[
            ("Content-Type", "Audio/MPEG; charset=x"),
            ("ICY-METAINT", " 16000 "),
            ("icy-name", "Harbour FM"),
            ("icy-br", "128,128"),
            ("icy-name", "second"),
        ]));
        assert_eq!(
            h,
            IcyHeaders {
                metaint: Some(16000),
                name: Some("Harbour FM".into()),
                bitrate: Some(128),
                content_type: Some("audio/mpeg".into()),
            }
        );
        let none = parse_headers(&headers(&[
            ("icy-metaint", "0"),
            ("icy-br", "fast"),
            ("icy-name", " "),
        ]));
        assert_eq!(none, IcyHeaders::default());
        assert_eq!(
            parse_headers(&headers(&[("icy-metaint", "-5")])).metaint,
            None
        );
        assert_eq!(REQUEST_HEADER, ("Icy-MetaData", "1"));
    }

    #[test]
    fn reconnect_schedule() {
        let delays: Vec<Option<u64>> = (0..=4).map(reconnect_delay_s).collect();
        assert_eq!(delays, vec![None, Some(2), Some(4), Some(8), None]);
    }

    #[test]
    fn stream_title_parsing() {
        let t = |b: &[u8]| parse_stream_title(b);
        assert_eq!(
            t(b"StreamTitle='Northern Static - Harbour Lights';"),
            Some("Northern Static - Harbour Lights".into())
        );
        assert_eq!(
            t(b"StreamTitle='Guns N' Roses - Don't Cry';StreamUrl='http://x';\0\0\0\0"),
            Some("Guns N' Roses - Don't Cry".into())
        );
        assert_eq!(
            t(b"StreamTitle='Rock 'n';Roll';StreamUrl='';"),
            Some("Rock 'n';Roll".into())
        );
        assert_eq!(t(b"StreamTitle='It's';"), Some("It's".into()));
        assert_eq!(t(b"StreamTitle='';StreamUrl='';\0\0"), Some(String::new()));
        assert_eq!(t(b"StreamTitle='  padded  '; \0"), Some("padded".into()));
        assert_eq!(
            t(b"StreamTitle='No terminator"),
            Some("No terminator".into())
        );
        assert_eq!(t(b"StreamTitle='Quote end'"), Some("Quote end".into()));
        assert_eq!(t(b"streamtitle='lower';"), Some("lower".into()));
        assert_eq!(t(b"StreamUrl='http://x';\0"), None);
        assert_eq!(t(b"\0\0\0\0"), None);
        assert_eq!(t(b""), None);
        assert_eq!(
            t("StreamTitle='Işık – Çay';".as_bytes()),
            Some("Işık – Çay".into())
        );
        assert_eq!(
            t(b"StreamTitle='Caf\xE9 del Mar';"),
            Some("Café del Mar".into())
        );
        assert_eq!(
            t(b"StreamTitle='Don\x92t \x96 Stop';"),
            Some("Don\u{2019}t \u{2013} Stop".into())
        );
    }

    #[test]
    fn artist_title_split() {
        assert_eq!(
            split_artist_title("Northern Static - Harbour Lights"),
            (Some("Northern Static".into()), "Harbour Lights".into())
        );
        assert_eq!(
            split_artist_title("A - B - C"),
            (Some("A".into()), "B - C".into())
        );
        assert_eq!(
            split_artist_title("Just a title"),
            (None, "Just a title".into())
        );
        assert_eq!(
            split_artist_title("Jean-Michel Jarre-Oxygene"),
            (None, "Jean-Michel Jarre-Oxygene".into())
        );
        assert_eq!(split_artist_title(" - Title"), (None, "Title".into()));
        assert_eq!(split_artist_title("Artist - "), (None, "Artist".into()));
        assert_eq!(split_artist_title("  "), (None, String::new()));
    }

    /// Builds an ICY stream: `blocks.len()` audio periods of `metaint` bytes,
    /// each followed by a metadata block (`None` = zero-length block).
    fn icy_stream(metaint: usize, blocks: &[Option<&str>]) -> (Vec<u8>, Vec<u8>) {
        let mut stream = Vec::new();
        let mut audio = Vec::new();
        let mut counter = 0u32;
        for block in blocks {
            for _ in 0..metaint {
                let byte = (counter % 251) as u8;
                counter += 1;
                stream.push(byte);
                audio.push(byte);
            }
            match block {
                None => stream.push(0),
                Some(text) => {
                    let mut meta = text.as_bytes().to_vec();
                    let padded = meta.len().div_ceil(16) * 16;
                    meta.resize(padded, 0);
                    stream.push((padded / 16) as u8);
                    stream.extend_from_slice(&meta);
                }
            }
        }
        // Trailing partial audio period.
        for _ in 0..metaint / 3 {
            let byte = (counter % 251) as u8;
            counter += 1;
            stream.push(byte);
            audio.push(byte);
        }
        (stream, audio)
    }

    fn feed(
        demux: &mut IcyDemux,
        stream: &[u8],
        sizes: &mut dyn FnMut() -> usize,
    ) -> (Vec<u8>, Vec<String>) {
        let mut audio = Vec::new();
        let mut titles = Vec::new();
        let mut rest = stream;
        while !rest.is_empty() {
            let n = sizes().clamp(1, rest.len());
            let (chunk, tail) = rest.split_at(n);
            if let Some(title) = demux.push(chunk, &mut audio) {
                titles.push(title);
            }
            rest = tail;
        }
        (audio, titles)
    }

    #[test]
    fn demux_metaint_16000_any_chunking() {
        let long_title = format!("StreamTitle='{}';", "x".repeat(4000));
        let blocks = [
            Some("StreamTitle='Northern Static - Harbour Lights';StreamUrl='';"),
            None,
            Some("StreamTitle='Northern Static - Harbour Lights';"),
            Some("StreamTitle='Mara Velden - Glass Orchard';"),
            Some("StreamUrl='http://ad.test/';"),
            Some(long_title.as_str()),
            None,
            Some("StreamTitle='';"),
            Some("StreamTitle='Halvard Trio - Lantern';"),
        ];
        let expected_titles = vec![
            "Northern Static - Harbour Lights".to_string(),
            "Mara Velden - Glass Orchard".to_string(),
            "x".repeat(4000),
            String::new(),
            "Halvard Trio - Lantern".to_string(),
        ];
        let (stream, expected_audio) = icy_stream(16000, &blocks);

        for size in [1usize, 2, 3, 7, 15, 16, 17, 255, 4080, 4096, 4999, 5000] {
            let mut demux = IcyDemux::new(16000);
            let (audio, titles) = feed(&mut demux, &stream, &mut || size);
            assert!(
                audio == expected_audio,
                "audio mismatch with chunk size {size}"
            );
            assert_eq!(titles, expected_titles, "chunk size {size}");
            assert_eq!(demux.title(), Some("Halvard Trio - Lantern"));
        }

        // Pseudo-random chunk sizes 1..=5000.
        for seed in [1u64, 99, 12345] {
            let mut state = seed;
            let mut next = move || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state % 5000) as usize + 1
            };
            let mut demux = IcyDemux::new(16000);
            let (audio, titles) = feed(&mut demux, &stream, &mut next);
            assert!(audio == expected_audio, "audio mismatch with seed {seed}");
            assert_eq!(titles, expected_titles, "seed {seed}");
        }
    }

    #[test]
    fn demux_reports_latest_title_when_several_blocks_arrive_at_once() {
        let blocks = [
            Some("StreamTitle='A';"),
            Some("StreamTitle='B';"),
            None,
            Some("StreamTitle='B';"),
        ];
        let (stream, expected_audio) = icy_stream(4, &blocks);
        let mut demux = IcyDemux::new(4);
        let mut audio = Vec::new();
        assert_eq!(demux.push(&stream, &mut audio), Some("B".into()));
        assert_eq!(audio, expected_audio);
        assert_eq!(demux.push(&[], &mut audio), None);
    }

    #[test]
    fn demux_without_metaint_passes_through() {
        let mut demux = IcyDemux::new(0);
        let mut audio = vec![9];
        assert_eq!(demux.push(b"StreamTitle='x';", &mut audio), None);
        assert_eq!(audio, b"\x09StreamTitle='x';");
        assert_eq!(demux.title(), None);
    }

    #[test]
    fn pls_resolution() {
        let body = "[playlist]\r\nNumberOfEntries=3\r\nFile2=http://backup.test:8000/stream\r\nTitle2=Backup\r\n\
                    File1=http://main.test/stream\r\nLength1=-1\r\nfile3=relative/aac\r\nFile10=mms://old.test/x\r\nVersion=2\r\n";
        assert_eq!(
            resolve_playlist(
                Some("audio/x-scpls"),
                "http://dir.test/station/listen.pls",
                body
            )
            .unwrap(),
            vec![
                "http://main.test/stream",
                "http://backup.test:8000/stream",
                "http://dir.test/station/relative/aac",
            ]
        );
    }

    #[test]
    fn m3u_resolution() {
        let body = "\u{feff}#EXTM3U\n#EXTINF:-1,Harbour FM\nhttp://main.test/stream\n\n# comment\n/abs/path.mp3\nhttp://main.test/stream\nrtsp://x.test/y\n";
        assert_eq!(
            resolve_playlist(None, "https://dir.test/lists/x.m3u8?token=1", body).unwrap(),
            vec!["http://main.test/stream", "https://dir.test/abs/path.mp3"]
        );
        // Plain list without header, detected from the extension; old Mac line ends.
        assert_eq!(
            resolve_playlist(
                None,
                "http://d.test/a.m3u",
                "http://a.test/1\rhttp://a.test/2"
            )
            .unwrap(),
            vec!["http://a.test/1", "http://a.test/2"]
        );
    }

    #[test]
    fn body_signature_beats_wrong_content_type() {
        let pls = "[playlist]\nFile1=http://s.test/live\n";
        assert_eq!(
            resolve_playlist(Some("audio/x-mpegurl"), "http://d.test/x", pls).unwrap(),
            vec!["http://s.test/live"]
        );
    }

    #[test]
    fn hls_is_rejected() {
        let body = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXTINF:10.0,\nseg1.aac\n";
        let err = resolve_playlist(
            Some("application/vnd.apple.mpegurl"),
            "https://h.test/live.m3u8",
            body,
        )
        .unwrap_err();
        assert_eq!(err, RadioError::HlsNotSupported);
        assert_eq!(err.to_string(), "HLS streams are not supported");
        let master = "#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=128000\r\nlow/index.m3u8\r\n";
        assert_eq!(
            resolve_playlist(None, "https://h.test/master.m3u8", master),
            Err(RadioError::HlsNotSupported)
        );
    }

    #[test]
    fn empty_playlists_are_errors() {
        assert_eq!(
            resolve_playlist(
                None,
                "http://d.test/x.pls",
                "[playlist]\nNumberOfEntries=0\n"
            ),
            Err(RadioError::EmptyPlaylist)
        );
        assert_eq!(
            resolve_playlist(None, "http://d.test/x.m3u", "#EXTM3U\n"),
            Err(RadioError::EmptyPlaylist)
        );
        assert_eq!(
            resolve_playlist(None, "http://d.test/x.m3u", ""),
            Err(RadioError::EmptyPlaylist)
        );
        assert_eq!(
            RadioError::EmptyPlaylist.to_string(),
            "playlist contains no stream URL"
        );
    }

    #[test]
    fn playlist_detection_and_hls_urls() {
        assert_eq!(
            playlist_kind(Some("audio/x-scpls"), "http://x/stream"),
            Some(PlaylistKind::Pls)
        );
        assert_eq!(
            playlist_kind(Some("Audio/X-MpegURL; charset=utf-8"), "http://x/"),
            Some(PlaylistKind::M3u)
        );
        assert_eq!(
            playlist_kind(Some("audio/mpeg"), "http://x/listen.PLS?sid=1"),
            Some(PlaylistKind::Pls)
        );
        assert_eq!(
            playlist_kind(None, "http://x/a.m3u8#t"),
            Some(PlaylistKind::M3u)
        );
        assert_eq!(
            playlist_kind(Some("audio/mpeg"), "http://x/stream.mp3"),
            None
        );
        assert!(is_playlist(None, "http://x/listen.m3u"));
        assert!(!is_playlist(Some("audio/aac"), "http://x/live"));

        assert!(is_hls_url("https://cdn.test/live/master.m3u8"));
        assert!(is_hls_url("https://cdn.test/live/INDEX.M3U8?token=abc"));
        assert!(!is_hls_url("https://cdn.test/list.m3u"));
        assert!(!is_hls_url("https://cdn.test/listen.pls"));
        assert!(!is_hls_url("https://cdn.test/stream?format=.m3u8"));
    }
}
