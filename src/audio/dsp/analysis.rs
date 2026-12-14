//! Offline measurement helpers shared by the DSP and decoder tests: tone power
//! (Goertzel), RMS, sine/noise generators and a discontinuity metric.
//!
//! Nothing here runs on the audio thread; these functions may allocate.

use std::f64::consts::PI;

/// Mean-square power of the component at `freq` Hz in the mono signal `samples`.
///
/// Hann-windowed Goertzel evaluated at exactly `freq` (which need not fall on a DFT
/// bin), normalised by the window sum so that a sine of amplitude `A` at `freq` gives
/// `A² / 2`. A full-scale sine therefore yields ≈ 0.5 and the value is directly
/// comparable with `rms(samples)²`; the tone amplitude is `sqrt(2 · power)` (see
/// [`tone_amplitude`]). Returns 0.0 for fewer than two samples or an invalid rate.
pub fn goertzel_power(samples: &[f32], sample_rate: f32, freq: f32) -> f32 {
    let n = samples.len();
    if n < 2 || sample_rate.is_nan() || sample_rate <= 0.0 || !freq.is_finite() {
        return 0.0;
    }
    let omega = 2.0 * PI * f64::from(freq) / f64::from(sample_rate);
    let coeff = 2.0 * omega.cos();
    let span = (n - 1) as f64;
    let (mut s1, mut s2, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
    for (i, &x) in samples.iter().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / span).cos();
        wsum += w;
        let s0 = f64::from(x) * w + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    if wsum <= 0.0 {
        return 0.0;
    }
    let mag2 = (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0);
    (2.0 * mag2 / (wsum * wsum)) as f32
}

/// Amplitude of the sinusoidal component at `freq`: `sqrt(2 · goertzel_power)`.
pub fn tone_amplitude(samples: &[f32], sample_rate: f32, freq: f32) -> f32 {
    (2.0 * goertzel_power(samples, sample_rate, freq)).sqrt()
}

/// Fraction of the signal power that sits at `freq`, measured on consecutive
/// non-overlapping windows of `window` samples: returns `(mean, minimum)` of
/// `goertzel_power / rms²` over all windows (silent windows and a trailing partial
/// window are skipped; `(0, 0)` if no window qualifies).
///
/// Use this instead of one long Goertzel for processed audio such as time-stretched
/// output: inaudible sub-sample phase jitter between segments spreads a tone over a
/// fraction of a hertz, which a multi-second analysis window would count as loss.
pub fn windowed_tone_fraction(
    samples: &[f32],
    sample_rate: f32,
    freq: f32,
    window: usize,
) -> (f32, f32) {
    let (mut sum, mut min, mut count) = (0.0f64, f32::INFINITY, 0usize);
    for w in samples.chunks_exact(window.max(2)) {
        let total = rms(w).powi(2);
        if total <= 0.0 {
            continue;
        }
        let fraction = goertzel_power(w, sample_rate, freq) / total;
        sum += f64::from(fraction);
        min = min.min(fraction);
        count += 1;
    }
    if count == 0 {
        (0.0, 0.0)
    } else {
        ((sum / count as f64) as f32, min)
    }
}

/// Root-mean-square level of `samples` (0.0 for an empty slice).
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Interleaved sine of `secs` seconds at `rate` Hz: `amp · sin(2π · freq · n / rate)`,
/// the same value in every channel (at least one channel is produced).
pub fn sine(freq: f32, rate: u32, secs: f32, amp: f32, channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = if secs > 0.0 && rate > 0 {
        (f64::from(secs) * f64::from(rate)).round() as usize
    } else {
        0
    };
    let omega = if rate > 0 {
        2.0 * PI * f64::from(freq) / f64::from(rate)
    } else {
        0.0
    };
    let mut out = Vec::with_capacity(frames * channels);
    for n in 0..frames {
        let v = (f64::from(amp) * (omega * n as f64).sin()) as f32;
        out.extend(std::iter::repeat_n(v, channels));
    }
    out
}

/// Deterministic white noise, uniformly distributed in `[-amp, amp]` (xorshift32).
pub fn white_noise(len: usize, amp: f32, seed: u32) -> Vec<f32> {
    let mut state = if seed == 0 { 0x2545_F491 } else { seed };
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let unit = f64::from(state) / f64::from(u32::MAX);
            ((unit * 2.0 - 1.0) * f64::from(amp)) as f32
        })
        .collect()
}

/// Extracts channel `index` from an interleaved buffer with `channels` channels.
pub fn channel(samples: &[f32], channels: usize, index: usize) -> Vec<f32> {
    let channels = channels.max(1);
    samples
        .iter()
        .skip(index)
        .step_by(channels)
        .copied()
        .collect()
}

