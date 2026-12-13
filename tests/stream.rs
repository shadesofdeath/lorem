//! Internet radio playback through the engine (README §14.1) with a mock opener: no
//! network and no sound (lossless capture output).

use lorem::audio::decoder::stream::{StreamConn, StreamOpener};
use lorem::audio::decoder::{self, Spec};
use lorem::audio::engine::{Backend, Engine, Event, Source};
use lorem::audio::fixtures::{
    quantize, sweep, write_flac, write_opus, write_wav, OpusFixture, Pcm, MP3_FRAME_SAMPLES,
};
use lorem::audio::fixtures_mf::{test_signal, write_encoded, Encoded};
use lorem::audio::output::{OutFormat, OutputKind};
use lorem::net::http::{NetError, Request};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// ---- mock server ------------------------------------------------------------------

/// One canned response.
#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// The connection drops (read error) after the body instead of ending.
    drop_at_end: bool,
    /// Reading blocks at this offset until the test opens the gate.
    stall_at: Option<usize>,
}

impl Reply {
    /// A complete response with a `Content-Length`.
    fn file(content_type: &str, body: Vec<u8>) -> Reply {
        Reply {
            status: 200,
            headers: vec![
                ("Content-Type".into(), content_type.into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body,
            drop_at_end: false,
            stall_at: None,
        }
    }

    /// A live stream (no length) whose connection drops after `body`.
    fn live(content_type: &str, body: Vec<u8>) -> Reply {
        Reply {
            status: 200,
            headers: vec![("Content-Type".into(), content_type.into())],
            body,
            drop_at_end: true,
            stall_at: None,
        }
    }

    fn status(status: u16) -> Reply {
        Reply {
            status,
            ..Reply::file("text/html", b"<html>error</html>".to_vec())
        }
    }

    fn header(mut self, k: &str, v: &str) -> Reply {
        self.headers.push((k.into(), v.into()));
        self
    }
}

#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cond: Condvar,
}

struct MockConn {
    url: String,
    reply: Reply,
    pos: usize,
    gate: Arc<Gate>,
}

impl Read for MockConn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.reply.stall_at == Some(self.pos) {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut open = self.gate.open.lock().expect("gate");
            while !*open && Instant::now() < deadline {
                open = self
                    .gate
                    .cond
                    .wait_timeout(open, Duration::from_millis(50))
                    .expect("gate")
                    .0;
            }
            self.reply.stall_at = None;
        }
        let end = self
            .reply
            .stall_at
            .unwrap_or(usize::MAX)
            .min(self.reply.body.len());
        if self.pos >= end {
            return if self.reply.drop_at_end {
                Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "connection reset",
                ))
            } else {
                Ok(0)
            };
        }
        let n = buf.len().min(end - self.pos).min(8192);
        buf[..n].copy_from_slice(&self.reply.body[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl StreamConn for MockConn {
    fn status(&self) -> u16 {
        self.reply.status
    }

    fn headers(&self) -> &[(String, String)] {
        &self.reply.headers
    }

    fn url(&self) -> &str {
        &self.url
    }
}

/// Serves canned replies per URL (in order); unknown URLs fail to connect.
#[derive(Default)]
struct MockOpener {
    replies: Mutex<HashMap<String, VecDeque<Result<Reply, NetError>>>>,
    requests: Mutex<Vec<Request>>,
    /// Reconnect attempts asked for.
    attempts: Mutex<Vec<u32>>,
    gate: Arc<Gate>,
}

impl MockOpener {
    fn on(&self, url: &str, reply: Result<Reply, NetError>) {
        self.replies
            .lock()
            .expect("replies")
            .entry(url.into())
            .or_default()
            .push_back(reply);
    }

    fn urls(&self) -> Vec<String> {
        let requests = self.requests.lock().expect("requests");
        requests.iter().map(|r| r.url.clone()).collect()
    }

    fn release(&self) {
        *self.gate.open.lock().expect("gate") = true;
        self.gate.cond.notify_all();
    }
}

impl StreamOpener for MockOpener {
    fn open(&self, req: &Request) -> Result<Box<dyn StreamConn>, NetError> {
        self.requests.lock().expect("requests").push(req.clone());
        let next = self
            .replies
            .lock()
            .expect("replies")
            .get_mut(&req.url)
            .and_then(VecDeque::pop_front);
        match next {
            Some(Ok(reply)) => Ok(Box::new(MockConn {
                url: req.url.clone(),
                reply,
                pos: 0,
                gate: Arc::clone(&self.gate),
            })),
            Some(Err(e)) => Err(e),
            None => Err(NetError::Connect("cannot connect to the server".into())),
        }
    }

    fn reconnect_delay(&self, attempt: u32) -> Option<Duration> {
        self.attempts.lock().expect("attempts").push(attempt);
        (attempt <= 3).then_some(Duration::from_millis(20))
    }
}

// ---- helpers ------------------------------------------------------------------------

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-stream-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

fn engine(rate: u32, opener: &Arc<MockOpener>) -> (Engine, Arc<Mutex<Vec<f32>>>) {
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Capture {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_stream_opener(opener.clone());
    (e, sink)
}

/// Polls until `done` matches an event (or panics after 20 s); returns all events.
fn run_until(e: &mut Engine, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        let evs = e.poll();
        let hit = evs.iter().any(&done);
        all.extend(evs);
        if hit {
            return all;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout; events: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn errors(events: &[Event]) -> Vec<(u64, String)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            Event::Error { token, reason } => Some((*token, reason.clone())),
            _ => None,
        })
        .collect()
}

fn opened(events: &[Event], want: u64) -> (Spec, Option<u64>) {
    events
        .iter()
        .find_map(|ev| match ev {
            Event::Opened {
                token,
                spec,
                duration_ms,
            } if *token == want => Some((spec.clone(), *duration_ms)),
            _ => None,
        })
        .expect("opened")
}

/// `(name, title)` of every `Stream` event.
fn stream_events(events: &[Event]) -> Vec<(Option<String>, Option<String>)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            Event::Stream { name, title, .. } => Some((name.clone(), title.clone())),
            _ => None,
        })
        .collect()
}

