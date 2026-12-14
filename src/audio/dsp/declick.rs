//! Click and crackle removal (Faz 48) for needle drops, shellac and tape
//! transfers: the DSP chain's `declick` effect.
//!
//! Every channel is handled on its own, in hops of [`Geometry::hop`] frames (256
//! at 44.1/48 kHz, scaled with the rate) inside a window of four hops: two hops of
//! history (already played, repaired), the hop being finalized and one hop of
//! look-ahead.
//!
//! * **Model**: a linear-prediction (AR) model of order 32 (40 at 88.2/96 kHz, 48
//!   above) from the Hann-windowed autocorrelation of the whole window
//!   (Levinson–Durbin in `f64`, a −50 dB white-noise correction keeps it well
//!   conditioned).
//! * **Detection**: the forward and the backward prediction errors of every sample
//!   of the hop and its look-ahead, each divided by a robust local scale (the MAD
//!   estimate of σ: the median absolute error of 1/16 of the region, then the
//!   median over nine such neighbours, × 1.4826; digital silence left out, floored
//!   at −94 dBFS and 80 dB below the window's level). A click begins where the
//!   forward error first exceeds the threshold (the past cannot predict it) and
//!   ends where the backward error last does (the future cannot either); an event
//!   needs a strong forward *and* a strong backward error in that order, which a
//!   note's onset or end (only one side unpredictable) never has. The region grows
//!   while either error stays above the extent threshold with gaps of at most
//!   [`Geometry::gap`] samples; one longer than [`MAX_CLICK_MS`] is left alone as
//!   music. The threshold follows the sensitivity (0–100 → 12σ…4σ); with
//!   "crackle" on, short events (≤ [`CRACKLE_MS`]) count from 0.65 of it.
//! * **Repair**: least-squares AR interpolation (Vaseghi/Janssen): the flagged
//!   samples (plus a one-sample guard per side and rate step, and a quarter more at
//!   the end for the click's faint tail) are the values that minimise the
//!   prediction error energy around them, a banded symmetric Toeplitz system solved
//!   by banded Cholesky in `f64`. Once something was repaired, the model is
//!   estimated again from the repaired window with an order of about three times
//!   the gap (up to 128 at 44.1 kHz) and the hop's regions are interpolated again
//!   with it; a second detection pass catches a long click's tail. Should the
//!   system fail (it cannot for a valid model) the gap is bridged by a cubic
//!   Hermite curve instead.
//! * **Output clicks only** sends what was taken out instead of the repaired
//!   signal (to tune the sensitivity); switching between the two crossfades over
//!   10 ms.
//!
//! Latency: [`Declicker::latency`] frames (two hops: 11.6 ms at 44.1 kHz,
//! 10.7 ms at 48 kHz and above). The engine skips the initial delay and flushes the
//! tail at the end of a run, so track positions and gapless joins stay exact.
//!
//! Where nothing is detected the output is the input delayed, bit for bit. All
//! buffers are allocated in [`Declicker::new`]; `process` never allocates or
//! locks. Non-finite input samples are taken as 0.

/// Longest click repaired (ms); longer events are left alone.
pub const MAX_CLICK_MS: f64 = 2.5;
/// Longest crackle event (ms): such short events are repaired from a lower
/// threshold when crackle removal is on.
pub const CRACKLE_MS: f64 = 0.35;
/// Sensitivity range and default (percent).
pub const MIN_SENSITIVITY: u32 = 0;
pub const MAX_SENSITIVITY: u32 = 100;
pub const DEFAULT_SENSITIVITY: u32 = 50;
/// Detection threshold (in σ) at sensitivity 0 and 100.
const THRESHOLD_LOW: f64 = 12.0;
const THRESHOLD_HIGH: f64 = 4.0;
/// Seed threshold of crackle events, relative to the click threshold.
const CRACKLE_FACTOR: f64 = 0.65;
/// Extent threshold: a click's region spans the samples above this (σ).
const EXTENT_MIN: f64 = 3.0;
const EXTENT_FACTOR: f64 = 0.5;
/// Largest model order (192 kHz and above).
const MAX_ORDER: usize = 48;
/// Highest interpolation order at 44.1 kHz (it scales with the rate).
const INTERP_ORDER: usize = 128;
/// Work allowed for one interpolation (`m · band²` multiply-adds): a long gap at
/// a high rate gets a lower order instead of a long stall.
const INTERP_BUDGET: f64 = 4.0e6;
/// White-noise correction of the autocorrelation (−50 dB).
const WHITE_NOISE: f64 = 1e-5;
/// Scale floors: absolute (−94 dBFS, about two thirds of a 16-bit step: errors
/// below it are quantization, as at the end of a fade into digital silence) and
/// relative to the window's RMS (−80 dB).
const ABS_FLOOR: f32 = 2e-5;
const REL_FLOOR: f32 = 1e-4;
/// Below this mean square the window is silence: nothing to detect.
const SILENCE: f32 = 1e-14;
/// Regions of one hop that are interpolated again with the refined model.
const MAX_EVENTS: usize = 64;
/// Crossfade between repaired and clicks-only output (ms).
const MODE_RAMP_MS: f64 = 10.0;
/// σ from the median absolute value of a Gaussian.
const MAD_SCALE: f32 = 1.4826;
/// Sub-blocks of the error region (each `32 ×` the rate step long) and the
/// neighbours on each side whose medians give a sub-block's scale (nine in all:
/// a click of up to 2.5 ms fills at most four).
const SUBS: usize = 16;
const NEIGHBOURS: usize = 4;

/// The declicker's settings (`[dsp]` `declick_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeclickSettings {
    pub enabled: bool,
    /// 0–100: higher finds smaller clicks (and more false ones).
    pub sensitivity: u32,
    /// Also remove crackle (dense, very short clicks).
    pub crackle: bool,
    /// Output what is removed instead of the repaired signal.
    pub clicks_only: bool,
}

impl Default for DeclickSettings {
    fn default() -> DeclickSettings {
        DeclickSettings {
            enabled: false,
            sensitivity: DEFAULT_SENSITIVITY,
            crackle: false,
            clicks_only: false,
        }
    }
}

impl DeclickSettings {
    /// The settings with the sensitivity in range.
    pub fn sanitized(&self) -> DeclickSettings {
        DeclickSettings {
            sensitivity: self.sensitivity.min(MAX_SENSITIVITY),
            ..*self
        }
    }

