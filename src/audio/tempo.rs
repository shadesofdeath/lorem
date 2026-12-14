//! Tempo estimation (Faz 44) on mono audio at the analysis rate
//! ([`super::bpmkey::ANALYSIS_RATE`]).
//!
//! 1. Onset strength: spectral flux of log-compressed magnitudes (512-point frames,
//!    hop 64, so about 172 values per second at 11025 Hz), minus its local mean and
//!    half-wave rectified; the same for the band below [`LOW_HZ`] (kick drum, bass)
//!    and the band above it (snare, claps).
//! 2. The autocorrelation of the full-band envelope (through the FFT, unbiased,
//!    normalized to lag 0).
//! 3. A comb of four teeth (`r(P) + r(2P) + r(3P) + r(4P)`) scores every tempo of
//!    60–200 BPM, weighted by a log-normal prior around 120 BPM (σ = one octave); a
//!    comb with every tooth up to 16 s refines the best to 0.01 BPM.
//! 4. Octave rule: of that tempo, its half and its double (within 60–200), the one
//!    with the clearest backbeat wins — low-band onsets on a beat where the next
//!    beat has none, and high-band onsets on that next beat where the first has
//!    none (kick on 1 and 3, snare on 2 and 4). Without a backbeat (no drums, four
//!    on the floor) the prior's choice stays. Drum and bass at 174 BPM so comes out
//!    as 174, not 87; music whose half and double tempo fit equally well and that
//!    has no backbeat gets the one closer to 120 BPM.
//! 5. The tempo is reported to 0.1 BPM.
//!
//! Analysis is streaming: samples are pushed in blocks and only the onset envelopes
//! are kept, so a ten-minute track needs a few megabytes.

use crate::health::fft::{hann, Complex, Fft, RealFft};

pub const MIN_BPM: f64 = 60.0;
pub const MAX_BPM: f64 = 200.0;
/// Centre of the tempo prior.
pub const PRIOR_BPM: f64 = 120.0;
/// Width of the prior, in octaves (log2 of the tempo ratio).
const PRIOR_OCTAVES: f64 = 1.0;
const FRAME: usize = 512;
const HOP: usize = 64;
/// Backbeat strength (see [`backbeat`]) from which it decides the octave.
pub const BACKBEAT: f64 = 0.25;
/// Without a backbeat, the double tempo is taken when the beats it adds (odd
/// multiples of half the period) correlate at least this well relative to the
/// beats (see [`faster_ratio`]): every beat marked alike, as by a metronome.
pub const FASTER: f64 = 0.7;
/// Window of the folding in [`backbeat`], seconds.
const FOLD_S: f64 = 8.0;
/// Split between the low band (kick) and the high band (snare).
pub const LOW_HZ: f64 = 120.0;
/// Teeth of the scoring comb.
const TEETH: usize = 4;
/// Longest lag the refinement comb looks at, seconds.
const REFINE_LAG_S: f64 = 16.0;
/// Mean comb correlation below which there is no tempo to report.
const MIN_PULSE: f64 = 0.05;
/// Onset strength that counts as an onset (a steady tone's flux stays below 1; an
/// onset in a passage at −50 dBFS reaches tens).
const MIN_ONSET: f32 = 2.0;
/// Frames above [`MIN_ONSET`] needed for a tempo (a few onsets at least).
const MIN_ONSET_FRAMES: usize = 16;
/// Half width of the local mean taken off the flux, seconds.
const MEAN_S: f64 = 0.2;
/// Log compression: `ln(1 + GAMMA · magnitude)`.
const GAMMA: f32 = 1000.0;

/// Accumulates the onset envelope of pushed samples.
pub struct TempoAnalyzer {
    rate: u32,
    window: Vec<f32>,
    fft: Option<RealFft>,
    frame: Vec<f32>,
    spectrum: Vec<Complex>,
    prev: Vec<f32>,
    cur: Vec<f32>,
    pending: Vec<f32>,
    flux: Vec<f32>,
    /// Flux of the bins below [`LOW_HZ`] and of the bins above.
    flux_low: Vec<f32>,
    flux_high: Vec<f32>,
    /// First bin of the high band.
    split: usize,
    first: bool,
}

