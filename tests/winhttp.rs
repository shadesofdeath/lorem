//! `sys::winhttp` against canned HTTP/1.1 servers on `127.0.0.1` (README
//! §0.9: no external host is ever contacted).

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use lorem::net::http::{Http, NetError, Request};
use lorem::sys::winhttp::{WinHttp, WinHttpConfig, MAX_BODY};

/// One request as the server saw it.
#[derive(Debug, Clone)]
struct Seen {
    head: String,
    body: Vec<u8>,
}

impl Seen {
    fn request_line(&self) -> &str {
        self.head.lines().next().unwrap_or("")
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }

    fn header_count(&self, name: &str) -> usize {
        self.head
            .lines()
            .skip(1)
            .filter(|line| {
                line.split_once(':')
                    .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            })
            .count()
    }
}

/// Answers one connection; the request has already been read.
type Handler = Box<dyn FnOnce(&mut TcpStream) -> io::Result<()> + Send>;

/// A loopback server answering one connection per handler, in order.
struct Server {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    fn start(handlers: Vec<Handler>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let thread = thread::spawn(move || {
            for handler in handlers {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let Ok(request) = read_request(&mut stream) else {
                    continue;
                };
                log.lock().expect("log").push(request);
                let _ = handler(&mut stream);
                let _ = stream.flush();
                let _ = stream.shutdown(Shutdown::Write);
            }
        });
        Server {
            addr,
            seen,
            thread: Some(thread),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("log").clone()
    }

    /// Waits for the server thread (all handlers done).
    fn join(mut self) {
        if let Some(t) = self.thread.take() {
            t.join().expect("server thread");
        }
    }
}

fn read_request(stream: &mut TcpStream) -> io::Result<Seen> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        data.extend_from_slice(&buf[..n]);
    };
    let head = String::from_utf8_lossy(&data[..head_end]).into_owned();
    let mut seen = Seen {
        head,
        body: data[head_end + 4..].to_vec(),
    };
    let length: usize = seen
        .header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while seen.body.len() < length {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        seen.body.extend_from_slice(&buf[..n]);
    }
    Ok(seen)
}

/// A complete response with `Content-Length` and `Connection: close`.
fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Handler {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    raw(bytes)
}

/// Writes `bytes` as they are.
fn raw(bytes: Vec<u8>) -> Handler {
    Box::new(move |s: &mut TcpStream| s.write_all(&bytes))
}

/// Holds the connection without answering until `release` fires or is dropped.
fn stall(release: Receiver<()>) -> Handler {
    Box::new(move |_s: &mut TcpStream| {
        let _ = release.recv_timeout(Duration::from_secs(10));
        Ok(())
    })
}

fn client() -> WinHttp {
    WinHttp::new().expect("WinHTTP session")
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// gzip member with one stored (uncompressed) deflate block.
fn gzip_stored(data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len()).expect("small payload");
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 1];
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

#[test]
fn get_returns_status_headers_and_body_of_any_status() {
    let server = Server::start(vec![
        reply(
            "404 Not Found",
            &[
                ("Content-Type", "text/plain"),
                ("X-Test", "a"),
                ("x-test", "b"),
            ],
            b"missing",
        ),
        reply("200 OK", &[], b"second"),
    ]);
    let http = client();
    let resp = http
        .send(&Request::get(server.url("/path/x?q=1&r=a%20b")).header("User-Agent", "Custom/2"))
        .expect("response");
    assert_eq!(resp.status, 404);
    assert_eq!(resp.body, b"missing");
    assert_eq!(resp.text(), "missing");
    assert_eq!(resp.header("content-type"), Some("text/plain"));
    assert_eq!(resp.header("X-TEST"), Some("a"));
    assert_eq!(
        resp.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("x-test"))
            .count(),
        2
    );

    // Without a User-Agent header the session's `Lorem/<version>` is sent.
    let resp = http
        .send(&Request::get(server.url("/two")))
        .expect("response");
    assert_eq!((resp.status, resp.text().as_str()), (200, "second"));

    let seen = server.seen();
    assert_eq!(seen[0].request_line(), "GET /path/x?q=1&r=a%20b HTTP/1.1");
    assert_eq!(seen[0].header("user-agent"), Some("Custom/2"));
    assert_eq!(seen[0].header_count("user-agent"), 1);
    assert_eq!(
        seen[0].header("host"),
        Some(server.addr.to_string().as_str())
    );
    let default_ua = format!("Lorem/{}", env!("CARGO_PKG_VERSION"));
    assert_eq!(seen[1].header("user-agent"), Some(default_ua.as_str()));
    server.join();
}

