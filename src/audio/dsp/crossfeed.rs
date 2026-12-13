//! Headphone crossfeed (Bauer-style stereo-to-binaural filter).
//!
//! From speakers, each ear also hears the opposite speaker, a little quieter and
//! duller because the head shadows high frequencies. On headphones each ear hears only
//! its own channel, which makes hard-panned mixes tiring. Crossfeed adds a low-passed,
//! attenuated copy of the opposite channel to each side and compensates the direct
//! channel with a gentle high shelf. This follows B. Bauer's 1961 design, with the
//! parameter relations popularized by bs2b:
//!
//! * cross path: a one-pole low-pass at `cutoff_hz` with gain `G_lo`, where
//!   `20·log10 G_lo = −(5/6)·feed_db − 3 dB`;
//! * direct path: `1 − G_hi · low-pass(f_hi)`, a high shelf whose low-frequency gain
//!   is `20·log10 (1 − G_hi) = feed_db/6 − 3 dB`, with
//!   `f_hi = cutoff_hz · 2^((20·log10 G_lo − 20·log10 G_hi) / 12)`;
//! * both scaled by `g = 1 / (1 − G_hi + G_lo)`, so a mono signal keeps 0 dB at low
//!   frequencies.
//!
//! Frequency response, for the default 700 Hz / 4.5 dB (see
//! [`CrossfeedSettings::response_db`]):
//!
//! * the direct path is −4.1 dB at low frequencies, rising to about −2 dB above 3 kHz;
//! * the cross path is −8.6 dB at low frequencies, exactly `feed_db` below the direct
//!   path. It is 3 dB lower at `cutoff_hz` and falls about 6 dB per octave above that,
//!   to about −31 dB at 10 kHz, some 29 dB below the direct path;
//! * a mono signal (L = R) is 0 dB at low frequencies and about −1.8 dB at high
//!   frequencies.
//!
//! The overall level never rises. The magnitudes of the direct, cross, mono (L + R)
//! and side (L − R) responses stay at or below 0 dB, and so does the power sum of a
//! one-sided signal (`|direct|² + |cross|²`). The mono impulse response is
//! non-negative with a sum of exactly 1, so a full-scale mono signal never exceeds
//! full scale. The tests check all of this across the parameter range (cutoff in
//! 100 Hz steps, feed in 0.1 dB steps) at sample rates from 8 to 192 kHz.
//! Out-of-phase stereo material can still peak slightly higher than its input while
//! its level falls, as with any crossfeed.
//!
//! Changes are click-free. A new setting runs alongside the old one until its start-up
//! state is forgotten (20 time constants of its slowest pole, ≤ 11 ms), then the
//! output crossfades to it over 10 ms along a smoothstep curve. Switching on fades in
//! from the dry signal, and switching off fades out to it. A change during a fade
//! starts the next fade when the running one ends. Because each moment of the output
//! mixes two settled filters, the mono bound above also holds during fades.
//!
//! Only stereo is processed: mono and multichannel buffers pass through unchanged.
//! `process` never allocates.

use super::peq::{ser_f32, smoothstep, RAMP_MS};
use crate::config::settings::config_enum;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Lowest cutoff of the cross path (Hz).
pub const MIN_CUTOFF_HZ: f32 = 300.0;
/// Highest cutoff of the cross path (Hz).
pub const MAX_CUTOFF_HZ: f32 = 2000.0;
/// Lowest feed level (dB the low-frequency cross path sits below the direct path).
pub const MIN_FEED_DB: f32 = 1.0;
/// Highest feed level (dB).
pub const MAX_FEED_DB: f32 = 15.0;
/// Cutoff of the default setting (Hz).
pub const DEFAULT_CUTOFF_HZ: f32 = 700.0;
/// Feed of the default setting (dB).
pub const DEFAULT_FEED_DB: f32 = 4.5;

/// An incoming filter runs alone for this many time constants of its slowest pole
/// before it is faded in (`e^-20 ≈ 2e-9`: its start-up state is gone).
const WARMUP_TIME_CONSTANTS: f64 = 20.0;
const DENORMAL_FLOOR: f64 = 1e-200;

config_enum! {
    /// Crossfeed presets (settings spelling in quotes).
    pub enum CrossfeedPreset {
        /// 700 Hz, 4.5 dB: the bs2b default, a gentle effect.
        #[default]
        Default = "default",
        /// 700 Hz, 6 dB: like Chu Moy's crossfeed circuit.
        ChuMoy = "chu_moy",
        /// 650 Hz, 9.5 dB: like Jan Meier's crossfeed, the strongest of the three.
        JanMeier = "jan_meier",
    }
}

