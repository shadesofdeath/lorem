//! Last.fm scrobbling API 2.0 (README §16): desktop authorisation
//! (`auth.getToken` → browser approval → `auth.getSession`),
//! `track.updateNowPlaying` and batched `track.scrobble`.
//!
//! MD5 for the request signature is injected (`md5_hex`): the real one uses
//! BCrypt inside `sys`, so this module stays free of `unsafe`.

use std::fmt;

use serde_json::Value;

use crate::integrations::scrobble::ScrobbleItem;
use crate::net::http::{self, Http, Method, NetError, Request};
use crate::net::url;

/// API endpoint.
pub const API_ROOT: &str = "https://ws.audioscrobbler.com/2.0/";
/// Page where the user approves a token.
pub const AUTH_URL: &str = "https://www.last.fm/api/auth/";
/// Most scrobbles accepted by one `track.scrobble` call.
pub const MAX_BATCH: usize = 50;

/// API signature: parameters sorted by name, each name followed by its value,
/// then the shared secret; the lower-case hex MD5 of that string. `format`,
/// `callback` (and an existing `api_sig`) are not signed.
pub fn signature(
    params: &[(String, String)],
    secret: &str,
    md5_hex: &dyn Fn(&[u8]) -> String,
) -> String {
    let mut signed: Vec<&(String, String)> = params
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "format" | "callback" | "api_sig"))
        .collect();
    signed.sort_by(|a, b| a.0.cmp(&b.0));
    let mut text = String::new();
    for (key, value) in signed {
        text.push_str(key);
        text.push_str(value);
    }
    text.push_str(secret);
    md5_hex(text.as_bytes()).to_ascii_lowercase()
}

/// Last.fm failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastFmError {
    Net(NetError),
    /// HTTP error without a Last.fm error body.
    Status(u16),
    /// Unexpected response body.
    Parse(String),
    /// Error reported by the API (`{"error": code, "message": …}`).
    Api {
        code: u32,
        message: String,
    },
    /// API key or secret missing (README §16: "API key not set").
    NotConfigured,
    /// No session key: the user has not connected an account.
    NoSession,
    /// More than [`MAX_BATCH`] scrobbles in one call.
    TooManyItems(usize),
}

impl LastFmError {
    /// Temporary: service offline (11), temporary error (16), rate limit
    /// (29), transport errors, HTTP 5xx/429 and unreadable responses — keep
    /// the item queued and retry later.
    pub fn is_retryable(&self) -> bool {
        match self {
            LastFmError::Api { code, .. } => matches!(code, 11 | 16 | 29),
            LastFmError::Net(_) | LastFmError::Parse(_) => true,
            LastFmError::Status(status) => *status >= 500 || *status == 429,
            LastFmError::NotConfigured | LastFmError::NoSession | LastFmError::TooManyItems(_) => {
                false
            }
        }
    }

    /// Credentials rejected — authentication failed (4), invalid API key
    /// (10), invalid session key (9), unauthorised or expired token (14, 15),
    /// suspended API key (26) — or no session at all: the user has to
    /// (re)connect, retrying will not help.
    pub fn is_auth(&self) -> bool {
        match self {
            LastFmError::Api { code, .. } => matches!(code, 4 | 9 | 10 | 14 | 15 | 26),
            LastFmError::NoSession => true,
            _ => false,
        }
    }
}

impl fmt::Display for LastFmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LastFmError::Net(e) => write!(f, "Last.fm: {e}"),
            // In the interface language (§18): shown in Preferences › Integrations.
            LastFmError::Status(status) => {
                f.write_str(&crate::t!("net.lastfm_http", status = status))
            }
            LastFmError::Parse(msg) => f.write_str(&crate::t!("net.lastfm_invalid", message = msg)),
            LastFmError::Api { code, message } if message.is_empty() => {
                f.write_str(&crate::t!("net.lastfm_error", code = code))
            }
            LastFmError::Api { code, message } => f.write_str(&crate::t!(
                "net.lastfm_error_message",
                code = code,
                message = message
            )),
            LastFmError::NotConfigured => f.write_str(crate::t!("net.lastfm_no_key")),
            LastFmError::NoSession => f.write_str(crate::t!("net.lastfm_no_session")),
            LastFmError::TooManyItems(n) => {
                f.write_str(&crate::t!("net.lastfm_too_many", max = MAX_BATCH, n = n))
            }
        }
    }
}

