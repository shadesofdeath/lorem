//! Power-of-two FFTs for the convolver (Faz 33), written here rather than taken
//! from a crate: an iterative radix-2 complex transform on split (re, im) arrays,
//! and a real transform of twice its size built on it.
//!
//! * [`Fft::forward`] is the plain DFT `X[k] = Σ x[n]·e^(−2πikn/N)`;
//!   [`Fft::inverse`] is unscaled (`N ×` the inverse DFT).
//! * [`RealFft`] of size `N` takes `N` real samples and gives the `N/2 + 1`
//!   non-redundant bins of their DFT; its inverse returns `N ×` the samples. The
//!   convolver folds the `1/N` into its filter spectra.
//! * Twiddles are computed in `f64` and stored per stage, so every butterfly loop
//!   runs over contiguous slices (which the compiler vectorises). Nothing
//!   allocates after `new`.

use std::f64::consts::PI;

/// A complex FFT of one power-of-two size.
#[derive(Clone, Debug)]
pub struct Fft {
    n: usize,
    /// The factors of the stage with half-size `h` (1, 2, 4, …, n/2) at
    /// `h - 1 .. 2h - 1`: `e^(−iπj/h)` for `j < h`.
    tw_re: Vec<f32>,
    tw_im: Vec<f32>,
    /// Bit-reversed index of every position.
    rev: Vec<u32>,
}

impl Fft {
    /// A transform of `n` points; `n` is rounded up to a power of two (at least 1).
    pub fn new(n: usize) -> Fft {
        let n = n.max(1).next_power_of_two();
        let mut tw_re = Vec::with_capacity(n);
        let mut tw_im = Vec::with_capacity(n);
        let mut h = 1;
        while h < n {
            for j in 0..h {
                let a = PI * j as f64 / h as f64;
                tw_re.push(a.cos() as f32);
                tw_im.push(-a.sin() as f32);
            }
            h *= 2;
        }
        let bits = n.trailing_zeros();
        let rev = (0..n as u32)
            .map(|i| {
                if bits == 0 {
                    0
                } else {
                    i.reverse_bits() >> (32 - bits)
                }
            })
            .collect();
        Fft {
            n,
            tw_re,
            tw_im,
            rev,
        }
    }

    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// In-place forward transform of `re`/`im` (each at least [`Fft::len`] long;
    /// only the first `len` values are used).
    pub fn forward(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n;
        if re.len() < n || im.len() < n {
            return;
        }
        let (re, im) = (&mut re[..n], &mut im[..n]);
        for (i, &j) in self.rev.iter().enumerate() {
            let j = j as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        // h = 1: the factor is 1.
        if n >= 2 {
            for (r, i) in re.chunks_exact_mut(2).zip(im.chunks_exact_mut(2)) {
                let (ar, br) = (r[0], r[1]);
                let (ai, bi) = (i[0], i[1]);
                r[0] = ar + br;
                r[1] = ar - br;
                i[0] = ai + bi;
                i[1] = ai - bi;
            }
        }
        let mut h = 2;
        while h < n {
            let wr = &self.tw_re[h - 1..2 * h - 1];
            let wi = &self.tw_im[h - 1..2 * h - 1];
            for (gr, gi) in re.chunks_exact_mut(2 * h).zip(im.chunks_exact_mut(2 * h)) {
                let (ar, br) = gr.split_at_mut(h);
                let (ai, bi) = gi.split_at_mut(h);
                for ((((ar, ai), br), bi), (wr, wi)) in ar
                    .iter_mut()
                    .zip(ai.iter_mut())
                    .zip(br.iter_mut())
                    .zip(bi.iter_mut())
                    .zip(wr.iter().zip(wi.iter()))
                {
                    let tr = *br * wr - *bi * wi;
                    let ti = *br * wi + *bi * wr;
                    *br = *ar - tr;
                    *bi = *ai - ti;
                    *ar += tr;
                    *ai += ti;
                }
            }
            h *= 2;
        }
    }

    /// In-place unscaled inverse transform (`n ×` the inverse DFT).
    pub fn inverse(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.n.min(im.len());
        for v in im[..n].iter_mut() {
            *v = -*v;
        }
        self.forward(re, im);
        for v in im[..n].iter_mut() {
            *v = -*v;
        }
    }
}

/// A real-input FFT of one power-of-two size `n` (at least 4), through a complex
/// transform of `n / 2` points.
#[derive(Clone, Debug)]
pub struct RealFft {
    n: usize,
    half: Fft,
    /// `e^(−2πik/n)` for `k < n/2`.
    w_re: Vec<f32>,
    w_im: Vec<f32>,
}

/// Work space for [`RealFft`]: two arrays of `n / 2` values.
#[derive(Clone, Debug, Default)]
pub struct Scratch {
    re: Vec<f32>,
    im: Vec<f32>,
}

impl Scratch {
    /// Space for transforms of up to `n` points.
    pub fn new(n: usize) -> Scratch {
        let m = (n / 2).max(2);
        Scratch {
            re: vec![0.0; m],
            im: vec![0.0; m],
        }
    }
}

impl RealFft {
    /// A transform of `n` real points; `n` is rounded up to a power of two, at
    /// least 4.
    pub fn new(n: usize) -> RealFft {
        let n = n.max(4).next_power_of_two();
        let m = n / 2;
        let (w_re, w_im) = (0..m)
            .map(|k| {
                let a = 2.0 * PI * k as f64 / n as f64;
                (a.cos() as f32, -a.sin() as f32)
            })
            .unzip();
        RealFft {
            n,
            half: Fft::new(m),
            w_re,
            w_im,
        }
    }

