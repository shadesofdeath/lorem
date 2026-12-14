//! Musical key estimation (Faz 44) on mono audio at the analysis rate
//! ([`super::bpmkey::ANALYSIS_RATE`]).
//!
//! A chromagram from spectral peaks: 8192-point Hann frames (hop 4096, about 1.3 Hz
//! per bin at 11025 Hz), every local maximum between 55 Hz and 2 kHz located by
//! parabolic interpolation and added to its pitch class with its magnitude, weighted
//! down as it lies further from the equal-tempered pitch (A = 440 Hz). Each frame's
//! chroma is normalized to sum 1 (frames 60 dB below the loudest are left out), so
//! loud passages do not outvote the rest. The summed chroma is correlated (Pearson)
//! with the Krumhansl–Kessler major and minor profiles in all twelve rotations; the
//! best of the 24 is the key, when it correlates by at least [`MIN_CORRELATION`]
//! (drums alone or noise reach about 0.3–0.5, tonal music 0.8–0.97).

use crate::health::fft::{hann, Complex, RealFft};
use crate::library::musickey::Key;

const FRAME: usize = 8192;
const HOP: usize = 4096;
const LOW_HZ: f64 = 55.0;
const HIGH_HZ: f64 = 2000.0;
/// Peaks below the frame's loudest peak by more than this ratio (−60 dB) are noise.
const PEAK_FLOOR: f32 = 1e-3;
/// Correlation below which the chroma has no key to report.
pub const MIN_CORRELATION: f64 = 0.55;

/// Krumhansl–Kessler probe-tone ratings, major key, from the tonic up.
pub const MAJOR_PROFILE: [f64; 12] = [
    6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88,
];
/// Krumhansl–Kessler probe-tone ratings, minor key.
pub const MINOR_PROFILE: [f64; 12] = [
    6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17,
];

/// Accumulates the chroma of pushed samples.
pub struct KeyAnalyzer {
    rate: u32,
    window: Vec<f32>,
    fft: Option<RealFft>,
    frame: Vec<f32>,
    spectrum: Vec<Complex>,
    mags: Vec<f32>,
    pending: Vec<f32>,
    /// Per-frame chroma (normalized) and the frame's loudest peak.
    frames: Vec<([f32; 12], f32)>,
}

impl KeyAnalyzer {
    pub fn new(rate: u32) -> KeyAnalyzer {
        KeyAnalyzer {
            rate: rate.max(1),
            window: hann(FRAME),
            fft: RealFft::new(FRAME),
            frame: vec![0.0; FRAME],
            spectrum: vec![Complex::ZERO; FRAME / 2 + 1],
            mags: vec![0.0; FRAME / 2 + 1],
            pending: Vec::with_capacity(2 * FRAME),
            frames: Vec::new(),
        }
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
        for (m, z) in self.mags.iter_mut().zip(&self.spectrum) {
            *m = z.norm_sqr().sqrt();
        }
        let bin_hz = f64::from(self.rate) / FRAME as f64;
        let lo = ((LOW_HZ / bin_hz).floor() as usize).max(1);
        let hi = ((HIGH_HZ / bin_hz).ceil() as usize).min(self.mags.len() - 2);
        let loudest = self.mags[lo..=hi].iter().copied().fold(0.0f32, f32::max);
        if loudest <= f32::EPSILON {
            return;
        }
        let floor = loudest * PEAK_FLOOR;
        let mut chroma = [0.0f32; 12];
        for k in lo..=hi {
            let (a, b, c) = (self.mags[k - 1], self.mags[k], self.mags[k + 1]);
            if b < floor || b <= a || b < c {
                continue;
            }
            // Parabolic interpolation on log magnitudes.
            let (la, lb, lc) = (a.max(1e-12).ln(), b.ln(), c.max(1e-12).ln());
            let den = la - 2.0 * lb + lc;
            let delta = if den.abs() > 1e-12 {
                (0.5 * (la - lc) / den).clamp(-0.5, 0.5)
            } else {
                0.0
            };
            let freq = (k as f64 + f64::from(delta)) * bin_hz;
            if !(LOW_HZ..=HIGH_HZ).contains(&freq) {
                continue;
            }
            let midi = 69.0 + 12.0 * (freq / 440.0).log2();
            let nearest = midi.round();
            let off = (midi - nearest).abs();
            let weight = (1.0 - 2.0 * off).max(0.0) as f32;
            let pc = (nearest as i64).rem_euclid(12) as usize;
            chroma[pc] += b * weight;
        }
        let sum: f32 = chroma.iter().sum();
        if sum > 0.0 {
            for c in chroma.iter_mut() {
                *c /= sum;
            }
            self.frames.push((chroma, loudest));
        }
    }

