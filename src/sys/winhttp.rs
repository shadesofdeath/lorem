//! WinHTTP client (README §4: HTTP goes through WinHTTP, no HTTP crate): the
//! real [`Http`] transport and a streaming GET for internet radio (§14.1).
//!
//! - One session per [`WinHttp`], opened by its first request with
//!   `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY` (system / WPAD proxy settings; the
//!   default proxy before Windows 8.1): an idle client loads no network stack
//!   (README §19, T0). `WinHttp` is `Send + Sync`: share one
//!   instance (`Arc<WinHttp>` / `Arc<dyn Http>`); every call runs
//!   synchronously on the calling thread with its own connection and request
//!   handles, so it blocks — never call it from the UI thread (§5.1).
//! - WinHTTP follows redirects itself (at most 10, never HTTPS → HTTP: such a
//!   redirect comes back as the 3xx response). gzip/deflate are requested and
//!   decoded transparently when the OS supports it (Windows 8.1+); a caller's
//!   own `Accept-Encoding` header is dropped in that case.
//! - [`Request::timeout_ms`] bounds the whole [`Http::send`] exchange (name
//!   resolution, connect, send, response headers and body); 0 = no limit.
//!   A transfer that keeps delivering data is cut off exactly at the deadline;
//!   a server that goes completely silent is detected by WinHTTP's own timer,
//!   which rounds up to whole 4 s steps (measured on Windows 10/11: 0.3 s and
//!   2.5 s → 4 s, 4.5 s → 8 s; the default 10 s → 12 s).
//! - [`Http::send`] fails with [`NetError::Other`] once the body grows past
//!   the configured cap ([`MAX_BODY`] by default).
//! - Errors map onto [`NetError`]: timeouts → `Timeout`; name resolution,
//!   refused/reset connections and TLS failures → `Connect`; malformed
//!   responses → `Parse`; everything else (bad URL, redirect loop, body too
//!   large) → `Other`.

use std::ffi::c_void;
use std::fmt;
use std::io::{self, Read};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_INSUFFICIENT_BUFFER};
use windows::Win32::Networking::WinHttp::*;

use super::wide;
use crate::net::http::{Http, NetError, Request, Response};
use crate::net::url;

/// Default cap on a [`Http::send`] response body: 32 MiB.
pub const MAX_BODY: usize = 32 * 1024 * 1024;

/// Requests WinHTTP may restart after `ERROR_WINHTTP_RESEND_REQUEST`.
const MAX_RESENDS: u32 = 2;

/// Session settings for [`WinHttp::with_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinHttpConfig {
    /// User-Agent sent when a request has no `User-Agent` header of its own.
    pub user_agent: String,
    /// Largest accepted [`Http::send`] response body in bytes.
    pub max_body: usize,
}

impl Default for WinHttpConfig {
    /// `Lorem/<version>` and [`MAX_BODY`].
    fn default() -> Self {
        Self {
            user_agent: crate::build_info::user_agent(),
            max_body: MAX_BODY,
        }
    }
}

/// An open WinHTTP handle (session, connection or request), closed on drop.
struct Handle(*mut c_void);

// SAFETY: WinHTTP handles are not bound to the thread that opened them; WinHTTP
// serialises work on a handle internally, so a handle may be moved to and
// closed on another thread.
unsafe impl Send for Handle {}
// SAFETY: shared (`&`) access passes the handle only to WinHTTP calls that are
// safe to make concurrently: `WinHttpConnect` on the session handle (one
// session serving several threads is the documented usage). Request and
// connection handles are only used through their owning, non-shared value.
unsafe impl Sync for Handle {}

