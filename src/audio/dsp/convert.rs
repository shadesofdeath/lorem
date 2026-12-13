//! Output sample formats (README §8.1 "Dither + format dönüşümü", bit-perfect path).
//!
//! Integer conversion scales by `2^(bits-1)`, rounds to nearest and clamps, so a 16- or
//! 24-bit source normalised with [`int_to_f32`] converts back to exactly the original
//! integers when no dither is applied. TPDF dither (±1 LSB, triangular) is applied only
//! when the caller passes a [`Dither`]; [`needs_dither`] encodes when that is wanted.
//! All output is little-endian. Nothing here allocates.

/// Device sample formats used by the WASAPI output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    /// 32-bit IEEE float, clamped to ±1.0.
    F32,
    /// 16-bit signed integer.
    I16,
    /// 24-bit signed integer in 3 bytes.
    I24Packed,
    /// 24-bit signed integer left-justified in a 32-bit container (WAVEFORMATEXTENSIBLE
    /// `wBitsPerSample = 32`, `wValidBitsPerSample = 24`): the low byte is zero.
    I24In32,
    /// 32-bit signed integer.
    I32,
}

impl SampleFormat {
    /// Container size of one sample in bytes.
    pub fn bytes_per_sample(&self) -> usize {
        match self {
            SampleFormat::I16 => 2,
            SampleFormat::I24Packed => 3,
            SampleFormat::F32 | SampleFormat::I24In32 | SampleFormat::I32 => 4,
        }
    }

    /// Number of significant bits (24 for both 24-bit layouts).
    pub fn valid_bits(&self) -> u32 {
        match self {
            SampleFormat::I16 => 16,
            SampleFormat::I24Packed | SampleFormat::I24In32 => 24,
            SampleFormat::F32 | SampleFormat::I32 => 32,
        }
    }

    /// True for [`SampleFormat::F32`].
    pub fn is_float(&self) -> bool {
        matches!(self, SampleFormat::F32)
    }
}

/// TPDF dither source: the sum of two independent uniform values of ±½ LSB from a
/// deterministic xorshift32 generator (same seed → same noise).
#[derive(Clone, Debug)]
pub struct Dither {
    state: u32,
}

impl Dither {
    /// A generator seeded with `seed` (0 is replaced by a fixed non-zero constant).
    pub fn new(seed: u32) -> Self {
        Self {
            state: if seed == 0 { 0x9E37_79B9 } else { seed },
        }
    }

    fn next_u32(&mut self) -> u32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.state = x;
        x
    }

    fn uniform(&mut self) -> f64 {
        (f64::from(self.next_u32()) + 0.5) / 4_294_967_296.0 - 0.5
    }

    /// One triangular-PDF dither value in LSB units, in (−1, 1).
    pub fn tpdf(&mut self) -> f64 {
        self.uniform() + self.uniform()
    }
}

/// Whether dither should be used when quantising to `fmt`. `source_bits` is the
/// decoded bit depth (0 = floating point or unknown, treated as 32); `processed` says
/// that DSP (volume, ReplayGain, EQ, speed, resampling, fades) changed the samples, which
/// makes them effectively float. Dither is used only for 16/24-bit outputs narrower than
/// the (effective) source, so an untouched 16-bit source on a 16- or 24-bit device and a
/// 24-bit source on a 24-bit device stay bit-perfect. F32 and I32 outputs never dither.
pub fn needs_dither(source_bits: u32, processed: bool, fmt: SampleFormat) -> bool {
    let out_bits = match fmt {
        SampleFormat::F32 | SampleFormat::I32 => return false,
        SampleFormat::I16 => 16,
        SampleFormat::I24Packed | SampleFormat::I24In32 => 24,
    };
    let effective = if processed || source_bits == 0 {
        32
    } else {
        source_bits
    };
    effective > out_bits
}

/// Converts `src` to `fmt` into `out`, returning the number of bytes written:
/// `min(src.len(), out.len() / fmt.bytes_per_sample())` samples. Values are clamped to
/// the format's range (NaN becomes 0). With `Some(dither)`, TPDF dither is added before
/// rounding for the 16- and 24-bit formats; F32 and I32 are never dithered.
pub fn convert(
    src: &[f32],
    fmt: SampleFormat,
    out: &mut [u8],
    dither: Option<&mut Dither>,
) -> usize {
    match dither {
        Some(d) => convert_with(src, fmt, out, || d.tpdf()),
        None => convert_with(src, fmt, out, || 0.0),
    }
}

