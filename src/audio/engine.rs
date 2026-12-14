//! Playback engine (README §5.1, §8.1).
//!
//! Threads:
//! * **decode** — opens tracks and runs the chain of §8.1: decoder → (CUE region) →
//!   channel map → ReplayGain → DSP chain (Faz 33, [`chain`](super::dsp::chain): the
//!   user-ordered equalizer, parametric equalizer, crossfeed and convolver; by default
//!   equalizer → parametric equalizer → crossfeed) → speed (WSOLA) → resampler →
//!   crossfade mixer, then writes into a lock-free [`Ring`]. Track boundaries and seek targets are [`Marker`]s with their
//!   frame index in the ring, so a gapless transition is just the next track's samples
//!   following the last ones of the previous track; a run (resampler, equalizers,
//!   crossfeed, stretcher) continues across tracks with the same format. A crossfade
//!   decodes the outgoing track alongside the incoming one for the fade's length and
//!   mixes both (equal power).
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
//! With every stage neutral (gain 1, both equalizers off or flat, crossfeed and
//! convolver off, speed 1.00×, no crossfade, fades idle, volume 0 dB), or an empty
//! chain, the samples reach the output untouched. The parametric equalizer, the
//! crossfeed (Faz 26) and the convolver fade in and out on their own; a run drops them
//! once they are switched off and their fade has ended.
//!
//! The convolver's kernels (its impulse response prepared for a source rate) are made
//! on the `lorem-convolver` thread ([`KernelService`]); the decode thread asks for the
//! next track's rate when it is prefetched, waits a little for a missing kernel when a
//! run starts, and otherwise passes the samples through until the kernel arrives
//! (`Cmd::KernelReady`), then fades it in. The convolver adds no latency.
//!
//! A-B loop (Faz 43): [`Backend::set_loop`] makes the decode thread go back from B to
//! A of the playing track in the decoder path, so the loop runs through the whole
//! chain (CUE region, ReplayGain, DSP, speed, resampler) like the music it repeats:
//! each pass is exactly B − A source frames, and the seam is a short crossfade of the
//! frames after B into the frames from A, so the jump does not click.
//!
//! DSD (Faz 27): a DSD file is converted to PCM ([`DsdOutput::Pcm`], the default) or,
//! with [`DsdOutput::Dop`] on an exclusive-mode output whose device takes the DoP rate,
//! sent as DoP: a [`DopDecoder`] delivers payload samples, the run only copies them (no
//! ReplayGain, equalizers, crossfeed, speed, resampling or crossfade), the audio thread
//! bypasses fades and volume (mute sends idle) and the device packs them under DoP
//! markers.
//! Anything else (DoP off, shared mode, a rate DoP lacks, a device refusing the DoP
//! format) plays the track as PCM; the reason comes once as `DoP unavailable: <reason>`
//! in [`Event::Output`] and [`Backend::dsd_path`] tells how each DSD track plays.
//!
//! The UI talks to the engine through [`Backend`]; it is woken by the notifier and
//! then calls [`Backend::poll`].

use super::decoder::stream::{self, Cancel, StreamDecoder, StreamOpener, WinHttpOpener};
use super::decoder::{self, DecodeError, Decoder, Spec};
use super::dop::{self, DopDecoder, DsdOutput, DsdPath, DsdProbe};
use super::dsp::chain::{Chain, Effect, DEFAULT_CHAIN};
use super::dsp::channels::ChannelMap;
use super::dsp::convolver::{ConvolverSettings, Kernel, KernelService};
use super::dsp::crossfeed::CrossfeedSettings;
use super::dsp::declick::DeclickSettings;
use super::dsp::dehum::DehumSettings;
use super::dsp::eq::BAND_COUNT;
use super::dsp::gain::{FadeState, Fader, VolumeRamp, MAX_FADE_MS, SKIP_FADE_MS, VOLUME_RAMP_MS};
use super::dsp::peq::PeqSettings;
use super::dsp::resample::Resampler;
use super::dsp::speed::{TimeStretch, MAX_SPEED, MIN_SPEED, SPEED_STEP};
use super::output::{DeviceFormat, OutFormat, Output, OutputKind, StreamHint};
use super::ring::{Marker, MarkerKind, Markers, Ring};
use super::tap::{Tap, TapOutput};
use super::vst3::PluginRef;
use crate::sys::com::ComGuard;
use crate::sys::sync::Event as WakeEvent;
use std::collections::VecDeque;
use std::f64::consts::{FRAC_PI_2, PI};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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
#[derive(Clone, Debug, PartialEq)]
pub struct Dsp {
    pub eq_enabled: bool,
    pub eq_preamp_db: f32,
    pub eq_bands_db: [f32; BAND_COUNT],
    /// Parametric equalizer (Faz 26): headphone correction profiles and hand-made
    /// bands, after the graphic equalizer.
    pub peq: PeqSettings,
    /// Headphone crossfeed (Faz 26), after the parametric equalizer; only a stereo
    /// output is processed.
    pub crossfeed: CrossfeedSettings,
    /// Convolver (Faz 33): an impulse response, prepared per source rate.
    pub convolver: ConvolverSettings,
    /// Click removal (Faz 48): off by default and not in the default chain.
    pub declick: DeclickSettings,
    /// Hum and rumble removal (Faz 48): off by default and not in the default chain.
    pub dehum: DehumSettings,
    /// The effects in processing order (Faz 33); one missing from it does not run
    /// whatever its own settings say.
    pub chain: Vec<Effect>,
    /// The VST3 plugins of the chain (Faz 38): their slots on the plugin host and
    /// their switches. A plugin stage of `chain` without an entry here does not run.
    pub plugins: Vec<PluginRef>,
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
            peq: PeqSettings::default(),
            crossfeed: CrossfeedSettings::default(),
            convolver: ConvolverSettings::default(),
            declick: DeclickSettings::default(),
            dehum: DehumSettings::default(),
            chain: DEFAULT_CHAIN.to_vec(),
            plugins: Vec::new(),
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

    /// The parametric equalizer changes the signal (enabled and not flat).
    pub fn peq_active(&self) -> bool {
        !self.peq.is_flat()
    }

    /// The crossfeed is on (it works on stereo outputs only).
    pub fn crossfeed_active(&self) -> bool {
        self.crossfeed.enabled
    }

    /// `e` is in the chain.
    pub fn in_chain(&self, e: Effect) -> bool {
        self.chain.contains(&e)
    }

    /// The convolver is on, has an impulse response and is in the chain.
    pub fn convolver_active(&self) -> bool {
        self.convolver.is_active() && self.in_chain(Effect::Convolver)
    }

    /// Click removal is switched on (it runs if the chain has it).
    pub fn declick_active(&self) -> bool {
        self.declick.enabled
    }

