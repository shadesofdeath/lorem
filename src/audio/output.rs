//! Audio outputs behind one trait (README §8.1): WASAPI shared or exclusive mode on
//! the default or a chosen device, a real-time null output (`LOREM_NULL_OUTPUT=1`:
//! plays nothing, consumes audio at the device rate), a lossless capture output for
//! tests (stores everything written, never underruns) and a simulated exclusive-mode
//! device ([`SimDevice`]: tests and null runs) that converts like real hardware.
//!
//! Every output takes the engine's interleaved `f32`. Exclusive outputs convert it to
//! the negotiated device format with [`convert`]; TPDF dither is used only when
//! [`needs_dither`] says so for the source announced with [`Output::set_source`], so an
//! untouched 16/24-bit source reaches the device bit-perfect ([`bit_perfect`]).
//!
//! A DSD stream sent as DoP (Faz 27) opens with [`OutputKind::open_dop`] at the exact
//! DoP rate in a 24/32-bit integer format; such an output ([`Output::dop`]) packs the
//! engine's payload samples under DoP markers instead of converting them.
//!
//! An ASIO driver (Faz 34, [`OutputKind::Asio`], [`super::asio`]) behaves like an
//! exclusive device: it follows the source rate and converts the same way; when it
//! cannot be used, playback goes on in shared mode on the default WASAPI device.

use super::asio::{AsioOutput, AsioTarget};
use super::decoder::Spec;
use super::dop::{self, DopPacker};
use super::dsp::convert::{convert, needs_dither, Dither, SampleFormat};
use crate::config::settings::OutputSettings;
use crate::sys::sync::Event;
use crate::sys::wasapi::{self, ExclusiveStream, SharedStream};
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub use crate::sys::wasapi::{negotiate, Candidate, StreamHint};

/// Prefix of the message of an exclusive-mode failure (`OutputError::exclusive`).
pub const EXCLUSIVE_UNAVAILABLE: &str = "Exclusive mode unavailable";

/// Format of the null output and of null runs (`LOREM_NULL_OUTPUT=1`).
const NULL_FORMAT: OutFormat = OutFormat {
    rate: 48000,
    channels: 2,
    mask: 0x3,
};

/// Fixed dither seed: the same input converts to the same output.
const DITHER_SEED: u32 = 0x4C6F_7265;

/// The format the engine renders in (interleaved `f32`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OutFormat {
    pub rate: u32,
    pub channels: u16,
    pub mask: u32,
}

/// What the device receives: sample format and mode, for Preferences › Output
/// ("Bit-perfect: yes/no (reason)") and [`bit_perfect`]. Shared mode reports the mix
/// format (normally `F32`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DeviceFormat {
    pub rate: u32,
    pub channels: u16,
    pub sample: SampleFormat,
    /// WASAPI exclusive mode (or a simulated exclusive device).
    pub exclusive: bool,
}

