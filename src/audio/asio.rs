//! ASIO output (Faz 34). [`AsioOutput`] puts the engine's pull-style [`Output`] (the
//! audio thread writes, then waits) on top of a driver's push-style callbacks:
//!
//! * The audio thread pushes `f32` frames into a lock-free SPSC [`Ring`] of
//!   [`RING_BUFFERS`] driver buffers. In `bufferSwitch` the driver's thread pops one
//!   buffer, converts it to the channel's sample type ([`encode`]: every LSB PCM
//!   type, DoP words, native DSD bytes), copies it into the channel buffers (silence
//!   on underrun), and sets the event [`Output::wait`] waits on. It never blocks or
//!   allocates. [`Output::padding`] is the queued frames plus the driver's output
//!   latency.
//! * Conversion reuses [`convert`] and its TPDF dither, used only when
//!   [`needs_dither`] says so: an untouched 16/24-bit source reaches a 24/32-bit
//!   type unchanged. Big-endian (MSB) types are refused.
//! * One process-wide host thread (a single-threaded apartment that pumps messages)
//!   owns the driver: it loads and initialises it, negotiates the rate (the source's
//!   if `canSampleRate` takes it, else the nearest of `rate_order`; the engine
//!   resamples), creates the buffers, starts and stops it. A driver stays loaded
//!   between tracks (a new rate only re-creates the buffers) and is released a few
//!   seconds after the last stream closed, at a reset request or at exit.
//! * DSD (an engine DoP stream): native DSD when the driver switches to
//!   `kASIODSDFormat` at the DSD rate with a DSD sample type, else DoP over PCM at the
//!   DoP rate in a 24/32-bit integer type, else the engine converts to PCM.
//!
//! Real drivers are never loaded in tests: they use the mock driver of
//! [`crate::sys::asio::mock`].

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::dop::{self, DopPacker};
use super::dsp::convert::{convert, needs_dither, Dither, SampleFormat};
use super::output::{DeviceFormat, OutFormat, Output, OutputError, StreamHint};
use super::ring::Ring;
use crate::sys::asio::{
    self as sys, Driver, DriverEntry, Half, Host, Notice, SampleType, ASE_INVALID_MODE,
    ASE_NOT_PRESENT, FORMAT_DSD, FORMAT_PCM,
};
use crate::sys::sync::{wait_any, Event};
use crate::sys::wasapi::rate_order;

/// Prefix of an ASIO failure (`ASIO unavailable: <reason>`); playback then goes on on
/// the default WASAPI device.
pub const ASIO_UNAVAILABLE: &str = "ASIO unavailable";
/// Reasons (localised by `app::player::reason_text`).
pub const REASON_START: &str = "driver failed to start";
pub const REASON_RATE: &str = "sample rate not supported";
pub const REASON_IN_USE: &str = "device in use by another program";
pub const REASON_MISSING: &str = "driver not installed";
pub const REASON_FORMAT: &str = "unsupported sample format";
pub const REASON_CHANNELS: &str = "output channels not available";
pub const REASON_TIMEOUT: &str = "driver does not respond";
/// The driver asked to be reset (buffer size, rate or clock changed): the output
/// fails, and the next open loads the driver again.
pub const REASON_RESET: &str = "driver requested a reset";

/// Driver buffers the ring holds (2–4).
pub const RING_BUFFERS: usize = 4;
/// How long the audio thread waits for the host thread.
const REPLY_TIMEOUT: Duration = Duration::from_secs(4);
/// A driver with no stream is released after this long.
const IDLE_UNLOAD: Duration = Duration::from_secs(3);
/// Fixed dither seed (the same input converts to the same output).
const DITHER_SEED: u32 = 0x4153_494F;

/// Which driver and channels `[output]` chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsioTarget {
    /// The driver's name (`HKLM\SOFTWARE\ASIO\<name>`).
    pub driver: String,
    /// First output channel, 0-based (2 = outputs 3/4).
    pub first_channel: u32,
    /// One channel instead of a pair.
    pub mono: bool,
}

impl AsioTarget {
    pub fn channels(&self) -> u16 {
        if self.mono {
            1
        } else {
            2
        }
    }
}

/// How a stream reaches the driver.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Pcm,
    /// DSD over PCM (markers in 24/32-bit words).
    Dop,
    /// `kASIODSDFormat`: one bit per sample, 8 per byte.
    NativeDsd,
}

/// What Preferences › Output shows about the loaded driver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub driver: String,
    /// Frames per buffer switch (native DSD: DSD samples).
    pub buffer_frames: u32,
    /// The driver's rate (native DSD: the DSD rate).
    pub rate: u32,
    pub input_latency: u32,
    pub output_latency: u32,
    pub sample_type: &'static str,
    /// Output channels the driver has.
    pub outputs: u32,
    pub first_channel: u32,
    pub channels: u16,
    pub mode: Mode,
    /// A stream is running.
    pub running: bool,
}

impl Status {
    /// Milliseconds of `frames` at the driver's rate.
    pub fn ms(&self, frames: u32) -> f64 {
        if self.rate == 0 {
            0.0
        } else {
            f64::from(frames) * 1000.0 / f64::from(self.rate)
        }
    }
}

static STATUS: Mutex<Option<Status>> = Mutex::new(None);
/// The window drivers parent their dialogs to (`init(sysHandle)`).
static OWNER: AtomicIsize = AtomicIsize::new(0);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The loaded driver and its stream, if any.
pub fn status() -> Option<Status> {
    lock(&STATUS).clone()
}

/// The main window: drivers get it at `init`.
pub fn set_owner(hwnd: isize) {
    OWNER.store(hwnd, Ordering::Relaxed);
}

/// Names of the installed drivers (`HKLM\SOFTWARE\ASIO`), sorted.
pub fn installed() -> Vec<String> {
    sys::drivers(&sys::SystemRegistry)
        .into_iter()
        .map(|d| d.name)
        .collect()
}

/// An ASIO failure: `reason` is one of the `REASON_*` texts, `detail` what the driver
/// said (logged).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsioError {
    pub reason: &'static str,
    pub detail: String,
}

impl AsioError {
    fn new(reason: &'static str, detail: impl Into<String>) -> AsioError {
        AsioError {
            reason,
            detail: detail.into(),
        }
    }

    /// `ASIO unavailable: <reason>`.
    pub fn message(&self) -> String {
        format!("{ASIO_UNAVAILABLE}: {}", self.reason)
    }
}

/// What a driver's error message says went wrong at `init`.
fn classify_message(msg: &str) -> &'static str {
    let m = msg.to_ascii_lowercase();
    let busy = [
        "in use",
        "busy",
        "another app",
        "another program",
        "other application",
        "used by",
        "exclusive",
    ];
    if busy.iter().any(|b| m.contains(b)) {
        REASON_IN_USE
    } else {
        REASON_START
    }
}

/// What an `ASE_*` code of `createBuffers` / `start` means.
fn classify_code(code: i32) -> &'static str {
    match code {
        ASE_NOT_PRESENT | ASE_INVALID_MODE => REASON_IN_USE,
        _ => REASON_START,
    }
}

// ---- conversion --------------------------------------------------------------------

/// How the engine's samples become the driver's bytes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Encoding {
    /// PCM in this type.
    Pcm(SampleType),
    /// DoP words in this (24/32-bit integer) type.
    Dop(SampleType),
    /// Native DSD: each payload sample is two bytes of 8 DSD bits (`lsb_first`:
    /// `DSDInt8LSB1`, the earliest bit in bit 0).
    Dsd { lsb_first: bool },
}

impl Encoding {
    /// Bytes of one sample in the driver's buffer (native DSD: one payload sample).
    pub fn width(self) -> usize {
        match self {
            Encoding::Pcm(t) | Encoding::Dop(t) => pcm_width(t),
            Encoding::Dsd { .. } => 2,
        }
    }

    /// What the device format is for [`crate::audio::output::bit_perfect`]: the
    /// [`SampleFormat`] with the same valid bits (18/20-bit types count as 16-bit:
    /// they hold a 16-bit source, not a 24-bit one).
    pub fn device_sample(self) -> SampleFormat {
        match self {
            Encoding::Pcm(t) | Encoding::Dop(t) => match t {
                SampleType::Int24Lsb => SampleFormat::I24Packed,
                SampleType::Int32Lsb24 => SampleFormat::I24In32,
                SampleType::Int32Lsb => SampleFormat::I32,
                SampleType::Float32Lsb | SampleType::Float64Lsb => SampleFormat::F32,
                _ => SampleFormat::I16,
            },
            Encoding::Dsd { .. } => SampleFormat::I24In32,
        }
    }