    /// Hum removal is switched on (it runs if the chain has it).
    pub fn dehum_active(&self) -> bool {
        self.dehum.enabled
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
    /// DSD output (Faz 27): PCM conversion or DoP where the output allows it. Applies
    /// to the tracks opened from now on (a prepared next track is opened again); replay
    /// the current track at its position to switch it at once.
    fn set_dsd_output(&mut self, _mode: DsdOutput) {}
    /// How DSD track `token` plays (DoP or PCM conversion, and why not DoP), known from
    /// its `Event::Opened` on; `None` for other tracks and long-gone tokens.
    fn dsd_path(&self, _token: u64) -> Option<DsdPath> {
        None
    }
    /// The copy of what reaches the device, for the visualization panels (Faz 32);
    /// `None` without a device.
    fn tap(&self) -> Option<Arc<Tap>> {
        None
    }
    /// A-B loop of the playing track `token` (Faz 43): `Some((a_ms, b_ms))`, from
    /// the start of the track (its CUE region), repeats A..B without a gap until
    /// `None` ends it; a new track never inherits it. Spans shorter than
    /// [`MIN_LOOP_MS`] and DoP tracks are ignored.
    fn set_loop(&mut self, _token: u64, _span: Option<(u64, u64)>) {}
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
/// DSD paths kept for [`Backend::dsd_path`].
const DSD_PATHS: usize = 16;
/// The shortest A-B loop the engine plays (Faz 43).
pub const MIN_LOOP_MS: u64 = 100;
/// Length of the crossfade at the A-B loop's seam (shorter for loops under 40 ms ×
/// 4): long enough not to click, short enough to keep A and B sharp.
pub const LOOP_XFADE_MS: u64 = 10;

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
    /// Audio CD drives (Faz 39): `cdda://` tracks play only when set
    /// ([`Engine::set_cd_access`]).
    cd: Mutex<Option<Arc<crate::cd::access::CdAccess>>>,
    /// [`DsdOutput::Dop`] chosen (set by the decode thread, in command order).
    dsd_dop: AtomicBool,
    /// The configured output tries exclusive mode (DoP needs it).
    exclusive_kind: AtomicBool,
    /// The configured output keeps its channels whatever the source (ASIO, Faz 34):
    /// only rate and DoP reopen it ([`open_key`]).
    fixed_layout: AtomicBool,
    /// DoP streams the device refused since the last play, output or DSD-mode change,
    /// as (DoP rate, channels, reason): tracks of that format play as PCM meanwhile.
    refused: Mutex<Vec<(u32, u16, &'static str)>>,
    /// How the latest DSD tracks play, newest last ([`Backend::dsd_path`]).
    dsd_paths: Mutex<VecDeque<DsdPath>>,
    /// Every device write is copied here (Faz 32, [`TapOutput`]).
    tap: Arc<Tap>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn opener(&self) -> Arc<dyn StreamOpener> {
        let mut opener = lock(&self.opener);
        Arc::clone(opener.get_or_insert_with(|| Arc::new(WinHttpOpener::new())))
    }

    /// DoP or PCM conversion for a DSD file of `p` under the current settings.
    fn dsd_plan(&self, p: DsdProbe) -> DsdPlan {
        if !self.dsd_dop.load(Ordering::SeqCst) {
            return DsdPlan {
                probe: p,
                dop: false,
                fallback: None,
            };
        }
        let fallback = match dop::dop_rate(p.dsd_rate) {
            None => Some(dop::REASON_RATE),
            Some(_) if !self.exclusive_kind.load(Ordering::SeqCst) => Some(dop::REASON_SHARED),
            Some(rate) => lock(&self.refused)
                .iter()
                .find(|r| (r.0, r.1) == (rate, p.channels))
                .map(|r| r.2),
        };
        DsdPlan {
            probe: p,
            dop: fallback.is_none(),
            fallback,
        }
    }

    /// The device refused DoP at `rate` / `channels`: such tracks play as PCM for now.
    fn refuse(&self, rate: u32, channels: u16, reason: &'static str) {
        let mut refused = lock(&self.refused);
        refused.retain(|r| (r.0, r.1) != (rate, channels));
        refused.push((rate, channels, reason));
    }

    fn record_path(&self, path: DsdPath) {
        let mut paths = lock(&self.dsd_paths);
        paths.retain(|p| p.token != path.token);
        if paths.len() >= DSD_PATHS {
            paths.pop_front();
        }
        paths.push_back(path);
    }
}

/// How a DSD source plays (Faz 27), decided when it is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DsdPlan {
    probe: DsdProbe,
    /// DoP (a [`DopDecoder`]); otherwise PCM conversion.
    dop: bool,
    /// Why not DoP although DoP output is on.
    fallback: Option<&'static str>,
}

/// A source opened for playback: its decoder, the source frame it starts at and, for a
/// DSD file, how it plays.
struct Prepared {
    dec: Box<dyn Decoder>,
    frame: u64,
    dsd: Option<DsdPlan>,
}

impl Prepared {
    fn dop(&self) -> bool {
        self.dsd.is_some_and(|d| d.dop)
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
        result: Result<Prepared, DecodeError>,
    },
    Gain {
        token: u64,
        gain: f32,
    },
    Dsp(Dsp),
    /// The convolver thread finished a kernel.
    KernelReady,
    Output(OutputKind),
    DsdOutput(DsdOutput),
    Loop {
        token: u64,
        span: Option<(u64, u64)>,
    },
    Shutdown,
}

/// How long a starting run waits for its convolver kernel (a new rate) before it
/// starts without it (the kernel then fades in when it arrives).
const KERNEL_WAIT: Duration = Duration::from_millis(1500);

/// The convolver's kernel for a run at `rate`, if it is ready (otherwise it is asked
/// for); none when the convolver is off or for DoP.
fn kernel_for(kernels: &mut KernelService, dsp: &Dsp, rate: u32, dop: bool) -> Option<Arc<Kernel>> {
    let ir = dsp
        .convolver
        .ir
        .as_ref()
        .filter(|_| !dop && dsp.convolver_active())?;
    kernels.get(ir, rate, dsp.convolver.align)
}

/// Like [`kernel_for`] for a starting run: waits up to [`KERNEL_WAIT`].
fn start_kernel(
    kernels: &mut KernelService,
    dsp: &Dsp,
    rate: u32,
    dop: bool,
) -> Option<Arc<Kernel>> {
    let ir = dsp
        .convolver
        .ir
        .as_ref()
        .filter(|_| !dop && dsp.convolver_active())?;
    kernels.wait(ir, rate, dsp.convolver.align, KERNEL_WAIT)
}

/// Why the audio thread did not open the device.
#[derive(Debug)]
enum OpenFail {
    /// The device failed (for `Event::DeviceError`).
    Device(String),
    /// The device does not take the DoP stream: the reason (PCM conversion follows).
    Dop(&'static str),
}

/// Engine format of the open device and what the device receives.
type Opened = Result<(OutFormat, DeviceFormat), OpenFail>;

enum ACmd {
    /// Opens the device (exclusive mode: in the format of `hint`, reopening when the
    /// open one was made for another format; `drain` lets it play out first). `dop`: a
    /// DoP stream at exactly `hint`'s rate, or nothing.
    Open {
        hint: Option<StreamHint>,
        drain: bool,
        dop: bool,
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
            cd: Mutex::new(None),
            dsd_dop: AtomicBool::new(false),
            exclusive_kind: AtomicBool::new(kind.is_exclusive()),
            fixed_layout: AtomicBool::new(kind.fixed_layout()),
            refused: Mutex::new(Vec::new()),
            dsd_paths: Mutex::new(VecDeque::new()),
            tap: Arc::new(Tap::new()),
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
            let back = tx.clone();
            let kernels = KernelService::new(Box::new(move || {
                let _ = back.send(Cmd::KernelReady);
            }));
            let d = DecodeThread::new(rx, atx, shared, etx, jtx, kernels);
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
        *lock(&self.shared.opener) = Some(opener);
    }

