//! Playback engine (README §5.1, §8.1).
//!
//! Threads:
//! * **decode** — opens tracks and runs the chain of §8.1: decoder → (CUE region) →
//!   ReplayGain → channel map → equalizer → speed (WSOLA) → resampler → crossfade
//!   mixer, then writes into a lock-free [`Ring`]. Track boundaries and seek targets
//!   are [`Marker`]s with their frame index in the ring, so a gapless transition is
//!   just the next track's samples following the last ones of the previous track; a
//!   run (resampler, equalizer, stretcher) continues across tracks with the same
//!   format. A crossfade decodes the outgoing track alongside the incoming one for the
//!   fade's length and mixes both (equal power).
//! * **prefetch** — opens the next track 5 s (or the crossfade length + 1 s) before
//!   the current one ends.
//! * Internet radio (§14.1): an `http(s)://` source opens a
//!   [`StreamDecoder`](super::decoder::stream::StreamDecoder) with its own network
//!   thread. Its waits for data give up as soon as a play, seek, stop or output command
//!   is pending (or the engine shuts down), so the decode thread never hangs on the
//!   network; station name and title changes come as [`Event::Stream`].
//! * **audio** (MMCSS "Pro Audio") — copies ring → pause/stop/skip fader → volume
//!   ramp → device, tracks which marker is audible right now (device padding taken
//!   into account) and publishes the audible token / position through atomics. It
//!   never allocates while playing.
//!
//! With every stage neutral (gain 1, equalizer off, speed 1.00×, no crossfade, fades
//! idle, volume 0 dB) the samples reach the output untouched.
//!
//! The UI talks to the engine through [`Backend`]; it is woken by the notifier and
//! then calls [`Backend::poll`].

use super::decoder::stream::{self, Cancel, StreamDecoder, StreamOpener, WinHttpOpener};
use super::decoder::{self, DecodeError, Decoder, Spec};
use super::dsp::channels::ChannelMap;
use super::dsp::eq::{Equalizer, BAND_COUNT};
use super::dsp::gain::{FadeState, Fader, VolumeRamp, MAX_FADE_MS, SKIP_FADE_MS, VOLUME_RAMP_MS};
use super::dsp::resample::Resampler;
use super::dsp::speed::{TimeStretch, MAX_SPEED, MIN_SPEED, SPEED_STEP};
use super::output::{DeviceFormat, OutFormat, Output, OutputKind, StreamHint};
use super::ring::{Marker, MarkerKind, Markers, Ring};
use crate::sys::com::ComGuard;
use crate::sys::sync::Event as WakeEvent;
use std::f64::consts::FRAC_PI_2;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What to play: a file, or a region of it (CUE track), with its per-track settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub path: PathBuf,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    /// Linear ReplayGain scale (1.0 = untouched; README §8.1).
    pub gain: f32,
    /// Crossfade length when this track follows the current one automatically
    /// (0 = gapless join).
    pub xfade_ms: u32,
}

impl Source {
    pub fn file(path: impl Into<PathBuf>) -> Source {
        Source {
            path: path.into(),
            start_ms: 0,
            end_ms: None,
            gain: 1.0,
            xfade_ms: 0,
        }
    }
}

/// Engine-wide DSP settings (README §8.1). They apply to audio decoded from the moment
/// they arrive (the decode-ahead is kept short for that).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Dsp {
    pub eq_enabled: bool,
    pub eq_preamp_db: f32,
    pub eq_bands_db: [f32; BAND_COUNT],
    /// Playback speed 0.50–2.00 in steps of 0.05 (1.00 = stretcher bypassed).
    pub speed: f32,
    /// Pause/stop fade (0–500 ms); manual skips and seeks fade for at most 100 ms.
    pub fade_ms: u32,
}

impl Default for Dsp {
    /// Everything off: what a new engine does until the app sends its settings.
    fn default() -> Dsp {
        Dsp {
            eq_enabled: false,
            eq_preamp_db: 0.0,
            eq_bands_db: [0.0; BAND_COUNT],
            speed: 1.0,
            fade_ms: 0,
        }
    }
}

impl Dsp {
    /// The equalizer changes the signal (enabled and not flat).
    pub fn eq_active(&self) -> bool {
        self.eq_enabled && (self.eq_preamp_db != 0.0 || self.eq_bands_db.iter().any(|b| *b != 0.0))
    }