/// Interleaves ICY metadata blocks every `metaint` audio bytes: `titles` lists the
/// blocks (by index) that carry a `StreamTitle`, the others are empty.
fn with_icy(audio: &[u8], metaint: usize, titles: &[(usize, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, chunk) in audio.chunks(metaint).enumerate() {
        out.extend_from_slice(chunk);
        if chunk.len() < metaint {
            break;
        }
        match titles.iter().find(|(n, _)| *n == i) {
            Some((_, t)) => {
                let mut meta = format!("StreamTitle='{t}';StreamUrl='';").into_bytes();
                let blocks = meta.len().div_ceil(16);
                meta.resize(blocks * 16, 0);
                out.push(blocks as u8);
                out.extend_from_slice(&meta);
            }
            None => out.push(0),
        }
    }
    out
}

/// Silent MPEG-1 Layer III frames (44.1 kHz, 128 kbps, stereo, 417 bytes each).
fn silent_mp3(frames: usize) -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    frame.repeat(frames)
}

fn decode_file(path: &Path) -> Vec<f32> {
    let mut d = decoder::open(path).expect("open file");
    let ch = usize::from(d.spec().channels);
    let mut buf = vec![0.0f32; 4096 * ch];
    let mut out = Vec::new();
    loop {
        let n = d.read(&mut buf).expect("read file");
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n * ch]);
    }
}

fn first_diff(a: &[f32], b: &[f32]) -> Option<usize> {
    a.iter().zip(b).position(|(x, y)| x != y)
}

/// CRC-32 of an Ogg page (polynomial 0x04C11DB7, not reflected).
fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn ogg_pages(b: &[u8]) -> Vec<Vec<u8>> {
    let mut pages = Vec::new();
    let mut i = 0;
    while i + 27 <= b.len() {
        let n = usize::from(b[i + 26]);
        let body: usize = b[i + 27..i + 27 + n].iter().map(|&l| usize::from(l)).sum();
        pages.push(b[i..i + 27 + n + body].to_vec());
        i += 27 + n + body;
    }
    pages
}

