//! 10-band graphic equalizer (README §8.1 "Ekolayzer", §7.7 Equalizer window).
//!
//! Each band is an RBJ peaking biquad (Q = 1.41) run in Direct Form I with `f64`
//! state; gains and the preamp are limited to ±12 dB and bands at or above 0.45·fs are
//! skipped. Design choices:
//!
//! * Bit-identical bypass: when the preamp and every usable band are 0 dB the buffer
//!   is not touched at all (README §20.1 "düz preset = bit-identical").
//! * Click-free changes: coefficients are recomputed immediately but the state (the
//!   real input/output history in Direct Form I) is kept, so the filter glides to its
//!   new response. A band switched back to 0 dB keeps running with identity
//!   coefficients until its history has converged ("draining"), then drops out; an
//!   idle band's history tracks the signal so it can start without a transient. The
//!   preamp moves over a 10 ms linear ramp.
//! * Denormals: state below 1e-200 is flushed to zero after every block, and
//!   non-finite state (NaN input) resets the filters instead of poisoning them.
//!
//! `process` never allocates; buffers must hold whole frames (a trailing partial frame
//! is left untouched).

/// Centre frequencies of the ten bands (Hz).
pub const BANDS_HZ: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// Number of bands.
pub const BAND_COUNT: usize = 10;
/// Quality factor of every band.
pub const BAND_Q: f64 = 1.41;
/// Gain limit for bands and preamp (dB).
pub const MAX_GAIN_DB: f32 = 12.0;
/// Bands at or above this fraction of the sample rate are skipped.
pub const MAX_BAND_FRACTION: f32 = 0.45;

const PREAMP_RAMP_SECS: f64 = 0.010;
const DENORMAL_FLOOR: f64 = 1e-200;
const DRAIN_EPSILON: f64 = 1e-10;

/// A named set of gains (built-in or a user preset from `%APPDATA%\Lorem\eq\*.toml`).
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub preamp_db: f32,
    pub bands_db: [f32; 10],
}

/// The built-in presets: Flat, Bass boost, Treble boost and Vocal. The boosting
/// presets carry a negative preamp because neighbouring peaking bands overlap (one
/// octave apart at Q 1.41) and their gains add up.
pub fn builtin_presets() -> Vec<Preset> {
    vec![
        Preset {
            name: "Flat".to_string(),
            preamp_db: 0.0,
            bands_db: [0.0; 10],
        },
        Preset {
            name: "Bass boost".to_string(),
            preamp_db: -4.0,
            bands_db: [7.0, 6.0, 4.5, 2.5, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        },
        Preset {
            name: "Treble boost".to_string(),
            preamp_db: -4.0,
            bands_db: [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.5, 4.5, 6.0, 7.0],
        },
        Preset {
            name: "Vocal".to_string(),
            preamp_db: -2.0,
            bands_db: [-3.0, -2.5, -1.5, 0.5, 2.0, 3.5, 3.5, 2.0, 0.0, -1.0],
        },
    ]
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Coeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coeffs {
    /// RBJ "Audio EQ Cookbook" peaking filter, normalised by a0.
    fn peaking(sample_rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * freq / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: -2.0 * cos / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha / a) / a0,
        }
    }
}

/// Direct Form I history of one band in one channel.
#[derive(Clone, Copy, Debug, Default)]
struct History {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

/// The equalizer. Create it with the stream format, set gains, call `process`.
#[derive(Clone, Debug)]
pub struct Equalizer {
    sample_rate: u32,
    channels: usize,
    preamp_db: f32,
    bands_db: [f32; 10],
    coeffs: [Coeffs; 10],
    usable: [bool; 10],
    running: [bool; 10],
    /// `channels × BAND_COUNT`, channel-major.
    hist: Vec<History>,
    /// Last two cascade inputs (after the preamp) per channel.
    input_hist: Vec<[f64; 2]>,
    preamp_cur: f64,
    preamp_target: f64,
    preamp_step: f64,
    preamp_remaining: u32,
}

impl Equalizer {
    /// A flat equalizer for the given format.
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let identity = Coeffs::peaking(44_100.0, 1000.0, BAND_Q, 0.0);
        let mut eq = Self {
            sample_rate: 0,
            channels: 0,
            preamp_db: 0.0,
            bands_db: [0.0; 10],
            coeffs: [identity; 10],
            usable: [false; 10],
            running: [false; 10],
            hist: Vec::new(),
            input_hist: Vec::new(),
            preamp_cur: 1.0,
            preamp_target: 1.0,
            preamp_step: 0.0,
            preamp_remaining: 0,
        };
        eq.set_format(sample_rate, channels);
        eq
    }