    /// The click threshold in σ for the sensitivity: 12 at 0, 6.9 at 50, 4 at 100.
    pub fn threshold(&self) -> f64 {
        let s = f64::from(self.sensitivity.min(MAX_SENSITIVITY)) / 100.0;
        THRESHOLD_LOW * (THRESHOLD_HIGH / THRESHOLD_LOW).powf(s)
    }
}

/// A repaired click (for tests and diagnostics): channel, first frame (counted
/// from the first input frame) and length in frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Click {
    pub channel: usize,
    pub start: u64,
    pub len: u32,
}

/// Block sizes and limits for one sample rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// Model order.
    pub order: usize,
    /// Frames finalized at a time.
    pub hop: usize,
    /// Look-ahead after the hop (frames).
    pub ahead: usize,
    /// History before the hop (frames).
    pub pre: usize,
    /// Window length: `pre + hop + ahead`.
    pub len: usize,
    /// Longest repaired region (frames, guards included).
    pub max_click: usize,
    /// Longest crackle event (frames).
    pub crackle: usize,
    /// Guard samples added on each side of a region.
    pub guard: usize,
    /// Largest gap inside one event (frames).
    pub gap: usize,
    /// Highest order of the interpolation model (a long gap needs about three
    /// times its length).
    pub interp: usize,
}

impl Geometry {
    /// The geometry at `rate`: sizes double from 88.2 kHz and again from 176.4 kHz
    /// (up to 8× at 352.8/384 kHz) so that they cover the same time.
    pub fn for_rate(rate: u32) -> Geometry {
        let r = f64::from(rate.max(1));
        // Float-to-int `as` saturates; the ratio is small and non-negative.
        let ratio = ((r / 44_100.0).round() as u32).max(1);
        let scale = (1usize << (31 - ratio.leading_zeros())).min(8);
        let order = match scale {
            1 => 32,
            2 => 40,
            _ => MAX_ORDER,
        };
        let hop = 256 * scale;
        let guard = scale;
        let gap = 8 * scale;
        let ms = |v: f64| (v * r / 1000.0).round() as usize;
        // The look-ahead must hold a whole click, its guards, the error tails on
        // both sides and the extent gap.
        let room = hop - 2 * order - 2 * guard - gap - 1;
        let max_click = ms(MAX_CLICK_MS).clamp(4, room);
        // The known samples after the last region of a hop end inside the window.
        let interp = (INTERP_ORDER * scale)
            .min(hop - max_click - gap - guard - 1)
            .max(order);
        Geometry {
            order,
            hop,
            ahead: hop,
            pre: 2 * hop,
            len: 4 * hop,
            max_click,
            crackle: ms(CRACKLE_MS).clamp(2, room),
            guard,
            gap,
            interp,
        }
    }

    /// Frames between an input sample and its output.
    pub fn latency(&self) -> usize {
        self.hop + self.ahead
    }

    /// Length of a scale sub-block: the error region (`hop + ahead`) in
    /// [`SUBS`] parts.
    fn sub(&self) -> usize {
        (self.hop + self.ahead) / SUBS
    }
}

/// One channel's window.
#[derive(Clone, Debug)]
struct Lane {
    /// The window (repaired in place).
    x: Vec<f32>,
    /// What was taken out of each sample of `x`.
    removed: Vec<f32>,
    /// The finalized hop being played.
    out: Vec<f32>,
    out_removed: Vec<f32>,
    /// Index of `x[0]` since the start.
    base: u64,
    /// Events before this index are handled (repaired or left alone).
    done_until: u64,
}

impl Lane {
    fn new(g: &Geometry) -> Lane {
        Lane {
            x: vec![0.0; g.len],
            removed: vec![0.0; g.len],
            out: vec![0.0; g.hop],
            out_removed: vec![0.0; g.hop],
            base: 0,
            done_until: 0,
        }
    }

    fn clear(&mut self) {
        self.x.fill(0.0);
        self.removed.fill(0.0);
        self.out.fill(0.0);
        self.out_removed.fill(0.0);
        self.base = 0;
        self.done_until = 0;
    }
}

/// Scratch space shared by the channels.
#[derive(Clone, Debug)]
struct Work {
    /// Hann window over the whole window.
    win: Vec<f32>,
    tmp: Vec<f32>,
    /// Forward and backward prediction errors, then their size in σ.
    zf: Vec<f32>,
    zb: Vec<f32>,
    /// For the medians.
    sort: Vec<f32>,
    /// Scales of the forward and backward errors per sub-block.
    sig_f: [f32; SUBS],
    sig_b: [f32; SUBS],
    /// The window's autocorrelation, the prediction-error filter `c` (`c[0] =
    /// 1`), the previous order's during the recursion, and the filter's
    /// autocorrelation (the interpolation's matrix), up to the interpolation order.
    r: Vec<f64>,
    c: Vec<f64>,
    prev: Vec<f64>,
    rb: Vec<f64>,
    /// `c[1..]` forwards and reversed, for the error filters.
    fwd: [f32; MAX_ORDER],
    rev: [f32; MAX_ORDER],
    /// Banded Cholesky factor and right-hand side of the interpolation.
    chol: Vec<f64>,
    rhs: Vec<f64>,
    /// The regions repaired in the current hop (first, length) and their count.
    regions: [(usize, usize); MAX_EVENTS],
    events: usize,
}

impl Work {
    fn new(g: &Geometry) -> Work {
        let n = g.len;
        let win = (0..n)
            .map(|i| {
                let t = (i as f64 + 0.5) / n as f64;
                (0.5 - 0.5 * (2.0 * std::f64::consts::PI * t).cos()) as f32
            })
            .collect();
        Work {
            win,
            tmp: vec![0.0; n],
            zf: vec![0.0; n],
            zb: vec![0.0; n],
            sort: vec![0.0; n],
            sig_f: [1.0; SUBS],
            sig_b: [1.0; SUBS],
            r: vec![0.0; g.interp + 1],
            c: vec![0.0; g.interp + 1],
            prev: vec![0.0; g.interp + 1],
            rb: vec![0.0; g.interp + 1],
            fwd: [0.0; MAX_ORDER],
            rev: [0.0; MAX_ORDER],
            chol: vec![0.0; chol_len(g)],
            rhs: vec![0.0; 2 * g.max_click],
            regions: [(0, 0); MAX_EVENTS],
            events: 0,
        }
    }
}