#[test]
fn post_sends_body_and_custom_headers() {
    let server = Server::start(vec![reply("201 Created", &[], b"ok")]);
    let http = client();
    let req = Request::post(server.url("/submit"), b"a=1&b=two".to_vec())
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Authorization", "Token abc");
    let resp = http.send(&req).expect("response");
    assert_eq!(resp.status, 201);
    let seen = server.seen();
    assert_eq!(seen[0].request_line(), "POST /submit HTTP/1.1");
    assert_eq!(seen[0].body, b"a=1&b=two");
    assert_eq!(seen[0].header("content-length"), Some("9"));
    assert_eq!(
        seen[0].header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(seen[0].header("authorization"), Some("Token abc"));
    server.join();
}

#[test]
fn redirects_are_followed() {
    let server = Server::start(vec![
        reply("302 Found", &[("Location", "/moved/final?x=1")], b""),
        reply("301 Moved Permanently", &[("Location", "/last")], b""),
        reply("200 OK", &[("X-Where", "last")], b"arrived"),
    ]);
    let http = client();
    let resp = http
        .send(&Request::get(server.url("/start")))
        .expect("response");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "arrived");
    assert_eq!(resp.header("x-where"), Some("last"));
    let lines: Vec<String> = server
        .seen()
        .iter()
        .map(|s| s.request_line().to_string())
        .collect();
    assert_eq!(
        lines,
        [
            "GET /start HTTP/1.1",
            "GET /moved/final?x=1 HTTP/1.1",
            "GET /last HTTP/1.1"
        ]
    );
    server.join();
}

#[test]
fn chunked_body_is_reassembled() {
    let response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
                     5\r\nHello\r\n1\r\n,\r\n7\r\n chunks\r\n0\r\n\r\n"
        .to_vec();
    let server = Server::start(vec![raw(response)]);
    let resp = client()
        .send(&Request::get(server.url("/chunked")))
        .expect("response");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.text(), "Hello, chunks");
    server.join();
}

#[test]
fn body_until_close_without_length() {
    let server = Server::start(vec![raw(
        b"HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\nuntil the end".to_vec(),
    )]);
    let resp = client()
        .send(&Request::get(server.url("/old")))
        .expect("response");
    assert_eq!(resp.text(), "until the end");
    server.join();
}

#[test]
fn gzip_is_requested_and_decoded() {
    let payload = br#"{"releases":[{"id":"x"}]}"#;
    let server = Server::start(vec![reply(
        "200 OK",
        &[
            ("Content-Encoding", "gzip"),
            ("Content-Type", "application/json"),
        ],
        &gzip_stored(payload),
    )]);
    let resp = client()
        .send(&Request::get(server.url("/json")).header("Accept-Encoding", "br"))
        .expect("response");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, payload);
    let seen = server.seen();
    let accept = seen[0].header("accept-encoding").unwrap_or("");
    assert!(accept.contains("gzip"), "{accept}");
    assert!(!accept.contains("br"), "{accept}");
    server.join();
}

/// Upper bound for detecting a silent server: WinHTTP's timer works in 4 s
/// steps, so a 300 ms timeout fires after about 4 s.
const SILENT_LIMIT: Duration = Duration::from_secs(7);

#[test]
fn slow_server_times_out() {
    let (release, wait) = mpsc::channel();
    let server = Server::start(vec![stall(wait)]);
    let http = client();
    let start = Instant::now();
    let err = http
        .send(&Request::get(server.url("/slow")).timeout(300))
        .expect_err("must time out");
    let elapsed = start.elapsed();
    assert_eq!(err, NetError::Timeout);
    assert!(err.is_transient());
    assert!(elapsed >= Duration::from_millis(250), "{elapsed:?}");
    assert!(elapsed < SILENT_LIMIT, "{elapsed:?}");
    drop(release);
    server.join();
}

#[test]
fn trickling_body_hits_the_overall_deadline() {
    let (release, wait) = mpsc::channel::<()>();
    let handler: Handler = Box::new(move |s: &mut TcpStream| {
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n")?;
        // One byte every 100 ms: every single read is fast, the whole is not.
        for _ in 0..1000 {
            s.write_all(b"x")?;
            s.flush()?;
            if !matches!(
                wait.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ) {
                break;
            }
        }
        Ok(())
    });
    let server = Server::start(vec![handler]);
    let start = Instant::now();
    let err = client()
        .send(&Request::get(server.url("/trickle")).timeout(600))
        .expect_err("must time out");
    assert_eq!(err, NetError::Timeout);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    drop(release);
    server.join();
}

