//! Fast Fourier transform for the spectrum check ([`super::lossless`]): an iterative
//! radix-2 complex FFT with precomputed twiddles and bit-reversal table, a real-input
//! wrapper (one complex transform of half the length plus a split step), the periodic
//! Hann window and power spectra.
//!
//! Single precision with twiddles computed in `f64`: the round-off of an 8192-point
//! transform stays near −130 dB relative to its largest bin, far below anything the
//! checks compare.

use std::f64::consts::PI;
use std::ops::{Add, Mul, Sub};

/// A complex number.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Complex {
    pub re: f32,
    pub im: f32,
}

impl Complex {
    pub const ZERO: Complex = Complex { re: 0.0, im: 0.0 };

    pub const fn new(re: f32, im: f32) -> Complex {
        Complex { re, im }
    }

    /// `e^(iθ)`, computed in double precision.
    pub fn from_angle(theta: f64) -> Complex {
        Complex::new(theta.cos() as f32, theta.sin() as f32)
    }

    pub fn conj(self) -> Complex {
        Complex::new(self.re, -self.im)
    }

    /// Squared magnitude `re² + im²`.
    pub fn norm_sqr(self) -> f32 {
        self.re * self.re + self.im * self.im
    }

    pub fn scale(self, k: f32) -> Complex {
        Complex::new(self.re * k, self.im * k)
    }
}

impl Add for Complex {
    type Output = Complex;

    fn add(self, o: Complex) -> Complex {
        Complex::new(self.re + o.re, self.im + o.im)
    }
}

impl Sub for Complex {
    type Output = Complex;

    fn sub(self, o: Complex) -> Complex {
        Complex::new(self.re - o.re, self.im - o.im)
    }
}

impl Mul for Complex {
    type Output = Complex;