/// The largest banded Cholesky factor: a region of up to twice the longest click
/// (two merged ones) at its interpolation order.
fn chol_len(g: &Geometry) -> usize {
    (1..=2 * g.max_click)
        .map(|m| m * (interp_order(g, m).min(m - 1) + 1))
        .max()
        .unwrap_or(1)
}

/// The declicker for one run (rate and channel count fixed).
#[derive(Clone, Debug)]
pub struct Declicker {
    rate: u32,
    channels: usize,
    g: Geometry,
    settings: DeclickSettings,
    lanes: Vec<Lane>,
    work: Work,
    /// Frames of the current hop taken in.
    fill: usize,
    /// Share of the clicks-only output (0 = repaired signal), its target and
    /// step per frame.
    mix: f32,
    mix_target: f32,
    mix_step: f32,
    /// Clicks repaired since the start.
    clicks: u64,
    log: Vec<Click>,
    log_cap: usize,
}

impl Declicker {
    /// A declicker for `channels` interleaved channels at `rate` with `settings`.
    pub fn new(rate: u32, channels: usize, settings: &DeclickSettings) -> Declicker {
        let rate = rate.max(1);
        let channels = channels.max(1);
        let g = Geometry::for_rate(rate);
        let settings = settings.sanitized();
        let mix = if settings.clicks_only { 1.0 } else { 0.0 };
        Declicker {
            rate,
            channels,
            g,
            settings,
            lanes: (0..channels).map(|_| Lane::new(&g)).collect(),
            work: Work::new(&g),
            fill: 0,
            mix,
            mix_target: mix,
            mix_step: (1000.0 / (MODE_RAMP_MS * f64::from(rate))) as f32,
            clicks: 0,
            log: Vec::new(),
            log_cap: 0,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn geometry(&self) -> Geometry {
        self.g
    }

    /// Frames the output lags the input.
    pub fn latency(&self) -> usize {
        self.g.latency()
    }

    pub fn settings(&self) -> DeclickSettings {
        self.settings
    }

    /// Takes new settings; detection follows from the next hop, a change of the
    /// clicks-only switch crossfades. Does not allocate.
    pub fn configure(&mut self, settings: &DeclickSettings) {
        self.settings = settings.sanitized();
        self.mix_target = if self.settings.clicks_only { 1.0 } else { 0.0 };
    }

    /// Clicks repaired since the start (or the last reset).
    pub fn clicks(&self) -> u64 {
        self.clicks
    }

    /// Records up to `capacity` repaired clicks (allocates; call before
    /// processing). 0 stops recording.
    pub fn record(&mut self, capacity: usize) {
        self.log = Vec::with_capacity(capacity);
        self.log_cap = capacity;
    }

    /// The recorded clicks.
    pub fn recorded(&self) -> &[Click] {
        &self.log
    }

    /// Forgets the input (seek, new stream): the next `latency()` output frames are
    /// silence. Does not allocate.
    pub fn reset(&mut self) {
        for lane in self.lanes.iter_mut() {
            lane.clear();
        }
        self.fill = 0;
        self.mix = self.mix_target;
        self.clicks = 0;
        self.log.clear();
    }

    /// Processes interleaved frames in place (output delayed by `latency()`); a
    /// trailing partial frame is left untouched. Never allocates.
    pub fn process(&mut self, data: &mut [f32]) {
        let ch = self.channels;
        let at = self.g.len - self.g.hop;
        for frame in data.chunks_exact_mut(ch) {
            let w = self.mix;
            let fill = self.fill;
            for (lane, s) in self.lanes.iter_mut().zip(frame.iter_mut()) {
                let input = if s.is_finite() { *s } else { 0.0 };
                let (Some(clean), Some(gone)) = (lane.out.get(fill), lane.out_removed.get(fill))
                else {
                    continue;
                };
                *s = if w == 0.0 {
                    *clean
                } else if w >= 1.0 {
                    *gone
                } else {
                    clean + w * (gone - clean)
                };
                if let Some(slot) = lane.x.get_mut(at + fill) {
                    *slot = input;
                }
            }
            if self.mix != self.mix_target {
                self.mix = if self.mix < self.mix_target {
                    (self.mix + self.mix_step).min(self.mix_target)
                } else {
                    (self.mix - self.mix_step).max(self.mix_target)
                };
            }
            self.fill += 1;
            if self.fill >= self.g.hop {
                self.finish_hop();
                self.fill = 0;
            }
        }
    }

    /// The hop is complete: detect and repair, hand it to the output, shift.
    fn finish_hop(&mut self) {
        let g = self.g;
        for c in 0..self.lanes.len() {
            let Some(lane) = self.lanes.get_mut(c) else {
                continue;
            };
            let found = repair_hop(lane, &mut self.work, &g, &self.settings, |click| {
                if self.log.len() < self.log_cap {
                    self.log.push(Click {
                        channel: c,
                        ..click
                    });
                }
            });
            self.clicks += found;
            let hop = g.pre..g.pre + g.hop;
            lane.out.copy_from_slice(&lane.x[hop.clone()]);
            lane.out_removed.copy_from_slice(&lane.removed[hop]);
            lane.x.copy_within(g.hop.., 0);
            lane.removed.copy_within(g.hop.., 0);
            let tail = g.len - g.hop;
            lane.removed[tail..].fill(0.0);
            lane.base += g.hop as u64;
        }
    }
}

/// `Σ a·b` with eight running sums (vectorizes without reassociating a single
/// sum).
#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut acc = [0f32; 8];
    let ca = a.chunks_exact(8);
    let cb = b.chunks_exact(8);
    let (ra, rb) = (ca.remainder(), cb.remainder());
    for (x, y) in ca.zip(cb) {
        for k in 0..8 {
            acc[k] += x[k] * y[k];
        }
    }
    let mut s = (acc[0] + acc[4]) + (acc[1] + acc[5]) + ((acc[2] + acc[6]) + (acc[3] + acc[7]));
    for (x, y) in ra.iter().zip(rb) {
        s += x * y;
    }
    s
}

/// Levinson–Durbin: the prediction-error filter `c` (`c[0] = 1`, order `p`) for the
/// autocorrelation `r`; coefficients past a failing step stay 0.
fn levinson(r: &[f64], p: usize, c: &mut [f64], prev: &mut [f64]) {
    c.fill(0.0);
    c[0] = 1.0;
    let mut err = r[0];
    if !(err > 0.0 && err.is_finite()) {
        return;
    }
    for m in 1..=p.min(c.len() - 1) {
        let mut acc = r[m];
        for k in 1..m {
            acc += c[k] * r[m - k];
        }
        let kappa = -acc / err;
        if !(kappa.is_finite() && kappa.abs() < 1.0) {
            return;
        }
        prev[..m].copy_from_slice(&c[..m]);
        for k in 1..m {
            c[k] = prev[k] + kappa * prev[m - k];
        }
        c[m] = kappa;
        err *= 1.0 - kappa * kappa;
        // NaN included.
        if err.is_nan() || err <= 0.0 {
            return;
        }
    }
}

/// The median of `v` (reordered).
fn median(v: &mut [f32]) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let mid = v.len() / 2;
    let (_, m, _) = v.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    *m
}

