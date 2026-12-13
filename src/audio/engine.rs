//! Playback engine (README §5.1, §8.1).
//!
//! Threads:
//! * **decode** — opens tracks, decodes, maps channels, resamples to the device format
//!   and writes into a lock-free [`Ring`]. Track boundaries and seek targets are
//!   [`Marker`]s with their frame index in the ring, so a gapless transition is just
//!   the next track's samples following the last ones of the previous track; a
//!   resampler run continues across tracks with the same format.
//! * **prefetch** — opens the next track 5 s before the current one ends.
//! * **audio** (MMCSS "Pro Audio") — copies ring → volume ramp → device, tracks which
//!   marker is audible right now (device padding taken into account) and publishes the
//!   audible token / position through atomics. It never allocates while playing.
//!
//! The UI talks to the engine through [`Backend`]; it is woken by the notifier and
//! then calls [`Backend::poll`].

use super::decoder::{self, DecodeError, Decoder, Spec};
use super::dsp::channels::ChannelMap;
use super::dsp::gain::{VolumeRamp, VOLUME_RAMP_MS};
use super::dsp::resample::Resampler;
use super::output::{OutFormat, Output, OutputKind};
use super::ring::{Marker, MarkerKind, Markers, Ring};
use crate::sys::com::ComGuard;
use crate::sys::sync::Event as WakeEvent;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What to play: a file, or a region of it (CUE track).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub path: PathBuf,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