    /// Plays `cdda://` tracks from `access`'s drives (Faz 39; a mock in tests).
    pub fn set_cd_access(&mut self, access: Arc<crate::cd::access::CdAccess>) {
        *lock(&self.shared.cd) = Some(access);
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

    fn set_dsd_output(&mut self, mode: DsdOutput) {
        self.shared.pending.send();
        let _ = self.tx.send(Cmd::DsdOutput(mode));
    }

    fn dsd_path(&self, token: u64) -> Option<DsdPath> {
        lock(&self.shared.dsd_paths)
            .iter()
            .rev()
            .find(|p| p.token == token)
            .cloned()
    }

    fn tap(&self) -> Option<Arc<Tap>> {
        Some(Arc::clone(&self.shared.tap))
    }

    fn set_loop(&mut self, token: u64, span: Option<(u64, u64)>) {
        let _ = self.tx.send(Cmd::Loop { token, span });
    }
}

// ---- prefetch thread ----------------------------------------------------------

/// Opens `src` at `start_ms` from the start of the file. A stream starts live (no
/// position); its waits while opening end once `cancel` fires, later reads once a
/// command is pending for the decode thread. A DSD file opens for DoP or for PCM
/// conversion as the settings say ([`Shared::dsd_plan`]).
fn open_source(
    shared: &Shared,
    src: &Source,
    start_ms: u64,
    cancel: Cancel,
) -> Result<Prepared, DecodeError> {
    if let Some(url) = src.path.to_str().filter(|p| stream::is_url(p)) {
        let mut d = StreamDecoder::open(url, shared.opener(), cancel)?;
        d.set_cancel(while_idle(&shared.pending));
        return Ok(Prepared {
            dec: Box::new(d),
            frame: 0,
            dsd: None,
        });
    }
    if let Some(p) = src.path.to_str().filter(|p| crate::cd::uri::is_cdda(p)) {
        return open_cd(shared, p, start_ms);
    }
    let dsd = dop::probe(&src.path).map(|p| shared.dsd_plan(p));
    let mut dec: Box<dyn Decoder> = match dsd {
        Some(plan) if plan.dop => Box::new(DopDecoder::open(&src.path)?),
        _ => decoder::open(&src.path)?,
    };
    let frame = if start_ms > 0 { dec.seek(start_ms)? } else { 0 };
    Ok(Prepared { dec, frame, dsd })
}

/// An audio CD track (Faz 39): read ahead on a thread of its own; a wait for
/// the drive gives up when a command is pending.
fn open_cd(shared: &Shared, location: &str, start_ms: u64) -> Result<Prepared, DecodeError> {
    let access = lock(&shared.cd)
        .clone()
        .ok_or_else(|| DecodeError::new(crate::t!("cd.error.unavailable")))?;
    let uri = crate::cd::uri::parse(location)
        .ok_or_else(|| DecodeError::new(crate::t!("cd.error.location")))?;
    let mut dec = access
        .open_track(&uri)
        .map_err(|e| DecodeError::new(e.to_string()))?;
    dec.set_cancel(while_idle(&shared.pending));
    let frame = if start_ms > 0 { dec.seek(start_ms)? } else { 0 };
    Ok(Prepared {
        dec: Box::new(dec),
        frame,
        dsd: None,
    })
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
    /// A DSD file: how it plays.
    dsd: Option<DsdPlan>,
    /// The A-B loop (Faz 43).
    ab: Option<AbSpan>,
}

/// An A-B loop in source frames (Faz 43).
#[derive(Copy, Clone, Debug)]
struct AbSpan {
    /// File time of A: where the decoder seeks to.
    a_ms: u64,
    /// The loop's first frame.
    a: u64,
    /// The frame after its last one: the decoder goes back to A here.
    b: u64,
    /// Frames of the seam's crossfade.
    overlap: usize,
}

impl Stream {
    fn new(token: u64, src: Source, p: Prepared) -> Stream {
        let Prepared { dec, frame, dsd } = p;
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
            dsd,
            ab: None,
        }
    }

    /// Plays as DoP.
    fn dop(&self) -> bool {
        self.dsd.is_some_and(|d| d.dop)
    }

    /// How this DSD track plays, for [`Backend::dsd_path`].
    fn dsd_path(&self) -> Option<DsdPath> {
        let d = self.dsd?;
        Some(DsdPath {
            token: self.token,
            dsd_rate: d.probe.dsd_rate,
            channels: d.probe.channels,
            dop: d.dop,
            rate: self.spec.rate,
            fallback: d.fallback,
        })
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
    Ready(u64, Source, Prepared),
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
    /// The user-ordered effects (empty for DoP).
    chain: Chain,
    /// Present once the speed left 1.00× (at 1.00× it copies verbatim).
    stretch: Option<TimeStretch>,
    res: Option<Resampler>,
    /// Frames fed to the resampler (after the stretcher).
    in_frames: u64,
    /// Chain output frames still to drop: the chain's delay (click removal's
    /// look-ahead) at the start of the run or after a seek, so that the first
    /// output frame is the first input frame.
    skip: usize,
    /// Ring frame index of the run's first output frame.
    base: u64,
    /// DoP payload samples: copied to the output channels and nothing else (no gain,
    /// equalizers, crossfeed, speed or resampling).
    dop: bool,
}

impl Run {
    /// `kernel`: the convolver's kernel for the source rate, if it is ready.
    fn new(
        spec: &Spec,
        out: OutFormat,
        base: u64,
        dsp: &Dsp,
        dop: bool,
        kernel: Option<&Arc<Kernel>>,
    ) -> Result<Run, String> {
        let map = ChannelMap::new(
            spec.channels as usize,
            spec.mask,
            out.channels as usize,
            out.mask,
        );
        let res = if spec.rate == out.rate {
            None
        } else if dop {
            return Err("DoP device at another rate".into());
        } else {
            Some(Resampler::new(spec.rate, out.rate, out.channels as usize)?)
        };
        let out_channels = (out.channels as usize).max(1);
        // A run starts at the settings: no fade-in at the start of a track.
        let chain = if dop {
            Chain::empty(spec.rate, out_channels)
        } else {
            let mut c = Chain::new(spec.rate, out_channels, dsp, kernel);
            // Like the convolver's kernel, a plugin that is being prepared (for a
            // new rate) is waited for a while, so that the track starts with it.
            if c.wants_plugins() {
                c.start_plugins(super::vst3::START_WAIT);
            }
            c
        };
        let mut run = Run {
            rate: spec.rate,
            channels: spec.channels as usize,
            mask: spec.mask,
            out_channels,
            map,
            chain,
            stretch: None,
            res,
            in_frames: 0,
            skip: 0,
            base,
            dop,
        };
        run.skip = run.chain.latency();
        if !dop {
            run.set_speed(dsp);
        }
        Ok(run)
    }