/// Detects and repairs the clicks that begin in the lane's current hop; calls `log`
/// for each repaired one and returns how many there were.
///
/// The first model is pulled towards the clicks it is meant to find (they are part
/// of its window), so once a pass has repaired something a model is estimated
/// again from the repaired window, of about three times the region's length
/// (Godsill and Rayner's rule for long gaps), and every region of the hop is
/// interpolated again with it (twice: each round brings the model closer to the
/// music's); a second detection pass then catches what the first one left (the
/// tail of a long click).
fn repair_hop(
    lane: &mut Lane,
    w: &mut Work,
    g: &Geometry,
    s: &DeclickSettings,
    mut log: impl FnMut(Click),
) -> u64 {
    let mut found = 0;
    w.events = 0;
    for rounds in [2, 1] {
        if detect_pass(lane, w, g, s, &mut found, &mut log) == 0 {
            break;
        }
        merge_regions(w, g);
        let top = w.regions[..w.events]
            .iter()
            .map(|r| interp_order(g, r.1))
            .max()
            .unwrap_or(g.order);
        for _ in 0..rounds {
            if autocorr(&lane.x, w, g, top).is_none() {
                break;
            }
            let mut order = 0;
            for k in 0..w.events {
                let (from, len) = w.regions[k];
                let p = interp_order(g, len);
                if p != order {
                    ar(w, p);
                    order = p;
                }
                interpolate(&mut lane.x, &mut lane.removed, from, len, p, w);
            }
        }
    }
    found
}

/// Joins the hop's regions that lie within a model order of each other (they
/// are interpolated together: one would otherwise be the other's context), up to
/// twice the longest click; drops what did not fit in the list.
fn merge_regions(w: &mut Work, g: &Geometry) {
    let n = w.events.min(MAX_EVENTS);
    let regions = &mut w.regions[..n];
    regions.sort_unstable_by_key(|r| r.0);
    let mut out = 0;
    for k in 0..n {
        let (from, len) = regions[k];
        if out > 0 {
            let (pf, pl) = regions[out - 1];
            let end = (from + len).max(pf + pl);
            if from <= pf + pl + g.order && end - pf <= 2 * g.max_click {
                regions[out - 1] = (pf, end - pf);
                continue;
            }
        }
        regions[out] = (from, len);
        out += 1;
    }
    w.events = out;
}

/// The window's autocorrelation up to lag `p` (Hann window, a little white
/// noise added); its RMS, or `None` for silence.
fn autocorr(x: &[f32], w: &mut Work, g: &Geometry, p: usize) -> Option<f32> {
    let n = g.len;
    for ((t, v), h) in w.tmp.iter_mut().zip(x).zip(&w.win) {
        *t = v * h;
    }
    let energy = dot(&w.tmp, &w.tmp);
    if energy.is_nan() || energy <= SILENCE * n as f32 {
        return None;
    }
    for (k, v) in w.r.iter_mut().enumerate().take(p + 1) {
        *v = f64::from(dot(&w.tmp[..n - k], &w.tmp[k..]));
    }
    w.r[0] *= 1.0 + WHITE_NOISE;
    Some((energy / dot(&w.win, &w.win).max(1.0)).sqrt())
}

/// The order-`p` model of the autocorrelation in `w.r` and the autocorrelation
/// of its prediction-error filter.
fn ar(w: &mut Work, p: usize) {
    levinson(&w.r, p, &mut w.c, &mut w.prev);
    for k in 0..=p {
        w.rb[k] = (0..=p - k).map(|j| w.c[j] * w.c[j + k]).sum();
    }
}

/// The interpolation order for a gap of `m` frames: about three times its
/// length, within [`Geometry::interp`] and [`INTERP_BUDGET`], at least the
/// detection order.
fn interp_order(g: &Geometry, m: usize) -> usize {
    // Float-to-int `as` saturates; the value is small and positive.
    let budget = (INTERP_BUDGET / m.max(1) as f64).sqrt() as usize;
    (3 * m + 2).min(g.interp).min(budget).max(g.order)
}

/// The detection model of the window, with its error filters; the window's RMS,
/// or `None` for silence.
fn model(x: &[f32], w: &mut Work, g: &Geometry) -> Option<f32> {
    let p = g.order;
    let rms = autocorr(x, w, g, p)?;
    ar(w, p);
    for k in 0..p {
        w.fwd[k] = w.c[k + 1] as f32;
        w.rev[p - 1 - k] = w.c[k + 1] as f32;
    }
    Some(rms)
}

/// The forward and backward prediction errors of `x[from..to]` in σ.
fn errors(x: &[f32], w: &mut Work, g: &Geometry, from: usize, to: usize) {
    let p = g.order;
    let lo = g.pre - p;
    let sub = g.sub();
    for i in from..to {
        let v = x[i];
        let b = (i - lo) / sub;
        w.zf[i] = (v + dot(&w.rev[..p], &x[i - p..i])).abs() / w.sig_f[b];
        w.zb[i] = (v + dot(&w.fwd[..p], &x[i + 1..i + 1 + p])).abs() / w.sig_b[b];
    }
}

