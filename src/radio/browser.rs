//! radio-browser.info client (README §14.2): server discovery with fallback,
//! station search, click counting, country/tag lists and top lists.
//!
//! Every [`Client`] call tries the servers in order, moving on after a
//! transport error, 5xx or 429, and remembers the server that answered.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::net::http::{self, Http, NetError, Request, Response};
use crate::net::url;

/// Server list endpoint (README §14.2).
pub const SERVERS_URL: &str = "https://all.api.radio-browser.info/json/servers";

/// Used when the server list cannot be fetched (README §14.2).
pub const FALLBACK_SERVERS: [&str; 3] = [
    "https://de1.api.radio-browser.info",
    "https://nl1.api.radio-browser.info",
    "https://at1.api.radio-browser.info",
];

/// Page size used when a limit of 0 is given.
pub const DEFAULT_LIMIT: u32 = 100;
/// Tag suggestion count (README §14.2: `limit=200`).
pub const DEFAULT_TAG_LIMIT: u32 = 200;

/// radio-browser failure.
///
/// Kept identical to `radio::icy::RadioError` so the two can later be merged
/// into one shared type without touching callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RadioError {
    /// Transport failure (for [`Client`]: the last server's error).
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

/// Parses `/json/servers` (`[{"ip": "…", "name": "de1.api.radio-browser.info"}, …]`)
/// into `https://<name>` base URLs, lower-cased and de-duplicated in order.
/// Names that are not plain host names are skipped; malformed JSON gives an
/// empty list.
pub fn parse_servers(json: &str) -> Vec<String> {
    let Ok(Value::Array(entries)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for entry in &entries {
        let Some(name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
        let valid = !name.is_empty()
            && name.contains('.')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        let server = format!("https://{name}");
        if valid && !out.contains(&server) {
            out.push(server);
        }
    }
    out
}

/// Deterministic Fisher–Yates shuffle driven by xorshift64 (seed 0 is
/// replaced by a fixed non-zero constant).
pub fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut state = if seed == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        seed
    };
    for i in (1..v.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bound = i as u64 + 1;
        let j = (state % bound) as usize;
        v.swap(i, j);
    }
}

/// Fetches [`SERVERS_URL`] and returns the server list shuffled with `seed`
/// (README: "shuffle, use the first"); [`FALLBACK_SERVERS`] (also shuffled)
/// if the list cannot be fetched or is empty.
pub fn discover_servers(http: &dyn Http, ua: &str, seed: u64) -> Vec<String> {
    let mut servers = match http::fetch(http, &json_request(SERVERS_URL, ua)) {
        Ok(resp) if resp.is_success() => parse_servers(&resp.text()),
        _ => Vec::new(),
    };
    if servers.is_empty() {
        servers = FALLBACK_SERVERS.iter().map(|s| (*s).to_string()).collect();
    }
    shuffle(&mut servers, seed);
    servers
}

/// A station as returned by radio-browser (field names mapped from the API:
/// `stationuuid` → `uuid`, `hls`/`lastcheckok` 0/1 → bool). Missing or
/// `null` fields become defaults; numbers may also arrive as strings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Station {
    #[serde(rename = "stationuuid", deserialize_with = "de_string")]
    pub uuid: String,
    #[serde(deserialize_with = "de_string")]
    pub name: String,
    #[serde(deserialize_with = "de_string")]
    pub url: String,
    #[serde(deserialize_with = "de_string")]
    pub url_resolved: String,
    #[serde(deserialize_with = "de_string")]
    pub homepage: String,
    /// Comma-separated.
    #[serde(deserialize_with = "de_string")]
    pub tags: String,
    #[serde(deserialize_with = "de_string")]
    pub countrycode: String,
    #[serde(deserialize_with = "de_string")]
    pub language: String,
    #[serde(deserialize_with = "de_string")]
    pub codec: String,
    /// kbit/s (0 = unknown).
    #[serde(deserialize_with = "de_u32")]
    pub bitrate: u32,
    #[serde(deserialize_with = "de_i64")]
    pub votes: i64,
    #[serde(deserialize_with = "de_i64")]
    pub clickcount: i64,
    #[serde(deserialize_with = "de_bool")]
    pub hls: bool,
    #[serde(deserialize_with = "de_bool")]
    pub lastcheckok: bool,
}

