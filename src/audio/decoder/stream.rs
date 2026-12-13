//! Internet radio streams (README §14.1): an `http(s)://` URL played as a [`Decoder`].
//!
//! * The request carries `User-Agent: Lorem/<version>` and `Icy-MetaData: 1`; a
//!   status outside 2xx fails with `HTTP <status>`. `.pls` / `.m3u` / `.m3u8`
//!   playlists (by content type, extension or body) are resolved and their entries
//!   tried in order (one nested playlist level); an HLS playlist fails with
//!   "HLS streams are not supported".
//! * A network thread reads the body into a bounded buffer (1 MiB), removes the ICY
//!   metadata blocks (`icy-metaint`) and queues every `StreamTitle` change at its place
//!   in the audio. Opening waits for about a second of audio (by `icy-br`, else
//!   64 KiB; at most 3 s once some audio is there); a starved buffer refills the same
//!   way before playback goes on.
//! * The format comes from the bytes (Ogg, FLAC and chains of MPEG audio or ADTS
//!   frames; the content type or extension only orders the frame checks): MP3, AAC
//!   (ADTS; HE-AAC plays its AAC-LC core), Ogg Vorbis and FLAC (native or Ogg) through
//!   Symphonia, Ogg Opus through libopus. Chained Ogg links (one per song) are
//!   followed and their comments give the title when there is no ICY metadata.
//! * A dropped connection is reopened up to 3 times after 2, 4 and 8 s
//!   ([`StreamOpener::reconnect_delay`]; a reconnection that brought a prebuffer's
//!   worth of audio ends the drop), then the stream ends. The format reader restarts on
//!   the new connection; a different format ends the stream with an error. A
//!   connection that ends before its audio could be read is skipped, a reader that
//!   stops before its connection's end restarts on the rest of it. A response whose
//!   `Content-Length` arrived completely is not reopened.
//! * Every wait (connection, prebuffer, starved buffer, reconnect) gives up within
//!   50 ms once the cancel check says so (the engine has a newer command) with
//!   [`DecodeError::interrupted`].
//! * No length, no seeking; the position is the audio played.

use super::opus::OpusStream;
use super::{interrupt_error, is_interrupt, sym, DecodeError, Decoder, Spec, StreamMeta};
use crate::net::http::{NetError, Request};
use crate::radio::icy::{self, IcyDemux};
use crate::sys::winhttp::{HttpStream, WinHttp};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{self, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::{MediaSource, MediaSourceStream, ReadOnlySource};
use symphonia::core::meta::StandardTagKey;
use symphonia::default::formats::{AdtsReader, FlacReader, MpaReader, OggReader};

/// Queued audio bytes at which the network thread stops reading.
const BUFFER_CAP: usize = 1 << 20;
/// Prebuffer when the server does not state a bitrate.
const PREBUFFER_DEFAULT: usize = 64 * 1024;
/// Longest prebuffer / refill wait once some audio is there.
const PREBUFFER_MAX: Duration = Duration::from_secs(3);
/// How often a waiting reader checks its cancel condition.
const POLL: Duration = Duration::from_millis(50);
/// Bytes handed to a format reader per read (keeps titles close to their audio).
const READ_MAX: usize = 4096;
/// Bytes looked at to find the format.
const SNIFF_MAX: usize = 64 * 1024;
/// Largest playlist body read.
const PLAYLIST_MAX: usize = 64 * 1024;
/// Playlist entries may be playlists themselves, one level deep.
const MAX_DEPTH: u32 = 2;
/// ICY metadata is separated in steps of this many bytes: a title lands at most this
/// late in the audio.
const META_STEP: usize = 512;
/// Consecutive unreadable packets after which a stream gives up.
const MAX_ERRORS: u32 = 64;
/// Consecutive frames (headers) that identify MPEG audio or ADTS.
const CHAIN: usize = 3;

/// The caller's "stop waiting" check, polled while a stream waits for data.
pub type Cancel = Arc<dyn Fn() -> bool + Send + Sync>;

/// An open HTTP response whose body is read as it arrives.
pub trait StreamConn: Read + Send {
    fn status(&self) -> u16;
    fn headers(&self) -> &[(String, String)];
    /// URL of the final response (after redirects).
    fn url(&self) -> &str;
}

/// Opens stream connections: WinHTTP ([`WinHttpOpener`]) or a test double.
pub trait StreamOpener: Send + Sync {
    fn open(&self, req: &Request) -> Result<Box<dyn StreamConn>, NetError>;

    /// Wait before reconnect attempt `attempt` (1-based) after a drop; `None` = give
    /// up. README §14.1: 2, 4 and 8 s.
    fn reconnect_delay(&self, attempt: u32) -> Option<Duration> {
        icy::reconnect_delay_s(attempt).map(Duration::from_secs)
    }
}

impl StreamConn for HttpStream {
    fn status(&self) -> u16 {
        HttpStream::status(self)
    }

    fn headers(&self) -> &[(String, String)] {
        HttpStream::headers(self)
    }

    fn url(&self) -> &str {
        HttpStream::url(self)
    }
}

/// The production opener: one WinHTTP session, created on first use.
#[derive(Default)]
pub struct WinHttpOpener {
    http: Mutex<Option<Arc<WinHttp>>>,
}

impl WinHttpOpener {
    pub fn new() -> WinHttpOpener {
        WinHttpOpener::default()
    }

    fn session(&self) -> Result<Arc<WinHttp>, NetError> {
        let mut http = self.http.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = http.as_ref() {
            return Ok(Arc::clone(h));
        }
        let h = Arc::new(WinHttp::new()?);
        *http = Some(Arc::clone(&h));
        Ok(h)
    }
}

impl StreamOpener for WinHttpOpener {
    fn open(&self, req: &Request) -> Result<Box<dyn StreamConn>, NetError> {
        let http = self.session()?;
        Ok(Box::new(http.open_stream(req)?))
    }
}

/// `http://` or `https://` (case-insensitive): played as a stream.
pub fn is_url(s: &str) -> bool {
    let b = s.trim_start().as_bytes();
    let has = |p: &[u8]| b.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p));
    has(b"http://") || has(b"https://")
}

// ---- buffer between the network thread and the decoder ---------------------------

/// What a connection told about itself, queued where its audio starts.
#[derive(Clone, Debug)]
struct ConnInfo {
    /// `icy-name`.
    name: Option<String>,
    /// `icy-br` in kbps.
    bitrate: Option<u32>,
    content_type: Option<String>,
    url: String,
    /// Prebuffer for this connection, in bytes.
    target: usize,
}