impl CrossfeedPreset {
    /// Cutoff of the cross path (Hz).
    pub fn cutoff_hz(self) -> f32 {
        match self {
            CrossfeedPreset::Default | CrossfeedPreset::ChuMoy => 700.0,
            CrossfeedPreset::JanMeier => 650.0,
        }
    }

    /// Feed level (dB).
    pub fn feed_db(self) -> f32 {
        match self {
            CrossfeedPreset::Default => 4.5,
            CrossfeedPreset::ChuMoy => 6.0,
            CrossfeedPreset::JanMeier => 9.5,
        }
    }

    /// The preset as enabled settings.
    pub fn settings(self) -> CrossfeedSettings {
        CrossfeedSettings {
            enabled: true,
            cutoff_hz: self.cutoff_hz(),
            feed_db: self.feed_db(),
        }
    }

    /// The preset with these parameters (within 0.01), if any; `enabled` is ignored.
    pub fn matching(settings: &CrossfeedSettings) -> Option<CrossfeedPreset> {
        let s = settings.sanitized();
        CrossfeedPreset::ALL.iter().copied().find(|p| {
            (p.cutoff_hz() - s.cutoff_hz).abs() < 0.01 && (p.feed_db() - s.feed_db).abs() < 0.01
        })
    }
}

/// Crossfeed settings (plain values, as stored in the settings; clamped when used).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrossfeedSettings {
    pub enabled: bool,
    /// Cutoff of the cross path's low-pass (Hz), 300–2000.
    #[serde(serialize_with = "ser_f32")]
    pub cutoff_hz: f32,
    /// How far (dB) the low-frequency cross path sits below the direct path, 1–15;
    /// smaller is stronger.
    #[serde(serialize_with = "ser_f32")]
    pub feed_db: f32,
}

impl Default for CrossfeedSettings {
    /// Switched off, with the default preset's parameters.
    fn default() -> CrossfeedSettings {
        CrossfeedSettings {
            enabled: false,
            cutoff_hz: DEFAULT_CUTOFF_HZ,
            feed_db: DEFAULT_FEED_DB,
        }
    }
}

impl CrossfeedSettings {
    /// Cutoff clamped to 300–2000 Hz and feed to 1–15 dB (NaN → the defaults).
    pub fn sanitized(&self) -> CrossfeedSettings {
        let pick = |v: f32, default: f32, lo: f32, hi: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                default
            }
        };
        CrossfeedSettings {
            enabled: self.enabled,
            cutoff_hz: pick(
                self.cutoff_hz,
                DEFAULT_CUTOFF_HZ,
                MIN_CUTOFF_HZ,
                MAX_CUTOFF_HZ,
            ),
            feed_db: pick(self.feed_db, DEFAULT_FEED_DB, MIN_FEED_DB, MAX_FEED_DB),
        }
    }

    /// Magnitudes (dB) of the direct and the cross path at `freq_hz` for sample rate
    /// `rate`, as if enabled. Frequencies are clamped to 0…rate/2.
    pub fn response_db(&self, freq_hz: f64, rate: u32) -> (f64, f64) {
        let fs = f64::from(rate.max(1));
        let c = Coeffs::design(&self.sanitized(), fs);
        let (direct, cross) = c.response(omega(freq_hz, fs));
        (amp_db(direct.abs()), amp_db(cross.abs()))
    }
}

/// The crossfeed filter for interleaved stereo. Starts switched off (bypassed).
#[derive(Clone, Debug)]
pub struct Crossfeed {
    sample_rate: u32,
    settings: CrossfeedSettings,
    /// The running filter ([`Coeffs::IDENTITY`] when off) and its state.
    cur: Coeffs,
    state: State,
    /// The filter fading in while `fading`, and its state.
    next: Coeffs,
    next_state: State,
    /// The latest request.
    target: Coeffs,
    fading: bool,
    /// Frames since the fade started; warm-up and crossfade lengths.
    pos: u32,
    warmup: u32,
    len: u32,
    /// Last input frame (starting state of a filter that fades in from off).
    last_in: [f64; 2],
}

impl Crossfeed {
    /// A switched-off crossfeed for `sample_rate`.
    pub fn new(sample_rate: u32) -> Crossfeed {
        Crossfeed {
            sample_rate: sample_rate.max(1),
            settings: CrossfeedSettings::default(),
            cur: Coeffs::IDENTITY,
            state: State::default(),
            next: Coeffs::IDENTITY,
            next_state: State::default(),
            target: Coeffs::IDENTITY,
            fading: false,
            pos: 0,
            warmup: 0,
            len: 0,
            last_in: [0.0; 2],
        }
    }

