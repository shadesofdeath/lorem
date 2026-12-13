//! Online album art (README §12 step 3): MusicBrainz release search → best
//! match's MBID → Cover Art Archive `front-500` image.
//!
//! MusicBrainz allows at most one request per second per IP
//! ([`MIN_INTERVAL_MS`], enforced by the caller) and requires a User-Agent
//! with contact information (`Lorem/<version> ( https://github.com/… )`).
//! The transport follows the Cover Art Archive's redirect to archive.org.

use std::fmt;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::net::http::{self, Http, NetError, Request, Response};
use crate::net::url;

/// MusicBrainz web service root.
pub const API_ROOT: &str = "https://musicbrainz.org/ws/2";
/// Cover Art Archive root.
pub const CAA_ROOT: &str = "https://coverartarchive.org";
/// Minimum spacing between MusicBrainz requests (1 request/s per IP).
pub const MIN_INTERVAL_MS: u64 = 1_000;
/// Lowest search score accepted without an exact title + artist match.
pub const MIN_SCORE: u32 = 90;
/// First back-off step after a 503; doubles with every further attempt.
pub const BACKOFF_BASE_S: u64 = 2;
/// Upper bound of the back-off suggestion.
pub const BACKOFF_MAX_S: u64 = 3_600;

/// One MusicBrainz search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MbRelease {
    /// MBID.
    pub id: String,
    /// Search relevance 0–100.
    pub score: u32,
    pub title: String,
    /// Artist credit as displayed (names joined with their join phrases).
    pub artist: String,
    pub date: Option<String>,
}

/// Outcome of [`fetch_cover`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverResult {
    /// Encoded image bytes (JPEG/PNG/GIF/WebP/BMP, checked by signature).
    Image(Vec<u8>),
    /// No matching release, or the release has no front cover.
    NotFound,
    /// HTTP 503/429: wait `retry_after_s` before asking MusicBrainz/CAA again.
    Backoff { retry_after_s: u64 },
}

/// Album-art network failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtNetError {
    Net(NetError),
    /// Unexpected HTTP status.
    Status(u16),
    /// Malformed search JSON or a cover that is not an image.
    Parse(String),
}

impl fmt::Display for ArtNetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ArtNetError::Net(e) => write!(f, "album art: {e}"),
            ArtNetError::Status(status) => write!(f, "album art lookup returned HTTP {status}"),
            ArtNetError::Parse(msg) => write!(f, "invalid album art response: {msg}"),
        }
    }
}

impl std::error::Error for ArtNetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ArtNetError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for ArtNetError {
    fn from(e: NetError) -> Self {
        ArtNetError::Net(e)
    }
}

/// Release search URL (README §12):
/// `…/ws/2/release/?query=release:"<album>" AND artist:"<artist>"&fmt=json&limit=5`,
/// with Lucene special characters in the values backslash-escaped and the
/// query percent-encoded. A blank album or artist clause is left out.
pub fn search_url(album: &str, artist: &str) -> String {
    let mut clauses = Vec::with_capacity(2);
    let album = album.trim();
    if !album.is_empty() {
        clauses.push(format!("release:\"{}\"", lucene_escape(album)));
    }
    let artist = artist.trim();
    if !artist.is_empty() {
        clauses.push(format!("artist:\"{}\"", lucene_escape(artist)));
    }
    let query = clauses.join(" AND ");
    format!(
        "{API_ROOT}/release/?{}",
        url::query(&[("query", &query), ("fmt", "json"), ("limit", "5")])
    )
}