    /// Follows the DSP settings (filter state survives gain changes); a DoP run has no
    /// DSP. The chain's stages fade to the new settings where they can (see
    /// [`Chain::configure`]; [`Chain::maintain`] drops them once silent).
    fn configure(&mut self, dsp: &Dsp, kernel: Option<&Arc<Kernel>>) {
        if self.dop {
            return;
        }
        self.chain.configure(dsp, kernel);
        self.set_speed(dsp);
    }

    fn set_speed(&mut self, dsp: &Dsp) {
        let (rate, ch) = (self.rate, self.out_channels);
        let speed = dsp.speed();
        if speed != 1.0 || self.stretch.is_some() {
            self.stretch
                .get_or_insert_with(|| TimeStretch::new(rate, ch))
                .set_speed(speed);
        }
    }

    /// Ends the run's output: the chain's delayed tail (its look-ahead filled with
    /// silence), the stretcher's and the resampler's buffered audio.
    fn flush_into(&mut self, scratch: &mut Vec<f32>, out: &mut Vec<f32>) {
        let ch = self.out_channels;
        let lag = self.chain.latency();
        if lag > 0 {
            let mut tail = vec![0.0f32; lag * ch];
            self.chain.process(&mut tail);
            let k = self.skip.min(lag);
            self.skip -= k;
            let tail = &tail[k * ch..];
            let data: &[f32] = match self.stretch.as_mut() {
                Some(ts) => {
                    scratch.clear();
                    ts.process(tail, scratch);
                    scratch
                }
                None => tail,
            };
            self.in_frames += (data.len() / ch) as u64;
            match self.res.as_mut() {
                Some(r) => r.process(data, out),
                None => out.extend_from_slice(data),
            }
        }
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

    fn matches(&self, spec: &Spec, dop: bool) -> bool {
        self.rate == spec.rate
            && self.channels == spec.channels as usize
            && self.mask == spec.mask
            && self.dop == dop
    }

    /// A stage changes the samples: an effect of the chain, resampling or remixing (a
    /// mono source copied to every channel stays untouched). Gain and speed are the
    /// caller's.
    fn processed(&self) -> bool {
        self.chain.processed()
            || self.res.is_some()
            || (!self.map.is_identity() && self.channels != 1)
    }

    /// Drops the chain's stages once they no longer change the samples (switched off
    /// or flat, fade over): the chain is bit-identical without them, and
    /// [`Run::processed`] says so.
    fn drop_idle(&mut self) {
        self.chain.maintain();
    }

    /// Output frames this run has produced (or will, once its tail is flushed).
    fn out_frames(&self) -> u64 {
        match &self.res {
            Some(r) => r.out_frames_for(self.in_frames),
            None => self.in_frames,
        }
    }

    /// Where the output of the input taken so far ends: [`Run::out_frames`] plus the
    /// frames the chain still holds (its delay, stretched with the speed). A gapless
    /// next track's first frame comes out there.
    fn end_frames(&self) -> u64 {
        let held = self.chain.latency().saturating_sub(self.skip) as f64;
        let held = match self.stretch.as_ref() {
            Some(ts) if !ts.is_bypass() => held / f64::from(ts.speed()),
            _ => held,
        };
        // Float-to-int `as` saturates; the value is small and non-negative.
        let frames = self.in_frames + held.round() as u64;
        match &self.res {
            Some(r) => r.out_frames_for(frames),
            None => frames,
        }
    }

    fn reset(&mut self, base: u64) {
        if let Some(r) = self.res.as_mut() {
            r.reset();
        }
        self.chain.reset();
        if let Some(ts) = self.stretch.as_mut() {
            ts.reset();
        }
        self.in_frames = 0;
        self.base = base;
        self.drop_idle();
        self.skip = self.chain.latency();
    }
}

/// Scratch buffers of the chain.
#[derive(Default)]
struct Bufs {
    input: Vec<f32>,
    mapped: Vec<f32>,
    stretched: Vec<f32>,
    /// The frames after B at an A-B loop's seam.
    tail: Vec<f32>,
}

/// Reads up to `out.len() / ch` frames with as many reads as it takes; the frames
/// read (fewer at the end of the stream or after an error).
fn read_frames(dec: &mut dyn Decoder, out: &mut [f32], ch: usize) -> usize {
    let want = out.len() / ch.max(1);
    let mut got = 0;
    while got < want {
        match dec.read(&mut out[got * ch..want * ch]) {
            Ok(n) if n > 0 => got += n,
            _ => break,
        }
    }
    got
}

/// Decodes up to one chunk of `s` through the chain (channel map → ReplayGain → DSP
/// chain → speed → resampler; a DoP run only maps channels) and appends the output; false at the end (`s.eof`) or when a stream
/// gave up waiting for data.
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
    // A-B loop: the chunk ends at B (the decode thread goes back to A there).
    if let Some(l) = s.ab {
        let left = l.b.saturating_sub(s.frame) as usize;
        if left > 0 {
            want = want.min(left);
        }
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
        // A-B loop (Faz 43): the file ends (or breaks off) before B, so the loop
        // ends there instead of the track.
        if let Some(l) = s.ab.as_mut() {
            let rate = u64::from(s.spec.rate.max(1));
            if s.frame >= l.a + MIN_LOOP_MS * rate / 1000 {
                l.b = s.frame;
                l.overlap = l.overlap.min(((l.b - l.a) / 4) as usize);
                return true;
            }
            s.ab = None;
        }
        s.eof = true;
        return false;
    }
    s.frame += n as u64;
    process(run, b, n, ch, s.src.gain, out);
    true
}

/// The chain after the decoder for `n` frames of `ch` channels in `b.input`
/// (ReplayGain `g` → channel map → … → resampler), appended to `out`.
fn process(run: &mut Run, b: &mut Bufs, n: usize, ch: usize, g: f32, out: &mut Vec<f32>) {
    let data: &mut [f32] = if run.map.is_identity() {
        &mut b.input[..n * ch]
    } else {
        b.mapped.clear();
        run.map.apply(&b.input[..n * ch], &mut b.mapped);
        &mut b.mapped[..]
    };
    if g != 1.0 && g.is_finite() && !run.dop {
        for x in data.iter_mut() {
            *x *= g;
        }
    }
    run.chain.process(data);
    run.drop_idle();
    // The chain's initial delay is not output (click removal's look-ahead).
    let data: &mut [f32] = if run.skip > 0 {
        let k = run.skip.min(data.len() / run.out_channels);
        run.skip -= k;
        &mut data[k * run.out_channels..]
    } else {
        data
    };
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
    /// The convolver's kernels (prepared on their own thread).
    kernels: KernelService,
    bufs: Bufs,
    outbuf: Vec<f32>,
    out_off: usize,
    eof_since: Option<Instant>,
    /// The open device is in exclusive mode (`dop`: packing DoP), opened for a source
    /// of this [`open_key`].
    exclusive: bool,
    dop: bool,
    open_hint: Option<OpenKey>,
    /// What the open device receives (for DoP fallback notices).
    device: Option<DeviceFormat>,
    /// Exclusive mode, next track in another format: ring frame where the current
    /// track ends; the device reopens once it has played out.
    draining: Option<u64>,
    /// The DoP fallback reason announced last (each is announced once until DoP plays
    /// or the settings change).
    notice_sent: Option<&'static str>,
}

/// What exclusive mode compares to decide whether the device must reopen: rate,
/// channels, bits and DoP.
type OpenKey = (u32, u16, u32, bool);

/// The [`OpenKey`] of a source; `fixed`: the device keeps its channels and converts
/// any bit depth itself (ASIO), so only rate and DoP count.
fn key_of(rate: u32, channels: u16, bits: u32, dop: bool, fixed: bool) -> OpenKey {
    if fixed {
        (rate, 0, 0, dop)
    } else {
        (rate, channels, bits, dop)
    }
}

fn open_key(s: &Spec, dop: bool, fixed: bool) -> OpenKey {
    key_of(s.rate, s.channels, u32::from(s.bits), dop, fixed)
}

impl DecodeThread {
    fn new(
        rx: Receiver<Cmd>,
        atx: Sender<ACmd>,
        shared: Arc<Shared>,
        events: Sender<Event>,
        jobs: Sender<Job>,
        kernels: KernelService,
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
            kernels,
            bufs: Bufs::default(),
            outbuf: Vec::new(),
            out_off: 0,
            eof_since: None,
            exclusive: false,
            dop: false,
            open_hint: None,
            device: None,
            draining: None,
            notice_sent: None,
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
            Cmd::KernelReady => self.kernel_ready(),
            Cmd::Output(kind) => {
                self.shared.pending.take();
                self.exclusive = false;
                self.dop = false;
                self.open_hint = None;
                self.device = None;
                self.shared
                    .exclusive_kind
                    .store(kind.is_exclusive(), Ordering::SeqCst);
                self.shared
                    .fixed_layout
                    .store(kind.fixed_layout(), Ordering::SeqCst);
                self.dsd_settings_changed();
                let _ = self.atx.send(ACmd::Kind(kind));
                self.shared.wake.set();
            }
            Cmd::DsdOutput(mode) => {
                self.shared.pending.take();
                self.shared
                    .dsd_dop
                    .store(mode == DsdOutput::Dop, Ordering::SeqCst);
                self.dsd_settings_changed();
            }
            Cmd::Loop { token, span } => self.set_loop(token, span),
            Cmd::Shutdown => return false,
        }
        true
    }