/// One link of a chained Ogg Opus stream: the file's pages with an OpusTags header
/// carrying `ARTIST` and `TITLE`.
fn opus_link(file: &[u8], artist: &str, title: &str) -> Vec<u8> {
    let pages = ogg_pages(file);
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&4u32.to_le_bytes());
    tags.extend_from_slice(b"test");
    let comments = [format!("ARTIST={artist}"), format!("TITLE={title}")];
    tags.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in &comments {
        tags.extend_from_slice(&(c.len() as u32).to_le_bytes());
        tags.extend_from_slice(c.as_bytes());
    }
    // Page 1 (sequence 1, granule 0) of the same logical stream.
    let mut page = pages[0][..27].to_vec();
    page[5] = 0;
    page[6..14].fill(0);
    page[18..22].copy_from_slice(&1u32.to_le_bytes());
    page[22..26].fill(0);
    let mut lacing = vec![255u8; tags.len() / 255];
    lacing.push((tags.len() % 255) as u8);
    page[26] = lacing.len() as u8;
    page.extend_from_slice(&lacing);
    page.extend_from_slice(&tags);
    let crc = ogg_crc(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    let mut out = pages[0].clone();
    out.extend_from_slice(&page);
    for p in &pages[2..] {
        out.extend_from_slice(p);
    }
    out
}

// ---- tests ------------------------------------------------------------------------