/// Backslash-escapes Lucene query syntax characters
/// (`+ - & | ! ( ) { } [ ] ^ " ~ * ? : \ /`).
pub fn lucene_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if matches!(
            c,
            '+' | '-'
                | '&'
                | '|'
                | '!'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '^'
                | '"'
                | '~'
                | '*'
                | '?'
                | ':'
                | '\\'
                | '/'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Cover Art Archive URL of a release's 500 px front image.
pub fn cover_url(mbid: &str) -> String {
    format!("{CAA_ROOT}/release/{}/front-500", url::encode(mbid.trim()))
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    releases: Option<Vec<RawRelease>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawRelease {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(deserialize_with = "de_u32")]
    score: u32,
    #[serde(deserialize_with = "de_string")]
    title: String,
    #[serde(rename = "artist-credit")]
    artist_credit: Option<Vec<RawCredit>>,
    #[serde(deserialize_with = "de_string")]
    date: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawCredit {
    name: Option<String>,
    joinphrase: Option<String>,
    artist: Option<RawArtist>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawArtist {
    name: Option<String>,
}

/// Parses a release search response. Entries without an MBID are skipped;
/// `score` may be a number or a string.
pub fn parse_releases(json: &str) -> Result<Vec<MbRelease>, ArtNetError> {
    let parsed: SearchResponse =
        serde_json::from_str(json).map_err(|e| ArtNetError::Parse(e.to_string()))?;
    Ok(parsed
        .releases
        .unwrap_or_default()
        .into_iter()
        .filter(|r| !r.id.trim().is_empty())
        .map(|r| {
            let artist = r
                .artist_credit
                .unwrap_or_default()
                .into_iter()
                .map(|credit| {
                    let name = credit
                        .name
                        .or_else(|| credit.artist.and_then(|a| a.name))
                        .unwrap_or_default();
                    name + credit.joinphrase.as_deref().unwrap_or("")
                })
                .collect::<String>();
            MbRelease {
                id: r.id.trim().to_string(),
                score: r.score.min(100),
                title: r.title,
                artist: artist.trim().to_string(),
                date: Some(r.date).filter(|d| !d.trim().is_empty()),
            }
        })
        .collect())
}

/// Picks the release to take the cover from: the highest-scoring release
/// whose normalised title (and artist, unless `artist` is blank) equals the
/// query — compared first as is, then with bracketed parts such as
/// `(Deluxe Edition)` removed — otherwise the highest-scoring release with a
/// score of at least [`MIN_SCORE`]. Ties keep MusicBrainz's order.
pub fn best_release<'a>(rels: &'a [MbRelease], album: &str, artist: &str) -> Option<&'a MbRelease> {
    for strip_brackets in [false, true] {
        let want_title = normalize(album, strip_brackets);
        if want_title.is_empty() {
            continue;
        }
        let want_artist = normalize(artist, strip_brackets);
        let exact = highest(rels.iter().filter(|r| {
            normalize(&r.title, strip_brackets) == want_title
                && (want_artist.is_empty() || normalize(&r.artist, strip_brackets) == want_artist)
        }));
        if exact.is_some() {
            return exact;
        }
    }
    highest(rels.iter().filter(|r| r.score >= MIN_SCORE))
}

fn highest<'a>(candidates: impl Iterator<Item = &'a MbRelease>) -> Option<&'a MbRelease> {
    candidates.fold(None, |best, r| match best {
        Some(b) if b.score >= r.score => Some(b),
        _ => Some(r),
    })
}

/// Back-off suggestion for the `attempt`-th consecutive 503 (0-based):
/// 2 s, 4 s, 8 s, … capped at [`BACKOFF_MAX_S`].
pub fn backoff_s(attempt: u32) -> u64 {
    let factor = 1u64.checked_shl(attempt).unwrap_or(u64::MAX);
    BACKOFF_BASE_S.saturating_mul(factor).min(BACKOFF_MAX_S)
}

/// Searches MusicBrainz and downloads the best match's front cover from the
/// Cover Art Archive. Same as [`fetch_cover_attempt`] with attempt 0.
pub fn fetch_cover(
    http: &dyn Http,
    ua: &str,
    album: &str,
    artist: &str,
) -> Result<CoverResult, ArtNetError> {
    fetch_cover_attempt(http, ua, album, artist, 0)
}

/// [`fetch_cover`] for the `attempt`-th try after consecutive back-offs:
/// a 503 (or 429) yields [`CoverResult::Backoff`] with the larger of
/// `Retry-After` and [`backoff_s`]`(attempt)`, capped at [`BACKOFF_MAX_S`].
/// A Cover Art Archive 404 is [`CoverResult::NotFound`]; a blank album is
/// `NotFound` without any request.
pub fn fetch_cover_attempt(
    http: &dyn Http,
    ua: &str,
    album: &str,
    artist: &str,
    attempt: u32,
) -> Result<CoverResult, ArtNetError> {
    if album.trim().is_empty() {
        return Ok(CoverResult::NotFound);
    }
    let resp = send(http, ua, &search_url(album, artist), "application/json")?;
    if let Some(backoff) = backoff_for(&resp, attempt) {
        return Ok(backoff);
    }
    if !resp.is_success() {
        return Err(ArtNetError::Status(resp.status));
    }
    let releases = parse_releases(&resp.text())?;
    let Some(best) = best_release(&releases, album, artist) else {
        return Ok(CoverResult::NotFound);
    };
    let resp = send(http, ua, &cover_url(&best.id), "image/*")?;
    if let Some(backoff) = backoff_for(&resp, attempt) {
        return Ok(backoff);
    }
    match resp.status {
        404 => Ok(CoverResult::NotFound),
        _ if resp.is_success() => {
            if sniff_image(&resp.body).is_some() {
                Ok(CoverResult::Image(resp.body))
            } else {
                Err(ArtNetError::Parse(
                    "cover art response is not an image".into(),
                ))
            }
        }
        status => Err(ArtNetError::Status(status)),
    }
}