    /// TPDF dither for a source of `bits` (0 = float) that DSP `processed` or not:
    /// as [`needs_dither`] for the matching format; DoP and DSD never.
    pub fn dithers(self, bits: u32, processed: bool) -> bool {
        let Encoding::Pcm(t) = self else {
            return false;
        };
        let effective = if processed || bits == 0 { 32 } else { bits };
        match t {
            SampleType::Int16Lsb | SampleType::Int32Lsb16 => {
                needs_dither(bits, processed, SampleFormat::I16)
            }
            SampleType::Int24Lsb => needs_dither(bits, processed, SampleFormat::I24Packed),
            SampleType::Int32Lsb24 => needs_dither(bits, processed, SampleFormat::I24In32),
            SampleType::Int32Lsb18 => effective > 18,
            SampleType::Int32Lsb20 => effective > 20,
            _ => false,
        }
    }
}

fn pcm_width(t: SampleType) -> usize {
    match t {
        SampleType::Int16Lsb => 2,
        SampleType::Int24Lsb => 3,
        SampleType::Float64Lsb => 8,
        _ => 4,
    }
}

/// The PCM types the output converts to.
pub fn pcm_supported(t: SampleType) -> bool {
    matches!(
        t,
        SampleType::Int16Lsb
            | SampleType::Int24Lsb
            | SampleType::Int32Lsb
            | SampleType::Float32Lsb
            | SampleType::Float64Lsb
            | SampleType::Int32Lsb16
            | SampleType::Int32Lsb18
            | SampleType::Int32Lsb20
            | SampleType::Int32Lsb24
    )
}

/// The types that carry DoP words intact (24 bits or more, integer).
pub fn dop_supported(t: SampleType) -> bool {
    matches!(
        t,
        SampleType::Int24Lsb | SampleType::Int32Lsb | SampleType::Int32Lsb24
    )
}

/// 32-bit containers holding a value shifted up by 8: shifted down (sign kept).
fn shift_down_8(bytes: &mut [u8]) {
    for c in bytes.chunks_exact_mut(4) {
        let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]) >> 8;
        c.copy_from_slice(&v.to_le_bytes());
    }
}

/// `n` 16-bit samples at the start of `bytes` widened in place to 32-bit containers.
fn widen_16(bytes: &mut [u8], n: usize) {
    for i in (0..n).rev() {
        let v = i32::from(i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]));
        bytes[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Rounds to `bits` (18 or 20) with optional TPDF dither, right-justified in 32 bits.
fn quantize_into(src: &[f32], bits: u32, mut dither: Option<&mut Dither>, out: &mut [u8]) -> usize {
    let scale = f64::from(1u32 << (bits - 1));
    let mut written = 0;
    for (&x, d) in src.iter().zip(out.chunks_exact_mut(4)) {
        let noise = dither.as_mut().map_or(0.0, |d| d.tpdf());
        let v = if x.is_nan() {
            0
        } else {
            (f64::from(x) * scale + noise)
                .round()
                .clamp(-scale, scale - 1.0) as i32
        };
        d.copy_from_slice(&v.to_le_bytes());
        written += 4;
    }
    written
}

/// Converts interleaved engine samples `src` to `enc` into interleaved driver bytes
/// `out` (`src.len() × enc.width()` bytes); returns the bytes written. DoP and
/// native DSD read payload samples ([`dop::sample_payload`]: 0.0 is the idle pattern).
pub fn encode(
    enc: Encoding,
    src: &[f32],
    dither: Option<&mut Dither>,
    packer: &mut DopPacker,
    out: &mut [u8],
) -> usize {
    let n = src.len().min(out.len() / enc.width());
    let src = &src[..n];
    match enc {
        Encoding::Pcm(t) => match t {
            SampleType::Int16Lsb => convert(src, SampleFormat::I16, out, dither),
            SampleType::Int24Lsb => convert(src, SampleFormat::I24Packed, out, dither),
            SampleType::Int32Lsb => convert(src, SampleFormat::I32, out, None),
            SampleType::Float32Lsb => convert(src, SampleFormat::F32, out, None),
            SampleType::Float64Lsb => {
                for (&x, d) in src.iter().zip(out.chunks_exact_mut(8)) {
                    let v = if x.is_nan() { 0.0 } else { x.clamp(-1.0, 1.0) };
                    d.copy_from_slice(&f64::from(v).to_le_bytes());
                }
                n * 8
            }
            SampleType::Int32Lsb16 => {
                convert(src, SampleFormat::I16, out, dither);
                widen_16(out, n);
                n * 4
            }
            SampleType::Int32Lsb24 => {
                let w = convert(src, SampleFormat::I24In32, out, dither);
                shift_down_8(&mut out[..w]);
                w
            }
            SampleType::Int32Lsb18 => quantize_into(src, 18, dither, out),
            SampleType::Int32Lsb20 => quantize_into(src, 20, dither, out),
            _ => {
                let w = n * pcm_width(t);
                out[..w].fill(0);
                w
            }
        },
        Encoding::Dop(t) => match t {
            SampleType::Int24Lsb => packer.pack_samples(src, SampleFormat::I24Packed, out),
            SampleType::Int32Lsb => packer.pack_samples(src, SampleFormat::I32, out),
            SampleType::Int32Lsb24 => {
                let w = packer.pack_samples(src, SampleFormat::I24In32, out);
                shift_down_8(&mut out[..w]);
                w
            }
            _ => {
                let w = n * pcm_width(t);
                out[..w].fill(0);
                w
            }
        },
        Encoding::Dsd { lsb_first } => {
            for (&s, d) in src.iter().zip(out.chunks_exact_mut(2)) {
                let p = dop::sample_payload(s);
                let (a, b) = ((p >> 8) as u8, (p & 0xFF) as u8);
                if lsb_first {
                    d[0] = a.reverse_bits();
                    d[1] = b.reverse_bits();
                } else {
                    d[0] = a;
                    d[1] = b;
                }
            }
            n * 2
        }
    }
}

/// Copies interleaved samples of `width` bytes into the channel buffers of `out`.
fn scatter(bytes: &[u8], width: usize, channels: usize, out: &mut Half<'_>) {
    for ch in 0..channels.min(out.channels()) {
        let dst = out.channel(ch);
        for (i, d) in dst.chunks_exact_mut(width).enumerate() {
            let at = (i * channels + ch) * width;
            match bytes.get(at..at + width) {
                Some(s) => d.copy_from_slice(s),
                None => d.fill(0),
            }
        }
    }
}

// ---- the stream (callback side) --------------------------------------------------

/// The callback's working state (only the driver's thread locks it).
struct Encoder {
    enc: Encoding,
    dither: Dither,
    packer: DopPacker,
    floats: Vec<f32>,
    bytes: Vec<u8>,
}

/// Counters of a stream (tests, logs).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub switches: u64,
    pub underruns: u64,
    pub resyncs: u64,
    pub overloads: u64,
}

/// One running stream: the ring between the audio thread and the driver's thread.
struct Stream {
    ring: Ring,
    channels: usize,
    /// Engine frames per buffer switch.
    period: usize,
    width: usize,
    enc: Mutex<Encoder>,
    event: Event,
    running: AtomicBool,
    dithering: AtomicBool,
    /// The driver asked for a reset (or changed its rate / buffer size).
    reset: AtomicBool,
    switches: AtomicU64,
    underruns: AtomicU64,
    resyncs: AtomicU64,
    overloads: AtomicU64,
    latencies_changed: AtomicBool,
}

impl Stream {
    fn new(channels: usize, period: usize, enc: Encoding, rate: u32) -> Result<Stream, AsioError> {
        let event = Event::new().map_err(|e| AsioError::new(REASON_START, e.to_string()))?;
        let n = period * channels;
        Ok(Stream {
            ring: Ring::new(n * RING_BUFFERS, channels, rate),
            channels,
            period,
            width: enc.width(),
            enc: Mutex::new(Encoder {
                enc,
                dither: Dither::new(DITHER_SEED),
                packer: DopPacker::new(channels),
                floats: vec![0.0; n],
                bytes: vec![0; n * enc.width()],
            }),
            event,
            running: AtomicBool::new(false),
            dithering: AtomicBool::new(enc.dithers(0, true)),
            reset: AtomicBool::new(false),
            switches: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            resyncs: AtomicU64::new(0),
            overloads: AtomicU64::new(0),
            latencies_changed: AtomicBool::new(false),
        })
    }

