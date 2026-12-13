//! LRCLIB client (README §13.2): `/api/get` by track signature, falling back
//! to `/api/search` with a title + duration match, and free-text search for
//! the manual lyrics dialog.
//!
//! Rate limiting (≤ 1 request/s), the 7-day negative cache and prefetching are
//! the caller's job; [`MIN_INTERVAL_MS`] and [`NEGATIVE_CACHE_S`] carry the
//! numbers.

use std::fmt;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::net::http::{self, Http, NetError, Request, Response};
use crate::net::url;
use crate::t;

/// API base URL.
pub const BASE: &str = "https://lrclib.net";
/// Minimum spacing between two requests (README §13.2: at most 1 request/s).
pub const MIN_INTERVAL_MS: u64 = 1_000;
/// How long a "not found" result is cached (README §13.2: 7 days).
pub const NEGATIVE_CACHE_S: i64 = 7 * 24 * 60 * 60;
/// Wait used for a 429 without a usable `Retry-After` header.
pub const DEFAULT_RETRY_AFTER_S: u64 = 60;
/// Largest accepted difference between the track and a search result.
pub const DURATION_TOLERANCE_S: f64 = 2.0;

/// One LRCLIB lyrics record. Missing or `null` fields become defaults and
/// blank lyrics become `None`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LrclibRecord {
    #[serde(deserialize_with = "de_u64")]
    pub id: u64,
    #[serde(deserialize_with = "de_string")]
    pub track_name: String,
    #[serde(deserialize_with = "de_string")]
    pub artist_name: String,
    #[serde(deserialize_with = "de_string")]
    pub album_name: String,
    /// Seconds.
    #[serde(deserialize_with = "de_f64")]
    pub duration: f64,
    #[serde(deserialize_with = "de_bool")]
    pub instrumental: bool,
    pub plain_lyrics: Option<String>,
    pub synced_lyrics: Option<String>,
}

impl LrclibRecord {
    fn cleaned(mut self) -> Self {
        self.plain_lyrics = self.plain_lyrics.filter(|s| !s.trim().is_empty());
        self.synced_lyrics = self.synced_lyrics.filter(|s| !s.trim().is_empty());
        self
    }
}

/// Outcome of [`get`].
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    Found(LrclibRecord),
    /// Neither `/api/get` nor the search fallback had a match (cache negatively).
    NotFound,
    /// HTTP 429: wait `retry_after_s` before the next LRCLIB request.
    RateLimited {
        retry_after_s: u64,
    },
}

/// LRCLIB failure (other than "not found" / rate limiting in [`get`]).
#[derive(Debug, Clone, PartialEq)]
pub enum LrclibError {
    Net(NetError),
    /// Unexpected HTTP status.
    Status(u16),
    /// Body is not the expected JSON.
    Parse(String),
    /// HTTP 429 from [`search`].
    RateLimited {
        retry_after_s: u64,
    },
}

impl fmt::Display for LrclibError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LrclibError::Net(e) => write!(f, "LRCLIB: {e}"),
            // The rest in the interface language (§18).
            LrclibError::Status(status) => {
                f.write_str(&t!("lyrics_msg.lrclib_http", status = status))
            }
            LrclibError::Parse(msg) => f.write_str(&t!("lyrics_msg.lrclib_invalid", message = msg)),
            LrclibError::RateLimited { retry_after_s } => f.write_str(&t!(
                "lyrics_msg.lrclib_rate_limited",
                seconds = retry_after_s
            )),
        }
    }
}

impl std::error::Error for LrclibError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LrclibError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for LrclibError {
    fn from(e: NetError) -> Self {
        LrclibError::Net(e)
    }
}

