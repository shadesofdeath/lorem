//! Convolver (Faz 33): runs the stream through a measured impulse response (room
//! correction, speaker or headphone simulation, reverb).
//!
//! * The impulse response (IR) is a WAV, FLAC or AIFF file read with the player's
//!   decoders ([`ImpulseResponse::load`]): mono (one filter for every channel),
//!   stereo (left → left, right → right) or 4-channel "true stereo" in the order
//!   LL, LR, RL, RR (`LR` = from the left input to the right output). At most
//!   [`MAX_SECONDS`] s, and at most [`MAX_FRAMES`] frames.
//! * [`prepare`] makes a [`Kernel`] for one stream rate, off the decode thread
//!   (the engine's `lorem-convolver` thread): the IR is resampled with rubato
//!   when its rate differs (and scaled by `ir_rate / rate`, so the filter keeps its
//!   frequency response), optionally aligned (each output channel's direct path
//!   moved to the earliest peak), measured for normalization (the peak of its
//!   frequency response) and cut into partitions whose spectra are computed once.
//! * The convolution is non-uniformly partitioned overlap-save: a head of
//!   512-frame partitions, then partitions 8× and 64× as long where they pay off
//!   (see `plan`). Every partition starts at least one of its own blocks into the
//!   IR, so its contribution to a block is known before the block starts; the head
//!   block in progress is evaluated with its not yet received samples as zeros
//!   (exact, the filter being causal). The output is therefore **sample-aligned
//!   with the input: no added latency**, whatever the call sizes.
//! * [`ConvolverStage`] is the chain stage: wet/dry mix, trim and normalization
//!   ramp over [`RAMP_MS`]; switching on or off fades over [`FADE_MS`]; a new
//!   kernel (another IR, rate or alignment) crossfades from the old one over
//!   [`FADE_MS`]. While it has no kernel it passes the samples through untouched
//!   (and a run drops it once it has faded out, so the chain is bit-identical).
//! * `process` never allocates or locks; buffers are made when a kernel is set.

use super::fft::{RealFft, Scratch};
use super::resample::Resampler;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Longest impulse response accepted, in seconds of its own rate.
pub const MAX_SECONDS: usize = 20;
/// Most frames per channel accepted (20 s at 192 kHz).
pub const MAX_FRAMES: usize = 192_000 * MAX_SECONDS;
/// Switching on or off, and a new kernel, fade over this long (ms).
pub const FADE_MS: f32 = 30.0;
/// Mix, trim and normalization changes ramp over this long (ms).
pub const RAMP_MS: f32 = 10.0;
/// Trim range (dB).
pub const MIN_GAIN_DB: f32 = -24.0;
pub const MAX_GAIN_DB: f32 = 12.0;
/// Block of the head partitions (frames).
pub const HEAD_BLOCK: usize = 512;
/// Each longer block is this many times the one before.
const BLOCK_STEP: usize = 8;
/// Longest block.
const MAX_BLOCK: usize = 32_768;
/// The plan weighs a transform this much more than a multiply-add of the same
/// count (the transforms run at a lower rate per operation).
const FFT_WEIGHT: f64 = 2.0;
/// Frames the stage handles per piece (its wet buffers).
const PIECE: usize = 1024;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Why an impulse response file cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IrError {
    NotFound,
    /// The decoders' short reason (as for playback, English).
    Unreadable(String),
    /// Not 1, 2 or 4 channels.
    Channels(u16),
    /// Longer than [`MAX_SECONDS`] / [`MAX_FRAMES`].
    TooLong,
    /// No samples.
    Empty,
    /// Every sample is zero.
    Silent,
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IrError::NotFound => f.write_str("file not found"),
            IrError::Unreadable(e) => f.write_str(e),
            IrError::Channels(n) => write!(f, "{n} channels (1, 2 or 4 are supported)"),
            IrError::TooLong => write!(f, "longer than {MAX_SECONDS} s"),
            IrError::Empty => f.write_str("no audio"),
            IrError::Silent => f.write_str("silent"),
        }
    }
}

/// A decoded impulse response at its own rate. Two are equal when they come from
/// the same load (each load has its own id).
#[derive(Clone)]
pub struct ImpulseResponse {
    id: u64,
    path: PathBuf,
    rate: u32,
    /// One vector per channel, all the same length.
    data: Vec<Vec<f32>>,
}

impl PartialEq for ImpulseResponse {
    fn eq(&self, other: &ImpulseResponse) -> bool {
        self.id == other.id
    }
}

impl fmt::Debug for ImpulseResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImpulseResponse")
            .field("id", &self.id)
            .field("path", &self.path)
            .field("rate", &self.rate)
            .field("channels", &self.channels())
            .field("frames", &self.frames())
            .finish()
    }
}

impl ImpulseResponse {
    /// An impulse response from planar samples (`data[channel][frame]`).
    pub fn new(path: PathBuf, rate: u32, data: Vec<Vec<f32>>) -> Result<ImpulseResponse, IrError> {
        let channels = data.len();
        if !matches!(channels, 1 | 2 | 4) {
            return Err(IrError::Channels(channels as u16));
        }
        if rate == 0 {
            return Err(IrError::Unreadable("no sample rate".into()));
        }
        let frames = data.iter().map(Vec::len).max().unwrap_or(0);
        if frames == 0 {
            return Err(IrError::Empty);
        }
        if frames > max_frames(rate) {
            return Err(IrError::TooLong);
        }
        let mut data = data;
        for c in &mut data {
            c.resize(frames, 0.0);
            for v in c.iter_mut() {
                if !v.is_finite() {
                    *v = 0.0;
                }
            }
        }
        if data.iter().all(|c| c.iter().all(|v| *v == 0.0)) {
            return Err(IrError::Silent);
        }
        Ok(ImpulseResponse {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            path,
            rate,
            data,
        })
    }

    /// Reads an impulse response file with the decoders (call off the UI and decode
    /// threads; Media Foundation, the decoders' fallback, needs COM).
    pub fn load(path: &Path) -> Result<ImpulseResponse, IrError> {
        if !path.exists() {
            return Err(IrError::NotFound);
        }
        let mut dec = crate::audio::decoder::open(path).map_err(|e| match e.0.as_str() {
            "file not found" => IrError::NotFound,
            _ => IrError::Unreadable(e.0),
        })?;
        let spec = dec.spec().clone();
        let ch = usize::from(spec.channels);
        if !matches!(ch, 1 | 2 | 4) {
            return Err(IrError::Channels(spec.channels));
        }
        let limit = max_frames(spec.rate);
        let mut data = vec![Vec::new(); ch];
        let mut buf = vec![0.0f32; 4096 * ch];
        loop {
            let n = dec.read(&mut buf).map_err(|e| IrError::Unreadable(e.0))?;
            if n == 0 {
                break;
            }
            if data[0].len() + n > limit {
                return Err(IrError::TooLong);
            }
            for frame in buf[..n * ch].chunks_exact(ch) {
                for (c, v) in data.iter_mut().zip(frame) {
                    c.push(*v);
                }
            }
        }
        ImpulseResponse::new(path.to_path_buf(), spec.rate, data)
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// 1, 2 or 4.
    pub fn channels(&self) -> usize {
        self.data.len()
    }

    /// Frames per channel.
    pub fn frames(&self) -> usize {
        self.data.first().map_or(0, Vec::len)
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(self.rate.max(1))
    }

    /// The samples of channel `c`.
    pub fn channel(&self, c: usize) -> &[f32] {
        self.data.get(c).map_or(&[], Vec::as_slice)
    }
}

fn max_frames(rate: u32) -> usize {
    (rate as usize).saturating_mul(MAX_SECONDS).min(MAX_FRAMES)
}

/// The convolver's settings as the engine takes them.
#[derive(Clone, Debug, PartialEq)]
pub struct ConvolverSettings {
    pub enabled: bool,
    /// The loaded impulse response; `None` (no file, or it failed to load) passes
    /// the samples through.
    pub ir: Option<Arc<ImpulseResponse>>,
    /// Scale the IR so that its frequency response peaks at 0 dB.
    pub normalize: bool,
    /// Trim (dB), [`MIN_GAIN_DB`]…[`MAX_GAIN_DB`].
    pub gain_db: f32,
    /// Wet share, 0 (dry only: off) … 1 (wet only).
    pub mix: f32,
    /// Move each output channel's direct path to the earliest peak.
    pub align: bool,
}

impl Default for ConvolverSettings {
    fn default() -> ConvolverSettings {
        ConvolverSettings {
            enabled: false,
            ir: None,
            normalize: true,
            gain_db: 0.0,
            mix: 1.0,
            align: false,
        }
    }
}

impl ConvolverSettings {
    /// The convolver changes the signal: on, with an impulse response and some wet.
    pub fn is_active(&self) -> bool {
        self.enabled && self.ir.is_some() && self.mix() > 0.0
    }