    fn counters(&self) -> Counters {
        Counters {
            switches: self.switches.load(Ordering::Relaxed),
            underruns: self.underruns.load(Ordering::Relaxed),
            resyncs: self.resyncs.load(Ordering::Relaxed),
            overloads: self.overloads.load(Ordering::Relaxed),
        }
    }
}

impl Host for Stream {
    fn fill(&self, out: &mut Half<'_>) {
        self.switches.fetch_add(1, Ordering::Relaxed);
        let Ok(mut guard) = self.enc.try_lock() else {
            for ch in 0..out.channels() {
                out.channel(ch).fill(0);
            }
            self.event.set();
            return;
        };
        let Encoder {
            enc,
            dither,
            packer,
            floats,
            bytes,
        } = &mut *guard;
        let n = (self.period * self.channels).min(floats.len());
        let floats = &mut floats[..n];
        let mut got = 0;
        if self.running.load(Ordering::Acquire) {
            let _ = self.ring.take_skip();
            got = self.ring.pop(floats);
            if got < n {
                self.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        floats[got..].fill(0.0);
        // Nothing to play is digital silence, not dither noise.
        let d = if got > 0 && self.dithering.load(Ordering::Relaxed) {
            Some(dither)
        } else {
            None
        };
        let w = encode(*enc, floats, d, packer, bytes);
        scatter(&bytes[..w], self.width, self.channels, out);
        self.event.set();
    }

    fn notify(&self, n: Notice) {
        match n {
            Notice::Reset | Notice::BufferSizeChange(_) | Notice::RateChanged(_) => {
                self.reset.store(true, Ordering::SeqCst);
                self.event.set();
            }
            Notice::Resync => {
                self.resyncs.fetch_add(1, Ordering::Relaxed);
            }
            Notice::Overload => {
                self.overloads.fetch_add(1, Ordering::Relaxed);
            }
            Notice::LatenciesChanged => self.latencies_changed.store(true, Ordering::Relaxed),
        }
    }
}

// ---- the output (audio thread side) -----------------------------------------------

/// The engine's output on an ASIO driver.
pub struct AsioOutput {
    host: Arc<HostHandle>,
    id: u64,
    stream: Arc<Stream>,
    format: OutFormat,
    device: DeviceFormat,
    mode: Mode,
    enc: Encoding,
    /// Ring frames the engine may queue.
    target: usize,
    /// The driver's output latency in engine frames.
    latency: u32,
    scratch: Vec<f32>,
}

impl AsioOutput {
    /// Opens `target` for a source of `hint` (`None`: the driver's current rate);
    /// `dop`: a DoP stream at exactly `hint`'s rate (native DSD when the driver can).
    pub fn open(
        target: &AsioTarget,
        hint: Option<StreamHint>,
        dop: bool,
    ) -> Result<AsioOutput, AsioError> {
        global()?.open(target, hint, dop)
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The stream's counters so far.
    pub fn counters(&self) -> Counters {
        self.stream.counters()
    }

    fn check(&self) -> Result<(), OutputError> {
        if self.stream.reset.load(Ordering::SeqCst) {
            Err(OutputError::asio(&AsioError::new(REASON_RESET, "")))
        } else {
            Ok(())
        }
    }

    fn queued(&self) -> usize {
        self.stream.ring.buffered() / self.stream.channels
    }
}

impl Output for AsioOutput {
    fn format(&self) -> OutFormat {
        self.format
    }

    fn device_format(&self) -> DeviceFormat {
        self.device
    }

    fn buffer_frames(&self) -> u32 {
        u32::try_from(self.target).unwrap_or(u32::MAX) + self.latency
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        self.check()?;
        Ok(u32::try_from(self.queued()).unwrap_or(u32::MAX) + self.latency)
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        self.check()?;
        let room = self.target.saturating_sub(self.queued());
        let frames = (frames as usize).min(room);
        if frames == 0 {
            return Ok(());
        }
        let buf = &mut self.scratch[..frames * self.stream.channels];
        fill(buf);
        self.stream.ring.push(buf);
        Ok(())
    }

    fn start(&mut self) -> Result<(), OutputError> {
        self.check()?;
        self.stream.running.store(true, Ordering::Release);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        self.stream.running.store(false, Ordering::Release);
        Ok(())
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        self.stream.ring.flush();
        Ok(())
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        let _ = wait_any(&[&self.stream.event, wake], timeout_ms);
    }

    fn set_source(&mut self, source_bits: u32, processed: bool) {
        self.stream
            .dithering
            .store(self.enc.dithers(source_bits, processed), Ordering::Relaxed);
    }

    fn dop(&self) -> bool {
        self.mode != Mode::Pcm
    }
}

impl Drop for AsioOutput {
    fn drop(&mut self) {
        self.stream.running.store(false, Ordering::Release);
        self.host.send(Cmd::Close(self.id));
    }
}

impl OutputError {
    /// An ASIO failure: `ASIO unavailable: <reason>`, with the `exclusive` flag, so
    /// [`crate::audio::output::OutputKind::open_or_shared`] goes on in shared mode on
    /// the default WASAPI device.
    pub fn asio(e: &AsioError) -> OutputError {
        OutputError {
            message: e.message(),
            device_lost: false,
            exclusive: true,
        }
    }
}

// ---- the host thread ---------------------------------------------------------------

/// Where drivers come from: the registry and COM, or the mock driver in tests.
pub trait Loader: Send + Sync {
    fn drivers(&self) -> Vec<DriverEntry>;
    /// Creates `entry`'s driver (not initialised); Err is why not.
    fn load(&self, entry: &DriverEntry) -> Result<Driver, String>;
}

/// `HKLM\SOFTWARE\ASIO` and `CoGetClassObject`.
struct SystemLoader;

impl Loader for SystemLoader {
    fn drivers(&self) -> Vec<DriverEntry> {
        sys::drivers(&sys::SystemRegistry)
    }

    fn load(&self, entry: &DriverEntry) -> Result<Driver, String> {
        Driver::create(&entry.clsid).map_err(|e| e.to_string())
    }
}

struct Request {
    target: AsioTarget,
    hint: Option<StreamHint>,
    dop: bool,
}

/// What an open stream tells the output.
struct Opened {
    id: u64,
    stream: Arc<Stream>,
    format: OutFormat,
    device: DeviceFormat,
    mode: Mode,
    enc: Encoding,
    target: usize,
    latency: u32,
}

enum Cmd {
    Open(Request, SyncSender<Result<Opened, AsioError>>),
    Close(u64),
    ControlPanel(String),
    Quit(SyncSender<()>),
}

/// The host thread's mailbox.
pub struct HostHandle {
    tx: Mutex<Sender<Cmd>>,
    wake: Arc<Event>,
}

static GLOBAL: Mutex<Option<Arc<HostHandle>>> = Mutex::new(None);

/// The process-wide host thread (started on first use).
fn global() -> Result<Arc<HostHandle>, AsioError> {
    let mut g = lock(&GLOBAL);
    if let Some(h) = g.as_ref() {
        return Ok(Arc::clone(h));
    }
    let h = HostHandle::spawn(Arc::new(SystemLoader), IDLE_UNLOAD)?;
    *g = Some(Arc::clone(&h));
    Ok(h)
}

/// Opens the control panel of driver `name` (loading it when nothing plays on it).
/// Never in tests.
pub fn control_panel(name: &str) {
    if cfg!(test) {
        return;
    }
    if let Ok(h) = global() {
        h.control_panel(name);
    }
}

/// Stops the host thread: the driver is stopped and released (at exit).
pub fn shutdown() {
    let h = lock(&GLOBAL).take();
    if let Some(h) = h {
        h.quit(Duration::from_secs(2));
    }
}

impl HostHandle {
    /// Starts a host thread on `loader`; drivers without a stream are released after
    /// `idle`.
    pub fn spawn(loader: Arc<dyn Loader>, idle: Duration) -> Result<Arc<HostHandle>, AsioError> {
        let wake = Arc::new(Event::new().map_err(|e| AsioError::new(REASON_START, e.to_string()))?);
        let (tx, rx) = mpsc::channel();
        let w = Arc::clone(&wake);
        std::thread::Builder::new()
            .name("asio".into())
            .spawn(move || {
                let _com = crate::sys::com::ComGuard::sta();
                Worker {
                    loader,
                    idle,
                    loaded: None,
                    next_id: 1,
                }
                .run(&rx, &w);
            })
            .map_err(|e| AsioError::new(REASON_START, e.to_string()))?;
        Ok(Arc::new(HostHandle {
            tx: Mutex::new(tx),
            wake,
        }))
    }

    fn send(&self, c: Cmd) -> bool {
        let ok = lock(&self.tx).send(c).is_ok();
        self.wake.set();
        ok
    }

    /// Opens a stream (see [`AsioOutput::open`]).
    pub fn open(
        self: &Arc<Self>,
        target: &AsioTarget,
        hint: Option<StreamHint>,
        dop: bool,
    ) -> Result<AsioOutput, AsioError> {
        let (tx, rx) = mpsc::sync_channel(1);
        let req = Request {
            target: target.clone(),
            hint,
            dop,
        };
        if !self.send(Cmd::Open(req, tx)) {
            return Err(AsioError::new(REASON_TIMEOUT, "host thread stopped"));
        }
        let o = rx
            .recv_timeout(REPLY_TIMEOUT)
            .map_err(|_| AsioError::new(REASON_TIMEOUT, ""))??;
        let n = o.target * o.stream.channels;
        Ok(AsioOutput {
            host: Arc::clone(self),
            id: o.id,
            stream: o.stream,
            format: o.format,
            device: o.device,
            mode: o.mode,
            enc: o.enc,
            target: o.target,
            latency: o.latency,
            scratch: vec![0.0; n],
        })
    }

    pub fn control_panel(&self, driver: &str) {
        self.send(Cmd::ControlPanel(driver.to_string()));
    }

    /// Stops the thread (releasing the driver); false when it did not answer in time.
    pub fn quit(&self, timeout: Duration) -> bool {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send(Cmd::Quit(tx)) && rx.recv_timeout(timeout).is_ok()
    }
}

/// The loaded driver.
struct Loaded {
    name: String,
    driver: Driver,
    stream: Option<(u64, Arc<Stream>)>,
    idle_since: Instant,
    /// A reset was requested: load again before the next stream.
    stale: bool,
    /// In `kASIODSDFormat`.
    dsd: bool,
    /// Its control panel was opened: kept loaded (the panel may still be open).
    panel: bool,
}

struct Worker {
    loader: Arc<dyn Loader>,
    idle: Duration,
    loaded: Option<Loaded>,
    next_id: u64,
}

/// A negotiated stream format.
struct Plan {
    mode: Mode,
    enc: Encoding,
    /// The driver's rate (native DSD: the DSD rate).
    device_rate: u32,
    /// The engine's rate (DoP / native DSD: the DoP rate).
    engine_rate: u32,
    sample_type: SampleType,
}

impl Worker {
    fn run(&mut self, rx: &Receiver<Cmd>, wake: &Event) {
        loop {
            loop {
                match rx.try_recv() {
                    Ok(Cmd::Quit(reply)) => {
                        self.unload();
                        let _ = reply.send(());
                        return;
                    }
                    Ok(c) => self.command(c),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.unload();
                        return;
                    }
                }
            }
            let timeout = match &self.loaded {
                Some(l) if l.stream.is_none() && !l.panel => {
                    let left = self.idle.saturating_sub(l.idle_since.elapsed());
                    if left.is_zero() {
                        self.unload();
                        continue;
                    }
                    left
                }
                _ => Duration::from_secs(60),
            };
            sys::pump_wait(wake, timeout);
        }
    }

    fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Open(req, reply) => {
                let r = self.open(&req);
                if let Err(e) = &r {
                    crate::log_warn!("ASIO {}: {} ({})", req.target.driver, e.reason, e.detail);
                }
                let opened = r.is_ok();
                if reply.send(r).is_err() && opened {
                    // The audio thread gave up waiting.
                    self.close_stream();
                }
            }
            Cmd::Close(id) => {
                if self
                    .loaded
                    .as_ref()
                    .and_then(|l| l.stream.as_ref())
                    .is_some_and(|s| s.0 == id)
                {
                    self.close_stream();
                }
            }
            Cmd::ControlPanel(name) => self.control_panel(&name),
            Cmd::Quit(_) => {}
        }
    }