    /// Speed on the 0.05 grid within 0.50–2.00 (non-finite → 1.00).
    pub fn speed(&self) -> f32 {
        if !self.speed.is_finite() {
            return 1.0;
        }
        let s = self.speed.clamp(MIN_SPEED, MAX_SPEED);
        ((s / SPEED_STEP).round() * SPEED_STEP * 100.0).round() / 100.0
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
    /// The output device was (re)opened: what it receives (Preferences › Output
    /// "Bit-perfect") and, when exclusive mode or the chosen device could not be used
    /// and playback went on without it, why (§8.1: status bar).
    Output {
        device: DeviceFormat,
        warning: Option<String>,
    },
    /// Internet radio (§14.1): the station name (`icy-name`) and the current title as
    /// sent, whenever either changes (the first one right after the stream opened).
    Stream {
        token: u64,
        name: Option<String>,
        title: Option<String>,
    },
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
    /// Changes the ReplayGain scale of a track the engine holds (playing, fading out
    /// or prepared as the next one).
    fn set_gain(&mut self, _token: u64, _gain: f32) {}
    /// Equalizer, speed and fade settings.
    fn set_dsp(&mut self, _dsp: Dsp) {}
    /// Device, mode and buffer of the output: the open device closes; the next
    /// `play` opens the new one.
    fn set_output(&mut self, _kind: OutputKind) {}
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
/// Status text when the chosen output device is missing (§8.1).
pub const DEVICE_MISSING: &str = "Output device not found: using the default device";

struct Shared {
    paused: AtomicBool,
    volume: AtomicU32,
    /// Pause/stop fade in ms (0 = none).
    fade_ms: AtomicU32,
    audible: AtomicU64,
    position: AtomicU64,
    ended: AtomicU64,
    wake: WakeEvent,
    notify: Notifier,
    pending: Arc<Pending>,
    /// Opens radio streams; WinHTTP unless [`Engine::set_stream_opener`] chose another.
    opener: Mutex<Option<Arc<dyn StreamOpener>>>,
}

impl Shared {
    fn opener(&self) -> Arc<dyn StreamOpener> {
        let mut opener = self.opener.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(opener.get_or_insert_with(|| Arc::new(WinHttpOpener::new())))
    }
}

/// Play, seek, stop and output commands sent by the UI thread and taken by the decode
/// thread: a stream waiting for data gives up while one is pending (§14.1).
#[derive(Default)]
struct Pending {
    sent: AtomicU64,
    taken: AtomicU64,
}

impl Pending {
    fn send(&self) {
        self.sent.fetch_add(1, Ordering::SeqCst);
    }

    fn take(&self) {
        self.taken.fetch_add(1, Ordering::SeqCst);
    }

    fn sent(&self) -> u64 {
        self.sent.load(Ordering::SeqCst)
    }
}

/// Stream waits on the decode thread end while a command is pending.
fn while_idle(p: &Arc<Pending>) -> Cancel {
    let p = Arc::clone(p);
    Arc::new(move || p.sent.load(Ordering::SeqCst) != p.taken.load(Ordering::SeqCst))
}

/// Stream waits on the prefetch thread end once a command was sent after `gen`.
fn until_command(p: &Arc<Pending>, gen: u64) -> Cancel {
    let p = Arc::clone(p);
    Arc::new(move || p.sent.load(Ordering::SeqCst) != gen)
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
    Gain {
        token: u64,
        gain: f32,
    },
    Dsp(Dsp),
    Output(OutputKind),
    Shutdown,
}

/// Engine format of the open device and whether it is in exclusive mode.
type Opened = Result<(OutFormat, bool), String>;

enum ACmd {
    /// Opens the device (exclusive mode: in the format of `hint`, reopening when the
    /// open one was made for another format; `drain` lets it play out first).
    Open {
        hint: Option<StreamHint>,
        drain: bool,
        reply: Sender<Opened>,
    },
    /// Another output: the open device closes.
    Kind(OutputKind),
    /// Bit depth of the playing source and whether DSP changes its samples.
    Source {
        bits: u32,
        processed: bool,
    },
    Attach(Arc<Ring>, Arc<Markers>),
    Close,
    /// Stop: fade out what is still buffered, then close.
    FadeClose,
    Shutdown,
}

struct Job {
    token: u64,
    src: Source,
    /// [`Pending::sent`] when the job was queued.
    gen: u64,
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
            fade_ms: AtomicU32::new(0),
            audible: AtomicU64::new(0),
            position: AtomicU64::new(0),
            ended: AtomicU64::new(0),
            wake,
            notify,
            pending: Arc::default(),
            opener: Mutex::new(None),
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
            let shared = Arc::clone(&shared);
            threads.push(spawn(
                "lorem-prefetch",
                1024 * 1024,
                Box::new(move || prefetch_main(jrx, back, shared)),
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

    /// Opens radio streams with `opener` from the next play on (tests; the default is
    /// WinHTTP).
    pub fn set_stream_opener(&mut self, opener: Arc<dyn StreamOpener>) {
        *self
            .shared
            .opener
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(opener);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // A stream waiting for data gives up.
        self.shared.pending.send();
        let _ = self.tx.send(Cmd::Shutdown);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Backend for Engine {
    fn play(&mut self, token: u64, src: Source, start_ms: u64, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
        self.shared.pending.send();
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
        self.shared.pending.send();
        let _ = self.tx.send(Cmd::Seek { token, src, ms });
    }

    fn pause(&mut self, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
        self.shared.wake.set();
    }

    fn stop(&mut self) {
        self.shared.pending.send();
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

    fn set_gain(&mut self, token: u64, gain: f32) {
        let _ = self.tx.send(Cmd::Gain { token, gain });
    }

    fn set_dsp(&mut self, dsp: Dsp) {
        self.shared
            .fade_ms
            .store(dsp.fade_ms.min(MAX_FADE_MS), Ordering::SeqCst);
        let _ = self.tx.send(Cmd::Dsp(dsp));
    }

    fn set_output(&mut self, kind: OutputKind) {
        self.shared.pending.send();
        let _ = self.tx.send(Cmd::Output(kind));
    }
}

// ---- prefetch thread ----------------------------------------------------------

/// Opens `src` at `start_ms` from the start of the file. A stream starts live (no
/// position); its waits while opening end once `cancel` fires, later reads once a
/// command is pending for the decode thread.
fn open_source(
    shared: &Shared,
    src: &Source,
    start_ms: u64,
    cancel: Cancel,
) -> Result<(Box<dyn Decoder>, u64), DecodeError> {
    if let Some(url) = src.path.to_str().filter(|p| stream::is_url(p)) {
        let mut d = StreamDecoder::open(url, shared.opener(), cancel)?;
        d.set_cancel(while_idle(&shared.pending));
        return Ok((Box::new(d), 0));
    }
    let mut d = decoder::open(&src.path)?;
    let frame = if start_ms > 0 { d.seek(start_ms)? } else { 0 };
    Ok((d, frame))
}

fn prefetch_main(jobs: Receiver<Job>, back: Sender<Cmd>, shared: Arc<Shared>) {
    while let Ok(job) = jobs.recv() {
        let cancel = until_command(&shared.pending, job.gen);
        let result = open_source(&shared, &job.src, job.src.start_ms, cancel);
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
    out_channels: usize,
    map: ChannelMap,
    /// Present while the equalizer changes the signal.
    eq: Option<Equalizer>,
    /// Present once the speed left 1.00× (at 1.00× it copies verbatim).
    stretch: Option<TimeStretch>,
    res: Option<Resampler>,
    /// Frames fed to the resampler (after the stretcher).
    in_frames: u64,
    /// Ring frame index of the run's first output frame.
    base: u64,
}

impl Run {
    fn new(spec: &Spec, out: OutFormat, base: u64, dsp: &Dsp) -> Result<Run, String> {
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
        let mut run = Run {
            rate: spec.rate,
            channels: spec.channels as usize,
            mask: spec.mask,
            out_channels: (out.channels as usize).max(1),
            map,
            eq: None,
            stretch: None,
            res,
            in_frames: 0,
            base,
        };
        run.configure(dsp);
        Ok(run)
    }

    /// Follows the DSP settings (filter state survives gain changes).
    fn configure(&mut self, dsp: &Dsp) {
        let (rate, ch) = (self.rate, self.out_channels);
        if dsp.eq_active() {
            self.eq
                .get_or_insert_with(|| Equalizer::new(rate, ch))
                .set_gains(dsp.eq_preamp_db, &dsp.eq_bands_db);
        } else {
            self.eq = None;
        }
        let speed = dsp.speed();
        if speed != 1.0 || self.stretch.is_some() {
            self.stretch
                .get_or_insert_with(|| TimeStretch::new(rate, ch))
                .set_speed(speed);
        }
    }

    /// Ends the run's output: the stretcher's and the resampler's buffered audio.
    fn flush_into(&mut self, scratch: &mut Vec<f32>, out: &mut Vec<f32>) {
        if let Some(ts) = self.stretch.as_mut() {
            scratch.clear();
            ts.flush(scratch);
            if !scratch.is_empty() {
                self.in_frames += (scratch.len() / self.out_channels) as u64;
                match self.res.as_mut() {
                    Some(r) => r.process(scratch, out),
                    None => out.extend_from_slice(scratch),
                }
            }
        }
        if let Some(r) = self.res.as_mut() {
            r.finish(out);
        }
    }

    fn matches(&self, spec: &Spec) -> bool {
        self.rate == spec.rate && self.channels == spec.channels as usize && self.mask == spec.mask
    }

    /// A stage changes the samples: equalizer, resampling or remixing (a mono source
    /// copied to every channel stays untouched). Gain and speed are the caller's.
    fn processed(&self) -> bool {
        self.eq.is_some() || self.res.is_some() || (!self.map.is_identity() && self.channels != 1)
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
        if let Some(eq) = self.eq.as_mut() {
            eq.reset();
        }
        if let Some(ts) = self.stretch.as_mut() {
            ts.reset();
        }
        self.in_frames = 0;
        self.base = base;
    }
}

/// Scratch buffers of the chain.
#[derive(Default)]
struct Bufs {
    input: Vec<f32>,
    mapped: Vec<f32>,
    stretched: Vec<f32>,
}

/// Decodes up to one chunk of `s` through the chain (ReplayGain → channel map →
/// equalizer → speed → resampler) and appends the output; false at the end (`s.eof`)
/// or when a stream gave up waiting for data.
fn produce(s: &mut Stream, run: &mut Run, b: &mut Bufs, out: &mut Vec<f32>) -> bool {
    let ch = (s.spec.channels as usize).max(1);
    let mut want = CHUNK;
    if let Some(end) = s.end_frame {
        let left = end.saturating_sub(s.frame) as usize;
        if left == 0 {
            s.eof = true;
            return false;
        }
        want = want.min(left);
    }
    if b.input.len() < want * ch {
        b.input.resize(want * ch, 0.0);
    }
    let n = match s.dec.read(&mut b.input[..want * ch]) {
        Ok(n) => n,
        // A stream gave up waiting for data: a command is pending (no output now).
        Err(e) if e.is_interrupted() => return false,
        // A decode error in the middle of a track ends the track (§8.1).
        Err(_) => 0,
    };
    if n == 0 {
        s.eof = true;
        return false;
    }
    s.frame += n as u64;
    let data: &mut [f32] = if run.map.is_identity() {
        &mut b.input[..n * ch]
    } else {
        b.mapped.clear();
        run.map.apply(&b.input[..n * ch], &mut b.mapped);
        &mut b.mapped[..]
    };
    let g = s.src.gain;
    if g != 1.0 && g.is_finite() {
        for x in data.iter_mut() {
            *x *= g;
        }
    }
    if let Some(eq) = run.eq.as_mut() {
        eq.process(data);
    }
    let data: &[f32] = match run.stretch.as_mut() {
        Some(ts) => {
            b.stretched.clear();
            ts.process(data, &mut b.stretched);
            &b.stretched
        }
        None => data,
    };
    run.in_frames += (data.len() / run.out_channels) as u64;
    match run.res.as_mut() {
        Some(r) => r.process(data, out),
        None => out.extend_from_slice(data),
    }
    true
}

/// The outgoing track of a crossfade, decoded alongside the incoming one.
struct Fading {
    stream: Stream,
    run: Run,
    /// Outgoing output not mixed yet, from `off`.
    buf: Vec<f32>,
    off: usize,
    /// Frames of the fade done, of `total`.
    pos: u64,
    total: u64,
    /// The outgoing track has no more output.
    done: bool,
}

impl Fading {
    /// Mixes the outgoing track into `dst` (incoming output, interleaved) with an
    /// equal-power curve; true when the fade is complete.
    fn mix(&mut self, dst: &mut [f32], ch: usize, bufs: &mut Bufs) -> bool {
        let ch = ch.max(1);
        let frames = dst.len() / ch;
        while !self.done && (self.buf.len() - self.off) / ch < frames {
            if self.off > 0 {
                self.buf.drain(..self.off);
                self.off = 0;
            }
            if !produce(&mut self.stream, &mut self.run, bufs, &mut self.buf) {
                if !self.stream.eof {
                    break;
                }
                self.run.flush_into(&mut bufs.stretched, &mut self.buf);
                self.done = true;
            }
        }
        let avail = (self.buf.len() - self.off) / ch;
        let total = self.total.max(1) as f64;
        for (i, frame) in dst.chunks_exact_mut(ch).enumerate() {
            let p = self.pos + i as u64;
            if p >= self.total {
                break;
            }
            let theta = FRAC_PI_2 * p as f64 / total;
            let (g_out, g_in) = (theta.cos(), theta.sin());
            if i < avail {
                let a = &self.buf[self.off + i * ch..self.off + (i + 1) * ch];
                for (d, x) in frame.iter_mut().zip(a) {
                    *d = (f64::from(*d) * g_in + f64::from(*x) * g_out) as f32;
                }
            } else {
                for d in frame.iter_mut() {
                    *d = (f64::from(*d) * g_in) as f32;
                }
            }
        }
        self.off += avail.min(frames) * ch;
        self.pos += frames as u64;
        self.pos >= self.total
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
    fading: Option<Fading>,
    dsp: Dsp,
    bufs: Bufs,
    outbuf: Vec<f32>,
    out_off: usize,
    eof_since: Option<Instant>,
    /// The open device is in exclusive mode, opened for a source of this
    /// (rate, channels, bits).
    exclusive: bool,
    open_hint: Option<(u32, u16, u32)>,
    /// Exclusive mode, next track in another format: ring frame where the current
    /// track ends; the device reopens once it has played out.
    draining: Option<u64>,
}

/// What exclusive mode compares to decide whether the device must reopen.
fn hint_key(s: &Spec) -> (u32, u16, u32) {
    (s.rate, s.channels, u32::from(s.bits))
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
            fading: None,
            dsp: Dsp::default(),
            bufs: Bufs::default(),
            outbuf: Vec::new(),
            out_off: 0,
            eof_since: None,
            exclusive: false,
            open_hint: None,
            draining: None,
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
            } => {
                self.shared.pending.take();
                self.play(token, src, start_ms);
            }
            Cmd::SetNext(n) => self.set_next(n),
            Cmd::Seek { token, src, ms } => {
                self.shared.pending.take();
                self.seek(token, src, ms);
            }
            Cmd::Stop => {
                self.shared.pending.take();
                self.stop();
            }
            Cmd::Prefetched { token, result } => self.prefetched(token, result),
            Cmd::Gain { token, gain } => self.set_gain(token, gain),
            Cmd::Dsp(dsp) => self.set_dsp(dsp),
            Cmd::Output(kind) => {
                self.shared.pending.take();
                self.exclusive = false;
                self.open_hint = None;
                let _ = self.atx.send(ACmd::Kind(kind));
                self.shared.wake.set();
            }
            Cmd::Shutdown => return false,
        }
        true
    }

    /// Opens the device for a source of `spec` (exclusive mode uses its format).
    fn open_output(&mut self, spec: &Spec, drain: bool) -> Result<OutFormat, String> {
        let (tx, rx) = mpsc::channel();
        let hint = Some(StreamHint::from(spec));
        self.atx
            .send(ACmd::Open {
                hint,
                drain,
                reply: tx,
            })
            .map_err(|_| "audio thread stopped".to_string())?;
        self.shared.wake.set();
        let (fmt, exclusive) = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "audio device does not respond".to_string())??;
        self.exclusive = exclusive;
        self.open_hint = Some(hint_key(spec));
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
        self.fading = None;
        let epoch = ring.flush();
        let base = ring.write_pos() / ring.channels() as u64;
        match self.run.as_mut() {
            Some(run) if run.matches(&cur.spec) => run.reset(base),
            _ => self.run = Some(Run::new(&cur.spec, fmt, base, &self.dsp)?),
        }
        markers.push(Marker {
            frame: base,
            token: cur.token,
            pos_ms: cur.pos_ms(cur.frame),
            kind: MarkerKind::Start,
            epoch,
            speed: self.dsp.speed(),
        });
        self.announce_source();
        self.shared.wake.set();
        Ok(())
    }

    /// Tells the audio thread the playing source's bit depth and whether DSP changes
    /// its samples: exclusive outputs dither only processed audio (§8.1 bit-perfect).
    fn announce_source(&self) {
        let (Some(cur), Some(run)) = (self.cur.as_ref(), self.run.as_ref()) else {
            return;
        };
        let processed = cur.src.gain != 1.0 || self.dsp.speed() != 1.0 || run.processed();
        let _ = self.atx.send(ACmd::Source {
            bits: u32::from(cur.spec.bits),
            processed,
        });
    }

    fn play(&mut self, token: u64, src: Source, start_ms: u64) {
        self.next = Next::None;
        self.cur = None;
        self.fading = None;
        self.draining = None;
        let abs = src.start_ms + start_ms;
        let cancel = while_idle(&self.shared.pending);
        let (dec, frame) = match open_source(&self.shared, &src, abs, cancel) {
            Ok(x) => x,
            Err(e) => {
                if let Some(r) = self.ring.as_ref() {
                    r.flush();
                }
                self.outbuf.clear();
                self.out_off = 0;
                // An interrupted stream open is superseded by the pending command.
                if !e.is_interrupted() {
                    self.emit(Event::Error { token, reason: e.0 });
                }
                return;
            }
        };
        // The device opens once the source is known: exclusive mode takes its format.
        let stream = Stream::new(token, src, dec, frame);
        if let Err(reason) = self.open_output(&stream.spec, false) {
            self.run = None;
            self.emit(Event::DeviceError { reason });
            return;
        }
        self.cur = Some(stream);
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
        let mut following = self.cur.take().map(|c| (c.token, c.src));
        if self.draining.is_some() {
            if let Next::Ready(t, s, ..) = std::mem::replace(&mut self.next, Next::None) {
                following = Some((t, s));
            }
        }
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
        self.fading = None;
        self.draining = None;
        self.outbuf.clear();
        self.out_off = 0;
        self.eof_since = None;
        if self.shared.fade_ms.load(Ordering::Relaxed) > 0 {
            // The audio thread fades out what it still has, then closes (§8.1).
            let _ = self.atx.send(ACmd::FadeClose);
        } else {
            if let Some(r) = self.ring.as_ref() {
                r.flush();
            }
            let _ = self.atx.send(ACmd::Close);
        }
        self.shared.wake.set();
    }

    fn set_gain(&mut self, token: u64, gain: f32) {
        for s in [
            self.cur.as_mut(),
            self.fading.as_mut().map(|f| &mut f.stream),
        ]
        .into_iter()
        .flatten()
        {
            if s.token == token {
                s.src.gain = gain;
            }
        }
        match &mut self.next {
            Next::Wanted(t, s) | Next::Opening(t, s) | Next::Ready(t, s, _, _) if *t == token => {
                s.gain = gain
            }
            _ => {}
        }
        self.announce_source();
    }

    fn set_dsp(&mut self, dsp: Dsp) {
        let speed_changed = dsp.speed() != self.dsp.speed();
        self.dsp = dsp;
        if let Some(r) = self.run.as_mut() {
            r.configure(&dsp);
        }
        if let Some(f) = self.fading.as_mut() {
            f.run.configure(&dsp);
        }
        self.announce_source();
        if !speed_changed {
            return;
        }
        // Positions advance at the new speed from the next produced frame on.
        let frame = self.produced_end();
        if let (Some(cur), Some(ring), Some(markers)) =
            (self.cur.as_ref(), self.ring.as_ref(), self.markers.as_ref())
        {
            markers.push(Marker {
                frame,
                token: cur.token,
                pos_ms: cur.pos_ms(cur.frame),
                kind: MarkerKind::Start,
                epoch: ring.epoch(),
                speed: dsp.speed(),
            });
        }
    }

    /// Ring frame where the next produced sample will land.
    fn produced_end(&self) -> u64 {
        let Some(ring) = self.ring.as_ref() else {
            return 0;
        };
        let ch = ring.channels().max(1);
        ring.write_pos() / ch as u64 + ((self.outbuf.len() - self.out_off) / ch) as u64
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
            // A stream open gave up for a command: asked for again later.
            Err(e) if e.is_interrupted() => self.next = Next::Wanted(t, s),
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
                        gen: self.shared.pending.sent(),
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
        if let Next::Wanted(_, s) = &self.next {
            // Remaining playing time; a crossfade needs the next track earlier.
            let lead = PREFETCH_MS.max(u64::from(s.xfade_ms) + 1000);
            let speed = f64::from(self.dsp.speed());
            if cur
                .remaining_ms()
                .is_some_and(|r| (r as f64 / speed) as u64 <= lead)
            {
                self.request_prefetch();
            }
        }
        if self.fading.is_none() {
            if let Some(total) = self.crossfade_due() {
                self.start_crossfade(total);
            }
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
        self.stream_meta();
    }

    /// Reports station name / title changes of the current stream (§14.1).
    fn stream_meta(&mut self) {
        let Some(cur) = self.cur.as_mut() else {
            return;
        };
        let token = cur.token;
        if let Some(m) = cur.dec.take_stream_meta() {
            self.emit(Event::Stream {
                token,
                name: m.name,
                title: m.title,
            });
        }
    }

    fn decode_chunk(&mut self) {
        let Self {
            cur,
            run,
            bufs,
            outbuf,
            fading,
            ..
        } = self;
        let (Some(cur), Some(run)) = (cur.as_mut(), run.as_mut()) else {
            return;
        };
        let start = outbuf.len();
        if !produce(cur, run, bufs, outbuf) {
            return;
        }
        if let Some(f) = fading.as_mut() {
            if f.mix(&mut outbuf[start..], run.out_channels, bufs) {
                *fading = None;
            }
        }
    }

    /// Frames of the crossfade into the prepared next track, if it should start now:
    /// the current track has at most that much output left (§8.1: automatic
    /// transitions only, the player sets the length per track).
    fn crossfade_due(&self) -> Option<u64> {
        let (Some(cur), Some(fmt)) = (self.cur.as_ref(), self.fmt) else {
            return None;
        };
        let Next::Ready(_, s, ..) = &self.next else {
            return None;
        };
        if s.xfade_ms == 0 || cur.eof {
            return None;
        }
        let want = u64::from(s.xfade_ms) * u64::from(fmt.rate) / 1000;
        let left_src = cur.end_frame?.saturating_sub(cur.frame);
        let left = (left_src as f64 * f64::from(fmt.rate)
            / f64::from(cur.spec.rate.max(1))
            / f64::from(self.dsp.speed())) as u64;
        (left > 0 && left <= want).then_some(left)
    }

    /// Starts decoding the next track while the current one fades out over `total`
    /// output frames.
    fn start_crossfade(&mut self, total: u64) {
        let Some(fmt) = self.fmt else {
            return;
        };
        if self.cur.is_none() || self.run.is_none() {
            return;
        }
        let Next::Ready(t, s, dec, frame) = std::mem::replace(&mut self.next, Next::None) else {
            return;
        };
        let boundary = self.produced_end();
        let stream = Stream::new(t, s, dec, frame);
        let run = match Run::new(&stream.spec, fmt, boundary, &self.dsp) {
            Ok(r) => r,
            Err(reason) => {
                self.next = Next::Failed(t);
                self.emit(Event::Error { token: t, reason });
                return;
            }
        };
        let (Some(old), Some(old_run)) = (self.cur.take(), self.run.replace(run)) else {
            return;
        };
        self.fading = Some(Fading {
            stream: old,
            run: old_run,
            buf: Vec::new(),
            off: 0,
            pos: 0,
            total,
            done: false,
        });
        self.begin(stream, boundary);
    }

    /// Makes `stream` the current one, audible from ring frame `boundary`.
    fn begin(&mut self, stream: Stream, boundary: u64) {
        if let (Some(ring), Some(markers)) = (self.ring.as_ref(), self.markers.as_ref()) {
            markers.push(Marker {
                frame: boundary,
                token: stream.token,
                pos_ms: stream.pos_ms(stream.frame),
                kind: MarkerKind::Start,
                epoch: ring.epoch(),
                speed: self.dsp.speed(),
            });
        }
        let e = Event::Opened {
            token: stream.token,
            spec: stream.spec.clone(),
            duration_ms: stream.duration_ms(),
        };
        self.cur = Some(stream);
        self.announce_source();
        self.emit(e);
    }

    fn at_eof(&mut self) {
        // An incoming track shorter than its crossfade ends the fade with it.
        self.fading = None;
        let next = std::mem::replace(&mut self.next, Next::None);
        match next {
            Next::Ready(t, s, dec, frame)
                if self.exclusive && self.open_hint != Some(hint_key(dec.spec())) =>
            {
                self.next = Next::Ready(t, s, dec, frame);
                self.drain_then_reopen();
            }
            Next::Ready(t, s, dec, frame) => {
                self.draining = None;
                self.transition(t, s, dec, frame)
            }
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
        let Self {
            run, outbuf, bufs, ..
        } = self;
        let Some(run) = run.as_mut() else {
            return self
                .ring
                .as_ref()
                .map(|r| r.write_pos() / r.channels() as u64)
                .unwrap_or(0);
        };
        run.flush_into(&mut bufs.stretched, outbuf);
        run.base + run.out_frames()
    }

    /// Exclusive mode, next track in another format (§8.1: the device takes each
    /// file's own format): the current track plays out, the device reopens in the
    /// next track's format and the next track starts there (no gapless join).
    fn drain_then_reopen(&mut self) {
        let end = match self.draining {
            Some(end) => end,
            None => {
                let end = self.end_run();
                self.run = None;
                self.draining = Some(end);
                end
            }
        };
        if !self.push_pending() {
            return;
        }
        let Some(ring) = self.ring.as_ref() else {
            return;
        };
        if ring.read_pos() < end * ring.channels() as u64 {
            return;
        }
        self.draining = None;
        self.eof_since = None;
        let Next::Ready(t, s, dec, frame) = std::mem::replace(&mut self.next, Next::None) else {
            return;
        };
        let stream = Stream::new(t, s, dec, frame);
        self.cur = None;
        let fmt = match self.open_output(&stream.spec, true) {
            Ok(f) => f,
            Err(reason) => {
                self.emit(Event::DeviceError { reason });
                return;
            }
        };
        let Some(ring) = self.ring.as_ref() else {
            return;
        };
        let base = ring.write_pos() / ring.channels() as u64;
        match Run::new(&stream.spec, fmt, base, &self.dsp) {
            Ok(r) => self.run = Some(r),
            Err(reason) => {
                self.emit(Event::Error { token: t, reason });
                return;
            }
        }
        self.begin(stream, base);
        self.shared.wake.set();
    }

    fn finish(&mut self) {
        self.eof_since = None;
        self.draining = None;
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
                speed: self.dsp.speed(),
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
            match Run::new(&stream.spec, fmt, end, &self.dsp) {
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
        self.begin(stream, boundary);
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
    /// Pause/stop/skip fades (§8.1).
    fader: Fader,
    /// Stop requested: fading out, then closing.
    closing: bool,
    /// Paused since the device last started (the next start fades in).
    was_paused: bool,
    /// Silent frames written since a fade-out finished (the device drains them).
    drained: u64,
    /// Ring frame right after the last real frame written to the device.
    tail: u64,
    /// Real (non-silence) frames written since the last device reset.
    real: u64,
    /// Silent frames queued behind the last real frame (underruns, the end of the
    /// last track): not audio still to be heard.
    silence: u64,
    epoch: u64,
    current: Option<Marker>,
    /// The open device is in exclusive mode, opened for a source of this
    /// (rate, channels, bits).
    exclusive: bool,
    open_hint: Option<(u32, u16, u32)>,
    /// Bit depth of the playing source and whether DSP changes its samples; the
    /// volume they were last announced with.
    source: (u32, bool),
    source_vol: u32,
}

/// Accounts a device write of `written` frames: `real` ring frames, then silence.
fn wrote(tail: &mut u64, total: &mut u64, silence: &mut u64, real: u64, written: u64) {
    *tail += real;
    *total += real;
    *silence = if real > 0 {
        written.saturating_sub(real)
    } else {
        *silence + written
    };
}

/// Position after `frames` output frames at `speed` (exact integers at 1.00×).
fn advance_ms(frames: u64, rate: u64, speed: f32) -> u64 {
    if speed == 1.0 || !speed.is_finite() {
        frames * 1000 / rate.max(1)
    } else {
        (frames as f64 * 1000.0 * f64::from(speed) / rate.max(1) as f64) as u64
    }
}

fn audio_main(kind: OutputKind, shared: Arc<Shared>, rx: Receiver<ACmd>, events: Sender<Event>) {
    let _com = ComGuard::mta();
    let _mmcss = crate::sys::wasapi::pro_audio_thread();
    let mut a = AudioThread {
        kind,
        vol: VolumeRamp::new(48000, 2, VOLUME_RAMP_MS),
        vol_bits: f32::NAN.to_bits(),
        fader: Fader::new(48000, 2),
        closing: false,
        was_paused: false,
        drained: 0,
        shared,
        events,
        out: None,
        ring: None,
        markers: None,
        started: false,
        tail: 0,
        real: 0,
        silence: 0,
        epoch: 0,
        current: None,
        exclusive: false,
        open_hint: None,
        source: (0, true),
        source_vol: f32::NAN.to_bits(),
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
            ACmd::Open { hint, drain, reply } => {
                // A new track during the stop fade: the skip fade takes over.
                self.closing = false;
                let key = hint.map(|h| (h.rate, h.channels, h.bits));
                if self.out.is_some() && self.kind.is_exclusive() && self.open_hint != key {
                    // Exclusive mode follows the source format (§8.1).
                    if drain {
                        self.drain();
                    }
                    self.close();
                }
                if self.out.is_none() {
                    if let Err(e) = self.open_device(hint) {
                        let _ = reply.send(Err(e));
                        return;
                    }
                    self.open_hint = key;
                }
                if let Some(o) = self.out.as_ref() {
                    let _ = reply.send(Ok((o.format(), self.exclusive)));
                }
            }
            ACmd::Kind(kind) => {
                self.close();
                self.kind = kind;
                self.open_hint = None;
                self.exclusive = false;
            }
            ACmd::Source { bits, processed } => {
                self.source = (bits, processed);
                self.apply_source();
            }
            ACmd::Attach(r, m) => {
                self.tail = r.read_pos() / r.channels() as u64;
                self.real = 0;
                self.silence = 0;
                self.epoch = r.consumer_epoch();
                self.ring = Some(r);
                self.markers = Some(m);
                self.current = None;
            }
            ACmd::Close => {
                self.closing = false;
                self.close();
            }
            ACmd::FadeClose => {
                let fade = self.shared.fade_ms.load(Ordering::Relaxed) > 0;
                let paused = self.shared.paused.load(Ordering::Relaxed);
                if self.out.is_some() && self.started && fade && !paused {
                    self.closing = true;
                } else {
                    self.finish_close();
                }
            }
            ACmd::Shutdown => {}
        }
    }

    /// Opens the configured device: exclusive mode in the source's format, falling
    /// back to shared mode; a missing chosen device falls back to the default device
    /// (§8.1). Either fallback is reported with the new format.
    fn open_device(&mut self, hint: Option<StreamHint>) -> Result<(), String> {
        let (o, warning) = match self.kind.open_or_shared(hint) {
            Ok((o, w)) => (o, w.map(|e| e.message)),
            Err(e) => match &self.kind {
                OutputKind::Wasapi {
                    buffer_ms,
                    device: Some(_),
                    exclusive,
                } if e.device_lost => {
                    let default = OutputKind::Wasapi {
                        buffer_ms: *buffer_ms,
                        device: None,
                        exclusive: *exclusive,
                    };
                    let (o, _) = default.open_or_shared(hint).map_err(|e| e.message)?;
                    (o, Some(DEVICE_MISSING.to_string()))
                }
                _ => return Err(e.message),
            },
        };
        let f = o.format();
        self.vol.set_format(f.rate, f.channels as usize);
        self.fader.set_format(f.rate, f.channels as usize);
        self.fader.reset();
        self.vol_bits = f32::NAN.to_bits();
        let device = o.device_format();
        self.exclusive = device.exclusive;
        self.out = Some(o);
        self.started = false;
        self.real = 0;
        self.silence = 0;
        if let Some(r) = self.ring.as_ref() {
            self.tail = r.read_pos() / r.channels() as u64;
        }
        self.apply_source();
        let _ = self.events.send(Event::Output { device, warning });
        (self.shared.notify)();
        Ok(())
    }

    /// Announces the source to the device: unity volume keeps unprocessed audio
    /// undithered (bit-perfect), anything else counts as processed.
    fn apply_source(&mut self) {
        let vol = self.shared.volume.load(Ordering::Relaxed);
        self.source_vol = vol;
        let processed = self.source.1 || f32::from_bits(vol) != 0.0;
        if let Some(o) = self.out.as_mut() {
            o.set_source(self.source.0, processed);
        }
    }

    /// Lets the device play what it holds, feeding silence behind it (an exclusive
    /// device would otherwise repeat its buffer).
    fn drain(&mut self) {
        let Some(o) = self.out.as_mut() else {
            return;
        };
        if !self.started || o.lossless() {
            return;
        }
        let ch = o.format().channels.max(1) as u64;
        let deadline = Instant::now() + Duration::from_millis(1000);
        let mut zeros = 0u64;
        while Instant::now() < deadline {
            let Ok(pad) = o.padding() else {
                return;
            };
            if u64::from(pad) <= zeros {
                return;
            }
            let free = o.buffer_frames().saturating_sub(pad);
            if free > 0 {
                let written = o.write(free, &mut |buf| {
                    buf.fill(0.0);
                    zeros += buf.len() as u64 / ch;
                });
                if written.is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(2));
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
        self.fader.reset();
        self.drained = 0;
    }

    /// End of a stop: the device closes and what the ring still holds is dropped.
    fn finish_close(&mut self) {
        self.close();
        self.closing = false;
        self.was_paused = false;
        if let Some(r) = self.ring.as_ref() {
            r.discard();
        }
        if let Some(m) = self.markers.as_ref() {
            while m.peek().is_some() {
                m.pop();
            }
        }
    }

    fn device_error(&mut self, reason: String) {
        let _ = self.events.send(Event::DeviceError { reason });
        (self.shared.notify)();
        self.close();
    }

    fn cycle(&mut self) {
        // README §19: the render cycle never allocates (counted in debug builds;
        // `tests/audio_no_alloc.rs`). A device error's report is outside the zone.
        let rendered = {
            let _zone = crate::sys::alloc::no_alloc_zone();
            if self.shared.volume.load(Ordering::Relaxed) != self.source_vol {
                self.apply_source();
            }
            self.render()
        };
        if let Err(e) = rendered {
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
        let fade_ms = self.shared.fade_ms.load(Ordering::Relaxed).min(MAX_FADE_MS);
        let paused = self.shared.paused.load(Ordering::Relaxed);
        self.was_paused |= paused;
        if let Some(skip) = ring.pending_skip() {
            let skip_ms = fade_ms.min(SKIP_FADE_MS);
            if self.started
                && !paused
                && !self.closing
                && skip_ms > 0
                && self.fader.state() != FadeState::Silent
            {
                // Manual skip / seek while playing (§8.1): fade out the old audio that
                // follows the device's queue; the new audio then plays right behind it.
                if self.fader.state() != FadeState::FadingOut {
                    self.fader.fade_out(skip_ms);
                }
                let pad = out.padding().map_err(|e| e.message)?;
                let free = out.buffer_frames().saturating_sub(pad);
                let old = (skip.saturating_sub(ring.read_pos()) / ch) as u32;
                let frames = if out.lossless() { free.min(old) } else { free };
                if frames > 0 {
                    let (mut real, mut written) = (0u64, 0u64);
                    let (fader, vol) = (&mut self.fader, &mut self.vol);
                    out.write(frames, &mut |buf| {
                        let n = ring.pop_until(buf, skip);
                        real = n as u64 / ch;
                        written = buf.len() as u64 / ch;
                        buf[n..].fill(0.0);
                        fader.process(buf);
                        vol.process(buf);
                    })
                    .map_err(|e| e.message)?;
                    wrote(
                        &mut self.tail,
                        &mut self.real,
                        &mut self.silence,
                        real,
                        written,
                    );
                }
                if self.fader.state() != FadeState::Silent && ring.read_pos() < skip {
                    return Ok(());
                }
                let (pos, e) = ring.take_skip().unwrap_or((skip, ring.consumer_epoch()));
                // What the device still plays is the faded old audio: not counted as
                // real, so the new position starts once it has drained.
                self.tail = pos / ch;
                self.real = 0;
                self.silence = 0;
                self.current = None;
                self.epoch = e;
                self.fader.reset();
            } else if let Some((pos, e)) = ring.take_skip() {
                // Paused or no fade: drop what the device still holds.
                if self.started {
                    out.stop().map_err(|e| e.message)?;
                    self.started = false;
                }
                out.reset().map_err(|e| e.message)?;
                self.tail = pos / ch;
                self.real = 0;
                self.silence = 0;
                self.current = None;
                self.epoch = e;
                self.drained = 0;
                if !paused && self.fader.state() != FadeState::Silent {
                    self.fader.reset();
                }
            }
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
        if self.closing && out.lossless() && ring.available() == 0 {
            // The decoder stopped and a capture output cannot pad: the fade ends here.
            self.fader.set_silent();
        }
        // Pause / stop: fade out, let the device play the fade, then stop it.
        let stopping = paused || self.closing;
        if stopping && self.started {
            let faded = self.fader.state() == FadeState::Silent;
            let drained = faded
                && (out.lossless()
                    || u64::from(out.padding().map_err(|e| e.message)?) <= self.drained);
            if fade_ms == 0 || drained {
                out.stop().map_err(|e| e.message)?;
                self.started = false;
                if faded {
                    out.reset().map_err(|e| e.message)?;
                    self.real = 0;
                    self.silence = 0;
                }
            } else if !matches!(self.fader.state(), FadeState::FadingOut | FadeState::Silent) {
                self.fader.fade_out(fade_ms);
                self.drained = 0;
            }
        }
        if self.closing && !self.started {
            self.finish_close();
            return Ok(());
        }
        if !stopping {
            if !self.started {
                // Resuming after a pause fades in; a fresh start plays at once.
                if self.was_paused && fade_ms > 0 {
                    if self.fader.state() != FadeState::Silent {
                        self.fader.set_silent();
                    }
                    self.fader.fade_in(fade_ms);
                } else {
                    self.fader.reset();
                }
                self.was_paused = false;
                self.drained = 0;
            } else if matches!(self.fader.state(), FadeState::FadingOut | FadeState::Silent) {
                // Resumed during the pause fade: back up from the current level.
                if fade_ms > 0 {
                    self.fader.fade_in(fade_ms);
                } else {
                    self.fader.reset();
                }
                self.was_paused = false;
            }
        }
        if !stopping || self.started {
            let pad = out.padding().map_err(|e| e.message)?;
            let free = out.buffer_frames().saturating_sub(pad);
            if free > 0 && self.fader.state() == FadeState::Silent {
                // Faded out: silence until the device has played the fade.
                if !out.lossless() {
                    let mut written = 0u64;
                    out.write(free, &mut |buf| {
                        buf.fill(0.0);
                        written = buf.len() as u64 / ch;
                    })
                    .map_err(|e| e.message)?;
                    self.drained += written;
                    self.silence += written;
                }
            } else if free > 0 {
                let avail = (ring.available() as u64 / ch) as u32;
                let frames = if out.lossless() {
                    free.min(avail)
                } else {
                    free
                };
                if frames > 0 {
                    let (mut real, mut written) = (0u64, 0u64);
                    let (fader, vol) = (&mut self.fader, &mut self.vol);
                    out.write(frames, &mut |buf| {
                        let n = ring.pop(buf);
                        real = n as u64 / ch;
                        written = buf.len() as u64 / ch;
                        buf[n..].fill(0.0);
                        fader.process(buf);
                        vol.process(buf);
                    })
                    .map_err(|e| e.message)?;
                    wrote(
                        &mut self.tail,
                        &mut self.real,
                        &mut self.silence,
                        real,
                        written,
                    );
                }
            }
            if !self.started {
                out.start().map_err(|e| e.message)?;
                self.started = true;
            }
        }
        let pad = u64::from(out.padding().map_err(|e| e.message)?);
        // Silence queued behind the last real frame is not audio still to come.
        let heard = self.tail - pad.saturating_sub(self.silence).min(self.real);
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
                        let ms =
                            c.pos_ms + advance_ms(m.frame.saturating_sub(c.frame), rate, c.speed);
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
            let ms = c.pos_ms + advance_ms(heard.saturating_sub(c.frame), rate, c.speed);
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
        let _zone = crate::sys::alloc::no_alloc_zone();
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