    fn mul(self, o: Complex) -> Complex {
        Complex::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

/// Radix-2 complex FFT of one power-of-two size.
#[derive(Clone, Debug)]
pub struct Fft {
    n: usize,
    /// Bit-reversed index of every position.
    rev: Vec<u32>,
    /// Twiddles of every butterfly stage, one stage after the other: the stage that
    /// combines halves of `h` points holds `e^(−iπk/h)` for `k < h` (`n − 1` in all).
    twiddles: Vec<Complex>,
}

impl Fft {
    /// A transform of `n` points; `None` unless `n` is a power of two (1 to 2^30).
    pub fn new(n: usize) -> Option<Fft> {
        if !n.is_power_of_two() || n > 1 << 30 {
            return None;
        }
        Some(Fft::with_log2(n.trailing_zeros()))
    }

    /// A transform of `2^log2` points (`log2` is clamped to 0–30).
    pub fn with_log2(log2: u32) -> Fft {
        let bits = log2.min(30);
        let n = 1usize << bits;
        let rev = (0..n as u32)
            .map(|i| {
                if bits == 0 {
                    0
                } else {
                    i.reverse_bits() >> (32 - bits)
                }
            })
            .collect();
        let mut twiddles = Vec::with_capacity(n.saturating_sub(1));
        let mut half = 1;
        while half < n {
            twiddles.extend((0..half).map(|k| Complex::from_angle(-PI * k as f64 / half as f64)));
            half *= 2;
        }
        Fft { n, rev, twiddles }
    }

    /// Number of points.
    pub fn size(&self) -> usize {
        self.n
    }

    /// In-place forward transform `X[k] = Σ x[j]·e^(−2πijk/n)`, unscaled. Returns `false`
    /// and leaves `data` untouched when its length is not the transform size.
    #[must_use]
    pub fn forward(&self, data: &mut [Complex]) -> bool {
        if data.len() != self.n {
            return false;
        }
        for (i, &r) in self.rev.iter().enumerate() {
            let r = r as usize;
            if i < r {
                data.swap(i, r);
            }
        }
        let mut half = 1;
        let mut offset = 0;
        while half < self.n {
            let Some(tw) = self.twiddles.get(offset..offset + half) else {
                return false;
            };
            for block in data.chunks_exact_mut(2 * half) {
                let (lo, hi) = block.split_at_mut(half);
                for ((a, b), &w) in lo.iter_mut().zip(hi.iter_mut()).zip(tw) {
                    let t = *b * w;
                    *b = *a - t;
                    *a = *a + t;
                }
            }
            offset += half;
            half *= 2;
        }
        true
    }

    /// In-place inverse transform scaled by `1/n`, so that it undoes [`Fft::forward`].
    /// Returns `false` like [`Fft::forward`].
    #[must_use]
    pub fn inverse(&self, data: &mut [Complex]) -> bool {
        if data.len() != self.n {
            return false;
        }
        // ifft(x) = conj(fft(conj(x))) / n
        for c in data.iter_mut() {
            *c = c.conj();
        }
        if !self.forward(data) {
            return false;
        }
        let k = 1.0 / self.n as f32;
        for c in data.iter_mut() {
            *c = c.conj().scale(k);
        }
        true
    }
}

/// FFT of real input of one power-of-two size `n ≥ 2`: the even samples become the real
/// parts and the odd samples the imaginary parts of an `n/2`-point complex transform, and
/// a split step separates the two spectra again. Yields bins 0 (DC) to `n/2` (Nyquist).
#[derive(Clone, Debug)]
pub struct RealFft {
    n: usize,
    half: Fft,
    /// `e^(−2πik/n)` for `k < n/2`.
    split: Vec<Complex>,
    scratch: Vec<Complex>,
}

impl RealFft {
    /// A transform of `n` real points; `None` unless `n` is a power of two (2 to 2^31).
    pub fn new(n: usize) -> Option<RealFft> {
        if n < 2 || !n.is_power_of_two() || n > 1 << 31 {
            return None;
        }
        Some(RealFft::with_log2(n.trailing_zeros()))
    }

    /// A transform of `2^log2` real points (`log2` is clamped to 1–31).
    pub fn with_log2(log2: u32) -> RealFft {
        let bits = log2.clamp(1, 31);
        let n = 1usize << bits;
        let split = (0..n / 2)
            .map(|k| Complex::from_angle(-2.0 * PI * k as f64 / n as f64))
            .collect();
        RealFft {
            n,
            half: Fft::with_log2(bits - 1),
            split,
            scratch: vec![Complex::ZERO; n / 2],
        }
    }

    /// Number of input samples.
    pub fn size(&self) -> usize {
        self.n
    }

    /// Number of output bins: `n/2 + 1`.
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }

    /// Spectrum of `input` (`n` samples) into `out` (`n/2 + 1` bins), unscaled like
    /// [`Fft::forward`]. Returns `false` and leaves `out` untouched on other lengths.
    #[must_use]
    pub fn forward(&mut self, input: &[f32], out: &mut [Complex]) -> bool {
        let m = self.n / 2;
        if input.len() != self.n || out.len() != m + 1 {
            return false;
        }
        for (z, pair) in self.scratch.iter_mut().zip(input.chunks_exact(2)) {
            *z = Complex::new(pair[0], pair[1]);
        }
        if !self.half.forward(&mut self.scratch) {
            return false;
        }
        let z = &self.scratch;
        // With Z the transform of z[j] = x[2j] + i·x[2j+1] (indices mod m):
        // E[k] = (Z[k] + conj Z[m−k]) / 2 is the spectrum of the even samples,
        // O[k] = (Z[k] − conj Z[m−k]) / 2i that of the odd ones, X[k] = E[k] + W^k·O[k].
        let z0 = z[0];
        out[0] = Complex::new(z0.re + z0.im, 0.0);
        out[m] = Complex::new(z0.re - z0.im, 0.0);
        for k in 1..m {
            let a = z[k];
            let b = z[m - k].conj();
            let even = (a + b).scale(0.5);
            let d = a - b;
            let odd = Complex::new(0.5 * d.im, -0.5 * d.re);
            out[k] = even + self.split[k] * odd;
        }
        true
    }
}

/// Periodic Hann window of `n` points, `0.5 − 0.5·cos(2πj/n)`: the form for spectral
/// analysis (copies shifted by `n/2` add up to exactly one).
pub fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|j| (0.5 - 0.5 * (2.0 * PI * j as f64 / n as f64).cos()) as f32)
        .collect()
}

/// Writes `|X[k]|²` of every bin into `out` (as many bins as both slices hold).
pub fn power_spectrum(spectrum: &[Complex], out: &mut [f32]) {
    for (o, c) in out.iter_mut().zip(spectrum) {
        *o = c.norm_sqr();
    }
}
