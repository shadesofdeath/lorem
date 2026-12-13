//! Encoders backed by system and vendored libraries: Media Foundation (AAC, HE-AAC, MP3,
//! WMA, ALAC, FLAC), WavPack and Monkey's Audio.
//!
//! Each encoder is planned before it is created: [`SystemFormat::plan`] (or
//! [`plan_mf`], [`plan_wavpack`], [`plan_ape`]) tells, without touching a file, whether
//! the format can take a [`PcmSpec`] and what will be stored: the rate (Media Foundation
//! encoders take a fixed set; other rates are converted with
//! [`crate::audio::dsp::resample::Resampler`] to the nearest one), the depth and the
//! bitrate the encoder offers nearest to the request. Inputs no setting can serve, such
//! as MP3 with six channels, are [`TranscodeError::Unsupported`] with a message for the
//! user; nothing is downmixed here.
//!
//! Threading: the encoders are `Send` and may be created, fed and finished on any
//! thread (worker threads need no COM setup: the Media Foundation calls join the
//! multithreaded apartment themselves). Every encoder removes its output (and a WavPack
//! correction file) when it fails or is dropped without [`Encoder::finish`], and
//! finishing without any audio is an error: none of these formats has an empty file.

use super::quantize::Quantizer;
use super::{Encoder, PcmSpec, TranscodeError};
use crate::audio::dsp::channels::default_mask;
use crate::audio::dsp::resample::Resampler;
use crate::sys::ape::{self, ApeWriter};
use crate::sys::mf::{self, EncodeFormat, EncoderCaps, MfEncoder};
use crate::sys::wavpack::{self, Compression, Hybrid, HybridRate, WavPackWriter};
use std::path::Path;

/// Highest rate a lossy output gets: the encoders cut the treble far below its Nyquist
/// frequency anyway, and a few offer 96 kHz configurations players rarely expect.
const LOSSY_MAX_RATE: u32 = 48_000;

/// What an encoder stores for a given input (see [`SystemFormat::plan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputPlan {
    pub rate: u32,
    pub channels: u16,
    /// Stored bits per sample; for lossy formats the depth of the PCM handed to the
    /// encoder (16).
    pub bits: u16,
    /// Samples are stored as 32-bit float (WavPack, Monkey's Audio).
    pub float: bool,
    /// Nominal bitrate of lossy output in kbps (0 for lossless).
    pub kbps: u32,
}

impl OutputPlan {
    /// The input is converted to another rate first.
    pub fn resamples(&self, spec: &PcmSpec) -> bool {
        self.rate != spec.rate
    }
}

fn unsupported(message: impl Into<String>) -> TranscodeError {
    TranscodeError::Unsupported(message.into())
}

fn check_spec(spec: &PcmSpec) -> Result<(), TranscodeError> {
    if spec.rate == 0 || spec.channels == 0 {
        return Err(unsupported(format!(
            "Invalid input: {} Hz, {} channels",
            spec.rate, spec.channels
        )));
    }
    Ok(())
}

/// "1, 2 or 6" (English list of numbers).
fn list<T: std::fmt::Display>(items: &[T]) -> String {
    let words: Vec<String> = items.iter().map(T::to_string).collect();
    match words.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

/// "1 channel" / "6 channels".
fn channels_text(n: u16) -> String {
    if n == 1 {
        "1 channel".into()
    } else {
        format!("{n} channels")
    }
}

/// The rate to convert `rate` to when a format stores only `candidates`: the rate
/// itself if possible, else the nearest one above (keeps the whole band), else the
/// highest one below, or one below that divides it evenly (88.2 kHz → 44.1 kHz rather
/// than 48 kHz) when it is nearly as high.
fn nearest_rate(rate: u32, candidates: &[u32]) -> Option<u32> {
    if candidates.contains(&rate) {
        return Some(rate);
    }
    if let Some(&above) = candidates.iter().filter(|&&c| c > rate).min() {
        return Some(above);
    }
    let best = candidates.iter().copied().max()?;
    let even = candidates
        .iter()
        .copied()
        .filter(|&c| c > 0 && rate.is_multiple_of(c) && u64::from(c) * 10 >= u64::from(best) * 9)
        .max();
    Some(even.unwrap_or(best))
}

/// The value of `offered` nearest to `want` (the higher one of two equally near).
fn nearest_value(want: u32, offered: &[u32]) -> Option<u32> {
    offered
        .iter()
        .copied()
        .min_by_key(|&v| (v.abs_diff(want), std::cmp::Reverse(v)))
}

// ---- Media Foundation ----------------------------------------------------------------

/// Settings of a Media Foundation encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MfOptions {
    pub format: EncodeFormat,
    /// Target bitrate of lossy formats in kbps: the nearest one the encoder offers at
    /// the output rate and channel count is used. 0 = [`MfOptions::default_kbps`].
    pub kbps: u32,
    /// Stored depth of FLAC and ALAC, normally the depth of the source: the next depth
    /// the encoder stores up from this is used (FLAC 8/16/24, ALAC 16/24/32), or its
    /// deepest. Lossy formats are fed 16-bit PCM.
    pub bits: u16,
    /// TPDF dither when quantizing to the stored or fed depth (for float or deeper
    /// sources; integer sources of the same depth stay exact without it).
    pub dither: bool,
}