/// Robust local scales of the raw errors in `z[lo..hi]`: the median absolute
/// error of each sub-block, then the median over nine neighbouring sub-blocks
/// (moved inwards at the ends of the region, digital silence left out), ×
/// 1.4826; at least `floor`.
fn scales(z: &[f32], sig: &mut [f32; SUBS], sort: &mut [f32], lo: usize, sub: usize, floor: f32) {
    let mut med = [0.0f32; SUBS];
    for (b, m) in med.iter_mut().enumerate() {
        let at = lo + b * sub;
        sort[..sub].copy_from_slice(&z[at..at + sub]);
        *m = median(&mut sort[..sub]);
    }
    const SPAN: usize = 2 * NEIGHBOURS + 1;
    for (b, s) in sig.iter_mut().enumerate() {
        // Nine sub-blocks around `b`, moved inwards at the ends of the region;
        // digital silence (a zero median) does not count, or the end of a fade
        // into it would look like a click.
        let a = b.saturating_sub(NEIGHBOURS).min(SUBS - SPAN);
        let mut near = [0.0f32; SPAN];
        let mut k = 0;
        for &m in med[a..a + SPAN].iter().filter(|m| **m > 0.0) {
            near[k] = m;
            k += 1;
        }
        let m = if k == 0 { 0.0 } else { median(&mut near[..k]) };
        *s = (MAD_SCALE * m).max(floor);
    }
}

/// One detection and repair pass over the hop; returns the regions repaired.
/// A region next to one repaired before in the hop (the tail of a long click)
/// is not a new click for `clicks` and `log`.
fn detect_pass(
    lane: &mut Lane,
    w: &mut Work,
    g: &Geometry,
    s: &DeclickSettings,
    clicks: &mut u64,
    log: &mut impl FnMut(Click),
) -> u64 {
    let n = g.len;
    let p = g.order;
    let Some(rms) = model(&lane.x, w, g) else {
        return 0;
    };
    // Raw errors over the hop, its look-ahead and the backward tail before it.
    let (lo, hi) = (g.pre - p, n - p);
    {
        let x = &lane.x;
        for i in lo..hi {
            let v = x[i];
            w.zf[i] = (v + dot(&w.rev[..p], &x[i - p..i])).abs();
            w.zb[i] = (v + dot(&w.fwd[..p], &x[i + 1..i + 1 + p])).abs();
        }
    }
    let floor = ABS_FLOOR.max(REL_FLOOR * rms);
    let sub = g.sub();
    scales(&w.zf, &mut w.sig_f, &mut w.sort, lo, sub, floor);
    scales(&w.zb, &mut w.sig_b, &mut w.sort, lo, sub, floor);
    for i in lo..hi {
        let b = (i - lo) / sub;
        w.zf[i] /= w.sig_f[b];
        w.zb[i] /= w.sig_b[b];
    }

    let k_click = s.threshold() as f32;
    let k_crackle = (s.threshold() * CRACKLE_FACTOR) as f32;
    let k_seed = if s.crackle { k_crackle } else { k_click };
    let k_ext = EXTENT_MIN
        .max(s.threshold() * EXTENT_FACTOR)
        .min(f64::from(k_seed)) as f32;
    let hop_end = g.pre + g.hop;
    let base = lane.base;
    let mut found = 0;
    let mut i = g.pre;
    while i < hop_end {
        let done = lane.done_until.saturating_sub(base) as usize;
        if i < done || w.zf[i] < k_seed {
            i += 1;
            continue;
        }
        // The event grows while either error stays above the extent threshold.
        let limit = (i + g.max_click + g.gap).min(hi);
        let mut last = i;
        let mut j = i + 1;
        while j < limit && j - last <= g.gap {
            if w.zf[j] >= k_ext || w.zb[j] >= k_ext {
                last = j;
            }
            j += 1;
        }
        let open = j - last <= g.gap;
        // Begins at the first forward exceedance just before the seed.
        let mut start = i;
        let floor_at = i.saturating_sub(g.guard + 2).max(lo).max(done);
        while start > floor_at && w.zf[start - 1] >= k_ext {
            start -= 1;
        }
        // Ends at the last backward exceedance; it needs a backward seed.
        let mut end = None;
        let mut peak_b = 0.0f32;
        for k in start..=last {
            if w.zb[k] >= k_ext {
                end = Some(k);
            }
            peak_b = peak_b.max(w.zb[k]);
        }
        let peak_f = w.zf[start..=last].iter().fold(0.0f32, |a, &v| a.max(v));
        let strength = peak_f.min(peak_b);
        let Some(end) = end.filter(|_| strength >= k_seed) else {
            // A note's onset: only the past fails to predict it.
            i += 1;
            continue;
        };
        let from = start.saturating_sub(g.guard).max(g.pre);
        let core = end + g.guard + 1 - from;
        let crackle_only = strength < k_click;
        if open || core > g.max_click || (crackle_only && core > g.crackle) {
            // Too long for a click (music), or too long for crackle.
            if open || core > g.max_click {
                lane.done_until = base + last as u64 + 1;
            }
            i = last.max(i) + 1;
            continue;
        }
        // A click's tail decays below the threshold before it ends; left in place it
        // would be the interpolation's context, so the region takes a quarter more.
        let len = (core + (end + 1 - start) / 4).min(g.max_click);
        let to = from + len - 1;
        interpolate(&mut lane.x, &mut lane.removed, from, len, p, w);
        let joined = w.regions[..w.events]
            .iter()
            .any(|r| from <= r.0 + r.1 + p && r.0 <= to + p);
        if let Some(r) = w.regions.get_mut(w.events) {
            *r = (from, len);
            w.events += 1;
        }
        found += 1;
        if !joined {
            *clicks += 1;
            log(Click {
                channel: 0,
                start: (base + from as u64).saturating_sub((g.pre + g.ahead) as u64),
                len: len as u32,
            });
        }
        lane.done_until = base + to as u64 + 1;
        // The repaired samples' errors (their tails vanish with the click).
        errors(
            &lane.x,
            w,
            g,
            from.saturating_sub(p).max(lo),
            (to + p + 1).min(hi),
        );
        i = (to + 1).max(i + 1);
    }
    found
}