/// Largest absolute sample-to-sample jump within any channel of an interleaved buffer.
///
/// For a sine of amplitude `A` the natural value is ≈ `2π · freq / rate · A`; a clearly
/// larger result indicates a discontinuity (click). Returns `f32::INFINITY` if a NaN
/// is involved, so that broken output can never pass a threshold test.
pub fn max_abs_step(samples: &[f32], channels: usize) -> f32 {
    let channels = channels.max(1);
    let mut max = 0.0f32;
    for c in 0..channels {
        let mut prev: Option<f32> = None;
        for &x in samples.iter().skip(c).step_by(channels) {
            if let Some(p) = prev {
                let d = (x - p).abs();
                if d.is_nan() {
                    return f32::INFINITY;
                }
                max = max.max(d);
            }
            prev = Some(x);
        }
    }
    max
}

/// A music-like test signal without clicks (Faz 48): `channels` interleaved
/// channels of `secs` seconds at `rate`. A new note every 0.2–0.45 s from a
/// pentatonic scale (A2–A5, four harmonics, 15 ms raised-cosine attack, 0.7 s
/// exponential decay, 5 Hz vibrato of ±0.3 %), each channel with its own pan and
/// phase, plus white noise at −66 dBFS and a 20 ms fade-out; peaks stay below
/// about 0.6.
/// Deterministic for `seed`.
pub fn music_like(rate: u32, secs: f32, channels: usize, seed: u32) -> Vec<f32> {
    const SCALE: [i32; 5] = [0, 2, 4, 7, 9];
    let channels = channels.max(1);
    let fs = f64::from(rate.max(1));
    let frames = (f64::from(secs.max(0.0)) * fs).round() as usize;
    let mut state = seed.wrapping_mul(2_654_435_761).max(1);
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        f64::from(state) / f64::from(u32::MAX)
    };
    // (start frame, frequency, level, pan).
    let mut notes = Vec::new();
    let mut t = 0.0;
    while t < f64::from(secs) {
        let degree = (next() * 15.0) as i32;
        let midi = 45 + 12 * (degree / 5) + SCALE[(degree % 5) as usize];
        let freq = 440.0 * 2f64.powf(f64::from(midi - 69) / 12.0);
        notes.push(((t * fs) as usize, freq, 0.06 + 0.08 * next(), next()));
        t += 0.2 + 0.25 * next();
    }
    let noise = white_noise(frames * channels, 0.0005, seed.wrapping_add(17));
    let attack = 0.015 * fs;
    let length = (1.5 * fs) as usize;
    let mut out = vec![0.0f32; frames * channels];
    for &(start, freq, level, pan) in &notes {
        for n in start..(start + length).min(frames) {
            let k = (n - start) as f64;
            let tt = k / fs;
            let env = if k < attack {
                0.5 - 0.5 * (PI * k / attack).cos()
            } else {
                (-(k - attack) / (0.7 * fs)).exp()
            };
            let phase = 2.0 * PI * freq * tt - 0.003 * freq / 5.0 * (2.0 * PI * 5.0 * tt).cos();
            for c in 0..channels {
                let side = if channels == 1 {
                    1.0
                } else {
                    let p = (pan + c as f64 / channels as f64) % 1.0;
                    0.6 + 0.4 * p
                };
                let shift = c as f64 * 0.7;
                let v: f64 = [1.0, 0.5, 0.3, 0.15]
                    .iter()
                    .enumerate()
                    .map(|(h, a)| a * ((h + 1) as f64 * phase + shift).sin())
                    .sum();
                out[n * channels + c] += (level * env * side * v) as f32;
            }
        }
    }
    for (o, z) in out.iter_mut().zip(&noise) {
        *o += z;
    }
    // A 20 ms fade-out, as a track ends.
    let fade = ((0.02 * fs) as usize).min(frames);
    for k in 0..fade {
        let g = (0.5 - 0.5 * (PI * k as f64 / fade as f64).cos()) as f32;
        for c in 0..channels {
            out[(frames - 1 - k) * channels + c] *= g;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goertzel_normalisation_full_scale_sine() {
        let x = sine(1000.0, 48_000, 0.5, 1.0, 1);
        let p = goertzel_power(&x, 48_000.0, 1000.0);
        assert!((p - 0.5).abs() < 0.005, "power {p}");
        let r = rms(&x);
        assert!((r * r - 0.5).abs() < 0.005);
    }

    #[test]
    fn goertzel_off_bin_frequency_and_amplitude() {
        // 997 Hz over 0.3 s is not on a bin; Goertzel is evaluated at the exact frequency.
        let x = sine(997.0, 44_100, 0.3, 0.25, 1);
        let a = tone_amplitude(&x, 44_100.0, 997.0);
        assert!((a - 0.25).abs() < 0.002, "amplitude {a}");
        // A different frequency sees almost nothing.
        let other = goertzel_power(&x, 44_100.0, 3000.0);
        assert!(other < 1e-8, "leakage {other}");
    }

    #[test]
    fn goertzel_degenerate_inputs() {
        assert_eq!(goertzel_power(&[], 44_100.0, 1000.0), 0.0);
        assert_eq!(goertzel_power(&[1.0], 44_100.0, 1000.0), 0.0);
        assert_eq!(goertzel_power(&[1.0, 2.0, 3.0], 0.0, 1000.0), 0.0);
        assert_eq!(goertzel_power(&[1.0, 2.0, 3.0], f32::NAN, 1000.0), 0.0);
    }

    #[test]
    fn windowed_fraction() {
        let x = sine(1000.0, 44_100, 0.5, 0.5, 1);
        let (mean, min) = windowed_tone_fraction(&x, 44_100.0, 1000.0, 2048);
        // Short windows hold a non-integer number of cycles: ≈ 0.999, not exactly 1.
        assert!(mean > 0.998 && min > 0.995, "{mean} {min}");
        let (mean, _) = windowed_tone_fraction(&x, 44_100.0, 1500.0, 2048);
        assert!(mean < 1e-4);
        let noise = white_noise(20_000, 0.5, 3);
        let (mean, min) = windowed_tone_fraction(&noise, 44_100.0, 1000.0, 2048);
        assert!(mean < 0.01 && min <= mean);
        assert_eq!(
            windowed_tone_fraction(&[0.0; 4096], 44_100.0, 1000.0, 2048),
            (0.0, 0.0)
        );
        assert_eq!(
            windowed_tone_fraction(&x[..100], 44_100.0, 1000.0, 2048),
            (0.0, 0.0)
        );
    }

    #[test]
    fn rms_values() {
        assert_eq!(rms(&[]), 0.0);
        assert!((rms(&[0.5, -0.5, 0.5, -0.5]) - 0.5).abs() < 1e-7);
    }

    #[test]
    fn sine_layout() {
        let x = sine(1000.0, 8000, 0.01, 0.5, 2);
        assert_eq!(x.len(), 160);
        for f in x.chunks_exact(2) {
            assert_eq!(f[0], f[1]);
        }
        assert_eq!(x[0], 0.0);
        // sin(2π·1000·2/8000) = sin(π/2) = 1
        assert!((x[4] - 0.5).abs() < 1e-6);
        assert!(sine(1000.0, 0, 1.0, 1.0, 1).is_empty());
        assert!(sine(1000.0, 8000, -1.0, 1.0, 1).is_empty());
    }

    #[test]
    fn noise_is_deterministic_and_bounded() {
        let a = white_noise(1000, 0.5, 7);
        let b = white_noise(1000, 0.5, 7);
        let c = white_noise(1000, 0.5, 8);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.iter().all(|v| v.abs() <= 0.5));
        assert!(rms(&a) > 0.2);
    }

    #[test]
    fn channel_extraction() {
        let x = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0];
        assert_eq!(channel(&x, 2, 0), vec![1.0, 3.0, 5.0]);
        assert_eq!(channel(&x, 2, 1), vec![2.0, 4.0, 6.0]);
        assert_eq!(channel(&x, 3, 2), vec![3.0, 6.0]);
    }

    #[test]
    fn max_step_per_channel() {
        // Channels are measured separately: L ramps slowly, R has one jump of 0.9.
        let x = [0.0, 0.0, 0.1, 0.0, 0.2, 0.9, 0.3, 0.9];
        assert!((max_abs_step(&x, 2) - 0.9).abs() < 1e-6);
        // Treated as mono, the largest jump is 0.2 → 0.9.
        assert!((max_abs_step(&x, 1) - 0.7).abs() < 1e-6);
        assert_eq!(max_abs_step(&[0.5], 1), 0.0);
        assert_eq!(max_abs_step(&[0.0, f32::NAN], 1), f32::INFINITY);
        let s = sine(1000.0, 44_100, 0.1, 1.0, 1);
        let natural = 2.0 * std::f32::consts::PI * 1000.0 / 44_100.0;
        assert!(max_abs_step(&s, 1) <= natural * 1.0001);
    }
}