impl MfOptions {
    /// `format` at its default bitrate, 16-bit, without dither.
    pub fn new(format: EncodeFormat) -> MfOptions {
        MfOptions {
            format,
            kbps: 0,
            bits: 16,
            dither: false,
        }
    }

    /// Bitrate used when none is given: AAC 256, HE-AAC 64, MP3 320, WMA 192 kbps.
    pub fn default_kbps(format: EncodeFormat) -> u32 {
        match format {
            EncodeFormat::Aac => 256,
            EncodeFormat::HeAac => 64,
            EncodeFormat::Mp3 => 320,
            EncodeFormat::Wma => 192,
            EncodeFormat::Flac | EncodeFormat::Alac => 0,
        }
    }
}

fn mf_caps(format: EncodeFormat) -> Result<&'static EncoderCaps, TranscodeError> {
    mf::encoder_caps(format)
        .ok_or_else(|| unsupported(format!("This Windows has no {} encoder", format.name())))
}

/// Output rate, channels and depth of `format` for `spec` (bitrate aside).
fn mf_layout(spec: &PcmSpec, opts: &MfOptions) -> Result<OutputPlan, TranscodeError> {
    check_spec(spec)?;
    let caps = mf_caps(opts.format)?;
    let name = opts.format.name();
    let channels = spec.channels;
    let counts = caps.channel_counts();
    if !counts.contains(&channels) {
        return Err(unsupported(format!(
            "{name} takes {} channels, not {channels}",
            list(&counts)
        )));
    }
    let lossless = opts.format.is_lossless();
    let bits = if lossless {
        let mut depths: Vec<u16> = caps
            .types
            .iter()
            .filter(|t| t.channels == channels && caps.input_bits.contains(&t.bits))
            .map(|t| t.bits)
            .collect();
        depths.sort_unstable();
        depths.dedup();
        let up = depths.iter().copied().find(|&b| b >= opts.bits);
        up.or_else(|| depths.last().copied()).ok_or_else(|| {
            unsupported(format!("{name} cannot store {}", channels_text(channels)))
        })?
    } else if caps.input_bits.contains(&16) {
        16
    } else {
        caps.input_bits.first().copied().unwrap_or(16)
    };
    let mut rates: Vec<u32> = caps
        .types
        .iter()
        .filter(|t| t.channels == channels && (!lossless || t.bits == bits))
        .map(|t| t.rate)
        .collect();
    if !lossless && rates.iter().any(|&r| r <= LOSSY_MAX_RATE) {
        rates.retain(|&r| r <= LOSSY_MAX_RATE);
    }
    let rate = nearest_rate(spec.rate, &rates)
        .ok_or_else(|| unsupported(format!("{name} cannot store {}", channels_text(channels))))?;
    Ok(OutputPlan {
        rate,
        channels,
        bits,
        float: false,
        kbps: 0,
    })
}

/// Bitrates (kbps) the system encoder of `format` offers for `spec` once converted to
/// the rate it would store (empty for lossless formats and impossible inputs), for a
/// bitrate choice in the user interface.
pub fn mf_bitrates(format: EncodeFormat, spec: &PcmSpec) -> Vec<u32> {
    match (
        mf_layout(spec, &MfOptions::new(format)),
        mf::encoder_caps(format),
    ) {
        (Ok(plan), Some(caps)) => caps.bitrates(plan.rate, plan.channels),
        _ => Vec::new(),
    }
}