/// Replaces `x[from..from + m]` by the least-squares AR interpolation from the
/// `p` known samples on each side (cubic Hermite if the system cannot be solved);
/// `removed` takes the difference.
fn interpolate(x: &mut [f32], removed: &mut [f32], from: usize, m: usize, p: usize, w: &mut Work) {
    let to = from + m;
    let band = p.min(m.saturating_sub(1));
    let width = band + 1;
    let rb = &w.rb;
    let solved = {
        let rhs = &mut w.rhs[..m];
        for (i, v) in rhs.iter_mut().enumerate() {
            let t = from + i;
            let mut acc = 0.0;
            for j in t.saturating_sub(p)..from {
                acc += rb[t - j] * f64::from(x[j]);
            }
            for j in to..=(t + p).min(x.len() - 1) {
                acc += rb[j - t] * f64::from(x[j]);
            }
            *v = -acc;
        }
        let l = &mut w.chol[..m * width];
        cholesky_solve(l, rhs, rb, m, band)
    };
    if !solved {
        // Fallback: a cubic Hermite curve between the neighbours, slopes from them.
        let (a, b) = (from - 1, to);
        let (ya, yb) = (f64::from(x[a]), f64::from(x[b]));
        let da = ya - f64::from(x[a - 1]);
        let db = f64::from(x[b + 1]) - yb;
        let span = (m + 1) as f64;
        for (i, v) in w.rhs[..m].iter_mut().enumerate() {
            let t = (i + 1) as f64 / span;
            let (t2, t3) = (t * t, t * t * t);
            *v = (2.0 * t3 - 3.0 * t2 + 1.0) * ya
                + (t3 - 2.0 * t2 + t) * da * span
                + (-2.0 * t3 + 3.0 * t2) * yb
                + (t3 - t2) * db * span;
        }
    }
    for (i, v) in w.rhs[..m].iter().enumerate() {
        let t = from + i;
        let new = *v as f32;
        removed[t] += x[t] - new;
        x[t] = new;
    }
}