    fn find(&self, name: &str) -> Result<DriverEntry, AsioError> {
        self.loader
            .drivers()
            .into_iter()
            .find(|d| d.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| AsioError::new(REASON_MISSING, name))
    }

    /// Loads and initialises `entry` (a different loaded driver is released first).
    fn load(&mut self, entry: &DriverEntry) -> Result<(), AsioError> {
        if let Some(l) = &self.loaded {
            if !l.stale && l.name.eq_ignore_ascii_case(&entry.name) {
                return Ok(());
            }
        }
        self.unload();
        let driver = self
            .loader
            .load(entry)
            .map_err(|e| AsioError::new(REASON_START, e))?;
        driver
            .init(OWNER.load(Ordering::Relaxed))
            .map_err(|m| AsioError::new(classify_message(&m), m))?;
        crate::log_info!(
            "ASIO driver {} loaded ({}, version {})",
            entry.name,
            driver.name(),
            driver.version()
        );
        self.loaded = Some(Loaded {
            name: entry.name.clone(),
            driver,
            stream: None,
            idle_since: Instant::now(),
            stale: false,
            dsd: false,
            panel: false,
        });
        Ok(())
    }

    fn open(&mut self, req: &Request) -> Result<Opened, AsioError> {
        self.close_stream();
        let entry = self.find(&req.target.driver)?;
        self.load(&entry)?;
        let id = self.next_id;
        self.next_id += 1;
        let Some(l) = self.loaded.as_mut() else {
            return Err(AsioError::new(REASON_START, "not loaded"));
        };
        let r = start_stream(l, req, id);
        if r.is_err() {
            l.idle_since = Instant::now();
        }
        r
    }

    fn close_stream(&mut self) {
        let Some(l) = self.loaded.as_mut() else {
            return;
        };
        let Some((_, s)) = l.stream.take() else {
            return;
        };
        let _ = l.driver.stop();
        let _ = l.driver.dispose_buffers();
        l.idle_since = Instant::now();
        let c = s.counters();
        crate::log_info!(
            "ASIO stream closed: {} switches, {} underruns, {} resyncs, {} overloads",
            c.switches,
            c.underruns,
            c.resyncs,
            c.overloads
        );
        if s.reset.load(Ordering::SeqCst) {
            l.stale = true;
        }
        if let Some(st) = lock(&STATUS).as_mut() {
            st.running = false;
        }
        if l.stale {
            self.unload();
        }
    }

    fn unload(&mut self) {
        self.close_stream();
        if let Some(l) = self.loaded.take() {
            if l.dsd {
                let _ = l.driver.set_io_format(FORMAT_PCM);
            }
            crate::log_info!("ASIO driver {} released", l.name);
            drop(l);
        }
        *lock(&STATUS) = None;
    }

    fn control_panel(&mut self, name: &str) {
        let busy_elsewhere = self
            .loaded
            .as_ref()
            .is_some_and(|l| l.stream.is_some() && !l.name.eq_ignore_ascii_case(name));
        if busy_elsewhere {
            return;
        }
        let loaded = self.find(name).and_then(|e| self.load(&e));
        match (loaded, self.loaded.as_mut()) {
            (Ok(()), Some(l)) => {
                l.panel = true;
                if let Err(e) = l.driver.control_panel() {
                    crate::log_warn!("ASIO {name}: control panel failed ({e})");
                }
            }
            (Err(e), _) => crate::log_warn!("ASIO {name}: {} ({})", e.reason, e.detail),
            (Ok(()), None) => {}
        }
    }
}

/// The one sample type of output channels `chans`.
fn channel_type(d: &Driver, chans: &[i32]) -> Result<SampleType, AsioError> {
    let mut ty = None;
    for &c in chans {
        let info = d
            .channel_info(c, false)
            .map_err(|e| AsioError::new(REASON_CHANNELS, format!("channel {c}: {e}")))?;
        match ty {
            None => ty = Some(info.sample_type),
            Some(t) if t != info.sample_type => {
                return Err(AsioError::new(REASON_FORMAT, "channels differ in type"))
            }
            Some(_) => {}
        }
    }
    ty.ok_or_else(|| AsioError::new(REASON_CHANNELS, "no channel"))
}

/// The driver's rate now, rounded (`None`: unknown).
fn current_rate(d: &Driver) -> Option<u32> {
    d.sample_rate()
        .ok()
        .filter(|r| r.is_finite() && *r >= 1000.0 && *r < 1e8)
        .map(|r| r.round() as u32)
}

fn set_rate(d: &Driver, rate: u32) -> bool {
    current_rate(d) == Some(rate) || d.set_sample_rate(f64::from(rate)).is_ok()
}