/// What a Media Foundation encode of `spec` with `opts` stores, or why it cannot.
pub fn plan_mf(spec: &PcmSpec, opts: &MfOptions) -> Result<OutputPlan, TranscodeError> {
    let mut plan = mf_layout(spec, opts)?;
    if !opts.format.is_lossless() {
        let caps = mf_caps(opts.format)?;
        let want = if opts.kbps == 0 {
            MfOptions::default_kbps(opts.format)
        } else {
            opts.kbps
        };
        plan.kbps =
            nearest_value(want, &caps.bitrates(plan.rate, plan.channels)).ok_or_else(|| {
                unsupported(format!(
                    "{} cannot encode {} at {} Hz",
                    opts.format.name(),
                    channels_text(plan.channels),
                    plan.rate
                ))
            })?;
    }
    Ok(plan)
}

/// Converts `spec` to the rate of `plan` when they differ.
fn resampler_for(spec: &PcmSpec, plan: &OutputPlan) -> Result<Option<Resampler>, TranscodeError> {
    if !plan.resamples(spec) {
        return Ok(None);
    }
    Resampler::new(spec.rate, plan.rate, usize::from(spec.channels))
        .map(Some)
        .map_err(|e| {
            unsupported(format!(
                "Cannot convert {} Hz to {} Hz: {e}",
                spec.rate, plan.rate
            ))
        })
}

/// Little-endian PCM of `bits` into `out` (replacing its contents); 8-bit unsigned as
/// in WAV.
fn pack(samples: &[i32], bits: u16, out: &mut Vec<u8>) {
    out.clear();
    let width = usize::from(bits / 8);
    out.reserve(samples.len() * width);
    if width == 1 {
        out.extend(samples.iter().map(|&s| (s as u8) ^ 0x80));
    } else {
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes()[..width]);
        }
    }
}

fn whole_frames(interleaved: &[f32], channels: usize) -> Result<(), TranscodeError> {
    if !interleaved.len().is_multiple_of(channels) {
        return Err(TranscodeError::Encoder("Partial frame".into()));
    }
    Ok(())
}

/// AAC, HE-AAC, MP3, WMA, FLAC or ALAC through the system encoder ([`MfEncoder`]).
pub struct MfFileEncoder {
    inner: MfEncoder,
    plan: OutputPlan,
    channels: usize,
    resampler: Option<Resampler>,
    quantizer: Quantizer,
    resampled: Vec<f32>,
    ints: Vec<i32>,
    bytes: Vec<u8>,
}

impl MfFileEncoder {
    /// Plans the encode ([`plan_mf`]) and starts writing `path`.
    pub fn create(
        path: &Path,
        spec: &PcmSpec,
        opts: &MfOptions,
    ) -> Result<MfFileEncoder, TranscodeError> {
        let plan = plan_mf(spec, opts)?;
        let resampler = resampler_for(spec, &plan)?;
        let params = mf::EncodeParams {
            format: opts.format,
            rate: plan.rate,
            channels: plan.channels,
            bits: plan.bits,
            kbps: plan.kbps,
        };
        let inner = MfEncoder::create(path, &params).map_err(|e| mf_error(opts.format, e))?;
        Ok(MfFileEncoder {
            inner,
            plan,
            channels: usize::from(spec.channels),
            resampler,
            quantizer: Quantizer::new(plan.bits, opts.dither),
            resampled: Vec::new(),
            ints: Vec::new(),
            bytes: Vec::new(),
        })
    }

    pub fn plan(&self) -> &OutputPlan {
        &self.plan
    }

    /// Quantizes and encodes samples at the output rate.
    fn push(&mut self, samples: &[f32]) -> Result<(), TranscodeError> {
        if samples.is_empty() {
            return Ok(());
        }
        self.ints.clear();
        self.quantizer.quantize_into(samples, &mut self.ints);
        pack(&self.ints, self.plan.bits, &mut self.bytes);
        let format = self.inner.params().format;
        self.inner
            .write(&self.bytes)
            .map_err(|e| mf_error(format, e))
    }
}

fn mf_error(format: EncodeFormat, e: crate::sys::SysError) -> TranscodeError {
    TranscodeError::Encoder(format!("{} encoder: {e}", format.name()))
}