    /// The summed chroma (C first) of the frames within 60 dB of the loudest.
    pub fn chroma(&self) -> Option<[f64; 12]> {
        let loudest = self.frames.iter().map(|f| f.1).fold(0.0f32, f32::max);
        if loudest <= 0.0 {
            return None;
        }
        let gate = loudest * PEAK_FLOOR;
        let mut out = [0.0f64; 12];
        for (chroma, peak) in &self.frames {
            if *peak >= gate {
                for (o, c) in out.iter_mut().zip(chroma) {
                    *o += f64::from(*c);
                }
            }
        }
        out.iter().any(|v| *v > 0.0).then_some(out)
    }

    /// The key and its correlation (−1…1), or `None` without pitched content or
    /// when no key fits ([`MIN_CORRELATION`]).
    pub fn finish(&self) -> Option<(Key, f64)> {
        best_key(&self.chroma()?).filter(|(_, r)| *r >= MIN_CORRELATION)
    }
}

/// Key of a whole signal (see [`KeyAnalyzer`]).
pub fn estimate(mono: &[f32], rate: u32) -> Option<(Key, f64)> {
    let mut a = KeyAnalyzer::new(rate);
    a.push(mono);
    a.finish()
}

fn pearson(x: &[f64; 12], y: &[f64; 12]) -> f64 {
    let mx = x.iter().sum::<f64>() / 12.0;
    let my = y.iter().sum::<f64>() / 12.0;
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (a, b) in x.iter().zip(y) {
        let (dx, dy) = (a - mx, b - my);
        sxy += dx * dy;
        sxx += dx * dx;
        syy += dy * dy;
    }
    if sxx <= 0.0 || syy <= 0.0 {
        return 0.0;
    }
    sxy / (sxx * syy).sqrt()
}

/// The key whose profile correlates best with `chroma` (C first), with that
/// correlation; `None` for a flat chroma.
pub fn best_key(chroma: &[f64; 12]) -> Option<(Key, f64)> {
    let mx = chroma.iter().sum::<f64>() / 12.0;
    if chroma.iter().all(|c| (c - mx).abs() <= 1e-12) {
        return None;
    }
    let mut best: Option<(Key, f64)> = None;
    for key in Key::all() {
        let profile = if key.minor {
            &MINOR_PROFILE
        } else {
            &MAJOR_PROFILE
        };
        let mut rotated = [0.0f64; 12];
        for (i, r) in rotated.iter_mut().enumerate() {
            *r = chroma[(usize::from(key.tonic) + i) % 12];
        }
        let c = pearson(&rotated, profile);
        if best.is_none_or(|(_, b)| c > b) {
            best = Some((key, c));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_pick_their_own_key() {
        for key in Key::all() {
            let profile = if key.minor {
                MINOR_PROFILE
            } else {
                MAJOR_PROFILE
            };
            let mut chroma = [0.0; 12];
            for (i, p) in profile.iter().enumerate() {
                chroma[(usize::from(key.tonic) + i) % 12] = *p;
            }
            let (found, c) = best_key(&chroma).expect("key");
            assert_eq!(found, key);
            assert!((c - 1.0).abs() < 1e-9);
        }
        assert_eq!(best_key(&[1.0; 12]), None);
    }

    #[test]
    fn silence_has_no_key() {
        assert_eq!(estimate(&vec![0.0; 11025 * 5], 11025), None);
    }
}