    /// The mix within 0…1 (NaN → 1).
    pub fn mix(&self) -> f32 {
        if self.mix.is_nan() {
            1.0
        } else {
            self.mix.clamp(0.0, 1.0)
        }
    }

    /// The trim within its range (NaN → 0 dB).
    pub fn gain_db(&self) -> f32 {
        if self.gain_db.is_finite() {
            self.gain_db.clamp(MIN_GAIN_DB, MAX_GAIN_DB)
        } else {
            0.0
        }
    }
}

/// What a kernel is made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KernelKey {
    /// [`ImpulseResponse::id`].
    pub ir: u64,
    pub rate: u32,
    pub align: bool,
}

/// One partition size of a kernel.
#[derive(Clone, Debug)]
struct SegmentKernel {
    block: usize,
    /// First IR frame (a multiple of `block`; at least `block` after the head).
    offset: usize,
    parts: usize,
    fft: Arc<RealFft>,
    /// `[path][part]`: the real parts of the `block + 1` bins, then the imaginary
    /// parts; scaled by `1 / (2·block)` (the inverse transform is unscaled).
    spectra: Vec<f32>,
}

impl SegmentKernel {
    fn bins(&self) -> usize {
        self.block + 1
    }

    fn spectrum(&self, path: usize, part: usize) -> (&[f32], &[f32]) {
        let bins = self.bins();
        let at = (path * self.parts + part) * 2 * bins;
        let s = &self.spectra[at..at + 2 * bins];
        s.split_at(bins)
    }
}

/// An impulse response prepared for one stream rate: the partitions' spectra.
#[derive(Clone, Debug)]
pub struct Kernel {
    key: KernelKey,
    paths: usize,
    frames: usize,
    norm_gain: f32,
    segments: Vec<SegmentKernel>,
}

impl Kernel {
    pub fn key(&self) -> KernelKey {
        self.key
    }

    /// Filter paths: 1 (mono), 2 (stereo) or 4 (true stereo).
    pub fn paths(&self) -> usize {
        self.paths
    }

    /// Length at the stream rate (frames).
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// The factor that brings the response's peak to 0 dB.
    pub fn norm_gain(&self) -> f32 {
        self.norm_gain
    }

    /// Frames the output lags the input: none (see the module docs).
    pub fn latency(&self) -> usize {
        0
    }

    /// `(block, offset, partitions)` of each partition size.
    pub fn layout(&self) -> Vec<(usize, usize, usize)> {
        self.segments
            .iter()
            .map(|s| (s.block, s.offset, s.parts))
            .collect()
    }
}

/// Prepares `ir` for a stream at `rate` (resampled when the rates differ; see the
/// module docs). Takes a while for long responses: call it off the decode thread.
pub fn prepare(ir: &ImpulseResponse, rate: u32, align: bool) -> Result<Kernel, String> {
    let rate = rate.max(1);
    let mut h = resampled(ir, rate)?;
    if align {
        align_paths(&mut h);
    }
    let frames = h.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let routes = if h.len() == 4 { 4 } else { 2 };
    let key = KernelKey {
        ir: ir.id,
        rate,
        align,
    };
    Ok(build(h, key, &plan(frames, routes)))
}

/// A kernel of the paths `h` (at the stream rate) cut as `layout` says: `(block,
/// offset, partitions)`, the first at offset 0, each next one where the previous
/// ends, at a multiple of (and at least) its own block.
fn build(mut h: Vec<Vec<f32>>, key: KernelKey, layout: &[(usize, usize, usize)]) -> Kernel {
    let frames = h.iter().map(Vec::len).max().unwrap_or(1).max(1);
    for p in &mut h {
        p.resize(frames, 0.0);
    }
    let peak = peak_gain(&h);
    let norm_gain = if peak > 1e-12 {
        (1.0 / peak) as f32
    } else {
        1.0
    };
    let segments = layout
        .iter()
        .map(|&(block, offset, parts)| segment(&h, block, offset, parts))
        .collect();
    Kernel {
        key,
        paths: h.len(),
        frames,
        norm_gain,
        segments,
    }
}

/// The IR's channels at `rate`. Resampling keeps a signal's amplitude, so the
/// samples of a filter are scaled by `ir_rate / rate` to keep its gain.
fn resampled(ir: &ImpulseResponse, rate: u32) -> Result<Vec<Vec<f32>>, String> {
    if ir.rate == rate {
        return Ok(ir.data.clone());
    }
    let ch = ir.channels();
    let mut r = Resampler::new(ir.rate, rate, ch)?;
    let frames = ir.frames();
    // The filter's response to the last samples reaches past them: zeros after
    // the response let it out whole (cut, it would change the level of an
    // impulse response whose energy is at its end).
    let reach = r.delay() as u64 * u64::from(ir.rate) / u64::from(rate) + 2;
    let padded = frames + reach as usize;
    let mut interleaved = Vec::with_capacity(padded * ch);
    for i in 0..frames {
        for c in &ir.data {
            interleaved.push(c[i]);
        }
    }
    interleaved.resize(padded * ch, 0.0);
    let mut out = Vec::new();
    r.process(&interleaved, &mut out);
    r.finish(&mut out);
    let scale = (f64::from(ir.rate) / f64::from(rate)) as f32;
    let mut planar = vec![Vec::with_capacity(out.len() / ch + 1); ch];
    for frame in out.chunks_exact(ch) {
        for (p, v) in planar.iter_mut().zip(frame) {
            p.push(v * scale);
        }
    }
    // Back to the response's own length plus what the filter added that is not
    // silent (below -120 dB of the peak).
    let peak = planar
        .iter()
        .flat_map(|p| p.iter())
        .fold(0.0f32, |m, v| m.max(v.abs()));
    let own = r.out_frames_for(frames as u64) as usize;
    let floor = peak * 1e-6;
    let end = planar
        .iter()
        .map(|p| p.iter().rposition(|v| v.abs() > floor).map_or(0, |i| i + 1))
        .max()
        .unwrap_or(0)
        .max(own);
    for p in &mut planar {
        p.truncate(end);
    }
    Ok(planar)
}

fn peak_index(h: &[f32]) -> usize {
    h.iter()
        .enumerate()
        .fold((0, 0.0f32), |(bi, bv), (i, v)| {
            if v.abs() > bv {
                (i, v.abs())
            } else {
                (bi, bv)
            }
        })
        .0
}

/// Moves each output channel's paths earlier by how much later its direct path
/// peaks than the earliest one (stereo: L → L and R → R; true stereo: LL and RR).
fn align_paths(h: &mut [Vec<f32>]) {
    // (paths into the output, its direct path).
    let outputs: &[(&[usize], usize)] = match h.len() {
        2 => &[(&[0], 0), (&[1], 1)],
        4 => &[(&[0, 2], 0), (&[1, 3], 3)],
        _ => return,
    };
    let peaks: Vec<usize> = outputs.iter().map(|(_, d)| peak_index(&h[*d])).collect();
    let first = peaks.iter().copied().min().unwrap_or(0);
    for ((paths, _), peak) in outputs.iter().zip(peaks) {
        let shift = peak - first;
        for &p in *paths {
            h[p].drain(..shift.min(h[p].len()));
        }
    }
}

/// Peak of the frequency response: the largest bin magnitude of any path; true
/// stereo adds the two paths into each output (both inputs in phase, the worst
/// case).
fn peak_gain(h: &[Vec<f32>]) -> f64 {
    let frames = h.iter().map(Vec::len).max().unwrap_or(1);
    // Twice the length (bins half as far apart as the response's detail) up to 4M
    // points, and never shorter than the paths.
    let n = (frames.next_power_of_two() * 2)
        .min(1 << 22)
        .max(frames.next_power_of_two())
        .max(4096);
    let fft = RealFft::new(n);
    let mut s = Scratch::new(n);
    let bins = fft.bins();
    let mut buf = vec![0.0f32; n];
    let (mut re, mut im) = (vec![0.0f32; bins], vec![0.0f32; bins]);
    let mut magnitude = |p: &[f32], out: &mut Vec<f64>| {
        buf.fill(0.0);
        buf[..p.len()].copy_from_slice(p);
        fft.forward(&buf, &mut re, &mut im, &mut s);
        out.clear();
        out.extend(
            re.iter()
                .zip(&im)
                .map(|(r, i)| f64::from(*r).hypot(f64::from(*i))),
        );
    };
    let (mut a, mut b) = (Vec::new(), Vec::new());
    let max = |v: &[f64]| v.iter().copied().fold(0.0, f64::max);
    if h.len() == 4 {
        let mut peak = 0.0f64;
        for (x, y) in [(0, 2), (1, 3)] {
            magnitude(&h[x], &mut a);
            magnitude(&h[y], &mut b);
            let sum: Vec<f64> = a.iter().zip(&b).map(|(p, q)| p + q).collect();
            peak = peak.max(max(&sum));
        }
        peak
    } else {
        let mut peak = 0.0f64;
        for p in h {
            magnitude(p, &mut a);
            peak = peak.max(max(&a));
        }
        peak
    }
}