impl Handle {
    /// Wraps a handle returned by a WinHTTP open call; null → the thread's
    /// last error. Must be called right after that call.
    fn open(raw: *mut c_void) -> Result<Handle, NetError> {
        if raw.is_null() {
            Err(last_error())
        } else {
            Ok(Handle(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle came from WinHTTP, is non-null and is closed once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// The WinHTTP implementation of [`Http`] (see the module docs).
pub struct WinHttp {
    /// Opened by the first request.
    session: OnceLock<Arc<Handle>>,
    /// User-Agent, NUL-terminated.
    agent: Vec<u16>,
    max_body: usize,
}

impl fmt::Debug for WinHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WinHttp")
            .field("max_body", &self.max_body)
            .finish_non_exhaustive()
    }
}

impl WinHttp {
    /// Client with [`WinHttpConfig::default`].
    pub fn new() -> Result<WinHttp, NetError> {
        WinHttp::with_config(WinHttpConfig::default())
    }

    /// A client with these settings. The session is opened by the first request
    /// (an unavailable WinHTTP fails that request).
    pub fn with_config(config: WinHttpConfig) -> Result<WinHttp, NetError> {
        Ok(WinHttp {
            session: OnceLock::new(),
            agent: wide(&config.user_agent),
            max_body: config.max_body,
        })
    }

    /// The session, opened on first use.
    fn session(&self) -> Result<&Arc<Handle>, NetError> {
        if let Some(s) = self.session.get() {
            return Ok(s);
        }
        let open = |access: WINHTTP_ACCESS_TYPE| {
            // SAFETY: `agent` is NUL-terminated and outlives the call; null proxy
            // name and bypass list are what these access types require.
            let raw = unsafe {
                WinHttpOpen(
                    PCWSTR(self.agent.as_ptr()),
                    access,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                )
            };
            Handle::open(raw)
        };
        // Automatic proxy needs Windows 8.1; fall back to the default proxy.
        let session = open(WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY)
            .or_else(|_| open(WINHTTP_ACCESS_TYPE_DEFAULT_PROXY))?;
        // Two first requests at once: the second session is closed again.
        Ok(self.session.get_or_init(|| Arc::new(session)))
    }

    /// Body cap of [`Http::send`] in bytes.
    pub fn max_body(&self) -> usize {
        self.max_body
    }

    /// Sends `req` and returns once the response headers have arrived; the
    /// body is then read incrementally through [`HttpStream`]'s [`Read`]
    /// (no size cap — meant for endless radio streams).
    ///
    /// [`Request::timeout_ms`] bounds everything up to the response headers
    /// and then each single read: a stream that delivers nothing for that long
    /// (rounded up to WinHTTP's 4 s steps) fails with
    /// [`io::ErrorKind::TimedOut`]. Any status is `Ok`.
    pub fn open_stream(&self, req: &Request) -> Result<HttpStream, NetError> {
        let deadline = Deadline::new(req.timeout_ms);
        let ex = self.exchange(req, &deadline)?;
        let url = query_url(&ex.request).unwrap_or_else(|| req.url.clone());
        Ok(HttpStream {
            request: ex.request,
            _connect: ex.connect,
            _session: ex.session,
            status: ex.status,
            headers: ex.headers,
            url,
            eof: false,
        })
    }

    /// Opens a request, sends it and waits for the response headers.
    fn exchange(&self, req: &Request, deadline: &Deadline) -> Result<Exchange, NetError> {
        let parts = url::parse(&req.url)
            .ok_or_else(|| NetError::Other(format!("unsupported URL: {}", req.url)))?;
        let session = Arc::clone(self.session()?);
        let host = wide(&parts.host);
        // SAFETY: valid session handle; `host` is NUL-terminated and outlives the call.
        let connect = Handle::open(unsafe {
            WinHttpConnect(session.0, PCWSTR(host.as_ptr()), parts.port, 0)
        })?;
        let verb = wide(req.method.as_str());
        let target = wide(&parts.path_and_query);
        // `url::parse` already percent-encoded the target: send it unchanged.
        let mut flags = WINHTTP_FLAG_ESCAPE_DISABLE | WINHTTP_FLAG_ESCAPE_DISABLE_QUERY;
        if parts.https {
            flags |= WINHTTP_FLAG_SECURE;
        }
        // SAFETY: valid connection handle; verb and target are NUL-terminated and
        // outlive the call; null version, referrer and accept types select the
        // defaults (HTTP/1.1, none, any).
        let request = Handle::open(unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(verb.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        })?;
        set_timeouts(&request, req.timeout_ms)?;
        let decompress = set_option_u32(
            &request,
            WINHTTP_OPTION_DECOMPRESSION,
            WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
        )
        .is_ok();
        let headers = header_block(&req.headers, decompress);
        let body = req.body.as_deref().unwrap_or(&[]);
        let body_len = u32::try_from(body.len())
            .map_err(|_| NetError::Other("request body too large".into()))?;
        let mut resends = 0;
        loop {
            deadline.remaining()?;
            // SAFETY: valid request handle; the header block and the body outlive
            // this synchronous call and are passed with their exact lengths (None
            // for empty ones: a zero length would mean "NUL-terminated").
            let sent = unsafe {
                WinHttpSendRequest(
                    request.0,
                    (!headers.is_empty()).then_some(headers.as_slice()),
                    (!body.is_empty()).then_some(body.as_ptr().cast::<c_void>()),
                    body_len,
                    body_len,
                    0,
                )
            };
            // SAFETY: the request was sent on this handle; the reserved pointer is null.
            let received = sent
                .and_then(|()| unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) });
            match received {
                Ok(()) => break,
                Err(e)
                    if win32_code(&e) == ERROR_WINHTTP_RESEND_REQUEST && resends < MAX_RESENDS =>
                {
                    resends += 1;
                }
                Err(e) => return Err(map_error(win32_code(&e))),
            }
        }
        let status = query_status(&request)?;
        let headers = query_headers(&request);
        Ok(Exchange {
            request,
            connect,
            session,
            status,
            headers,
        })
    }
}

impl Http for WinHttp {
    fn send(&self, req: &Request) -> Result<Response, NetError> {
        let deadline = Deadline::new(req.timeout_ms);
        let ex = self.exchange(req, &deadline)?;
        let body = read_body(&ex, self.max_body, &deadline)?;
        Ok(Response {
            status: ex.status,
            headers: ex.headers,
            body,
        })
    }
}

/// A request whose response headers have arrived.
struct Exchange {
    // Declaration order is drop order: request, then connection, then session.
    request: Handle,
    connect: Handle,
    session: Arc<Handle>,
    status: u16,
    headers: Vec<(String, String)>,
}

/// A response body read incrementally ([`WinHttp::open_stream`]). Reading
/// blocks until data arrives; `read` returns 0 at the end of the body. All
/// handles are closed on drop, which also aborts an unfinished transfer.
pub struct HttpStream {
    // Declaration order is drop order: request, then connection, then session.
    request: Handle,
    _connect: Handle,
    _session: Arc<Handle>,
    status: u16,
    headers: Vec<(String, String)>,
    url: String,
    eof: bool,
}

impl HttpStream {
    /// HTTP status of the (final) response.
    pub fn status(&self) -> u16 {
        self.status
    }