impl DeviceFormat {
    /// A shared-mode float stream in format `f`.
    pub fn shared(f: OutFormat) -> DeviceFormat {
        DeviceFormat {
            rate: f.rate,
            channels: f.channels,
            sample: SampleFormat::F32,
            exclusive: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OutputError {
    pub message: String,
    /// The device disappeared (unplugged / disabled) or does not exist (the chosen
    /// device is missing, there is no default device).
    pub device_lost: bool,
    /// Exclusive mode cannot be used on this device (in use, not allowed, no supported
    /// format, …) but shared mode may work; `message` reads
    /// `Exclusive mode unavailable: <reason>` (an ASIO driver:
    /// `ASIO unavailable: <reason>`, shared mode on the default WASAPI device).
    pub exclusive: bool,
}

impl OutputError {
    fn msg(m: impl Into<String>) -> OutputError {
        OutputError {
            message: m.into(),
            device_lost: false,
            exclusive: false,
        }
    }

    fn exclusive(reason: &str) -> OutputError {
        OutputError {
            message: format!("{EXCLUSIVE_UNAVAILABLE}: {reason}"),
            device_lost: false,
            exclusive: true,
        }
    }
}

impl From<crate::sys::SysError> for OutputError {
    fn from(e: crate::sys::SysError) -> OutputError {
        OutputError {
            device_lost: wasapi::is_device_lost(&e),
            message: e.to_string(),
            exclusive: false,
        }
    }
}

pub trait Output {
    fn format(&self) -> OutFormat;
    fn buffer_frames(&self) -> u32;
    /// Frames queued but not played yet.
    fn padding(&mut self) -> Result<u32, OutputError>;
    /// Lets `fill` produce `frames` interleaved frames.
    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError>;
    fn start(&mut self) -> Result<(), OutputError>;
    fn stop(&mut self) -> Result<(), OutputError>;
    /// Drops the queued frames (stopped stream).
    fn reset(&mut self) -> Result<(), OutputError>;
    /// Sleeps until the device wants data, `wake` is set or `timeout_ms` passes.
    fn wait(&mut self, wake: &Event, timeout_ms: u32);
    /// Capture outputs never pad underruns with silence; the writer waits for data.
    fn lossless(&self) -> bool {
        false
    }
    /// The device's sample format and mode. The default describes a shared-mode float
    /// stream in [`Output::format`].
    fn device_format(&self) -> DeviceFormat {
        DeviceFormat::shared(self.format())
    }
    /// Announces the source of the samples written from now on: its bit depth (0 =
    /// floating point / lossy / unknown) and whether DSP changed them (volume,
    /// ReplayGain, EQ, speed, resampling, remixing, crossfade). Exclusive outputs
    /// dither only when [`needs_dither`] says so; until this is called they assume
    /// processed floating-point audio (16/24-bit devices dither). No-op in shared mode.
    fn set_source(&mut self, _source_bits: u32, _processed: bool) {}
    /// A DoP output ([`OutputKind::open_dop`]): every sample written is a DoP payload
    /// sample ([`dop::payload_sample`]; 0.0 and anything else is the idle pattern),
    /// packed under alternating markers on the device; nothing is converted.
    fn dop(&self) -> bool {
        false
    }
}

/// A simulated exclusive-mode device: no hardware, no sound. It negotiates like
/// WASAPI exclusive mode ([`negotiate`]) among the formats it accepts and converts the
/// engine's `f32` output to the negotiated sample format exactly like
/// [`OutputKind::Wasapi`] in exclusive mode would.
#[derive(Clone, Debug)]
pub struct SimDevice {
    /// Layout and rate used when opened without a hint (negotiated as floating point).
    pub format: OutFormat,
    /// Accepted `(rate, sample format)` pairs, any channel layout; empty accepts all.
    pub formats: Vec<(u32, SampleFormat)>,
    /// `Some`: lossless capture of the device bytes (little-endian, interleaved; never
    /// underruns). `None`: consumes audio in real time like the null output.
    pub sink: Option<Arc<Mutex<Vec<u8>>>>,
}

impl SimDevice {
    fn accepts(&self, c: &Candidate) -> bool {
        self.formats.is_empty() || self.formats.contains(&(c.rate, c.format))
    }

    fn sink(&self) -> Sink {
        self.sink
            .as_ref()
            .map_or(Sink::Discard, |s| Sink::Bytes(Arc::clone(s)))
    }
}

/// Which output the engine opens.
#[derive(Clone)]
pub enum OutputKind {
    /// WASAPI on endpoint `device` (`None` = follow the Windows default device), shared
    /// or exclusive mode, buffer length in ms (50–500).
    Wasapi {
        buffer_ms: u32,
        device: Option<String>,
        exclusive: bool,
    },
    /// Silent device that consumes audio in real time.
    Null { format: OutFormat },
    /// Test sink: records every frame, runs as fast as data arrives.
    Capture {
        format: OutFormat,
        sink: Arc<Mutex<Vec<f32>>>,
    },
    /// Test sink drained by the wall clock like [`OutputKind::Null`] while recording
    /// every frame like [`OutputKind::Capture`]: not lossless, so the engine pads
    /// underruns with silence and fades run over real time, as on a real device.
    PacedCapture {
        format: OutFormat,
        sink: Arc<Mutex<Vec<f32>>>,
    },
    /// Simulated exclusive-mode device (tests, null runs with exclusive mode on).
    Simulated(SimDevice),
    /// An ASIO driver (Faz 34); `buffer_ms` is for the WASAPI fallback.
    Asio { target: AsioTarget, buffer_ms: u32 },
}

fn null_env() -> bool {
    matches!(std::env::var("LOREM_NULL_OUTPUT"), Ok(v) if v.trim() == "1")
}

impl OutputKind {
    /// Null output used when `LOREM_NULL_OUTPUT=1` (no sound during development).
    pub fn null() -> OutputKind {
        OutputKind::Null {
            format: NULL_FORMAT,
        }
    }

    /// WASAPI shared mode on the default device.
    pub fn wasapi(buffer_ms: u32) -> OutputKind {
        OutputKind::Wasapi {
            buffer_ms,
            device: None,
            exclusive: false,
        }
    }

    pub fn from_env() -> OutputKind {
        if null_env() {
            OutputKind::null()
        } else {
            OutputKind::wasapi(100)
        }
    }

    /// The output for the `[output]` settings (device, exclusive mode, buffer, ASIO
    /// driver). With `LOREM_NULL_OUTPUT=1` nothing is opened: the null output, or a
    /// real-time [`SimDevice`] accepting every format when exclusive mode is on or an
    /// ASIO driver is chosen (so the bit-perfect state can be checked without sound;
    /// no driver is ever loaded).
    pub fn configured(s: &OutputSettings) -> OutputKind {
        OutputKind::configured_with(s, null_env())
    }

    fn configured_with(s: &OutputSettings, null: bool) -> OutputKind {
        if let (Some(driver), false) = (s.asio_driver(), null) {
            return OutputKind::Asio {
                target: AsioTarget {
                    driver: driver.to_owned(),
                    first_channel: s.asio_channel_offset,
                    mono: s.asio_mono,
                },
                buffer_ms: s.buffer_ms,
            };
        }
        match (null, s.exclusive || s.asio_driver().is_some()) {
            (true, true) => OutputKind::Simulated(SimDevice {
                format: NULL_FORMAT,
                formats: Vec::new(),
                sink: None,
            }),
            (true, false) => OutputKind::null(),
            (false, exclusive) => OutputKind::Wasapi {
                buffer_ms: s.buffer_ms,
                device: s.device_id().map(str::to_owned),
                exclusive,
            },
        }
    }

    /// True when [`OutputKind::open_for`] tries exclusive mode (an ASIO driver too).
    pub fn is_exclusive(&self) -> bool {
        matches!(
            self,
            OutputKind::Wasapi {
                exclusive: true,
                ..
            } | OutputKind::Simulated(_)
                | OutputKind::Asio { .. }
        )
    }

    /// The device's channels do not follow the source (an ASIO driver plays on the
    /// chosen pair or channel): only the rate and DoP decide whether it reopens, so
    /// tracks of one rate stay gapless.
    pub fn fixed_layout(&self) -> bool {
        matches!(self, OutputKind::Asio { .. })
    }

    /// Opens the output without a source hint (exclusive mode negotiates from the
    /// device mix format).
    pub fn open(&self) -> Result<Box<dyn Output>, OutputError> {
        self.open_for(None)
    }

    /// Opens the output. Exclusive kinds negotiate the device format from `hint` (the
    /// source; `None` = the device mix format) and fail with the error's `exclusive`
    /// flag set when exclusive mode cannot be used, or with `device_lost` when the
    /// device is missing; shared kinds ignore `hint`.
    pub fn open_for(&self, hint: Option<StreamHint>) -> Result<Box<dyn Output>, OutputError> {
        match self {
            OutputKind::Wasapi {
                buffer_ms,
                device,
                exclusive: true,
            } => match ExclusiveStream::open(device.as_deref(), hint, *buffer_ms) {
                Ok(s) => Ok(Box::new(ExclusiveOutput::new(s))),
                Err(e) if wasapi::is_device_lost(&e) => Err(e.into()),
                Err(e) => Err(OutputError::exclusive(wasapi::exclusive_reason(&e))),
            },
            OutputKind::Simulated(sim) => {
                let h = hint.unwrap_or(StreamHint {
                    rate: sim.format.rate,
                    channels: sim.format.channels,
                    mask: sim.format.mask,
                    bits: 0,
                });
                let c = negotiate(h, |c| sim.accepts(c))
                    .ok_or_else(|| OutputError::exclusive("no supported format"))?;
                let format = OutFormat {
                    rate: c.rate,
                    channels: c.channels,
                    mask: c.mask,
                };
                Ok(Box::new(NullOutput::new(
                    format,
                    sim.sink(),
                    Some(Converter::new(c.format)),
                    true,
                )))
            }
            OutputKind::Asio { target, .. } => match AsioOutput::open(target, hint, false) {
                Ok(o) => Ok(Box::new(o)),
                Err(e) => Err(OutputError::asio(&e)),
            },
            _ => self.open_shared(),
        }
    }

    /// Opens the device for a DoP stream (Faz 27) of `hint`: rate = the DoP rate,
    /// channels = the DSD file's. Exclusive kinds open in the first of
    /// [`dop::candidates`] the device takes (exact rate, 24-bit in 32, packed 24 or
    /// 32-bit integer) and in nothing else; the output packs DoP ([`Output::dop`]).
    /// Err is why DoP cannot be used, for `DoP unavailable: <reason>`: shared mode, no
    /// DoP format, or the exclusive-mode failure (device in use, device not found, …).
    pub fn open_dop(&self, hint: StreamHint) -> Result<Box<dyn Output>, &'static str> {
        let cands = dop::candidates(&hint);
        match self {
            OutputKind::Wasapi {
                buffer_ms,
                device,
                exclusive: true,
            } => match ExclusiveStream::open_exact(device.as_deref(), &cands, *buffer_ms) {
                Ok(s) => Ok(Box::new(ExclusiveOutput::dop(s))),
                Err(e) => Err(wasapi::exclusive_reason(&e)),
            },
            OutputKind::Simulated(sim) => {
                let c = cands
                    .into_iter()
                    .find(|c| sim.accepts(c))
                    .ok_or(dop::REASON_FORMAT)?;
                let format = OutFormat {
                    rate: c.rate,
                    channels: c.channels,
                    mask: c.mask,
                };
                Ok(Box::new(NullOutput::new(
                    format,
                    sim.sink(),
                    Some(Converter::dop(c.format, c.channels)),
                    true,
                )))
            }
            // Native DSD when the driver can, else DoP over PCM (Faz 34).
            OutputKind::Asio { target, .. } => match AsioOutput::open(target, Some(hint), true) {
                Ok(o) => Ok(Box::new(o)),
                Err(e) => Err(e.reason),
            },
            _ => Err(dop::REASON_SHARED),
        }
    }

    /// [`OutputKind::open_for`], falling back to shared mode on the same device when
    /// exclusive mode is unavailable; the exclusive error comes back next to the output
    /// so it can be shown in the status bar (README §8.1).
    pub fn open_or_shared(
        &self,
        hint: Option<StreamHint>,
    ) -> Result<(Box<dyn Output>, Option<OutputError>), OutputError> {
        match self.open_for(hint) {
            Ok(o) => Ok((o, None)),
            Err(e) if e.exclusive => Ok((self.open_shared()?, Some(e))),
            Err(e) => Err(e),
        }
    }

    /// The shared-mode output of this kind (a simulated device becomes a float device
    /// at its `format`, still capturing the bytes it receives; an ASIO driver the
    /// default WASAPI device).
    fn open_shared(&self) -> Result<Box<dyn Output>, OutputError> {
        match self {
            OutputKind::Asio { buffer_ms, .. } => {
                let s = SharedStream::open(None, *buffer_ms)?;
                Ok(Box::new(WasapiOutput(s)))
            }
            OutputKind::Wasapi {
                buffer_ms, device, ..
            } => {
                let s = SharedStream::open(device.as_deref(), *buffer_ms)?;
                Ok(Box::new(WasapiOutput(s)))
            }
            OutputKind::Null { format } => Ok(Box::new(NullOutput::new(
                *format,
                Sink::Discard,
                None,
                false,
            ))),
            OutputKind::Capture { format, sink } => Ok(Box::new(NullOutput::new(
                *format,
                Sink::Floats(Arc::clone(sink)),
                None,
                false,
            ))),
            OutputKind::PacedCapture { format, sink } => Ok(Box::new(
                NullOutput::new(*format, Sink::Floats(Arc::clone(sink)), None, false).paced(),
            )),
            OutputKind::Simulated(sim) => Ok(Box::new(NullOutput::new(
                sim.format,
                sim.sink(),
                Some(Converter::new(SampleFormat::F32)),
                false,
            ))),
        }
    }
}

impl From<&Spec> for StreamHint {
    fn from(s: &Spec) -> StreamHint {
        StreamHint {
            rate: s.rate,
            channels: s.channels,
            mask: s.mask,
            bits: u32::from(s.bits),
        }
    }
}

/// `f32` → device samples for exclusive outputs (README §8.1 "Dither + format
/// dönüşümü"), dithering only when [`needs_dither`] says so; DoP outputs pack payload
/// samples instead (no conversion, no dither).
struct Converter {
    format: SampleFormat,
    dither: Dither,
    dithering: bool,
    /// DoP framing (marker phase) of a DoP output.
    dop: Option<DopPacker>,
}

impl Converter {
    fn new(format: SampleFormat) -> Converter {
        Converter {
            format,
            dither: Dither::new(DITHER_SEED),
            dithering: needs_dither(0, true, format),
            dop: None,
        }
    }

    /// A DoP packer for `channels` channels in device format `format`.
    fn dop(format: SampleFormat, channels: u16) -> Converter {
        Converter {
            dop: Some(DopPacker::new(usize::from(channels))),
            dithering: false,
            ..Converter::new(format)
        }
    }

    fn set_source(&mut self, source_bits: u32, processed: bool) {
        if self.dop.is_none() {
            self.dithering = needs_dither(source_bits, processed, self.format);
        }
    }

    /// Converts `src` into `out`; returns the number of bytes written.
    fn run(&mut self, src: &[f32], out: &mut [u8]) -> usize {
        if let Some(p) = self.dop.as_mut() {
            return p.pack_samples(src, self.format, out);
        }
        let dither = if self.dithering {
            Some(&mut self.dither)
        } else {
            None
        };
        convert(src, self.format, out, dither)
    }
}

struct WasapiOutput(SharedStream);

impl Output for WasapiOutput {
    fn format(&self) -> OutFormat {
        let f = self.0.format();
        OutFormat {
            rate: f.rate,
            channels: f.channels,
            mask: f.mask,
        }
    }

    fn device_format(&self) -> DeviceFormat {
        let f = self.0.format();
        DeviceFormat {
            rate: f.rate,
            channels: f.channels,
            sample: f.sample_format(),
            exclusive: false,
        }
    }

    fn buffer_frames(&self) -> u32 {
        self.0.buffer_frames()
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        Ok(self.0.padding()?)
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        Ok(self.0.write(frames, fill)?)
    }

    fn start(&mut self) -> Result<(), OutputError> {
        Ok(self.0.start()?)
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(self.0.stop()?)
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        Ok(self.0.reset()?)
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        let _ = crate::sys::sync::wait_any(&[self.0.event(), wake], timeout_ms);
    }
}

/// WASAPI exclusive mode. The device takes one whole period per event
/// ([`ExclusiveStream`]), so every write converts exactly one period of engine frames
/// (whatever `frames` asks) while the device wants one and does nothing otherwise;
/// [`Output::buffer_frames`] covers both device buffers and [`Output::padding`] comes
/// from the device clock, so the engine's "free = buffer − padding" loop and its
/// audible-position bookkeeping work unchanged.
struct ExclusiveOutput {
    stream: ExclusiveStream,
    conv: Converter,
    /// One period of engine samples.
    scratch: Vec<f32>,
}

impl ExclusiveOutput {
    fn new(stream: ExclusiveStream) -> ExclusiveOutput {
        let conv = Converter::new(stream.format().format);
        ExclusiveOutput::with(stream, conv)
    }

    /// A DoP stream: payload samples packed under markers.
    fn dop(stream: ExclusiveStream) -> ExclusiveOutput {
        let f = stream.format();
        ExclusiveOutput::with(stream, Converter::dop(f.format, f.channels))
    }

    fn with(stream: ExclusiveStream, conv: Converter) -> ExclusiveOutput {
        let n = stream.period_frames() as usize * usize::from(stream.format().channels);
        ExclusiveOutput {
            conv,
            scratch: vec![0.0; n],
            stream,
        }
    }
}

impl Output for ExclusiveOutput {
    fn format(&self) -> OutFormat {
        let f = self.stream.format();
        OutFormat {
            rate: f.rate,
            channels: f.channels,
            mask: f.mask,
        }
    }

    fn device_format(&self) -> DeviceFormat {
        let f = self.stream.format();
        DeviceFormat {
            rate: f.rate,
            channels: f.channels,
            sample: f.format,
            exclusive: true,
        }
    }

    fn buffer_frames(&self) -> u32 {
        self.stream.period_frames().saturating_mul(2)
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        let queued = self.stream.queued()?;
        // While a period is due, at most the playing buffer is queued: a coarse device
        // clock must not hide the free buffer from the engine.
        Ok(if self.stream.is_due() {
            queued.min(self.stream.period_frames())
        } else {
            queued
        })
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        if frames == 0 {
            return Ok(());
        }
        let ExclusiveOutput {
            stream,
            conv,
            scratch,
        } = self;
        stream.write(&mut |bytes| {
            fill(scratch.as_mut_slice());
            conv.run(scratch, bytes);
        })?;
        Ok(())
    }

    fn start(&mut self) -> Result<(), OutputError> {
        Ok(self.stream.start()?)
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(self.stream.stop()?)
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        Ok(self.stream.reset()?)
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        self.stream.wait(wake, timeout_ms);
    }

    fn set_source(&mut self, source_bits: u32, processed: bool) {
        self.conv.set_source(source_bits, processed);
    }

    fn dop(&self) -> bool {
        self.conv.dop.is_some()
    }
}

/// Where the null device's frames go.
enum Sink {
    /// Frames are dropped.
    Discard,
    /// Capture of the engine's samples.
    Floats(Arc<Mutex<Vec<f32>>>),
    /// Capture of the converted device bytes.
    Bytes(Arc<Mutex<Vec<u8>>>),
}

/// Null / capture / simulated device with a 100 ms buffer. Paced (null, paced capture,
/// real-time simulation) it is drained by the wall clock; otherwise (capture) it is
/// emptied into the sink at once and never underruns. With a converter it behaves like
/// a device in that sample format (exclusive simulation).
struct NullOutput {
    format: OutFormat,
    buffer: u32,
    queued: f64,
    last: Instant,
    running: bool,
    /// Drained by the wall clock (not lossless).
    paced: bool,
    sink: Sink,
    scratch: Vec<f32>,
    conv: Option<Converter>,
    /// Converted samples of one write.
    bytes: Vec<u8>,
    exclusive: bool,
}

impl NullOutput {
    /// Paced exactly when nothing is captured; see [`NullOutput::paced`].
    fn new(format: OutFormat, sink: Sink, conv: Option<Converter>, exclusive: bool) -> NullOutput {
        let buffer = format.rate / 10;
        let n = buffer as usize * format.channels as usize;
        let bytes = conv.as_ref().map_or(0, |c| n * c.format.bytes_per_sample());
        NullOutput {
            format,
            buffer,
            queued: 0.0,
            last: Instant::now(),
            running: false,
            paced: matches!(sink, Sink::Discard),
            sink,
            scratch: vec![0.0; n],
            conv,
            bytes: vec![0; bytes],
            exclusive,
        }
    }

    /// Drains by the wall clock even while capturing.
    fn paced(mut self) -> NullOutput {
        self.paced = true;
        self
    }

    fn drain(&mut self) {
        let now = Instant::now();
        if self.running {
            let el = now.duration_since(self.last).as_secs_f64() * f64::from(self.format.rate);
            self.queued = (self.queued - el).max(0.0);
        }
        self.last = now;
    }
}

impl Output for NullOutput {
    fn format(&self) -> OutFormat {
        self.format
    }

    fn device_format(&self) -> DeviceFormat {
        DeviceFormat {
            rate: self.format.rate,
            channels: self.format.channels,
            sample: self.conv.as_ref().map_or(SampleFormat::F32, |c| c.format),
            exclusive: self.exclusive,
        }
    }

    fn buffer_frames(&self) -> u32 {
        self.buffer
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        if !self.paced {
            return Ok(0);
        }
        self.drain();
        Ok(self.queued.ceil() as u32)
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        let frames = frames.min(self.buffer);
        let n = frames as usize * self.format.channels as usize;
        let buf = &mut self.scratch[..n];
        fill(buf);
        let len = match self.conv.as_mut() {
            Some(conv) => conv.run(buf, &mut self.bytes),
            None => 0,
        };
        let poisoned = || OutputError::msg("capture sink poisoned");
        match &self.sink {
            Sink::Floats(sink) => sink.lock().map_err(|_| poisoned())?.extend_from_slice(buf),
            Sink::Bytes(sink) => {
                let mut s = sink.lock().map_err(|_| poisoned())?;
                s.extend_from_slice(&self.bytes[..len]);
            }
            Sink::Discard => {}
        }
        if self.paced {
            self.drain();
            self.queued += f64::from(frames);
        }
        Ok(())
    }

    fn start(&mut self) -> Result<(), OutputError> {
        self.drain();
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        self.drain();
        self.running = false;
        Ok(())
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        self.queued = 0.0;
        Ok(())
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        let t = if self.paced { 10 } else { 1 };
        let _ = wake.wait(timeout_ms.min(t));
    }

    fn lossless(&self) -> bool {
        !self.paced
    }

    fn set_source(&mut self, source_bits: u32, processed: bool) {
        if let Some(c) = self.conv.as_mut() {
            c.set_source(source_bits, processed);
        }
    }

    fn dop(&self) -> bool {
        self.conv.as_ref().is_some_and(|c| c.dop.is_some())
    }
}

/// Integer value of each little-endian device sample in `bytes`: the 24-bit value for
/// both 24-bit layouts (the 24-in-32 low byte is dropped), the raw bit pattern for
/// `F32`. For checking the bytes captured by a [`SimDevice`].
pub fn device_samples(bytes: &[u8], format: SampleFormat) -> Vec<i32> {
    bytes
        .chunks_exact(format.bytes_per_sample())
        .map(|b| match format {
            SampleFormat::I16 => i32::from(i16::from_le_bytes([b[0], b[1]])),
            SampleFormat::I24Packed => i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8,
            SampleFormat::I24In32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) >> 8,
            SampleFormat::I32 | SampleFormat::F32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        })
        .collect()
}

/// What decides whether playback is bit-perfect (README §8.1; Preferences › Output
/// shows "Bit-perfect: yes/no (reason)").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathState {
    /// The open output's [`Output::device_format`].
    pub device: DeviceFormat,
    /// The playing source (rate, channels, bits; 0 bits = floating point / lossy).
    pub source: StreamHint,
    /// Volume in dB (0 = unity).
    pub volume_db: f32,
    /// ReplayGain mode is not Off.
    pub replaygain: bool,
    /// Equalizer enabled.
    pub eq: bool,
    /// Playback speed (1.00 = off).
    pub speed: f32,
    /// Crossfade enabled (longer than 0 s).
    pub crossfade: bool,
}