/// PCM: the source rate if the driver takes it, else the nearest of `rate_order`.
fn plan_pcm(l: &mut Loaded, hint: Option<StreamHint>, chans: &[i32]) -> Result<Plan, AsioError> {
    let d = &l.driver;
    if l.dsd {
        let _ = d.set_io_format(FORMAT_PCM);
        l.dsd = false;
    }
    let current = current_rate(d);
    let wanted = hint
        .map(|h| h.rate)
        .filter(|&r| r > 0)
        .or(current)
        .unwrap_or(48000);
    let rate = rate_order(wanted)
        .into_iter()
        .find(|&r| d.can_sample_rate(f64::from(r)))
        .ok_or_else(|| AsioError::new(REASON_RATE, format!("{wanted} Hz")))?;
    if !set_rate(d, rate) {
        return Err(AsioError::new(REASON_RATE, format!("set {rate} Hz")));
    }
    let ty = channel_type(d, chans)?;
    if !pcm_supported(ty) {
        return Err(AsioError::new(REASON_FORMAT, ty.name()));
    }
    Ok(Plan {
        mode: Mode::Pcm,
        enc: Encoding::Pcm(ty),
        device_rate: rate,
        engine_rate: rate,
        sample_type: ty,
    })
}

/// DSD at DoP rate `hint.rate`: native DSD, else DoP over PCM. Err's reason is why
/// neither works (the engine converts to PCM then).
fn plan_dsd(l: &mut Loaded, hint: StreamHint, chans: &[i32]) -> Result<Plan, AsioError> {
    if usize::from(hint.channels) != chans.len() {
        return Err(AsioError::new(dop::REASON_FORMAT, "channel count"));
    }
    let dop_rate = hint.rate;
    let dsd_rate = dop_rate.saturating_mul(16);
    let d = &l.driver;
    if d.can_io_format(FORMAT_DSD) && d.set_io_format(FORMAT_DSD) {
        l.dsd = true;
        if d.can_sample_rate(f64::from(dsd_rate)) && set_rate(d, dsd_rate) {
            let lsb_first = match channel_type(d, chans) {
                Ok(SampleType::DsdInt8Msb1) => Some(false),
                Ok(SampleType::DsdInt8Lsb1) => Some(true),
                _ => None,
            };
            if let Some(lsb_first) = lsb_first {
                let ty = if lsb_first {
                    SampleType::DsdInt8Lsb1
                } else {
                    SampleType::DsdInt8Msb1
                };
                return Ok(Plan {
                    mode: Mode::NativeDsd,
                    enc: Encoding::Dsd { lsb_first },
                    device_rate: dsd_rate,
                    engine_rate: dop_rate,
                    sample_type: ty,
                });
            }
        }
        let _ = d.set_io_format(FORMAT_PCM);
        l.dsd = false;
    }
    if !d.can_sample_rate(f64::from(dop_rate)) || !set_rate(d, dop_rate) {
        return Err(AsioError::new(dop::REASON_FORMAT, format!("{dop_rate} Hz")));
    }
    let ty = channel_type(d, chans)?;
    if !dop_supported(ty) {
        return Err(AsioError::new(dop::REASON_FORMAT, ty.name()));
    }
    Ok(Plan {
        mode: Mode::Dop,
        enc: Encoding::Dop(ty),
        device_rate: dop_rate,
        engine_rate: dop_rate,
        sample_type: ty,
    })
}