    /// Value of the first header called `name` (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Every response header in arrival order.
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    /// URL of the final response, after redirects.
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl fmt::Debug for HttpStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpStream")
            .field("status", &self.status)
            .field("url", &self.url)
            .field("eof", &self.eof)
            .finish_non_exhaustive()
    }
}

impl Read for HttpStream {
    /// Errors carry a [`NetError`] (`io::Error::get_ref` + `downcast_ref`):
    /// `TimedOut` for a stalled stream, `ConnectionAborted` for a dropped one.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.eof || buf.is_empty() {
            return Ok(0);
        }
        let available = query_available(&self.request).map_err(io_error)?;
        if available == 0 {
            self.eof = true;
            return Ok(0);
        }
        let want = available.min(buf.len());
        let got = read_data(&self.request, &mut buf[..want]).map_err(io_error)?;
        if got == 0 {
            self.eof = true;
        }
        Ok(got)
    }
}

/// Overall time limit of one exchange.
struct Deadline(Option<Instant>);

impl Deadline {
    fn new(timeout_ms: u32) -> Deadline {
        Deadline(
            (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms.into())),
        )
    }

    /// Milliseconds left (`None` = no limit); `Err(Timeout)` once expired.
    fn remaining(&self) -> Result<Option<u32>, NetError> {
        let Some(end) = self.0 else {
            return Ok(None);
        };
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(NetError::Timeout);
        }
        Ok(Some(
            u32::try_from(left.as_millis()).unwrap_or(u32::MAX).max(1),
        ))
    }
}