enum Item {
    /// A connection's audio starts.
    Start(ConnInfo),
    Data {
        bytes: Vec<u8>,
        /// Bytes already read.
        off: usize,
    },
    /// `StreamTitle` from here on.
    Title(String),
    /// The connection's audio ends.
    End,
    /// The first connection failed: the reason.
    Failed(String),
}

#[derive(Default)]
struct PipeState {
    items: VecDeque<Item>,
    /// Unread audio bytes queued.
    bytes: usize,
    /// `End` / `Failed` items queued.
    ends: usize,
    /// The network thread has finished.
    done: bool,
    /// The decoder is gone: the network thread stops.
    closed: bool,
    /// Prebuffer of the connection being read.
    target: usize,
    /// Newest title read and a counter of title changes.
    title: Option<String>,
    title_seq: u64,
}

struct Ctl {
    state: Mutex<PipeState>,
    cond: Condvar,
    cancel: Mutex<Cancel>,
}

/// The prebuffer / refill wait is over: enough audio, the connection's end, or some
/// audio after waiting long enough.
fn filled(st: &PipeState, since: Instant) -> bool {
    st.ends > 0
        || st.done
        || st.bytes >= st.target
        || (st.bytes > 0 && since.elapsed() >= PREBUFFER_MAX)
}

impl Ctl {
    fn new(cancel: Cancel) -> Ctl {
        Ctl {
            state: Mutex::new(PipeState {
                target: PREBUFFER_DEFAULT,
                ..PipeState::default()
            }),
            cond: Condvar::new(),
            cancel: Mutex::new(cancel),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PipeState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, st: MutexGuard<'a, PipeState>) -> MutexGuard<'a, PipeState> {
        match self.cond.wait_timeout(st, POLL) {
            Ok((st, _)) => st,
            Err(e) => e.into_inner().0,
        }
    }

    fn cancelled(&self) -> bool {
        let cancel = Arc::clone(&self.cancel.lock().unwrap_or_else(PoisonError::into_inner));
        cancel()
    }

    /// Waits until `ready` holds; gives up once the cancel check fires.
    fn wait_until<'a>(
        &'a self,
        mut st: MutexGuard<'a, PipeState>,
        mut ready: impl FnMut(&PipeState) -> bool,
    ) -> Result<MutexGuard<'a, PipeState>, DecodeError> {
        loop {
            if ready(&st) {
                return Ok(st);
            }
            if self.cancelled() {
                return Err(DecodeError::interrupted());
            }
            st = self.wait(st);
        }
    }

    // Network thread side.

    /// Queues `items`, first waiting for room; false once the decoder is gone.
    fn push(&self, items: Vec<Item>) -> bool {
        let mut st = self.lock();
        while st.bytes >= BUFFER_CAP && !st.closed {
            st = self.wait(st);
        }
        if st.closed {
            return false;
        }
        for item in items {
            match &item {
                Item::Data { bytes, .. } => st.bytes += bytes.len(),
                Item::End | Item::Failed(_) => st.ends += 1,
                Item::Start(_) | Item::Title(_) => {}
            }
            st.items.push_back(item);
        }
        self.cond.notify_all();
        true
    }

    /// Sleeps for `d`; false once the decoder is gone.
    fn sleep(&self, d: Duration) -> bool {
        let end = Instant::now() + d;
        let mut st = self.lock();
        loop {
            if st.closed {
                return false;
            }
            let now = Instant::now();
            if now >= end {
                return true;
            }
            st = match self.cond.wait_timeout(st, (end - now).min(POLL)) {
                Ok((st, _)) => st,
                Err(e) => e.into_inner().0,
            };
        }
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    fn finish(&self) {
        self.lock().done = true;
        self.cond.notify_all();
    }

    fn close(&self) {
        self.lock().closed = true;
        self.cond.notify_all();
    }
}

/// The audio bytes of the current connection, for a format reader: `Ok(0)` where the
/// connection's audio ends; a starved buffer refills first (cancellable: the error is
/// [`interrupt_error`]).
struct PipeReader {
    ctl: Arc<Ctl>,
}

impl Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let ctl = &*self.ctl;
        let mut st = ctl.lock();
        loop {
            let s = &mut *st;
            match s.items.front_mut() {
                Some(Item::Data { bytes, off }) => {
                    let n = (bytes.len() - *off).min(buf.len()).min(READ_MAX);
                    buf[..n].copy_from_slice(&bytes[*off..*off + n]);
                    *off += n;
                    if *off >= bytes.len() {
                        s.items.pop_front();
                    }
                    s.bytes -= n;
                    ctl.cond.notify_all();
                    return Ok(n);
                }
                Some(Item::Title(_)) => {
                    if let Some(Item::Title(t)) = s.items.pop_front() {
                        s.title = (!t.is_empty()).then_some(t);
                        s.title_seq += 1;
                    }
                }
                // The decoder moves past the end of this connection's audio.
                Some(_) => return Ok(0),
                None if s.done => return Ok(0),
                None => {
                    let since = Instant::now();
                    st = ctl
                        .wait_until(st, |s| filled(s, since))
                        .map_err(|_| interrupt_error())?;
                }
            }
        }
    }
}

// ---- network thread ---------------------------------------------------------------

fn request(url: &str) -> Request {
    Request::get(url)
        .header("User-Agent", &crate::build_info::user_agent())
        .header(icy::REQUEST_HEADER.0, icy::REQUEST_HEADER.1)
}

/// Short reason for a failed connection.
fn net_reason(e: &NetError) -> String {
    match e {
        NetError::Timeout => "connection timed out".into(),
        NetError::Status(s) => format!("HTTP {s}"),
        NetError::Connect(m) | NetError::Parse(m) | NetError::Other(m) => m.clone(),
    }
}

/// An audio content type (not a playlist one).
fn is_audio_type(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|c| {
        (c.starts_with("audio/") || c == "application/ogg")
            && icy::playlist_kind(Some(c), "").is_none()
    })
}

/// A body starting like a playlist (audio never starts with text).
fn looks_like_playlist(head: &[u8]) -> bool {
    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = head
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(head.len());
    let text = &head[start..];
    let starts = |p: &[u8]| {
        text.get(..p.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(p))
    };
    starts(b"[playlist]")
        || starts(b"#EXTM3U")
        || starts(b"#EXT-X-")
        || starts(b"http://")
        || starts(b"https://")
}

/// Reads until `buf` holds `want` bytes or the body ends.
fn read_body(conn: &mut dyn StreamConn, buf: &mut Vec<u8>, want: usize) -> Result<(), String> {
    let mut chunk = [0u8; 4096];
    while buf.len() < want {
        let room = (want - buf.len()).min(chunk.len());
        match conn.read(&mut chunk[..room]) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err("connection lost".into()),
        }
    }
    Ok(())
}