impl PathState {
    /// The first processing stage that changes the samples, if any.
    fn dsp(&self) -> Option<&'static str> {
        if self.volume_db != 0.0 {
            Some("volume is not 0 dB")
        } else if self.replaygain {
            Some("ReplayGain is on")
        } else if self.eq {
            Some("equalizer is on")
        } else if (self.speed - 1.0).abs() >= 1e-4 {
            Some("speed is not 1.00×")
        } else if self.crossfade {
            Some("crossfade is on")
        } else if self.device.rate != self.source.rate {
            Some("sample rate is converted")
        } else if self.device.channels != self.source.channels && self.source.channels != 1 {
            Some("channels are remixed")
        } else {
            None
        }
    }

    /// The `processed` flag for [`Output::set_source`]: some stage changes the samples
    /// (volume, ReplayGain, EQ, speed, crossfade, resampling, remixing).
    pub fn processed(&self) -> bool {
        self.dsp().is_some()
    }
}

/// `Ok` when playback is bit-perfect (README §8.1): exclusive mode, volume 0 dB,
/// ReplayGain off, EQ off, speed 1.00×, no crossfade, no resampling or remixing (a mono
/// source copied to more channels is untouched) and a device format that holds every
/// source bit ([`holds_source`]). Otherwise the short reason for
/// `Bit-perfect: no (<reason>)`. Sources wider than 24 bits never are: the chain
/// carries `f32` samples, whose 24-bit mantissa rounds a 32-bit integer source.
pub fn bit_perfect(s: &PathState) -> Result<(), &'static str> {
    if !s.device.exclusive {
        return Err("shared mode");
    }
    if let Some(reason) = s.dsp() {
        return Err(reason);
    }
    if !holds_source(s.device.sample, s.source.bits) {
        return Err("device format is narrower than the source");
    }
    if s.source.bits > 24 {
        return Err("source is wider than 24 bits");
    }
    Ok(())
}