impl Station {
    /// URL to play: `url_resolved` (README §14.2), else `url`.
    pub fn stream_url(&self) -> &str {
        if self.url_resolved.trim().is_empty() {
            self.url.trim()
        } else {
            self.url_resolved.trim()
        }
    }
}

/// `/json/countries` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Country {
    #[serde(deserialize_with = "de_string")]
    pub name: String,
    /// ISO 3166-1 alpha-2 code (API field `iso_3166_1`).
    #[serde(rename = "iso_3166_1", deserialize_with = "de_string")]
    pub code: String,
    #[serde(deserialize_with = "de_u32")]
    pub stationcount: u32,
}

/// `/json/tags` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Tag {
    #[serde(deserialize_with = "de_string")]
    pub name: String,
    #[serde(deserialize_with = "de_u32")]
    pub stationcount: u32,
}

/// Result ordering of a station search.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Order {
    #[default]
    ClickCount,
    Votes,
    Name,
    Bitrate,
}

impl Order {
    /// API value of the `order` parameter.
    pub fn as_str(self) -> &'static str {
        match self {
            Order::ClickCount => "clickcount",
            Order::Votes => "votes",
            Order::Name => "name",
            Order::Bitrate => "bitrate",
        }
    }

    /// `reverse` parameter: descending for counts and bitrate, A→Z for names.
    pub fn reverse(self) -> bool {
        !matches!(self, Order::Name)
    }
}

/// Station search form (README §14.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchParams {
    pub name: String,
    pub countrycode: String,
    pub tag: String,
    pub language: String,
    pub order: Order,
    pub offset: u32,
    /// 0 means [`DEFAULT_LIMIT`].
    pub limit: u32,
}

impl Default for SearchParams {
    fn default() -> Self {
        Self {
            name: String::new(),
            countrycode: String::new(),
            tag: String::new(),
            language: String::new(),
            order: Order::ClickCount,
            offset: 0,
            limit: DEFAULT_LIMIT,
        }
    }
}

/// `/json/stations/search?name=&countrycode=&tag=&language=&order=clickcount&reverse=true&hidebroken=true&offset=0&limit=100`.
/// Blank filters are left out (an empty `countrycode=` would only match
/// stations without a country); `order`, `reverse`, `hidebroken`, `offset`
/// and `limit` are always present.
pub fn search_path(p: &SearchParams) -> String {
    let offset = p.offset.to_string();
    let limit = effective_limit(p.limit, DEFAULT_LIMIT).to_string();
    let mut pairs: Vec<(&str, &str)> = Vec::with_capacity(9);
    for (key, value) in [
        ("name", p.name.trim()),
        ("countrycode", p.countrycode.trim()),
        ("tag", p.tag.trim()),
        ("language", p.language.trim()),
    ] {
        if !value.is_empty() {
            pairs.push((key, value));
        }
    }
    pairs.extend([
        ("order", p.order.as_str()),
        ("reverse", if p.order.reverse() { "true" } else { "false" }),
        ("hidebroken", "true"),
        ("offset", offset.as_str()),
        ("limit", limit.as_str()),
    ]);
    format!("/json/stations/search?{}", url::query(&pairs))
}

/// Parses a station array (search and top-list responses). Entries without
/// a `stationuuid` are dropped.
pub fn parse_stations(json: &str) -> Result<Vec<Station>, RadioError> {
    let stations: Vec<Station> = parse_json(json)?;
    Ok(stations
        .into_iter()
        .filter(|s| !s.uuid.trim().is_empty())
        .collect())
}

/// radio-browser API client over an ordered server list.
pub struct Client<'a> {
    http: &'a dyn Http,
    ua: String,
    servers: Vec<String>,
    current: AtomicUsize,
}

impl<'a> Client<'a> {
    /// `servers` are base URLs (e.g. from [`discover_servers`]); an empty list
    /// means [`FALLBACK_SERVERS`]. `ua` is sent as the User-Agent
    /// (README: `Lorem/<version>`).
    pub fn new(http: &'a dyn Http, ua: &str, servers: Vec<String>) -> Self {
        let mut servers: Vec<String> = servers
            .into_iter()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if servers.is_empty() {
            servers = FALLBACK_SERVERS.iter().map(|s| (*s).to_string()).collect();
        }
        Self {
            http,
            ua: ua.to_string(),
            servers,
            current: AtomicUsize::new(0),
        }
    }