    /// Real points.
    pub fn len(&self) -> usize {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// Bins of the spectrum (`n / 2 + 1`).
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }

    /// The DFT bins `0 ..= n/2` of the `n` real values of `input` into
    /// `out_re`/`out_im` (each at least [`RealFft::bins`] long).
    pub fn forward(&self, input: &[f32], out_re: &mut [f32], out_im: &mut [f32], s: &mut Scratch) {
        let m = self.n / 2;
        if input.len() < self.n || out_re.len() <= m || out_im.len() <= m || s.re.len() < m {
            return;
        }
        let (zr, zi) = (&mut s.re[..m], &mut s.im[..m]);
        for ((r, i), pair) in zr.iter_mut().zip(zi.iter_mut()).zip(input.chunks_exact(2)) {
            *r = pair[0];
            *i = pair[1];
        }
        self.half.forward(zr, zi);
        // X[k] = ½[(Z[k] + Z*[m−k]) − i·W^k·(Z[k] − Z*[m−k])].
        let (z0r, z0i) = (zr[0], zi[0]);
        out_re[0] = z0r + z0i;
        out_im[0] = 0.0;
        out_re[m] = z0r - z0i;
        out_im[m] = 0.0;
        for k in 1..m {
            let (ar, ai) = (zr[k], zi[k]);
            let (br, bi) = (zr[m - k], -zi[m - k]);
            let (sr, si) = (ar + br, ai + bi);
            let (dr, di) = (ar - br, ai - bi);
            let (wr, wi) = (self.w_re[k], self.w_im[k]);
            out_re[k] = 0.5 * (sr + wr * di + wi * dr);
            out_im[k] = 0.5 * (si - (wr * dr - wi * di));
        }
    }

    /// `n ×` the real signal whose DFT bins `0 ..= n/2` are `in_re`/`in_im`, into
    /// `out` (at least `n` long).
    pub fn inverse(&self, in_re: &[f32], in_im: &[f32], out: &mut [f32], s: &mut Scratch) {
        let m = self.n / 2;
        if out.len() < self.n || in_re.len() <= m || in_im.len() <= m || s.re.len() < m {
            return;
        }
        let (zr, zi) = (&mut s.re[..m], &mut s.im[..m]);
        // 2·Z[k] = (X[k] + X*[m−k]) + i·(X[k] − X*[m−k])·conj(W^k).
        for k in 0..m {
            let (ar, ai) = (in_re[k], in_im[k]);
            let (br, bi) = (in_re[m - k], -in_im[m - k]);
            let (sr, si) = (ar + br, ai + bi);
            let (dr, di) = (ar - br, ai - bi);
            let (wr, wi) = (self.w_re[k], self.w_im[k]);
            zr[k] = sr - (di * wr - dr * wi);
            zi[k] = si + (dr * wr + di * wi);
        }
        self.half.inverse(zr, zi);
        for ((pair, r), i) in out.chunks_exact_mut(2).zip(zr.iter()).zip(zi.iter()) {
            pair[0] = *r;
            pair[1] = *i;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::white_noise;

    /// The DFT by its definition, in `f64`.
    fn naive(re: &[f32], im: &[f32]) -> (Vec<f64>, Vec<f64>) {
        let n = re.len();
        let mut out_re = vec![0.0; n];
        let mut out_im = vec![0.0; n];
        for k in 0..n {
            for t in 0..n {
                let a = -2.0 * PI * (k * t % n) as f64 / n as f64;
                let (c, s) = (a.cos(), a.sin());
                let (x, y) = (f64::from(re[t]), f64::from(im[t]));
                out_re[k] += x * c - y * s;
                out_im[k] += x * s + y * c;
            }
        }
        (out_re, out_im)
    }

    fn max_err(a: &[f32], b: &[f64]) -> f64 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (f64::from(*x) - y).abs())
            .fold(0.0, f64::max)
    }