    /// Changes the stream format: recomputes coefficients, resizes and clears the state
    /// (allocates; call outside the real-time path).
    pub fn set_format(&mut self, sample_rate: u32, channels: usize) {
        self.sample_rate = sample_rate.max(1);
        self.channels = channels.max(1);
        let fs = f64::from(self.sample_rate);
        for (b, &freq) in BANDS_HZ.iter().enumerate() {
            if let (Some(c), Some(u), Some(&g)) = (
                self.coeffs.get_mut(b),
                self.usable.get_mut(b),
                self.bands_db.get(b),
            ) {
                *u = freq < MAX_BAND_FRACTION * self.sample_rate as f32;
                *c = Coeffs::peaking(fs, f64::from(freq), BAND_Q, f64::from(g));
            }
        }
        self.hist = vec![History::default(); self.channels * BAND_COUNT];
        self.input_hist = vec![[0.0; 2]; self.channels];
        self.reset();
    }

    /// Sets the preamp and band gains (dB, clamped to ±12; NaN counts as 0). Keeps the
    /// filter state so that changes during playback do not click; the preamp ramps over
    /// 10 ms (call [`Equalizer::reset`] afterwards to apply it instantly).
    pub fn set_gains(&mut self, preamp_db: f32, bands_db: &[f32; 10]) {
        let preamp = clamp_gain(preamp_db);
        if preamp != self.preamp_db {
            self.preamp_db = preamp;
            self.preamp_target = db_to_gain(preamp);
            let frames = (PREAMP_RAMP_SECS * f64::from(self.sample_rate))
                .round()
                .max(1.0);
            self.preamp_step = (self.preamp_target - self.preamp_cur) / frames;
            self.preamp_remaining = frames as u32;
        }
        let fs = f64::from(self.sample_rate);
        for (b, (&freq, &requested)) in BANDS_HZ.iter().zip(bands_db.iter()).enumerate() {
            let gain = clamp_gain(requested);
            let (Some(old), Some(c), Some(run), Some(&usable)) = (
                self.bands_db.get_mut(b),
                self.coeffs.get_mut(b),
                self.running.get_mut(b),
                self.usable.get(b),
            ) else {
                continue;
            };
            if gain == *old {
                continue;
            }
            *old = gain;
            *c = Coeffs::peaking(fs, f64::from(freq), BAND_Q, f64::from(gain));
            if gain != 0.0 && usable {
                *run = true;
            }
        }
    }

    /// Current preamp and band gains after clamping.
    pub fn gains(&self) -> (f32, [f32; 10]) {
        (self.preamp_db, self.bands_db)
    }

    /// True when the configured gains make the equalizer an identity: preamp 0 dB and
    /// every usable band 0 dB (bands skipped at this sample rate do not count).
    pub fn is_flat(&self) -> bool {
        self.preamp_db == 0.0
            && self
                .bands_db
                .iter()
                .zip(self.usable.iter())
                .all(|(&g, &usable)| g == 0.0 || !usable)
    }