impl Encoder for MfFileEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError> {
        whole_frames(interleaved, self.channels)?;
        match self.resampler.as_mut() {
            Some(r) => {
                let mut out = std::mem::take(&mut self.resampled);
                out.clear();
                r.process(interleaved, &mut out);
                let result = self.push(&out);
                self.resampled = out;
                result
            }
            None => self.push(interleaved),
        }
    }

    fn finish(mut self: Box<Self>) -> Result<(), TranscodeError> {
        if let Some(r) = self.resampler.as_mut() {
            let mut tail = Vec::new();
            r.finish(&mut tail);
            self.push(&tail)?;
        }
        if self.inner.frames() == 0 {
            return Err(TranscodeError::Encoder("No audio to encode".into()));
        }
        let format = self.inner.params().format;
        self.inner.finish().map_err(|e| mf_error(format, e))
    }
}

// ---- WavPack ---------------------------------------------------------------------------

/// Settings of a WavPack encode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavPackOptions {
    /// Stored depth of integer samples, 8–32 (normally the depth of the source).
    pub bits: u16,
    /// Store 32-bit float samples (float sources); `bits` is then ignored.
    pub float: bool,
    pub compression: Compression,
    /// Extra encode processing, 0–6 (see [`wavpack::WriterParams::extra`]).
    pub extra: u8,
    /// Lossy hybrid mode, optionally with a correction file; `None` = lossless.
    pub hybrid: Option<Hybrid>,
    /// Store the MD5 of the audio.
    pub md5: bool,
    /// TPDF dither when quantizing to `bits`.
    pub dither: bool,
}

impl Default for WavPackOptions {
    /// 16-bit lossless, normal mode, MD5 on.
    fn default() -> WavPackOptions {
        WavPackOptions {
            bits: 16,
            float: false,
            compression: Compression::Normal,
            extra: 0,
            hybrid: None,
            md5: true,
            dither: false,
        }
    }
}

/// What a WavPack encode of `spec` with `opts` stores, or why it cannot. WavPack takes
/// any rate and up to 4096 channels.
pub fn plan_wavpack(spec: &PcmSpec, opts: &WavPackOptions) -> Result<OutputPlan, TranscodeError> {
    check_spec(spec)?;
    if spec.channels > 4096 {
        return Err(unsupported(format!(
            "WavPack takes up to 4096 channels, not {}",
            spec.channels
        )));
    }
    if i32::try_from(spec.rate).is_err() {
        return Err(unsupported(format!(
            "WavPack cannot store {} Hz",
            spec.rate
        )));
    }
    if !opts.float && !(8..=32).contains(&opts.bits) {
        return Err(unsupported(format!(
            "WavPack stores 8 to 32 bits per sample, not {}",
            opts.bits
        )));
    }
    if opts.extra > 6 {
        return Err(unsupported(format!(
            "WavPack extra processing goes up to 6, not {}",
            opts.extra
        )));
    }
    match opts.hybrid.map(|h| h.rate) {
        Some(HybridRate::BitsPerSample(b)) if !(2.0..=23.9).contains(&b) => {
            return Err(unsupported(format!(
                "WavPack hybrid mode takes 2.0 to 23.9 bits per sample, not {b}"
            )));
        }
        Some(HybridRate::Kbps(k)) if !(24.0..=9600.0).contains(&k) => {
            return Err(unsupported(format!(
                "WavPack hybrid mode takes 24 to 9600 kbps, not {k}"
            )));
        }
        _ => {}
    }
    Ok(OutputPlan {
        rate: spec.rate,
        channels: spec.channels,
        bits: if opts.float { 32 } else { opts.bits },
        float: opts.float,
        kbps: 0,
    })
}

/// WavPack (`.wv`, plus `.wvc` in hybrid mode with a correction file) through
/// [`WavPackWriter`].
pub struct WavPackFileEncoder {
    inner: WavPackWriter,
    plan: OutputPlan,
    channels: usize,
    /// `None` for float output (samples go in as `f32` bit patterns).
    quantizer: Option<Quantizer>,
    ints: Vec<i32>,
}