/// MIME type of an encoded image, recognised by its signature.
pub fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") && bytes.len() > 14 {
        Some("image/bmp")
    } else {
        None
    }
}

fn backoff_for(resp: &Response, attempt: u32) -> Option<CoverResult> {
    if resp.status != 503 && resp.status != 429 {
        return None;
    }
    let suggested = backoff_s(attempt);
    let wait = resp.retry_after_s().map_or(suggested, |s| s.max(suggested));
    Some(CoverResult::Backoff {
        retry_after_s: wait.min(BACKOFF_MAX_S),
    })
}

fn send(http: &dyn Http, ua: &str, target: &str, accept: &str) -> Result<Response, ArtNetError> {
    let mut req = Request::get(target).header("Accept", accept);
    if !ua.is_empty() {
        req = req.header("User-Agent", ua);
    }
    Ok(http::fetch(http, &req)?)
}

/// Comparison key: case folded (Turkish `I ı İ` → `i`), letters and digits
/// only; with `strip_brackets`, `(…)`, `[…]` and `{…}` parts are dropped.
fn normalize(s: &str, strip_brackets: bool) -> String {
    let mut key = String::with_capacity(s.len());
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' | '[' | '{' if strip_brackets => depth += 1,
            ')' | ']' | '}' if strip_brackets => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            'I' | 'ı' | 'İ' => key.push('i'),
            _ if c.is_alphanumeric() => key.extend(c.to_lowercase()),
            _ => {}
        }
    }
    key
}

fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