#[test]
fn body_larger_than_the_cap_fails() {
    let big = vec![b'z'; 4096];
    let chunked = {
        let mut r =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        for _ in 0..4 {
            r.extend_from_slice(b"400\r\n");
            r.extend_from_slice(&[b'y'; 1024]);
            r.extend_from_slice(b"\r\n");
        }
        r.extend_from_slice(b"0\r\n\r\n");
        r
    };
    let server = Server::start(vec![
        reply("200 OK", &[], &big),
        raw(chunked),
        reply("200 OK", &[], &big[..1024]),
    ]);
    let http = WinHttp::with_config(WinHttpConfig {
        max_body: 1024,
        ..WinHttpConfig::default()
    })
    .expect("session");
    assert_eq!(http.max_body(), 1024);
    assert_eq!(client().max_body(), MAX_BODY);
    // Declared too large (Content-Length) and discovered while reading (chunked).
    for path in ["/declared", "/chunked"] {
        let err = http
            .send(&Request::get(server.url(path)))
            .expect_err("too large");
        assert!(
            matches!(&err, NetError::Other(m) if m.contains("1024")),
            "{path}: {err:?}"
        );
    }
    // Exactly at the cap is fine.
    let resp = http
        .send(&Request::get(server.url("/fits")))
        .expect("response");
    assert_eq!(resp.body.len(), 1024);
    server.join();
}

#[test]
fn refused_connection_is_a_connect_error() {
    let port = {
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        l.local_addr().expect("addr").port()
    };
    let err = client()
        .send(&Request::get(format!("http://127.0.0.1:{port}/")).timeout(5_000))
        .expect_err("nothing listens");
    assert!(matches!(err, NetError::Connect(_)), "{err:?}");
    assert!(err.is_transient());
}

#[test]
fn invalid_urls_are_rejected_without_network() {
    let http = client();
    for url in [
        "ftp://127.0.0.1/x",
        "not a url",
        "http://[::1]/",
        "http:///x",
    ] {
        let err = http.send(&Request::get(url)).expect_err(url);
        assert!(matches!(err, NetError::Other(_)), "{url}: {err:?}");
    }
}

#[test]
fn tls_against_a_plain_server_fails_to_connect() {
    // Answers whatever arrives (a TLS ClientHello) with plain HTTP, for every
    // connection attempt, until the client has given up.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    listener.set_nonblocking(true).expect("nonblocking");
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = Arc::clone(&done);
    let server = thread::spawn(move || {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf);
                    let _ = s.write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n");
                    let _ = s.shutdown(Shutdown::Both);
                }
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    let url = format!("https://{addr}/secure");
    let err = client()
        .send(&Request::get(url).timeout(5_000))
        .expect_err("not TLS");
    assert!(matches!(err, NetError::Connect(_)), "{err:?}");
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    server.join().expect("server");
}

#[test]
fn utf8_header_values_survive() {
    let mut response = b"HTTP/1.1 200 OK\r\nicy-name: Caf\xC3\xA9 Radyo \xC4\xB0stanbul\r\n\
                         X-Latin: Caf\xE9\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        .to_vec();
    response.shrink_to_fit();
    let server = Server::start(vec![raw(response)]);
    let resp = client()
        .send(&Request::get(server.url("/h")))
        .expect("response");
    assert_eq!(resp.header("icy-name"), Some("Café Radyo İstanbul"));
    assert_eq!(resp.header("x-latin"), Some("Café"));
    server.join();
}

#[test]
fn one_session_serves_many_threads() {
    let handlers: Vec<Handler> = (0..12).map(|_| reply("200 OK", &[], b"shared")).collect();
    let server = Server::start(handlers);
    let http: Arc<dyn Http> = Arc::new(client());
    let url = server.url("/shared");
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let http = Arc::clone(&http);
            let url = url.clone();
            thread::spawn(move || {
                for _ in 0..3 {
                    let resp = http.send(&Request::get(url.as_str())).expect("response");
                    assert_eq!(resp.text(), "shared");
                }
            })
        })
        .collect();
    for w in workers {
        w.join().expect("worker");
    }
    assert_eq!(server.seen().len(), 12);
    server.join();
}