    /// Server list in try order.
    pub fn servers(&self) -> &[String] {
        &self.servers
    }

    /// The server the next call starts with (the last one that answered).
    pub fn current_server(&self) -> &str {
        let index = self.current.load(Ordering::Relaxed);
        self.servers.get(index).map_or("", String::as_str)
    }

    /// Station search.
    pub fn search(&self, p: &SearchParams) -> Result<Vec<Station>, RadioError> {
        parse_stations(&self.get(&search_path(p))?.text())
    }

    /// Counts a station start (`GET /json/url/<stationuuid>`, README §14.2).
    pub fn click(&self, uuid: &str) -> Result<(), RadioError> {
        let resp = self.get(&format!("/json/url/{}", url::encode(uuid.trim())))?;
        if let Ok(value) = serde_json::from_str::<Value>(&resp.text()) {
            if value.get("ok").and_then(Value::as_bool) == Some(false) {
                let message = value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("click not counted");
                return Err(RadioError::Api(message.to_string()));
            }
        }
        Ok(())
    }

    /// Country list for the Country combo (`/json/countries`).
    pub fn countries(&self) -> Result<Vec<Country>, RadioError> {
        parse_json(&self.get("/json/countries")?.text())
    }

    /// Most used tags (`/json/tags?order=stationcount&reverse=true&limit=…`;
    /// 0 means [`DEFAULT_TAG_LIMIT`]).
    pub fn tags(&self, limit: u32) -> Result<Vec<Tag>, RadioError> {
        let limit = effective_limit(limit, DEFAULT_TAG_LIMIT);
        parse_json(
            &self
                .get(&format!(
                    "/json/tags?order=stationcount&reverse=true&limit={limit}"
                ))?
                .text(),
        )
    }

    /// Most clicked stations (`/json/stations/topclick/<limit>?hidebroken=true`).
    pub fn top_clicks(&self, limit: u32) -> Result<Vec<Station>, RadioError> {
        let limit = effective_limit(limit, DEFAULT_LIMIT);
        parse_stations(
            &self
                .get(&format!("/json/stations/topclick/{limit}?hidebroken=true"))?
                .text(),
        )
    }

    /// Most voted stations (`/json/stations/topvote/<limit>?hidebroken=true`).
    pub fn top_votes(&self, limit: u32) -> Result<Vec<Station>, RadioError> {
        let limit = effective_limit(limit, DEFAULT_LIMIT);
        parse_stations(
            &self
                .get(&format!("/json/stations/topvote/{limit}?hidebroken=true"))?
                .text(),
        )
    }

    /// GETs `path` from the current server, then the following ones, until a
    /// server answers with something other than a transport error, 5xx or 429.
    fn get(&self, path: &str) -> Result<Response, RadioError> {
        let count = self.servers.len();
        let start = self.current.load(Ordering::Relaxed);
        let mut last_error = RadioError::Net(NetError::Connect("no radio-browser server".into()));
        for step in 0..count {
            let index = (start + step) % count;
            let Some(server) = self.servers.get(index) else {
                continue;
            };
            match http::fetch(self.http, &json_request(&url::join(server, path), &self.ua)) {
                Ok(resp) if resp.status >= 500 || resp.status == 429 => {
                    last_error = RadioError::Status(resp.status);
                }
                Ok(resp) => {
                    self.current.store(index, Ordering::Relaxed);
                    return if resp.is_success() {
                        Ok(resp)
                    } else {
                        Err(RadioError::Status(resp.status))
                    };
                }
                Err(e) => last_error = RadioError::Net(e),
            }
        }
        Err(last_error)
    }
}

fn json_request(target: &str, ua: &str) -> Request {
    let req = Request::get(target).header("Accept", "application/json");
    if ua.is_empty() {
        req
    } else {
        req.header("User-Agent", ua)
    }
}

fn effective_limit(limit: u32, default: u32) -> u32 {
    if limit == 0 {
        default
    } else {
        limit
    }
}

fn parse_json<T: for<'de> Deserialize<'de>>(json: &str) -> Result<T, RadioError> {
    serde_json::from_str(json).map_err(|e| RadioError::Parse(e.to_string()))
}

fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

fn de_i64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let value = match Value::deserialize(d)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i64),
        Value::Bool(b) => Some(i64::from(b)),
        _ => None,
    };
    Ok(value.unwrap_or(0))
}