    /// A crossfeed already at `settings` (no fade).
    pub fn with_settings(sample_rate: u32, settings: &CrossfeedSettings) -> Crossfeed {
        let mut cf = Crossfeed::new(sample_rate);
        cf.configure(settings);
        cf.reset();
        cf
    }

    /// The sample rate the filter is designed for.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Changes the sample rate: redesigns the filter and clears the state (no fade).
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate.max(1);
        if rate == self.sample_rate {
            return;
        }
        self.sample_rate = rate;
        self.target = Coeffs::design(&self.settings, f64::from(rate));
        self.reset();
    }

    /// Takes over `settings` (clamped); the change fades in (see the module docs), so
    /// this may be called between `process` calls while playing. Does not allocate.
    pub fn configure(&mut self, settings: &CrossfeedSettings) {
        self.settings = settings.sanitized();
        self.target = Coeffs::design(&self.settings, f64::from(self.sample_rate));
        if !self.fading && self.target != self.cur {
            self.start_fade();
        }
    }

    /// Switches the crossfeed on or off (with a fade).
    pub fn set_enabled(&mut self, enabled: bool) {
        let settings = CrossfeedSettings {
            enabled,
            ..self.settings
        };
        self.configure(&settings);
    }

    /// The settings after clamping.
    pub fn settings(&self) -> CrossfeedSettings {
        self.settings
    }

    /// True while `process` changes stereo samples (on, or still fading). When false
    /// the buffer is left bit-identical.
    pub fn is_active(&self) -> bool {
        self.fading || self.cur != Coeffs::IDENTITY
    }

    /// Filters `buf` (interleaved) in place when `channels` is 2; other layouts are
    /// left untouched. Never allocates. A trailing partial frame is left untouched.
    pub fn process(&mut self, buf: &mut [f32], channels: usize) {
        if channels != 2 {
            return;
        }
        if !self.is_active() {
            if let Some([l, r]) = buf.chunks_exact(2).last() {
                self.last_in = [finite_or_zero(*l), finite_or_zero(*r)];
            }
            return;
        }
        for frame in buf.chunks_exact_mut(2) {
            let [l, r] = frame else {
                continue;
            };
            let input = [f64::from(*l), f64::from(*r)];
            self.last_in = input;
            let mut out = if self.cur == Coeffs::IDENTITY {
                input
            } else {
                self.state.run(&self.cur, input)
            };
            if self.fading {
                let incoming = if self.next == Coeffs::IDENTITY {
                    input
                } else {
                    self.next_state.run(&self.next, input)
                };
                if self.pos >= self.warmup {
                    let j = self.pos - self.warmup + 1;
                    let w = smoothstep(f64::from(j) / f64::from(self.len.max(1)));
                    for (o, n) in out.iter_mut().zip(incoming) {
                        *o += w * (n - *o);
                    }
                }
                self.pos += 1;
                if self.pos >= self.warmup.saturating_add(self.len) {
                    self.finish_fade();
                }
            }
            let [ol, or] = out;
            *l = ol as f32;
            *r = or as f32;
        }
        self.end_block();
    }

    /// Clears the state and completes any fade at once (seek, new track).
    pub fn reset(&mut self) {
        self.cur = self.target;
        self.next = self.target;
        self.fading = false;
        self.state = State::default();
        self.next_state = State::default();
        self.last_in = [0.0; 2];
    }

    fn ramp_frames(&self) -> u32 {
        // Float-to-int `as` saturates; the value is non-negative here.
        ((f64::from(RAMP_MS) * 0.001 * f64::from(self.sample_rate)).round() as u32).max(1)
    }

    /// Starts fading from the running filter to the target.
    fn start_fade(&mut self) {
        self.next = self.target;
        self.fading = true;
        self.pos = 0;
        self.len = self.ramp_frames();
        if self.next == Coeffs::IDENTITY {
            self.warmup = 0;
        } else {
            self.warmup = self.next.warmup_frames();
            // From off, a constant past equal to the last input is a consistent start.
            self.next_state = if self.cur == Coeffs::IDENTITY {
                State::constant(self.last_in)
            } else {
                self.state
            };
        }
    }

    /// The incoming filter becomes the running one; the next fade starts if the
    /// target moved meanwhile.
    fn finish_fade(&mut self) {
        self.cur = self.next;
        self.state = self.next_state;
        self.fading = false;
        if self.target != self.cur {
            self.start_fade();
        }
    }

    /// NaN recovery and denormal flushing after each block.
    fn end_block(&mut self) {
        if !(self.state.is_finite() && self.next_state.is_finite()) {
            self.state = State::default();
            self.next_state = State::default();
        }
        if !self.last_in.iter().all(|v| v.is_finite()) {
            self.last_in = [0.0; 2];
        }
        self.state.flush_denormals();
        self.next_state.flush_denormals();
    }
}