/// Reads the whole body, enforcing `max` bytes and the deadline.
fn read_body(ex: &Exchange, max: usize, deadline: &Deadline) -> Result<Vec<u8>, NetError> {
    let too_large = || NetError::Other(format!("response body exceeds {max} bytes"));
    let declared = ex
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|n| n > max as u64) {
        return Err(too_large());
    }
    let mut body = Vec::with_capacity(declared.map_or(0, |n| n as usize));
    loop {
        if let Ok(Some(ms)) = deadline.remaining() {
            // Best effort: the next wait takes at most the time that is left.
            let _ = set_option_u32(&ex.request, WINHTTP_OPTION_RECEIVE_TIMEOUT, ms);
        }
        let available = query_available(&ex.request)?;
        if available == 0 {
            return Ok(body);
        }
        // A transfer still going at the deadline is cut off.
        deadline.remaining()?;
        if body.len().saturating_add(available) > max {
            return Err(too_large());
        }
        let start = body.len();
        body.resize(start + available, 0);
        let got = read_data(&ex.request, &mut body[start..])?;
        body.truncate(start + got);
        if got == 0 {
            return Ok(body);
        }
    }
}

/// Bytes ready to read without blocking further; 0 = end of the body.
/// Blocks (up to the receive timeout) until data or the end arrives.
fn query_available(request: &Handle) -> Result<usize, NetError> {
    let mut n = 0u32;
    // SAFETY: valid request handle whose response headers were received; `n` is
    // a valid out pointer.
    unsafe { WinHttpQueryDataAvailable(request.0, &mut n) }
        .map_err(|e| map_error(win32_code(&e)))?;
    Ok(n as usize)
}

/// Reads up to `buf.len()` body bytes.
fn read_data(request: &Handle, buf: &mut [u8]) -> Result<usize, NetError> {
    let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    let mut got = 0u32;
    // SAFETY: `buf` is valid for `len` writable bytes during this synchronous
    // call; `got` is a valid out pointer.
    unsafe { WinHttpReadData(request.0, buf.as_mut_ptr().cast(), len, &mut got) }
        .map_err(|e| map_error(win32_code(&e)))?;
    Ok((got as usize).min(buf.len()))
}

/// Applies `timeout_ms` (0 = infinite) to name resolution, connect, send,
/// each receive and the wait for the response headers.
fn set_timeouts(request: &Handle, timeout_ms: u32) -> Result<(), NetError> {
    let ms = i32::try_from(timeout_ms).unwrap_or(i32::MAX);
    // SAFETY: valid request handle; plain integer arguments.
    unsafe { WinHttpSetTimeouts(request.0, ms, ms, ms, ms) }
        .map_err(|e| map_error(win32_code(&e)))?;
    if timeout_ms > 0 {
        set_option_u32(request, WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, timeout_ms)
            .map_err(|e| map_error(win32_code(&e)))?;
    }
    Ok(())
}

/// Sets a DWORD option on a handle.
fn set_option_u32(handle: &Handle, option: u32, value: u32) -> windows::core::Result<()> {
    let bytes = value.to_ne_bytes();
    // SAFETY: valid handle; the buffer holds the DWORD these options expect and
    // outlives the call.
    unsafe { WinHttpSetOption(Some(handle.0.cast_const()), option, Some(&bytes)) }
}