impl TempoAnalyzer {
    pub fn new(rate: u32) -> TempoAnalyzer {
        let bins = FRAME / 2 + 1;
        TempoAnalyzer {
            rate: rate.max(1),
            window: hann(FRAME),
            fft: RealFft::new(FRAME),
            frame: vec![0.0; FRAME],
            spectrum: vec![Complex::ZERO; bins],
            prev: vec![0.0; bins],
            cur: vec![0.0; bins],
            pending: Vec::with_capacity(4 * FRAME),
            flux: Vec::new(),
            flux_low: Vec::new(),
            flux_high: Vec::new(),
            split: ((LOW_HZ * FRAME as f64 / f64::from(rate.max(1))).ceil() as usize).max(2),
            first: true,
        }
    }

    /// Onset values per second.
    pub fn frame_rate(&self) -> f64 {
        f64::from(self.rate) / HOP as f64
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.pending.extend_from_slice(samples);
        let mut pos = 0;
        while pos + FRAME <= self.pending.len() {
            self.process(pos);
            pos += HOP;
        }
        self.pending.drain(..pos);
    }

    fn process(&mut self, pos: usize) {
        let Some(fft) = self.fft.as_mut() else {
            return;
        };
        for ((f, s), w) in self
            .frame
            .iter_mut()
            .zip(&self.pending[pos..pos + FRAME])
            .zip(&self.window)
        {
            *f = s * w;
        }
        if !fft.forward(&self.frame, &mut self.spectrum) {
            return;
        }
        // A full-scale sine has magnitude 1.
        let scale = 4.0 / FRAME as f32;
        for (c, z) in self.cur.iter_mut().zip(&self.spectrum) {
            *c = (1.0 + GAMMA * z.norm_sqr().sqrt() * scale).ln();
        }
        if self.first {
            self.first = false;
        } else {
            let rise = |range: std::ops::Range<usize>| -> f32 {
                self.cur[range.clone()]
                    .iter()
                    .zip(&self.prev[range])
                    .map(|(c, p)| (c - p).max(0.0))
                    .sum()
            };
            let split = self.split.min(self.cur.len());
            let low = rise(1..split);
            let high = rise(split..self.cur.len());
            self.flux.push(low + high);
            self.flux_low.push(low);
            self.flux_high.push(high);
        }
        std::mem::swap(&mut self.cur, &mut self.prev);
    }

    /// The onset strength: flux minus its local mean, half-wave rectified.
    pub fn envelope(&self) -> Vec<f32> {
        rectify(&self.flux, self.frame_rate())
    }

    /// The tempo in BPM (to 0.1), or `None` without a pulse (silence, a steady tone).
    pub fn finish(&self) -> Option<f64> {
        let fr = self.frame_rate();
        let bands = (rectify(&self.flux_low, fr), rectify(&self.flux_high, fr));
        estimate_from_envelopes(&self.envelope(), Some((&bands.0, &bands.1)), fr)
    }
}

/// `flux` minus its local mean (±[`MEAN_S`]), half-wave rectified.
fn rectify(flux: &[f32], fr: f64) -> Vec<f32> {
    let n = flux.len();
    let half = (MEAN_S * fr).round().max(1.0) as usize;
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0.0f64);
    let mut acc = 0.0f64;
    for &f in flux {
        acc += f64::from(f);
        prefix.push(acc);
    }
    (0..n)
        .map(|i| {
            let lo = i.saturating_sub(half);
            let hi = (i + half + 1).min(n);
            let mean = (prefix[hi] - prefix[lo]) / (hi - lo) as f64;
            (f64::from(flux[i]) - mean).max(0.0) as f32
        })
        .collect()
}

/// Tempo of a whole signal (see [`TempoAnalyzer`]).
pub fn estimate(mono: &[f32], rate: u32) -> Option<f64> {
    let mut a = TempoAnalyzer::new(rate);
    a.push(mono);
    a.finish()
}

/// Normalized, unbiased autocorrelation `r[0..=max_lag]` of `e` (mean removed);
/// `None` when `e` is constant.
fn autocorrelation(e: &[f32], max_lag: usize) -> Option<Vec<f64>> {
    let n = e.len();
    if n < 2 {
        return None;
    }
    let mean = e.iter().map(|&v| f64::from(v)).sum::<f64>() / n as f64;
    let size = (2 * n).next_power_of_two();
    let fft = Fft::new(size)?;
    let mut buf = vec![Complex::ZERO; size];
    for (b, &v) in buf.iter_mut().zip(e) {
        *b = Complex::new((f64::from(v) - mean) as f32, 0.0);
    }
    if !fft.forward(&mut buf) {
        return None;
    }
    for b in buf.iter_mut() {
        *b = Complex::new(b.norm_sqr(), 0.0);
    }
    if !fft.inverse(&mut buf) {
        return None;
    }
    let max_lag = max_lag.min(n - 1);
    let mut r: Vec<f64> = (0..=max_lag)
        .map(|l| f64::from(buf[l].re) / (n - l) as f64)
        .collect();
    let r0 = r[0];
    if r0 <= f64::EPSILON || !r0.is_finite() {
        return None;
    }
    for v in r.iter_mut() {
        *v /= r0;
    }
    Some(r)
}