/// Filter state: the low-passed signals, normalised to unit gain at DC so that they
/// are meaningful for any cutoff.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct State {
    /// Each channel low-passed at `f_hi` (direct path's shelf).
    own: [f64; 2],
    /// The opposite channel low-passed at the cutoff, per receiving channel.
    opposite: [f64; 2],
}

impl State {
    /// The state after a constant input `x` (left, right) forever.
    fn constant(x: [f64; 2]) -> State {
        let [l, r] = x;
        State {
            own: [l, r],
            opposite: [r, l],
        }
    }

    /// One stereo frame through the filter `c`.
    #[inline]
    fn run(&mut self, c: &Coeffs, x: [f64; 2]) -> [f64; 2] {
        let [l, r] = x;
        let [own_l, own_r] = &mut self.own;
        let [opp_l, opp_r] = &mut self.opposite;
        *own_l += c.k_hi * (l - *own_l);
        *own_r += c.k_hi * (r - *own_r);
        *opp_l += c.k_lo * (r - *opp_l);
        *opp_r += c.k_lo * (l - *opp_r);
        [
            c.direct * l - c.shelf * *own_l + c.cross * *opp_l,
            c.direct * r - c.shelf * *own_r + c.cross * *opp_r,
        ]
    }

    fn is_finite(&self) -> bool {
        self.own.iter().chain(&self.opposite).all(|v| v.is_finite())
    }

    fn flush_denormals(&mut self) {
        for v in self.own.iter_mut().chain(self.opposite.iter_mut()) {
            if v.abs() < DENORMAL_FLOOR {
                *v = 0.0;
            }
        }
    }
}

/// Filter coefficients: `out = direct·x − shelf·lp_hi(x) + cross·lp_lo(opposite)`,
/// where `lp(v)` is the one-pole low-pass `s += k·(v − s)`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Coeffs {
    /// Smoothing factor of the direct path's low-pass (1 − pole).
    k_hi: f64,
    /// Smoothing factor of the cross path's low-pass (1 − pole).
    k_lo: f64,
    /// `g`.
    direct: f64,
    /// `g · G_hi`.
    shelf: f64,
    /// `g · G_lo`.
    cross: f64,
}

impl Coeffs {
    const IDENTITY: Coeffs = Coeffs {
        k_hi: 0.0,
        k_lo: 0.0,
        direct: 1.0,
        shelf: 0.0,
        cross: 0.0,
    };

    /// The bs2b-style design of `s` (already clamped) at `fs`; the identity when off.
    fn design(s: &CrossfeedSettings, fs: f64) -> Coeffs {
        if !s.enabled {
            return Coeffs::IDENTITY;
        }
        let feed = f64::from(s.feed_db);
        let gb_lo = -5.0 / 6.0 * feed - 3.0;
        let gb_hi = feed / 6.0 - 3.0;
        let g_lo = db_to_amp(gb_lo);
        let g_hi = 1.0 - db_to_amp(gb_hi);
        let fc_lo = f64::from(s.cutoff_hz);
        let fc_hi = fc_lo * ((gb_lo - 20.0 * g_hi.log10()) / 12.0).exp2();
        // 1 − e^(−2π·fc/fs), accurate for small arguments.
        let k = |fc: f64| -(-2.0 * PI * fc / fs).exp_m1();
        let g = 1.0 / (1.0 - g_hi + g_lo);
        Coeffs {
            k_hi: k(fc_hi),
            k_lo: k(fc_lo),
            direct: g,
            shelf: g * g_hi,
            cross: g * g_lo,
        }
    }

    /// Warm-up length: [`WARMUP_TIME_CONSTANTS`] time constants of the slower pole.
    fn warmup_frames(&self) -> u32 {
        let slowest = self.k_lo.min(self.k_hi);
        if slowest <= 0.0 {
            return 0;
        }
        // Time constant in frames: −1 / ln(1 − k). Saturating cast, non-negative.
        let tau = -1.0 / (-slowest).ln_1p();
        (WARMUP_TIME_CONSTANTS * tau).ceil() as u32
    }

