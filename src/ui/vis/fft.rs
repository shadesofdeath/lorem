//! Radix-2 FFT and a Hann-windowed magnitude spectrum for the visualization
//! panels (Faz 32). Written here: no new crates.

use std::f64::consts::PI;

/// An FFT of one power-of-two size with its tables, the Hann window and its
/// work buffers (made once, reused every tick).
pub struct Fft {
    n: usize,
    /// Twiddles `e^(−2πik/n)` for k < n/2.
    cos: Vec<f32>,
    sin: Vec<f32>,
    /// Bit-reversed index of every position.
    rev: Vec<u32>,
    /// Periodic Hann window.
    window: Vec<f32>,
    /// Σ window: a full-scale sine gives a peak of `sum / 2`.
    window_sum: f32,
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Fft {
    /// An FFT of `n` points (a power of two, at least 2).
    pub fn new(n: usize) -> Fft {
        let n = n.max(2).next_power_of_two();
        let bits = n.trailing_zeros();
        let rev = (0..n as u32)
            .map(|i| i.reverse_bits() >> (32 - bits))
            .collect();
        let (cos, sin) = (0..n / 2)
            .map(|k| {
                let a = -2.0 * PI * k as f64 / n as f64;
                (a.cos() as f32, a.sin() as f32)
            })
            .unzip();
        let window: Vec<f32> = (0..n)
            .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()) as f32)
            .collect();
        let window_sum = window.iter().map(|w| f64::from(*w)).sum::<f64>() as f32;
        Fft {
            n,
            cos,
            sin,
            rev,
            window,
            window_sum,
            re: vec![0.0; n],
            im: vec![0.0; n],
        }
    }

    pub fn n(&self) -> usize {
        self.n
    }

    /// In-place forward transform of `re` + i·`im` (both `n` long).
    pub fn transform(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        debug_assert!(re.len() == n && im.len() == n);
        for i in 0..n {
            let j = self.rev[i] as usize;
            if j > i {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        let mut len = 2;
        while len <= n {
            let half = len / 2;
            let step = n / len;
            for start in (0..n).step_by(len) {
                for k in 0..half {
                    let (wr, wi) = (self.cos[k * step], self.sin[k * step]);
                    let a = start + k;
                    let b = a + half;
                    let tr = re[b] * wr - im[b] * wi;
                    let ti = re[b] * wi + im[b] * wr;
                    re[b] = re[a] - tr;
                    im[b] = im[a] - ti;
                    re[a] += tr;
                    im[a] += ti;
                }
            }
            len *= 2;
        }
    }

    /// Amplitude spectrum of the last `n` samples of `input` (zeros before a
    /// shorter input), Hann-windowed: `out[k]` for bins 0..=n/2, scaled so that a
    /// full-scale sine centred on a bin reads 1.0 there.
    pub fn amplitudes(&mut self, input: &[f32], out: &mut [f32]) {
        let n = self.n;
        let take = input.len().min(n);
        let lead = n - take;
        let src = &input[input.len() - take..];
        self.re[..lead].fill(0.0);
        for (i, s) in src.iter().enumerate() {
            self.re[lead + i] = s * self.window[lead + i];
        }
        self.im.fill(0.0);
        let (mut re, mut im) = (std::mem::take(&mut self.re), std::mem::take(&mut self.im));
        self.transform(&mut re, &mut im);
        let scale = 2.0 / self.window_sum;
        for (k, o) in out.iter_mut().enumerate().take(n / 2 + 1) {
            *o = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale;
        }
        self.re = re;
        self.im = im;
    }
}

/// Amplitude (1.0 = full scale) to dBFS; silence is `f32::NEG_INFINITY`.
pub fn db(amplitude: f32) -> f32 {
    if amplitude > 0.0 {
        20.0 * amplitude.log10()
    } else {
        f32::NEG_INFINITY
    }
}

/// Points of the FFT for `rate`: about 85 ms of audio (4096 at 44.1 / 48 kHz,
/// 8192 at 88.2 / 96 kHz, 16384 at 176.4 / 192 kHz), at most 16384.
pub fn size_for(rate: u32) -> usize {
    let want = (f64::from(rate.max(8000)) * 0.085) as usize;
    want.next_power_of_two().clamp(1024, MAX_N)
}

/// The largest transform [`size_for`] picks.
pub const MAX_N: usize = 16_384;

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, cycles: f64, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * PI * cycles * i as f64 / n as f64).sin() as f32)
            .collect()
    }

    #[test]
    fn known_transforms() {
        let f = Fft::new(8);
        // An impulse: every bin is 1.
        let (mut re, mut im) = (vec![0.0f32; 8], vec![0.0f32; 8]);
        re[0] = 1.0;
        f.transform(&mut re, &mut im);
        assert!(re.iter().all(|v| (v - 1.0).abs() < 1e-6));
        assert!(im.iter().all(|v| v.abs() < 1e-6));
        // A constant: everything in bin 0.
        let (mut re, mut im) = (vec![0.5f32; 8], vec![0.0f32; 8]);
        f.transform(&mut re, &mut im);
        assert!((re[0] - 4.0).abs() < 1e-6);
        assert!(re[1..].iter().chain(&im).all(|v| v.abs() < 1e-6));
        // cos(2π·2i/8): bins 2 and 6 hold n/2 each.
        let (mut re, mut im): (Vec<f32>, Vec<f32>) = (
            (0..8)
                .map(|i| (2.0 * PI * 2.0 * i as f64 / 8.0).cos() as f32)
                .collect(),
            vec![0.0; 8],
        );
        f.transform(&mut re, &mut im);
        for k in 0..8 {
            let want = if k == 2 || k == 6 { 4.0 } else { 0.0 };
            assert!((re[k] - want).abs() < 1e-5 && im[k].abs() < 1e-5, "bin {k}");
        }
    }

    #[test]
    fn parseval_holds() {
        let n = 1024;
        let f = Fft::new(n);
        let mut seed = 0x1234_5678u32;
        let mut re: Vec<f32> = (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed as f32 / u32::MAX as f32) * 2.0 - 1.0
            })
            .collect();
        let mut im = vec![0.0f32; n];
        let time: f64 = re.iter().map(|x| f64::from(*x) * f64::from(*x)).sum();
        f.transform(&mut re, &mut im);
        let freq: f64 = re
            .iter()
            .zip(&im)
            .map(|(r, i)| f64::from(*r) * f64::from(*r) + f64::from(*i) * f64::from(*i))
            .sum::<f64>()
            / n as f64;
        assert!((time - freq).abs() / time < 1e-4, "{time} vs {freq}");
    }

    #[test]
    fn a_sine_lands_in_its_bin_at_its_level() {
        let n = 4096;
        let mut f = Fft::new(n);
        let mut out = vec![0.0f32; n / 2 + 1];
        // 1 kHz at 48 kHz with n = 4096: 85.33 bins; use an exact bin (100).
        f.amplitudes(&sine(n, 100.0, 1.0), &mut out);
        let peak = (0..out.len())
            .max_by(|a, b| out[*a].total_cmp(&out[*b]))
            .unwrap_or(0);
        assert_eq!(peak, 100);
        assert!(db(out[100]).abs() < 0.05, "{} dB", db(out[100]));
        // Half amplitude: −6.02 dB.
        f.amplitudes(&sine(n, 100.0, 0.5), &mut out);
        assert!((db(out[100]) + 6.02).abs() < 0.05, "{} dB", db(out[100]));
        // Hann leakage stays near the peak: far bins are below −100 dB.
        assert!(db(out[200]) < -100.0, "{}", db(out[200]));
        // A sine between bins still peaks at the nearest one, within the window's
        // scalloping loss (1.42 dB for Hann).
        f.amplitudes(&sine(n, 250.5, 1.0), &mut out);
        let peak = (0..out.len())
            .max_by(|a, b| out[*a].total_cmp(&out[*b]))
            .unwrap_or(0);
        assert!(peak == 250 || peak == 251, "{peak}");
        assert!(db(out[peak]) > -1.5, "{}", db(out[peak]));
    }

    #[test]
    fn short_inputs_and_sizes() {
        let mut f = Fft::new(1000);
        assert_eq!(f.n(), 1024);
        let mut out = vec![1.0f32; 513];
        f.amplitudes(&[], &mut out);
        assert!(out.iter().all(|v| *v == 0.0));
        assert_eq!(db(0.0), f32::NEG_INFINITY);
        assert!((db(0.1) + 20.0).abs() < 1e-4);
        assert_eq!(size_for(44_100), 4096);
        assert_eq!(size_for(48_000), 4096);
        assert_eq!(size_for(96_000), 8192);
        assert_eq!(size_for(192_000), 16_384);
        assert_eq!(size_for(384_000), 16_384);
    }
}