impl std::error::Error for LastFmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LastFmError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for LastFmError {
    fn from(e: NetError) -> Self {
        LastFmError::Net(e)
    }
}

/// Result of a `track.scrobble` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrobbleSummary {
    pub accepted: u32,
    /// Filtered by Last.fm (e.g. timestamp too old); not worth retrying.
    pub ignored: u32,
}

/// Last.fm API client.
pub struct LastFm<'a> {
    pub http: &'a dyn Http,
    pub api_key: String,
    pub api_secret: String,
    /// Lower-case hex MD5 of the input (BCrypt in the app).
    pub md5_hex: &'a dyn Fn(&[u8]) -> String,
}

impl<'a> LastFm<'a> {
    pub fn new(
        http: &'a dyn Http,
        api_key: &str,
        api_secret: &str,
        md5_hex: &'a dyn Fn(&[u8]) -> String,
    ) -> Self {
        Self {
            http,
            api_key: api_key.trim().to_string(),
            api_secret: api_secret.trim().to_string(),
            md5_hex,
        }
    }

    /// Both API key and secret are set.
    pub fn is_configured(&self) -> bool {
        !self.api_key.trim().is_empty() && !self.api_secret.trim().is_empty()
    }

    /// `auth.getToken`: a request token for [`LastFm::auth_url`].
    pub fn get_token(&self) -> Result<String, LastFmError> {
        let value = self.call(Method::Get, "auth.getToken", Vec::new())?;
        value
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .ok_or_else(|| LastFmError::Parse("missing token".into()))
    }

    /// Browser page where the user approves `token`.
    pub fn auth_url(&self, token: &str) -> String {
        format!(
            "{AUTH_URL}?{}",
            url::query(&[("api_key", self.api_key.as_str()), ("token", token)])
        )
    }