/// True when `format` carries every bit of a source of `bits` (0 = floating point):
/// integer sources need as many valid bits (`F32` holds up to 24), floating-point
/// sources need `F32` or `I32`.
pub fn holds_source(format: SampleFormat, bits: u32) -> bool {
    match format {
        SampleFormat::F32 => bits <= 24,
        SampleFormat::I32 => bits <= 32,
        f => bits != 0 && bits <= f.valid_bits(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::convert::int_to_f32;
    use SampleFormat::{I24In32, I24Packed, F32, I16, I32};

    fn xorshift(state: &mut u32) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        *state
    }

    fn sim(formats: Vec<(u32, SampleFormat)>) -> (OutputKind, Arc<Mutex<Vec<u8>>>) {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let kind = OutputKind::Simulated(SimDevice {
            format: NULL_FORMAT,
            formats,
            sink: Some(Arc::clone(&sink)),
        });
        (kind, sink)
    }

    fn stereo(rate: u32, bits: u32) -> StreamHint {
        StreamHint {
            rate,
            channels: 2,
            mask: 0x3,
            bits,
        }
    }

    /// Writes `samples` through `out` the way the engine does (start, then writes of
    /// at most one buffer).
    fn play(out: &mut dyn Output, samples: &[f32]) {
        let ch = out.format().channels as usize;
        out.start().expect("start");
        let mut pos = 0;
        while pos < samples.len() {
            let left = ((samples.len() - pos) / ch) as u32;
            let frames = out.buffer_frames().min(left);
            out.write(frames, &mut |buf| {
                buf.copy_from_slice(&samples[pos..pos + buf.len()]);
            })
            .expect("write");
            pos += frames as usize * ch;
        }
    }

    /// Opens a capturing simulated device that takes only `format` at 44.1 kHz, plays
    /// `samples` (from a `bits` source, `processed` as given) and decodes the bytes.
    fn through(
        format: SampleFormat,
        bits: u32,
        processed: Option<bool>,
        samples: &[f32],
    ) -> Vec<i32> {
        let (kind, sink) = sim(vec![(44100, format)]);
        let mut out = kind.open_for(Some(stereo(44100, bits))).expect("open");
        assert_eq!(
            out.device_format(),
            DeviceFormat {
                rate: 44100,
                channels: 2,
                sample: format,
                exclusive: true
            }
        );
        if let Some(p) = processed {
            out.set_source(bits, p);
        }
        play(out.as_mut(), samples);
        let bytes = sink.lock().expect("sink").clone();
        assert_eq!(bytes.len(), samples.len() * format.bytes_per_sample());
        device_samples(&bytes, format)
    }

    #[test]
    fn sixteen_bit_source_is_bit_exact_through_an_exclusive_device() {
        let values: Vec<i32> = (i16::MIN..=i16::MAX).map(i32::from).collect();
        let src: Vec<f32> = values.iter().map(|&v| int_to_f32(16, v)).collect();
        assert_eq!(through(I16, 16, Some(false), &src), values);
        // Wider devices carry the same integers shifted up, still without dither.
        let widened: Vec<i32> = values.iter().map(|v| v << 8).collect();
        assert_eq!(through(I24In32, 16, Some(false), &src), widened);
        assert_eq!(through(I24Packed, 16, Some(false), &src), widened);
        let widened: Vec<i32> = values.iter().map(|v| v << 16).collect();
        assert_eq!(through(I32, 16, Some(false), &src), widened);
    }

    #[test]
    fn twenty_four_bit_source_is_bit_exact_through_an_exclusive_device() {
        let mut state = 0x2468_ACE1u32;
        let mut values: Vec<i32> = vec![-8_388_608, -8_388_607, -1, 0, 1, 8_388_606, 8_388_607, 0];
        values.extend((0..100_000).map(|_| ((xorshift(&mut state) as i32) << 8) >> 8));
        let src: Vec<f32> = values.iter().map(|&v| int_to_f32(24, v)).collect();
        assert_eq!(through(I24In32, 24, Some(false), &src), values);
        assert_eq!(through(I24Packed, 24, Some(false), &src), values);
        let widened: Vec<i32> = values.iter().map(|v| v << 8).collect();
        assert_eq!(through(I32, 24, Some(false), &src), widened);
        // The 24-in-32 container keeps its low byte zero.
        let (kind, sink) = sim(vec![(44100, I24In32)]);
        let mut out = kind.open_for(Some(stereo(44100, 24))).expect("open");
        out.set_source(24, false);
        play(out.as_mut(), &src);
        let bytes = sink.lock().expect("sink").clone();
        assert!(bytes.chunks_exact(4).all(|b| b[0] == 0));
    }

    /// Counts samples that differ from `exact` and checks they stay within ±1 LSB.
    fn dithered(got: &[i32], exact: &[i32]) -> usize {
        assert_eq!(got.len(), exact.len());
        for (g, e) in got.iter().zip(exact) {
            assert!((g - e).abs() <= 1, "{g} vs {e}");
        }
        got.iter().zip(exact).filter(|(g, e)| g != e).count()
    }

    #[test]
    fn processed_or_wider_sources_are_dithered() {
        let mut state = 7u32;
        let values: Vec<i32> = (0..40_000)
            .map(|_| i32::from(xorshift(&mut state) as u16 as i16) / 2)
            .collect();
        let src: Vec<f32> = values.iter().map(|&v| int_to_f32(16, v)).collect();
        // Processed audio on a 16-bit device: TPDF dither changes about a quarter of
        // the samples by one step.
        let changed = dithered(&through(I16, 16, Some(true), &src), &values);
        let share = changed as f64 / values.len() as f64;
        assert!((0.15..0.35).contains(&share), "dithered share {share}");
        // Without set_source the output assumes processed float audio.
        let changed = dithered(&through(I16, 16, None, &src), &values);
        assert!(changed > values.len() / 10);
        // A 24-bit source on a 16-bit device is dithered even when untouched.
        let v24: Vec<i32> = values.iter().map(|v| (v << 8) + 77).collect();
        let s24: Vec<f32> = v24.iter().map(|&v| int_to_f32(24, v)).collect();
        let rounded: Vec<i32> = v24
            .iter()
            .map(|&v| (f64::from(v) / 256.0).round() as i32)
            .collect();
        assert!(dithered(&through(I16, 24, Some(false), &s24), &rounded) > 0);
        // 32-bit integer devices never dither.
        let exact: Vec<i32> = values.iter().map(|v| v << 16).collect();
        assert_eq!(through(I32, 16, Some(true), &src), exact);
        // Same seed, same noise: conversion is deterministic.
        assert_eq!(
            through(I16, 16, Some(true), &src),
            through(I16, 16, Some(true), &src)
        );
    }

    #[test]
    fn simulated_device_negotiates_like_exclusive_mode() {
        // A 44.1 kHz 24-bit source on a device with 48 kHz/24-bit and 44.1 kHz/16-bit:
        // the source rate wins (16-bit, dithered) over resampling.
        let (kind, _) = sim(vec![(48000, I24In32), (44100, I16)]);
        let out = kind.open_for(Some(stereo(44100, 24))).expect("open");
        assert_eq!(
            (out.format().rate, out.device_format().sample),
            (44100, I16)
        );
        let (kind, _) = sim(vec![(48000, I24In32), (96000, I24In32)]);
        let out = kind.open_for(Some(stereo(44100, 24))).expect("open");
        assert_eq!(out.format().rate, 48000, "nearest higher rate");
        // Mono sources keep their layout on a simulated device.
        let out = kind
            .open_for(Some(StreamHint {
                rate: 48000,
                channels: 1,
                mask: 0,
                bits: 16,
            }))
            .expect("open");
        assert_eq!(
            out.format(),
            OutFormat {
                rate: 48000,
                channels: 1,
                mask: 0x4
            }
        );
        // Without a hint: the device layout, negotiated as floating point.
        let (kind, _) = sim(Vec::new());
        let out = kind.open().expect("open");
        assert_eq!(
            out.device_format(),
            DeviceFormat {
                rate: 48000,
                channels: 2,
                sample: I32,
                exclusive: true
            }
        );
        assert!(kind.is_exclusive());
        assert!(!OutputKind::null().is_exclusive());
        assert!(!OutputKind::wasapi(100).is_exclusive());
    }

    #[test]
    fn exclusive_failure_falls_back_to_shared() {
        // 12345 Hz is never a candidate for a 44.1 kHz source.
        let (kind, sink) = sim(vec![(12345, I16)]);
        let hint = Some(stereo(44100, 16));
        let err = kind.open_for(hint).err().expect("no candidate is accepted");
        assert!(err.exclusive && !err.device_lost);
        assert_eq!(
            err.message,
            "Exclusive mode unavailable: no supported format"
        );
        let (mut out, notice) = kind.open_or_shared(hint).expect("shared fallback");
        assert_eq!(notice.map(|e| e.message), Some(err.message.clone()));
        assert_eq!(out.device_format(), DeviceFormat::shared(NULL_FORMAT));
        out.set_source(16, false);
        play(out.as_mut(), &[0.5, -0.25]);
        let bytes = sink.lock().expect("sink").clone();
        assert_eq!(
            device_samples(&bytes, F32),
            vec![0.5f32.to_bits() as i32, (-0.25f32).to_bits() as i32]
        );
    }

    #[test]
    fn null_and_capture_outputs_are_unchanged() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let kind = OutputKind::Capture {
            format: NULL_FORMAT,
            sink: Arc::clone(&sink),
        };
        let (mut out, notice) = kind.open_or_shared(Some(stereo(44100, 16))).expect("open");
        assert!(notice.is_none());
        assert!(out.lossless());
        assert_eq!(out.format(), NULL_FORMAT, "shared kinds ignore the hint");
        assert_eq!(out.device_format(), DeviceFormat::shared(NULL_FORMAT));
        out.set_source(16, false);
        play(out.as_mut(), &[0.1, 0.2, 0.3, 0.4]);
        assert_eq!(*sink.lock().expect("sink"), vec![0.1, 0.2, 0.3, 0.4]);
        let mut null = OutputKind::null().open().expect("null");
        assert!(!null.lossless());
        assert_eq!(null.device_format(), DeviceFormat::shared(NULL_FORMAT));
        assert_eq!(null.padding().expect("padding"), 0);
    }

    #[test]
    fn paced_capture_drains_in_real_time_and_records_every_frame() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let kind = OutputKind::PacedCapture {
            format: NULL_FORMAT,
            sink: Arc::clone(&sink),
        };
        assert!(!kind.is_exclusive());
        let mut out = kind.open().expect("open");
        assert!(!out.lossless(), "the engine pads underruns with silence");
        assert_eq!(out.device_format(), DeviceFormat::shared(NULL_FORMAT));
        let buffer = out.buffer_frames();
        assert_eq!(buffer, NULL_FORMAT.rate / 10);
        out.write(buffer, &mut |buf| buf.fill(0.25)).expect("write");
        assert_eq!(
            out.padding().expect("padding"),
            buffer,
            "nothing drains before start"
        );
        out.start().expect("start");
        std::thread::sleep(std::time::Duration::from_millis(30));
        let pad = out.padding().expect("padding");
        assert!(pad < buffer, "drained by the wall clock: {pad}");
        out.write(buffer - pad, &mut |buf| buf.fill(-0.5))
            .expect("write");
        out.stop().expect("stop");
        let held = out.padding().expect("padding");
        std::thread::sleep(std::time::Duration::from_millis(15));
        assert_eq!(
            out.padding().expect("padding"),
            held,
            "a stopped device holds its data"
        );
        out.reset().expect("reset");
        assert_eq!(out.padding().expect("padding"), 0);
        let ch = usize::from(NULL_FORMAT.channels);
        let first = buffer as usize * ch;
        let recorded = sink.lock().expect("sink");
        assert_eq!(recorded.len(), first + (buffer - pad) as usize * ch);
        assert!(recorded[..first].iter().all(|&s| s == 0.25));
        assert!(recorded[first..].iter().all(|&s| s == -0.5));
    }

    #[test]
    fn settings_choose_the_output() {
        let mut s = OutputSettings::default();
        assert!(matches!(
            OutputKind::configured_with(&s, false),
            OutputKind::Wasapi {
                buffer_ms: 100,
                device: None,
                exclusive: false
            }
        ));
        s.device = "{0.0.0.00000000}.{abc}".to_owned();
        s.exclusive = true;
        s.buffer_ms = 250;
        match OutputKind::configured_with(&s, false) {
            OutputKind::Wasapi {
                buffer_ms,
                device,
                exclusive,
            } => {
                assert_eq!(buffer_ms, 250);
                assert_eq!(device.as_deref(), Some("{0.0.0.00000000}.{abc}"));
                assert!(exclusive);
            }
            _ => panic!("expected WASAPI"),
        }
        // Null runs never open a device; exclusive mode is simulated in real time.
        match OutputKind::configured_with(&s, true) {
            OutputKind::Simulated(sim) => {
                assert!(sim.formats.is_empty() && sim.sink.is_none());
            }
            _ => panic!("expected a simulated device"),
        }
        s.exclusive = false;
        assert!(matches!(
            OutputKind::configured_with(&s, true),
            OutputKind::Null { .. }
        ));
        // An ASIO driver (Faz 34): its channels; never loaded in null runs.
        s.device = "asio:USB Audio ASIO Driver".to_owned();
        s.asio_channel_offset = 2;
        s.asio_mono = true;
        let kind = OutputKind::configured_with(&s, false);
        assert!(kind.is_exclusive() && kind.fixed_layout());
        match kind {
            OutputKind::Asio { target, buffer_ms } => {
                assert_eq!(target.driver, "USB Audio ASIO Driver");
                assert_eq!((target.first_channel, target.mono), (2, true));
                assert_eq!(buffer_ms, 250);
            }
            _ => panic!("expected ASIO"),
        }
        let kind = OutputKind::configured_with(&s, true);
        assert!(matches!(kind, OutputKind::Simulated(_)));
        assert!(!kind.fixed_layout());
    }

    fn path(sample: SampleFormat, bits: u32) -> PathState {
        PathState {
            device: DeviceFormat {
                rate: 44100,
                channels: 2,
                sample,
                exclusive: true,
            },
            source: stereo(44100, bits),
            volume_db: 0.0,
            replaygain: false,
            eq: false,
            speed: 1.0,
            crossfade: false,
        }
    }

    #[test]
    fn bit_perfect_conditions() {
        let ok = path(I16, 16);
        assert_eq!(bit_perfect(&ok), Ok(()));
        assert!(!ok.processed());
        assert_eq!(bit_perfect(&path(I24In32, 24)), Ok(()));
        assert_eq!(bit_perfect(&path(I32, 24)), Ok(()));
        assert_eq!(bit_perfect(&path(F32, 24)), Ok(()));
        assert_eq!(
            bit_perfect(&path(I32, 0)),
            Ok(()),
            "float source, 32-bit device"
        );
        let with = |f: &dyn Fn(&mut PathState)| {
            let mut s = ok;
            f(&mut s);
            s
        };
        let cases: [(PathState, &str); 9] = [
            (with(&|s| s.device.exclusive = false), "shared mode"),
            (with(&|s| s.volume_db = -0.5), "volume is not 0 dB"),
            (with(&|s| s.replaygain = true), "ReplayGain is on"),
            (with(&|s| s.eq = true), "equalizer is on"),
            (with(&|s| s.speed = 1.05), "speed is not 1.00×"),
            (with(&|s| s.crossfade = true), "crossfade is on"),
            (with(&|s| s.source.rate = 48000), "sample rate is converted"),
            (with(&|s| s.source.channels = 6), "channels are remixed"),
            (
                with(&|s| s.source.bits = 24),
                "device format is narrower than the source",
            ),
        ];
        for (state, reason) in cases {
            assert_eq!(bit_perfect(&state), Err(reason));
            // Everything but the mode and the bit depth is processing (dither input).
            let dsp = reason != "shared mode" && !reason.starts_with("device");
            assert_eq!(state.processed(), dsp, "{reason}");
        }
        // A mono source copied to both channels stays untouched.
        assert_eq!(bit_perfect(&with(&|s| s.source.channels = 1)), Ok(()));
        // Speed within the engine's bypass tolerance counts as 1.00×.
        assert_eq!(bit_perfect(&with(&|s| s.speed = 1.00001)), Ok(()));
        // 32-bit integer sources are rounded to the f32 chain's 24-bit mantissa.
        let wide = path(I32, 32);
        assert_eq!(bit_perfect(&wide), Err("source is wider than 24 bits"));
        assert!(!wide.processed());
        // The mode is reported before anything else.
        let shared_loud = with(&|s| {
            s.device.exclusive = false;
            s.volume_db = -3.0;
        });
        assert_eq!(bit_perfect(&shared_loud), Err("shared mode"));
    }

    #[test]
    fn holding_the_source_bits() {
        assert!(holds_source(I16, 16));
        assert!(holds_source(I16, 8));
        assert!(!holds_source(I16, 24));
        assert!(!holds_source(I16, 0));
        assert!(holds_source(I24Packed, 24));
        assert!(holds_source(I24In32, 20));
        assert!(!holds_source(I24In32, 32));
        assert!(!holds_source(I24In32, 0));
        assert!(holds_source(I32, 32));
        assert!(holds_source(I32, 0));
        assert!(holds_source(F32, 24));
        assert!(holds_source(F32, 0));
        assert!(!holds_source(F32, 32));
        // Consistent with the dither policy: what holds the source is never dithered.
        for f in [F32, I16, I24Packed, I24In32, I32] {
            for bits in [0u32, 8, 16, 20, 24, 32] {
                if holds_source(f, bits) {
                    assert!(!needs_dither(bits, false, f), "{f:?} {bits}");
                }
            }
        }
    }

    #[test]
    fn device_sample_decoding() {
        assert_eq!(
            device_samples(&[0x00, 0x80, 0xFF, 0x7F], I16),
            vec![-32768, 32767]
        );
        assert_eq!(
            device_samples(&[0x01, 0x00, 0x80], I24Packed),
            vec![-8_388_607]
        );
        assert_eq!(
            device_samples(&[0x00, 0xFF, 0xFF, 0x7F], I24In32),
            vec![8_388_607]
        );
        assert_eq!(
            device_samples(&[0x00, 0x00, 0x00, 0x80], I32),
            vec![i32::MIN]
        );
        assert_eq!(
            device_samples(&[1, 2, 3], I16),
            vec![0x0201],
            "partial sample ignored"
        );
    }

    #[test]
    fn dop_outputs_open_at_the_exact_rate_and_pack_payloads() {
        let hint = stereo(176_400, 24);
        // A device that takes 176.4 kHz only as packed 24-bit: that one is used.
        let (kind, sink) = sim(vec![(176_400, I24Packed), (88_200, I24In32)]);
        let mut out = kind.open_dop(hint).expect("dop");
        assert!(out.dop());
        assert_eq!(
            out.device_format(),
            DeviceFormat {
                rate: 176_400,
                channels: 2,
                sample: I24Packed,
                exclusive: true
            }
        );
        // Dither and processing announcements change nothing; 0.0 is idle.
        out.set_source(24, true);
        let payload = [
            dop::payload_sample(0x1234),
            dop::payload_sample(0xABCD),
            0.0,
            dop::payload_sample(0x0001),
        ];
        play(out.as_mut(), &payload);
        let bytes = sink.lock().expect("sink").clone();
        assert_eq!(
            bytes,
            vec![0x34, 0x12, 0x05, 0xCD, 0xAB, 0x05, 0x69, 0x69, 0xFA, 0x01, 0x00, 0xFA]
        );
        // PCM opens of the same device do not pack.
        let pcm = kind.open_for(Some(stereo(88_200, 24))).expect("pcm");
        assert!(!pcm.dop());
        // No DoP format at the DoP rate, or a float-only device: refused, nothing
        // negotiated (no other rate, no float).
        let (kind, _) = sim(vec![(88_200, I24In32), (176_400, F32), (176_400, I16)]);
        assert_eq!(kind.open_dop(hint).err(), Some(dop::REASON_FORMAT));
        // Shared-mode kinds never carry DoP.
        let shared = OutputKind::Capture {
            format: NULL_FORMAT,
            sink: Arc::new(Mutex::new(Vec::new())),
        };
        for kind in [OutputKind::null(), OutputKind::wasapi(100), shared] {
            assert_eq!(kind.open_dop(hint).err(), Some(dop::REASON_SHARED));
        }
        // The preferred 24-in-32 container comes first; a mono file opens mono when the
        // device takes it (the front pair is only the second choice).
        let (kind, _) = sim(vec![(352_800, I32), (352_800, I24In32)]);
        let mono = StreamHint {
            rate: 352_800,
            channels: 1,
            mask: 0x4,
            bits: 24,
        };
        let out = kind.open_dop(mono).expect("mono");
        assert_eq!(
            (out.format().channels, out.device_format().sample),
            (1, I24In32)
        );
        let (kind, _) = sim(vec![]);
        let out = kind.open_dop(hint).expect("any");
        assert_eq!(out.device_format().sample, I24In32);
    }
}