impl WavPackFileEncoder {
    /// Plans the encode ([`plan_wavpack`]) and starts writing `path` (and the
    /// correction file next to it). Without a speaker mask in `spec` the standard one
    /// for the channel count is stored.
    pub fn create(
        path: &Path,
        spec: &PcmSpec,
        opts: &WavPackOptions,
    ) -> Result<WavPackFileEncoder, TranscodeError> {
        let plan = plan_wavpack(spec, opts)?;
        let mask = if spec.mask != 0 {
            spec.mask
        } else {
            default_mask(usize::from(spec.channels))
        };
        let params = wavpack::WriterParams {
            rate: plan.rate,
            channels: plan.channels,
            channel_mask: mask,
            bits: plan.bits,
            float: plan.float,
            compression: opts.compression,
            extra: opts.extra,
            hybrid: opts.hybrid,
            md5: opts.md5,
        };
        let inner = WavPackWriter::create(path, &params).map_err(wavpack_error)?;
        Ok(WavPackFileEncoder {
            inner,
            plan,
            channels: usize::from(spec.channels),
            quantizer: (!plan.float).then(|| Quantizer::new(plan.bits, opts.dither)),
            ints: Vec::new(),
        })
    }

    pub fn plan(&self) -> &OutputPlan {
        &self.plan
    }
}

fn wavpack_error(e: String) -> TranscodeError {
    TranscodeError::Encoder(format!("WavPack: {e}"))
}

impl Encoder for WavPackFileEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError> {
        whole_frames(interleaved, self.channels)?;
        self.ints.clear();
        match self.quantizer.as_mut() {
            Some(q) => q.quantize_into(interleaved, &mut self.ints),
            None => self
                .ints
                .extend(interleaved.iter().map(|&x| x.to_bits() as i32)),
        }
        self.inner.write(&self.ints).map_err(wavpack_error)
    }

    fn finish(self: Box<Self>) -> Result<(), TranscodeError> {
        if self.inner.frames() == 0 {
            return Err(TranscodeError::Encoder("No audio to encode".into()));
        }
        self.inner.finish().map_err(wavpack_error)
    }
}

// ---- Monkey's Audio ------------------------------------------------------------------------

/// Settings of a Monkey's Audio encode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApeOptions {
    /// Stored depth: 8, 16, 24 or 32 (other depths go up to the next of these).
    pub bits: u16,
    /// Store 32-bit float samples (float sources); `bits` is then ignored.
    pub float: bool,
    /// [`ape::LEVEL_FAST`] … [`ape::LEVEL_INSANE`].
    pub level: i32,
    /// TPDF dither when quantizing to the stored depth.
    pub dither: bool,
    /// Upper bound of the frames to come, when known: sizes the seek table to fit
    /// (else the header reserves room for the longest possible stream, 233 KB at the
    /// fast to high levels). More audio than this fails the encode.
    pub max_frames: Option<u64>,
}

impl Default for ApeOptions {
    /// 16-bit at the normal level, length unknown.
    fn default() -> ApeOptions {
        ApeOptions {
            bits: 16,
            float: false,
            level: ape::LEVEL_NORMAL,
            dither: false,
            max_frames: None,
        }
    }
}

/// What a Monkey's Audio encode of `spec` with `opts` stores, or why it cannot.
/// Monkey's Audio takes any rate and up to 32 channels.
pub fn plan_ape(spec: &PcmSpec, opts: &ApeOptions) -> Result<OutputPlan, TranscodeError> {
    check_spec(spec)?;
    if spec.channels > ape::MAX_CHANNELS {
        return Err(unsupported(format!(
            "Monkey's Audio takes up to {} channels, not {}",
            ape::MAX_CHANNELS,
            spec.channels
        )));
    }
    if i32::try_from(spec.rate).is_err() {
        return Err(unsupported(format!(
            "Monkey's Audio cannot store {} Hz",
            spec.rate
        )));
    }
    if !ape::LEVELS.contains(&opts.level) {
        return Err(unsupported(format!(
            "Unknown Monkey's Audio compression level {}",
            opts.level
        )));
    }
    let bits = match (opts.float, opts.bits) {
        (true, _) => 32,
        (false, 0..=8) => 8,
        (false, 9..=16) => 16,
        (false, 17..=24) => 24,
        (false, _) => 32,
    };
    Ok(OutputPlan {
        rate: spec.rate,
        channels: spec.channels,
        bits,
        float: opts.float,
        kbps: 0,
    })
}

/// Monkey's Audio (`.ape`) through [`ApeWriter`].
pub struct ApeFileEncoder {
    inner: ApeWriter,
    plan: OutputPlan,
    channels: usize,
    /// `None` for float output.
    quantizer: Option<Quantizer>,
    ints: Vec<i32>,
    bytes: Vec<u8>,
}