    /// The DSD mode or the output changed: refusals are forgotten, fallbacks are
    /// announced again and a prepared next DSD track made for the other path reopens.
    fn dsd_settings_changed(&mut self) {
        lock(&self.shared.refused).clear();
        self.notice_sent = None;
        if matches!(&self.next, Next::Ready(_, _, p) if self.stale(p)) {
            if let Next::Ready(t, s, _) = std::mem::replace(&mut self.next, Next::None) {
                self.next = Next::Wanted(t, s);
            }
        }
    }

    /// `p` is a DSD source opened for the path the settings no longer choose.
    fn stale(&self, p: &Prepared) -> bool {
        p.dsd
            .is_some_and(|d| self.shared.dsd_plan(d.probe).dop != d.dop)
    }

    /// Speed `s` plays at (DoP: always 1.00×).
    fn speed_of(&self, s: &Stream) -> f32 {
        if s.dop() {
            1.0
        } else {
            self.dsp.speed()
        }
    }

    /// Opens the device for a source of `spec` (exclusive mode uses its format; `dop`:
    /// a DoP stream at exactly that rate).
    fn open_output(&mut self, spec: &Spec, drain: bool, dop: bool) -> Result<OutFormat, OpenFail> {
        let (tx, rx) = mpsc::channel();
        let hint = Some(StreamHint::from(spec));
        self.atx
            .send(ACmd::Open {
                hint,
                drain,
                dop,
                reply: tx,
            })
            .map_err(|_| OpenFail::Device("audio thread stopped".to_string()))?;
        self.shared.wake.set();
        let (fmt, device) = rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| OpenFail::Device("audio device does not respond".to_string()))??;
        self.exclusive = device.exclusive;
        self.dop = dop;
        self.device = Some(device);
        self.open_hint = Some(open_key(spec, dop, self.fixed_layout()));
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

    /// Opens the device for `stream`, which starts at `start_ms` (file time). A DoP
    /// stream the device refuses is opened again for PCM conversion (the refusal holds
    /// for its format until the next play, output or DSD-mode change). Err is the event
    /// to report.
    fn start_output(
        &mut self,
        stream: Stream,
        start_ms: u64,
        drain: bool,
    ) -> Result<(Stream, OutFormat), Event> {
        let token = stream.token;
        let reason = match self.open_output(&stream.spec, drain, stream.dop()) {
            Ok(fmt) => return Ok((stream, fmt)),
            Err(OpenFail::Device(reason)) => return Err(Event::DeviceError { reason }),
            Err(OpenFail::Dop(reason)) => reason,
        };
        self.shared
            .refuse(stream.spec.rate, stream.spec.channels, reason);
        let src = stream.src;
        drop(stream.dec);
        let cancel = while_idle(&self.shared.pending);
        let p = open_source(&self.shared, &src, start_ms, cancel)
            .map_err(|e| Event::Error { token, reason: e.0 })?;
        let stream = Stream::new(token, src, p);
        match self.open_output(&stream.spec, false, stream.dop()) {
            Ok(fmt) => Ok((stream, fmt)),
            Err(OpenFail::Device(reason)) => Err(Event::DeviceError { reason }),
            Err(OpenFail::Dop(reason)) => Err(Event::DeviceError {
                reason: reason.to_string(),
            }),
        }
    }

    /// Records how the current DSD track plays ([`Backend::dsd_path`]) and announces a
    /// fallback to PCM conversion (`DoP unavailable: <reason>` with the device format,
    /// once per reason until DoP plays or the settings change).
    fn report_dsd(&mut self) {
        let Some(path) = self.cur.as_ref().and_then(Stream::dsd_path) else {
            return;
        };
        let notice = match path.fallback {
            Some(r) if self.notice_sent != Some(r) => {
                self.notice_sent = Some(r);
                path.notice()
            }
            Some(_) => None,
            None => {
                if path.dop {
                    self.notice_sent = None;
                }
                None
            }
        };
        self.shared.record_path(path);
        if let (Some(warning), Some(device)) = (notice, self.device) {
            self.emit(Event::Output {
                device,
                warning: Some(warning),
            });
        }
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
        let dop = cur.dop();
        match self.run.as_mut() {
            Some(run) if run.matches(&cur.spec, dop) => run.reset(base),
            _ => {
                let k = start_kernel(&mut self.kernels, &self.dsp, cur.spec.rate, dop);
                self.run = Some(Run::new(&cur.spec, fmt, base, &self.dsp, dop, k.as_ref())?);
            }
        }
        markers.push(Marker {
            frame: base,
            token: cur.token,
            pos_ms: cur.pos_ms(cur.frame),
            kind: MarkerKind::Start,
            epoch,
            speed: self.speed_of(cur),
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
        let processed =
            !run.dop && (cur.src.gain != 1.0 || self.dsp.speed() != 1.0 || run.processed());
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
        // A track started by the user tries DoP again where the device refused it.
        lock(&self.shared.refused).clear();
        let abs = src.start_ms + start_ms;
        let cancel = while_idle(&self.shared.pending);
        let p = match open_source(&self.shared, &src, abs, cancel) {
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
        let stream = match self.start_output(Stream::new(token, src, p), abs, false) {
            Ok((stream, _)) => stream,
            Err(e) => {
                self.run = None;
                self.emit(e);
                return;
            }
        };
        self.cur = Some(stream);
        if let Err(reason) = self.restart_output() {
            self.cur = None;
            self.emit(Event::Error { token, reason });
            return;
        }
        self.report_dsd();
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
            Next::Wanted(t, s) | Next::Opening(t, s) | Next::Ready(t, s, _) if *t == token => {
                s.gain = gain
            }
            _ => {}
        }
        self.announce_source();
    }

    fn set_dsp(&mut self, dsp: Dsp) {
        let speed_changed = dsp.speed() != self.dsp.speed();
        if let Some(r) = self.run.as_mut() {
            let k = kernel_for(&mut self.kernels, &dsp, r.rate, r.dop);
            r.configure(&dsp, k.as_ref());
        }
        if let Some(f) = self.fading.as_mut() {
            let k = kernel_for(&mut self.kernels, &dsp, f.run.rate, f.run.dop);
            f.run.configure(&dsp, k.as_ref());
        }
        self.dsp = dsp;
        self.warm_next_kernel();
        self.announce_source();
        // DoP plays at 1.00× whatever the setting.
        if !speed_changed || self.cur.as_ref().is_some_and(Stream::dop) {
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
                speed: self.dsp.speed(),
            });
        }
    }