#[test]
fn flac_stream_drops_icy_metadata_and_is_bit_exact() {
    let dir = temp_dir("flac");
    let rate = 44_100u32;
    let samples: Vec<f32> = sweep(rate, 2, rate as usize * 2, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let path = dir.join("a.flac");
    write_flac(&path, rate, 2, Pcm::I16, &samples).expect("flac");
    let body = with_icy(
        &std::fs::read(&path).expect("read"),
        16_000,
        &[(0, "Artist A - First"), (5, "Artist B - Second")],
    );
    let opener = Arc::new(MockOpener::default());
    let reply = Reply::file("audio/flac", body)
        .header("icy-metaint", "16000")
        .header("icy-name", "Test FM");
    opener.on("http://radio.test/flac", Ok(reply));
    let (mut e, sink) = engine(rate, &opener);
    e.play(1, Source::file("http://radio.test/flac"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    let (spec, duration) = opened(&events, 1);
    assert_eq!(
        (spec.codec.as_str(), spec.lossless, spec.bits, spec.rate),
        ("FLAC", true, 16, rate)
    );
    assert_eq!(duration, None);
    // The request asks for ICY metadata and names the player.
    let requests = opener.requests.lock().expect("requests").clone();
    assert_eq!(requests[0].header_value("Icy-MetaData"), Some("1"));
    assert!(requests[0]
        .header_value("User-Agent")
        .is_some_and(|ua| ua.starts_with("Lorem/")));
    // Titles in order, always with the station name.
    let meta = stream_events(&events);
    assert!(!meta.is_empty(), "{events:?}");
    assert!(meta
        .iter()
        .all(|(name, _)| name.as_deref() == Some("Test FM")));
    let mut titles: Vec<String> = meta.into_iter().filter_map(|(_, t)| t).collect();
    titles.dedup();
    assert_eq!(titles, ["Artist A - First", "Artist B - Second"]);
    // Not a byte of metadata reached the decoder.
    let want = decode_file(&path);
    let got = sink.lock().expect("sink").clone();
    assert_eq!(got.len(), want.len(), "no frame lost or added");
    assert_eq!(
        first_diff(&got, &want),
        None,
        "output differs from the file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mp3_stream_plays_like_the_file() {
    let dir = temp_dir("mp3");
    let rate = 44_100u32;
    let path = dir.join("a.mp3");
    let pcm = test_signal(rate, 2, rate as usize * 2);
    if let Err(e) = write_encoded(&path, Encoded::Mp3, rate, 2, Pcm::I16, &pcm) {
        println!("skipped: {e}");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    // Media Foundation's MP3 starts with an ID3v2 tag (iTunSMPB): skipped by the stream.
    let body = with_icy(
        &std::fs::read(&path).expect("read"),
        8192,
        &[(1, "Someone - Something")],
    );
    let opener = Arc::new(MockOpener::default());
    let reply = Reply::file("audio/mpeg", body)
        .header("icy-metaint", "8192")
        .header("icy-br", "128");
    opener.on("https://radio.test/mp3", Ok(reply));
    let (mut e, sink) = engine(rate, &opener);
    e.play(1, Source::file("https://radio.test/mp3"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    let (spec, _) = opened(&events, 1);
    assert_eq!(
        (
            spec.codec.as_str(),
            spec.bitrate_kbps,
            spec.bits,
            spec.lossless
        ),
        ("MP3", 128, 0, false)
    );
    let titles: Vec<String> = stream_events(&events)
        .into_iter()
        .filter_map(|(_, t)| t)
        .collect();
    assert_eq!(titles, ["Someone - Something"]);
    // The stream keeps encoder delay and padding (no gapless info in a stream): the
    // file's samples are in it, bit exact, after the delay.
    let want = decode_file(&path);
    let got = sink.lock().expect("sink").clone();
    assert!(got.len() > want.len());
    let delay = (0..=(got.len() - want.len()) / 2)
        .find(|k| got[k * 2..k * 2 + 512] == want[..512])
        .expect("file samples inside the stream");
    assert_eq!(first_diff(&got[delay * 2..], &want), None);
    assert!(delay < 3000, "delay {delay}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn opus_stream_plays_like_the_file() {
    let dir = temp_dir("opus");
    let samples = sweep(48_000, 2, 96_000, 0.5);
    let path = dir.join("a.opus");
    write_opus(&path, &samples, &OpusFixture::default()).expect("opus");
    let opener = Arc::new(MockOpener::default());
    let body = std::fs::read(&path).expect("read");
    opener.on(
        "http://radio.test/opus",
        Ok(Reply::file("application/ogg", body)),
    );
    let (mut e, sink) = engine(48_000, &opener);
    e.play(1, Source::file("http://radio.test/opus"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    let (spec, duration) = opened(&events, 1);
    assert_eq!(
        (spec.codec.as_str(), spec.rate, spec.channels),
        ("Opus", 48_000, 2)
    );
    assert!(spec.bitrate_kbps > 0);
    assert_eq!(duration, None);
    // Same packets through the same libopus decoder: the file's samples, then the
    // final packet's padding (a stream has no end trimming).
    let want = decode_file(&path);
    let got = sink.lock().expect("sink").clone();
    assert!(got.len() >= want.len() && got.len() - want.len() < 960 * 2);
    assert_eq!(first_diff(&got[..want.len()], &want), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chained_ogg_links_are_followed_with_their_titles() {
    let dir = temp_dir("chain");
    let (a, b) = (dir.join("a.opus"), dir.join("b.opus"));
    let fixture = OpusFixture::default();
    let pre_a = write_opus(&a, &sweep(48_000, 2, 48_000, 0.5), &fixture).expect("a");
    write_opus(&b, &sweep(48_000, 2, 30_000, 0.3), &fixture).expect("b");
    let mut body = opus_link(&std::fs::read(&a).expect("a"), "Artist A", "One");
    body.extend(opus_link(&std::fs::read(&b).expect("b"), "Artist B", "Two"));
    let opener = Arc::new(MockOpener::default());
    opener.on("http://radio.test/ogg", Ok(Reply::file("audio/ogg", body)));
    let (mut e, sink) = engine(48_000, &opener);
    e.play(1, Source::file("http://radio.test/ogg"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    let meta = stream_events(&events);
    assert_eq!(
        meta,
        [
            (None, Some("Artist A - One".to_string())),
            (None, Some("Artist B - Two".to_string())),
        ]
    );
    // Each link from its first sample (pre-skip dropped), the first one with its
    // final packet's padding.
    let (want_a, want_b) = (decode_file(&a), decode_file(&b));
    let got = sink.lock().expect("sink").clone();
    let link_a = (48_000 + usize::from(pre_a)).div_ceil(960) * 960 - usize::from(pre_a);
    assert_eq!(first_diff(&got[..want_a.len()], &want_a), None);
    let second = &got[link_a * 2..];
    assert!(second.len() >= want_b.len() && second.len() - want_b.len() < 960 * 2);
    assert_eq!(first_diff(&second[..want_b.len()], &want_b), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn playlists_are_resolved() {
    let opener = Arc::new(MockOpener::default());
    // .pls: the first entry is down, the second plays.
    let pls = "[playlist]\nNumberOfEntries=2\nFile1=http://dead.test/stream\n\
               File2=http://radio.test/live.mp3\nTitle2=Live\nVersion=2\n";
    opener.on(
        "http://radio.test/list.pls",
        Ok(Reply::file("audio/x-scpls", pls.as_bytes().to_vec())),
    );
    opener.on(
        "http://radio.test/live.mp3",
        Ok(Reply::file("audio/mpeg", silent_mp3(40))),
    );
    // .m3u with a relative entry, served as text: the extension decides.
    opener.on(
        "http://radio.test/dir/list.m3u",
        Ok(Reply::file(
            "text/plain",
            b"#EXTM3U\n#EXTINF:-1,Test\nstream.mp3\n".to_vec(),
        )),
    );
    opener.on(
        "http://radio.test/dir/stream.mp3",
        Ok(Reply::file("audio/mpeg", silent_mp3(30))),
    );
    // A plain (non-HLS) .m3u8 list: the body decides, not the extension.
    opener.on(
        "http://radio.test/plain.m3u8",
        Ok(Reply::file(
            "application/vnd.apple.mpegurl",
            b"http://radio.test/other.mp3\r\n".to_vec(),
        )),
    );
    opener.on(
        "http://radio.test/other.mp3",
        Ok(Reply::file("audio/mpeg", silent_mp3(20))),
    );
    let (mut e, sink) = engine(44_100, &opener);
    for (token, url, frames) in [
        (1, "http://radio.test/list.pls", 40),
        (2, "http://radio.test/dir/list.m3u", 30),
        (3, "http://radio.test/plain.m3u8", 20),
    ] {
        sink.lock().expect("sink").clear();
        e.play(token, Source::file(url), 0, false);
        let events = run_until(
            &mut e,
            |ev| matches!(ev, Event::Ended { token: t } if *t == token),
        );
        assert_eq!(errors(&events), vec![], "{url}: {events:?}");
        let got = sink.lock().expect("sink").len();
        assert_eq!(got, frames * MP3_FRAME_SAMPLES * 2, "{url}");
    }
    assert_eq!(
        opener.urls(),
        [
            "http://radio.test/list.pls",
            "http://dead.test/stream",
            "http://radio.test/live.mp3",
            "http://radio.test/dir/list.m3u",
            "http://radio.test/dir/stream.mp3",
            "http://radio.test/plain.m3u8",
            "http://radio.test/other.mp3",
        ]
    );
}

#[test]
fn hls_and_http_errors_are_reported() {
    let opener = Arc::new(MockOpener::default());
    let hls = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\nseg1.ts\n";
    opener.on(
        "http://radio.test/live.m3u8",
        Ok(Reply::file(
            "application/vnd.apple.mpegurl",
            hls.as_bytes().to_vec(),
        )),
    );
    opener.on("http://radio.test/missing", Ok(Reply::status(404)));
    let (mut e, _sink) = engine(44_100, &opener);
    e.play(1, Source::file("http://radio.test/live.m3u8"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { token: 1, .. }));
    assert_eq!(
        errors(&events),
        vec![(1, "HLS streams are not supported".to_string())]
    );
    e.play(2, Source::file("http://radio.test/missing"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { token: 2, .. }));
    assert_eq!(errors(&events), vec![(2, "HTTP 404".to_string())]);
    e.play(3, Source::file("http://nowhere.test/"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { token: 3, .. }));
    assert_eq!(
        errors(&events),
        vec![(3, "cannot connect to the server".to_string())]
    );
    // A web page instead of audio.
    opener.on(
        "http://radio.test/page",
        Ok(Reply::file(
            "text/html",
            b"<html><body>Not here</body></html>".to_vec(),
        )),
    );
    e.play(4, Source::file("http://radio.test/page"), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { token: 4, .. }));
    assert_eq!(errors(&events), vec![(4, "unsupported format".to_string())]);
}

#[test]
fn a_connection_without_audio_is_skipped() {
    let opener = Arc::new(MockOpener::default());
    let url = "http://radio.test/junk";
    // The first connection sends no audio before it drops; the next one plays.
    opener.on(url, Ok(Reply::live("audio/mpeg", vec![0x55; 3000])));
    opener.on(url, Ok(Reply::file("audio/mpeg", silent_mp3(30))));
    let (mut e, sink) = engine(44_100, &opener);
    e.play(1, Source::file(url), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    assert_eq!(opener.urls(), [url, url]);
    let got = sink.lock().expect("sink").len();
    assert_eq!(got, 30 * MP3_FRAME_SAMPLES * 2);
}

#[test]
fn a_dropped_connection_is_reopened() {
    let opener = Arc::new(MockOpener::default());
    // The first connection drops in the middle of frame 151 (lost), the second one
    // brings 100 more frames and ends.
    let mut first = silent_mp3(151);
    first.truncate(150 * 417 + 200);
    let url = "http://radio.test/live";
    opener.on(
        url,
        Ok(Reply::live("audio/mpeg", first).header("icy-name", "Live FM")),
    );
    opener.on(
        url,
        Ok(Reply::file("audio/mpeg", silent_mp3(100)).header("icy-name", "Live FM")),
    );
    let (mut e, sink) = engine(44_100, &opener);
    e.play(1, Source::file(url), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    assert_eq!(opener.urls(), [url, url]);
    assert_eq!(*opener.attempts.lock().expect("attempts"), [1]);
    let got = sink.lock().expect("sink").len();
    assert_eq!(got, 250 * MP3_FRAME_SAMPLES * 2);
    let meta = stream_events(&events);
    assert_eq!(meta, [(Some("Live FM".to_string()), None)]);
}

#[test]
fn three_failed_reconnects_end_the_stream() {
    let opener = Arc::new(MockOpener::default());
    let url = "http://radio.test/flaky";
    opener.on(url, Ok(Reply::live("audio/mpeg", silent_mp3(100))));
    opener.on(url, Err(NetError::Timeout));
    opener.on(url, Ok(Reply::status(503)));
    let (mut e, sink) = engine(44_100, &opener);
    e.play(1, Source::file(url), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(errors(&events), vec![], "{events:?}");
    // Three attempts (the third finds no server), then the fourth is not made.
    assert_eq!(opener.urls(), [url, url, url, url]);
    assert_eq!(*opener.attempts.lock().expect("attempts"), [1, 2, 3, 4]);
    let got = sink.lock().expect("sink").len();
    assert_eq!(got, 100 * MP3_FRAME_SAMPLES * 2);
}

#[test]
fn stop_during_a_stalled_stream_returns_at_once() {
    let opener = Arc::new(MockOpener::default());
    let url = "http://radio.test/stalled";
    let mut reply = Reply::live("audio/mpeg", silent_mp3(200)).header("icy-br", "8");
    reply.stall_at = Some(60 * 417);
    opener.on(url, Ok(reply));
    let (mut e, sink) = engine(44_100, &opener);
    e.play(1, Source::file(url), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Opened { token: 1, .. }));
    // Most of the 60 frames played, then the decoder waits for data.
    let start = Instant::now();
    while sink.lock().expect("sink").len() < 40 * MP3_FRAME_SAMPLES * 2 {
        assert!(start.elapsed() < Duration::from_secs(20), "no audio");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(200));
    let t = Instant::now();
    e.stop();
    drop(e);
    let took = t.elapsed();
    println!("stop + shutdown took {took:?}");
    assert!(took < Duration::from_millis(500), "took {took:?}");
    opener.release();
}

#[test]
fn a_new_track_interrupts_a_stream_that_is_opening() {
    let dir = temp_dir("interrupt");
    let wav = dir.join("a.wav");
    let rate = 44_100u32;
    let samples: Vec<f32> = sweep(rate, 2, rate as usize / 2, 0.5)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    write_wav(&wav, rate, 2, Pcm::I16, &samples).expect("wav");
    let opener = Arc::new(MockOpener::default());
    let url = "http://radio.test/silent";
    let mut reply = Reply::live("audio/mpeg", silent_mp3(10));
    reply.stall_at = Some(0);
    opener.on(url, Ok(reply));
    let (mut e, sink) = engine(rate, &opener);
    e.play(1, Source::file(url), 0, false);
    // The decode thread now waits for the first audio bytes.
    std::thread::sleep(Duration::from_millis(200));
    let t = Instant::now();
    e.play(2, Source::file(&wav), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Opened { token: 2, .. }));
    let took = t.elapsed();
    assert!(took < Duration::from_millis(500), "took {took:?}");
    // The abandoned stream reports nothing.
    assert_eq!(errors(&events), vec![]);
    assert!(!events
        .iter()
        .any(|ev| matches!(ev, Event::Opened { token: 1, .. })));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert_eq!(errors(&events), vec![]);
    assert_eq!(sink.lock().expect("sink").len(), samples.len());
    opener.release();
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}