impl ApeFileEncoder {
    /// Plans the encode ([`plan_ape`]) and starts writing `path`.
    pub fn create(
        path: &Path,
        spec: &PcmSpec,
        opts: &ApeOptions,
    ) -> Result<ApeFileEncoder, TranscodeError> {
        let plan = plan_ape(spec, opts)?;
        let inner = match opts.max_frames {
            Some(max) => ApeWriter::create_sized(
                path,
                plan.rate,
                plan.channels,
                plan.bits,
                plan.float,
                opts.level,
                max.max(1),
            ),
            None => ApeWriter::create(
                path,
                plan.rate,
                plan.channels,
                plan.bits,
                plan.float,
                opts.level,
            ),
        }
        .map_err(ape_error)?;
        Ok(ApeFileEncoder {
            inner,
            plan,
            channels: usize::from(spec.channels),
            quantizer: (!plan.float).then(|| Quantizer::new(plan.bits, opts.dither)),
            ints: Vec::new(),
            bytes: Vec::new(),
        })
    }

    pub fn plan(&self) -> &OutputPlan {
        &self.plan
    }
}

fn ape_error(e: ape::WriteError) -> TranscodeError {
    match e {
        ape::WriteError::Io(e) => TranscodeError::Io(e),
        ape::WriteError::Ape(ape::ApeError(6000)) => {
            TranscodeError::Encoder("Monkey's Audio: more audio than announced".into())
        }
        e => TranscodeError::Encoder(format!("Monkey's Audio: {e}")),
    }
}

impl Encoder for ApeFileEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError> {
        whole_frames(interleaved, self.channels)?;
        match self.quantizer.as_mut() {
            Some(q) => {
                self.ints.clear();
                q.quantize_into(interleaved, &mut self.ints);
                pack(&self.ints, self.plan.bits, &mut self.bytes);
            }
            None => {
                self.bytes.clear();
                for &x in interleaved {
                    self.bytes.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
        self.inner.write(&self.bytes).map_err(ape_error)
    }

    fn finish(self: Box<Self>) -> Result<(), TranscodeError> {
        if self.inner.frames() == 0 {
            return Err(TranscodeError::Encoder("No audio to encode".into()));
        }
        self.inner.finish().map_err(ape_error)
    }
}

// ---- all of them ----------------------------------------------------------------------------

/// One of the formats of this module with its settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SystemFormat {
    Mf(MfOptions),
    WavPack(WavPackOptions),
    Ape(ApeOptions),
}

impl SystemFormat {
    /// Display name: `AAC`, `HE-AAC`, `MP3`, `WMA`, `FLAC`, `ALAC`, `WavPack` or
    /// `Monkey's Audio`.
    pub fn name(&self) -> &'static str {
        match self {
            SystemFormat::Mf(o) => o.format.name(),
            SystemFormat::WavPack(_) => "WavPack",
            SystemFormat::Ape(_) => "Monkey's Audio",
        }
    }