#[test]
fn stream_reads_incrementally_until_eof() {
    let (next, wait) = mpsc::channel::<()>();
    let handler: Handler = Box::new(move |s: &mut TcpStream| {
        s.write_all(
            b"HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\nicy-metaint: 16000\r\n\r\nfirst-part",
        )?;
        s.flush()?;
        // The rest only once the client has read the first part.
        let _ = wait.recv_timeout(Duration::from_secs(10));
        s.write_all(b"|second-part")?;
        Ok(())
    });
    let server = Server::start(vec![
        reply("302 Found", &[("Location", "/live")], b""),
        handler,
    ]);
    let http = client();
    let mut stream = http
        .open_stream(&Request::get(server.url("/radio")).header("Icy-MetaData", "1"))
        .expect("stream");
    assert_eq!(stream.status(), 200);
    assert_eq!(stream.header("CONTENT-TYPE"), Some("audio/mpeg"));
    assert_eq!(stream.header("icy-metaint"), Some("16000"));
    assert_eq!(stream.header("missing"), None);
    assert!(stream.headers().len() >= 2);
    assert_eq!(stream.url(), server.url("/live"));

    let mut buf = [0u8; 64 * 1024];
    let mut first = Vec::new();
    while first.len() < b"first-part".len() {
        let n = stream.read(&mut buf).expect("read");
        assert!(n > 0, "unexpected end");
        first.extend_from_slice(&buf[..n]);
    }
    // Returned without waiting for a full buffer.
    assert_eq!(first, b"first-part");
    next.send(()).expect("server waits");
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).expect("rest");
    assert_eq!(rest, b"|second-part");
    assert_eq!(stream.read(&mut buf).expect("eof"), 0);
    assert_eq!(stream.read(&mut buf).expect("eof again"), 0);
    let seen = server.seen();
    assert_eq!(seen[1].request_line(), "GET /live HTTP/1.1");
    assert_eq!(seen[1].header("icy-metadata"), Some("1"));
    drop(stream);
    server.join();
}

#[test]
fn stalled_stream_read_times_out() {
    let (release, wait) = mpsc::channel::<()>();
    let handler: Handler = Box::new(move |s: &mut TcpStream| {
        s.write_all(b"HTTP/1.0 200 OK\r\nContent-Type: audio/aac\r\n\r\nabc")?;
        s.flush()?;
        let _ = wait.recv_timeout(Duration::from_secs(10));
        Ok(())
    });
    let server = Server::start(vec![handler]);
    let mut stream = client()
        .open_stream(&Request::get(server.url("/stall")).timeout(300))
        .expect("stream");
    let mut buf = [0u8; 16];
    let n = stream.read(&mut buf).expect("first bytes");
    assert_eq!(&buf[..n], b"abc");
    let start = Instant::now();
    let err = stream.read(&mut buf).expect_err("stalled");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert_eq!(
        err.get_ref().and_then(|e| e.downcast_ref::<NetError>()),
        Some(&NetError::Timeout)
    );
    assert!(start.elapsed() < SILENT_LIMIT, "{:?}", start.elapsed());
    drop(stream);
    drop(release);
    server.join();
}

/// Shoutcast v1 servers answer `ICY 200 OK` instead of an HTTP status line;
/// WinHTTP refuses that (§14.1 radio needs another path for such servers).
#[test]
fn icy_status_line_is_rejected_by_winhttp() {
    let server = Server::start(vec![raw(
        b"ICY 200 OK\r\nicy-name: Test\r\nicy-metaint: 8192\r\n\r\nAUDIO".to_vec(),
    )]);
    let err = client()
        .open_stream(&Request::get(server.url("/icy")).timeout(5_000))
        .expect_err("not HTTP");
    assert!(matches!(err, NetError::Parse(_)), "{err:?}");
    server.join();
}

#[test]
fn stream_open_failures_are_net_errors() {
    let (release, wait) = mpsc::channel();
    let server = Server::start(vec![
        stall(wait),
        reply("503 Service Unavailable", &[("Retry-After", "5")], b"busy"),
    ]);
    let http = client();
    let err = http
        .open_stream(&Request::get(server.url("/never")).timeout(300))
        .expect_err("no headers");
    assert_eq!(err, NetError::Timeout);
    drop(release);
    // Error statuses still open (the caller inspects them).
    let mut stream = http
        .open_stream(&Request::get(server.url("/busy")))
        .expect("stream");
    assert_eq!(stream.status(), 503);
    assert_eq!(stream.header("retry-after"), Some("5"));
    let mut body = String::new();
    stream.read_to_string(&mut body).expect("body");
    assert_eq!(body, "busy");
    server.join();
}