/// The partition sizes for an IR of `frames` frames with `routes` paths in use
/// (`(block, offset, partitions)`): head blocks, then each 8× longer block while
/// it costs less than more partitions of the shorter one (multiply-adds per frame
/// against the longer block's transforms).
fn plan(frames: usize, routes: usize) -> Vec<(usize, usize, usize)> {
    let mac = 8.0 * routes as f64;
    // Two inputs and two outputs, `5 log2 b` operations per frame each.
    let transforms = |b: usize| 4.0 * 5.0 * (b as f64).log2() * FFT_WEIGHT;
    let mut out = Vec::new();
    let (mut block, mut offset) = (HEAD_BLOCK, 0);
    loop {
        let next = block * BLOCK_STEP;
        if next <= MAX_BLOCK && frames > next {
            let tail = frames - next;
            let stay = tail.div_ceil(block) as f64 * mac;
            let switch = tail.div_ceil(next) as f64 * mac + transforms(next);
            if switch < stay {
                out.push((block, offset, (next - offset) / block));
                offset = next;
                block = next;
                continue;
            }
        }
        out.push((block, offset, (frames - offset).div_ceil(block).max(1)));
        return out;
    }
}

fn segment(h: &[Vec<f32>], block: usize, offset: usize, parts: usize) -> SegmentKernel {
    let fft = Arc::new(RealFft::new(2 * block));
    let bins = block + 1;
    let mut s = Scratch::new(2 * block);
    let mut buf = vec![0.0f32; 2 * block];
    let mut spectra = vec![0.0f32; h.len() * parts * 2 * bins];
    let scale = 1.0 / (2 * block) as f32;
    for (p, path) in h.iter().enumerate() {
        for k in 0..parts {
            buf.fill(0.0);
            let start = (offset + k * block).min(path.len());
            let end = (start + block).min(path.len());
            buf[..end - start].copy_from_slice(&path[start..end]);
            let at = (p * parts + k) * 2 * bins;
            let (re, im) = spectra[at..at + 2 * bins].split_at_mut(bins);
            fft.forward(&buf, re, im, &mut s);
            for v in re.iter_mut().chain(im.iter_mut()) {
                *v *= scale;
            }
        }
    }
    SegmentKernel {
        block,
        offset,
        parts,
        fft,
        spectra,
    }
}

/// `y += x · h` over the bins.
#[inline]
fn mac(yr: &mut [f32], yi: &mut [f32], xr: &[f32], xi: &[f32], hr: &[f32], hi: &[f32]) {
    for (((((yr, yi), xr), xi), hr), hi) in yr
        .iter_mut()
        .zip(yi.iter_mut())
        .zip(xr)
        .zip(xi)
        .zip(hr)
        .zip(hi)
    {
        *yr += xr * hr - xi * hi;
        *yi += xr * hi + xi * hr;
    }
}

/// A stream channel convolved with a path into another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Route {
    /// Indices into `Convolver::inputs` / `outputs`.
    input: usize,
    output: usize,
    path: usize,
}

/// The routes of a `paths`-path kernel on `channels` stream channels: mono IR →
/// every channel; stereo IR → the first two (a mono stream takes the left path);
/// true stereo → the first two cross-fed (a mono stream: LL + RL). Other channels
/// are not convolved. Returns (inputs, outputs, routes).
fn routes(paths: usize, channels: usize) -> (Vec<usize>, Vec<usize>, Vec<Route>) {
    let r = |input, output, path| Route {
        input,
        output,
        path,
    };
    match (paths, channels) {
        (_, 0) => (Vec::new(), Vec::new(), Vec::new()),
        (1, n) => (
            (0..n).collect(),
            (0..n).collect(),
            (0..n).map(|c| r(c, c, 0)).collect(),
        ),
        (2, 1) => (vec![0], vec![0], vec![r(0, 0, 0)]),
        (2, _) => (vec![0, 1], vec![0, 1], vec![r(0, 0, 0), r(1, 1, 1)]),
        (_, 1) => (vec![0], vec![0], vec![r(0, 0, 0), r(0, 0, 2)]),
        (_, _) => (
            vec![0, 1],
            vec![0, 1],
            vec![r(0, 0, 0), r(1, 0, 2), r(0, 1, 1), r(1, 1, 3)],
        ),
    }
}

/// The running state of one partition size.
#[derive(Clone)]
struct SegState {
    block: usize,
    parts: usize,
    /// `offset / block` (0 for the head).
    delay: usize,
    /// Spectra kept per input: the head keeps `parts − 1`, the others
    /// `delay − 1 + parts`.
    slots: usize,
    newest: usize,
    /// Per input: the previous block, then the current one (`2·block`).
    time: Vec<f32>,
    /// Per input, per slot: `block + 1` bins.
    fdl_re: Vec<f32>,
    fdl_im: Vec<f32>,
    /// Head only, per input: the spectrum of the block in progress.
    x_re: Vec<f32>,
    x_im: Vec<f32>,
    /// Head only, per output: the older partitions' sum for the current block.
    tail_re: Vec<f32>,
    tail_im: Vec<f32>,
    /// Later partitions, per output: their output for the current block.
    acc: Vec<f32>,
    y_re: Vec<f32>,
    y_im: Vec<f32>,
    out: Vec<f32>,
    scratch: Scratch,
}

impl SegState {
    fn new(k: &SegmentKernel, inputs: usize, outputs: usize, head: bool) -> SegState {
        let (b, bins) = (k.block, k.block + 1);
        let delay = k.offset / k.block.max(1);
        let slots = if head {
            k.parts - 1
        } else {
            (delay + k.parts).saturating_sub(1).max(1)
        };
        let (x, tail, acc) = if head {
            (inputs * bins, outputs * bins, 0)
        } else {
            (0, 0, outputs * b)
        };
        SegState {
            block: b,
            parts: k.parts,
            delay,
            slots,
            newest: 0,
            time: vec![0.0; inputs * 2 * b],
            fdl_re: vec![0.0; inputs * slots * bins],
            fdl_im: vec![0.0; inputs * slots * bins],
            x_re: vec![0.0; x],
            x_im: vec![0.0; x],
            tail_re: vec![0.0; tail],
            tail_im: vec![0.0; tail],
            acc: vec![0.0; acc],
            y_re: vec![0.0; bins],
            y_im: vec![0.0; bins],
            out: vec![0.0; 2 * b],
            scratch: Scratch::new(2 * b),
        }
    }

    fn reset(&mut self) {
        self.newest = 0;
        for v in [
            &mut self.time,
            &mut self.fdl_re,
            &mut self.fdl_im,
            &mut self.x_re,
            &mut self.x_im,
            &mut self.tail_re,
            &mut self.tail_im,
            &mut self.acc,
        ] {
            v.fill(0.0);
        }
    }

    /// Where the spectrum of input `i` that is `age` blocks old (0 = newest) starts.
    fn slot_at(&self, i: usize, age: usize) -> usize {
        let slot = (self.newest + self.slots - age % self.slots) % self.slots;
        (i * self.slots + slot) * (self.block + 1)
    }

    /// The block is over: the current half becomes the previous one.
    fn shift(&mut self) {
        let b = self.block;
        for t in self.time.chunks_exact_mut(2 * b) {
            t.copy_within(b.., 0);
            t[b..].fill(0.0);
        }
    }
}

/// The convolution of a stream with one kernel: its state, not the mix.
#[derive(Clone)]
pub struct Convolver {
    kernel: Arc<Kernel>,
    channels: usize,
    inputs: Vec<usize>,
    outputs: Vec<usize>,
    routes: Vec<Route>,
    /// Bit `c`: stream channel `c` is convolved.
    mask: u64,
    segs: Vec<SegState>,
    /// Frames since the start or the last reset.
    pos: u64,
}