    #[test]
    fn complex_transform_matches_the_definition() {
        for n in [1usize, 2, 4, 8, 16, 64, 256, 1024] {
            let mut re = white_noise(n, 1.0, n as u32 + 1);
            let mut im = white_noise(n, 1.0, n as u32 + 7);
            let (want_re, want_im) = naive(&re, &im);
            let fft = Fft::new(n);
            assert_eq!(fft.len(), n);
            fft.forward(&mut re, &mut im);
            // Errors grow with log2 n; the values grow with √n.
            let tol = 1e-5 * (n as f64).sqrt() * (n as f64).log2().max(1.0);
            assert!(max_err(&re, &want_re) < tol, "n {n} re");
            assert!(max_err(&im, &want_im) < tol, "n {n} im");
        }
    }

    #[test]
    fn inverse_is_unscaled_and_round_trips() {
        let n = 512;
        let src_re = white_noise(n, 1.0, 3);
        let src_im = white_noise(n, 1.0, 4);
        let (mut re, mut im) = (src_re.clone(), src_im.clone());
        let fft = Fft::new(n);
        fft.forward(&mut re, &mut im);
        fft.inverse(&mut re, &mut im);
        for i in 0..n {
            assert!((re[i] / n as f32 - src_re[i]).abs() < 1e-5);
            assert!((im[i] / n as f32 - src_im[i]).abs() < 1e-5);
        }
        // Sizes round up to a power of two.
        assert_eq!(Fft::new(600).len(), 1024);
        assert_eq!(RealFft::new(3).len(), 4);
    }

    #[test]
    fn real_transform_matches_the_definition() {
        for n in [4usize, 8, 32, 128, 1024, 4096] {
            let x = white_noise(n, 1.0, n as u32);
            let zeros = vec![0.0f32; n];
            let (want_re, want_im) = naive(&x, &zeros);
            let fft = RealFft::new(n);
            assert_eq!(fft.bins(), n / 2 + 1);
            let mut s = Scratch::new(n);
            let mut re = vec![0.0; fft.bins()];
            let mut im = vec![0.0; fft.bins()];
            fft.forward(&x, &mut re, &mut im, &mut s);
            let tol = 1e-5 * (n as f64).sqrt() * (n as f64).log2();
            assert!(max_err(&re, &want_re[..=n / 2]) < tol, "n {n} re");
            assert!(max_err(&im, &want_im[..=n / 2]) < tol, "n {n} im");
            let mut back = vec![0.0; n];
            fft.inverse(&re, &im, &mut back, &mut s);
            for (b, v) in back.iter().zip(&x) {
                assert!((b / n as f32 - v).abs() < 1e-5, "n {n} round trip");
            }
        }
    }

    #[test]
    fn short_buffers_are_left_alone() {
        let fft = RealFft::new(16);
        let mut s = Scratch::new(16);
        let mut re = vec![7.0; 9];
        let mut im = vec![7.0; 9];
        fft.forward(&[1.0; 8], &mut re, &mut im, &mut s);
        assert!(re.iter().all(|&v| v == 7.0));
        let mut out = vec![7.0; 8];
        fft.inverse(&re, &im, &mut out, &mut s);
        assert!(out.iter().all(|&v| v == 7.0));
    }
}