/// Solves `T u = rhs` in place for the symmetric banded Toeplitz `T(i, j) =
/// rb[|i − j|]` (`|i − j| ≤ band`, else 0) of size `m` by banded Cholesky (`l`:
/// `m × (band + 1)` scratch). False when `T` is not positive definite or the
/// result is not finite.
fn cholesky_solve(l: &mut [f64], rhs: &mut [f64], rb: &[f64], m: usize, band: usize) -> bool {
    let width = band + 1;
    let at = |i: usize, k: usize| i * width + (i - k);
    for i in 0..m {
        let j0 = i.saturating_sub(band);
        for j in j0..=i {
            let mut sum = rb[i - j];
            let k0 = j0.max(j.saturating_sub(band));
            for k in k0..j {
                sum -= l[at(i, k)] * l[at(j, k)];
            }
            if i == j {
                if sum.is_nan() || sum <= 0.0 {
                    return false;
                }
                l[at(i, i)] = sum.sqrt();
            } else {
                l[at(i, j)] = sum / l[at(j, j)];
            }
        }
    }
    for i in 0..m {
        let mut v = rhs[i];
        for k in i.saturating_sub(band)..i {
            v -= l[at(i, k)] * rhs[k];
        }
        rhs[i] = v / l[at(i, i)];
    }
    for i in (0..m).rev() {
        let mut v = rhs[i];
        for k in (i + 1)..(i + width).min(m) {
            v -= l[at(k, i)] * rhs[k];
        }
        rhs[i] = v / l[at(i, i)];
    }
    rhs[..m].iter().all(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{channel, music_like, white_noise};

    /// A click of `len` frames: a sharp spike with a decaying noisy tail (vinyl),
    /// or for odd seeds a burst of noise.
    fn click(len: usize, amp: f32, seed: u32) -> Vec<f32> {
        let noise = white_noise(len, 1.0, seed);
        (0..len)
            .map(|k| {
                let t = k as f32 / len.max(1) as f32;
                if k == 0 {
                    amp
                } else if seed.is_multiple_of(2) {
                    amp * (-3.0 * t).exp() * noise[k]
                } else {
                    amp * noise[k] * (1.0 - 0.5 * t)
                }
            })
            .collect()
    }

    /// Injects clicks into channel `c` of `x` (interleaved); their (start, len).
    fn inject(
        x: &mut [f32],
        channels: usize,
        c: usize,
        clicks: &[(usize, usize, f32)],
    ) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (i, &(at, len, amp)) in clicks.iter().enumerate() {
            for (k, v) in click(len, amp, i as u32 + 3).into_iter().enumerate() {
                x[(at + k) * channels + c] += v;
            }
            out.push((at, len));
        }
        out
    }

    fn run(d: &mut Declicker, x: &[f32], channels: usize) -> Vec<f32> {
        let lat = d.latency();
        let mut y = x.to_vec();
        y.extend(std::iter::repeat_n(0.0, lat * channels));
        for piece in y.chunks_mut(777 * channels) {
            d.process(piece);
        }
        y.split_off(lat * channels)
    }

    fn settings(sensitivity: u32, crackle: bool) -> DeclickSettings {
        DeclickSettings {
            enabled: true,
            sensitivity,
            crackle,
            clicks_only: false,
        }
    }

    #[test]
    fn the_geometry_follows_the_rate() {
        let g = Geometry::for_rate(44_100);
        assert_eq!((g.order, g.hop, g.len, g.latency()), (32, 256, 1024, 512));
        assert_eq!(g.max_click, 110);
        assert_eq!(Geometry::for_rate(48_000).hop, 256);
        assert_eq!(Geometry::for_rate(96_000).hop, 512);
        assert_eq!(Geometry::for_rate(192_000).order, 48);
        assert_eq!(Geometry::for_rate(192_000).max_click, 480);
        assert_eq!(Geometry::for_rate(384_000).hop, 2048);
        assert_eq!(Geometry::for_rate(8_000).hop, 256);
        for rate in [
            8_000, 22_050, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 384_000,
        ] {
            let g = Geometry::for_rate(rate);
            assert!(
                g.max_click + 2 * g.order + 2 * g.guard + g.gap < g.ahead,
                "{rate}"
            );
            assert!(g.pre >= 2 * g.order && g.crackle <= g.max_click);
            // The interpolation's known samples stay inside the window, its work
            // and memory bounded.
            assert!(g.interp >= g.order && g.pre >= g.interp, "{rate}");
            assert!(g.interp + g.max_click + g.gap + g.guard < g.ahead, "{rate}");
            assert!(chol_len(&g) < 200_000, "{rate}");
            for m in 1..=2 * g.max_click {
                let b = interp_order(&g, m).min(m - 1) as f64;
                assert!(m as f64 * b * b <= INTERP_BUDGET.max(m as f64 * 48.0 * 48.0));
            }
        }
        assert_eq!(Geometry::for_rate(44_100).interp, 128);
        assert_eq!(interp_order(&Geometry::for_rate(44_100), 10), 32);
        assert_eq!(interp_order(&Geometry::for_rate(44_100), 20), 62);
        assert_eq!(interp_order(&Geometry::for_rate(44_100), 100), 128);
        let s = DeclickSettings::default();
        assert!(!s.enabled && s.sensitivity == 50);
        assert!((s.threshold() - 6.93).abs() < 0.01);
        let loud = DeclickSettings {
            sensitivity: 400,
            ..s
        };
        assert_eq!(loud.sanitized().sensitivity, 100);
        assert!((loud.threshold() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn a_clean_signal_comes_out_delayed_and_bit_identical() {
        let rate = 44_100;
        let x = music_like(rate, 3.0, 2, 1);
        // The default sensitivity with and without crackle, and the highest one
        // for clicks (crackle at 100 % repairs a few dozen spots per second of
        // this signal: by design it trades false repairs for the faintest clicks).
        for (sensitivity, crackle) in [
            (DEFAULT_SENSITIVITY, false),
            (DEFAULT_SENSITIVITY, true),
            (100, false),
        ] {
            let mut d = Declicker::new(rate, 2, &settings(sensitivity, crackle));
            d.record(64);
            let y = run(&mut d, &x, 2);
            assert_eq!(d.recorded(), &[], "{sensitivity} crackle {crackle}");
            assert!(y.iter().zip(&x).all(|(a, b)| a.to_bits() == b.to_bits()));
        }
        // Silence and a pure tone too.
        let mut d = Declicker::new(rate, 1, &settings(DEFAULT_SENSITIVITY, true));
        let quiet = vec![0.0f32; 20_000];
        assert_eq!(run(&mut d, &quiet, 1), quiet);
        let tone = crate::audio::dsp::analysis::sine(440.0, rate, 1.0, 0.8, 1);
        assert_eq!(run(&mut d, &tone, 1), tone);
        assert_eq!(d.clicks(), 0);
    }

    #[test]
    fn injected_clicks_are_found_and_repaired() {
        let rate = 44_100;
        let clean = music_like(rate, 4.0, 2, 7);
        let mut x = clean.clone();
        // 32 clicks per channel, 1–100 frames, −26 to −6 dBFS, at known places.
        let mut truth = Vec::new();
        for c in 0..2 {
            let list: Vec<(usize, usize, f32)> = (0..32)
                .map(|k| {
                    let at = 3000 + k * 5300 + c * 1700 + (k * 37) % 400;
                    let len = [1, 3, 8, 20, 45, 100][k % 6];
                    let amp = [0.05, 0.12, 0.3, 0.5][k % 4];
                    (at, len, amp)
                })
                .collect();
            truth.push(inject(&mut x, 2, c, &list));
        }
        let mut d = Declicker::new(rate, 2, &settings(DEFAULT_SENSITIVITY, false));
        d.record(512);
        let y = run(&mut d, &x, 2);
        let found = d.recorded();
        // Recall: every click is covered by a repaired region.
        let mut hits = 0;
        for (c, list) in truth.iter().enumerate() {
            for &(at, len) in list {
                let covered = found.iter().any(|k| {
                    k.channel == c
                        && k.start as usize <= at + len / 2
                        && (k.start + u64::from(k.len)) as usize > at + len / 2
                });
                hits += usize::from(covered);
            }
        }
        let total: usize = truth.iter().map(Vec::len).sum();
        assert!(hits * 100 >= total * 95, "recall {hits}/{total}");
        // Precision: every repaired region overlaps a click.
        let true_hits = found
            .iter()
            .filter(|k| {
                truth[k.channel].iter().any(|&(at, len)| {
                    (k.start as usize) < at + len + 4
                        && (k.start as usize + k.len as usize) + 4 > at
                })
            })
            .count();
        assert!(
            true_hits * 100 >= found.len() * 95,
            "precision {true_hits}/{}",
            found.len()
        );
        // The repair: the error left in the click regions is far below the clicks
        // up to 0.5 ms (most vinyl clicks), and well below them for every click
        // (a gap of 1–2.3 ms in several notes cannot be predicted closely).
        for (c, list) in truth.iter().enumerate() {
            let (cl, xs, ys) = (channel(&clean, 2, c), channel(&x, 2, c), channel(&y, 2, c));
            for (longest, least_db) in [(20, 30.0), (100, 9.0)] {
                let (mut before, mut after) = (0.0f64, 0.0f64);
                for &(at, len) in list.iter().filter(|k| k.1 <= longest) {
                    for n in at..at + len {
                        before += f64::from(xs[n] - cl[n]).powi(2);
                        after += f64::from(ys[n] - cl[n]).powi(2);
                    }
                }
                let gain_db = 10.0 * (before / after.max(1e-30)).log10();
                assert!(
                    gain_db >= least_db,
                    "channel {c}, up to {longest}: {gain_db:.1} dB"
                );
            }
        }
        // Outside the clicks the signal is untouched.
        let mut touched = 0;
        for (i, (a, b)) in y.iter().zip(&x).enumerate() {
            if a.to_bits() != b.to_bits() {
                let (frame, c) = (i / 2, i % 2);
                let near = truth[c]
                    .iter()
                    .any(|&(at, len)| frame + 8 >= at && frame < at + len + 8);
                touched += usize::from(!near);
            }
        }
        assert!(
            touched < 40,
            "{touched} samples changed away from the clicks"
        );
    }

    #[test]
    fn crackle_needs_its_switch() {
        let rate = 48_000;
        let clean = music_like(rate, 2.0, 1, 11);
        let mut x = clean.clone();
        // Faint (−48 dBFS), very short clicks.
        let list: Vec<(usize, usize, f32)> = (0..40)
            .map(|k| (2000 + k * 2300, 2 + k % 3, 0.004))
            .collect();
        inject(&mut x, 1, 0, &list);
        let count = |crackle: bool| {
            let mut d = Declicker::new(rate, 1, &settings(DEFAULT_SENSITIVITY, crackle));
            run(&mut d, &x, 1);
            d.clicks()
        };
        let (without, with) = (count(false), count(true));
        assert!(
            (24..=40).contains(&with),
            "with crackle {with}, without {without}"
        );
        assert!(without + 5 <= with, "{without} / {with}");
    }

    #[test]
    fn long_bursts_and_onsets_are_left_alone() {
        let rate = 44_100;
        let mut x = music_like(rate, 1.5, 1, 3);
        // A 20 ms noise burst with a sharp attack (a snare) and a hard note onset.
        let burst = white_noise(882, 0.4, 9);
        for (k, v) in burst.iter().enumerate() {
            x[20_000 + k] += v * (-(k as f32) / 300.0).exp();
        }
        for (k, v) in x.iter_mut().enumerate().skip(40_000).take(10_000) {
            *v += 0.3 * (2.0 * std::f32::consts::PI * 330.0 * k as f32 / rate as f32).sin();
        }
        let mut d = Declicker::new(rate, 1, &settings(DEFAULT_SENSITIVITY, false));
        let y = run(&mut d, &x, 1);
        assert_eq!(d.clicks(), 0);
        assert!(y.iter().zip(&x).all(|(a, b)| a.to_bits() == b.to_bits()));
    }

    #[test]
    fn clicks_only_outputs_what_is_removed() {
        let rate = 44_100;
        let clean = music_like(rate, 1.5, 1, 5);
        let mut x = clean.clone();
        let list = [(10_000, 30, 0.4), (30_000, 6, 0.3), (50_000, 70, 0.25)];
        inject(&mut x, 1, 0, &list);
        let mut on = settings(DEFAULT_SENSITIVITY, false);
        let mut d = Declicker::new(rate, 1, &on);
        let repaired = run(&mut d, &x, 1);
        on.clicks_only = true;
        let mut d = Declicker::new(rate, 1, &on);
        let removed = run(&mut d, &x, 1);
        for (n, ((r, g), orig)) in repaired.iter().zip(&removed).zip(&x).enumerate() {
            assert!((r + g - orig).abs() < 1e-6, "frame {n}");
        }
        let removed_energy: f32 = removed.iter().map(|v| v * v).sum();
        assert!(removed_energy > 1.0, "{removed_energy}");
        // Away from the clicks: silence.
        assert!(removed[..9_000].iter().all(|v| *v == 0.0));
        // Switching live crossfades (no jump between the two outputs).
        let mut d = Declicker::new(rate, 1, &settings(DEFAULT_SENSITIVITY, false));
        let mut y = x.clone();
        let (a, b) = y.split_at_mut(20_000);
        d.process(a);
        d.configure(&on);
        d.process(b);
        let ramp = (MODE_RAMP_MS * f64::from(rate) / 1000.0) as usize;
        let lat = d.latency();
        let t = 20_000 - lat;
        // Halfway through the ramp both outputs count.
        let mid = 20_000 + ramp / 2;
        let expect = 0.5 * (repaired[mid - lat] + removed[mid - lat]);
        assert!((y[mid] - expect).abs() < 0.02, "{} vs {expect}", y[mid]);
        assert!(t > 0);
    }

    #[test]
    fn rates_channels_and_reset() {
        for (rate, ch) in [(96_000, 1), (192_000, 2), (44_100, 6)] {
            let clean = music_like(rate, 0.5, ch, 2);
            let mut x = clean.clone();
            let g = Geometry::for_rate(rate);
            let at = rate as usize / 4;
            inject(&mut x, ch, ch - 1, &[(at, g.max_click / 4, 0.3)]);
            let mut d = Declicker::new(rate, ch, &settings(DEFAULT_SENSITIVITY, false));
            assert_eq!(d.latency(), g.latency());
            d.record(8);
            let y = run(&mut d, &x, ch);
            assert_eq!(d.clicks(), 1, "{rate} Hz × {ch}: {:?}", d.recorded());
            assert_eq!(d.recorded()[0].channel, ch - 1);
            // The other channels are untouched.
            for c in 0..ch - 1 {
                assert_eq!(channel(&y, ch, c), channel(&x, ch, c));
            }
            d.reset();
            assert_eq!(d.clicks(), 0);
            let mut z = clean.clone();
            d.process(&mut z);
            assert!(z[..g.latency() * ch].iter().all(|v| *v == 0.0));
        }
        // NaN input is taken as silence.
        let mut d = Declicker::new(44_100, 1, &settings(50, true));
        let mut x = vec![f32::NAN; 4096];
        d.process(&mut x);
        assert!(x.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn the_interpolation_restores_a_smooth_signal() {
        let rate = 44_100;
        let tone: Vec<f32> = (0..4096)
            .map(|n| {
                let t = n as f32 / rate as f32;
                0.4 * (2.0 * std::f32::consts::PI * 300.0 * t).sin()
                    + 0.2 * (2.0 * std::f32::consts::PI * 1210.0 * t).sin()
            })
            .collect();
        let g = Geometry::for_rate(rate);
        let mut w = Work::new(&g);
        for (k, v) in w.r.iter_mut().enumerate().take(g.order + 1) {
            *v = (0..4096 - k)
                .map(|n| f64::from(tone[n]) * f64::from(tone[n + k]))
                .sum();
        }
        w.r[0] *= 1.0 + WHITE_NOISE;
        ar(&mut w, g.order);
        let mut x = tone.clone();
        let mut removed = vec![0.0; x.len()];
        x[2000..2060].fill(0.9);
        interpolate(&mut x, &mut removed, 2000, 60, g.order, &mut w);
        let err = (2000..2060)
            .map(|n| (x[n] - tone[n]).abs())
            .fold(0.0f32, f32::max);
        assert!(err < 0.01, "{err}");
        // The fallback curve meets both ends.
        let mut y = tone.clone();
        let mut removed = vec![0.0; y.len()];
        w.rb.fill(0.0);
        w.rb[0] = -1.0;
        interpolate(&mut y, &mut removed, 2000, 10, g.order, &mut w);
        assert!((y[2000] - tone[1999]).abs() < 0.05 && (y[2009] - tone[2010]).abs() < 0.05);
    }
}