impl Source {
    pub fn file(path: impl Into<PathBuf>) -> Source {
        Source {
            path: path.into(),
            start_ms: 0,
            end_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A track was opened (decoder properties, length).
    Opened {
        token: u64,
        spec: Spec,
        duration_ms: Option<u64>,
    },
    /// A track could not be played.
    Error { token: u64, reason: String },
    /// The track became audible (start of playback or a gapless transition).
    TrackChanged { token: u64 },
    /// The last track finished and the device drained.
    Ended { token: u64 },
    /// The output device failed or disappeared.
    DeviceError { reason: String },
}

/// Commands from the UI. Tokens identify play requests (never 0).
pub trait Backend {
    fn play(&mut self, token: u64, src: Source, start_ms: u64, paused: bool);
    /// The track to continue with gaplessly after the current one (`None` = stop).
    fn set_next(&mut self, next: Option<(u64, Source)>);
    fn seek(&mut self, token: u64, src: Source, ms: u64);
    fn pause(&mut self, paused: bool);
    fn stop(&mut self);
    fn set_volume_db(&mut self, db: f32);
    /// Token (low 24 bits) and position of what is audible now.
    fn position(&self) -> (u64, u64);
    fn poll(&mut self) -> Vec<Event>;
}

pub type Notifier = Arc<dyn Fn() + Send + Sync>;

/// Position atomics pack the low bits of the token with the position.
pub const TOKEN_MASK: u64 = 0xFF_FFFF;
const POS_MASK: u64 = (1 << 40) - 1;

fn pack(token: u64, ms: u64) -> u64 {
    (token & TOKEN_MASK) << 40 | (ms & POS_MASK)
}

/// Source frames decoded per step.
const CHUNK: usize = 2048;
/// Prefetch the next track this long before the current one ends (§8.1).
const PREFETCH_MS: u64 = 5000;
/// Decode-ahead target (keeps DSP changes responsive).
const FILL_MS: u64 = 300;

struct Shared {
    paused: AtomicBool,
    volume: AtomicU32,
    audible: AtomicU64,
    position: AtomicU64,
    ended: AtomicU64,
    wake: WakeEvent,
    notify: Notifier,
}

enum Cmd {
    Play {
        token: u64,
        src: Source,
        start_ms: u64,
    },
    SetNext(Option<(u64, Source)>),
    Seek {
        token: u64,
        src: Source,
        ms: u64,
    },
    Stop,
    Prefetched {
        token: u64,
        result: Result<(Box<dyn Decoder>, u64), DecodeError>,
    },
    Shutdown,
}

enum ACmd {
    Open(Sender<Result<OutFormat, String>>),
    Attach(Arc<Ring>, Arc<Markers>),
    Close,
    Shutdown,
}

struct Job {
    token: u64,
    src: Source,
}

pub struct Engine {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    events: Receiver<Event>,
    seen_audible: u64,
    seen_ended: u64,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    pub fn new(kind: OutputKind, notify: Notifier) -> Result<Engine, String> {
        let wake = WakeEvent::new().map_err(|e| e.to_string())?;
        let shared = Arc::new(Shared {
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(0.0f32.to_bits()),
            audible: AtomicU64::new(0),
            position: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            wake,
            notify,
        });
        let (tx, rx) = mpsc::channel::<Cmd>();
        let (atx, arx) = mpsc::channel::<ACmd>();
        let (etx, erx) = mpsc::channel::<Event>();
        let (jtx, jrx) = mpsc::channel::<Job>();
        let mut threads = Vec::new();
        let spawn = |name: &str, stack: usize, f: Box<dyn FnOnce() + Send>| {
            std::thread::Builder::new()
                .name(name.into())
                .stack_size(stack)
                .spawn(f)
                .map_err(|e| e.to_string())
        };
        {
            let shared = Arc::clone(&shared);
            let etx = etx.clone();
            threads.push(spawn(
                "lorem-audio",
                256 * 1024,
                Box::new(move || audio_main(kind, shared, arx, etx)),
            )?);
        }
        {
            let back = tx.clone();
            threads.push(spawn(
                "lorem-prefetch",
                1024 * 1024,
                Box::new(move || prefetch_main(jrx, back)),
            )?);
        }
        {
            let shared = Arc::clone(&shared);
            let d = DecodeThread::new(rx, atx, shared, etx, jtx);
            threads.push(spawn(
                "lorem-decode",
                1024 * 1024,
                Box::new(move || d.run()),
            )?);
        }
        Ok(Engine {
            tx,
            shared,
            events: erx,
            seen_audible: 0,
            seen_ended: 0,
            threads,
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Backend for Engine {
    fn play(&mut self, token: u64, src: Source, start_ms: u64, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::Play {
            token,
            src,
            start_ms,
        });
    }

    fn set_next(&mut self, next: Option<(u64, Source)>) {
        let _ = self.tx.send(Cmd::SetNext(next));
    }

    fn seek(&mut self, token: u64, src: Source, ms: u64) {
        let _ = self.tx.send(Cmd::Seek { token, src, ms });
    }

    fn pause(&mut self, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
        self.shared.wake.set();
    }

    fn stop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    fn set_volume_db(&mut self, db: f32) {
        self.shared.volume.store(db.to_bits(), Ordering::SeqCst);
    }

    fn position(&self) -> (u64, u64) {
        let p = self.shared.position.load(Ordering::Acquire);
        (p >> 40, p & POS_MASK)
    }

    fn poll(&mut self) -> Vec<Event> {
        let mut out: Vec<Event> = self.events.try_iter().collect();
        let a = self.shared.audible.load(Ordering::Acquire);
        if a != self.seen_audible {
            self.seen_audible = a;
            if a != 0 {
                out.push(Event::TrackChanged { token: a });
            }
        }
        let e = self.shared.ended.load(Ordering::Acquire);
        if e != self.seen_ended {
            self.seen_ended = e;
            if e != 0 {
                out.push(Event::Ended { token: e });
            }
        }
        out
    }
}

// ---- prefetch thread ----------------------------------------------------------

fn open_source(src: &Source) -> Result<(Box<dyn Decoder>, u64), DecodeError> {
    let mut d = decoder::open(&src.path)?;
    let frame = if src.start_ms > 0 {
        d.seek(src.start_ms)?
    } else {
        0
    };
    Ok((d, frame))
}

fn prefetch_main(jobs: Receiver<Job>, back: Sender<Cmd>) {
    while let Ok(job) = jobs.recv() {
        let result = open_source(&job.src);
        if back
            .send(Cmd::Prefetched {
                token: job.token,
                result,
            })
            .is_err()
        {
            break;
        }
    }
}

// ---- decode thread ------------------------------------------------------------

struct Stream {
    token: u64,
    src: Source,
    dec: Box<dyn Decoder>,
    spec: Spec,
    /// Absolute source frame of the next frame to decode.
    frame: u64,
    end_frame: Option<u64>,
    eof: bool,
}

impl Stream {
    fn new(token: u64, src: Source, dec: Box<dyn Decoder>, frame: u64) -> Stream {
        let spec = dec.spec().clone();
        let rate = u64::from(spec.rate.max(1));
        let end_frame = match src.end_ms {
            Some(e) => Some(e * rate / 1000),
            None => dec.frames(),
        };
        Stream {
            token,
            src,
            dec,
            spec,
            frame,
            end_frame,
            eof: false,
        }
    }

    fn remaining_ms(&self) -> Option<u64> {
        let end = self.end_frame?;
        Some(end.saturating_sub(self.frame) * 1000 / u64::from(self.spec.rate.max(1)))
    }

    /// Length of the region (the whole file after `start_ms` without an end).
    fn duration_ms(&self) -> Option<u64> {
        match self.src.end_ms {
            Some(e) => Some(e.saturating_sub(self.src.start_ms)),
            None => self
                .dec
                .duration_ms()
                .map(|d| d.saturating_sub(self.src.start_ms)),
        }
    }

    /// Position (ms, relative to the region start) of a source frame.
    fn pos_ms(&self, frame: u64) -> u64 {
        (frame * 1000 / u64::from(self.spec.rate.max(1))).saturating_sub(self.src.start_ms)
    }
}

enum Next {
    None,
    Wanted(u64, Source),
    Opening(u64, Source),
    Ready(u64, Source, Box<dyn Decoder>, u64),
    Failed(u64),
}

impl Next {
    fn token(&self) -> Option<u64> {
        match self {
            Next::None => None,
            Next::Wanted(t, _) | Next::Opening(t, _) | Next::Ready(t, ..) | Next::Failed(t) => {
                Some(*t)
            }
        }
    }
}

/// A continuous stretch of output with one source format.
struct Run {
    rate: u32,
    channels: usize,
    mask: u32,
    map: ChannelMap,
    res: Option<Resampler>,
    in_frames: u64,
    /// Ring frame index of the run's first output frame.
    base: u64,
}

impl Run {
    fn new(spec: &Spec, out: OutFormat, base: u64) -> Result<Run, String> {
        let map = ChannelMap::new(
            spec.channels as usize,
            spec.mask,
            out.channels as usize,
            out.mask,
        );
        let res = if spec.rate != out.rate {
            Some(Resampler::new(spec.rate, out.rate, out.channels as usize)?)
        } else {
            None
        };
        Ok(Run {
            rate: spec.rate,
            channels: spec.channels as usize,
            mask: spec.mask,
            map,
            res,
            in_frames: 0,
            base,
        })
    }

    fn matches(&self, spec: &Spec) -> bool {
        self.rate == spec.rate && self.channels == spec.channels as usize && self.mask == spec.mask
    }

    /// Output frames this run has produced (or will, once its tail is flushed).
    fn out_frames(&self) -> u64 {
        match &self.res {
            Some(r) => r.out_frames_for(self.in_frames),
            None => self.in_frames,
        }
    }

    fn reset(&mut self, base: u64) {
        if let Some(r) = self.res.as_mut() {
            r.reset();
        }
        self.in_frames = 0;
        self.base = base;
    }
}

struct DecodeThread {
    rx: Receiver<Cmd>,
    atx: Sender<ACmd>,
    shared: Arc<Shared>,
    events: Sender<Event>,
    jobs: Sender<Job>,
    fmt: Option<OutFormat>,
    ring: Option<Arc<Ring>>,
    markers: Option<Arc<Markers>>,
    cur: Option<Stream>,
    next: Next,
    run: Option<Run>,
    inbuf: Vec<f32>,
    mapbuf: Vec<f32>,
    outbuf: Vec<f32>,
    out_off: usize,
    eof_since: Option<Instant>,
}

impl DecodeThread {
    fn new(
        rx: Receiver<Cmd>,
        atx: Sender<ACmd>,
        shared: Arc<Shared>,
        events: Sender<Event>,
        jobs: Sender<Job>,
    ) -> DecodeThread {
        DecodeThread {
            rx,
            atx,
            shared,
            events,
            jobs,
            fmt: None,
            ring: None,
            markers: None,
            cur: None,
            next: Next::None,
            run: None,
            inbuf: Vec::new(),
            mapbuf: Vec::new(),
            outbuf: Vec::new(),
            out_off: 0,
            eof_since: None,
        }
    }

    fn run(mut self) {
        let _com = ComGuard::mta();
        loop {
            let cmd = match self.wait_time() {
                Some(d) if d.is_zero() => match self.rx.try_recv() {
                    Ok(c) => Some(c),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => break,
                },
                Some(d) => match self.rx.recv_timeout(d) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                },
            };
            if let Some(c) = cmd {
                if !self.handle(c) {
                    break;
                }
                let mut quit = false;
                while let Ok(c) = self.rx.try_recv() {
                    if !self.handle(c) {
                        quit = true;
                        break;
                    }
                }
                if quit {
                    break;
                }
            }
            self.step();
        }
        let _ = self.atx.send(ACmd::Shutdown);
        self.shared.wake.set();
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
        (self.shared.notify)();
    }

    fn pending(&self) -> bool {
        self.out_off < self.outbuf.len()
    }

    fn wait_time(&self) -> Option<Duration> {
        let ring = self.ring.as_ref()?;
        let per_ms = (u64::from(ring.rate()) * ring.channels() as u64 / 1000).max(1);
        if self.pending() && ring.free() == 0 {
            return Some(Duration::from_millis(10));
        }
        let Some(cur) = self.cur.as_ref() else {
            return if self.pending() {
                Some(Duration::from_millis(10))
            } else {
                None
            };
        };
        if cur.eof {
            return Some(Duration::from_millis(5));
        }
        let buffered = ring.buffered() as u64;
        let target = FILL_MS * per_ms;
        if buffered >= target {
            let ms = (buffered - target * 2 / 3) / per_ms;
            return Some(Duration::from_millis(ms.clamp(5, 100)));
        }
        Some(Duration::ZERO)
    }

    /// Returns false on shutdown.
    fn handle(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Play {
                token,
                src,
                start_ms,
            } => self.play(token, src, start_ms),
            Cmd::SetNext(n) => self.set_next(n),
            Cmd::Seek { token, src, ms } => self.seek(token, src, ms),
            Cmd::Stop => self.stop(),
            Cmd::Prefetched { token, result } => self.prefetched(token, result),
            Cmd::Shutdown => return false,
        }
        true
    }

    fn open_output(&mut self) -> Result<OutFormat, String> {
        let (tx, rx) = mpsc::channel();
        self.atx
            .send(ACmd::Open(tx))
            .map_err(|_| "audio thread stopped".to_string())?;
        self.shared.wake.set();
        let fmt = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "audio device does not respond".to_string())??;
        if self.fmt != Some(fmt) || self.ring.is_none() {
            let ch = fmt.channels as usize;
            let ring = Arc::new(Ring::new(fmt.rate as usize * ch * 2 / 5, ch, fmt.rate));
            let markers = Arc::new(Markers::new(64));
            let _ = self
                .atx
                .send(ACmd::Attach(Arc::clone(&ring), Arc::clone(&markers)));
            self.shared.wake.set();
            self.ring = Some(ring);
            self.markers = Some(markers);
            self.fmt = Some(fmt);
            self.run = None;
        }
        Ok(fmt)
    }

    /// Flushes the ring and starts a new run for `cur` at its current frame.
    fn restart_output(&mut self) -> Result<(), String> {
        let (Some(ring), Some(markers), Some(fmt)) =
            (self.ring.as_ref(), self.markers.as_ref(), self.fmt)
        else {
            return Err("no output".into());
        };
        let Some(cur) = self.cur.as_ref() else {
            return Ok(());
        };
        self.outbuf.clear();
        self.out_off = 0;
        self.eof_since = None;
        let epoch = ring.flush();
        let base = ring.write_pos() / ring.channels() as u64;
        match self.run.as_mut() {
            Some(run) if run.matches(&cur.spec) => run.reset(base),
            _ => self.run = Some(Run::new(&cur.spec, fmt, base)?),
        }
        markers.push(Marker {
            frame: base,
            token: cur.token,
            pos_ms: cur.pos_ms(cur.frame),
            kind: MarkerKind::Start,
            epoch,
        });
        self.shared.wake.set();
        Ok(())
    }

    fn play(&mut self, token: u64, src: Source, start_ms: u64) {
        self.next = Next::None;
        self.cur = None;
        if let Err(reason) = self.open_output() {
            self.run = None;
            self.emit(Event::DeviceError { reason });
            return;
        }
        let abs = src.start_ms + start_ms;
        let opened = decoder::open(&src.path).and_then(|mut d| {
            let f = if abs > 0 { d.seek(abs)? } else { 0 };
            Ok((d, f))
        });
        let (dec, frame) = match opened {
            Ok(x) => x,
            Err(e) => {
                if let Some(r) = self.ring.as_ref() {
                    r.flush();
                }
                self.outbuf.clear();
                self.out_off = 0;
                self.emit(Event::Error { token, reason: e.0 });
                return;
            }
        };
        self.cur = Some(Stream::new(token, src, dec, frame));
        if let Err(reason) = self.restart_output() {
            self.cur = None;
            self.emit(Event::Error { token, reason });
            return;
        }
        if let Some(c) = self.cur.as_ref() {
            let e = Event::Opened {
                token,
                spec: c.spec.clone(),
                duration_ms: c.duration_ms(),
            };
            self.emit(e);
        }
    }

    fn seek(&mut self, token: u64, src: Source, ms: u64) {
        let same = self.cur.as_ref().is_some_and(|c| c.token == token);
        if same {
            let ok = match self.cur.as_mut() {
                Some(cur) => match cur.dec.seek(cur.src.start_ms + ms) {
                    Ok(frame) => {
                        cur.frame = frame;
                        cur.eof = false;
                        true
                    }
                    Err(_) => false,
                },
                None => false,
            };
            if ok && self.restart_output().is_ok() {
                return;
            }
        }
        // The decoder already moved on to the following track (or nothing is open):
        // reopen the requested one; the track it had moved to becomes the next again.
        let following = self.cur.take().map(|c| (c.token, c.src));
        self.play(token, src, ms);
        if let Some((t, s)) = following {
            if t != token && self.cur.is_some() {
                self.next = Next::Wanted(t, s);
            }
        }
    }

    fn set_next(&mut self, n: Option<(u64, Source)>) {
        match n {
            None => self.next = Next::None,
            Some((t, s)) => {
                if self.cur.as_ref().is_some_and(|c| c.token == t) || self.next.token() == Some(t) {
                    return;
                }
                self.next = Next::Wanted(t, s);
            }
        }
    }

    fn stop(&mut self) {
        self.cur = None;
        self.next = Next::None;
        self.run = None;
        self.outbuf.clear();
        self.out_off = 0;
        self.eof_since = None;
        if let Some(r) = self.ring.as_ref() {
            r.flush();
        }
        let _ = self.atx.send(ACmd::Close);
        self.shared.wake.set();
    }

    fn prefetched(&mut self, token: u64, result: Result<(Box<dyn Decoder>, u64), DecodeError>) {
        let Next::Opening(t, _) = &self.next else {
            return;
        };
        if *t != token {
            return;
        }
        let next = std::mem::replace(&mut self.next, Next::None);
        let Next::Opening(t, s) = next else {
            return;
        };
        match result {
            Ok((dec, frame)) => self.next = Next::Ready(t, s, dec, frame),
            Err(e) => {
                self.next = Next::Failed(t);
                self.emit(Event::Error {
                    token: t,
                    reason: e.0,
                });
            }
        }
    }

    fn request_prefetch(&mut self) {
        let next = std::mem::replace(&mut self.next, Next::None);
        self.next = match next {
            Next::Wanted(t, s) => {
                if self
                    .jobs
                    .send(Job {
                        token: t,
                        src: s.clone(),
                    })
                    .is_ok()
                {
                    Next::Opening(t, s)
                } else {
                    Next::Failed(t)
                }
            }
            other => other,
        };
    }

    /// Pushes pending output; false while the ring is full.
    fn push_pending(&mut self) -> bool {
        if !self.pending() {
            self.outbuf.clear();
            self.out_off = 0;
            return true;
        }
        let Some(ring) = self.ring.as_ref() else {
            self.outbuf.clear();
            self.out_off = 0;
            return true;
        };
        self.out_off += ring.push(&self.outbuf[self.out_off..]);
        if !self.pending() {
            self.outbuf.clear();
            self.out_off = 0;
            true
        } else {
            false
        }
    }

    fn step(&mut self) {
        if !self.push_pending() {
            return;
        }
        let Some(cur) = self.cur.as_ref() else {
            return;
        };
        if matches!(self.next, Next::Wanted(..))
            && cur.remaining_ms().is_some_and(|r| r <= PREFETCH_MS)
        {
            self.request_prefetch();
        }
        if self.cur.as_ref().is_some_and(|c| c.eof) {
            self.at_eof();
            return;
        }
        let Some(ring) = self.ring.as_ref() else {
            return;
        };
        let per_ms = (u64::from(ring.rate()) * ring.channels() as u64 / 1000).max(1);
        if ring.buffered() as u64 >= FILL_MS * per_ms {
            return;
        }
        self.decode_chunk();
        self.push_pending();
    }

    fn decode_chunk(&mut self) {
        let Self {
            cur,
            run,
            inbuf,
            mapbuf,
            outbuf,
            ..
        } = self;
        let (Some(cur), Some(run)) = (cur.as_mut(), run.as_mut()) else {
            return;
        };
        let ch = cur.spec.channels as usize;
        let mut want = CHUNK;
        if let Some(end) = cur.end_frame {
            let left = end.saturating_sub(cur.frame) as usize;
            if left == 0 {
                cur.eof = true;
                return;
            }
            want = want.min(left);
        }
        if inbuf.len() < want * ch {
            inbuf.resize(want * ch, 0.0);
        }
        // A decode error in the middle of a track ends the track (§8.1).
        let n: usize = cur.dec.read(&mut inbuf[..want * ch]).unwrap_or_default();
        if n == 0 {
            cur.eof = true;
            return;
        }
        cur.frame += n as u64;
        let input = &inbuf[..n * ch];
        let mapped: &[f32] = if run.map.is_identity() {
            input
        } else {
            mapbuf.clear();
            run.map.apply(input, mapbuf);
            mapbuf
        };
        match run.res.as_mut() {
            Some(r) => r.process(mapped, outbuf),
            None => outbuf.extend_from_slice(mapped),
        }
        run.in_frames += n as u64;
    }

    fn at_eof(&mut self) {
        let next = std::mem::replace(&mut self.next, Next::None);
        match next {
            Next::Ready(t, s, dec, frame) => self.transition(t, s, dec, frame),
            Next::Wanted(t, s) => {
                self.next = Next::Wanted(t, s);
                self.request_prefetch();
                self.eof_since.get_or_insert_with(Instant::now);
            }
            Next::Opening(t, s) => {
                self.next = Next::Opening(t, s);
                let since = *self.eof_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(10) {
                    self.finish();
                }
            }
            Next::Failed(t) => {
                // Give the UI a moment to name a replacement before ending.
                self.next = Next::Failed(t);
                let since = *self.eof_since.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_millis(1500) {
                    self.finish();
                }
            }
            Next::None => self.finish(),
        }
    }

    /// Ends the current run (flushes the resampler tail) and returns the ring frame
    /// where its output ends.
    fn end_run(&mut self) -> u64 {
        let Self { run, outbuf, .. } = self;
        let Some(run) = run.as_mut() else {
            return self
                .ring
                .as_ref()
                .map(|r| r.write_pos() / r.channels() as u64)
                .unwrap_or(0);
        };
        let end = run.base + run.out_frames();
        if let Some(r) = run.res.as_mut() {
            r.finish(outbuf);
        }
        end
    }

    fn finish(&mut self) {
        self.eof_since = None;
        let end = self.end_run();
        self.run = None;
        let token = self.cur.take().map(|c| c.token).unwrap_or(0);
        if let (Some(ring), Some(markers)) = (self.ring.as_ref(), self.markers.as_ref()) {
            markers.push(Marker {
                frame: end,
                token,
                pos_ms: 0,
                kind: MarkerKind::End,
                epoch: ring.epoch(),
            });
        }
        self.push_pending();
        self.shared.wake.set();
    }

    fn transition(&mut self, token: u64, src: Source, dec: Box<dyn Decoder>, frame: u64) {
        self.eof_since = None;
        let stream = Stream::new(token, src, dec, frame);
        let Some(fmt) = self.fmt else {
            return;
        };
        let continues = self.run.as_ref().is_some_and(|r| r.matches(&stream.spec));
        let boundary = if continues {
            self.run
                .as_ref()
                .map(|r| r.base + r.out_frames())
                .unwrap_or(0)
        } else {
            let end = self.end_run();
            match Run::new(&stream.spec, fmt, end) {
                Ok(r) => self.run = Some(r),
                Err(reason) => {
                    self.run = None;
                    self.emit(Event::Error { token, reason });
                    self.finish();
                    return;
                }
            }
            end
        };
        if let (Some(ring), Some(markers)) = (self.ring.as_ref(), self.markers.as_ref()) {
            markers.push(Marker {
                frame: boundary,
                token,
                pos_ms: stream.pos_ms(stream.frame),
                kind: MarkerKind::Start,
                epoch: ring.epoch(),
            });
        }
        let e = Event::Opened {
            token,
            spec: stream.spec.clone(),
            duration_ms: stream.duration_ms(),
        };
        self.cur = Some(stream);
        self.emit(e);
    }
}

// ---- audio thread -------------------------------------------------------------

struct AudioThread {
    kind: OutputKind,
    shared: Arc<Shared>,
    events: Sender<Event>,
    out: Option<Box<dyn Output>>,
    ring: Option<Arc<Ring>>,
    markers: Option<Arc<Markers>>,
    started: bool,
    vol: VolumeRamp,
    vol_bits: u32,
    /// Ring frame right after the last real frame written to the device.
    tail: u64,
    /// Real (non-silence) frames written since the last device reset.
    real: u64,
    epoch: u64,
    current: Option<Marker>,
}

fn audio_main(kind: OutputKind, shared: Arc<Shared>, rx: Receiver<ACmd>, events: Sender<Event>) {
    let _com = ComGuard::mta();
    let _mmcss = crate::sys::wasapi::pro_audio_thread();
    let mut a = AudioThread {
        kind,
        vol: VolumeRamp::new(48000, 2, VOLUME_RAMP_MS),
        vol_bits: f32::NAN.to_bits(),
        shared,
        events,
        out: None,
        ring: None,
        markers: None,
        started: false,
        tail: 0,
        real: 0,
        epoch: 0,
        current: None,
    };
    loop {
        loop {
            match rx.try_recv() {
                Ok(ACmd::Shutdown) | Err(TryRecvError::Disconnected) => {
                    a.close();
                    return;
                }
                Ok(c) => a.command(c),
                Err(TryRecvError::Empty) => break,
            }
        }
        a.cycle();
        a.wait();
    }
}

impl AudioThread {
    fn command(&mut self, c: ACmd) {
        match c {
            ACmd::Open(reply) => {
                if self.out.is_none() {
                    match self.kind.open() {
                        Ok(o) => {
                            let f = o.format();
                            self.vol.set_format(f.rate, f.channels as usize);
                            self.vol_bits = f32::NAN.to_bits();
                            self.out = Some(o);
                            self.started = false;
                            self.real = 0;
                            if let Some(r) = self.ring.as_ref() {
                                self.tail = r.read_pos() / r.channels() as u64;
                            }
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e.message));
                            return;
                        }
                    }
                }
                if let Some(o) = self.out.as_ref() {
                    let _ = reply.send(Ok(o.format()));
                }
            }
            ACmd::Attach(r, m) => {
                self.tail = r.read_pos() / r.channels() as u64;
                self.real = 0;
                self.epoch = r.consumer_epoch();
                self.ring = Some(r);
                self.markers = Some(m);
                self.current = None;
            }
            ACmd::Close => self.close(),
            ACmd::Shutdown => {}
        }
    }