fn de_u32<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let n = match Value::deserialize(d)? {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    // Float-to-int `as` saturates (NaN → 0).
    Ok(n as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    const UA: &str = "Lorem/0.1.0 ( https://github.com/shadesofdeath/lorem )";
    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    const MB: &str = "https://musicbrainz.org/ws/2/release/";
    const CAA: &str = "https://coverartarchive.org/release/";

    fn release(id: &str, score: u32, title: &str, artist: &str) -> MbRelease {
        MbRelease {
            id: id.into(),
            score,
            title: title.into(),
            artist: artist.into(),
            date: None,
        }
    }

    fn search_json(entries: &[(&str, u32, &str, &str)]) -> String {
        let releases: Vec<String> = entries
            .iter()
            .map(|(id, score, title, artist)| {
                format!(
                    r#"{{"id":"{id}","score":{score},"title":"{title}","artist-credit":[{{"name":"{artist}","artist":{{"id":"x","name":"{artist}"}}}}]}}"#
                )
            })
            .collect();
        format!(
            r#"{{"created":"2026-01-01T00:00:00.000Z","count":{},"offset":0,"releases":[{}]}}"#,
            entries.len(),
            releases.join(",")
        )
    }

    #[test]
    fn search_url_matches_readme_format() {
        assert_eq!(
            search_url("Low Tide Radio", "Northern Static"),
            "https://musicbrainz.org/ws/2/release/?query=release%3A%22Low%20Tide%20Radio%22%20AND%20artist%3A%22Northern%20Static%22&fmt=json&limit=5"
        );
        assert_eq!(
            search_url("Signal Path", " "),
            "https://musicbrainz.org/ws/2/release/?query=release%3A%22Signal%20Path%22&fmt=json&limit=5"
        );
    }

    #[test]
    fn lucene_specials_are_escaped() {
        assert_eq!(
            lucene_escape(r#"AC/DC: "Live" (1992)"#),
            r#"AC\/DC\: \"Live\" \(1992\)"#
        );
        assert_eq!(
            lucene_escape("a+b-c&&d||e!f{g}[h]^i~j*k?l\\m"),
            r"a\+b\-c\&\&d\|\|e\!f\{g\}\[h\]\^i\~j\*k\?l\\m"
        );
        assert_eq!(lucene_escape("Işık Çağı"), "Işık Çağı");
        let url = search_url("Who? (Live)", "Sly & Co");
        assert!(
            url.contains("release%3A%22Who%5C%3F%20%5C%28Live%5C%29%22"),
            "{url}"
        );
        assert!(url.contains("artist%3A%22Sly%20%5C%26%20Co%22"), "{url}");
    }

    #[test]
    fn cover_url_format() {
        assert_eq!(
            cover_url("76df3287-6cda-33eb-8e9a-044b5e15ffdd"),
            "https://coverartarchive.org/release/76df3287-6cda-33eb-8e9a-044b5e15ffdd/front-500"
        );
    }

    #[test]
    fn parse_releases_reads_credits_scores_and_dates() {
        let json = r#"{"releases":[
            {"id":"a1","score":100,"title":"Glass Orchard","date":"2021-03-05",
             "artist-credit":[{"name":"Mara Velden","joinphrase":" & ","artist":{"name":"Mara Velden"}},
                              {"artist":{"name":"Ilse Corva"}}]},
            {"id":"b2","score":"87","title":"Glass Orchard (Deluxe)","date":"","artist-credit":null},
            {"score":99,"title":"no id"},
            {"id":"c3","title":"Untitled","score":250}
        ]}"#;
        let releases = parse_releases(json).unwrap();
        assert_eq!(releases.len(), 3);
        assert_eq!(releases[0].id, "a1");
        assert_eq!(releases[0].artist, "Mara Velden & Ilse Corva");
        assert_eq!(releases[0].date.as_deref(), Some("2021-03-05"));
        assert_eq!(releases[1].score, 87);
        assert_eq!(releases[1].artist, "");
        assert_eq!(releases[1].date, None);
        assert_eq!(releases[2].score, 100);
        assert!(parse_releases(r#"{"error":"Invalid query"}"#)
            .unwrap()
            .is_empty());
        assert!(matches!(
            parse_releases("<html>"),
            Err(ArtNetError::Parse(_))
        ));
    }

    #[test]
    fn best_release_prefers_exact_match_then_score() {
        let rels = vec![
            release("high", 100, "Low Tide Radio (Live)", "Someone Else"),
            release("exact-low", 60, "Low Tide Radio", "Northern Static"),
            release("exact-high", 75, "LOW TIDE RADIO", "Northern Static"),
        ];
        assert_eq!(
            best_release(&rels, "Low Tide Radio", "Northern Static")
                .unwrap()
                .id,
            "exact-high"
        );
        // Without an exact artist match the best score >= 90 wins.
        assert_eq!(
            best_release(&rels, "Low Tide Radio", "Other").unwrap().id,
            "high"
        );
        // Blank artist: title alone decides.
        assert_eq!(
            best_release(&rels, "low tide radio", "").unwrap().id,
            "exact-high"
        );

        let weak = vec![release("a", 89, "X", "Y"), release("b", 85, "Z", "Y")];
        assert_eq!(best_release(&weak, "Q", "Y"), None);
        let tie = vec![
            release("first", 95, "A", "B"),
            release("second", 95, "C", "D"),
        ];
        assert_eq!(best_release(&tie, "Q", "R").unwrap().id, "first");
        assert_eq!(best_release(&[], "Q", "R"), None);
        // Turkish case folding and bracketed suffixes.
        let tr = vec![release("tr", 40, "Işıklar (Deluxe Edition)", "İLSE")];
        assert_eq!(best_release(&tr, "IŞIKLAR", "ilse").unwrap().id, "tr");

        // A literal title match beats one that only matches without brackets…
        let live = vec![
            release("live", 100, "Glass Orchard (Live)", "Mara Velden"),
            release("studio", 80, "Glass Orchard", "Mara Velden"),
        ];
        assert_eq!(
            best_release(&live, "Glass Orchard", "Mara Velden")
                .unwrap()
                .id,
            "studio"
        );
        // …and bracket-insensitive matching still finds the plain release.
        let plain = vec![release("plain", 70, "Glass Orchard", "Mara Velden")];
        assert_eq!(
            best_release(&plain, "Glass Orchard (Deluxe Edition)", "Mara Velden")
                .unwrap()
                .id,
            "plain"
        );
    }

    #[test]
    fn fetch_cover_downloads_front_image() {
        let mock = MockHttp::new();
        mock.on(
            MB,
            200,
            &search_json(&[("mbid-1", 100, "Paper Satellites", "Ilse Corva")]),
        );
        mock.on_with_headers(CAA, 200, &[("Content-Type", "image/jpeg")], JPEG);
        let result = fetch_cover(&mock, UA, "Paper Satellites", "Ilse Corva").unwrap();
        assert_eq!(result, CoverResult::Image(JPEG.to_vec()));
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].url, search_url("Paper Satellites", "Ilse Corva"));
        assert_eq!(
            reqs[1].url,
            "https://coverartarchive.org/release/mbid-1/front-500"
        );
        for req in &reqs {
            assert_eq!(req.header_value("User-Agent"), Some(UA));
        }
        assert_eq!(reqs[0].header_value("Accept"), Some("application/json"));
    }

    #[test]
    fn fetch_cover_not_found_cases() {
        let mock = MockHttp::new();
        mock.on(
            MB,
            200,
            &search_json(&[("weak", 50, "Something Else", "Nobody")]),
        );
        assert_eq!(
            fetch_cover(&mock, UA, "Paper Satellites", "Ilse Corva").unwrap(),
            CoverResult::NotFound
        );
        assert_eq!(mock.request_count(), 1);

        let mock = MockHttp::new();
        mock.on(
            MB,
            200,
            &search_json(&[("mbid-2", 98, "Winter Sessions", "Halvard Trio")]),
        );
        mock.on(CAA, 404, "Not Found");
        assert_eq!(
            fetch_cover(&mock, UA, "Winter Sessions", "Halvard Trio").unwrap(),
            CoverResult::NotFound
        );

        assert_eq!(
            fetch_cover(&mock, UA, "  ", "Halvard Trio").unwrap(),
            CoverResult::NotFound
        );
        assert_eq!(mock.request_count(), 2);
    }

    #[test]
    fn service_unavailable_backs_off_exponentially() {
        assert_eq!(backoff_s(0), 2);
        assert_eq!(backoff_s(1), 4);
        assert_eq!(backoff_s(3), 16);
        assert_eq!(backoff_s(20), BACKOFF_MAX_S);
        assert_eq!(backoff_s(200), BACKOFF_MAX_S);

        let mock = MockHttp::new();
        mock.on(MB, 503, "rate limited");
        assert_eq!(
            fetch_cover(&mock, UA, "A", "B").unwrap(),
            CoverResult::Backoff { retry_after_s: 2 }
        );
        assert_eq!(
            fetch_cover_attempt(&mock, UA, "A", "B", 3).unwrap(),
            CoverResult::Backoff { retry_after_s: 16 }
        );

        let mock = MockHttp::new();
        mock.on_with_headers(MB, 503, &[("Retry-After", "7")], b"");
        assert_eq!(
            fetch_cover(&mock, UA, "A", "B").unwrap(),
            CoverResult::Backoff { retry_after_s: 7 }
        );
        assert_eq!(
            fetch_cover_attempt(&mock, UA, "A", "B", 4).unwrap(),
            CoverResult::Backoff { retry_after_s: 32 }
        );

        let mock = MockHttp::new();
        mock.on(MB, 200, &search_json(&[("m", 100, "A", "B")]));
        mock.on_with_headers(CAA, 503, &[("Retry-After", "999999")], b"");
        assert_eq!(
            fetch_cover(&mock, UA, "A", "B").unwrap(),
            CoverResult::Backoff {
                retry_after_s: BACKOFF_MAX_S
            }
        );
    }

    #[test]
    fn fetch_cover_errors() {
        let mock = MockHttp::new();
        mock.on(MB, 500, "");
        assert_eq!(
            fetch_cover(&mock, UA, "A", "B").unwrap_err(),
            ArtNetError::Status(500)
        );

        let mock = MockHttp::new();
        mock.on(MB, 200, &search_json(&[("m", 100, "A", "B")]));
        mock.on(CAA, 200, "<html>not an image</html>");
        assert!(matches!(
            fetch_cover(&mock, UA, "A", "B"),
            Err(ArtNetError::Parse(_))
        ));

        let mock = MockHttp::new();
        mock.on_error(MB, NetError::Timeout);
        let err = fetch_cover(&mock, UA, "A", "B").unwrap_err();
        assert_eq!(err, ArtNetError::Net(NetError::Timeout));
        assert_eq!(err.to_string(), "album art: request timed out");
    }

    #[test]
    fn image_sniffing() {
        assert_eq!(sniff_image(JPEG), Some("image/jpeg"));
        assert_eq!(
            sniff_image(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
            Some("image/png")
        );
        assert_eq!(sniff_image(b"GIF89a...."), Some("image/gif"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WAVEfmt "), None);
        assert_eq!(
            sniff_image(b"BM\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            Some("image/bmp")
        );
        assert_eq!(sniff_image(b""), None);
        assert_eq!(sniff_image(b"<!DOCTYPE html>"), None);
    }
}