/// `r` at a fractional lag (linear interpolation); 0 beyond its end.
fn at(r: &[f64], lag: f64) -> f64 {
    if lag < 0.0 {
        return 0.0;
    }
    let i = lag.floor() as usize;
    let frac = lag - i as f64;
    match (r.get(i), r.get(i + 1)) {
        (Some(a), Some(b)) => a + (b - a) * frac,
        (Some(a), None) if frac == 0.0 => *a,
        _ => 0.0,
    }
}

fn prior(bpm: f64) -> f64 {
    let octaves = (bpm / PRIOR_BPM).log2() / PRIOR_OCTAVES;
    (-0.5 * octaves * octaves).exp()
}

/// Mean correlation of the comb with `teeth` teeth at period `p` (frames).
fn comb(r: &[f64], p: f64, teeth: usize) -> f64 {
    (1..=teeth).map(|k| at(r, k as f64 * p)).sum::<f64>() / teeth as f64
}

/// How well the beats the double tempo adds (odd multiples of `p / 2`) correlate,
/// relative to the beats at period `p`.
fn faster_ratio(r: &[f64], p: f64) -> f64 {
    let beats = comb(r, p, TEETH);
    if beats <= 0.0 {
        return 0.0;
    }
    let added = [1.0, 3.0, 5.0, 7.0]
        .iter()
        .map(|k| at(r, k * p / 2.0))
        .sum::<f64>()
        / 4.0;
    added / beats
}

/// Mean level per bin of `e[range]` folded onto period `period` (frames), smoothed
/// circularly (a frame of jitter), with its range (max − min).
fn fold(e: &[f32], range: std::ops::Range<usize>, period: f64, bins: usize) -> (Vec<f64>, f64) {
    let mut sum = vec![0.0f64; bins];
    let mut count = vec![0u32; bins];
    for i in range {
        let b = ((((i as f64) % period) / period * bins as f64) as usize).min(bins - 1);
        sum[b] += f64::from(e[i]);
        count[b] += 1;
    }
    let mean: Vec<f64> = sum
        .iter()
        .zip(&count)
        .map(|(s, &c)| if c > 0 { s / f64::from(c) } else { 0.0 })
        .collect();
    let smooth: Vec<f64> = (0..bins)
        .map(|j| 0.25 * mean[(j + bins - 1) % bins] + 0.5 * mean[j] + 0.25 * mean[(j + 1) % bins])
        .collect();
    let max = smooth.iter().copied().fold(f64::MIN, f64::max);
    let min = smooth.iter().copied().fold(f64::MAX, f64::min);
    (smooth, max - min)
}

/// Backbeat strength at beat period `q` (frames), 0…1: the low and high band
/// envelopes are folded onto two beats in windows of [`FOLD_S`] (each window finds
/// its own phase, so slow drift does not smear it); at the best phase both the low
/// band's drop from the first beat to the second and the high band's rise are
/// large (each relative to its band's range). The windows are averaged.
fn backbeat(low: &[f32], high: &[f32], q: f64, fr: f64) -> f64 {
    let n = low.len().min(high.len());
    let bins = ((2.0 * q).round() as usize).max(8) & !1;
    let half = bins / 2;
    let window = ((FOLD_S * fr) as usize).max((4.0 * q) as usize);
    let (mut total, mut windows) = (0.0f64, 0usize);
    let mut start = 0;
    while start < n {
        let end = (start + window).min(n);
        if end - start < (2.0 * q) as usize * 2 {
            break;
        }
        let (l, lr) = fold(low, start..end, 2.0 * q, bins);
        let (h, hr) = fold(high, start..end, 2.0 * q, bins);
        windows += 1;
        if lr > 1e-9 && hr > 1e-9 {
            let best = (0..bins)
                .map(|j| {
                    let drop = (l[j] - l[(j + half) % bins]) / lr;
                    let rise = (h[(j + half) % bins] - h[j]) / hr;
                    drop.min(rise)
                })
                .fold(0.0f64, f64::max);
            total += best;
        }
        if end == n {
            break;
        }
        start += window / 2;
    }
    if windows == 0 {
        0.0
    } else {
        total / windows as f64
    }
}