    /// A kernel arrived: the runs waiting for it take it (it fades in).
    fn kernel_ready(&mut self) {
        if !self.kernels.collect() {
            return;
        }
        // Also a new impulse response: it replaces the old one only once it is ready.
        let runs = [self.run.as_mut(), self.fading.as_mut().map(|f| &mut f.run)];
        for r in runs.into_iter().flatten() {
            let k = kernel_for(&mut self.kernels, &self.dsp, r.rate, r.dop);
            let key = k.as_ref().map(|k| k.key());
            if key.is_some() && key != r.chain.kernel().map(|k| k.key()) {
                r.configure(&self.dsp, k.as_ref());
            }
        }
        self.announce_source();
    }

    /// Asks for the prepared next track's kernel (its rate may differ), so that it is
    /// ready when the track starts.
    fn warm_next_kernel(&mut self) {
        if let Next::Ready(_, _, p) = &self.next {
            if !p.dop() {
                let rate = p.dec.spec().rate;
                let _ = kernel_for(&mut self.kernels, &self.dsp, rate, false);
            }
        }
    }

    /// The A-B loop of the current track (Faz 43): A and B in ms from the start
    /// of its region. When the decoder is past B already, playback goes back to A
    /// at once (like a seek); otherwise it loops when it gets there.
    fn set_loop(&mut self, token: u64, span: Option<(u64, u64)>) {
        let Some(cur) = self.cur.as_mut().filter(|c| c.token == token) else {
            return;
        };
        let Some((a_rel, b_rel)) = span.filter(|_| !cur.dop()) else {
            cur.ab = None;
            return;
        };
        let rate = u64::from(cur.spec.rate.max(1));
        let a_ms = cur.src.start_ms + a_rel;
        let a = a_ms * rate / 1000;
        let mut b = (cur.src.start_ms + b_rel) * rate / 1000;
        if let Some(end) = cur.end_frame {
            b = b.min(end);
        }
        if b < a + (MIN_LOOP_MS * rate / 1000).max(1) {
            cur.ab = None;
            return;
        }
        let overlap = (LOOP_XFADE_MS * rate / 1000).min((b - a) / 4) as usize;
        cur.ab = Some(AbSpan {
            a_ms,
            a,
            b,
            overlap,
        });
        if cur.frame <= b {
            return;
        }
        let moved = match cur.dec.seek(a_ms) {
            Ok(frame) => {
                cur.frame = frame;
                cur.eof = false;
                true
            }
            Err(_) => false,
        };
        if !moved || self.restart_output().is_err() {
            if let Some(c) = self.cur.as_mut() {
                c.ab = None;
            }
        }
    }

    /// The decoder reached B of the A-B loop (Faz 43) and goes back to A. The
    /// first frames from A are mixed with the frames after B (raised-cosine gains
    /// that add up to 1), so the jump does not click while every pass stays
    /// exactly B − A frames; the position counts from A again from the first
    /// mixed frame on. False when the loop cannot go on: it is dropped and the
    /// track plays on.
    fn wrap_loop(&mut self) -> bool {
        let speed = match self.cur.as_ref() {
            Some(c) => self.speed_of(c),
            None => return false,
        };
        let Self {
            cur,
            run,
            bufs,
            outbuf,
            fading,
            ring,
            markers,
            ..
        } = self;
        let (Some(s), Some(run)) = (cur.as_mut(), run.as_mut()) else {
            return false;
        };
        let Some(l) = s.ab else {
            return false;
        };
        let ch = (s.spec.channels as usize).max(1);
        let x = l.overlap;
        // The frames after B fade out (silence past the end of the region).
        let after = s
            .end_frame
            .map_or(x, |e| e.saturating_sub(s.frame).min(x as u64) as usize);
        bufs.tail.clear();
        bufs.tail.resize(x * ch, 0.0);
        read_frames(s.dec.as_mut(), &mut bufs.tail[..after * ch], ch);
        let Ok(landed) = s.dec.seek(l.a_ms) else {
            s.ab = None;
            return false;
        };
        // A decoder that lands before A reads up to it; one landing after A starts
        // the loop there.
        let mut at = landed;
        let need = CHUNK.max(x) * ch;
        if bufs.input.len() < need {
            bufs.input.resize(need, 0.0);
        }
        while at < l.a {
            let n = ((l.a - at) as usize).min(CHUNK);
            let got = read_frames(s.dec.as_mut(), &mut bufs.input[..n * ch], ch);
            if got == 0 {
                break;
            }
            at += got as u64;
        }
        let got = read_frames(s.dec.as_mut(), &mut bufs.input[..x * ch], ch);
        s.frame = at + got as u64;
        s.eof = false;
        if got == 0 && x > 0 {
            s.ab = None;
            return false;
        }
        bufs.input[got * ch..x * ch].fill(0.0);
        for i in 0..x {
            let g_in = 0.5 - 0.5 * (PI * (i as f64 + 0.5) / x as f64).cos();
            let g_out = 1.0 - g_in;
            let (head, tail) = (&mut bufs.input[i * ch..(i + 1) * ch], &bufs.tail[i * ch..]);
            for (d, t) in head.iter_mut().zip(tail) {
                *d = (f64::from(*d) * g_in + f64::from(*t) * g_out) as f32;
            }
        }
        // From the first mixed frame on, the position counts from A.
        if let (Some(ring), Some(markers)) = (ring.as_ref(), markers.as_ref()) {
            markers.push(Marker {
                frame: run.base + run.out_frames(),
                token: s.token,
                pos_ms: s.pos_ms(at),
                kind: MarkerKind::Start,
                epoch: ring.epoch(),
                speed,
            });
        }
        if x > 0 {
            let start = outbuf.len();
            process(run, bufs, x, ch, s.src.gain, outbuf);
            if let Some(f) = fading.as_mut() {
                if f.mix(&mut outbuf[start..], run.out_channels, bufs) {
                    *fading = None;
                }
            }
        }
        true
    }