struct Conn {
    stream: Box<dyn StreamConn>,
    info: ConnInfo,
    metaint: Option<usize>,
    /// Body bytes read while looking for a playlist.
    first: Vec<u8>,
    /// `Content-Length`: a finite body.
    length: Option<u64>,
}

fn prebuffer_bytes(kbps: Option<u32>) -> usize {
    match kbps {
        Some(k) if k > 0 => (k as usize * 1000 / 8).clamp(4 * 1024, BUFFER_CAP / 2),
        _ => PREBUFFER_DEFAULT,
    }
}

/// Opens `url`, resolving playlists (entries in order; `depth` = playlist nesting).
fn connect(opener: &dyn StreamOpener, url: &str, depth: u32, ctl: &Ctl) -> Result<Conn, String> {
    let mut stream = opener.open(&request(url)).map_err(|e| net_reason(&e))?;
    let status = stream.status();
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let icy = icy::parse_headers(stream.headers());
    let final_url = match stream.url() {
        "" => url.to_string(),
        u => u.to_string(),
    };
    let length = stream
        .headers()
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<u64>().ok());
    let mut first = Vec::new();
    if icy.metaint.is_none() {
        let ct = icy.content_type.as_deref();
        read_body(&mut *stream, &mut first, 16)?;
        if looks_like_playlist(&first) || (!is_audio_type(ct) && icy::is_playlist(ct, &final_url)) {
            if depth >= MAX_DEPTH {
                return Err("playlist contains no stream URL".into());
            }
            read_body(&mut *stream, &mut first, PLAYLIST_MAX)?;
            if first.len() >= PLAYLIST_MAX {
                // Cut off: drop the partial last line.
                let end = first.iter().rposition(|&b| b == b'\n').unwrap_or(0);
                first.truncate(end);
            }
            drop(stream);
            let text = String::from_utf8_lossy(&first);
            let entries =
                icy::resolve_playlist(ct, &final_url, &text).map_err(|e| e.to_string())?;
            let mut failure = None;
            for entry in entries {
                if ctl.is_closed() {
                    break;
                }
                match connect(opener, &entry, depth + 1, ctl) {
                    Ok(c) => return Ok(c),
                    Err(e) => {
                        failure.get_or_insert(e);
                    }
                }
            }
            return Err(failure.unwrap_or_else(|| "playlist contains no stream URL".into()));
        }
    }
    Ok(Conn {
        info: ConnInfo {
            name: icy.name,
            bitrate: icy.bitrate,
            content_type: icy.content_type,
            url: final_url,
            target: prebuffer_bytes(icy.bitrate),
        },
        stream,
        metaint: icy.metaint,
        first,
        length,
    })
}

/// Separates audio and titles of `input` and queues them; false once the decoder is
/// gone.
fn feed(ctl: &Ctl, demux: &mut IcyDemux, input: &[u8], delivered: &mut usize) -> bool {
    let mut items = Vec::new();
    let mut audio = Vec::with_capacity(input.len());
    for piece in input.chunks(META_STEP) {
        if let Some(title) = demux.push(piece, &mut audio) {
            if !audio.is_empty() {
                *delivered += audio.len();
                items.push(Item::Data {
                    bytes: std::mem::take(&mut audio),
                    off: 0,
                });
            }
            items.push(Item::Title(title));
        }
    }
    if !audio.is_empty() {
        *delivered += audio.len();
        items.push(Item::Data {
            bytes: audio,
            off: 0,
        });
    }
    items.is_empty() || ctl.push(items)
}

enum Pumped {
    /// The decoder is gone.
    Closed,
    /// The whole `Content-Length` arrived.
    Complete,
    /// The connection dropped after this many audio bytes.
    Dropped(usize),
}