/// The tempo whose comb fits best between `lo` and `hi` BPM in steps of `step`,
/// with every tooth up to the end of `r`.
fn refine(r: &[f64], fr: f64, lo: f64, hi: f64, step: f64) -> f64 {
    let last = r.len().saturating_sub(2) as f64;
    let mut best = (lo, f64::MIN);
    let steps = ((hi - lo) / step).round().max(0.0) as usize;
    for i in 0..=steps {
        let b = lo + i as f64 * step;
        let p = 60.0 * fr / b;
        let teeth = ((last / p).floor() as usize).max(1);
        let s = comb(r, p, teeth);
        if s > best.1 {
            best = (b, s);
        }
    }
    best.0
}

/// Tempo from an onset envelope with `fr` values per second, and the low and high
/// band envelopes for the octave rule.
pub fn estimate_from_envelopes(e: &[f32], bands: Option<(&[f32], &[f32])>, fr: f64) -> Option<f64> {
    let period = |bpm: f64| 60.0 * fr / bpm;
    if e.iter().filter(|&&v| v > MIN_ONSET).count() < MIN_ONSET_FRAMES {
        return None;
    }
    let refine_lag = (REFINE_LAG_S * fr).ceil() as usize;
    let coarse_lag = (period(MIN_BPM) * TEETH as f64).ceil() as usize + 2;
    let r = autocorrelation(e, refine_lag.max(coarse_lag))?;
    // Coarse: 0.5 BPM steps.
    let mut best = (0.0, 0.0);
    let mut pulse = 0.0f64;
    let steps = ((MAX_BPM - MIN_BPM) * 2.0).round() as usize;
    for i in 0..=steps {
        let bpm = MIN_BPM + i as f64 * 0.5;
        let s = comb(&r, period(bpm), TEETH);
        pulse = pulse.max(s);
        let score = s.max(0.0) * prior(bpm);
        if score > best.1 {
            best = (bpm, score);
        }
    }
    if pulse < MIN_PULSE || best.1 <= 0.0 {
        return None;
    }
    // Fine: 0.01 BPM steps within ±1.5 %.
    let mut bpm = refine(&r, fr, best.0 * 0.985, best.0 * 1.015, 0.01);
    // Octave rule.
    if let Some((low, high)) = bands {
        let mut pick = (bpm, BACKBEAT);
        for c in [bpm / 2.0, bpm, bpm * 2.0] {
            if !(MIN_BPM - 0.5..=MAX_BPM + 0.5).contains(&c) {
                continue;
            }
            let b = backbeat(low, high, period(c), fr);
            if b > pick.1 {
                pick = (c, b);
            }
        }
        bpm = pick.0;
        if pick.1 > BACKBEAT {
            return Some(round_bpm(bpm));
        }
    }
    while bpm * 2.0 <= MAX_BPM + 0.5 && faster_ratio(&r, period(bpm)) >= FASTER {
        bpm *= 2.0;
    }
    Some(round_bpm(bpm))
}

/// To 0.1 BPM, within the range.
fn round_bpm(bpm: f64) -> f64 {
    ((bpm * 10.0).round() / 10.0).clamp(MIN_BPM, MAX_BPM)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolation_and_prior() {
        let r = [1.0, 0.5, 0.0];
        assert_eq!(at(&r, 0.5), 0.75);
        assert_eq!(at(&r, 2.0), 0.0);
        assert_eq!(at(&r, 5.0), 0.0);
        assert_eq!(at(&r, -1.0), 0.0);
        assert!((prior(120.0) - 1.0).abs() < 1e-12);
        assert!(prior(90.0) > prior(180.0));
        assert!((prior(60.0) - prior(240.0)).abs() < 1e-12);
    }

    #[test]
    fn silence_and_steady_tone_have_no_tempo() {
        let rate = 11025;
        assert_eq!(estimate(&vec![0.0; rate as usize * 10], rate), None);
        let tone: Vec<f32> = (0..rate * 10)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5)
            .collect();
        assert_eq!(estimate(&tone, rate), None);
    }
}