fn convert_with<F: FnMut() -> f64>(
    src: &[f32],
    fmt: SampleFormat,
    out: &mut [u8],
    mut noise: F,
) -> usize {
    let bps = fmt.bytes_per_sample();
    let mut written = 0;
    for (&x, dst) in src.iter().zip(out.chunks_exact_mut(bps)) {
        match fmt {
            SampleFormat::F32 => {
                let v = if x.is_nan() { 0.0 } else { x.clamp(-1.0, 1.0) };
                put(dst, &v.to_le_bytes());
            }
            SampleFormat::I16 => {
                let v = quantize(x, 32_768.0, noise(), i16::MIN.into(), i16::MAX.into());
                put(dst, &v.to_le_bytes());
            }
            SampleFormat::I24Packed => {
                let v = quantize(x, 8_388_608.0, noise(), -8_388_608, 8_388_607);
                put(dst, &v.to_le_bytes());
            }
            SampleFormat::I24In32 => {
                let v = quantize(x, 8_388_608.0, noise(), -8_388_608, 8_388_607);
                put(dst, &(v << 8).to_le_bytes());
            }
            SampleFormat::I32 => {
                let v = quantize(x, 2_147_483_648.0, 0.0, i32::MIN.into(), i32::MAX.into());
                put(dst, &v.to_le_bytes());
            }
        }
        written += bps;
    }
    written
}

/// Scales, adds `dither` (in LSB units), rounds and clamps to `[min, max]`.
fn quantize(x: f32, scale: f64, dither: f64, min: i64, max: i64) -> i32 {
    if x.is_nan() {
        return 0;
    }
    let v = (f64::from(x) * scale + dither).round();
    v.clamp(min as f64, max as f64) as i32
}

/// Copies as many bytes as fit (the destination is always exactly one sample wide).
fn put(dst: &mut [u8], bytes: &[u8]) {
    for (d, s) in dst.iter_mut().zip(bytes) {
        *d = *s;
    }
}