    /// `auth.getSession` after the user approved `token` ("I have authorized"):
    /// returns `(session key, user name)`. An unapproved token is
    /// `Api { code: 14, .. }`.
    pub fn get_session(&self, token: &str) -> Result<(String, String), LastFmError> {
        let value = self.call(
            Method::Get,
            "auth.getSession",
            vec![("token".into(), token.to_string())],
        )?;
        let session = value.get("session");
        let field = |name: &str| {
            session
                .and_then(|s| s.get(name))
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        match (field("key"), field("name")) {
            (Some(key), Some(name)) if !key.is_empty() => Ok((key, name)),
            _ => Err(LastFmError::Parse("missing session".into())),
        }
    }

    /// `track.updateNowPlaying` for the track that just started.
    pub fn update_now_playing(&self, sk: &str, item: &ScrobbleItem) -> Result<(), LastFmError> {
        let mut params = session_param(sk)?;
        params.extend(item_params(item, None));
        self.call(Method::Post, "track.updateNowPlaying", params)
            .map(|_| ())
    }

    /// `track.scrobble` for up to [`MAX_BATCH`] items (`artist[i]`, `track[i]`,
    /// `timestamp[i]`, …). An empty slice sends nothing.
    pub fn scrobble(
        &self,
        sk: &str,
        items: &[ScrobbleItem],
    ) -> Result<ScrobbleSummary, LastFmError> {
        if items.len() > MAX_BATCH {
            return Err(LastFmError::TooManyItems(items.len()));
        }
        if items.is_empty() {
            return Ok(ScrobbleSummary::default());
        }
        let mut params = session_param(sk)?;
        for (i, item) in items.iter().enumerate() {
            params.extend(item_params(item, Some(i)));
        }
        let value = self.call(Method::Post, "track.scrobble", params)?;
        let attr = value.get("scrobbles").and_then(|s| s.get("@attr"));
        let count = |name: &str| attr.and_then(|a| a.get(name)).map_or(0, json_u32);
        Ok(ScrobbleSummary {
            accepted: count("accepted"),
            ignored: count("ignored"),
        })
    }

    /// Signs and sends one API call (GET query or POST form body, `format=json`)
    /// and returns the JSON body; a Last.fm error body becomes [`LastFmError::Api`]
    /// whatever the HTTP status.
    fn call(
        &self,
        method: Method,
        api_method: &str,
        extra: Vec<(String, String)>,
    ) -> Result<Value, LastFmError> {
        if !self.is_configured() {
            return Err(LastFmError::NotConfigured);
        }
        let mut params: Vec<(String, String)> = vec![
            ("method".into(), api_method.to_string()),
            ("api_key".into(), self.api_key.clone()),
        ];
        params.extend(extra);
        let sig = signature(&params, &self.api_secret, self.md5_hex);
        params.push(("api_sig".into(), sig));
        params.push(("format".into(), "json".into()));
        let pairs: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let encoded = url::query(&pairs);
        let req = match method {
            Method::Get => Request::get(format!("{API_ROOT}?{encoded}")),
            Method::Post => Request::post(API_ROOT, encoded.into_bytes())
                .header("Content-Type", "application/x-www-form-urlencoded"),
        };
        let resp = http::fetch(self.http, &req)?;
        let value = serde_json::from_str::<Value>(&resp.text()).ok();
        if let Some(error) = value.as_ref().and_then(api_error) {
            return Err(error);
        }
        if !resp.is_success() {
            return Err(LastFmError::Status(resp.status));
        }
        value.ok_or_else(|| LastFmError::Parse("response is not JSON".into()))
    }
}

fn session_param(sk: &str) -> Result<Vec<(String, String)>, LastFmError> {
    let sk = sk.trim();
    if sk.is_empty() {
        return Err(LastFmError::NoSession);
    }
    Ok(vec![("sk".into(), sk.to_string())])
}

/// Track parameters, with `[index]` suffixes for batch scrobbles (which also
/// carry the timestamp). Optional fields are sent only when known;
/// `albumArtist` only when it differs from the artist.
fn item_params(item: &ScrobbleItem, index: Option<usize>) -> Vec<(String, String)> {
    let key = |name: &str| match index {
        Some(i) => format!("{name}[{i}]"),
        None => name.to_string(),
    };
    let artist = item.artist.trim();
    let mut params = vec![
        (key("artist"), artist.to_string()),
        (key("track"), item.title.trim().to_string()),
    ];
    if index.is_some() {
        params.push((key("timestamp"), item.timestamp.to_string()));
    }
    let album = item.album.trim();
    if !album.is_empty() {
        params.push((key("album"), album.to_string()));
    }
    let album_artist = item.album_artist.trim();
    if !album_artist.is_empty() && album_artist != artist {
        params.push((key("albumArtist"), album_artist.to_string()));
    }
    if let Some(n) = item.track_no.filter(|n| *n > 0) {
        params.push((key("trackNumber"), n.to_string()));
    }
    if item.duration_s > 0 {
        params.push((key("duration"), item.duration_s.to_string()));
    }
    params
}

fn api_error(value: &Value) -> Option<LastFmError> {
    let code = match value.get("error")? {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some(LastFmError::Api {
        code: u32::try_from(code).unwrap_or(u32::MAX),
        message,
    })
}

fn json_u32(value: &Value) -> u32 {
    let n = match value {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    };
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    /// Minimal RFC 1321 MD5, for tests only (the app uses BCrypt).
    fn md5_hex(data: &[u8]) -> String {
        const SHIFTS: [u32; 64] = [
            7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20,
            5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
            6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
        ];
        let table: Vec<u32> = (1..=64u32)
            .map(|i| (f64::from(i).sin().abs() * 4_294_967_296.0) as u32)
            .collect();
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_le_bytes());
        let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        for chunk in msg.chunks_exact(64) {
            let words: Vec<u32> = chunk
                .chunks_exact(4)
                .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
                .collect();
            let [mut a, mut b, mut c, mut d] = state;
            for (i, (&shift, &k)) in SHIFTS.iter().zip(&table).enumerate() {
                let (f, g) = match i / 16 {
                    0 => ((b & c) | (!b & d), i),
                    1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                    2 => (b ^ c ^ d, (3 * i + 5) % 16),
                    _ => (c ^ (b | !d), (7 * i) % 16),
                };
                let f = f.wrapping_add(a).wrapping_add(k).wrapping_add(words[g]);
                a = d;
                d = c;
                c = b;
                b = b.wrapping_add(f.rotate_left(shift));
            }
            for (s, v) in state.iter_mut().zip([a, b, c, d]) {
                *s = s.wrapping_add(v);
            }
        }
        state
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Decodes an `application/x-www-form-urlencoded` body or query string.
    fn form(encoded: &str) -> Vec<(String, String)> {
        fn decode(s: &str) -> String {
            let bytes = s.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'%' && i + 2 < bytes.len() {
                    let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
                    out.push(u8::from_str_radix(hex, 16).unwrap());
                    i += 3;
                } else {
                    out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
                    i += 1;
                }
            }
            String::from_utf8(out).unwrap()
        }
        encoded
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (decode(k), decode(v))
            })
            .collect()
    }

    fn get<'v>(params: &'v [(String, String)], key: &str) -> Option<&'v str> {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    fn item(artist: &str, title: &str, timestamp: i64) -> ScrobbleItem {
        ScrobbleItem {
            artist: artist.into(),
            title: title.into(),
            timestamp,
            ..ScrobbleItem::default()
        }
    }

    #[test]
    fn test_md5_matches_reference_vectors() {
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"),
            "d174ab98d277d9f5a5611c2c9f419d9f"
        );
        assert_eq!(
            md5_hex(
                b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            ),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
        assert_eq!(md5_hex(&[b'a'; 1000]), "cabe45dcc9ae5b66ba86600cca6b8ba8");
    }

    #[test]
    fn signature_hand_computed_example() {
        // md5("api_keyb25b…a026methodauth.getSessiontoken0123…cdefilovecher"),
        // computed independently with `md5sum`.
        let params = pairs(&[
            ("method", "auth.getSession"),
            ("token", "0123456789abcdef0123456789abcdef"),
            ("format", "json"),
            ("api_key", "b25b959554ed76058ac220b7b2e0a026"),
            ("callback", "cb"),
        ]);
        assert_eq!(
            signature(&params, "ilovecher", &md5_hex),
            "4dea5423522d88d3db9ba3202a4889b5"
        );

        let seen = std::cell::RefCell::new(String::new());
        let capture = |bytes: &[u8]| {
            *seen.borrow_mut() = String::from_utf8(bytes.to_vec()).unwrap();
            "ABCDEF".to_string()
        };
        assert_eq!(signature(&params, "ilovecher", &capture), "abcdef");
        assert_eq!(
            *seen.borrow(),
            "api_keyb25b959554ed76058ac220b7b2e0a026methodauth.getSessiontoken0123456789abcdef0123456789abcdefilovecher"
        );
    }

    #[test]
    fn token_session_and_auth_url() {
        let mock = MockHttp::new();
        mock.on(
            &format!("{API_ROOT}?method=auth.getToken"),
            200,
            r#"{"token":"tok123"}"#,
        );
        mock.on(
            &format!("{API_ROOT}?method=auth.getSession"),
            200,
            r#"{"session":{"name":"berk","key":"sk-1","subscriber":0}}"#,
        );
        let lastfm = LastFm::new(&mock, "key", "secret", &md5_hex);
        assert!(lastfm.is_configured());
        assert_eq!(lastfm.get_token().unwrap(), "tok123");
        assert_eq!(
            lastfm.auth_url("tok123"),
            "https://www.last.fm/api/auth/?api_key=key&token=tok123"
        );
        assert_eq!(
            lastfm.get_session("tok123").unwrap(),
            ("sk-1".to_string(), "berk".to_string())
        );

        let reqs = mock.requests();
        assert_eq!(reqs[0].method, Method::Get);
        let query = form(reqs[0].url.strip_prefix(&format!("{API_ROOT}?")).unwrap());
        // md5("api_keykeymethodauth.getTokensecret") from `md5sum`.
        assert_eq!(
            query,
            pairs(&[
                ("method", "auth.getToken"),
                ("api_key", "key"),
                ("api_sig", "b4705499705a550b07ca058a15bde9b0"),
                ("format", "json"),
            ])
        );
        let query = form(reqs[1].url.strip_prefix(&format!("{API_ROOT}?")).unwrap());
        assert_eq!(get(&query, "token"), Some("tok123"));
        let unsigned: Vec<(String, String)> = query
            .iter()
            .filter(|(k, _)| k != "api_sig")
            .cloned()
            .collect();
        assert_eq!(
            get(&query, "api_sig"),
            Some(signature(&unsigned, "secret", &md5_hex).as_str())
        );
    }

    #[test]
    fn unauthorised_token_is_auth_error() {
        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            403,
            r#"{"error":14,"message":"This token has not been authorized"}"#,
        );
        let lastfm = LastFm::new(&mock, "key", "secret", &md5_hex);
        let err = lastfm.get_session("tok").unwrap_err();
        assert_eq!(
            err,
            LastFmError::Api {
                code: 14,
                message: "This token has not been authorized".into()
            }
        );
        assert!(err.is_auth());
        assert!(!err.is_retryable());
        assert_eq!(
            err.to_string(),
            "Last.fm error 14: This token has not been authorized"
        );
    }

    #[test]
    fn now_playing_posts_signed_form() {
        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            200,
            r##"{"nowplaying":{"track":{"#text":"Harbour Lights"}}}"##,
        );
        let lastfm = LastFm::new(&mock, "key", "secret", &md5_hex);
        let track = ScrobbleItem {
            artist: "Northern Static".into(),
            title: "Harbour Lights".into(),
            album: "Low Tide Radio".into(),
            album_artist: "Northern Static".into(),
            track_no: Some(1),
            duration_s: 296,
            timestamp: 1_765_000_000,
        };
        lastfm.update_now_playing("SK", &track).unwrap();
        let req = &mock.requests()[0];
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.url, API_ROOT);
        assert_eq!(
            req.header_value("content-type"),
            Some("application/x-www-form-urlencoded")
        );
        let body = form(&req.body_text());
        let unsigned: Vec<(String, String)> = body
            .iter()
            .filter(|(k, _)| k != "api_sig")
            .cloned()
            .collect();
        assert_eq!(
            unsigned,
            pairs(&[
                ("method", "track.updateNowPlaying"),
                ("api_key", "key"),
                ("sk", "SK"),
                ("artist", "Northern Static"),
                ("track", "Harbour Lights"),
                ("album", "Low Tide Radio"),
                ("trackNumber", "1"),
                ("duration", "296"),
                ("format", "json"),
            ])
        );
        assert_eq!(
            get(&body, "api_sig"),
            Some(signature(&unsigned, "secret", &md5_hex).as_str())
        );
        assert!(req.body_text().contains("artist=Northern%20Static"));
    }

    #[test]
    fn batch_scrobble_uses_indexed_params() {
        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            200,
            r#"{"scrobbles":{"scrobble":[{},{}],"@attr":{"accepted":2,"ignored":0}}}"#,
        );
        let lastfm = LastFm::new(&mock, "k", "secret", &md5_hex);
        let summary = lastfm
            .scrobble("s", &[item("A", "x", 1), item("B", "y", 2)])
            .unwrap();
        assert_eq!(
            summary,
            ScrobbleSummary {
                accepted: 2,
                ignored: 0
            }
        );
        let req = &mock.requests()[0];
        assert!(req.body_text().contains("artist%5B0%5D=A"));
        let body = form(&req.body_text());
        assert_eq!(get(&body, "method"), Some("track.scrobble"));
        assert_eq!(get(&body, "artist[1]"), Some("B"));
        assert_eq!(get(&body, "track[0]"), Some("x"));
        assert_eq!(get(&body, "timestamp[1]"), Some("2"));
        assert_eq!(get(&body, "album[0]"), None);
        assert_eq!(get(&body, "format"), Some("json"));
        // md5("api_keykartist[0]Aartist[1]Bmethodtrack.scrobbleskstimestamp[0]1
        //      timestamp[1]2track[0]xtrack[1]ysecret") from `md5sum`.
        assert_eq!(
            get(&body, "api_sig"),
            Some("234d6ef31c957c8b1008c4ed51d59698")
        );
    }

    #[test]
    fn scrobble_summary_accepts_string_counts() {
        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            200,
            r#"{"scrobbles":{"scrobble":{},"@attr":{"accepted":"0","ignored":"1"}}}"#,
        );
        let lastfm = LastFm::new(&mock, "k", "s", &md5_hex);
        assert_eq!(
            lastfm.scrobble("sk", &[item("A", "x", 1)]).unwrap(),
            ScrobbleSummary {
                accepted: 0,
                ignored: 1
            }
        );
    }

    #[test]
    fn batch_limits_and_preconditions() {
        let mock = MockHttp::new();
        let lastfm = LastFm::new(&mock, "k", "s", &md5_hex);
        let many: Vec<ScrobbleItem> = (0..51).map(|i| item("A", "x", i)).collect();
        assert_eq!(
            lastfm.scrobble("sk", &many).unwrap_err(),
            LastFmError::TooManyItems(51)
        );
        assert_eq!(
            lastfm.scrobble("sk", &[]).unwrap(),
            ScrobbleSummary::default()
        );
        let err = lastfm.scrobble(" ", &many[..50]).unwrap_err();
        assert_eq!(err, LastFmError::NoSession);
        assert!(err.is_auth());
        assert_eq!(mock.request_count(), 0);

        let unconfigured = LastFm::new(&mock, "", "s", &md5_hex);
        assert!(!unconfigured.is_configured());
        let err = unconfigured.get_token().unwrap_err();
        assert_eq!(err, LastFmError::NotConfigured);
        assert_eq!(err.to_string(), "API key not set");
        assert_eq!(mock.request_count(), 0);
    }

    #[test]
    fn error_classification() {
        let api = |code| LastFmError::Api {
            code,
            message: String::new(),
        };
        for code in [11, 16, 29] {
            assert!(api(code).is_retryable(), "{code}");
            assert!(!api(code).is_auth(), "{code}");
        }
        for code in [4, 9, 10, 14, 15, 26] {
            assert!(api(code).is_auth(), "{code}");
            assert!(!api(code).is_retryable(), "{code}");
        }
        assert!(!api(6).is_retryable() && !api(6).is_auth());
        assert!(LastFmError::Net(NetError::Timeout).is_retryable());
        assert!(LastFmError::Status(503).is_retryable());
        assert!(!LastFmError::Status(400).is_retryable());
        assert!(!LastFmError::TooManyItems(51).is_retryable());
        assert_eq!(api(11).to_string(), "Last.fm error 11");
    }

    #[test]
    fn http_failures() {
        let mock = MockHttp::new();
        mock.on(API_ROOT, 500, "<html>Internal Server Error</html>");
        let lastfm = LastFm::new(&mock, "k", "s", &md5_hex);
        let err = lastfm
            .update_now_playing("sk", &item("A", "x", 1))
            .unwrap_err();
        assert_eq!(err, LastFmError::Status(500));
        assert!(err.is_retryable());

        let mock = MockHttp::new();
        mock.on(
            API_ROOT,
            200,
            r#"{"error":"29","message":"Rate Limit Exceeded"}"#,
        );
        let lastfm = LastFm::new(&mock, "k", "s", &md5_hex);
        let err = lastfm.scrobble("sk", &[item("A", "x", 1)]).unwrap_err();
        assert!(matches!(err, LastFmError::Api { code: 29, .. }));
        assert!(err.is_retryable());

        let mock = MockHttp::new();
        mock.on_error(API_ROOT, NetError::Connect("offline".into()));
        let lastfm = LastFm::new(&mock, "k", "s", &md5_hex);
        let err = lastfm.get_token().unwrap_err();
        assert!(err.is_retryable());
        assert_eq!(err.to_string(), "Last.fm: connection failed: offline");

        let mock = MockHttp::new();
        mock.on(API_ROOT, 200, "<html>portal</html>");
        let lastfm = LastFm::new(&mock, "k", "s", &md5_hex);
        assert!(matches!(lastfm.get_token(), Err(LastFmError::Parse(_))));
    }
}