    /// Complex responses (direct, cross) at angular frequency `w`.
    fn response(&self, w: f64) -> (Complex, Complex) {
        let lp = |k: f64| {
            // k / (1 − (1 − k)·e^(−jw))
            let p = 1.0 - k;
            let (sin, cos) = w.sin_cos();
            let (re, im) = (1.0 - p * cos, p * sin);
            let d = re * re + im * im;
            Complex {
                re: k * re / d,
                im: -k * im / d,
            }
        };
        let hi = lp(self.k_hi);
        let lo = lp(self.k_lo);
        let direct = Complex {
            re: self.direct - self.shelf * hi.re,
            im: -self.shelf * hi.im,
        };
        let cross = Complex {
            re: self.cross * lo.re,
            im: self.cross * lo.im,
        };
        (direct, cross)
    }
}

#[derive(Clone, Copy, Debug)]
struct Complex {
    re: f64,
    im: f64,
}

impl Complex {
    fn abs(self) -> f64 {
        self.re.hypot(self.im)
    }
}

fn db_to_amp(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

fn amp_db(a: f64) -> f64 {
    20.0 * a.max(1e-15).log10()
}

/// Angular frequency of `freq_hz` at `fs`, clamped to 0…π (NaN → 0).
fn omega(freq_hz: f64, fs: f64) -> f64 {
    let f = if freq_hz.is_finite() {
        freq_hz.clamp(0.0, 0.5 * fs)
    } else {
        0.0
    };
    2.0 * PI * f / fs
}

fn finite_or_zero(v: f32) -> f64 {
    if v.is_finite() {
        f64::from(v)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{channel, goertzel_power, max_abs_step, sine, white_noise};
    use crate::audio::dsp::peq::{Band, BandKind, ParametricEq, PeqSettings};

    const RATES: [u32; 6] = [8_000, 22_050, 44_100, 48_000, 96_000, 192_000];

    fn enabled(cutoff_hz: f32, feed_db: f32) -> CrossfeedSettings {
        CrossfeedSettings {
            enabled: true,
            cutoff_hz,
            feed_db,
        }
    }

    /// A left-only sine at `freq` through the crossfeed; (direct, cross) gains in dB.
    fn measured_paths(s: &CrossfeedSettings, rate: u32, freq: f32) -> (f64, f64) {
        let mut cf = Crossfeed::with_settings(rate, s);
        let left = sine(freq, rate, 0.5, 0.5, 1);
        let mut buf: Vec<f32> = left.iter().flat_map(|&v| [v, 0.0]).collect();
        cf.process(&mut buf, 2);
        let skip = rate as usize / 10;
        let p_in = goertzel_power(&left[skip..], rate as f32, freq);
        let p = |c: usize| {
            let ch = channel(&buf, 2, c);
            goertzel_power(&ch[skip..], rate as f32, freq)
        };
        let db = |p_out: f32| 10.0 * f64::from(p_out / p_in).log10();
        (db(p(0)), db(p(1)))
    }

    #[test]
    fn low_frequencies_cross_at_feed_below_direct() {
        for preset in CrossfeedPreset::ALL {
            let s = preset.settings();
            for rate in [44_100, 48_000, 96_000] {
                let (direct, cross) = measured_paths(&s, rate, 100.0);
                let feed = f64::from(preset.feed_db());
                assert!(
                    (cross - direct + feed).abs() < 0.3,
                    "{preset:?} @ {rate}: direct {direct}, cross {cross}"
                );
                // The design gives exactly `feed_db` at DC.
                let (d, c) = s.response_db(0.0, rate);
                assert!((c - d + feed).abs() < 1e-9, "{d} {c}");
            }
        }
    }

    #[test]
    fn high_frequencies_are_mostly_not_fed_across() {
        for preset in CrossfeedPreset::ALL {
            for rate in [44_100, 48_000, 96_000] {
                let (direct, cross) = measured_paths(&preset.settings(), rate, 10_000.0);
                assert!(
                    cross - direct < -20.0,
                    "{preset:?} @ {rate}: {direct} {cross}"
                );
                assert!(direct > -2.5 && direct < 0.0, "{direct}");
            }
        }
    }

    #[test]
    fn default_response_matches_the_docs() {
        let s = CrossfeedPreset::Default.settings();
        let (d_lo, c_lo) = s.response_db(20.0, 44_100);
        assert!((d_lo - -4.06).abs() < 0.05, "{d_lo}");
        assert!((c_lo - -8.56).abs() < 0.05, "{c_lo}");
        let (d_hi, c_hi) = s.response_db(10_000.0, 44_100);
        assert!((d_hi - -1.96).abs() < 0.05, "{d_hi}");
        assert!(c_hi < -29.0 && c_hi > -33.0, "{c_hi}");
        let (_, c_cut) = s.response_db(700.0, 44_100);
        assert!((c_cut - (c_lo - 3.0)).abs() < 0.3, "{c_cut}");
        // Mono: 0 dB at DC.
        let c = Coeffs::design(&s.sanitized(), 44_100.0);
        let (d, x) = c.response(0.0);
        assert!((d.re + x.re - 1.0).abs() < 1e-12);
    }

    #[test]
    fn level_never_rises_and_mono_never_clips_for_any_parameter() {
        let cutoffs = (0..=17).map(|i| 300.0 + 100.0 * i as f32);
        for cutoff in cutoffs {
            for feed_tenths in 10..=150 {
                let feed = feed_tenths as f32 / 10.0;
                let s = enabled(cutoff, feed);
                for rate in RATES {
                    let fs = f64::from(rate);
                    let c = Coeffs::design(&s, fs);
                    // Magnitudes on a grid up to Nyquist.
                    for i in 0..=64 {
                        let w = PI * f64::from(i) / 64.0;
                        let (d, x) = c.response(w);
                        let mono = Complex {
                            re: d.re + x.re,
                            im: d.im + x.im,
                        };
                        let side = Complex {
                            re: d.re - x.re,
                            im: d.im - x.im,
                        };
                        let tol = 1.0 + 1e-12;
                        assert!(d.abs() <= tol && x.abs() <= tol, "{s:?} @ {rate}");
                        assert!(mono.abs() <= tol && side.abs() <= tol, "{s:?} @ {rate}");
                        assert!(d.abs().powi(2) + x.abs().powi(2) <= tol, "{s:?}");
                    }
                    // The mono impulse response is non-negative: the k = 1 tap is the
                    // tightest (the shelf's pole decays faster than the cross path's).
                    let tap = |k: f64, gain: f64| gain * k * (1.0 - k);
                    assert!(
                        tap(c.k_lo, c.cross) >= tap(c.k_hi, c.shelf),
                        "{s:?} @ {rate}"
                    );
                    assert!(c.k_hi > c.k_lo);
                }
            }
        }
    }

    #[test]
    fn mono_impulse_response_is_non_negative_with_unit_sum() {
        for preset in CrossfeedPreset::ALL {
            for rate in RATES {
                let mut cf = Crossfeed::with_settings(rate, &preset.settings());
                let frames = rate as usize / 4;
                let mut buf = vec![0.0f32; 2 * frames];
                buf[0] = 1.0;
                buf[1] = 1.0;
                cf.process(&mut buf, 2);
                let left = channel(&buf, 2, 0);
                assert!(left.iter().all(|&h| h >= 0.0), "{preset:?} @ {rate}");
                let sum: f64 = left.iter().map(|&h| f64::from(h)).sum();
                assert!((sum - 1.0).abs() < 1e-5, "{preset:?} @ {rate}: {sum}");
                assert_eq!(left, channel(&buf, 2, 1));
            }
        }
    }

    /// Full-scale mono square waves of several periods (both channels equal).
    fn full_scale_mono(rate: u32) -> Vec<f32> {
        let mut out = Vec::new();
        for half in [1usize, 3, 20, 200, 2000, rate as usize / 4] {
            for k in 0..8 {
                let v = if k % 2 == 0 { 1.0f32 } else { -1.0 };
                out.extend(std::iter::repeat_n([v, v], half).flatten());
            }
        }
        out
    }

    #[test]
    fn full_scale_mono_never_clips_even_while_fading() {
        for rate in [44_100, 96_000] {
            let src = full_scale_mono(rate);
            let changes: [&[CrossfeedSettings]; 3] = [
                &[CrossfeedPreset::Default.settings()],
                &[
                    CrossfeedSettings::default(),
                    CrossfeedPreset::JanMeier.settings(),
                    enabled(2000.0, 1.0),
                    enabled(300.0, 15.0),
                    CrossfeedPreset::ChuMoy.settings(),
                    CrossfeedSettings::default(),
                ],
                &[
                    enabled(300.0, 1.0),
                    enabled(2000.0, 15.0),
                    enabled(300.0, 15.0),
                ],
            ];
            for list in changes {
                let mut cf = Crossfeed::new(rate);
                let mut out = src.clone();
                // A change every 997 frames, cycling through the list.
                for (i, block) in out.chunks_mut(2 * 997).enumerate() {
                    if let Some(s) = list.get(i % (list.len() + 2)) {
                        cf.configure(s);
                    }
                    cf.process(block, 2);
                }
                let peak = out.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(peak <= 1.0, "{list:?} @ {rate}: {peak}");
                for f in out.chunks_exact(2) {
                    assert_eq!(f[0], f[1]);
                }
            }
        }
    }

    #[test]
    fn other_layouts_and_switched_off_pass_through() {
        let mut cf = Crossfeed::with_settings(44_100, &CrossfeedPreset::JanMeier.settings());
        for ch in [1usize, 3, 6, 8, 0] {
            let src = white_noise(ch.max(1) * 1000, 0.5, ch as u32);
            let mut buf = src.clone();
            cf.process(&mut buf, ch);
            assert_eq!(buf, src, "{ch} channels");
        }
        let mut off = Crossfeed::with_settings(44_100, &CrossfeedSettings::default());
        assert!(!off.is_active());
        let src = white_noise(2 * 5000, 1.0, 3);
        let mut buf = src.clone();
        off.process(&mut buf, 2);
        assert_eq!(buf, src);
        // A trailing partial frame is left alone.
        let mut odd = vec![0.5f32; 7];
        cf.process(&mut odd, 2);
        assert_eq!(odd[6], 0.5);
        assert_ne!(odd[0], 0.5);
    }

    /// Peak level above ~6 kHz after the first 0.1 s (see the PEQ tests): a step or a
    /// kink in a low tone shows up there.
    fn click_level(x: &[f32], rate: u32) -> f32 {
        let hp = Band::new(
            BandKind::HighPass,
            6000.0,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
        );
        let s = PeqSettings {
            enabled: true,
            preamp_db: 0.0,
            bands: vec![hp; 4],
        };
        let mut eq = ParametricEq::with_settings(rate, &s);
        let mut y = x.to_vec();
        eq.process(&mut y, 2);
        y.iter()
            .skip(2 * rate as usize / 10)
            .fold(0.0, |m, v| m.max(v.abs()))
    }

    #[test]
    fn changes_fade_without_clicks() {
        let rate = 44_100;
        let amp = 0.5f32;
        // 200 Hz on the left, 300 Hz on the right.
        let l = sine(200.0, rate, 0.8, amp, 1);
        let r = sine(300.0, rate, 0.8, amp, 1);
        let src: Vec<f32> = l.iter().zip(&r).flat_map(|(&a, &b)| [a, b]).collect();
        let steps = [
            CrossfeedPreset::Default.settings(),
            CrossfeedPreset::JanMeier.settings(),
            enabled(2000.0, 1.0),
            CrossfeedSettings::default(),
        ];
        let mut cf = Crossfeed::new(rate);
        let mut out = Vec::with_capacity(src.len());
        for (i, block) in src.chunks(2 * 441).enumerate() {
            if i % 15 == 10 {
                if let Some(s) = steps.get(i / 15) {
                    cf.configure(s);
                }
            }
            let mut b = block.to_vec();
            cf.process(&mut b, 2);
            out.extend_from_slice(&b);
        }
        let level = click_level(&out, rate);
        assert!(level < amp * 1e-5, "{level}");
        let step = max_abs_step(&out, 2);
        let natural = 2.0 * std::f32::consts::PI * 300.0 / rate as f32 * amp;
        assert!(step < natural * 1.05, "{step} vs {natural}");
        // Switched off again: bit-identical.
        assert!(!cf.is_active());
        let tail = out.len() - 2 * 4410;
        assert_eq!(out[tail..], src[tail..]);
    }

    #[test]
    fn fades_wait_for_the_incoming_filter_then_take_ten_milliseconds() {
        let rate = 48_000;
        let mut cf = Crossfeed::new(rate);
        cf.configure(&CrossfeedPreset::Default.settings());
        let warmup = cf.warmup;
        // 20 time constants of the 700 Hz pole.
        let expected = (20.0 * 48_000.0 / (2.0 * PI * 700.0)).ceil() as u32;
        assert!(warmup.abs_diff(expected) <= 1, "{warmup} vs {expected}");
        let mut buf = white_noise(2 * (warmup + 479) as usize, 0.5, 2);
        let src = buf.clone();
        cf.process(&mut buf, 2);
        // Dry during the warm-up.
        let w = 2 * warmup as usize;
        assert_eq!(buf[..w], src[..w]);
        assert!(cf.fading);
        let mut one = [0.25f32, -0.25];
        cf.process(&mut one, 2);
        assert!(!cf.fading);
        assert!(cf.is_active());
        // Switching off fades out at once (nothing to warm up).
        cf.configure(&CrossfeedSettings::default());
        assert_eq!(cf.warmup, 0);
        let mut buf = white_noise(2 * 480, 0.5, 3);
        cf.process(&mut buf, 2);
        assert!(!cf.is_active());
    }

    #[test]
    fn a_change_during_a_fade_follows_it() {
        let rate = 44_100;
        let mut cf = Crossfeed::new(rate);
        cf.configure(&CrossfeedPreset::Default.settings());
        let mut buf = white_noise(2 * 100, 0.5, 4);
        cf.process(&mut buf, 2);
        cf.configure(&CrossfeedPreset::JanMeier.settings());
        assert_eq!(
            cf.next,
            Coeffs::design(&CrossfeedPreset::Default.settings(), 44_100.0)
        );
        let mut buf = white_noise(2 * 10_000, 0.5, 5);
        cf.process(&mut buf, 2);
        assert!(!cf.fading);
        let want = Coeffs::design(&CrossfeedPreset::JanMeier.settings(), 44_100.0);
        assert_eq!(cf.cur, want);
        assert_eq!(cf.settings(), CrossfeedPreset::JanMeier.settings());
    }

    #[test]
    fn nan_input_recovers() {
        let mut cf = Crossfeed::with_settings(44_100, &CrossfeedPreset::ChuMoy.settings());
        let mut buf = vec![0.25f32; 2 * 64];
        buf[10] = f32::NAN;
        cf.process(&mut buf, 2);
        let mut next = white_noise(2 * 256, 0.5, 6);
        cf.process(&mut next, 2);
        assert!(next.iter().all(|v| v.is_finite()));
        // Silence decays to exact zeros.
        let mut silence = vec![0.0f32; 2 * 44_100 * 10];
        cf.process(&mut silence, 2);
        let mut probe = vec![0.0f32; 2 * 64];
        cf.process(&mut probe, 2);
        assert!(probe.iter().all(|&v| v == 0.0));
    }

    #[test]
    fn sample_rate_change_redesigns() {
        let s = CrossfeedPreset::Default.settings();
        let mut cf = Crossfeed::with_settings(44_100, &s);
        cf.set_sample_rate(96_000);
        assert_eq!(cf.sample_rate(), 96_000);
        assert_eq!(cf.cur, Coeffs::design(&s, 96_000.0));
        assert!(!cf.fading);
    }

    #[test]
    fn presets_settings_and_serde() {
        assert_eq!(CrossfeedPreset::ALL.len(), 3);
        let d = CrossfeedPreset::Default;
        assert_eq!((d.cutoff_hz(), d.feed_db()), (700.0, 4.5));
        let c = CrossfeedPreset::ChuMoy;
        assert_eq!((c.cutoff_hz(), c.feed_db()), (700.0, 6.0));
        let j = CrossfeedPreset::JanMeier;
        assert_eq!((j.cutoff_hz(), j.feed_db()), (650.0, 9.5));
        for p in CrossfeedPreset::ALL {
            assert_eq!(CrossfeedPreset::matching(&p.settings()), Some(*p));
        }
        assert_eq!(CrossfeedPreset::matching(&enabled(800.0, 4.5)), None);
        assert_eq!(
            CrossfeedPreset::matching(&CrossfeedSettings::default()),
            Some(CrossfeedPreset::Default)
        );
        let wild = CrossfeedSettings {
            enabled: true,
            cutoff_hz: f32::NAN,
            feed_db: 99.0,
        }
        .sanitized();
        assert_eq!(
            (wild.cutoff_hz, wild.feed_db),
            (DEFAULT_CUTOFF_HZ, MAX_FEED_DB)
        );
        assert_eq!(
            enabled(10.0, 0.0).sanitized(),
            enabled(MIN_CUTOFF_HZ, MIN_FEED_DB)
        );
        let s = CrossfeedPreset::JanMeier.settings();
        let text = toml::to_string(&s).expect("toml");
        assert!(text.contains("feed_db = 9.5\n"), "{text}");
        let back: CrossfeedSettings = toml::from_str(&text).expect("parse");
        assert_eq!(back, s);
        let partial: CrossfeedSettings = toml::from_str("enabled = true\n").expect("partial");
        assert_eq!(partial, CrossfeedPreset::Default.settings());
        assert_eq!(
            CrossfeedPreset::parse("Jan_Meier"),
            Some(CrossfeedPreset::JanMeier)
        );
        let mut cf = Crossfeed::new(48_000);
        cf.set_enabled(true);
        assert_eq!(cf.settings(), CrossfeedPreset::Default.settings());
        assert!(cf.is_active());
    }
}