fn de_u32<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    let value = de_i64(d)?;
    Ok(u32::try_from(value.max(0)).unwrap_or(u32::MAX))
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

    const UA: &str = "Lorem/0.1.0";

    const STATIONS_JSON: &str = r#"[
      {"changeuuid":"c1","stationuuid":"9617a958-0601-11e8-ae97-52543be04c81","serveruuid":null,
       "name":"Harbour FM","url":"http://harbour.test/listen.pls","url_resolved":"http://harbour.test:8000/stream",
       "homepage":"https://harbour.test/","favicon":"https://harbour.test/f.png","tags":"indie,rock",
       "country":"Germany","countrycode":"DE","iso_3166_2":null,"state":"","language":"german,english",
       "languagecodes":"de,en","votes":1234,"lastchangetime":"2024-01-01 00:00:00","codec":"MP3","bitrate":128,
       "hls":0,"lastcheckok":1,"clickcount":5678,"clicktrend":3,"ssl_error":0,"geo_lat":null,"has_extended_info":false},
      {"stationuuid":"b2","name":"HLS Live","url":"https://live.test/master.m3u8","url_resolved":"",
       "codec":"AAC","bitrate":"64","votes":"7","clickcount":null,"hls":1,"lastcheckok":false},
      {"name":"no uuid"},
      {"stationuuid":"c3"}
    ]"#;

    #[test]
    fn parse_servers_builds_https_urls_and_dedupes() {
        let json = r#"[
            {"ip":"1.2.3.4","name":"de1.api.radio-browser.info"},
            {"ip":"::1","name":"DE1.api.radio-browser.info"},
            {"ip":"5.6.7.8","name":"nl1.api.radio-browser.info."},
            {"ip":"9.9.9.9","name":"evil.test/@x"},
            {"ip":"9.9.9.8","name":""},
            {"ip":"9.9.9.7"},
            {"ip":"9.9.9.6","name":"localhost"}
        ]"#;
        assert_eq!(
            parse_servers(json),
            vec![
                "https://de1.api.radio-browser.info",
                "https://nl1.api.radio-browser.info"
            ]
        );
        assert!(parse_servers("not json").is_empty());
        assert!(parse_servers(r#"{"name":"x.y"}"#).is_empty());
    }

    #[test]
    fn shuffle_is_deterministic_permutation() {
        let original: Vec<String> = (0..20).map(|i| format!("s{i}")).collect();
        let mut a = original.clone();
        let mut b = original.clone();
        shuffle(&mut a, 42);
        shuffle(&mut b, 42);
        assert_eq!(a, b);
        assert_ne!(a, original);
        let mut sorted = a.clone();
        sorted.sort();
        let mut expected = original.clone();
        expected.sort();
        assert_eq!(sorted, expected);
        let mut c = original.clone();
        shuffle(&mut c, 43);
        assert_ne!(a, c);
        let mut zero = original.clone();
        shuffle(&mut zero, 0);
        assert_ne!(zero, original);
        let mut empty: Vec<String> = Vec::new();
        shuffle(&mut empty, 1);
        let mut one = vec!["x".to_string()];
        shuffle(&mut one, 1);
        assert_eq!(one, vec!["x"]);
    }

    #[test]
    fn discover_servers_uses_list_or_fallback() {
        let mock = MockHttp::new();
        mock.on(
            SERVERS_URL,
            200,
            r#"[{"name":"a.api.radio-browser.info"},{"name":"b.api.radio-browser.info"}]"#,
        );
        let mut servers = discover_servers(&mock, UA, 7);
        assert_eq!(mock.requests()[0].header_value("User-Agent"), Some(UA));
        servers.sort();
        assert_eq!(
            servers,
            vec![
                "https://a.api.radio-browser.info",
                "https://b.api.radio-browser.info"
            ]
        );
        assert_eq!(
            discover_servers(&mock, UA, 7),
            discover_servers(&mock, UA, 7)
        );

        let failing = MockHttp::new();
        failing.on_error(SERVERS_URL, NetError::Timeout);
        let mut servers = discover_servers(&failing, UA, 3);
        servers.sort();
        let mut fallback: Vec<String> = FALLBACK_SERVERS.iter().map(|s| s.to_string()).collect();
        fallback.sort();
        assert_eq!(servers, fallback);

        let empty = MockHttp::new();
        empty.on(SERVERS_URL, 200, "[]");
        assert_eq!(discover_servers(&empty, UA, 3).len(), 3);
    }

    #[test]
    fn stations_parse_from_api_field_names() {
        let stations = parse_stations(STATIONS_JSON).unwrap();
        assert_eq!(stations.len(), 3);
        let s = &stations[0];
        assert_eq!(s.uuid, "9617a958-0601-11e8-ae97-52543be04c81");
        assert_eq!(s.name, "Harbour FM");
        assert_eq!(s.url, "http://harbour.test/listen.pls");
        assert_eq!(s.url_resolved, "http://harbour.test:8000/stream");
        assert_eq!(s.stream_url(), "http://harbour.test:8000/stream");
        assert_eq!(s.homepage, "https://harbour.test/");
        assert_eq!(s.tags, "indie,rock");
        assert_eq!(s.countrycode, "DE");
        assert_eq!(s.language, "german,english");
        assert_eq!(s.codec, "MP3");
        assert_eq!(s.bitrate, 128);
        assert_eq!(s.votes, 1234);
        assert_eq!(s.clickcount, 5678);
        assert!(!s.hls);
        assert!(s.lastcheckok);

        let h = &stations[1];
        assert!(h.hls);
        assert!(!h.lastcheckok);
        assert_eq!(h.bitrate, 64);
        assert_eq!(h.votes, 7);
        assert_eq!(h.clickcount, 0);
        assert_eq!(h.stream_url(), "https://live.test/master.m3u8");

        let bare = &stations[2];
        assert_eq!(bare.uuid, "c3");
        assert_eq!(bare.name, "");
        assert_eq!(bare.bitrate, 0);
        assert!(matches!(parse_stations("{}"), Err(RadioError::Parse(_))));
    }

    #[test]
    fn search_path_format() {
        assert_eq!(
            search_path(&SearchParams::default()),
            "/json/stations/search?order=clickcount&reverse=true&hidebroken=true&offset=0&limit=100"
        );
        let p = SearchParams {
            name: "jazz & blues".into(),
            countrycode: "TR".into(),
            tag: "lo-fi".into(),
            language: "türkçe".into(),
            order: Order::Name,
            offset: 200,
            limit: 0,
        };
        assert_eq!(
            search_path(&p),
            "/json/stations/search?name=jazz%20%26%20blues&countrycode=TR&tag=lo-fi&language=t%C3%BCrk%C3%A7e&order=name&reverse=false&hidebroken=true&offset=200&limit=100"
        );
        for (order, value, reverse) in [
            (Order::ClickCount, "clickcount", true),
            (Order::Votes, "votes", true),
            (Order::Name, "name", false),
            (Order::Bitrate, "bitrate", true),
        ] {
            assert_eq!(order.as_str(), value);
            assert_eq!(order.reverse(), reverse);
            let path = search_path(&SearchParams {
                order,
                limit: 25,
                ..SearchParams::default()
            });
            assert!(
                path.contains(&format!("order={value}&reverse={reverse}&")),
                "{path}"
            );
            assert!(path.ends_with("&limit=25"), "{path}");
        }
    }

    #[test]
    fn client_fails_over_and_remembers_working_server() {
        let mock = MockHttp::new();
        mock.on_error("https://s1.test/", NetError::Connect("refused".into()));
        mock.on("https://s2.test/", 503, "maintenance");
        mock.on("https://s3.test/", 200, STATIONS_JSON);
        let servers = vec![
            "https://s1.test".to_string(),
            "https://s2.test/".to_string(),
            "https://s3.test".to_string(),
        ];
        let client = Client::new(&mock, UA, servers);
        assert_eq!(client.current_server(), "https://s1.test");
        let stations = client.search(&SearchParams::default()).unwrap();
        assert_eq!(stations.len(), 3);
        assert_eq!(client.current_server(), "https://s3.test");
        let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
        assert_eq!(urls.len(), 3);
        assert!(urls[0].starts_with("https://s1.test/json/stations/search?"));
        assert!(urls[1].starts_with("https://s2.test/json/stations/search?"));
        assert!(urls[2].starts_with("https://s3.test/json/stations/search?"));
        for req in mock.requests() {
            assert_eq!(req.header_value("user-agent"), Some(UA));
        }

        mock.clear_requests();
        client.top_votes(10).unwrap();
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].url,
            "https://s3.test/json/stations/topvote/10?hidebroken=true"
        );
    }

    #[test]
    fn client_wraps_around_and_reports_last_error() {
        let mock = MockHttp::new();
        mock.on("https://a.test/", 200, "[]");
        mock.on_error("https://b.test/", NetError::Timeout);
        let client = Client::new(
            &mock,
            UA,
            vec!["https://a.test".into(), "https://b.test".into()],
        );
        client.current.store(1, Ordering::Relaxed);
        assert!(client.countries().unwrap().is_empty());
        assert_eq!(client.current_server(), "https://a.test");

        let down = MockHttp::new();
        down.on("https://a.test/", 502, "");
        down.on_error("https://b.test/", NetError::Timeout);
        let client = Client::new(
            &down,
            UA,
            vec!["https://a.test".into(), "https://b.test".into()],
        );
        assert_eq!(
            client.top_clicks(5).unwrap_err(),
            RadioError::Net(NetError::Timeout)
        );
        assert_eq!(down.request_count(), 2);
        assert_eq!(client.current_server(), "https://a.test");
    }

    #[test]
    fn client_does_not_fail_over_on_client_errors() {
        let mock = MockHttp::new();
        mock.on("https://a.test/", 404, "");
        mock.on("https://b.test/", 200, "[]");
        let client = Client::new(
            &mock,
            UA,
            vec!["https://a.test".into(), "https://b.test".into()],
        );
        assert_eq!(client.tags(0).unwrap_err(), RadioError::Status(404));
        assert_eq!(mock.request_count(), 1);
    }

    #[test]
    fn client_endpoints() {
        let mock = MockHttp::new();
        mock.on(
            "https://r.test/json/url/",
            200,
            r#"{"ok":true,"message":"retrieved station url","url":"http://x"}"#,
        );
        mock.on(
            "https://r.test/json/countries",
            200,
            r#"[{"name":"Germany","iso_3166_1":"DE","stationcount":3000},{"name":"Türkiye","iso_3166_1":"TR","stationcount":"512"}]"#,
        );
        mock.on(
            "https://r.test/json/tags",
            200,
            r#"[{"name":"pop","stationcount":9000},{"name":"jazz"}]"#,
        );
        mock.on("https://r.test/json/stations/topclick/", 200, STATIONS_JSON);
        let client = Client::new(&mock, UA, vec!["https://r.test".into()]);

        client
            .click("9617a958-0601-11e8-ae97-52543be04c81")
            .unwrap();
        let countries = client.countries().unwrap();
        assert_eq!(
            countries[1],
            Country {
                name: "Türkiye".into(),
                code: "TR".into(),
                stationcount: 512
            }
        );
        let tags = client.tags(0).unwrap();
        assert_eq!(
            tags[0],
            Tag {
                name: "pop".into(),
                stationcount: 9000
            }
        );
        assert_eq!(tags[1].stationcount, 0);
        assert_eq!(client.top_clicks(0).unwrap().len(), 3);

        let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
        assert_eq!(
            urls,
            vec![
                "https://r.test/json/url/9617a958-0601-11e8-ae97-52543be04c81",
                "https://r.test/json/countries",
                "https://r.test/json/tags?order=stationcount&reverse=true&limit=200",
                "https://r.test/json/stations/topclick/100?hidebroken=true",
            ]
        );
    }

    #[test]
    fn click_reports_api_failure() {
        let mock = MockHttp::new();
        mock.on(
            "https://r.test/json/url/",
            200,
            r#"{"ok":false,"message":"station not found"}"#,
        );
        let client = Client::new(&mock, UA, vec!["https://r.test".into()]);
        let err = client.click("nope").unwrap_err();
        assert_eq!(err, RadioError::Api("station not found".into()));
        assert_eq!(err.to_string(), "radio server error: station not found");
    }

    #[test]
    fn empty_server_list_uses_fallbacks() {
        let mock = MockHttp::new();
        let client = Client::new(&mock, UA, vec![" ".into()]);
        assert_eq!(client.servers(), FALLBACK_SERVERS.as_slice());
        assert!(client.search(&SearchParams::default()).is_err());
        assert_eq!(mock.request_count(), 3);
    }

    #[test]
    fn hls_error_text() {
        assert_eq!(
            RadioError::HlsNotSupported.to_string(),
            "HLS streams are not supported"
        );
    }
}