/// Looks up lyrics for the playing track (README §13.2).
///
/// 1. `GET /api/get?artist_name=&track_name=&album_name=&duration=`
///    (`album_name` is left out when `album` is blank, so an unknown album
///    cannot spoil the signature match);
/// 2. on 404, `GET /api/search?track_name=&artist_name=` and the first record
///    within ±2 s of `duration_s` whose [`normalize_title`] equals the
///    title's. A `duration_s` of 0 (unknown) skips the duration check.
///
/// 429 at either step yields [`Lookup::RateLimited`]. A blank title is
/// `NotFound` without a request; a blank artist or a duration outside the
/// API's 1–3600 s skips step 1 (`artist_name` and a valid `duration` are
/// mandatory there). `ua` is sent as the User-Agent
/// (README: `Lorem/<version> (https://github.com/…)`).
pub fn get(
    http: &dyn Http,
    ua: &str,
    artist: &str,
    title: &str,
    album: &str,
    duration_s: u32,
) -> Result<Lookup, LrclibError> {
    let (artist, title, album) = (artist.trim(), title.trim(), album.trim());
    if title.is_empty() {
        return Ok(Lookup::NotFound);
    }
    if !artist.is_empty() && (1..=3600).contains(&duration_s) {
        let resp = send(http, ua, &get_path(artist, title, album, duration_s))?;
        match resp.status {
            404 => {}
            429 => return Ok(rate_limited(&resp)),
            _ if resp.is_success() => return parse_record(&resp.text()).map(Lookup::Found),
            status => return Err(LrclibError::Status(status)),
        }
    }
    let resp = send(http, ua, &track_search_path(artist, title))?;
    match resp.status {
        404 => Ok(Lookup::NotFound),
        429 => Ok(rate_limited(&resp)),
        _ if resp.is_success() => {
            let records = parse_records(&resp.text())?;
            Ok(pick_match(records, title, duration_s).map_or(Lookup::NotFound, Lookup::Found))
        }
        status => Err(LrclibError::Status(status)),
    }
}

/// Free-text search for the manual lyrics dialog (`GET /api/search?q=`).
/// A blank query returns no records without a request.
pub fn search(http: &dyn Http, ua: &str, q: &str) -> Result<Vec<LrclibRecord>, LrclibError> {
    let q = q.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let resp = send(
        http,
        ua,
        &format!("/api/search?{}", url::query(&[("q", q)])),
    )?;
    match resp.status {
        429 => Err(LrclibError::RateLimited {
            retry_after_s: resp.retry_after_s().unwrap_or(DEFAULT_RETRY_AFTER_S),
        }),
        _ if resp.is_success() => parse_records(&resp.text()),
        status => Err(LrclibError::Status(status)),
    }
}

/// Path and query of the `/api/get` request (duration clamped to 1–3600 s).
pub fn get_path(artist: &str, title: &str, album: &str, duration_s: u32) -> String {
    let duration = duration_s.clamp(1, 3600).to_string();
    let mut pairs = vec![("artist_name", artist), ("track_name", title)];
    if !album.is_empty() {
        pairs.push(("album_name", album));
    }
    pairs.push(("duration", duration.as_str()));
    format!("/api/get?{}", url::query(&pairs))
}

fn track_search_path(artist: &str, title: &str) -> String {
    let mut pairs = vec![("track_name", title)];
    if !artist.is_empty() {
        pairs.push(("artist_name", artist));
    }
    format!("/api/search?{}", url::query(&pairs))
}

/// The first record within ±2 s of `duration_s` (0 = unknown: any duration)
/// whose normalised track name equals the normalised `title`.
pub fn pick_match(
    records: Vec<LrclibRecord>,
    title: &str,
    duration_s: u32,
) -> Option<LrclibRecord> {
    let wanted = normalize_title(title);
    records.into_iter().find(|r| {
        (duration_s == 0 || (r.duration - f64::from(duration_s)).abs() <= DURATION_TOLERANCE_S)
            && normalize_title(&r.track_name) == wanted
    })
}

/// Parses one record (the `/api/get` body).
pub fn parse_record(json: &str) -> Result<LrclibRecord, LrclibError> {
    serde_json::from_str::<LrclibRecord>(json)
        .map(LrclibRecord::cleaned)
        .map_err(|e| LrclibError::Parse(e.to_string()))
}

/// Parses a record array (the `/api/search` body).
pub fn parse_records(json: &str) -> Result<Vec<LrclibRecord>, LrclibError> {
    serde_json::from_str::<Vec<LrclibRecord>>(json)
        .map(|records| records.into_iter().map(LrclibRecord::cleaned).collect())
        .map_err(|e| LrclibError::Parse(e.to_string()))
}

/// Comparison key for track titles: case folded (Turkish `I ı İ` all become
/// `i`), bracketed parts (`(Remastered 2011)`, `[Live]`), dash suffixes
/// (`- Live`, `– 2011 Remaster`) and `feat.` credits removed, then only
/// letters and digits kept. `"Işık (Live)"` and `"IŞIK - Remastered"` both
/// give `"işik"`. Falls back to less stripping when that would leave nothing.
pub fn normalize_title(s: &str) -> String {
    let folded = fold_case(s);
    let key = alnum(&strip_decorations(&folded));
    if !key.is_empty() {
        return key;
    }
    let key = alnum(&folded);
    if key.is_empty() {
        folded.trim().to_string()
    } else {
        key
    }
}