/// Normalises a decoded integer sample of `bits` width (1..=32) to `f32`:
/// `value / 2^(bits-1)`. Exact for 16- and 24-bit samples, which is what makes the
/// bit-perfect round trip through [`convert`] possible.
pub fn int_to_f32(bits: u32, value: i32) -> f32 {
    let bits = bits.clamp(1, 32);
    let scale = (1u64 << (bits - 1)) as f64;
    (f64::from(value) / scale) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8], fmt: SampleFormat) -> Vec<i32> {
        bytes
            .chunks_exact(fmt.bytes_per_sample())
            .map(|b| match fmt {
                SampleFormat::I16 => i32::from(i16::from_le_bytes([b[0], b[1]])),
                // Sign-extend the 24-bit value through the top of an i32.
                SampleFormat::I24Packed => i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8,
                SampleFormat::I24In32 | SampleFormat::I32 => {
                    i32::from_le_bytes([b[0], b[1], b[2], b[3]])
                }
                SampleFormat::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]).to_bits() as i32,
            })
            .collect()
    }

    fn xorshift(state: &mut u32) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        *state
    }

    #[test]
    fn bytes_per_sample_and_bits() {
        assert_eq!(SampleFormat::F32.bytes_per_sample(), 4);
        assert_eq!(SampleFormat::I16.bytes_per_sample(), 2);
        assert_eq!(SampleFormat::I24Packed.bytes_per_sample(), 3);
        assert_eq!(SampleFormat::I24In32.bytes_per_sample(), 4);
        assert_eq!(SampleFormat::I32.bytes_per_sample(), 4);
        assert_eq!(SampleFormat::I24In32.valid_bits(), 24);
        assert!(SampleFormat::F32.is_float());
        assert!(!SampleFormat::I32.is_float());
    }

    #[test]
    fn bit_perfect_i16_exhaustive() {
        let src: Vec<f32> = (i16::MIN..=i16::MAX)
            .map(|v| int_to_f32(16, v.into()))
            .collect();
        let mut out = vec![0u8; src.len() * 2];
        assert_eq!(convert(&src, SampleFormat::I16, &mut out, None), out.len());
        let back = decode(&out, SampleFormat::I16);
        for (v, b) in (i16::MIN..=i16::MAX).zip(back) {
            assert_eq!(i32::from(v), b);
        }
    }

    #[test]
    fn bit_perfect_i24_random_and_edges() {
        let mut state = 0x1234_5678u32;
        let mut values: Vec<i32> = vec![-8_388_608, -8_388_607, -1, 0, 1, 8_388_606, 8_388_607];
        values.extend((0..200_000).map(|_| ((xorshift(&mut state) as i32) << 8) >> 8));
        let src: Vec<f32> = values.iter().map(|&v| int_to_f32(24, v)).collect();
        for fmt in [SampleFormat::I24Packed, SampleFormat::I24In32] {
            let mut out = vec![0u8; src.len() * fmt.bytes_per_sample()];
            assert_eq!(convert(&src, fmt, &mut out, None), out.len());
            let back = decode(&out, fmt);
            for (&v, &b) in values.iter().zip(&back) {
                let b = if fmt == SampleFormat::I24In32 {
                    assert_eq!(b & 0xFF, 0, "low byte of 24-in-32 must be zero");
                    b >> 8
                } else {
                    b
                };
                assert_eq!(v, b);
            }
        }
    }

    #[test]
    fn widening_is_exact() {
        // 16-bit source on 24/32-bit devices and 24-bit source on a 32-bit device.
        let mut state = 99u32;
        let v16: Vec<i32> = (0..10_000)
            .map(|_| i32::from(xorshift(&mut state) as u16 as i16))
            .collect();
        let src: Vec<f32> = v16.iter().map(|&v| int_to_f32(16, v)).collect();
        let mut out = vec![0u8; src.len() * 3];
        convert(&src, SampleFormat::I24Packed, &mut out, None);
        for (&v, b) in v16.iter().zip(decode(&out, SampleFormat::I24Packed)) {
            assert_eq!(v << 8, b);
        }
        let mut out = vec![0u8; src.len() * 4];
        convert(&src, SampleFormat::I32, &mut out, None);
        for (&v, b) in v16.iter().zip(decode(&out, SampleFormat::I32)) {
            assert_eq!(v << 16, b);
        }
        let v24: Vec<i32> = (0..10_000)
            .map(|_| ((xorshift(&mut state) as i32) << 8) >> 8)
            .collect();
        let src: Vec<f32> = v24.iter().map(|&v| int_to_f32(24, v)).collect();
        convert(&src, SampleFormat::I32, &mut out, None);
        for (&v, b) in v24.iter().zip(decode(&out, SampleFormat::I32)) {
            assert_eq!(v << 8, b);
        }
    }

    #[test]
    fn float_passthrough_and_clamping() {
        let src = [0.0f32, 0.25, -0.75, 1.0, -1.0, 1.5, -2.0, f32::NAN];
        let mut out = [0u8; 32];
        assert_eq!(convert(&src, SampleFormat::F32, &mut out, None), 32);
        let back: Vec<f32> = out
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        assert_eq!(back, vec![0.0, 0.25, -0.75, 1.0, -1.0, 1.0, -1.0, 0.0]);

        let mut out = [0u8; 16];
        convert(&src, SampleFormat::I16, &mut out, None);
        assert_eq!(
            decode(&out, SampleFormat::I16),
            vec![0, 8192, -24_576, 32_767, -32_768, 32_767, -32_768, 0]
        );
        let mut out = [0u8; 24];
        convert(&src, SampleFormat::I24Packed, &mut out, None);
        let d = decode(&out, SampleFormat::I24Packed);
        assert_eq!(d[3], 8_388_607);
        assert_eq!(d[4], -8_388_608);
        assert_eq!(d[6], -8_388_608);
        let mut out = [0u8; 32];
        convert(&src, SampleFormat::I32, &mut out, None);
        let d = decode(&out, SampleFormat::I32);
        assert_eq!(d[1], 1 << 29);
        assert_eq!(d[3], i32::MAX);
        assert_eq!(d[4], i32::MIN);
        assert_eq!(d[7], 0);
    }

    #[test]
    fn returns_bytes_written_for_short_output() {
        let src = [0.1f32; 10];
        let mut out = [0u8; 7]; // room for two 3-byte samples
        assert_eq!(convert(&src, SampleFormat::I24Packed, &mut out, None), 6);
        assert_eq!(out[6], 0);
        let mut out = [0u8; 64];
        assert_eq!(convert(&src[..3], SampleFormat::I16, &mut out, None), 6);
        assert_eq!(convert(&[], SampleFormat::I32, &mut out, None), 0);
    }

    #[test]
    fn int_to_f32_scaling() {
        assert_eq!(int_to_f32(16, -32_768), -1.0);
        assert_eq!(int_to_f32(16, 16_384), 0.5);
        assert_eq!(int_to_f32(24, 4_194_304), 0.5);
        assert_eq!(int_to_f32(32, i32::MIN), -1.0);
        assert_eq!(int_to_f32(8, 64), 0.5);
        assert_eq!(int_to_f32(0, 0), 0.0);
    }

    #[test]
    fn dither_is_tpdf_and_deterministic() {
        let mut d = Dither::new(1);
        let vals: Vec<f64> = (0..100_000).map(|_| d.tpdf()).collect();
        assert!(vals.iter().all(|v| v.abs() < 1.0));
        let mean = vals.iter().sum::<f64>() / vals.len() as f64;
        let var = vals.iter().map(|v| v * v).sum::<f64>() / vals.len() as f64;
        assert!(mean.abs() < 0.01, "mean {mean}");
        // Triangular on (-1, 1): variance 1/6.
        assert!((var - 1.0 / 6.0).abs() < 0.005, "variance {var}");
        let mut a = Dither::new(42);
        let mut b = Dither::new(42);
        let mut c = Dither::new(43);
        let sa: Vec<f64> = (0..16).map(|_| a.tpdf()).collect();
        let sb: Vec<f64> = (0..16).map(|_| b.tpdf()).collect();
        let sc: Vec<f64> = (0..16).map(|_| c.tpdf()).collect();
        assert_eq!(sa, sb);
        assert_ne!(sa, sc);
        let mut z = Dither::new(0);
        assert!(z.tpdf().is_finite());
    }

    #[test]
    fn dither_linearises_sub_lsb_signal() {
        // A constant 0.3 LSB is lost without dither but survives on average with it.
        let src = vec![0.3f32 / 32_768.0; 50_000];
        let mut out = vec![0u8; src.len() * 2];
        convert(&src, SampleFormat::I16, &mut out, None);
        assert!(decode(&out, SampleFormat::I16).iter().all(|&v| v == 0));
        let mut d = Dither::new(7);
        convert(&src, SampleFormat::I16, &mut out, Some(&mut d));
        let vals = decode(&out, SampleFormat::I16);
        assert!(vals.iter().all(|&v| (-1..=1).contains(&v)));
        let mean = vals.iter().map(|&v| f64::from(v)).sum::<f64>() / vals.len() as f64;
        assert!((mean - 0.3).abs() < 0.02, "mean {mean}");
        // Dither never touches F32 or I32.
        let x = [0.123f32];
        let mut plain = [0u8; 4];
        let mut dithered = [0u8; 4];
        for fmt in [SampleFormat::F32, SampleFormat::I32] {
            convert(&x, fmt, &mut plain, None);
            convert(&x, fmt, &mut dithered, Some(&mut d));
            assert_eq!(plain, dithered);
        }
    }

    #[test]
    fn dither_policy() {
        use SampleFormat::*;
        // Untouched sources on equal or wider devices: no dither (bit-perfect).
        assert!(!needs_dither(16, false, I16));
        assert!(!needs_dither(16, false, I24Packed));
        assert!(!needs_dither(24, false, I24In32));
        // Narrower device than the source.
        assert!(needs_dither(24, false, I16));
        assert!(needs_dither(32, false, I24Packed));
        // Float/unknown sources and processed audio count as 32-bit.
        assert!(needs_dither(0, false, I16));
        assert!(needs_dither(16, true, I16));
        assert!(needs_dither(24, true, I24Packed));
        // Never for float or 32-bit integer devices.
        assert!(!needs_dither(24, true, F32));
        assert!(!needs_dither(0, true, I32));
    }
}