    /// Filters `buf` (interleaved) in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        if self.is_bypassed() {
            return;
        }
        let channels = self.channels;
        for frame in buf.chunks_exact_mut(channels) {
            if self.preamp_remaining > 0 {
                self.preamp_remaining -= 1;
                self.preamp_cur = if self.preamp_remaining == 0 {
                    self.preamp_target
                } else {
                    self.preamp_cur + self.preamp_step
                };
            }
            let g = self.preamp_cur;
            for ((s, bands), ih) in frame
                .iter_mut()
                .zip(self.hist.chunks_exact_mut(BAND_COUNT))
                .zip(self.input_hist.iter_mut())
            {
                let mut x = f64::from(*s) * g;
                let [last, _] = *ih;
                *ih = [x, last];
                for ((h, c), &run) in bands
                    .iter_mut()
                    .zip(self.coeffs.iter())
                    .zip(self.running.iter())
                {
                    if !run {
                        continue;
                    }
                    let y = c.b0 * x + c.b1 * h.x1 + c.b2 * h.x2 - c.a1 * h.y1 - c.a2 * h.y2;
                    h.x2 = h.x1;
                    h.x1 = x;
                    h.y2 = h.y1;
                    h.y1 = y;
                    x = y;
                }
                *s = x as f32;
            }
        }
        self.end_block();
    }

    /// Clears the filter state and finishes any preamp ramp (use on seek/track change).
    pub fn reset(&mut self) {
        self.hist.fill(History::default());
        self.input_hist.fill([0.0; 2]);
        for ((run, &g), &usable) in self
            .running
            .iter_mut()
            .zip(self.bands_db.iter())
            .zip(self.usable.iter())
        {
            *run = g != 0.0 && usable;
        }
        self.preamp_cur = self.preamp_target;
        self.preamp_step = 0.0;
        self.preamp_remaining = 0;
    }

    fn is_bypassed(&self) -> bool {
        self.preamp_remaining == 0 && self.preamp_cur == 1.0 && !self.running.iter().any(|&r| r)
    }

    /// Per-block housekeeping: NaN recovery, draining bands, idle-band history sync and
    /// denormal flushing.
    fn end_block(&mut self) {
        let all_finite =
            self.hist.iter().all(|h| {
                h.x1.is_finite() && h.x2.is_finite() && h.y1.is_finite() && h.y2.is_finite()
            }) && self
                .input_hist
                .iter()
                .all(|ih| ih.iter().all(|v| v.is_finite()));
        if !all_finite {
            self.hist.fill(History::default());
            self.input_hist.fill([0.0; 2]);
        }
        // A band at 0 dB that has converged to the identity stops running.
        for (b, run) in self.running.iter_mut().enumerate() {
            if !*run || self.bands_db.get(b).is_some_and(|&g| g != 0.0) {
                continue;
            }
            let converged = self.hist.chunks_exact(BAND_COUNT).all(|bands| {
                bands.get(b).is_none_or(|h| {
                    (h.y1 - h.x1).abs() <= DRAIN_EPSILON && (h.y2 - h.x2).abs() <= DRAIN_EPSILON
                })
            });
            if converged {
                *run = false;
            }
        }
        // Idle bands are identities: their history equals the signal entering them.
        for (bands, ih) in self
            .hist
            .chunks_exact_mut(BAND_COUNT)
            .zip(self.input_hist.iter())
        {
            let mut prev = *ih;
            for (h, &run) in bands.iter_mut().zip(self.running.iter()) {
                if run {
                    prev = [h.y1, h.y2];
                } else {
                    let [p1, p2] = prev;
                    *h = History {
                        x1: p1,
                        x2: p2,
                        y1: p1,
                        y2: p2,
                    };
                }
                for v in [&mut h.x1, &mut h.x2, &mut h.y1, &mut h.y2] {
                    if v.abs() < DENORMAL_FLOOR {
                        *v = 0.0;
                    }
                }
            }
        }
        for ih in self.input_hist.iter_mut() {
            for v in ih.iter_mut() {
                if v.abs() < DENORMAL_FLOOR {
                    *v = 0.0;
                }
            }
        }
    }
}

fn clamp_gain(db: f32) -> f32 {
    if db.is_finite() {
        db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB)
    } else {
        0.0
    }
}