    /// Ring frame where the next produced sample will land.
    fn produced_end(&self) -> u64 {
        let Some(ring) = self.ring.as_ref() else {
            return 0;
        };
        let ch = ring.channels().max(1);
        ring.write_pos() / ch as u64 + ((self.outbuf.len() - self.out_off) / ch) as u64
    }

    fn prefetched(&mut self, token: u64, result: Result<Prepared, DecodeError>) {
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
            // Opened for the DSD path the settings chose before they changed: again.
            Ok(p) if self.stale(&p) => self.next = Next::Wanted(t, s),
            Ok(p) => {
                self.next = Next::Ready(t, s, p);
                self.warm_next_kernel();
            }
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
            let speed = f64::from(self.speed_of(cur));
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
        let at_b = self
            .cur
            .as_ref()
            .is_some_and(|c| c.ab.is_some_and(|l| c.frame >= l.b));
        if at_b && self.wrap_loop() {
            return;
        }
        let Self {
            cur,
            run,
            bufs,
            outbuf,
            fading,
            dsp,
            kernels,
            ..
        } = self;
        let (Some(cur), Some(run)) = (cur.as_mut(), run.as_mut()) else {
            return;
        };
        let start = outbuf.len();
        let processed = run.processed();
        let more = produce(cur, run, bufs, outbuf);
        // An order change made during the chain's crossfade, now that it is over.
        if run.chain.wants_configure() {
            let k = kernel_for(kernels, dsp, run.rate, run.dop);
            run.configure(dsp, k.as_ref());
        }
        // The parametric equalizer or the crossfeed was dropped after fading out:
        // the samples are untouched again (no dither from now on).
        let changed = run.processed() != processed;
        if more {
            if let Some(f) = fading.as_mut() {
                if f.mix(&mut outbuf[start..], run.out_channels, bufs) {
                    *fading = None;
                }
            }
        }
        if changed {
            self.announce_source();
        }
    }

    /// Frames of the crossfade into the prepared next track, if it should start now:
    /// the current track has at most that much output left (§8.1: automatic
    /// transitions only, the player sets the length per track).
    fn crossfade_due(&self) -> Option<u64> {
        let (Some(cur), Some(fmt)) = (self.cur.as_ref(), self.fmt) else {
            return None;
        };
        let Next::Ready(_, s, p) = &self.next else {
            return None;
        };
        // DSD bits cannot be mixed: a DoP track on either side joins gaplessly. An
        // A-B loop never lets the track reach its end.
        if s.xfade_ms == 0 || cur.eof || cur.dop() || p.dop() || cur.ab.is_some() {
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
        let Next::Ready(t, s, p) = std::mem::replace(&mut self.next, Next::None) else {
            return;
        };
        let boundary = self.produced_end();
        let stream = Stream::new(t, s, p);
        let k = start_kernel(&mut self.kernels, &self.dsp, stream.spec.rate, stream.dop());
        let run = match Run::new(
            &stream.spec,
            fmt,
            boundary,
            &self.dsp,
            stream.dop(),
            k.as_ref(),
        ) {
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
                speed: self.speed_of(&stream),
            });
        }
        let e = Event::Opened {
            token: stream.token,
            spec: stream.spec.clone(),
            duration_ms: stream.duration_ms(),
        };
        self.cur = Some(stream);
        self.announce_source();
        self.report_dsd();
        self.emit(e);
    }

    /// The device must reopen before `p` plays: exclusive mode follows each file's
    /// format, and a DoP stream starts or ends with a device of its own.
    fn reopens_for(&self, p: &Prepared) -> bool {
        let dop = p.dop();
        let key = open_key(p.dec.spec(), dop, self.fixed_layout());
        (self.exclusive || self.dop || dop) && self.open_hint != Some(key)
    }

    /// The configured output keeps its channels ([`OutputKind::fixed_layout`]).
    fn fixed_layout(&self) -> bool {
        self.shared.fixed_layout.load(Ordering::SeqCst)
    }

