//! Float → integer conversion for integer output formats, with optional TPDF dither.
//!
//! Without dither the conversion is exact for input that came from an integer source
//! of the same depth: a decoder maps a 16-bit value `v` to `v / 32768.0`, which this
//! maps back to `v` (likewise 24-bit, whose values fit the 24-bit `f32` mantissa).
//! Dither (triangular, ±1 LSB) is for reducing depth or encoding float/lossy sources.

/// Converts samples to signed integers of `bits` (8–32) bits.
#[derive(Clone, Debug)]
pub struct Quantizer {
    bits: u16,
    scale: f64,
    min: f64,
    max: f64,
    /// xorshift32 state of the dither generator; `None` = no dither.
    dither: Option<u32>,
}

impl Quantizer {
    /// `bits` is clamped to 8–32. The dither sequence is deterministic (fixed seed),
    /// so the same input always gives the same file.
    pub fn new(bits: u16, dither: bool) -> Quantizer {
        let bits = bits.clamp(8, 32);
        let full = f64::from(1u32 << (bits - 1).min(31)) * if bits == 32 { 2.0 } else { 1.0 };
        let scale = full / 2.0_f64.powi(i32::from(bits == 32));
        Quantizer {
            bits,
            scale,
            min: -scale,
            max: scale - 1.0,
            dither: dither.then_some(0x9E37_79B9),
        }
    }

    pub fn bits(&self) -> u16 {
        self.bits
    }

    /// One sample: `round(x · 2^(bits−1))`, plus dither when enabled, clamped to the
    /// integer range. NaN becomes 0.
    pub fn quantize(&mut self, x: f32) -> i32 {
        if x.is_nan() {
            return 0;
        }
        let mut v = f64::from(x) * self.scale;
        if let Some(state) = self.dither.as_mut() {
            v += next_uniform(state) + next_uniform(state);
        }
        v.round().clamp(self.min, self.max) as i32
    }

    /// Appends the quantized `input` to `out`.
    pub fn quantize_into(&mut self, input: &[f32], out: &mut Vec<i32>) {
        out.reserve(input.len());
        for &x in input {
            out.push(self.quantize(x));
        }
    }
}

/// Uniform value in [-0.5, 0.5) from a xorshift32 generator.
fn next_uniform(state: &mut u32) -> f64 {
    let mut s = *state;
    s ^= s << 13;
    s ^= s >> 17;
    s ^= s << 5;
    *state = s;
    f64::from(s) / 4_294_967_296.0 - 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_sources_round_trip_exactly() {
        let mut q16 = Quantizer::new(16, false);
        for v in [-32768, -32767, -1, 0, 1, 12345, 32767] {
            assert_eq!(q16.quantize(v as f32 / 32768.0), v, "16-bit {v}");
        }
        let mut q24 = Quantizer::new(24, false);
        for v in [-8_388_608, -8_388_607, -1, 0, 1, 1_234_567, 8_388_607] {
            assert_eq!(q24.quantize(v as f32 / 8_388_608.0), v, "24-bit {v}");
        }
    }

    #[test]
    fn clamps_and_handles_nan() {
        let mut q = Quantizer::new(16, false);
        assert_eq!(q.quantize(1.0), 32767);
        assert_eq!(q.quantize(2.5), 32767);
        assert_eq!(q.quantize(-1.0), -32768);
        assert_eq!(q.quantize(-3.0), -32768);
        assert_eq!(q.quantize(f32::NAN), 0);
        let mut q32 = Quantizer::new(32, false);
        assert_eq!(q32.quantize(1.0), i32::MAX);
        assert_eq!(q32.quantize(-1.0), i32::MIN);
        assert_eq!(q32.quantize(0.5), 1 << 30);
        let mut q8 = Quantizer::new(4, false);
        assert_eq!(q8.bits(), 8);
        assert_eq!(q8.quantize(1.0), 127);
    }

    #[test]
    fn dither_is_deterministic_small_and_unbiased() {
        let mut a = Quantizer::new(16, true);
        let mut b = Quantizer::new(16, true);
        let input: Vec<f32> = (0..20_000)
            .map(|i| (i as f32 * 0.001).sin() * 0.25)
            .collect();
        let (mut ra, mut rb) = (Vec::new(), Vec::new());
        a.quantize_into(&input, &mut ra);
        b.quantize_into(&input, &mut rb);
        assert_eq!(ra, rb);
        let mut plain = Quantizer::new(16, false);
        let mut sum = 0i64;
        for (x, d) in input.iter().zip(&ra) {
            let diff = i64::from(*d) - i64::from(plain.quantize(*x));
            assert!(diff.abs() <= 1, "dither moved a sample by {diff}");
            sum += diff;
        }
        assert!(sum.abs() < 400, "dither bias {sum}");
        assert!(ra.iter().zip(&input).any(|(d, x)| *d != plain.quantize(*x)));
    }
}