impl Convolver {
    /// A convolver for a stream of `channels` interleaved channels (allocates every
    /// buffer it will use).
    pub fn new(kernel: Arc<Kernel>, channels: usize) -> Convolver {
        let channels = channels.max(1);
        let (inputs, outputs, routes) = routes(kernel.paths, channels);
        let segs = kernel
            .segments
            .iter()
            .enumerate()
            .map(|(i, k)| SegState::new(k, inputs.len(), outputs.len(), i == 0))
            .collect();
        let mask = outputs
            .iter()
            .filter(|&&c| c < 64)
            .fold(0u64, |m, &c| m | 1 << c);
        Convolver {
            kernel,
            channels,
            inputs,
            outputs,
            routes,
            mask,
            segs,
            pos: 0,
        }
    }

    pub fn kernel(&self) -> &Arc<Kernel> {
        &self.kernel
    }

    /// Whether stream channel `c` is convolved (others pass through).
    pub fn convolves(&self, c: usize) -> bool {
        c < 64 && self.mask >> c & 1 == 1
    }

    /// Forgets the input (seek, new track).
    pub fn reset(&mut self) {
        for s in &mut self.segs {
            s.reset();
        }
        self.pos = 0;
    }

    /// The convolved signal of `input` (interleaved, whole frames) into `wet` (the
    /// same length): convolved channels get the convolution, the others a copy of
    /// the input. Never allocates.
    pub fn process(&mut self, input: &[f32], wet: &mut [f32]) {
        let ch = self.channels;
        let frames = input.len().min(wet.len()) / ch;
        let head_block = self.segs.first().map_or(HEAD_BLOCK, |s| s.block);
        for c in 0..ch {
            if !self.convolves(c) {
                for f in 0..frames {
                    wet[f * ch + c] = input[f * ch + c];
                }
            }
        }
        let mut done = 0;
        while done < frames {
            let fill = (self.pos % head_block as u64) as usize;
            let n = (head_block - fill).min(frames - done);
            let inp = &input[done * ch..(done + n) * ch];
            let w = &mut wet[done * ch..(done + n) * ch];
            self.piece(inp, w, n);
            done += n;
        }
    }

    /// `n` frames that stay within one head block.
    fn piece(&mut self, inp: &[f32], w: &mut [f32], n: usize) {
        let ch = self.channels;
        let Convolver {
            kernel,
            inputs,
            outputs,
            routes,
            segs,
            pos,
            ..
        } = self;
        for s in segs.iter_mut() {
            let b = s.block;
            let fill = (*pos % b as u64) as usize;
            for (i, &c) in inputs.iter().enumerate() {
                let t = &mut s.time[i * 2 * b + b + fill..i * 2 * b + b + fill + n];
                for (j, v) in t.iter_mut().enumerate() {
                    *v = inp[j * ch + c];
                }
            }
        }
        let Some((head, rest)) = segs.split_first_mut() else {
            return;
        };
        let hk = &kernel.segments[0];
        let fill = (*pos % head.block as u64) as usize;
        head_output(head, hk, inputs.len(), outputs, routes, w, ch, fill, n);
        for s in rest.iter() {
            let f = (*pos % s.block as u64) as usize;
            for (o, &c) in outputs.iter().enumerate() {
                let acc = &s.acc[o * s.block + f..o * s.block + f + n];
                for (j, a) in acc.iter().enumerate() {
                    w[j * ch + c] += a;
                }
            }
        }
        *pos += n as u64;
        if *pos % head.block as u64 == 0 {
            head_complete(head, hk, inputs.len(), outputs.len(), routes);
        }
        for (s, k) in rest.iter_mut().zip(&kernel.segments[1..]) {
            if *pos % s.block as u64 == 0 {
                later_complete(s, k, inputs.len(), outputs.len(), routes);
            }
        }
    }
}

/// The head's output for frames `fill .. fill + n` of the block in progress, its
/// unreceived samples taken as zeros.
#[allow(clippy::too_many_arguments)]
fn head_output(
    s: &mut SegState,
    k: &SegmentKernel,
    inputs: usize,
    outputs: &[usize],
    routes: &[Route],
    w: &mut [f32],
    ch: usize,
    fill: usize,
    n: usize,
) {
    let (b, bins) = (s.block, s.block + 1);
    for i in 0..inputs {
        let time = &s.time[i * 2 * b..(i + 1) * 2 * b];
        let (xr, xi) = (
            &mut s.x_re[i * bins..(i + 1) * bins],
            &mut s.x_im[i * bins..(i + 1) * bins],
        );
        k.fft.forward(time, xr, xi, &mut s.scratch);
    }
    for (o, &c) in outputs.iter().enumerate() {
        s.y_re.copy_from_slice(&s.tail_re[o * bins..(o + 1) * bins]);
        s.y_im.copy_from_slice(&s.tail_im[o * bins..(o + 1) * bins]);
        for r in routes.iter().filter(|r| r.output == o) {
            let (hr, hi) = k.spectrum(r.path, 0);
            let xr = &s.x_re[r.input * bins..(r.input + 1) * bins];
            let xi = &s.x_im[r.input * bins..(r.input + 1) * bins];
            mac(&mut s.y_re, &mut s.y_im, xr, xi, hr, hi);
        }
        k.fft.inverse(&s.y_re, &s.y_im, &mut s.out, &mut s.scratch);
        for (j, v) in s.out[b + fill..b + fill + n].iter().enumerate() {
            w[j * ch + c] = *v;
        }
    }
}

/// The head block is complete: its spectrum joins the delay line and the older
/// partitions' sum for the next block is made.
fn head_complete(
    s: &mut SegState,
    k: &SegmentKernel,
    inputs: usize,
    outputs: usize,
    routes: &[Route],
) {
    let bins = s.block + 1;
    if s.slots > 0 {
        s.newest = (s.newest + 1) % s.slots;
        for i in 0..inputs {
            let at = (i * s.slots + s.newest) * bins;
            s.fdl_re[at..at + bins].copy_from_slice(&s.x_re[i * bins..(i + 1) * bins]);
            s.fdl_im[at..at + bins].copy_from_slice(&s.x_im[i * bins..(i + 1) * bins]);
        }
    }
    s.tail_re[..outputs * bins].fill(0.0);
    s.tail_im[..outputs * bins].fill(0.0);
    if s.parts > 1 {
        for r in routes {
            for part in 1..s.parts {
                let (hr, hi) = k.spectrum(r.path, part);
                let at = s.slot_at(r.input, part - 1);
                let (tr, ti) = (
                    &mut s.tail_re[r.output * bins..(r.output + 1) * bins],
                    &mut s.tail_im[r.output * bins..(r.output + 1) * bins],
                );
                mac(
                    tr,
                    ti,
                    &s.fdl_re[at..at + bins],
                    &s.fdl_im[at..at + bins],
                    hr,
                    hi,
                );
            }
        }
    }
    s.shift();
}

/// A later partition size's block is complete: its spectrum joins the delay line
/// and the output for its next block is made.
fn later_complete(
    s: &mut SegState,
    k: &SegmentKernel,
    inputs: usize,
    outputs: usize,
    routes: &[Route],
) {
    let (b, bins) = (s.block, s.block + 1);
    s.newest = (s.newest + 1) % s.slots;
    for i in 0..inputs {
        let slot = s.newest;
        let at = (i * s.slots + slot) * bins;
        let time = &s.time[i * 2 * b..(i + 1) * 2 * b];
        let (re, im) = (&mut s.fdl_re[at..at + bins], &mut s.fdl_im[at..at + bins]);
        k.fft.forward(time, re, im, &mut s.scratch);
    }
    for o in 0..outputs {
        s.y_re.fill(0.0);
        s.y_im.fill(0.0);
        for r in routes.iter().filter(|r| r.output == o) {
            for part in 0..s.parts {
                let (hr, hi) = k.spectrum(r.path, part);
                let at = s.slot_at(r.input, s.delay - 1 + part);
                mac(
                    &mut s.y_re,
                    &mut s.y_im,
                    &s.fdl_re[at..at + bins],
                    &s.fdl_im[at..at + bins],
                    hr,
                    hi,
                );
            }
        }
        k.fft.inverse(&s.y_re, &s.y_im, &mut s.out, &mut s.scratch);
        s.acc[o * b..(o + 1) * b].copy_from_slice(&s.out[b..]);
    }
    s.shift();
}

/// A gain moving in a straight line to its target.
#[derive(Clone, Copy, Debug)]
struct Ramp {
    v: f32,
    target: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    fn at(v: f32) -> Ramp {
        Ramp {
            v,
            target: v,
            step: 0.0,
            left: 0,
        }
    }

    /// Heads for `target` over `frames` (a ramp already heading there goes on).
    fn set(&mut self, target: f32, frames: u32) {
        if target == self.target {
            return;
        }
        self.target = target;
        if frames == 0 || target == self.v {
            self.jump();
        } else {
            self.step = (target - self.v) / frames as f32;
            self.left = frames;
        }
    }

