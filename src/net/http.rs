//! Transport abstraction for every network request (README §16: all requests
//! go through [`Http`]; the WinHTTP implementation lives in `sys`, tests use
//! [`MockHttp`] — README §0.9: no real network access in tests).
//!
//! Contract for [`Http`] implementations:
//! - return `Ok(Response)` for every complete HTTP exchange, whatever the
//!   status code — protocol code inspects 404/429/503 itself;
//! - follow redirects and transparently decode gzip (`Accept-Encoding`);
//! - honour [`Request::timeout_ms`] (default [`DEFAULT_TIMEOUT_MS`], 10 s).
//!
//! Protocol code calls [`fetch`], which also tolerates transports that report
//! HTTP error statuses as `Err(NetError::Status)`.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Default request timeout (README §16: 10 s).
pub const DEFAULT_TIMEOUT_MS: u32 = 10_000;

/// HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    /// Method token as sent on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

/// An outgoing HTTP request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u32,
}

impl Request {
    /// `GET url` with the default timeout and no headers.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }

    /// `POST url` with `body` and the default timeout.
    pub fn post(url: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: Vec::new(),
            body: Some(body),
            timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }

    /// Sets header `k`, replacing any header of the same name
    /// (case-insensitive). CR and LF are removed from name and value so a
    /// value taken from user input can never inject extra header lines.
    pub fn header(mut self, k: &str, v: &str) -> Self {
        let name: String = k.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        let value: String = v.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        self.headers
            .retain(|(existing, _)| !existing.eq_ignore_ascii_case(&name));
        self.headers.push((name, value));
        self
    }

    /// Overrides the timeout in milliseconds.
    pub fn timeout(mut self, ms: u32) -> Self {
        self.timeout_ms = ms;
        self
    }

    /// Value of the first header called `name` (case-insensitive).
    pub fn header_value(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// Body as (lossy) UTF-8 text; empty when there is no body.
    pub fn body_text(&self) -> String {
        self.body
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }
}

/// A received HTTP response (any status).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// Response with `status`, no headers and `body`.
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    /// Value of the first header called `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// Body decoded as UTF-8 (invalid sequences replaced), without a leading BOM.
    pub fn text(&self) -> String {
        let body = self
            .body
            .strip_prefix(b"\xEF\xBB\xBF".as_slice())
            .unwrap_or(&self.body);
        String::from_utf8_lossy(body).into_owned()
    }

    /// `true` for 2xx statuses.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `Retry-After` in whole seconds (fractions round up). Only the
    /// delta-seconds form is understood; an HTTP-date yields `None` and the
    /// caller falls back to its own delay.
    pub fn retry_after_s(&self) -> Option<u64> {
        let value = self.header("retry-after")?.trim();
        if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
            return Some(value.parse::<u64>().unwrap_or(u64::MAX));
        }
        let secs = value.parse::<f64>().ok()?;
        if secs.is_finite() && secs >= 0.0 {
            // Float-to-int `as` saturates; values are non-negative here.
            Some(secs.ceil() as u64)
        } else {
            None
        }
    }

    /// `Ok(self)` for 2xx, otherwise `Err(NetError::Status)`.
    pub fn error_for_status(self) -> Result<Self, NetError> {
        if self.is_success() {
            Ok(self)
        } else {
            Err(NetError::Status(self.status))
        }
    }
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Transport-level failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// No complete response within [`Request::timeout_ms`].
    Timeout,
    /// DNS, TCP or TLS failure (also: unregistered URL in [`MockHttp`]).
    Connect(String),
    /// Non-success HTTP status, for callers that treat it as an error.
    Status(u16),
    /// Malformed HTTP response.
    Parse(String),
    Other(String),
}