/// The `Name: value\r\n` block of the caller's headers (UTF-16, no NUL). CR
/// and LF are stripped; `Host` and `Content-Length` are left to WinHTTP, and
/// `Accept-Encoding` too while WinHTTP decompresses.
fn header_block(headers: &[(String, String)], decompress: bool) -> Vec<u16> {
    let clean = |s: &str| -> String { s.chars().filter(|c| !matches!(c, '\r' | '\n')).collect() };
    let mut block = String::new();
    for (name, value) in headers {
        let name = clean(name.trim());
        let managed = name.eq_ignore_ascii_case("host")
            || name.eq_ignore_ascii_case("content-length")
            || (decompress && name.eq_ignore_ascii_case("accept-encoding"));
        if name.is_empty() || managed {
            continue;
        }
        block.push_str(&name);
        block.push_str(": ");
        block.push_str(&clean(value.trim()));
        block.push_str("\r\n");
    }
    block.encode_utf16().collect()
}

/// Status code of the received response.
fn query_status(request: &Handle) -> Result<u16, NetError> {
    let mut status = 0u32;
    let mut len = std::mem::size_of::<u32>() as u32;
    // SAFETY: with WINHTTP_QUERY_FLAG_NUMBER WinHTTP writes one DWORD into
    // `status`, whose size `len` states; a null name and index are allowed.
    unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast()),
            &mut len,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| map_error(win32_code(&e)))?;
    u16::try_from(status).map_err(|_| NetError::Parse(format!("invalid status code {status}")))
}

/// Response headers (status line skipped) in arrival order.
fn query_headers(request: &Handle) -> Vec<(String, String)> {
    let raw = query_wide(|buf, len| {
        // SAFETY: valid request handle; `buf`/`len` describe a writable buffer of
        // `*len` bytes (or none while asking for the size).
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_RAW_HEADERS_CRLF,
                PCWSTR::null(),
                buf,
                len,
                std::ptr::null_mut(),
            )
        }
    });
    raw.map(|raw| parse_raw_headers(&raw)).unwrap_or_default()
}

/// URL of the final response (after redirects).
fn query_url(request: &Handle) -> Option<String> {
    query_wide(|buf, len| {
        // SAFETY: valid request handle; `buf`/`len` describe a writable buffer of
        // `*len` bytes (or none while asking for the size).
        unsafe { WinHttpQueryOption(request.0, WINHTTP_OPTION_URL, buf, len) }
    })
    .filter(|u| !u.is_empty())
}

/// Calls a WinHTTP "copy a string into the caller's buffer" function twice:
/// first for the size in bytes, then into a buffer of that size.
fn query_wide(
    query: impl Fn(Option<*mut c_void>, &mut u32) -> windows::core::Result<()>,
) -> Option<String> {
    let mut len = 0u32;
    match query(None, &mut len) {
        Ok(()) => return Some(String::new()),
        Err(e) if win32_code(&e) == ERROR_INSUFFICIENT_BUFFER.0 => {}
        Err(_) => return None,
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
    let mut bytes = u32::try_from(buf.len() * 2).ok()?;
    query(Some(buf.as_mut_ptr().cast()), &mut bytes).ok()?;
    let used = (bytes as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..used]))
}

/// Splits `WINHTTP_QUERY_RAW_HEADERS_CRLF` text into `(name, value)` pairs.
fn parse_raw_headers(raw: &str) -> Vec<(String, String)> {
    raw.split("\r\n")
        .skip(1)
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            let name = name.trim();
            (!name.is_empty()).then(|| (name.to_string(), header_text(value.trim())))
        })
        .collect()
}