fn db_to_gain(db: f32) -> f64 {
    if db == 0.0 {
        1.0
    } else {
        10f64.powf(f64::from(db) / 20.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{goertzel_power, max_abs_step, sine, white_noise};

    fn band_gain_db(eq: &mut Equalizer, rate: u32, freq: f32) -> f32 {
        eq.reset();
        let mut x = sine(freq, rate, 0.6, 0.1, 1);
        let reference = x.clone();
        eq.process(&mut x);
        let skip = rate as usize / 5;
        let out_p = goertzel_power(&x[skip..], rate as f32, freq);
        let in_p = goertzel_power(&reference[skip..], rate as f32, freq);
        10.0 * (out_p / in_p).log10()
    }

    #[test]
    fn flat_preset_is_bit_identical() {
        let flat = builtin_presets()
            .into_iter()
            .find(|p| p.name == "Flat")
            .unwrap();
        for (rate, ch) in [(44_100, 2), (48_000, 1), (96_000, 6)] {
            let mut eq = Equalizer::new(rate, ch);
            eq.set_gains(flat.preamp_db, &flat.bands_db);
            assert!(eq.is_flat());
            let src = white_noise(ch * 20_000, 1.0, rate);
            let mut buf = src.clone();
            eq.process(&mut buf);
            assert_eq!(buf, src);
        }
    }

    #[test]
    fn builtin_presets_are_sane() {
        let presets = builtin_presets();
        let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Flat", "Bass boost", "Treble boost", "Vocal"]);
        for p in &presets {
            assert!(p.preamp_db.abs() <= MAX_GAIN_DB);
            assert!(p.bands_db.iter().all(|g| g.abs() <= MAX_GAIN_DB));
        }
        assert!(presets[0].bands_db.iter().all(|&g| g == 0.0));
        let mut eq = Equalizer::new(44_100, 1);
        let bass = &presets[1];
        eq.set_gains(bass.preamp_db, &bass.bands_db);
        assert!(!eq.is_flat());
        let low = band_gain_db(&mut eq, 44_100, 62.0);
        let high = band_gain_db(&mut eq, 44_100, 8000.0);
        assert!(low > 3.0 && low < 8.0, "bass boost at 62 Hz: {low} dB");
        assert!(
            (high - bass.preamp_db).abs() < 0.3,
            "bass boost at 8 kHz: {high} dB"
        );
        let treble = &presets[2];
        eq.set_gains(treble.preamp_db, &treble.bands_db);
        let low = band_gain_db(&mut eq, 44_100, 62.0);
        let high = band_gain_db(&mut eq, 44_100, 8000.0);
        assert!(high > 3.0 && high < 8.0, "treble boost at 8 kHz: {high} dB");
        assert!(
            (low - treble.preamp_db).abs() < 0.3,
            "treble boost at 62 Hz: {low} dB"
        );
    }

    #[test]
    fn band_gain_at_centre_and_neighbours() {
        let rate = 44_100;
        let mut eq = Equalizer::new(rate, 1);
        let mut bands = [0.0f32; 10];
        bands[5] = 12.0; // 1 kHz
        eq.set_gains(0.0, &bands);
        let centre = band_gain_db(&mut eq, rate, 1000.0);
        assert!((centre - 12.0).abs() < 0.1, "centre {centre} dB");
        let far = band_gain_db(&mut eq, rate, 8000.0);
        assert!(far.abs() < 1.0, "8 kHz {far} dB");
        bands[5] = -12.0;
        eq.set_gains(0.0, &bands);
        let cut = band_gain_db(&mut eq, rate, 1000.0);
        assert!((cut + 12.0).abs() < 0.1, "cut {cut} dB");
    }

    #[test]
    fn gains_are_clamped() {
        let mut eq = Equalizer::new(48_000, 1);
        let mut bands = [0.0f32; 10];
        bands[3] = 30.0;
        bands[4] = -30.0;
        bands[6] = f32::NAN;
        eq.set_gains(-20.0, &bands);
        let (pre, b) = eq.gains();
        assert_eq!(pre, -12.0);
        assert_eq!(b[3], 12.0);
        assert_eq!(b[4], -12.0);
        assert_eq!(b[6], 0.0);
        // Filtering is identical to asking for the limits directly.
        let mut limits = [0.0f32; 10];
        limits[3] = 12.0;
        limits[4] = -12.0;
        let mut reference = Equalizer::new(48_000, 1);
        reference.set_gains(-12.0, &limits);
        eq.reset();
        reference.reset();
        let src = white_noise(4800, 0.5, 9);
        let (mut a, mut r) = (src.clone(), src);
        eq.process(&mut a);
        reference.process(&mut r);
        assert_eq!(a, r);
    }

    #[test]
    fn preamp_only() {
        let mut eq = Equalizer::new(44_100, 2);
        eq.set_gains(-6.0, &[0.0; 10]);
        assert!(!eq.is_flat());
        eq.reset();
        let src = white_noise(2 * 1000, 0.5, 3);
        let mut buf = src.clone();
        eq.process(&mut buf);
        let g = db_to_gain(-6.0) as f32;
        for (o, i) in buf.iter().zip(&src) {
            assert!((o - i * g).abs() < 1e-6);
        }
    }

    #[test]
    fn high_bands_skipped_at_low_rates() {
        // At 22.05 kHz the 16 kHz band is above 0.45·fs and must be ignored.
        let mut eq = Equalizer::new(22_050, 1);
        let mut bands = [0.0f32; 10];
        bands[9] = 12.0;
        eq.set_gains(0.0, &bands);
        assert!(eq.is_flat());
        let src = white_noise(5000, 0.8, 11);
        let mut buf = src.clone();
        eq.process(&mut buf);
        assert_eq!(buf, src);
        // The same setting is active at 44.1 kHz.
        eq.set_format(44_100, 1);
        assert!(!eq.is_flat());
    }

    #[test]
    fn format_change_recomputes_coefficients() {
        let mut bands = [0.0f32; 10];
        bands[5] = 6.0;
        let mut eq = Equalizer::new(44_100, 2);
        eq.set_gains(0.0, &bands);
        eq.set_format(96_000, 1);
        let g = band_gain_db(&mut eq, 96_000, 1000.0);
        assert!((g - 6.0).abs() < 0.1, "{g}");
        assert_eq!(eq.gains().1, bands);
    }

    #[test]
    fn gain_changes_while_running_do_not_click() {
        let rate = 44_100;
        let amp = 0.2;
        let x = sine(1000.0, rate, 2.0, amp, 2);
        let mut eq = Equalizer::new(rate, 2);
        let mut out = Vec::with_capacity(x.len());
        let mut bands = [0.0f32; 10];
        for (i, block) in x.chunks(1024).enumerate() {
            match i {
                20 => {
                    bands[5] = 12.0;
                    eq.set_gains(0.0, &bands);
                }
                40 => {
                    bands[5] = -12.0;
                    eq.set_gains(-12.0, &bands);
                }
                60 => {
                    bands[5] = 0.0;
                    eq.set_gains(0.0, &bands);
                }
                _ => {}
            }
            let mut b = block.to_vec();
            eq.process(&mut b);
            out.extend_from_slice(&b);
        }
        // The loudest steady state is +12 dB; its natural sample step bounds any jump.
        let boosted_step =
            2.0 * std::f32::consts::PI * 1000.0 / rate as f32 * amp * db_to_gain(12.0) as f32;
        let step = max_abs_step(&out, 2);
        assert!(
            step < boosted_step * 1.15,
            "max step {step} vs {boosted_step}"
        );
        // Both channels identical, output back to the input after returning to flat.
        for f in out.chunks_exact(2) {
            assert_eq!(f[0], f[1]);
        }
        assert!(eq.is_flat());
        let tail = out.len() - 2 * 4096;
        for (o, i) in out[tail..].iter().zip(&x[tail..]) {
            assert!((o - i).abs() < 1e-6, "{o} vs {i}");
        }
    }

    #[test]
    fn drained_eq_becomes_bit_identical_again() {
        let mut eq = Equalizer::new(48_000, 1);
        let mut bands = [0.0f32; 10];
        bands[0] = 9.0;
        eq.set_gains(3.0, &bands);
        let mut warm = white_noise(48_000, 0.5, 5);
        eq.process(&mut warm);
        eq.set_gains(0.0, &[0.0; 10]);
        // Let the 31 Hz band drain on silence, then everything must be untouched.
        let mut silence = vec![0.0f32; 96_000];
        eq.process(&mut silence);
        let src = white_noise(10_000, 0.5, 6);
        let mut buf = src.clone();
        eq.process(&mut buf);
        assert_eq!(buf, src);
    }

    #[test]
    fn channels_are_independent() {
        let rate = 44_100;
        let mut eq = Equalizer::new(rate, 2);
        let mut bands = [0.0f32; 10];
        bands[2] = 8.0;
        bands[7] = -6.0;
        eq.set_gains(-2.0, &bands);
        let mono = sine(440.0, rate, 0.2, 0.5, 1);
        let mut buf: Vec<f32> = mono.iter().flat_map(|&v| [v, 0.0]).collect();
        eq.process(&mut buf);
        assert!(buf.iter().skip(1).step_by(2).all(|&s| s == 0.0));
        assert!(buf.iter().step_by(2).any(|&s| s.abs() > 0.1));
    }

    #[test]
    fn nan_input_recovers_and_silence_flushes_to_zero() {
        let mut eq = Equalizer::new(44_100, 1);
        let mut bands = [0.0f32; 10];
        bands[1] = 12.0;
        bands[8] = -12.0;
        eq.set_gains(0.0, &bands);
        let mut buf = vec![0.5f32; 256];
        buf[100] = f32::NAN;
        eq.process(&mut buf);
        let mut next = sine(500.0, 44_100, 0.05, 0.5, 1);
        eq.process(&mut next);
        assert!(next.iter().all(|s| s.is_finite()));
        // After a long silence the state decays and is flushed: exact zeros come out.
        let mut silence = vec![0.0f32; 44_100 * 30];
        eq.process(&mut silence);
        let mut probe = vec![0.0f32; 512];
        eq.process(&mut probe);
        assert!(probe.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn partial_frame_is_left_untouched() {
        let mut eq = Equalizer::new(44_100, 2);
        eq.set_gains(-6.0, &[0.0; 10]);
        eq.reset();
        let mut buf = vec![1.0f32; 5];
        eq.process(&mut buf);
        assert!(buf[0] < 0.6);
        assert_eq!(buf[4], 1.0);
    }
}