/// Negotiates, creates the buffers and starts the driver for `req`.
fn start_stream(l: &mut Loaded, req: &Request, id: u64) -> Result<Opened, AsioError> {
    let (_, outs) = l
        .driver
        .channels()
        .map_err(|e| AsioError::new(REASON_START, format!("getChannels {e}")))?;
    let count = i32::from(req.target.channels());
    let first = i32::try_from(req.target.first_channel).unwrap_or(i32::MAX);
    if first.saturating_add(count) > outs {
        return Err(AsioError::new(
            REASON_CHANNELS,
            format!("{} + {count} of {outs}", first + 1),
        ));
    }
    let chans: Vec<i32> = (first..first + count).collect();
    let plan = match (req.dop, req.hint) {
        (true, Some(h)) => plan_dsd(l, h, &chans)?,
        (true, None) => return Err(AsioError::new(dop::REASON_FORMAT, "no source")),
        (false, h) => plan_pcm(l, h, &chans)?,
    };
    let d = &mut l.driver;
    let size = d
        .buffer_size()
        .map_err(|e| AsioError::new(REASON_START, format!("getBufferSize {e}")))?;
    let lo = size.min.max(1);
    let hi = size.max.max(lo);
    let frames = if size.preferred > 0 {
        size.preferred.clamp(lo, hi)
    } else {
        lo
    };
    let (input_latency, output_latency) = d.latencies().unwrap_or((0, frames));
    let frames_u = usize::try_from(frames).unwrap_or(0);
    let (period, bytes, latency) = match plan.enc {
        Encoding::Dsd { .. } => (frames_u / 16, frames_u / 8, output_latency.max(0) / 16),
        e => (frames_u, frames_u * e.width(), output_latency.max(0)),
    };
    if period == 0 {
        return Err(AsioError::new(REASON_FORMAT, format!("buffer {frames}")));
    }
    let channels = chans.len();
    let stream = Arc::new(Stream::new(channels, period, plan.enc, plan.engine_rate)?);
    d.create_buffers(&chans, frames, bytes, Arc::clone(&stream) as Arc<dyn Host>)
        .map_err(|e| AsioError::new(classify_code(e), format!("createBuffers {e}")))?;
    if let Err(e) = d.start() {
        let _ = d.dispose_buffers();
        return Err(AsioError::new(classify_code(e), format!("start {e}")));
    }
    crate::log_info!(
        "ASIO {}: {:?} {} Hz {} ({} frames, latency {} in / {} out), channels {}–{}",
        l.name,
        plan.mode,
        plan.device_rate,
        plan.sample_type.name(),
        frames,
        input_latency,
        output_latency,
        first + 1,
        first + count
    );
    *lock(&STATUS) = Some(Status {
        driver: l.name.clone(),
        buffer_frames: u32::try_from(frames).unwrap_or(0),
        rate: plan.device_rate,
        input_latency: u32::try_from(input_latency).unwrap_or(0),
        output_latency: u32::try_from(output_latency).unwrap_or(0),
        sample_type: plan.sample_type.name(),
        outputs: u32::try_from(outs).unwrap_or(0),
        first_channel: req.target.first_channel,
        channels: req.target.channels(),
        mode: plan.mode,
        running: true,
    });
    l.stream = Some((id, Arc::clone(&stream)));
    l.panel = false;
    let ch16 = req.target.channels();
    Ok(Opened {
        id,
        stream,
        format: OutFormat {
            rate: plan.engine_rate,
            channels: ch16,
            mask: if ch16 == 1 { 0x4 } else { 0x3 },
        },
        device: DeviceFormat {
            rate: plan.engine_rate,
            channels: ch16,
            sample: plan.enc.device_sample(),
            exclusive: true,
        },
        mode: plan.mode,
        enc: plan.enc,
        target: period * RING_BUFFERS,
        latency: u32::try_from(latency).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::convert::int_to_f32;
    use crate::sys::asio::mock::{self, Config, Mock};
    use crate::sys::asio::{BufferSize, K_OVERLOAD, K_RESET_REQUEST, K_RESYNC_REQUEST};
    use windows::core::GUID;

    struct Mocks(Vec<(&'static str, Mock)>);

    impl Loader for Mocks {
        fn drivers(&self) -> Vec<DriverEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(i, (n, _))| DriverEntry {
                    name: n.to_string(),
                    clsid: GUID::from_u128(i as u128 + 1),
                    description: String::new(),
                })
                .collect()
        }

        fn load(&self, entry: &DriverEntry) -> Result<Driver, String> {
            self.0
                .iter()
                .find(|(n, _)| *n == entry.name)
                .map(|(_, m)| m.driver())
                .ok_or_else(|| "no such mock".to_string())
        }
    }

    fn host(mocks: &[(&'static str, &Mock)], idle: Duration) -> Arc<HostHandle> {
        let list = mocks.iter().map(|(n, m)| (*n, (*m).clone())).collect();
        HostHandle::spawn(Arc::new(Mocks(list)), idle).expect("host thread")
    }

    fn target(first: u32, mono: bool) -> AsioTarget {
        AsioTarget {
            driver: "Mock ASIO".into(),
            first_channel: first,
            mono,
        }
    }

    fn hint(rate: u32, bits: u32) -> StreamHint {
        StreamHint {
            rate,
            channels: 2,
            mask: 3,
            bits,
        }
    }

    fn mock(f: impl FnOnce(&mut Config)) -> Mock {
        let mut c = Config::default();
        f(&mut c);
        Mock::new(c)
    }

    /// Writes `frames` (interleaved) to `o`, starts it and lets the mock switch half 0.
    fn play(o: &mut AsioOutput, m: &Mock, samples: &[f32]) {
        let mut at = 0;
        o.write((samples.len() / 2) as u32, &mut |buf| {
            let n = buf.len().min(samples.len() - at);
            buf[..n].copy_from_slice(&samples[at..at + n]);
            buf[n..].fill(0.0);
            at += n;
        })
        .expect("write");
        o.start().expect("start");
        m.switch(0);
    }

    fn wait_until(f: impl Fn() -> bool) -> bool {
        let t = Instant::now();
        while !f() {
            if t.elapsed() > Duration::from_secs(5) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    #[test]
    fn opening_negotiates_rate_channels_and_buffers() {
        let _l = mock::lock();
        let m = mock(|_| {});
        let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
        let o = h
            .open(&target(0, false), Some(hint(44100, 16)), false)
            .expect("open");
        assert_eq!(o.format().rate, 44100);
        assert_eq!(o.format().channels, 2);
        assert_eq!(o.mode(), Mode::Pcm);
        assert!(!o.dop());
        let dev = o.device_format();
        assert!(dev.exclusive);
        assert_eq!(dev.sample, SampleFormat::I32);
        assert_eq!(m.rate(), 44100.0);
        assert!(m.running());
        let log = m.log();
        assert_eq!(log[0], "init");
        assert!(log.contains(&"rate 44100".to_string()), "{log:?}");
        assert!(log.contains(&"createBuffers 2 256".to_string()), "{log:?}");
        // Latency: four driver buffers plus the output latency.
        assert_eq!(o.buffer_frames(), 4 * 256 + 320);
        let mut o = o;
        assert_eq!(o.padding().expect("padding"), 320);
        let st = status().expect("status");
        assert_eq!(st.driver, "Mock ASIO");
        assert_eq!(
            (st.buffer_frames, st.rate, st.output_latency, st.outputs),
            (256, 44100, 320, 8)
        );
        assert_eq!(st.sample_type, "Int32LSB");
        assert!(st.running);
        drop(o);
        // A rate the driver lacks: the nearest one up (the engine resamples).
        let o = h
            .open(&target(0, false), Some(hint(32000, 16)), false)
            .expect("open");
        assert_eq!(o.format().rate, 44100);
        drop(o);
        let o = h
            .open(&target(0, false), Some(hint(384000, 24)), false)
            .expect("open");
        assert_eq!(o.format().rate, 192000);
        drop(o);
        // No source: the driver's current rate.
        let o = h.open(&target(0, false), None, false).expect("open");
        assert_eq!(o.format().rate, 192000);
        drop(o);
        // One init for all of them: the driver stays loaded between streams.
        assert_eq!(m.log().iter().filter(|l| *l == "init").count(), 1);
        assert!(h.quit(Duration::from_secs(5)));
        assert_eq!(m.log().last().map(String::as_str), Some("release"));
        assert_eq!(m.objects(), 0);
        assert_eq!(status(), None);
    }

    #[test]
    fn failures_have_reasons() {
        let _l = mock::lock();
        let none = mock(|c| c.rates.clear());
        let busy = mock(|c| c.init_error = Some("Device is in use by another application"));
        let dead = mock(|c| c.init_error = Some("No hardware"));
        let refused = mock(|c| c.create_error = Some(ASE_NOT_PRESENT));
        let stalls = mock(|c| c.start_error = Some(sys::ASE_HW_MALFUNCTION));
        let msb = mock(|c| c.sample_type = SampleType::Msb(2));
        let h = host(
            &[
                ("None", &none),
                ("Busy", &busy),
                ("Dead", &dead),
                ("Refused", &refused),
                ("Stalls", &stalls),
                ("Msb", &msb),
            ],
            Duration::from_secs(60),
        );
        let reason = |name: &str, t: AsioTarget| {
            let t = AsioTarget {
                driver: name.into(),
                ..t
            };
            h.open(&t, Some(hint(48000, 16)), false)
                .err()
                .map(|e| e.reason)
        };
        assert_eq!(reason("Missing", target(0, false)), Some(REASON_MISSING));
        assert_eq!(reason("None", target(0, false)), Some(REASON_RATE));
        assert_eq!(reason("Busy", target(0, false)), Some(REASON_IN_USE));
        assert_eq!(reason("Dead", target(0, false)), Some(REASON_START));
        assert_eq!(reason("Refused", target(0, false)), Some(REASON_IN_USE));
        assert_eq!(reason("Stalls", target(0, false)), Some(REASON_START));
        assert_eq!(reason("Msb", target(0, false)), Some(REASON_FORMAT));
        // Outputs 8 and 9 of 8 do not exist; output 8 alone does.
        assert_eq!(reason("Msb", target(7, false)), Some(REASON_CHANNELS));
        assert_eq!(reason("None", target(7, true)), Some(REASON_RATE));
        // A failed start left nothing behind.
        assert!(stalls.log().contains(&"disposeBuffers".to_string()));
        assert!(!stalls.running());
        let e = AsioError::new(REASON_IN_USE, "x");
        assert_eq!(
            e.message(),
            "ASIO unavailable: device in use by another program"
        );
        let oe = OutputError::asio(&e);
        assert!(oe.exclusive && !oe.device_lost);
        assert!(h.quit(Duration::from_secs(5)));
    }

    #[test]
    fn channel_offset_and_mono_pick_the_outputs() {
        let _l = mock::lock();
        let m = mock(|c| c.sample_type = SampleType::Int16Lsb);
        let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
        let mut o = h
            .open(&target(2, false), Some(hint(48000, 16)), false)
            .expect("open");
        // Left and right go to the first and second buffer (outputs 3/4).
        let s = [int_to_f32(16, 1000), int_to_f32(16, -2000)];
        let frames: Vec<f32> = s.iter().copied().cycle().take(512).collect();
        o.set_source(16, false);
        play(&mut o, &m, &frames);
        assert!(m.log().contains(&"channels [2, 3]".to_string()));
        let l = m.buffer(0, 0);
        let r = m.buffer(1, 0);
        assert_eq!(l.len(), 512);
        assert_eq!(i16::from_le_bytes([l[0], l[1]]), 1000);
        assert_eq!(i16::from_le_bytes([r[0], r[1]]), -2000);
        assert_eq!(i16::from_le_bytes([r[510], r[511]]), -2000);
        drop(o);
        let mut o = h
            .open(&target(5, true), Some(hint(48000, 16)), false)
            .expect("open mono");
        o.set_source(16, false);
        assert_eq!(o.format().channels, 1);
        assert!(m.log().contains(&"createBuffers 1 256".to_string()));
        assert!(m.log().contains(&"channels [5]".to_string()));
        let mono: Vec<f32> = vec![int_to_f32(16, 77); 256];
        o.write(256, &mut |b| b.copy_from_slice(&mono[..b.len()]))
            .expect("write");
        o.start().expect("start");
        m.switch(1);
        let b = m.buffer(0, 1);
        assert_eq!(i16::from_le_bytes([b[0], b[1]]), 77);
        drop(o);
        assert!(h.quit(Duration::from_secs(5)));
    }

    /// The bytes of one stereo frame (left 0.5 − 1 LSB of 24 bits, right −0.25) in
    /// every PCM type, left channel.
    #[test]
    fn every_sample_type_converts() {
        let _l = mock::lock();
        let x = int_to_f32(24, 0x123456);
        let y = int_to_f32(24, -0x200000);
        let cases: [(SampleType, Vec<u8>, Vec<u8>); 9] = [
            (
                SampleType::Int16Lsb,
                0x1234i16.to_le_bytes().to_vec(),
                (-0x2000i16).to_le_bytes().to_vec(),
            ),
            (
                SampleType::Int24Lsb,
                vec![0x56, 0x34, 0x12],
                (-0x200000i32).to_le_bytes()[..3].to_vec(),
            ),
            (
                SampleType::Int32Lsb,
                (0x123456i32 << 8).to_le_bytes().to_vec(),
                (-0x200000i32 << 8).to_le_bytes().to_vec(),
            ),
            (
                SampleType::Float32Lsb,
                x.to_le_bytes().to_vec(),
                y.to_le_bytes().to_vec(),
            ),
            (
                SampleType::Float64Lsb,
                f64::from(x).to_le_bytes().to_vec(),
                f64::from(y).to_le_bytes().to_vec(),
            ),
            (
                SampleType::Int32Lsb16,
                0x1234i32.to_le_bytes().to_vec(),
                (-0x2000i32).to_le_bytes().to_vec(),
            ),
            (
                SampleType::Int32Lsb18,
                0x48D1i32.to_le_bytes().to_vec(),
                (-0x8000i32).to_le_bytes().to_vec(),
            ),
            (
                SampleType::Int32Lsb20,
                0x12345i32.to_le_bytes().to_vec(),
                (-0x20000i32).to_le_bytes().to_vec(),
            ),
            (
                SampleType::Int32Lsb24,
                0x123456i32.to_le_bytes().to_vec(),
                (-0x200000i32).to_le_bytes().to_vec(),
            ),
        ];
        for (ty, left, right) in cases {
            let m = mock(|c| c.sample_type = ty);
            let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
            let mut o = h
                .open(&target(0, false), Some(hint(48000, 24)), false)
                .expect("open");
            // No dither: the 16/18/20-bit values are the rounded ones.
            o.set_source(0, false);
            o.stream.dithering.store(false, Ordering::Relaxed);
            let frames: Vec<f32> = [x, y].iter().copied().cycle().take(512).collect();
            play(&mut o, &m, &frames);
            let w = left.len();
            let l = m.buffer(0, 0);
            let r = m.buffer(1, 0);
            assert_eq!(l.len(), 256 * w, "{ty:?}");
            assert_eq!(&l[..w], &left[..], "{ty:?} left");
            assert_eq!(&r[..w], &right[..], "{ty:?} right");
            assert_eq!(&l[255 * w..], &left[..], "{ty:?} last");
            drop(o);
            assert!(h.quit(Duration::from_secs(5)));
        }
    }

    #[test]
    fn untouched_sources_stay_bit_perfect() {
        let _l = mock::lock();
        let mut state = 0x1234_5678u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let s16: Vec<i32> = (0..512).map(|_| i32::from(next() as u16 as i16)).collect();
        let s24: Vec<i32> = (0..512).map(|_| ((next() << 8) as i32) >> 8).collect();
        for (ty, bits, src) in [
            (SampleType::Int24Lsb, 16, &s16),
            (SampleType::Int32Lsb, 16, &s16),
            (SampleType::Int24Lsb, 24, &s24),
            (SampleType::Int32Lsb, 24, &s24),
            (SampleType::Int32Lsb24, 24, &s24),
            (SampleType::Int32Lsb16, 16, &s16),
            (SampleType::Int16Lsb, 16, &s16),
            (SampleType::Float32Lsb, 24, &s24),
        ] {
            let m = mock(|c| c.sample_type = ty);
            let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
            let mut o = h
                .open(&target(0, false), Some(hint(48000, bits)), false)
                .expect("open");
            o.set_source(bits, false);
            assert!(!o.stream.dithering.load(Ordering::Relaxed), "{ty:?} {bits}");
            let f: Vec<f32> = src.iter().map(|&v| int_to_f32(bits, v)).collect();
            play(&mut o, &m, &f);
            let l = m.buffer(0, 0);
            let w = pcm_width(ty);
            for (i, c) in l.chunks_exact(w).enumerate() {
                let got = match ty {
                    SampleType::Int24Lsb => i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8,
                    SampleType::Int16Lsb => i32::from(i16::from_le_bytes([c[0], c[1]])),
                    SampleType::Float32Lsb => {
                        let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                        (f64::from(v) * f64::from(1u32 << (bits - 1))) as i32
                    }
                    _ => i32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                };
                let shift = match (ty, bits) {
                    (SampleType::Int24Lsb, 16) => 8,
                    (SampleType::Int32Lsb, b) => 32 - b,
                    _ => 0,
                };
                assert_eq!(got, src[2 * i] << shift, "{ty:?} {bits} sample {i}");
            }
            // Processed audio on a narrower type dithers.
            o.set_source(bits, true);
            let dithers = !matches!(ty, SampleType::Int32Lsb | SampleType::Float32Lsb);
            assert_eq!(
                o.stream.dithering.load(Ordering::Relaxed),
                dithers,
                "{ty:?}"
            );
            drop(o);
            assert!(h.quit(Duration::from_secs(5)));
        }
        // A 24-bit source on a 16-bit type dithers even untouched.
        assert!(Encoding::Pcm(SampleType::Int16Lsb).dithers(24, false));
        assert!(Encoding::Pcm(SampleType::Int32Lsb20).dithers(24, false));
        assert!(!Encoding::Pcm(SampleType::Int32Lsb20).dithers(16, false));
        assert!(Encoding::Pcm(SampleType::Int32Lsb18).dithers(20, false));
        assert!(!Encoding::Dop(SampleType::Int24Lsb).dithers(0, true));
    }

    #[test]
    fn underruns_and_stopped_streams_play_silence() {
        let _l = mock::lock();
        let m = mock(|c| c.sample_type = SampleType::Int24Lsb);
        let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
        let mut o = h
            .open(&target(0, false), Some(hint(48000, 24)), false)
            .expect("open");
        o.set_source(24, false);
        // Not started: silence, and the queued frames stay.
        o.write(100, &mut |b| b.fill(0.5)).expect("write");
        m.switch(0);
        assert!(m.buffer(0, 0).iter().all(|&b| b == 0));
        assert_eq!(o.padding().expect("padding"), 100 + 320);
        // Started with 100 of 256 frames: those, then silence; one underrun.
        o.start().expect("start");
        m.switch(1);
        let b = m.buffer(0, 1);
        assert_eq!(&b[..3], &[0, 0, 0x40]);
        assert_eq!(&b[99 * 3..100 * 3], &[0, 0, 0x40]);
        assert!(b[100 * 3..].iter().all(|&x| x == 0));
        assert_eq!(o.counters().underruns, 1);
        assert_eq!(o.padding().expect("padding"), 320);
        // `reset` drops what is queued.
        o.write(200, &mut |b| b.fill(0.25)).expect("write");
        o.reset().expect("reset");
        assert_eq!(o.padding().expect("padding"), 320);
        m.switch(0);
        assert!(m.buffer(0, 0).iter().all(|&x| x == 0));
        // Resyncs and overloads are counted; outputReady follows every switch (after
        // the one call that asked whether the driver wants it).
        assert_eq!(m.message(K_RESYNC_REQUEST, 0), 1);
        assert_eq!(m.message(K_OVERLOAD, 0), 1);
        let c = o.counters();
        assert_eq!((c.resyncs, c.overloads, c.switches), (1, 1, 3));
        assert_eq!(m.ready_calls(), 1 + 3);
        drop(o);
        assert!(h.quit(Duration::from_secs(5)));
    }

    #[test]
    fn a_reset_request_fails_the_output_and_reloads_the_driver() {
        let _l = mock::lock();
        let m = mock(|_| {});
        let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
        let mut o = h
            .open(&target(0, false), Some(hint(48000, 16)), false)
            .expect("open");
        assert!(o.padding().is_ok());
        assert_eq!(m.message(K_RESET_REQUEST, 0), 1);
        let e = o.padding().expect_err("reset");
        assert_eq!(e.message, "ASIO unavailable: driver requested a reset");
        assert!(o.write(10, &mut |b| b.fill(0.0)).is_err());
        drop(o);
        assert!(wait_until(|| m.log().contains(&"release".to_string())));
        m.clear_log();
        // A new latency after the driver's reset is read on the next open.
        m.configure(|c| c.latency = (100, 1000));
        let o = h
            .open(&target(0, false), Some(hint(48000, 16)), false)
            .expect("reopen");
        assert_eq!(m.log()[0], "init");
        assert_eq!(o.buffer_frames(), 4 * 256 + 1000);
        drop(o);
        // A rate change by the driver (external clock) is a reset too.
        let mut o = h
            .open(&target(0, false), Some(hint(48000, 16)), false)
            .expect("open");
        m.rate_changed(96000.0);
        assert!(o.padding().is_err());
        drop(o);
        assert!(h.quit(Duration::from_secs(5)));
    }

    #[test]
    fn dsd_uses_native_mode_then_dop_then_nothing() {
        let _l = mock::lock();
        let big = BufferSize {
            min: 512,
            max: 8192,
            preferred: 2048,
            granularity: -1,
        };
        // Native DSD: the driver switches to DSD at 2.8224 MHz.
        let native = mock(|c| {
            c.dsd = Some((vec![2_822_400.0, 5_644_800.0], SampleType::DsdInt8Msb1));
            c.buffer = big;
        });
        // No DSD mode, but 176.4 kHz in packed 24-bit: DoP.
        let dop_only = mock(|c| c.sample_type = SampleType::Int24Lsb);
        // DSD mode with a type the output does not write: DoP in 32-bit instead.
        let ner8 = mock(|c| c.dsd = Some((vec![2_822_400.0], SampleType::DsdInt8Ner8)));
        // 16-bit only: DoP cannot work, the engine converts to PCM.
        let narrow = mock(|c| c.sample_type = SampleType::Int16Lsb);
        let h = host(
            &[
                ("Native", &native),
                ("Dop", &dop_only),
                ("Ner8", &ner8),
                ("Narrow", &narrow),
            ],
            Duration::from_secs(60),
        );
        let at = |name: &str| AsioTarget {
            driver: name.into(),
            first_channel: 0,
            mono: false,
        };
        let dsd64 = StreamHint {
            rate: 176_400,
            channels: 2,
            mask: 3,
            bits: 0,
        };
        let mut o = h.open(&at("Native"), Some(dsd64), true).expect("native");
        assert_eq!(o.mode(), Mode::NativeDsd);
        assert!(o.dop());
        assert!(native.dsd_mode());
        assert_eq!(native.rate(), 2_822_400.0);
        assert_eq!(o.format().rate, 176_400);
        // 2048 DSD samples per switch: 256 bytes, 128 payload frames.
        assert_eq!(o.buffer_frames(), 4 * 128 + 320 / 16);
        let p = [0xA5C3u16, 0x0F01];
        let frames: Vec<f32> = p
            .iter()
            .map(|&v| dop::payload_sample(v))
            .cycle()
            .take(256)
            .collect();
        play(&mut o, &native, &frames);
        let l = native.buffer(0, 0);
        let r = native.buffer(1, 0);
        assert_eq!(l.len(), 256);
        assert_eq!(&l[..4], &[0xA5, 0xC3, 0xA5, 0xC3]);
        assert_eq!(&r[..2], &[0x0F, 0x01]);
        // Underrun: the DSD idle pattern.
        native.switch(1);
        assert!(native.buffer(0, 1).iter().all(|&b| b == dop::IDLE));
        drop(o);
        // Back to PCM for a PCM track.
        let o = h
            .open(&at("Native"), Some(hint(44100, 16)), false)
            .expect("pcm");
        assert!(!native.dsd_mode());
        assert_eq!(o.mode(), Mode::Pcm);
        drop(o);

        let mut o = h.open(&at("Dop"), Some(dsd64), true).expect("dop");
        assert_eq!(o.mode(), Mode::Dop);
        assert_eq!(dop_only.rate(), 176_400.0);
        play(&mut o, &dop_only, &frames);
        let l = dop_only.buffer(0, 0);
        let r = dop_only.buffer(1, 0);
        // Packed 24-bit words: payload, then the marker; markers alternate per frame.
        assert_eq!(
            &l[..6],
            &[0xC3, 0xA5, dop::MARKER_A, 0xC3, 0xA5, dop::MARKER_B]
        );
        assert_eq!(&r[..3], &[0x01, 0x0F, dop::MARKER_A]);
        drop(o);

        let o = h.open(&at("Ner8"), Some(dsd64), true).expect("dop in 32");
        assert_eq!(o.mode(), Mode::Dop);
        assert!(!ner8.dsd_mode());
        assert!(ner8.log().contains(&"io pcm".to_string()));
        drop(o);

        let e = h.open(&at("Narrow"), Some(dsd64), true).err();
        assert_eq!(e.map(|e| e.reason), Some(dop::REASON_FORMAT));
        // DoP needs the channel count of the file.
        let mono = StreamHint {
            channels: 1,
            ..dsd64
        };
        let e = h.open(&at("Dop"), Some(mono), true).err();
        assert_eq!(e.map(|e| e.reason), Some(dop::REASON_FORMAT));
        assert!(h.quit(Duration::from_secs(5)));
    }

    #[test]
    fn dop_words_in_32_bit_types() {
        let mut packer = DopPacker::new(1);
        let s = [dop::payload_sample(0x1234), 0.0];
        let mut out = [0u8; 8];
        let w = encode(
            Encoding::Dop(SampleType::Int32Lsb),
            &s,
            None,
            &mut packer,
            &mut out,
        );
        assert_eq!(w, 8);
        assert_eq!(&out[..4], &[0, 0x34, 0x12, dop::MARKER_A]);
        assert_eq!(&out[4..], &[0, 0x69, 0x69, dop::MARKER_B]);
        let mut packer = DopPacker::new(1);
        encode(
            Encoding::Dop(SampleType::Int32Lsb24),
            &s,
            None,
            &mut packer,
            &mut out,
        );
        // Right-justified, sign-extended (0xFA marker has the top bit set).
        assert_eq!(&out[..4], &[0x34, 0x12, dop::MARKER_A, 0]);
        assert_eq!(&out[4..], &[0x69, 0x69, dop::MARKER_B, 0xFF]);
        let mut out = [0u8; 4];
        encode(
            Encoding::Dsd { lsb_first: true },
            &s,
            None,
            &mut packer,
            &mut out,
        );
        assert_eq!(&out[..2], &[0x12u8.reverse_bits(), 0x34u8.reverse_bits()]);
        assert_eq!(&out[2..], &[0x69u8.reverse_bits(); 2]);
    }

    #[test]
    fn a_driver_thread_drives_the_output() {
        let _l = mock::lock();
        let m = mock(|c| {
            c.period = Some(Duration::from_millis(1));
            c.buffer.preferred = 64;
        });
        let h = host(&[("Mock ASIO", &m)], Duration::from_secs(60));
        let mut o = h
            .open(&target(0, false), Some(hint(48000, 16)), false)
            .expect("open");
        let wake = Event::new().expect("event");
        o.write(256, &mut |b| b.fill(0.1)).expect("write");
        o.start().expect("start");
        // The callbacks drain the ring and wake the writer.
        assert!(wait_until(|| o.queued() == 0));
        let t = Instant::now();
        o.wait(&wake, 1000);
        assert!(t.elapsed() < Duration::from_millis(500));
        assert!(o.counters().switches >= 4);
        drop(o);
        assert!(wait_until(|| !m.running()));
        assert!(h.quit(Duration::from_secs(5)));
    }

    #[test]
    fn shutdown_stops_disposes_and_releases_in_order() {
        let _l = mock::lock();
        let m = mock(|_| {});
        let h = host(&[("Mock ASIO", &m)], Duration::from_millis(30));
        let o = h
            .open(&target(0, false), Some(hint(48000, 16)), false)
            .expect("open");
        drop(o);
        // Released once idle.
        assert!(wait_until(|| m.objects() == 0));
        let o = h
            .open(&target(0, false), Some(hint(48000, 16)), false)
            .expect("open");
        // Quit while a stream runs: stop, dispose, release.
        assert!(h.quit(Duration::from_secs(5)));
        let log = m.log();
        let tail: Vec<&str> = log.iter().rev().take(3).rev().map(String::as_str).collect();
        assert_eq!(tail, ["stop", "disposeBuffers", "release"]);
        assert_eq!(m.objects(), 0);
        // The output outlives the thread without harm.
        drop(o);
        let inits = log.iter().filter(|l| *l == "init").count();
        assert_eq!(inits, 2);
    }

    #[test]
    fn the_control_panel_goes_to_the_driver() {
        let _l = mock::lock();
        let m = mock(|_| {});
        let h = host(&[("Mock ASIO", &m)], Duration::from_millis(10));
        h.control_panel("Mock ASIO");
        assert!(wait_until(|| m.log().contains(&"controlPanel".to_string())));
        // Kept loaded while its panel may be open.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(m.objects(), 1);
        assert!(h.quit(Duration::from_secs(5)));
        assert_eq!(m.objects(), 0);
    }

    #[test]
    fn init_messages_are_classified() {
        assert_eq!(classify_message("Device busy"), REASON_IN_USE);
        assert_eq!(
            classify_message("used by another application"),
            REASON_IN_USE
        );
        assert_eq!(classify_message("No device"), REASON_START);
        assert_eq!(classify_code(ASE_NOT_PRESENT), REASON_IN_USE);
        assert_eq!(classify_code(sys::ASE_HW_MALFUNCTION), REASON_START);
    }
}