/// Moves a connection's body into the buffer until it ends.
fn pump(ctl: &Ctl, conn: &mut Conn) -> Pumped {
    let mut demux = IcyDemux::new(conn.metaint.unwrap_or(0));
    let mut delivered = 0usize;
    let first = std::mem::take(&mut conn.first);
    let mut received = first.len() as u64;
    if !feed(ctl, &mut demux, &first, &mut delivered) {
        return Pumped::Closed;
    }
    let complete = |received: u64| conn.length.is_some_and(|l| received >= l);
    let mut raw = vec![0u8; 16 * 1024];
    loop {
        if complete(received) {
            return Pumped::Complete;
        }
        if ctl.is_closed() {
            return Pumped::Closed;
        }
        match conn.stream.read(&mut raw) {
            Ok(0) => {
                return if complete(received) {
                    Pumped::Complete
                } else {
                    Pumped::Dropped(delivered)
                }
            }
            Ok(n) => {
                received += n as u64;
                if !feed(ctl, &mut demux, &raw[..n], &mut delivered) {
                    return Pumped::Closed;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Pumped::Dropped(delivered),
        }
    }
}

/// The network thread: connects, then keeps the buffer filled, reconnecting after
/// drops (README §14.1). Ends when the decoder is gone.
fn network_main(ctl: Arc<Ctl>, opener: Arc<dyn StreamOpener>, url: String) {
    let mut conn = match connect(&*opener, &url, 0, &ctl) {
        Ok(c) => c,
        Err(reason) => {
            ctl.push(vec![Item::Failed(reason)]);
            ctl.finish();
            return;
        }
    };
    let mut attempt = 0u32;
    loop {
        if !ctl.push(vec![Item::Start(conn.info.clone())]) {
            return;
        }
        let outcome = pump(&ctl, &mut conn);
        let target = conn.info.target;
        drop(conn);
        if matches!(outcome, Pumped::Closed) || !ctl.push(vec![Item::End]) {
            return;
        }
        match outcome {
            Pumped::Dropped(delivered) => {
                // A reconnection that played for a while ends the drop: the next one
                // gets all attempts again.
                if delivered >= target {
                    attempt = 0;
                }
            }
            Pumped::Complete | Pumped::Closed => {
                ctl.finish();
                return;
            }
        }
        conn = loop {
            attempt += 1;
            let Some(delay) = opener.reconnect_delay(attempt) else {
                ctl.finish();
                return;
            };
            if !ctl.sleep(delay) {
                return;
            }
            if let Ok(c) = connect(&*opener, &url, 0, &ctl) {
                break c;
            }
        };
    }
}

// ---- format detection ---------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Mp3,
    Aac,
    /// Ogg Vorbis or Ogg FLAC (Symphonia).
    Ogg,
    /// Ogg Opus (libopus).
    Opus,
    Flac,
}

/// Format suggested by the content type, else the URL's extension.
fn hint(content_type: Option<&str>, url: &str) -> Option<Kind> {
    let by_type = match content_type.unwrap_or("") {
        "audio/mpeg" | "audio/mp3" | "audio/mpeg3" | "audio/x-mpeg" => Some(Kind::Mp3),
        "audio/aac" | "audio/aacp" | "audio/x-aac" | "audio/x-aacp" => Some(Kind::Aac),
        "application/ogg" | "audio/ogg" | "audio/vorbis" => Some(Kind::Ogg),
        "audio/opus" => Some(Kind::Opus),
        "audio/flac" | "audio/x-flac" => Some(Kind::Flac),
        _ => None,
    };
    by_type.or_else(|| {
        let path = url.split(['?', '#']).next().unwrap_or("");
        let name = path.rsplit('/').next().unwrap_or("");
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
        match ext.as_deref() {
            Some("mp3" | "mpga") => Some(Kind::Mp3),
            Some("aac" | "aacp" | "adts") => Some(Kind::Aac),
            Some("ogg" | "oga") => Some(Kind::Ogg),
            Some("opus") => Some(Kind::Opus),
            Some("flac") => Some(Kind::Flac),
            _ => None,
        }
    })
}

/// An MPEG audio frame header: (version, layer, rate index, mono) and the frame length.
fn mpa_header(b: &[u8]) -> Option<((u8, u8, u8, bool), usize)> {
    const BITRATES: [[u16; 15]; 5] = [
        // MPEG-1 layer I, II, III.
        [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        // MPEG-2/2.5 layer I; II and III.
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    const RATES: [[u32; 3]; 4] = [
        [11_025, 12_000, 8_000],
        [0, 0, 0],
        [22_050, 24_000, 16_000],
        [44_100, 48_000, 32_000],
    ];
    if b.len() < 4 || b[0] != 0xFF || b[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (b[1] >> 3) & 3;
    let layer = 4 - ((b[1] >> 1) & 3);
    let br_index = usize::from(b[2] >> 4);
    let rate_index = (b[2] >> 2) & 3;
    let padding = usize::from((b[2] >> 1) & 1);
    if version == 1 || layer == 4 || br_index == 0 || br_index == 15 || rate_index == 3 {
        return None;
    }
    if b[3] & 3 == 2 {
        // Reserved emphasis.
        return None;
    }
    let mpeg1 = version == 3;
    let table = match (mpeg1, layer) {
        (true, l) => usize::from(l - 1),
        (false, 1) => 3,
        (false, _) => 4,
    };
    let bitrate = usize::from(BITRATES[table][br_index]) * 1000;
    let rate = RATES[usize::from(version)][usize::from(rate_index)] as usize;
    let len = match layer {
        1 => (12 * bitrate / rate + padding) * 4,
        3 if !mpeg1 => 72 * bitrate / rate + padding,
        _ => 144 * bitrate / rate + padding,
    };
    let mono = b[3] >> 6 == 3;
    Some(((version, layer, rate_index, mono), len))
}

/// An ADTS frame header: (profile, rate index, channel configuration) and the frame
/// length.
fn adts_header(b: &[u8]) -> Option<((u8, u8, u8), usize)> {
    if b.len() < 7 || b[0] != 0xFF || b[1] & 0xF6 != 0xF0 {
        return None;
    }
    let profile = b[2] >> 6;
    let rate_index = (b[2] >> 2) & 0x0F;
    let channels = ((b[2] & 1) << 2) | (b[3] >> 6);
    let len = (usize::from(b[3] & 3) << 11) | (usize::from(b[4]) << 3) | usize::from(b[5] >> 5);
    let header = if b[1] & 1 == 0 { 9 } else { 7 };
    if rate_index > 12 || len <= header {
        return None;
    }
    Some(((profile, rate_index, channels), len))
}

enum Chain {
    Valid,
    /// Runs past the bytes there are.
    Short,
    Invalid,
}

/// [`CHAIN`] consecutive, consistent frame headers of `kind` from the start of `b`
/// (fewer when they end exactly where the stream ends).
fn frame_chain(kind: Kind, b: &[u8], ended: bool) -> Chain {
    let header_len = if kind == Kind::Aac { 7 } else { 4 };
    let parse = |b: &[u8]| match kind {
        Kind::Aac => adts_header(b).map(|((p, r, c), len)| ((p, r, c, false), len)),
        _ => mpa_header(b),
    };
    let mut first = None;
    let mut pos = 0;
    for count in 0..CHAIN {
        let rest = b.get(pos..).unwrap_or_default();
        if rest.len() < header_len {
            return match (ended, count > 0 && rest.is_empty()) {
                (true, true) => Chain::Valid,
                (true, false) => Chain::Invalid,
                (false, _) => Chain::Short,
            };
        }
        let Some((key, len)) = parse(rest) else {
            return Chain::Invalid;
        };
        if *first.get_or_insert(key) != key {
            return Chain::Invalid;
        }
        pos += len;
    }
    Chain::Valid
}

/// Bytes of the first packet of an Ogg page at the start of `b`, when complete.
fn ogg_first_packet(b: &[u8]) -> Option<&[u8]> {
    let segments = usize::from(*b.get(26)?);
    let lacing = b.get(27..27 + segments)?;
    let mut len = 0;
    for &l in lacing {
        len += usize::from(l);
        if l < 255 {
            break;
        }
    }
    b.get(27 + segments..27 + segments + len)
}

enum Sniff {
    /// The format and where its first frame starts.
    Found(Kind, usize),
    More,
    Unknown,
}

/// Finds the format of a connection's first bytes (`ended`: there are no more).
fn sniff(head: &[u8], hint: Option<Kind>, ended: bool) -> Sniff {
    let undecided = |magic: &[u8]| head.len() < magic.len() && magic.starts_with(head);
    if !ended && (undecided(b"OggS") || undecided(b"fLaC")) {
        return Sniff::More;
    }
    if head.starts_with(b"OggS") {
        return match ogg_first_packet(head) {
            Some(p) if p.starts_with(b"OpusHead") => Sniff::Found(Kind::Opus, 0),
            Some(_) => Sniff::Found(Kind::Ogg, 0),
            None if ended => Sniff::Unknown,
            None => Sniff::More,
        };
    }
    if head.starts_with(b"fLaC") {
        return Sniff::Found(Kind::Flac, 0);
    }
    let order = if hint == Some(Kind::Aac) {
        [Kind::Aac, Kind::Mp3]
    } else {
        [Kind::Mp3, Kind::Aac]
    };
    let mut short = false;
    for (off, _) in head.iter().enumerate().filter(|(_, &b)| b == 0xFF) {
        for kind in order {
            match frame_chain(kind, &head[off..], ended) {
                Chain::Valid => return Sniff::Found(kind, off),
                Chain::Short => short = true,
                Chain::Invalid => {}
            }
        }
        if short {
            // An earlier candidate needs more bytes before a later one may win.
            break;
        }
    }
    if ended || head.len() >= SNIFF_MAX {
        Sniff::Unknown
    } else {
        Sniff::More
    }
}

/// Size of an ID3v2 tag at the start of `b` (header and footer included).
fn id3_size(b: &[u8]) -> Option<usize> {
    let h = b.get(..10)?;
    if &h[..3] != b"ID3" || h[3] == 0xFF || h[4] == 0xFF || h[6..10].iter().any(|&x| x >= 0x80) {
        return None;
    }
    let size = h[6..10]
        .iter()
        .fold(0usize, |acc, &x| (acc << 7) | usize::from(x));
    let footer = if h[5] & 0x10 != 0 { 10 } else { 0 };
    Some(10 + size + footer)
}

/// Reads one chunk into `head`; false where the connection's audio ends.
fn read_more(r: &mut impl Read, head: &mut Vec<u8>) -> Result<bool, DecodeError> {
    let mut chunk = [0u8; READ_MAX];
    loop {
        match r.read(&mut chunk) {
            Ok(0) => return Ok(false),
            Ok(n) => {
                head.extend_from_slice(&chunk[..n]);
                return Ok(true);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if is_interrupt(&e) => return Err(DecodeError::interrupted()),
            Err(e) => return Err(DecodeError::from_io(&e)),
        }
    }
}

/// Rewrites ADTS frames into the form Symphonia's reader takes: MPEG-4 syncword and no
/// CRC (it would skip MPEG-2 frames and misread protected ones).
struct AdtsFix<R> {
    inner: R,
    /// Bytes read and not converted yet.
    input: Vec<u8>,
    ended: bool,
    out: Vec<u8>,
    pos: usize,
}

impl<R: Read> AdtsFix<R> {
    fn new(inner: R) -> AdtsFix<R> {
        AdtsFix {
            inner,
            input: Vec::new(),
            ended: false,
            out: Vec::new(),
            pos: 0,
        }
    }

    /// Reads until `input` holds `n` bytes (fewer at the end); errors keep what was read.
    fn fill(&mut self, n: usize) -> io::Result<()> {
        let mut chunk = [0u8; 4096];
        while self.input.len() < n && !self.ended {
            match self.inner.read(&mut chunk) {
                Ok(0) => self.ended = true,
                Ok(k) => self.input.extend_from_slice(&chunk[..k]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Converts the next frame into `out`; false at the end.
    fn next_frame(&mut self) -> io::Result<bool> {
        loop {
            self.fill(9)?;
            if self.input.len() < 7 {
                return Ok(false);
            }
            let Some((_, len)) = adts_header(&self.input) else {
                // Not in sync: on to the next 0xFF.
                let skip = self.input[1..]
                    .iter()
                    .position(|&b| b == 0xFF)
                    .map_or(self.input.len(), |p| p + 1);
                self.input.drain(..skip);
                continue;
            };
            self.fill(len)?;
            if self.input.len() < len {
                return Ok(false);
            }
            let header = if self.input[1] & 1 == 0 { 9 } else { 7 };
            let new_len = len - (header - 7);
            let mut h = [0u8; 7];
            h.copy_from_slice(&self.input[..7]);
            h[1] = 0xF1;
            h[3] = (h[3] & 0xFC) | ((new_len >> 11) & 0x03) as u8;
            h[4] = ((new_len >> 3) & 0xFF) as u8;
            h[5] = (h[5] & 0x1F) | (((new_len & 0x07) as u8) << 5);
            self.out.clear();
            self.out.extend_from_slice(&h);
            self.out.extend_from_slice(&self.input[header..len]);
            self.input.drain(..len);
            self.pos = 0;
            return Ok(true);
        }
    }
}

impl<R: Read> Read for AdtsFix<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.out.len() {
            if !self.next_frame()? {
                return Ok(0);
            }
        }
        let n = (self.out.len() - self.pos).min(buf.len());
        buf[..n].copy_from_slice(&self.out[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

// ---- decoding one connection ------------------------------------------------------

fn stream_error(e: SymError) -> DecodeError {
    match e {
        SymError::IoError(io) if is_interrupt(&io) => DecodeError::interrupted(),
        SymError::IoError(io) if io.kind() == io::ErrorKind::UnexpectedEof => {
            DecodeError::new("stream ended")
        }
        e => sym::map_error(e),
    }
}

/// `Artist - Title` (or whichever there is) from the newest metadata of a container:
/// Ogg comments, FLAC `VORBIS_COMMENT`.
pub(crate) fn comment_title(reader: &mut dyn FormatReader) -> Option<String> {
    let mut meta = reader.metadata();
    let rev = meta.skip_to_latest()?;
    let tag = |key: StandardTagKey| {
        rev.tags()
            .iter()
            .find(|t| t.std_key == Some(key))
            .map(|t| t.value.to_string().trim().to_string())
            .filter(|v| !v.is_empty())
    };
    match (tag(StandardTagKey::Artist), tag(StandardTagKey::TrackTitle)) {
        (Some(artist), Some(title)) => Some(format!("{artist} - {title}")),
        (artist, title) => title.or(artist),
    }
}

/// The audio track of a reader and a decoder for it.
struct Track {
    id: u32,
    decoder: Box<dyn codecs::Decoder>,
    codec: String,
    lossless: bool,
    bits: u16,
}

fn audio_track(reader: &dyn FormatReader) -> Result<Track, DecodeError> {
    let track = reader
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| DecodeError::new("no audio track"))?;
    let params = &track.codec_params;
    let decoder = symphonia::default::get_codecs()
        .make(params, &DecoderOptions::default())
        .map_err(stream_error)?;
    let (codec, lossless) = sym::codec_name(params.codec);
    let bits = if lossless {
        params.bits_per_sample.and_then(|b| u16::try_from(b).ok())
    } else {
        None
    };
    Ok(Track {
        id: track.id,
        decoder,
        codec,
        lossless,
        bits: bits.unwrap_or(0),
    })
}

/// One connection's audio through Symphonia (MP3, AAC, Ogg Vorbis / FLAC, FLAC).
struct SymStream {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn codecs::Decoder>,
    track_id: u32,
    spec: Spec,
    buf: Option<SampleBuffer<f32>>,
    /// Consumed / valid samples of `buf`.
    pos: usize,
    len: usize,
    eof: bool,
    /// Title from the container's comments; `title_new` = not reported yet.
    title: Option<String>,
    title_new: bool,
}

impl SymStream {
    /// Opens the reader and decodes the first packet (rate, layout and a bitrate
    /// estimate come from it).
    fn open(kind: Kind, source: Box<dyn MediaSource>) -> Result<SymStream, DecodeError> {
        let mss = MediaSourceStream::new(source, Default::default());
        let opts = FormatOptions {
            enable_gapless: false,
            ..Default::default()
        };
        let reader: Box<dyn FormatReader> = match kind {
            Kind::Mp3 => Box::new(MpaReader::try_new(mss, &opts).map_err(stream_error)?),
            Kind::Aac => Box::new(AdtsReader::try_new(mss, &opts).map_err(stream_error)?),
            Kind::Flac => Box::new(FlacReader::try_new(mss, &opts).map_err(stream_error)?),
            Kind::Ogg | Kind::Opus => {
                Box::new(OggReader::try_new(mss, &opts).map_err(stream_error)?)
            }
        };
        let track = audio_track(&*reader)?;
        let mut s = SymStream {
            reader,
            decoder: track.decoder,
            track_id: track.id,
            spec: Spec {
                codec: track.codec,
                lossless: track.lossless,
                bits: track.bits,
                ..Spec::default()
            },
            buf: None,
            pos: 0,
            len: 0,
            eof: false,
            title: None,
            title_new: false,
        };
        s.read_title();
        let Some((bytes, frames)) = s.decode_next()? else {
            return Err(DecodeError::new("no audio data"));
        };
        let kbps = bytes as u64 * 8 * u64::from(s.spec.rate) / frames.max(1) as u64 / 1000;
        s.spec.bitrate_kbps = u32::try_from(kbps).unwrap_or(0);
        Ok(s)
    }

    fn read_title(&mut self) {
        let title = comment_title(&mut *self.reader);
        if title.is_some() && title != self.title {
            self.title = title;
            self.title_new = true;
        }
    }

    /// The next link of a chained Ogg stream: same codec, new decoder.
    fn relink(&mut self) -> Result<(), DecodeError> {
        let changed = || DecodeError::new("stream format changed");
        let track = audio_track(&*self.reader).map_err(|_| changed())?;
        if track.codec != self.spec.codec {
            return Err(changed());
        }
        self.track_id = track.id;
        self.decoder = track.decoder;
        self.read_title();
        Ok(())
    }

    /// Decodes the next packet into `buf`; returns its size in bytes and frames, `None`
    /// at the end (sets `eof`).
    fn decode_next(&mut self) -> Result<Option<(usize, usize)>, DecodeError> {
        let mut errors = 0u32;
        loop {
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if is_interrupt(&e) => {
                    return Err(DecodeError::interrupted())
                }
                Err(SymError::IoError(_)) => {
                    self.eof = true;
                    return Ok(None);
                }
                Err(SymError::ResetRequired) => {
                    self.relink()?;
                    continue;
                }
                Err(SymError::DecodeError(_)) if errors < MAX_ERRORS => {
                    errors += 1;
                    continue;
                }
                Err(e) => return Err(stream_error(e)),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_) | SymError::IoError(_)) if errors < MAX_ERRORS => {
                    errors += 1;
                    continue;
                }
                Err(e) => return Err(stream_error(e)),
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let spec = *decoded.spec();
            let channels = spec.channels.count() as u16;
            if self.spec.rate == 0 {
                self.spec.rate = spec.rate;
                self.spec.channels = channels;
                self.spec.mask = spec.channels.bits();
            } else if spec.rate != self.spec.rate || channels != self.spec.channels {
                return Err(DecodeError::new("stream format changed"));
            }
            let need = decoded.capacity();
            if !self.buf.as_ref().is_some_and(|b| b.capacity() >= need) {
                self.buf = Some(SampleBuffer::new(need as u64, spec));
            }
            let Some(buf) = self.buf.as_mut() else {
                continue;
            };
            buf.copy_interleaved_ref(decoded);
            self.pos = 0;
            self.len = frames * usize::from(channels);
            return Ok(Some((packet.buf().len(), frames)));
        }
    }
}

impl Decoder for SymStream {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        None
    }

    fn seek(&mut self, _ms: u64) -> Result<u64, DecodeError> {
        Err(DecodeError::new("cannot seek"))
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = usize::from(self.spec.channels.max(1));
        let want = out.len() / ch * ch;
        let mut written = 0;
        while written < want {
            if self.pos < self.len {
                let Some(buf) = self.buf.as_ref() else {
                    break;
                };
                let n = (self.len - self.pos).min(want - written);
                out[written..written + n].copy_from_slice(&buf.samples()[self.pos..self.pos + n]);
                self.pos += n;
                written += n;
                continue;
            }
            if self.eof {
                break;
            }
            match self.decode_next() {
                Ok(_) => {}
                // Deliver what is there; the wait gives up again on the next call.
                Err(e) if e.is_interrupted() && written > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(written / ch)
    }

    fn take_stream_meta(&mut self) -> Option<StreamMeta> {
        if !self.title_new {
            return None;
        }
        self.title_new = false;
        Some(StreamMeta {
            name: None,
            title: self.title.clone(),
        })
    }
}

/// Finds the format of the connection's audio and opens a decoder on it.
fn open_segment(ctl: &Arc<Ctl>, hint: Option<Kind>) -> Result<Box<dyn Decoder>, DecodeError> {
    let mut reader = PipeReader {
        ctl: Arc::clone(ctl),
    };
    let mut head = Vec::new();
    let mut ended = false;
    loop {
        while head.len() < 10 && !ended {
            ended = !read_more(&mut reader, &mut head)?;
        }
        // ID3v2 tags in front of MPEG audio are skipped.
        let Some(mut left) = id3_size(&head) else {
            break;
        };
        while left > 0 {
            let k = left.min(head.len());
            head.drain(..k);
            left -= k;
            if left > 0 && !read_more(&mut reader, &mut head)? {
                ended = true;
                break;
            }
        }
        if ended {
            break;
        }
    }
    let kind = loop {
        match sniff(&head, hint, ended) {
            Sniff::Found(kind, off) => {
                head.drain(..off);
                break kind;
            }
            Sniff::More => ended = !read_more(&mut reader, &mut head)?,
            Sniff::Unknown => return Err(DecodeError::new("unsupported format")),
        }
    };
    let src = io::Cursor::new(head).chain(reader);
    Ok(match kind {
        Kind::Opus => Box::new(OpusStream::new(Box::new(ReadOnlySource::new(src)))?),
        Kind::Aac => Box::new(SymStream::open(
            kind,
            Box::new(ReadOnlySource::new(AdtsFix::new(src))),
        )?),
        _ => Box::new(SymStream::open(kind, Box::new(ReadOnlySource::new(src)))?),
    })
}

// ---- the stream decoder -----------------------------------------------------------

/// An internet radio stream (see the module documentation).
pub struct StreamDecoder {
    ctl: Arc<Ctl>,
    /// The connection being played.
    conn: Option<ConnInfo>,
    /// Its audio (from the current position on) still needs a decoder: a new
    /// connection, or a reader that stopped before the connection's end.
    need_open: bool,
    /// Decoder of the current connection's audio.
    seg: Option<Box<dyn Decoder>>,
    spec: Spec,
    name: Option<String>,
    title: Option<String>,
    title_seq: u64,
    reported: Option<StreamMeta>,
    /// Why the last connection that ended without playable audio was skipped.
    skipped: Option<DecodeError>,
    done: bool,
}

impl StreamDecoder {
    /// Connects to `url` and waits for the prebuffer; `cancel` ends every wait (open
    /// and later reads) with [`DecodeError::interrupted`].
    pub fn open(
        url: &str,
        opener: Arc<dyn StreamOpener>,
        cancel: Cancel,
    ) -> Result<StreamDecoder, DecodeError> {
        let ctl = Arc::new(Ctl::new(cancel));
        let mut d = StreamDecoder {
            ctl: Arc::clone(&ctl),
            conn: None,
            need_open: false,
            seg: None,
            spec: Spec::default(),
            name: None,
            title: None,
            title_seq: 0,
            reported: None,
            skipped: None,
            done: false,
        };
        let url = url.trim().to_string();
        std::thread::Builder::new()
            .name("lorem-radio".into())
            .spawn(move || network_main(ctl, opener, url))
            .map_err(|_| DecodeError::new("cannot start the stream"))?;
        if !d.open_next()? {
            return Err(d
                .skipped
                .take()
                .unwrap_or_else(|| DecodeError::new("no audio data")));
        }
        d.refresh_meta();
        Ok(d)
    }

    /// Replaces the cancel check (the engine's prefetch thread opens, the decode
    /// thread reads).
    pub fn set_cancel(&mut self, cancel: Cancel) {
        *self
            .ctl
            .cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = cancel;
    }

    /// Pops queue items up to the next connection's start (waiting for it); `None` when
    /// the stream is over.
    fn next_start(&mut self) -> Result<Option<ConnInfo>, DecodeError> {
        let ctl = &*self.ctl;
        let mut st = ctl.lock();
        loop {
            let s = &mut *st;
            match s.items.pop_front() {
                Some(Item::Start(info)) => {
                    s.target = info.target;
                    return Ok(Some(info));
                }
                Some(Item::Failed(reason)) => {
                    s.ends -= 1;
                    return Err(DecodeError::new(reason));
                }
                Some(Item::End) => s.ends -= 1,
                Some(Item::Data { bytes, off }) => s.bytes -= bytes.len() - off,
                Some(Item::Title(t)) => {
                    s.title = (!t.is_empty()).then_some(t);
                    s.title_seq += 1;
                }
                None if s.done => return Ok(None),
                None => st = ctl.wait_until(st, |s| !s.items.is_empty() || s.done)?,
            }
        }
    }

    /// The current connection's audio has been read to its end.
    fn connection_over(&self) -> bool {
        let st = self.ctl.lock();
        match st.items.front() {
            Some(Item::Data { .. } | Item::Title(_)) => false,
            Some(_) => true,
            None => st.done,
        }
    }

    /// Opens a decoder on the audio that follows: the rest of the current connection
    /// after its reader stopped early, else the next connection (prebuffered). A
    /// connection that ends before its audio could be opened is skipped. False when the
    /// stream is over. An interruption keeps the state for the next call.
    fn open_next(&mut self) -> Result<bool, DecodeError> {
        self.seg = None;
        loop {
            if !self.need_open {
                let Some(info) = self.next_start()? else {
                    return Ok(false);
                };
                self.conn = Some(info);
                self.need_open = true;
            }
            let Some(info) = self.conn.clone() else {
                return Ok(false);
            };
            let ctl = Arc::clone(&self.ctl);
            let since = Instant::now();
            drop(ctl.wait_until(ctl.lock(), |s| filled(s, since))?);
            let seg = match open_segment(&ctl, hint(info.content_type.as_deref(), &info.url)) {
                Ok(seg) => seg,
                Err(e) if e.is_interrupted() => return Err(e),
                Err(e) if self.connection_over() => {
                    self.need_open = false;
                    self.skipped = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            self.need_open = false;
            let mut spec = seg.spec().clone();
            if let Some(kbps) = info.bitrate.filter(|&k| k > 0) {
                spec.bitrate_kbps = kbps;
            }
            if self.spec.rate == 0 {
                self.spec = spec;
            } else if (spec.rate, spec.channels, &spec.codec)
                != (self.spec.rate, self.spec.channels, &self.spec.codec)
            {
                return Err(DecodeError::new("stream format changed"));
            }
            if info.name.is_some() {
                self.name = info.name;
            }
            self.seg = Some(seg);
            return Ok(true);
        }
    }

    /// Takes over title changes read from the buffer or the container.
    fn refresh_meta(&mut self) {
        {
            let st = self.ctl.lock();
            if st.title_seq != self.title_seq {
                self.title_seq = st.title_seq;
                self.title = st.title.clone();
            }
        }
        if let Some(m) = self.seg.as_mut().and_then(|s| s.take_stream_meta()) {
            if m.title.is_some() {
                self.title = m.title;
            }
        }
    }
}

impl Drop for StreamDecoder {
    fn drop(&mut self) {
        self.ctl.close();
    }
}

impl Decoder for StreamDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        None
    }

    fn seek(&mut self, _ms: u64) -> Result<u64, DecodeError> {
        Err(DecodeError::new("cannot seek"))
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        loop {
            if self.done {
                return Ok(0);
            }
            let Some(seg) = self.seg.as_mut() else {
                match self.open_next() {
                    Ok(true) => continue,
                    Ok(false) => {
                        self.done = true;
                        return Ok(0);
                    }
                    Err(e) => {
                        self.done = !e.is_interrupted();
                        return Err(e);
                    }
                }
            };
            let n = match seg.read(out) {
                Ok(n) => n,
                Err(e) => {
                    self.done = !e.is_interrupted();
                    return Err(e);
                }
            };
            self.refresh_meta();
            if n > 0 {
                return Ok(n);
            }
            // A reader that stopped before the connection's end restarts on the rest
            // of it; otherwise the next connection follows.
            self.seg = None;
            self.need_open = !self.connection_over();
        }
    }

    fn take_stream_meta(&mut self) -> Option<StreamMeta> {
        let now = StreamMeta {
            name: self.name.clone(),
            title: self.title.clone(),
        };
        if self.reported.as_ref() == Some(&now) {
            return None;
        }
        self.reported = Some(now.clone());
        Some(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mp3_frames(n: usize) -> Vec<u8> {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        frame.repeat(n)
    }

    fn adts_frame(mpeg2: bool, crc: bool, payload: &[u8]) -> Vec<u8> {
        let header = if crc { 9 } else { 7 };
        let len = header + payload.len();
        let mut f = vec![
            0xFF,
            0xF0 | (u8::from(mpeg2) << 3) | u8::from(!crc),
            // AAC LC, 44.1 kHz, stereo.
            (1 << 6) | (4 << 2),
            (2 << 6) | ((len >> 11) & 3) as u8,
            ((len >> 3) & 0xFF) as u8,
            (((len & 7) as u8) << 5) | 0x1F,
            0xFC,
        ];
        if crc {
            f.extend_from_slice(&[0xAB, 0xCD]);
        }
        f.extend_from_slice(payload);
        f
    }

    #[test]
    fn urls_are_recognised() {
        assert!(is_url("http://radio.test/live"));
        assert!(is_url("HTTPS://radio.test/live"));
        assert!(!is_url("C:\\Music\\a.mp3"));
        assert!(!is_url("ftp://radio.test/live"));
        assert!(!is_url("http:/"));
    }

    #[test]
    fn hints_come_from_type_then_extension() {
        assert_eq!(hint(Some("audio/aacp"), "http://x/live"), Some(Kind::Aac));
        assert_eq!(
            hint(Some("application/ogg"), "http://x/a.mp3"),
            Some(Kind::Ogg)
        );
        assert_eq!(hint(None, "http://x.org/radio.MP3?x=1"), Some(Kind::Mp3));
        assert_eq!(hint(None, "http://x.org/live"), None);
        assert_eq!(
            hint(Some("text/plain"), "http://x.org/a.flac"),
            Some(Kind::Flac)
        );
    }

    #[test]
    fn mpeg_and_adts_chains_are_found() {
        let mp3 = mp3_frames(4);
        assert!(matches!(
            sniff(&mp3, None, false),
            Sniff::Found(Kind::Mp3, 0)
        ));
        // Junk (with a stray 0xFF) in front.
        let mut junk = vec![1, 2, 0xFF, 0xFB, 3, 4, 5];
        junk.extend_from_slice(&mp3);
        assert!(matches!(
            sniff(&junk, None, false),
            Sniff::Found(Kind::Mp3, 7)
        ));
        // Two frames are not enough until the stream ends there.
        let two = mp3_frames(2);
        assert!(matches!(sniff(&two, None, false), Sniff::More));
        assert!(matches!(
            sniff(&two, None, true),
            Sniff::Found(Kind::Mp3, 0)
        ));
        let adts: Vec<u8> = (0..3)
            .flat_map(|_| adts_frame(true, false, &[0; 100]))
            .collect();
        assert!(matches!(
            sniff(&adts, None, false),
            Sniff::Found(Kind::Aac, 0)
        ));
        assert!(matches!(sniff(b"<html>", None, false), Sniff::More));
        assert!(matches!(sniff(b"<html>", None, true), Sniff::Unknown));
        assert!(matches!(
            sniff(&[0u8; SNIFF_MAX], None, false),
            Sniff::Unknown
        ));
    }

    #[test]
    fn ogg_and_flac_magic() {
        let mut page = b"OggS\0\x02".to_vec();
        page.extend_from_slice(&[0; 20]);
        page.push(1);
        page.push(19);
        let mut opus = page.clone();
        opus.extend_from_slice(b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0");
        assert!(matches!(
            sniff(&opus, None, false),
            Sniff::Found(Kind::Opus, 0)
        ));
        let mut vorbis = page.clone();
        vorbis.extend_from_slice(b"\x01vorbis\0\0\0\0\x02\x44\xac\0\0\0\0\0\0");
        assert!(matches!(
            sniff(&vorbis, None, false),
            Sniff::Found(Kind::Ogg, 0)
        ));
        assert!(matches!(sniff(&page, None, false), Sniff::More));
        assert!(matches!(sniff(b"Og", None, false), Sniff::More));
        assert!(matches!(
            sniff(b"fLaC\0\0\0\x22", None, false),
            Sniff::Found(Kind::Flac, 0)
        ));
    }

    #[test]
    fn id3_tags_are_measured() {
        let mut tag = b"ID3\x04\x00\x00\x00\x00\x02\x01".to_vec();
        assert_eq!(id3_size(&tag), Some(10 + 257));
        tag[5] = 0x10;
        assert_eq!(id3_size(&tag), Some(10 + 257 + 10));
        tag[8] = 0x80;
        assert_eq!(id3_size(&tag), None);
        assert_eq!(id3_size(b"ID3"), None);
    }

    #[test]
    fn adts_frames_are_normalised() {
        let payload: Vec<u8> = (0..50u8).collect();
        let mut input = vec![0x00, 0x12];
        input.extend(adts_frame(true, true, &payload));
        input.extend(adts_frame(false, false, &payload));
        let mut fixed = Vec::new();
        AdtsFix::new(&input[..])
            .read_to_end(&mut fixed)
            .expect("read");
        let want = adts_frame(false, false, &payload);
        assert_eq!(fixed.len(), 2 * want.len());
        assert_eq!(&fixed[..want.len()], &want[..]);
        assert_eq!(&fixed[want.len()..], &want[..]);
    }

    #[test]
    fn playlists_are_recognised_by_their_body() {
        assert!(looks_like_playlist(b"[playlist]\nFile1=x"));
        assert!(looks_like_playlist(b"\xEF\xBB\xBF\r\n#EXTM3U\n"));
        assert!(looks_like_playlist(b"#EXT-X-VERSION:3"));
        assert!(looks_like_playlist(b"HTTP://radio.test/a"));
        assert!(!looks_like_playlist(b"ID3\x04"));
        assert!(!looks_like_playlist(&[0xFF, 0xFB, 0x90, 0x00]));
        assert!(!is_audio_type(Some("audio/x-mpegurl")));
        assert!(is_audio_type(Some("audio/mpeg")));
        assert!(!is_audio_type(None));
    }

    #[test]
    fn net_errors_read_short() {
        assert_eq!(net_reason(&NetError::Timeout), "connection timed out");
        assert_eq!(net_reason(&NetError::Status(503)), "HTTP 503");
        assert_eq!(
            net_reason(&NetError::Connect("host name not resolved".into())),
            "host name not resolved"
        );
    }
}