    fn jump(&mut self) {
        self.v = self.target;
        self.left = 0;
    }

    #[inline]
    fn next(&mut self) -> f32 {
        if self.left > 0 {
            self.left -= 1;
            self.v = if self.left == 0 {
                self.target
            } else {
                self.v + self.step
            };
        }
        self.v
    }

    fn idle(&self) -> bool {
        self.left == 0
    }
}

/// The convolver as a stage of the DSP chain (see the module docs): the
/// convolution of the current kernel (and of the previous one while a new one
/// fades in) mixed with the dry signal. Channels no kernel convolves stay
/// untouched.
#[derive(Clone)]
pub struct ConvolverStage {
    rate: u32,
    channels: usize,
    /// The settings ask for the convolver (on, an impulse response, some wet).
    wanted: bool,
    /// Convolving: wanted and a kernel present.
    active: bool,
    normalize: bool,
    cur: Option<Box<Convolver>>,
    prev: Option<Box<Convolver>>,
    /// `prev`'s normalization while it fades out.
    prev_scale: f32,
    dry: Ramp,
    /// Mix × trim.
    wet: Ramp,
    /// `cur`'s normalization.
    scale: Ramp,
    /// `cur`'s share against `prev` (1: `cur` only).
    xf: Ramp,
    wet_cur: Vec<f32>,
    wet_prev: Vec<f32>,
}

impl ConvolverStage {
    /// A stage for `channels` interleaved channels at `rate`, passing everything
    /// through until it has settings and a kernel.
    pub fn new(rate: u32, channels: usize) -> ConvolverStage {
        let channels = channels.max(1);
        ConvolverStage {
            rate: rate.max(1),
            channels,
            wanted: false,
            active: false,
            normalize: true,
            cur: None,
            prev: None,
            prev_scale: 1.0,
            dry: Ramp::at(1.0),
            wet: Ramp::at(0.0),
            scale: Ramp::at(1.0),
            xf: Ramp::at(1.0),
            wet_cur: vec![0.0; PIECE * channels],
            wet_prev: vec![0.0; PIECE * channels],
        }
    }

    fn frames(&self, ms: f32) -> u32 {
        ((self.rate as f32 * ms / 1000.0) as u32).max(1)
    }

    fn scale_of(&self, c: &Convolver) -> f32 {
        if self.normalize {
            c.kernel().norm_gain()
        } else {
            1.0
        }
    }

    /// Follows `s`; `kernel` is the kernel made for this stream (none while it is
    /// being prepared: the one in use goes on, or the samples pass through). A
    /// new kernel crossfades from the old one; other changes ramp.
    pub fn configure(&mut self, s: &ConvolverSettings, kernel: Option<&Arc<Kernel>>) {
        let (fade, ramp) = (self.frames(FADE_MS), self.frames(RAMP_MS));
        self.wanted = s.is_active();
        self.normalize = s.normalize;
        if let Some(k) = kernel.filter(|_| self.wanted) {
            let same = self
                .cur
                .as_ref()
                .is_some_and(|c| c.kernel().key() == k.key());
            if !same {
                let new = Box::new(Convolver::new(Arc::clone(k), self.channels));
                let audible = self.wet.v != 0.0 || !self.wet.idle();
                match self.cur.take() {
                    Some(old) if audible => {
                        self.prev_scale = self.scale.v;
                        self.prev = Some(old);
                        self.xf = Ramp::at(0.0);
                        self.xf.set(1.0, fade);
                    }
                    _ => {
                        self.prev = None;
                        self.xf = Ramp::at(1.0);
                    }
                }
                self.scale = Ramp::at(self.scale_of(&new));
                self.cur = Some(new);
            }
        }
        let active = self.wanted && self.cur.is_some();
        let mix = s.mix();
        let trim = super::gain::db_to_lin(s.gain_db());
        let (dry, wet) = if active {
            (1.0 - mix, mix * trim)
        } else {
            (1.0, 0.0)
        };
        let frames = if active != self.active { fade } else { ramp };
        self.active = active;
        self.dry.set(dry, frames);
        self.wet.set(wet, frames);
        if let Some(c) = self.cur.as_deref() {
            let scale = self.scale_of(c);
            self.scale.set(scale, ramp);
        }
    }

    /// The kernel in use.
    pub fn kernel(&self) -> Option<&Arc<Kernel>> {
        self.cur.as_ref().map(|c| c.kernel())
    }

    /// The settings ask for the convolver (whether or not its kernel is ready).
    pub fn is_wanted(&self) -> bool {
        self.wanted
    }

    /// The stage changes the samples (convolving, or fading in or out).
    pub fn is_active(&self) -> bool {
        self.cur.is_some()
            && !(self.dry.idle() && self.wet.idle() && self.dry.v == 1.0 && self.wet.v == 0.0)
    }

    /// Nothing to do any more: not wanted and faded out (the chain drops it).
    pub fn is_idle(&self) -> bool {
        !self.wanted && !self.is_active()
    }

    /// Frames the output lags the input: none.
    pub fn latency(&self) -> usize {
        0
    }

    /// Drops the previous kernel once the crossfade from it is over (call between
    /// buffers: it frees memory).
    pub fn maintain(&mut self) {
        if self.prev.is_some() && self.xf.idle() {
            self.prev = None;
        }
        if !self.wanted && !self.is_active() {
            self.cur = None;
        }
    }

    /// Forgets the input (seek, new run) and lands on the settings without a fade.
    pub fn reset(&mut self) {
        if let Some(c) = self.cur.as_mut() {
            c.reset();
        }
        self.prev = None;
        self.xf = Ramp::at(1.0);
        self.dry.jump();
        self.wet.jump();
        self.scale.jump();
        if !self.wanted {
            self.cur = None;
        }
    }

    /// Processes interleaved frames in place. Never allocates.
    pub fn process(&mut self, data: &mut [f32]) {
        if !self.is_active() {
            return;
        }
        let ch = self.channels;
        let ConvolverStage {
            cur,
            prev,
            prev_scale,
            dry,
            wet,
            scale,
            xf,
            wet_cur,
            wet_prev,
            ..
        } = self;
        let Some(cur) = cur.as_mut() else {
            return;
        };
        for piece in data.chunks_mut(PIECE * ch) {
            let n = piece.len() - piece.len() % ch;
            cur.process(&piece[..n], &mut wet_cur[..n]);
            if let Some(p) = prev.as_mut() {
                p.process(&piece[..n], &mut wet_prev[..n]);
            }
            for (f, frame) in piece[..n].chunks_exact_mut(ch).enumerate() {
                let (d, w, sc) = (dry.next(), wet.next(), scale.next());
                let x = if prev.is_some() { xf.next() } else { 1.0 };
                for (c, s) in frame.iter_mut().enumerate() {
                    let i = f * ch + c;
                    let a = cur.convolves(c);
                    let b = prev.as_ref().is_some_and(|p| p.convolves(c));
                    if !a && !b {
                        continue;
                    }
                    let mut y = if a { sc * wet_cur[i] } else { *s };
                    if prev.is_some() {
                        let z = if b { *prev_scale * wet_prev[i] } else { *s };
                        y = x * y + (1.0 - x) * z;
                    }
                    *s = d * *s + w * y;
                }
            }
        }
    }
}

/// A finished kernel job.
type Prepared = (KernelKey, Result<Arc<Kernel>, String>);

/// Prepares kernels on a worker thread (`lorem-convolver`, started on the first
/// request) and keeps the recent ones (for the current impulse response only).
pub struct KernelService {
    jobs: Option<std::sync::mpsc::Sender<(Arc<ImpulseResponse>, KernelKey)>>,
    results: std::sync::mpsc::Receiver<Prepared>,
    results_tx: std::sync::mpsc::Sender<Prepared>,
    /// Called on the worker thread after each finished job.
    notify: Option<Box<dyn Fn() + Send>>,
    cache: Vec<Arc<Kernel>>,
    pending: Vec<KernelKey>,
    failed: Vec<(KernelKey, String)>,
}

/// Kernels kept for other rates or alignments of the same impulse response.
const CACHE: usize = 4;

impl KernelService {
    pub fn new(notify: Box<dyn Fn() + Send>) -> KernelService {
        let (results_tx, results) = std::sync::mpsc::channel();
        KernelService {
            jobs: None,
            results,
            results_tx,
            notify: Some(notify),
            cache: Vec::new(),
            pending: Vec::new(),
            failed: Vec::new(),
        }
    }