impl NetError {
    /// Worth retrying later: timeouts, connection failures, 429 and 5xx.
    pub fn is_transient(&self) -> bool {
        match self {
            NetError::Timeout | NetError::Connect(_) => true,
            NetError::Status(status) => *status == 429 || *status >= 500,
            NetError::Parse(_) | NetError::Other(_) => false,
        }
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // In the interface language (§18): these texts reach the status bar
            // and the Preferences status lines inside other messages.
            NetError::Timeout => f.write_str(crate::t!("net.timeout")),
            NetError::Connect(msg) => f.write_str(&crate::t!("net.connect_failed", message = msg)),
            NetError::Status(status) => f.write_str(&crate::t!("net.http_status", status = status)),
            NetError::Parse(msg) => f.write_str(&crate::t!("net.invalid_response", message = msg)),
            NetError::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for NetError {}

/// Blocking HTTP transport. Implementations must be usable from any thread.
pub trait Http: Send + Sync {
    /// Performs `req`. Returns `Ok` for every complete HTTP response, whatever
    /// its status (see the module docs).
    fn send(&self, req: &Request) -> Result<Response, NetError>;
}

/// Sends `req` through `http`; a transport that reports an HTTP error status
/// as `Err(NetError::Status(s))` is normalised to `Ok(Response { status: s, .. })`
/// so protocol code only has to inspect [`Response::status`].
pub fn fetch(http: &dyn Http, req: &Request) -> Result<Response, NetError> {
    match http.send(req) {
        Err(NetError::Status(status)) => Ok(Response::new(status, Vec::new())),
        other => other,
    }
}

/// Test double for [`Http`]: canned replies registered by URL prefix (the
/// longest matching prefix wins) and a log of every request.
///
/// Registering several replies for the same prefix queues them: each request
/// takes the next reply, and the last one keeps answering once it is the only
/// one left. A URL without a matching prefix fails with [`NetError::Connect`].
#[derive(Debug, Default)]
pub struct MockHttp {
    state: Mutex<MockState>,
}

#[derive(Debug, Default)]
struct MockState {
    routes: Vec<MockRoute>,
    log: Vec<Request>,
}

#[derive(Debug)]
struct MockRoute {
    prefix: String,
    replies: VecDeque<Result<Response, NetError>>,
}

impl MockHttp {
    /// Empty mock: every request fails until a reply is registered.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a reply with `status` and a UTF-8 `body` for URLs starting with `url_prefix`.
    pub fn on(&self, url_prefix: &str, status: u16, body: &str) {
        self.push(url_prefix, Ok(Response::new(status, body.as_bytes())));
    }

    /// Like [`MockHttp::on`] with response headers and a binary body.
    pub fn on_with_headers(
        &self,
        url_prefix: &str,
        status: u16,
        headers: &[(&str, &str)],
        body: &[u8],
    ) {
        let response = Response {
            status,
            headers: headers
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            body: body.to_vec(),
        };
        self.push(url_prefix, Ok(response));
    }

    /// Queues a transport failure for URLs starting with `url_prefix`.
    pub fn on_error(&self, url_prefix: &str, error: NetError) {
        self.push(url_prefix, Err(error));
    }

    /// Every request sent so far, oldest first.
    pub fn requests(&self) -> Vec<Request> {
        self.lock().log.clone()
    }

    /// Number of requests sent so far.
    pub fn request_count(&self) -> usize {
        self.lock().log.len()
    }

    /// Forgets the request log (registered replies stay).
    pub fn clear_requests(&self) {
        self.lock().log.clear();
    }

    fn push(&self, url_prefix: &str, reply: Result<Response, NetError>) {
        let mut state = self.lock();
        if let Some(route) = state.routes.iter_mut().find(|r| r.prefix == url_prefix) {
            route.replies.push_back(reply);
        } else {
            state.routes.push(MockRoute {
                prefix: url_prefix.to_string(),
                replies: VecDeque::from([reply]),
            });
        }
    }

    fn lock(&self) -> MutexGuard<'_, MockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Http for MockHttp {
    fn send(&self, req: &Request) -> Result<Response, NetError> {
        let mut state = self.lock();
        state.log.push(req.clone());
        let route = state
            .routes
            .iter_mut()
            .filter(|r| req.url.starts_with(r.prefix.as_str()))
            .max_by_key(|r| r.prefix.len());
        let reply = route.and_then(|r| {
            if r.replies.len() > 1 {
                r.replies.pop_front()
            } else {
                r.replies.front().cloned()
            }
        });
        reply.unwrap_or_else(|| {
            Err(NetError::Connect(format!(
                "no mock response registered for {}",
                req.url
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_builders_use_defaults() {
        let get = Request::get("https://example.org/a");
        assert_eq!(get.method, Method::Get);
        assert_eq!(get.url, "https://example.org/a");
        assert_eq!(get.timeout_ms, 10_000);
        assert!(get.body.is_none());
        assert!(get.headers.is_empty());

        let post = Request::post("https://example.org/b", b"x=1".to_vec()).timeout(500);
        assert_eq!(post.method, Method::Post);
        assert_eq!(post.body.as_deref(), Some(b"x=1".as_slice()));
        assert_eq!(post.body_text(), "x=1");
        assert_eq!(post.timeout_ms, 500);
        assert_eq!(Method::Get.as_str(), "GET");
        assert_eq!(Method::Post.as_str(), "POST");
    }

    #[test]
    fn header_replaces_case_insensitively_and_strips_newlines() {
        let req = Request::get("http://h/")
            .header("User-Agent", "a")
            .header("Accept", "x")
            .header("user-agent", "b\r\nX-Evil: 1");
        assert_eq!(req.headers.len(), 2);
        assert_eq!(req.header_value("USER-AGENT"), Some("bX-Evil: 1"));
        assert_eq!(req.header_value("accept"), Some("x"));
        assert_eq!(req.header_value("missing"), None);
    }

    #[test]
    fn response_helpers() {
        let resp = Response {
            status: 200,
            headers: vec![("Content-Type".into(), "text/plain".into())],
            body: b"\xEF\xBB\xBFh\xFFi".to_vec(),
        };
        assert_eq!(resp.header("content-type"), Some("text/plain"));
        assert_eq!(resp.header("CONTENT-TYPE"), Some("text/plain"));
        assert_eq!(resp.header("x"), None);
        assert_eq!(resp.text(), "h\u{FFFD}i");
        for (status, ok) in [
            (199, false),
            (200, true),
            (204, true),
            (299, true),
            (300, false),
            (404, false),
        ] {
            assert_eq!(
                Response::new(status, "").is_success(),
                ok,
                "status {status}"
            );
        }
        assert!(Response::new(201, "").error_for_status().is_ok());
        assert_eq!(
            Response::new(503, "").error_for_status(),
            Err(NetError::Status(503))
        );
    }

    #[test]
    fn retry_after_parsing() {
        let with = |v: &str| Response {
            status: 429,
            headers: vec![("Retry-After".into(), v.into())],
            body: Vec::new(),
        };
        assert_eq!(with("120").retry_after_s(), Some(120));
        assert_eq!(with(" 5 ").retry_after_s(), Some(5));
        assert_eq!(with("1.5").retry_after_s(), Some(2));
        assert_eq!(
            with("99999999999999999999999").retry_after_s(),
            Some(u64::MAX)
        );
        assert_eq!(with("Wed, 21 Oct 2015 07:28:00 GMT").retry_after_s(), None);
        assert_eq!(with("-3").retry_after_s(), None);
        assert_eq!(with("").retry_after_s(), None);
        assert_eq!(Response::new(429, "").retry_after_s(), None);
    }

    #[test]
    fn net_error_display_and_transience() {
        assert_eq!(NetError::Timeout.to_string(), "request timed out");
        assert_eq!(
            NetError::Connect("dns".into()).to_string(),
            "connection failed: dns"
        );
        assert_eq!(NetError::Status(404).to_string(), "HTTP status 404");
        assert_eq!(
            NetError::Parse("x".into()).to_string(),
            "invalid response: x"
        );
        assert_eq!(NetError::Other("boom".into()).to_string(), "boom");
        assert!(NetError::Timeout.is_transient());
        assert!(NetError::Connect(String::new()).is_transient());
        assert!(NetError::Status(503).is_transient());
        assert!(NetError::Status(429).is_transient());
        assert!(!NetError::Status(404).is_transient());
        assert!(!NetError::Parse(String::new()).is_transient());
    }

    #[test]
    fn mock_unregistered_url_is_connect_error() {
        let mock = MockHttp::new();
        let err = mock
            .send(&Request::get("https://nowhere.test/"))
            .unwrap_err();
        assert!(matches!(err, NetError::Connect(_)));
        assert_eq!(mock.request_count(), 1);
    }

    #[test]
    fn mock_longest_prefix_wins() {
        let mock = MockHttp::new();
        mock.on("https://api.test/", 200, "generic");
        mock.on("https://api.test/v1/special", 201, "special");
        mock.on("https://api.test/v1", 202, "v1");
        let body = |url: &str| mock.send(&Request::get(url)).unwrap().text();
        assert_eq!(body("https://api.test/v1/special?x=1"), "special");
        assert_eq!(body("https://api.test/v1/other"), "v1");
        assert_eq!(body("https://api.test/v2"), "generic");
        assert!(mock.send(&Request::get("https://other.test/")).is_err());
    }

    #[test]
    fn mock_queue_is_fifo_and_last_reply_sticks() {
        let mock = MockHttp::new();
        mock.on("https://q.test/", 503, "first");
        mock.on_error("https://q.test/", NetError::Timeout);
        mock.on("https://q.test/", 200, "last");
        let req = Request::get("https://q.test/x");
        assert_eq!(mock.send(&req).unwrap().status, 503);
        assert_eq!(mock.send(&req), Err(NetError::Timeout));
        assert_eq!(mock.send(&req).unwrap().text(), "last");
        assert_eq!(mock.send(&req).unwrap().text(), "last");
    }

    #[test]
    fn mock_records_requests_and_headers() {
        let mock = MockHttp::new();
        mock.on_with_headers("https://h.test/", 200, &[("Retry-After", "3")], &[1, 2, 3]);
        let resp = mock
            .send(&Request::post("https://h.test/p", b"body".to_vec()).header("X-A", "1"))
            .unwrap();
        assert_eq!(resp.body, vec![1, 2, 3]);
        assert_eq!(resp.retry_after_s(), Some(3));
        let log = mock.requests();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].method, Method::Post);
        assert_eq!(log[0].header_value("x-a"), Some("1"));
        assert_eq!(log[0].body_text(), "body");
        mock.clear_requests();
        assert_eq!(mock.request_count(), 0);
    }

    #[test]
    fn mock_is_shareable_across_threads() {
        let mock = MockHttp::new();
        mock.on("https://t.test/", 200, "ok");
        std::thread::scope(|scope| {
            for i in 0..4 {
                let mock = &mock;
                scope.spawn(move || {
                    for j in 0..25 {
                        let url = format!("https://t.test/{i}/{j}");
                        assert!(mock.send(&Request::get(url)).unwrap().is_success());
                    }
                });
            }
        });
        assert_eq!(mock.request_count(), 100);
    }

    struct StatusAsError;

    impl Http for StatusAsError {
        fn send(&self, _req: &Request) -> Result<Response, NetError> {
            Err(NetError::Status(404))
        }
    }

    #[test]
    fn fetch_normalises_status_errors() {
        let resp = fetch(&StatusAsError, &Request::get("https://x.test/")).unwrap();
        assert_eq!(resp.status, 404);
        let mock = MockHttp::new();
        mock.on_error("https://x.test/", NetError::Timeout);
        assert_eq!(
            fetch(&mock, &Request::get("https://x.test/")),
            Err(NetError::Timeout)
        );
    }
}