/// WinHTTP widens header bytes one by one (Latin-1); values that are valid
/// UTF-8 (e.g. `icy-name`) are decoded as such, anything else stays Latin-1.
fn header_text(value: &str) -> String {
    if value.is_ascii() || value.chars().any(|c| u32::from(c) > 0xFF) {
        return value.to_string();
    }
    let bytes: Vec<u8> = value.chars().map(|c| u32::from(c) as u8).collect();
    String::from_utf8(bytes).unwrap_or_else(|_| value.to_string())
}

/// The Win32 error code inside a `windows` error (`HRESULT_FROM_WIN32`).
fn win32_code(e: &windows::core::Error) -> u32 {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        hr & 0xFFFF
    } else {
        hr
    }
}

/// [`NetError`] for the calling thread's last error.
fn last_error() -> NetError {
    // SAFETY: reads the calling thread's last-error value; no preconditions.
    map_error(unsafe { GetLastError() }.0)
}

/// Maps a WinHTTP / Win32 error code onto [`NetError`].
fn map_error(code: u32) -> NetError {
    match code {
        ERROR_WINHTTP_TIMEOUT => NetError::Timeout,
        ERROR_WINHTTP_NAME_NOT_RESOLVED => NetError::Connect("host name not resolved".into()),
        ERROR_WINHTTP_CANNOT_CONNECT => NetError::Connect("cannot connect to the server".into()),
        ERROR_WINHTTP_CONNECTION_ERROR => NetError::Connect("connection reset".into()),
        ERROR_WINHTTP_SECURE_FAILURE
        | ERROR_WINHTTP_SECURE_CHANNEL_ERROR
        | ERROR_WINHTTP_SECURE_CERT_CN_INVALID
        | ERROR_WINHTTP_SECURE_CERT_DATE_INVALID
        | ERROR_WINHTTP_SECURE_CERT_REVOKED
        | ERROR_WINHTTP_SECURE_CERT_REV_FAILED
        | ERROR_WINHTTP_SECURE_CERT_WRONG_USAGE
        | ERROR_WINHTTP_SECURE_INVALID_CA
        | ERROR_WINHTTP_SECURE_INVALID_CERT
        | ERROR_WINHTTP_SECURE_FAILURE_PROXY
        | ERROR_WINHTTP_CLIENT_AUTH_CERT_NEEDED => {
            NetError::Connect(format!("TLS failure (WinHTTP error {code})"))
        }
        ERROR_WINHTTP_INVALID_SERVER_RESPONSE
        | ERROR_WINHTTP_HEADER_SIZE_OVERFLOW
        | ERROR_WINHTTP_HEADER_COUNT_EXCEEDED
        | ERROR_WINHTTP_CHUNKED_ENCODING_HEADER_SIZE_OVERFLOW
        | ERROR_WINHTTP_RESPONSE_DRAIN_OVERFLOW => {
            NetError::Parse("invalid server response".into())
        }
        ERROR_WINHTTP_REDIRECT_FAILED => NetError::Other("redirect failed".into()),
        ERROR_WINHTTP_INVALID_URL | ERROR_WINHTTP_UNRECOGNIZED_SCHEME => {
            NetError::Other("invalid URL".into())
        }
        ERROR_WINHTTP_OPERATION_CANCELLED => NetError::Other("request cancelled".into()),
        _ => NetError::Other(format!("WinHTTP error {code}")),
    }
}