    fn close(&mut self) {
        if let Some(o) = self.out.as_mut() {
            if self.started {
                let _ = o.stop();
            }
        }
        self.out = None;
        self.started = false;
        self.current = None;
    }

    fn device_error(&mut self, reason: String) {
        let _ = self.events.send(Event::DeviceError { reason });
        (self.shared.notify)();
        self.close();
    }

    fn cycle(&mut self) {
        if let Err(e) = self.render() {
            self.device_error(e);
        }
    }

    fn render(&mut self) -> Result<(), String> {
        let (Some(out), Some(ring), Some(markers)) =
            (self.out.as_mut(), self.ring.as_ref(), self.markers.as_ref())
        else {
            return Ok(());
        };
        let ch = ring.channels() as u64;
        let rate = u64::from(ring.rate().max(1));
        // Seek / new track: drop what the device still holds.
        if let Some((pos, e)) = ring.take_skip() {
            if self.started {
                out.stop().map_err(|e| e.message)?;
                self.started = false;
            }
            out.reset().map_err(|e| e.message)?;
            self.tail = pos / ch;
            self.real = 0;
            self.current = None;
            self.epoch = e;
        }
        self.epoch = self.epoch.max(ring.consumer_epoch());
        while let Some(m) = markers.peek() {
            if m.epoch < self.epoch {
                markers.pop();
            } else {
                break;
            }
        }
        let bits = self.shared.volume.load(Ordering::Relaxed);
        if bits != self.vol_bits {
            let db = f32::from_bits(bits);
            if self.started {
                self.vol.set_target_db(db);
            } else {
                self.vol.set_immediate_db(db);
            }
            self.vol_bits = bits;
        }
        let paused = self.shared.paused.load(Ordering::Relaxed);
        if paused && self.started {
            out.stop().map_err(|e| e.message)?;
            self.started = false;
        }
        if !paused {
            let pad = out.padding().map_err(|e| e.message)?;
            let free = out.buffer_frames().saturating_sub(pad);
            if free > 0 {
                let avail = (ring.available() as u64 / ch) as u32;
                let frames = if out.lossless() {
                    free.min(avail)
                } else {
                    free
                };
                if frames > 0 {
                    let mut real = 0u64;
                    let vol = &mut self.vol;
                    out.write(frames, &mut |buf| {
                        let n = ring.pop(buf);
                        real = n as u64 / ch;
                        buf[n..].fill(0.0);
                        vol.process(buf);
                    })
                    .map_err(|e| e.message)?;
                    self.tail += real;
                    self.real += real;
                }
            }
            if !self.started {
                out.start().map_err(|e| e.message)?;
                self.started = true;
            }
        }
        let pad = u64::from(out.padding().map_err(|e| e.message)?);
        let heard = self.tail - pad.min(self.real);
        let mut ended = false;
        while let Some(m) = markers.peek() {
            if m.frame > heard {
                break;
            }
            markers.pop();
            match m.kind {
                MarkerKind::Start => {
                    self.current = Some(m);
                    if self.shared.audible.swap(m.token, Ordering::AcqRel) != m.token {
                        (self.shared.notify)();
                    }
                }
                MarkerKind::End => {
                    // The ended track's position is its last frame (published
                    // before `ended`, so whoever sees the end sees it too).
                    if let Some(c) = self.current.take() {
                        let ms = c.pos_ms + m.frame.saturating_sub(c.frame) * 1000 / rate;
                        self.shared
                            .position
                            .store(pack(c.token, ms), Ordering::Release);
                    }
                    self.shared.ended.store(m.token, Ordering::Release);
                    (self.shared.notify)();
                    ended = true;
                    break;
                }
            }
        }
        if let Some(c) = self.current {
            let ms = c.pos_ms + heard.saturating_sub(c.frame) * 1000 / rate;
            self.shared
                .position
                .store(pack(c.token, ms), Ordering::Release);
        }
        if ended {
            self.close();
        }
        Ok(())
    }

    fn wait(&mut self) {
        let paused = self.shared.paused.load(Ordering::Relaxed);
        match self.out.as_mut() {
            Some(o) if self.started => o.wait(&self.shared.wake, 20),
            Some(_) if !paused => {
                let _ = self.shared.wake.wait(5);
            }
            Some(_) => {
                let _ = self.shared.wake.wait(1000);
            }
            None => {
                let _ = self.shared.wake.wait(u32::MAX);
            }
        }
    }
}