    fn at_eof(&mut self) {
        // An incoming track shorter than its crossfade ends the fade with it.
        self.fading = None;
        let next = std::mem::replace(&mut self.next, Next::None);
        match next {
            Next::Ready(t, s, p) if self.stale(&p) => {
                // The DSD settings changed since it was opened: open it again.
                self.next = Next::Wanted(t, s);
                self.request_prefetch();
                self.eof_since.get_or_insert_with(Instant::now);
            }
            Next::Ready(t, s, p) if self.reopens_for(&p) => {
                self.next = Next::Ready(t, s, p);
                self.drain_then_reopen();
            }
            Next::Ready(t, s, p) => {
                self.draining = None;
                self.transition(t, s, p)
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
        let Next::Ready(t, s, p) = std::mem::replace(&mut self.next, Next::None) else {
            return;
        };
        let start_ms = s.start_ms;
        self.cur = None;
        let (stream, fmt) = match self.start_output(Stream::new(t, s, p), start_ms, true) {
            Ok(x) => x,
            Err(e) => {
                self.emit(e);
                return;
            }
        };
        let Some(ring) = self.ring.as_ref() else {
            return;
        };
        let base = ring.write_pos() / ring.channels() as u64;
        let k = start_kernel(&mut self.kernels, &self.dsp, stream.spec.rate, stream.dop());
        match Run::new(&stream.spec, fmt, base, &self.dsp, stream.dop(), k.as_ref()) {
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

    fn transition(&mut self, token: u64, src: Source, p: Prepared) {
        self.eof_since = None;
        let stream = Stream::new(token, src, p);
        let Some(fmt) = self.fmt else {
            return;
        };
        let dop = stream.dop();
        let continues = self
            .run
            .as_ref()
            .is_some_and(|r| r.matches(&stream.spec, dop));
        let boundary = if continues {
            self.run
                .as_ref()
                .map(|r| r.base + r.end_frames())
                .unwrap_or(0)
        } else {
            let end = self.end_run();
            let k = start_kernel(&mut self.kernels, &self.dsp, stream.spec.rate, dop);
            match Run::new(&stream.spec, fmt, end, &self.dsp, dop, k.as_ref()) {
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
    /// [`open_key`].
    exclusive: bool,
    open_hint: Option<OpenKey>,
    /// The open device packs DoP ([`Output::dop`]): rendered by
    /// [`AudioThread::render_dop`].
    dop: bool,
    /// Idle frames a fresh DoP stream still sends before its audio.
    prime: u64,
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

/// Drops the markers of flushed ring data (epochs before `epoch`).
fn drop_stale(markers: &Markers, epoch: u64) {
    while let Some(m) = markers.peek() {
        if m.epoch < epoch {
            markers.pop();
        } else {
            break;
        }
    }
}

/// Takes the markers the device has played up to ring frame `heard` and publishes the
/// audible token and position; true when the last track ended there.
fn follow_markers(
    markers: &Markers,
    current: &mut Option<Marker>,
    shared: &Shared,
    heard: u64,
    rate: u64,
) -> bool {
    let mut ended = false;
    while let Some(m) = markers.peek() {
        if m.frame > heard {
            break;
        }
        markers.pop();
        match m.kind {
            MarkerKind::Start => {
                *current = Some(m);
                if shared.audible.swap(m.token, Ordering::AcqRel) != m.token {
                    (shared.notify)();
                }
            }
            MarkerKind::End => {
                // The ended track's position is its last frame (published before
                // `ended`, so whoever sees the end sees it too).
                if let Some(c) = current.take() {
                    let ms = c.pos_ms + advance_ms(m.frame.saturating_sub(c.frame), rate, c.speed);
                    shared.position.store(pack(c.token, ms), Ordering::Release);
                }
                shared.ended.store(m.token, Ordering::Release);
                (shared.notify)();
                ended = true;
                break;
            }
        }
    }
    if let Some(c) = *current {
        let ms = c.pos_ms + advance_ms(heard.saturating_sub(c.frame), rate, c.speed);
        shared.position.store(pack(c.token, ms), Ordering::Release);
    }
    ended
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
        dop: false,
        prime: 0,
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
            ACmd::Open {
                hint,
                drain,
                dop,
                reply,
            } => {
                // A new track during the stop fade: the skip fade takes over.
                self.closing = false;
                if dop && !self.kind.is_exclusive() {
                    let _ = reply.send(Err(OpenFail::Dop(dop::REASON_SHARED)));
                    return;
                }
                let fixed = self.kind.fixed_layout();
                let key = hint.map(|h| key_of(h.rate, h.channels, h.bits, dop, fixed));
                if self.out.is_some() && self.kind.is_exclusive() && self.open_hint != key {
                    // Exclusive mode follows the source format (§8.1); DoP streams have
                    // a device of their own.
                    if drain {
                        self.drain();
                    }
                    self.close();
                }
                if self.out.is_none() {
                    let opened = if dop {
                        self.open_dop(hint)
                    } else {
                        self.open_device(hint).map_err(OpenFail::Device)
                    };
                    if let Err(e) = opened {
                        let _ = reply.send(Err(e));
                        return;
                    }
                    self.open_hint = key;
                }
                if let Some(o) = self.out.as_ref() {
                    let _ = reply.send(Ok((o.format(), o.device_format())));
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
                // DoP cannot fade: it stops at once.
                let fade = self.shared.fade_ms.load(Ordering::Relaxed) > 0 && !self.dop;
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
        self.install(o, warning);
        Ok(())
    }

    /// Opens the device for a DoP stream of `hint` (Faz 27): exactly its rate, in a
    /// format that carries DoP. Err is why it cannot (the track converts to PCM).
    fn open_dop(&mut self, hint: Option<StreamHint>) -> Result<(), OpenFail> {
        let h = hint.ok_or(OpenFail::Dop(dop::REASON_FORMAT))?;
        let o = self.kind.open_dop(h).map_err(OpenFail::Dop)?;
        self.install(o, None);
        Ok(())
    }

    /// Makes `o` the open device and reports it (`warning`: why it is not the one
    /// asked for). Every write to it is copied into the visualization tap.
    fn install(&mut self, o: Box<dyn Output>, warning: Option<String>) {
        let o: Box<dyn Output> = Box::new(TapOutput::new(o, Arc::clone(&self.shared.tap)));
        let f = o.format();
        self.vol.set_format(f.rate, f.channels as usize);
        self.fader.set_format(f.rate, f.channels as usize);
        self.fader.reset();
        self.vol_bits = f32::NAN.to_bits();
        let device = o.device_format();
        self.exclusive = device.exclusive;
        self.dop = o.dop();
        // A DoP stream starts with idle, so the DAC has locked when the music comes.
        self.prime = if self.dop {
            u64::from(f.rate) * dop::PRIME_MS / 1000
        } else {
            0
        };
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
        self.dop = false;
        self.prime = 0;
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
        if self.dop {
            return self.render_dop();
        }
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
        drop_stale(markers, self.epoch);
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
        if follow_markers(markers, &mut self.current, &self.shared, heard, rate) {
            self.close();
        }
        Ok(())
    }

    /// DoP (Faz 27): the payload samples reach the device untouched — no fader, no
    /// volume ramp — and every gap is idle (the device packs 0.0 as the idle pattern
    /// under the running markers), so the DAC stays locked. A fresh stream starts with
    /// [`dop::PRIME_MS`] of idle; a seek drops the old audio at once while the device
    /// plays what it holds; a pause keeps the device running on idle (a lossless
    /// capture stops instead) and never ramps; mute (−∞ dB) sends idle in place of the
    /// music while it goes on; other volume changes do not apply.
    fn render_dop(&mut self) -> Result<(), String> {
        let (Some(out), Some(ring), Some(markers)) =
            (self.out.as_mut(), self.ring.as_ref(), self.markers.as_ref())
        else {
            return Ok(());
        };
        let ch = ring.channels() as u64;
        let rate = u64::from(ring.rate().max(1));
        let paused = self.shared.paused.load(Ordering::Relaxed);
        let lossless = out.lossless();
        if let Some((pos, e)) = ring.take_skip() {
            self.tail = pos / ch;
            self.real = 0;
            self.silence = 0;
            self.current = None;
            self.epoch = e;
        }
        self.epoch = self.epoch.max(ring.consumer_epoch());
        drop_stale(markers, self.epoch);
        if paused && (lossless || !self.started) {
            // Nothing to keep locked: a capture stops, a device not started waits.
            if self.started {
                out.stop().map_err(|e| e.message)?;
                self.started = false;
            }
        } else {
            let pad = out.padding().map_err(|e| e.message)?;
            let free = out.buffer_frames().saturating_sub(pad);
            if free > 0 && (paused || self.prime > 0) {
                let frames = if paused {
                    free
                } else {
                    free.min(u32::try_from(self.prime).unwrap_or(u32::MAX))
                };
                let mut written = 0u64;
                out.write(frames, &mut |buf| {
                    buf.fill(0.0);
                    written = buf.len() as u64 / ch;
                })
                .map_err(|e| e.message)?;
                if !paused {
                    self.prime = self.prime.saturating_sub(written);
                }
                wrote(
                    &mut self.tail,
                    &mut self.real,
                    &mut self.silence,
                    0,
                    written,
                );
            } else if free > 0 {
                let avail = (ring.available() as u64 / ch) as u32;
                let frames = if lossless { free.min(avail) } else { free };
                if frames > 0 {
                    let volume = f32::from_bits(self.shared.volume.load(Ordering::Relaxed));
                    let mute = volume == f32::NEG_INFINITY;
                    let (mut real, mut written) = (0u64, 0u64);
                    out.write(frames, &mut |buf| {
                        let n = ring.pop(buf);
                        real = n as u64 / ch;
                        written = buf.len() as u64 / ch;
                        // An underrun is idle, and so is the music while muted.
                        buf[if mute { 0 } else { n }..].fill(0.0);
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
        let heard = self.tail - pad.saturating_sub(self.silence).min(self.real);
        if follow_markers(markers, &mut self.current, &self.shared, heard, rate) {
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