/// [`io::Error`] carrying a [`NetError`] for [`HttpStream`]'s `Read`.
fn io_error(e: NetError) -> io::Error {
    let kind = match &e {
        NetError::Timeout => io::ErrorKind::TimedOut,
        NetError::Connect(_) => io::ErrorKind::ConnectionAborted,
        NetError::Parse(_) => io::ErrorKind::InvalidData,
        NetError::Status(_) | NetError::Other(_) => io::ErrorKind::Other,
    };
    io::Error::new(kind, e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_headers_are_split_and_status_line_skipped() {
        let raw = "HTTP/1.1 200 OK: fine\r\nContent-Type: text/plain\r\nX-Empty:\r\n\
                   Set-Cookie: a=1\r\nset-cookie: b=2\r\nbroken line\r\n\r\n";
        assert_eq!(
            parse_raw_headers(raw),
            vec![
                ("Content-Type".to_string(), "text/plain".to_string()),
                ("X-Empty".to_string(), String::new()),
                ("Set-Cookie".to_string(), "a=1".to_string()),
                ("set-cookie".to_string(), "b=2".to_string()),
            ]
        );
    }

    #[test]
    fn header_text_recovers_utf8() {
        assert_eq!(header_text("plain"), "plain");
        // "Café" sent as UTF-8 and widened byte by byte.
        assert_eq!(header_text("Caf\u{C3}\u{A9}"), "Café");
        // Real Latin-1 stays as it is.
        assert_eq!(header_text("Caf\u{E9}"), "Café");
        assert_eq!(header_text("Ş"), "Ş");
    }

    #[test]
    fn header_block_strips_managed_headers_and_newlines() {
        let headers = vec![
            ("User-Agent".to_string(), "Lorem/1".to_string()),
            ("Host".to_string(), "evil".to_string()),
            ("content-length".to_string(), "9".to_string()),
            ("Accept-Encoding".to_string(), "br".to_string()),
            ("X-A".to_string(), "1\r\nX-B: 2".to_string()),
            (" ".to_string(), "x".to_string()),
        ];
        let text = |decompress| String::from_utf16_lossy(&header_block(&headers, decompress));
        assert_eq!(text(true), "User-Agent: Lorem/1\r\nX-A: 1X-B: 2\r\n");
        assert_eq!(
            text(false),
            "User-Agent: Lorem/1\r\nAccept-Encoding: br\r\nX-A: 1X-B: 2\r\n"
        );
        assert!(header_block(&[], true).is_empty());
    }

    #[test]
    fn error_codes_map_to_net_errors() {
        assert_eq!(map_error(ERROR_WINHTTP_TIMEOUT), NetError::Timeout);
        for code in [
            ERROR_WINHTTP_NAME_NOT_RESOLVED,
            ERROR_WINHTTP_CANNOT_CONNECT,
            ERROR_WINHTTP_CONNECTION_ERROR,
            ERROR_WINHTTP_SECURE_FAILURE,
            ERROR_WINHTTP_SECURE_INVALID_CA,
        ] {
            assert!(matches!(map_error(code), NetError::Connect(_)), "{code}");
            assert!(map_error(code).is_transient());
        }
        assert!(matches!(
            map_error(ERROR_WINHTTP_INVALID_SERVER_RESPONSE),
            NetError::Parse(_)
        ));
        assert!(matches!(
            map_error(ERROR_WINHTTP_INVALID_URL),
            NetError::Other(_)
        ));
        assert_eq!(map_error(1), NetError::Other("WinHTTP error 1".into()));
        let e = windows::core::Error::from_hresult(windows::core::HRESULT(0x8007_2EE2u32 as i32));
        assert_eq!(win32_code(&e), ERROR_WINHTTP_TIMEOUT);
    }

    #[test]
    fn deadline_expires() {
        assert_eq!(Deadline::new(0).remaining(), Ok(None));
        let d = Deadline::new(60_000);
        assert!(matches!(d.remaining(), Ok(Some(ms)) if ms > 50_000 && ms <= 60_000));
        let past = Deadline(Some(Instant::now() - Duration::from_millis(1)));
        assert_eq!(past.remaining(), Err(NetError::Timeout));
    }

    #[test]
    fn io_errors_carry_the_net_error() {
        let e = io_error(NetError::Timeout);
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            e.get_ref().and_then(|e| e.downcast_ref::<NetError>()),
            Some(&NetError::Timeout)
        );
        assert_eq!(
            io_error(NetError::Connect(String::new())).kind(),
            io::ErrorKind::ConnectionAborted
        );
    }
}