    /// File extension of the output (`m4a`, `mp3`, `wma`, `flac`, `wv` or `ape`).
    pub fn extension(&self) -> &'static str {
        match self {
            SystemFormat::Mf(o) => o.format.extension(),
            SystemFormat::WavPack(_) => "wv",
            SystemFormat::Ape(_) => "ape",
        }
    }

    /// Whether this machine has the encoder (Media Foundation formats may be missing;
    /// WavPack and Monkey's Audio are built in).
    pub fn available(&self) -> bool {
        match self {
            SystemFormat::Mf(o) => mf::encoder_available(o.format),
            SystemFormat::WavPack(_) | SystemFormat::Ape(_) => true,
        }
    }

    /// What the encoder stores for `spec`, or why it cannot take it, without touching a
    /// file. `Err` is always [`TranscodeError::Unsupported`].
    pub fn plan(&self, spec: &PcmSpec) -> Result<OutputPlan, TranscodeError> {
        match self {
            SystemFormat::Mf(o) => plan_mf(spec, o),
            SystemFormat::WavPack(o) => plan_wavpack(spec, o),
            SystemFormat::Ape(o) => plan_ape(spec, o),
        }
    }

    /// Starts an encoder writing `path`, fed with frames of `spec`.
    pub fn create(&self, path: &Path, spec: &PcmSpec) -> Result<Box<dyn Encoder>, TranscodeError> {
        Ok(match self {
            SystemFormat::Mf(o) => Box::new(MfFileEncoder::create(path, spec, o)?),
            SystemFormat::WavPack(o) => Box::new(WavPackFileEncoder::create(path, spec, o)?),
            SystemFormat::Ape(o) => Box::new(ApeFileEncoder::create(path, spec, o)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_go_up_or_to_an_even_divisor() {
        let lossy = [8000, 11025, 16000, 22050, 32000, 44100, 48000];
        assert_eq!(nearest_rate(44100, &lossy), Some(44100));
        assert_eq!(nearest_rate(37800, &lossy), Some(44100));
        assert_eq!(nearest_rate(88200, &lossy), Some(44100));
        assert_eq!(nearest_rate(176_400, &lossy), Some(44100));
        assert_eq!(nearest_rate(96000, &lossy), Some(48000));
        assert_eq!(nearest_rate(50000, &lossy), Some(48000));
        let lossless = [44100, 48000, 88200, 96000, 176_400, 192_000];
        assert_eq!(nearest_rate(22050, &lossless), Some(44100));
        assert_eq!(nearest_rate(32000, &lossless), Some(44100));
        assert_eq!(nearest_rate(352_800, &lossless), Some(176_400));
        assert_eq!(nearest_rate(384_000, &lossless), Some(192_000));
        assert_eq!(nearest_rate(400_000, &lossless), Some(192_000));
        assert_eq!(nearest_rate(44100, &[]), None);
    }

    #[test]
    fn bitrates_snap_to_the_nearest_offer() {
        let offered = [96, 128, 160, 192, 256, 320];
        assert_eq!(nearest_value(200, &offered), Some(192));
        assert_eq!(nearest_value(224, &offered), Some(256));
        assert_eq!(nearest_value(1000, &offered), Some(320));
        assert_eq!(nearest_value(1, &offered), Some(96));
        assert_eq!(nearest_value(128, &[]), None);
    }

    #[test]
    fn lists_read_naturally() {
        assert_eq!(list(&[2]), "2");
        assert_eq!(list(&[1, 2]), "1 or 2");
        assert_eq!(list(&[1, 2, 6, 8]), "1, 2, 6 or 8");
        assert_eq!(channels_text(1), "1 channel");
        assert_eq!(channels_text(6), "6 channels");
    }

    #[test]
    fn packing_matches_wav() {
        let mut out = Vec::new();
        pack(&[-128, 0, 127], 8, &mut out);
        assert_eq!(out, [0x00, 0x80, 0xFF]);
        pack(&[-2, 0x1234], 16, &mut out);
        assert_eq!(out, [0xFE, 0xFF, 0x34, 0x12]);
        pack(&[-8_388_608, 0x12_3456], 24, &mut out);
        assert_eq!(out, [0x00, 0x00, 0x80, 0x56, 0x34, 0x12]);
        pack(&[i32::MIN], 32, &mut out);
        assert_eq!(out, [0x00, 0x00, 0x00, 0x80]);
    }

    #[test]
    fn wavpack_and_ape_plans() {
        let spec = PcmSpec {
            rate: 44100,
            channels: 2,
            mask: 0,
        };
        let wv = plan_wavpack(&spec, &WavPackOptions::default()).expect("plan");
        assert_eq!(
            (wv.rate, wv.channels, wv.bits, wv.float),
            (44100, 2, 16, false)
        );
        let float = WavPackOptions {
            float: true,
            ..WavPackOptions::default()
        };
        assert_eq!(plan_wavpack(&spec, &float).expect("plan").bits, 32);
        let hybrid = WavPackOptions {
            hybrid: Some(Hybrid {
                rate: HybridRate::Kbps(10.0),
                correction: false,
            }),
            ..WavPackOptions::default()
        };
        assert!(matches!(
            plan_wavpack(&spec, &hybrid),
            Err(TranscodeError::Unsupported(_))
        ));
        let odd = ApeOptions {
            bits: 20,
            ..ApeOptions::default()
        };
        assert_eq!(plan_ape(&spec, &odd).expect("plan").bits, 24);
        let many = PcmSpec {
            channels: 33,
            ..spec
        };
        let Err(TranscodeError::Unsupported(msg)) = plan_ape(&many, &ApeOptions::default()) else {
            panic!("33 channels accepted");
        };
        assert!(msg.contains("32"), "{msg}");
        let bad_level = ApeOptions {
            level: 1234,
            ..ApeOptions::default()
        };
        assert!(plan_ape(&spec, &bad_level).is_err());
        assert!(plan_ape(&PcmSpec::default(), &ApeOptions::default()).is_err());
    }
}