    fn key(ir: &ImpulseResponse, rate: u32, align: bool) -> KernelKey {
        KernelKey {
            ir: ir.id(),
            rate: rate.max(1),
            align,
        }
    }

    /// The kernel of `ir` for `rate`, if it is ready; otherwise it is asked for
    /// (and the notifier runs once it is).
    pub fn get(
        &mut self,
        ir: &Arc<ImpulseResponse>,
        rate: u32,
        align: bool,
    ) -> Option<Arc<Kernel>> {
        let key = Self::key(ir, rate, align);
        if let Some(k) = self.cache.iter().find(|k| k.key() == key) {
            return Some(Arc::clone(k));
        }
        self.request(ir, key);
        None
    }

    /// Like [`KernelService::get`], waiting up to `timeout` for the kernel.
    pub fn wait(
        &mut self,
        ir: &Arc<ImpulseResponse>,
        rate: u32,
        align: bool,
        timeout: std::time::Duration,
    ) -> Option<Arc<Kernel>> {
        if let Some(k) = self.get(ir, rate, align) {
            return Some(k);
        }
        let key = Self::key(ir, rate, align);
        let until = std::time::Instant::now() + timeout;
        while self.pending.contains(&key) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match self.results.recv_timeout(left) {
                Ok(r) => self.store(r),
                Err(_) => break,
            }
        }
        self.cache.iter().find(|k| k.key() == key).cloned()
    }

    /// Takes the finished jobs; true if a kernel arrived.
    pub fn collect(&mut self) -> bool {
        let mut any = false;
        while let Ok(r) = self.results.try_recv() {
            any |= r.1.is_ok();
            self.store(r);
        }
        any
    }

    /// Why the kernel of `ir` for `rate` could not be made, if it failed.
    pub fn failure(&self, ir: &ImpulseResponse, rate: u32, align: bool) -> Option<&str> {
        let key = Self::key(ir, rate, align);
        self.failed
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, e)| e.as_str())
    }

    fn store(&mut self, (key, result): Prepared) {
        self.pending.retain(|k| *k != key);
        match result {
            Ok(k) => {
                self.cache.retain(|c| c.key() != key);
                self.cache.push(k);
                if self.cache.len() > CACHE {
                    self.cache.remove(0);
                }
            }
            Err(e) => self.failed.push((key, e)),
        }
    }

    fn request(&mut self, ir: &Arc<ImpulseResponse>, key: KernelKey) {
        if self.pending.contains(&key) || self.failed.iter().any(|(k, _)| *k == key) {
            return;
        }
        // Kernels of another impulse response are no longer wanted.
        self.cache.retain(|c| c.key().ir == key.ir);
        self.failed.retain(|(k, _)| k.ir == key.ir);
        if self.jobs.is_none() {
            self.spawn();
        }
        let sent = self
            .jobs
            .as_ref()
            .is_some_and(|j| j.send((Arc::clone(ir), key)).is_ok());
        if sent {
            self.pending.push(key);
        } else {
            self.failed.push((key, "convolver thread stopped".into()));
        }
    }

    fn spawn(&mut self) {
        let (tx, rx) = std::sync::mpsc::channel::<(Arc<ImpulseResponse>, KernelKey)>();
        let results = self.results_tx.clone();
        let notify = self.notify.take().unwrap_or_else(|| Box::new(|| {}));
        let spawned = std::thread::Builder::new()
            .name("lorem-convolver".into())
            .spawn(move || {
                while let Ok((ir, key)) = rx.recv() {
                    let result = prepare(&ir, key.rate, key.align).map(Arc::new);
                    if results.send((key, result)).is_err() {
                        break;
                    }
                    notify();
                }
            });
        if spawned.is_ok() {
            self.jobs = Some(tx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{channel, max_abs_step, sine, white_noise};
    use crate::audio::fixtures::{write_aiff, write_flac, write_wav, Pcm};

    fn key() -> KernelKey {
        KernelKey {
            ir: 0,
            rate: 48_000,
            align: false,
        }
    }

    /// Feeds `x` (interleaved) through `c` in calls of varying sizes.
    fn run(c: &mut Convolver, x: &[f32], ch: usize, seed: u32) -> Vec<f32> {
        let mut out = vec![0.0; x.len()];
        let sizes = white_noise(x.len() / ch + 1, 1.0, seed);
        let (mut at, mut i) = (0, 0);
        while at < x.len() {
            let n = (((sizes[i] + 1.0) * 150.0) as usize + 1) * ch;
            let n = n.min(x.len() - at);
            c.process(&x[at..at + n], &mut out[at..at + n]);
            at += n;
            i += 1;
        }
        out
    }

    /// The expected wet signal by direct convolution (in f64), routed like the
    /// convolver; frames `from .. to` only.
    fn direct(x: &[f32], ch: usize, h: &[Vec<f32>], from: usize, to: usize) -> Vec<f64> {
        let (inputs, outputs, rs) = routes(h.len(), ch);
        let mut out = vec![0.0f64; (to - from) * ch];
        for c in 0..ch {
            if !outputs.contains(&c) {
                for f in from..to {
                    out[(f - from) * ch + c] = f64::from(x[f * ch + c]);
                }
            }
        }
        for r in &rs {
            let (ic, oc) = (inputs[r.input], outputs[r.output]);
            let p = &h[r.path];
            for f in from..to {
                let mut acc = 0.0f64;
                for (k, hv) in p.iter().enumerate().take(f + 1) {
                    acc += f64::from(*hv) * f64::from(x[(f - k) * ch + ic]);
                }
                out[(f - from) * ch + oc] += acc;
            }
        }
        out
    }

    fn max_diff(got: &[f32], want: &[f64]) -> f64 {
        got.iter()
            .zip(want)
            .map(|(g, w)| (f64::from(*g) - w).abs())
            .fold(0.0, f64::max)
    }

    fn paths(n: usize, len: usize, seed: u32) -> Vec<Vec<f32>> {
        (0..n)
            .map(|p| white_noise(len, 0.2, seed + p as u32 * 101))
            .collect()
    }

    #[test]
    fn partitioned_convolution_matches_direct_convolution() {
        // (layout, IR length): one size, several sizes, a later size starting two
        // of its blocks in, IRs shorter than and exactly at partition edges.
        type Layout = &'static [(usize, usize, usize)];
        let layouts: [(Layout, usize); 7] = [
            (&[(16, 0, 1)], 1),
            (&[(16, 0, 1)], 16),
            (&[(16, 0, 7)], 100),
            (&[(16, 0, 4), (64, 64, 3), (256, 256, 2)], 700),
            (&[(16, 0, 4), (64, 64, 3), (256, 256, 2)], 257),
            (&[(16, 0, 8), (64, 128, 2)], 255),
            (&[(32, 0, 2), (64, 64, 3), (256, 256, 1)], 400),
        ];
        let ch = 2;
        let x = white_noise(3000 * ch, 0.8, 9);
        for (i, (layout, len)) in layouts.iter().enumerate() {
            for n in [1, 2, 4] {
                let h = paths(n, *len, 7 + i as u32);
                let k = Arc::new(build(h.clone(), key(), layout));
                let mut c = Convolver::new(k, ch);
                let got = run(&mut c, &x, ch, 3 + i as u32);
                let want = direct(&x, ch, &h, 0, 3000);
                let err = max_diff(&got, &want);
                assert!(err < 2e-5, "layout {i} paths {n}: error {err}");
            }
        }
    }

    #[test]
    fn the_real_plan_is_exact_at_its_partition_edges() {
        let len = 50_000;
        let ir = ImpulseResponse::new(PathBuf::new(), 48_000, paths(2, len, 5)).unwrap();
        let k = Arc::new(prepare(&ir, 48_000, false).unwrap());
        let layout = k.layout();
        assert!(layout.len() >= 2, "{layout:?}");
        assert_eq!(layout[0], (HEAD_BLOCK, 0, layout[0].2));
        for w in layout.windows(2) {
            // Each size starts where the previous one ends, at least one block in.
            assert_eq!(w[1].1, w[0].1 + w[0].0 * w[0].2);
            assert!(w[1].1 >= w[1].0 && w[1].1 % w[1].0 == 0);
        }
        let ch = 2;
        let frames = 60_000;
        let x = white_noise(frames * ch, 0.5, 21);
        let mut c = Convolver::new(Arc::clone(&k), ch);
        let got = run(&mut c, &x, ch, 8);
        let h = vec![ir.channel(0).to_vec(), ir.channel(1).to_vec()];
        let mut edges = vec![0, 500, 59_900];
        for (block, offset, parts) in &layout {
            edges.push(offset + block * parts - 30);
            edges.push(offset + block - 30);
        }
        for from in edges.into_iter().filter(|e| e + 64 <= frames) {
            let want = direct(&x, ch, &h, from, from + 64);
            let err = max_diff(&got[from * ch..(from + 64) * ch], &want);
            assert!(err < 1e-4, "frames {from}…: error {err}");
        }
        assert_eq!(k.latency(), 0);
    }

    #[test]
    fn a_unit_impulse_passes_the_signal_unchanged_and_on_time() {
        let x = white_noise(5000 * 2, 0.9, 4);
        let k = Arc::new(build(vec![vec![1.0]], key(), &plan(1, 2)));
        let got = run(&mut Convolver::new(k, 2), &x, 2, 1);
        assert!(got.iter().zip(&x).all(|(g, v)| (g - v).abs() < 1e-6));
        // A delayed impulse delays by exactly that much: no added latency.
        let mut h = vec![0.0; 6];
        h[5] = 1.0;
        let k = Arc::new(build(vec![h], key(), &plan(6, 2)));
        let got = run(&mut Convolver::new(k, 2), &x, 2, 2);
        assert!(got[..10].iter().all(|v| v.abs() < 1e-6));
        for f in 5..5000 {
            assert!((got[f * 2] - x[(f - 5) * 2]).abs() < 1e-6);
        }
    }

    #[test]
    fn true_stereo_routes_each_input_to_both_outputs() {
        let imp = |at: usize, g: f32| {
            let mut v = vec![0.0; 4];
            v[at] = g;
            v
        };
        // LL, LR, RL, RR.
        let h = vec![imp(0, 1.0), imp(2, 0.5), imp(1, 0.25), imp(0, -1.0)];
        let k = Arc::new(build(h, key(), &[(16, 0, 1)]));
        let x = white_noise(400 * 2, 0.9, 6);
        let got = run(&mut Convolver::new(Arc::clone(&k), 2), &x, 2, 3);
        let (l, r) = (channel(&x, 2, 0), channel(&x, 2, 1));
        for f in 2..400 {
            let want_l = l[f] + 0.25 * r[f - 1];
            let want_r = 0.5 * l[f - 2] - r[f];
            assert!((got[f * 2] - want_l).abs() < 1e-5, "L {f}");
            assert!((got[f * 2 + 1] - want_r).abs() < 1e-5, "R {f}");
        }
        // A mono stream is both inputs of the left output: LL + RL.
        let got = run(&mut Convolver::new(k, 1), &l, 1, 4);
        for f in 1..400 {
            assert!((got[f] - (l[f] + 0.25 * l[f - 1])).abs() < 1e-5);
        }
    }

    #[test]
    fn mono_and_stereo_responses_route_by_channel() {
        let x = white_noise(300 * 3, 0.9, 12);
        // Stereo IR on three channels: the third passes through.
        let k = Arc::new(build(vec![vec![0.5], vec![-2.0]], key(), &[(16, 0, 1)]));
        let mut c = Convolver::new(Arc::clone(&k), 3);
        assert!(c.convolves(0) && c.convolves(1) && !c.convolves(2));
        let got = run(&mut c, &x, 3, 1);
        for f in 0..300 {
            assert!((got[f * 3] - 0.5 * x[f * 3]).abs() < 1e-6);
            assert!((got[f * 3 + 1] + 2.0 * x[f * 3 + 1]).abs() < 1e-5);
            assert_eq!(got[f * 3 + 2], x[f * 3 + 2]);
        }
        // A mono stream takes the left path.
        let m = channel(&x, 3, 0);
        let got = run(&mut Convolver::new(k, 1), &m, 1, 2);
        assert!(got.iter().zip(&m).all(|(g, v)| (g - 0.5 * v).abs() < 1e-6));
        // A mono IR convolves every channel.
        let k = Arc::new(build(vec![vec![0.25]], key(), &[(16, 0, 1)]));
        let got = run(&mut Convolver::new(k, 3), &x, 3, 3);
        assert!(got.iter().zip(&x).all(|(g, v)| (g - 0.25 * v).abs() < 1e-6));
    }

    /// |H(f)| of `h` at `rate` (the DTFT, in f64).
    fn response(h: &[f32], rate: u32, freq: f64) -> f64 {
        let w = -2.0 * std::f64::consts::PI * freq / f64::from(rate);
        let (re, im) = h.iter().enumerate().fold((0.0, 0.0), |(re, im), (n, v)| {
            let a = w * n as f64;
            (re + f64::from(*v) * a.cos(), im + f64::from(*v) * a.sin())
        });
        re.hypot(im)
    }

    #[test]
    fn responses_are_resampled_to_the_stream_rate() {
        // A one-pole low-pass at 44.1 kHz (DC gain 1).
        let a = 0.995f32;
        let h: Vec<f32> = (0..4000).map(|n| (1.0 - a) * a.powi(n)).collect();
        let ir = ImpulseResponse::new(PathBuf::new(), 44_100, vec![h.clone(), h.clone()]).unwrap();
        let same = resampled(&ir, 44_100).unwrap();
        assert_eq!(same[0], h);
        let up = resampled(&ir, 96_000).unwrap();
        let want_len = 4000.0 * 96_000.0 / 44_100.0;
        assert!(
            (up[0].len() as f64 - want_len).abs() < 4.0,
            "{}",
            up[0].len()
        );
        for f in [0.0, 50.0, 200.0, 1000.0, 5000.0] {
            let (before, after) = (response(&h, 44_100, f), response(&up[0], 96_000, f));
            let db = 20.0 * (after / before).log10();
            assert!(db.abs() < 0.1, "{f} Hz: {db:.3} dB");
        }
        let k = prepare(&ir, 96_000, false).unwrap();
        assert_eq!(k.key().rate, 96_000);
        assert!((k.frames() as f64 - want_len).abs() < 4.0);
        // A new rate is a new kernel.
        assert_ne!(k.key(), prepare(&ir, 48_000, false).unwrap().key());
        // A response whose energy is at its very end (a pure delay) keeps its
        // level: the filter's reach past the last sample is not cut off.
        let mut d = vec![0.0f32; 481];
        d[480] = 1.0;
        let delay = ImpulseResponse::new(PathBuf::new(), 48_000, vec![d.clone()]).unwrap();
        for rate in [44_100, 96_000, 192_000] {
            let r = resampled(&delay, rate).unwrap();
            for f in [0.0, 100.0, 1000.0, 2000.0] {
                let (before, after) = (response(&d, 48_000, f), response(&r[0], rate, f));
                let db = 20.0 * (after / before).log10();
                assert!(db.abs() < 0.05, "{rate} Hz, {f} Hz: {db:.3} dB");
            }
            let at = peak_index(&r[0]);
            let want = 480 * rate as usize / 48_000;
            assert!(at.abs_diff(want) <= 1, "{rate}: peak at {at}, not {want}");
        }
    }

    #[test]
    fn normalization_finds_the_peak_of_the_response() {
        let k = build(vec![vec![0.5]], key(), &[(16, 0, 1)]);
        assert!((k.norm_gain() - 2.0).abs() < 1e-4);
        let k = build(vec![vec![1.0, 1.0]], key(), &[(16, 0, 1)]);
        assert!((k.norm_gain() - 0.5).abs() < 1e-4);
        // True stereo adds both paths into an output: LL + RL peaks at 2.
        let h = vec![vec![1.0], vec![0.25], vec![1.0], vec![0.25]];
        let k = build(h, key(), &[(16, 0, 1)]);
        assert!((k.norm_gain() - 0.5).abs() < 1e-4, "{}", k.norm_gain());
    }

    #[test]
    fn alignment_moves_direct_paths_to_the_earliest_peak() {
        let imp = |at: usize| {
            let mut v = vec![0.0; 50];
            v[at] = 1.0;
            v
        };
        let mut h = vec![imp(10), imp(30)];
        align_paths(&mut h);
        assert_eq!(peak_index(&h[0]), 10);
        assert_eq!(peak_index(&h[1]), 10);
        // True stereo: each output's paths move with its direct path.
        let mut h = vec![imp(5), imp(20), imp(25), imp(12)];
        align_paths(&mut h);
        let peaks: Vec<usize> = h.iter().map(|p| peak_index(p)).collect();
        assert_eq!(peaks, [5, 13, 25, 5]);
        // A mono response has nothing to align.
        let mut h = vec![imp(7)];
        align_paths(&mut h);
        assert_eq!(peak_index(&h[0]), 7);
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lorem-conv-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn loading_reads_wav_flac_and_aiff_and_reports_errors() {
        let dir = temp("load");
        let frames = 2000;
        for (ch, write) in [(1u16, 0), (2, 1), (4, 2)] {
            let s = white_noise(frames * ch as usize, 0.5, u32::from(ch));
            let path = dir.join(format!("ir{ch}.{}", ["wav", "flac", "aiff"][write]));
            match write {
                0 => write_wav(&path, 48_000, ch, Pcm::F32, &s).unwrap(),
                1 => write_flac(&path, 44_100, ch, Pcm::I24, &s).unwrap(),
                _ => write_aiff(&path, 96_000, ch, Pcm::I16, &s).unwrap(),
            }
            let ir = ImpulseResponse::load(&path).unwrap();
            assert_eq!(ir.channels(), usize::from(ch));
            assert_eq!(ir.frames(), frames);
            assert_eq!(ir.rate(), [48_000, 44_100, 96_000][write]);
            assert!((ir.channel(0)[3] - s[3 * ch as usize]).abs() < 1e-3);
        }
        let three = dir.join("three.wav");
        write_wav(&three, 48_000, 3, Pcm::I16, &white_noise(300, 0.5, 1)).unwrap();
        assert_eq!(ImpulseResponse::load(&three), Err(IrError::Channels(3)));
        let silent = dir.join("silent.wav");
        write_wav(&silent, 48_000, 2, Pcm::I16, &[0.0; 200]).unwrap();
        assert_eq!(ImpulseResponse::load(&silent), Err(IrError::Silent));
        let empty = dir.join("empty.wav");
        write_wav(&empty, 48_000, 2, Pcm::I16, &[]).unwrap();
        assert_eq!(ImpulseResponse::load(&empty), Err(IrError::Empty));
        assert_eq!(
            ImpulseResponse::load(&dir.join("missing.wav")),
            Err(IrError::NotFound)
        );
        let junk = dir.join("junk.wav");
        std::fs::write(&junk, b"not a wave file at all").unwrap();
        assert!(matches!(
            ImpulseResponse::load(&junk),
            Err(IrError::Unreadable(_))
        ));
        let long = ImpulseResponse::new(PathBuf::new(), 8000, vec![vec![0.1; 8000 * 21]]);
        assert_eq!(long.err(), Some(IrError::TooLong));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn settings(ir: &Arc<ImpulseResponse>) -> ConvolverSettings {
        ConvolverSettings {
            enabled: true,
            ir: Some(Arc::clone(ir)),
            normalize: false,
            ..ConvolverSettings::default()
        }
    }

    fn kernel_of(h: Vec<Vec<f32>>, rate: u32) -> (Arc<ImpulseResponse>, Arc<Kernel>) {
        let ir = Arc::new(ImpulseResponse::new(PathBuf::new(), rate, h).unwrap());
        let k = Arc::new(prepare(&ir, rate, false).unwrap());
        (ir, k)
    }

    #[test]
    fn the_stage_passes_samples_through_until_it_has_a_kernel() {
        let (ir, k) = kernel_of(vec![vec![-1.0]], 48_000);
        let mut st = ConvolverStage::new(48_000, 2);
        let x = sine(440.0, 48_000, 0.1, 0.5, 2);
        let mut y = x.clone();
        st.process(&mut y);
        assert_eq!(y, x);
        st.configure(&settings(&ir), None);
        assert!(st.is_wanted() && !st.is_active());
        st.process(&mut y);
        assert_eq!(y, x, "kernel not ready yet");
        st.configure(&settings(&ir), Some(&k));
        assert!(st.is_active());
        assert_eq!(st.latency(), 0);
    }

    #[test]
    fn the_stage_fades_in_and_out_without_steps() {
        // A polarity flip: switching it on or off is the largest change there is.
        let (ir, k) = kernel_of(vec![vec![-1.0]], 48_000);
        let x = sine(1000.0, 48_000, 0.5, 0.5, 2);
        let natural = max_abs_step(&x, 2);
        let mut st = ConvolverStage::new(48_000, 2);
        let mut y = x.clone();
        st.process(&mut y[..2 * 4800]);
        st.configure(&settings(&ir), Some(&k));
        st.process(&mut y[2 * 4800..2 * 12_000]);
        let mut off = settings(&ir);
        off.enabled = false;
        st.configure(&off, Some(&k));
        st.process(&mut y[2 * 12_000..]);
        assert!(
            max_abs_step(&y, 2) < natural * 1.2,
            "{}",
            max_abs_step(&y, 2)
        );
        // Fully on in the middle, off (and untouched) at the end.
        for f in 8000..12_000 {
            assert!((y[f * 2] + x[f * 2]).abs() < 1e-5);
        }
        assert!(!st.is_active() && st.is_idle());
        let tail = &x[2 * 20_000..];
        let mut z = tail.to_vec();
        st.process(&mut z);
        assert_eq!(z, tail);
        st.maintain();
        assert!(st.kernel().is_none());
    }

    #[test]
    fn mix_trim_and_normalization_set_the_levels() {
        let (ir, k) = kernel_of(vec![vec![0.5]], 48_000);
        let x = sine(500.0, 48_000, 0.2, 0.5, 1);
        let level = |s: &ConvolverSettings| {
            let mut st = ConvolverStage::new(48_000, 1);
            st.configure(s, Some(&k));
            st.reset();
            let mut y = x.clone();
            st.process(&mut y);
            y[5000] / x[5000]
        };
        let mut s = settings(&ir);
        assert!((level(&s) - 0.5).abs() < 1e-5);
        s.normalize = true;
        assert!((level(&s) - 1.0).abs() < 1e-4);
        s.mix = 0.25;
        s.gain_db = -6.0;
        let want = 0.75 + 0.25 * super::super::gain::db_to_lin(-6.0);
        assert!((level(&s) - want).abs() < 1e-4);
        // No wet at all: inactive.
        s.mix = 0.0;
        assert!(!s.is_active());
        let mut st = ConvolverStage::new(48_000, 1);
        st.configure(&s, Some(&k));
        assert!(!st.is_active());
    }

    #[test]
    fn a_new_kernel_crossfades_from_the_old_one() {
        let (ir, a) = kernel_of(vec![vec![1.0]], 48_000);
        let (ir_b, b) = kernel_of(vec![vec![-1.0]], 48_000);
        let x = sine(700.0, 48_000, 0.4, 0.5, 2);
        let natural = max_abs_step(&x, 2);
        let mut st = ConvolverStage::new(48_000, 2);
        st.configure(&settings(&ir), Some(&a));
        st.reset();
        let mut y = x.clone();
        st.process(&mut y[..2 * 6000]);
        // Another IR arrives while playing: the old one fades out under the new.
        st.configure(&settings(&ir_b), None);
        st.process(&mut y[2 * 6000..2 * 7000]);
        st.configure(&settings(&ir_b), Some(&b));
        st.process(&mut y[2 * 7000..]);
        assert!(max_abs_step(&y, 2) < natural * 1.2);
        for f in 0..7000 {
            assert!((y[f * 2] - x[f * 2]).abs() < 1e-5, "old kernel until {f}");
        }
        for f in 10_000..19_000 {
            assert!((y[f * 2] + x[f * 2]).abs() < 1e-5, "new kernel at {f}");
        }
        st.maintain();
        assert_eq!(st.kernel().map(|k| k.key()), Some(b.key()));
    }

    #[test]
    fn the_service_prepares_kernels_off_thread_and_caches_them() {
        use std::sync::atomic::AtomicUsize;
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let mut svc = KernelService::new(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let ir = Arc::new(ImpulseResponse::new(PathBuf::new(), 44_100, paths(2, 3000, 1)).unwrap());
        assert!(svc.get(&ir, 48_000, false).is_none());
        let k = svc
            .wait(&ir, 48_000, false, std::time::Duration::from_secs(20))
            .unwrap();
        assert_eq!(k.key().rate, 48_000);
        assert!(Arc::ptr_eq(&svc.get(&ir, 48_000, false).unwrap(), &k));
        // A second rate is prepared alongside; the notifier ran for each job.
        let k2 = svc
            .wait(&ir, 96_000, true, std::time::Duration::from_secs(20))
            .unwrap();
        assert!(k2.key().align);
        assert!(svc.get(&ir, 48_000, false).is_some());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while calls.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // Another impulse response replaces the cached kernels.
        let other =
            Arc::new(ImpulseResponse::new(PathBuf::new(), 48_000, paths(1, 100, 2)).unwrap());
        assert!(svc
            .wait(&other, 48_000, false, std::time::Duration::from_secs(20))
            .is_some());
        assert!(!svc.collect());
        assert!(svc.cache.iter().all(|c| c.key().ir == other.id()));
        assert!(svc.failure(&other, 48_000, false).is_none());
    }
}