fn fold_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'I' | 'ı' | 'İ' => out.push('i'),
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

fn strip_decorations(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    const CUTS: [&str; 7] = [
        " - ",
        " – ",
        " — ",
        " feat. ",
        " feat ",
        " ft. ",
        " featuring ",
    ];
    let cut = CUTS
        .iter()
        .filter_map(|sep| out.find(sep))
        .filter(|&i| i > 0)
        .min();
    if let Some(i) = cut {
        out.truncate(i);
    }
    out
}

fn alnum(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn send(http: &dyn Http, ua: &str, path: &str) -> Result<Response, LrclibError> {
    let mut req = Request::get(url::join(BASE, path)).header("Accept", "application/json");
    if !ua.is_empty() {
        req = req.header("User-Agent", ua);
    }
    Ok(http::fetch(http, &req)?)
}

fn rate_limited(resp: &Response) -> Lookup {
    Lookup::RateLimited {
        retry_after_s: resp.retry_after_s().unwrap_or(DEFAULT_RETRY_AFTER_S),
    }
}

fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

fn de_u64<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    })
}

fn de_f64<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    })
}

fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Bool(b) => b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        Value::String(s) => matches!(s.trim(), "1" | "true"),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    const UA: &str = "Lorem/0.1.0 (https://github.com/shadesofdeath/lorem)";

    fn record_json(id: u64, track: &str, duration: f64) -> String {
        format!(
            r#"{{"id":{id},"name":"{track}","trackName":"{track}","artistName":"Northern Static","albumName":"Low Tide Radio","duration":{duration},"instrumental":false,"plainLyrics":"Salt on the window","syncedLyrics":"[00:12.00]Salt on the window"}}"#
        )
    }

    #[test]
    fn get_found_directly() {
        let mock = MockHttp::new();
        mock.on(
            "https://lrclib.net/api/get?",
            200,
            &record_json(7, "Harbour Lights", 296.0),
        );
        let result = get(
            &mock,
            UA,
            "Northern Static",
            "Harbour Lights",
            "Low Tide Radio",
            296,
        )
        .unwrap();
        let Lookup::Found(record) = result else {
            panic!("expected Found, got {result:?}");
        };
        assert_eq!(record.id, 7);
        assert_eq!(record.track_name, "Harbour Lights");
        assert_eq!(record.album_name, "Low Tide Radio");
        assert_eq!(record.duration, 296.0);
        assert!(!record.instrumental);
        assert_eq!(
            record.synced_lyrics.as_deref(),
            Some("[00:12.00]Salt on the window")
        );
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].url,
            "https://lrclib.net/api/get?artist_name=Northern%20Static&track_name=Harbour%20Lights&album_name=Low%20Tide%20Radio&duration=296"
        );
        assert_eq!(reqs[0].header_value("user-agent"), Some(UA));
        assert_eq!(reqs[0].method, crate::net::http::Method::Get);
    }

    #[test]
    fn get_clamps_duration_and_omits_blank_album() {
        assert_eq!(
            get_path("A", "T", "", 0),
            "/api/get?artist_name=A&track_name=T&duration=1"
        );
        assert_eq!(
            get_path("A & B", "Ç/ı", "X", 5000),
            "/api/get?artist_name=A%20%26%20B&track_name=%C3%87%2F%C4%B1&album_name=X&duration=3600"
        );
        assert_eq!(
            get_path("A", "T", "X", 3600),
            "/api/get?artist_name=A&track_name=T&album_name=X&duration=3600"
        );
    }

    #[test]
    fn get_falls_back_to_search_with_title_and_duration_match() {
        let mock = MockHttp::new();
        mock.on(
            "https://lrclib.net/api/get?",
            404,
            r#"{"code":404,"name":"TrackNotFound","message":"Failed to find specified track"}"#,
        );
        let search_body = format!(
            "[{},{},{},{}]",
            record_json(1, "Some Other Song", 233.0),
            record_json(2, "IŞIK (Remastered 2011)", 240.0),
            record_json(3, "Işık - Live", 234.5),
            record_json(4, "ışık", 233.0)
        );
        mock.on("https://lrclib.net/api/search?", 200, &search_body);
        let result = get(&mock, UA, "Northern Static", "Işık", "", 233).unwrap();
        // #1 has the wrong title, #2 is 7 s off, #3 is within ±2 s once "- Live" is stripped.
        assert!(
            matches!(&result, Lookup::Found(r) if r.id == 3),
            "{result:?}"
        );
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[1].url,
            "https://lrclib.net/api/search?track_name=I%C5%9F%C4%B1k&artist_name=Northern%20Static"
        );
        assert_eq!(reqs[1].header_value("User-Agent"), Some(UA));
    }

    #[test]
    fn get_not_found_when_nothing_matches() {
        let mock = MockHttp::new();
        mock.on("https://lrclib.net/api/get?", 404, "");
        mock.on(
            "https://lrclib.net/api/search?",
            200,
            &format!(
                "[{},{}]",
                record_json(1, "Harbour Lights", 300.5),
                record_json(2, "Harbor Lights", 296.0)
            ),
        );
        assert_eq!(
            get(&mock, UA, "N", "Harbour Lights", "", 296).unwrap(),
            Lookup::NotFound
        );

        let empty = MockHttp::new();
        empty.on("https://lrclib.net/api/get?", 404, "");
        empty.on("https://lrclib.net/api/search?", 200, "[]");
        assert_eq!(
            get(&empty, UA, "N", "T", "", 100).unwrap(),
            Lookup::NotFound
        );
    }

    #[test]
    fn unknown_duration_accepts_any_duration_in_search() {
        let mock = MockHttp::new();
        mock.on("https://lrclib.net/api/get?", 404, "");
        mock.on(
            "https://lrclib.net/api/search?",
            200,
            &format!("[{}]", record_json(9, "Relay", 288.0)),
        );
        assert!(
            matches!(get(&mock, UA, "Q", "Relay", "", 0).unwrap(), Lookup::Found(r) if r.id == 9)
        );
        // No signature lookup without a valid duration: straight to the search.
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].url.starts_with("https://lrclib.net/api/search?"));
        mock.clear_requests();
        assert!(matches!(
            get(&mock, UA, "Q", "Relay", "", 3601).unwrap(),
            Lookup::NotFound
        ));
        assert_eq!(mock.request_count(), 1);
    }

    #[test]
    fn blank_artist_skips_signature_lookup() {
        let mock = MockHttp::new();
        mock.on(
            "https://lrclib.net/api/search?",
            200,
            &format!("[{}]", record_json(5, "Relay", 288.0)),
        );
        assert!(
            matches!(get(&mock, UA, " ", "Relay", "", 288).unwrap(), Lookup::Found(r) if r.id == 5)
        );
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].url,
            "https://lrclib.net/api/search?track_name=Relay"
        );
        assert_eq!(get(&mock, UA, "A", "  ", "", 1).unwrap(), Lookup::NotFound);
        assert_eq!(mock.request_count(), 1);
    }

    #[test]
    fn rate_limits_are_reported() {
        let mock = MockHttp::new();
        mock.on_with_headers(
            "https://lrclib.net/api/get?",
            429,
            &[("Retry-After", "17")],
            b"",
        );
        assert_eq!(
            get(&mock, UA, "A", "T", "", 100).unwrap(),
            Lookup::RateLimited { retry_after_s: 17 }
        );

        let mock = MockHttp::new();
        mock.on("https://lrclib.net/api/get?", 404, "");
        mock.on("https://lrclib.net/api/search?", 429, "");
        assert_eq!(
            get(&mock, UA, "A", "T", "", 100).unwrap(),
            Lookup::RateLimited {
                retry_after_s: DEFAULT_RETRY_AFTER_S
            }
        );
        assert_eq!(
            search(&mock, UA, "anything").unwrap_err(),
            LrclibError::RateLimited {
                retry_after_s: DEFAULT_RETRY_AFTER_S
            }
        );
    }

    #[test]
    fn errors_are_propagated() {
        let mock = MockHttp::new();
        mock.on("https://lrclib.net/api/get?", 500, "oops");
        assert_eq!(
            get(&mock, UA, "A", "T", "", 100).unwrap_err(),
            LrclibError::Status(500)
        );

        let mock = MockHttp::new();
        mock.on_error("https://lrclib.net/", NetError::Timeout);
        let err = get(&mock, UA, "A", "T", "", 100).unwrap_err();
        assert_eq!(err, LrclibError::Net(NetError::Timeout));
        assert!(std::error::Error::source(&err).is_some());
        assert_eq!(err.to_string(), "LRCLIB: request timed out");
        assert_eq!(
            LrclibError::RateLimited { retry_after_s: 17 }.to_string(),
            "LRCLIB rate limit reached, retry in 17 s"
        );
        assert_eq!(
            LrclibError::Status(500).to_string(),
            "LRCLIB returned HTTP 500"
        );
        // Turkish (§18): the service name and the unit stay.
        use crate::i18n::{format, text_in, Lang};
        assert_eq!(
            format(
                text_in(Lang::Tr, "lyrics_msg.lrclib_rate_limited"),
                &[("seconds", &17)]
            ),
            "LRCLIB istek sınırına ulaşıldı, 17 s sonra yeniden deneyin"
        );

        let mock = MockHttp::new();
        mock.on(
            "https://lrclib.net/api/get?",
            200,
            "<html>captive portal</html>",
        );
        assert!(matches!(
            get(&mock, UA, "A", "T", "", 100),
            Err(LrclibError::Parse(_))
        ));
    }

    #[test]
    fn search_query_and_results() {
        let mock = MockHttp::new();
        mock.on(
            "https://lrclib.net/api/search?q=",
            200,
            &format!(
                "[{},{}]",
                record_json(1, "Glasshouse", 311.0),
                record_json(2, "Glass Orchard", 400.0)
            ),
        );
        let records = search(&mock, UA, " mara velden glass & orchard ").unwrap();
        assert_eq!(records.iter().map(|r| r.id).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(
            mock.requests()[0].url,
            "https://lrclib.net/api/search?q=mara%20velden%20glass%20%26%20orchard"
        );
        assert!(search(&mock, UA, "   ").unwrap().is_empty());
        assert_eq!(mock.request_count(), 1);

        mock.on("https://lrclib.net/api/search?q=", 400, "");
        mock.clear_requests();
        assert_eq!(search(&mock, UA, "x").unwrap(), records);
        assert_eq!(
            search(&mock, UA, "x").unwrap_err(),
            LrclibError::Status(400)
        );
    }

    #[test]
    fn record_parsing_is_tolerant() {
        let record = parse_record(
            r#"{"id":"12","trackName":"Dead Air","artistName":null,"duration":106,"instrumental":1,"plainLyrics":"  ","syncedLyrics":null,"extra":[1,2]}"#,
        )
        .unwrap();
        assert_eq!(record.id, 12);
        assert_eq!(record.track_name, "Dead Air");
        assert_eq!(record.artist_name, "");
        assert_eq!(record.album_name, "");
        assert_eq!(record.duration, 106.0);
        assert!(record.instrumental);
        assert_eq!(record.plain_lyrics, None);
        assert_eq!(record.synced_lyrics, None);
        assert_eq!(parse_record("{}").unwrap(), LrclibRecord::default());
        assert!(parse_records(r#"{"not":"an array"}"#).is_err());
    }

    #[test]
    fn title_normalisation() {
        let same = [
            ("Işık", "IŞIK"),
            ("İstanbul", "istanbul"),
            ("Istanbul", "ıstanbul"),
            ("Don't Stop", "Dont Stop!"),
            ("Harbour Lights (Remastered 2011)", "harbour lights"),
            ("Harbour Lights [Live]", "Harbour Lights"),
            ("Harbour Lights - Live", "Harbour Lights"),
            ("Harbour Lights – 2011 Remaster", "HARBOUR LIGHTS"),
            (
                "Harbour Lights feat. Mara Velden",
                "Harbour Lights (feat. Mara Velden)",
            ),
            ("Rock 'n' Roll", "Rock'n'Roll"),
            ("Ça va", "ÇA VA"),
        ];
        for (a, b) in same {
            assert_eq!(normalize_title(a), normalize_title(b), "{a} vs {b}");
        }
        assert_eq!(normalize_title("Işık (Live)"), "işik");
        assert_ne!(
            normalize_title("Part 1 - Intro"),
            normalize_title("Part 2 - Intro")
        );
        assert_ne!(
            normalize_title("Glass Orchard"),
            normalize_title("Glasshouse")
        );
        // Fallbacks when stripping would leave nothing.
        assert_eq!(normalize_title("(Untitled)"), "untitled");
        assert_eq!(normalize_title("!!!"), "!!!");
        assert_eq!(normalize_title(""), "");
    }
}
