//! Mains hum and rumble removal (Faz 48): the DSP chain's `dehum` effect.
//!
//! * **Notches** at the mains frequency (50 or 60 Hz) and `harmonics` multiples
//!   above it (1–10, default 5: up to 300/360 Hz), all with the same Q (5–100,
//!   default 30: 1.7 Hz wide at 50 Hz, 10 Hz at 300 Hz). Harmonics above 0.45 of
//!   the sample rate are skipped.
//! * **Rumble filter** (optional, on by default): a 4th-order Butterworth
//!   high-pass (two biquads, Q 0.541 and 1.307) at 20 Hz (10–60 Hz), for turntable
//!   rumble and DC.
//! * **Auto** mains frequency: for the first two seconds of a run nothing is
//!   filtered (apart from the rumble filter) while Goertzel filters compare the
//!   level of the first four harmonics of 50 Hz and of 60 Hz with the level 4 Hz
//!   beside them; a line at least 10 dB above its surroundings and 6 dB stronger
//!   than the other candidate's decides, and the notches fade in. Without a clear
//!   line the next two seconds are examined, and so on; a run that never shows hum
//!   is never notched. The latest decision is kept for the settings window
//!   ([`last_detected`]).
//!
//! The filters are the parametric equalizer's biquads ([`ParametricEq`]: RBJ
//! designs in `f64`, Direct Form I with `f64` state, 10 ms crossfades on every
//! change, NaN and denormal guards, bit-identical bypass), with the Q limit raised
//! for the notches. Zero latency; up to 8 channels (more pass through unchanged);
//! `process` never allocates.

use super::peq::{Band, BandKind, ParametricEq, MAX_BANDS};
use crate::config::settings::config_enum;
use std::sync::atomic::{AtomicU32, Ordering};

/// Harmonics above the fundamental (range and default).
pub const MIN_HARMONICS: u32 = 1;
pub const MAX_HARMONICS: u32 = 10;
pub const DEFAULT_HARMONICS: u32 = 5;
/// Notch Q (range and default).
pub const MIN_Q: f32 = 5.0;
pub const MAX_Q: f32 = 100.0;
pub const DEFAULT_Q: f32 = 30.0;
/// Rumble filter corner (Hz; range and default).
pub const MIN_RUMBLE_HZ: f32 = 10.0;
pub const MAX_RUMBLE_HZ: f32 = 60.0;
pub const DEFAULT_RUMBLE_HZ: f32 = 20.0;
/// Notches stay below this fraction of the sample rate.
const MAX_NOTCH_FRACTION: f64 = 0.45;
/// Q of the two biquads of a 4th-order Butterworth high-pass.
const BUTTERWORTH_4: [f32; 2] = [0.541_196_1, 1.306_563];
/// Auto detection: window length (s), harmonics compared, offset of the
/// neighbouring probes (Hz), line and margin needed (dB).
const DETECT_SECONDS: f64 = 2.0;
const DETECT_HARMONICS: usize = 4;
const PROBE_OFFSET_HZ: f64 = 4.0;
const LINE_DB: f64 = 10.0;
const MARGIN_DB: f64 = 6.0;
const CANDIDATES: [u32; 2] = [50, 60];
const PROBES: usize = CANDIDATES.len() * DETECT_HARMONICS * 3;

config_enum! {
    /// The mains frequency (`dsp.dehum_mains`).
    pub enum Mains {
        /// Found from the first seconds of playback.
        #[default]
        Auto = "auto",
        Hz50 = "50",
        Hz60 = "60",
    }
}

impl Mains {
    /// The fixed frequency (Hz), `None` for auto.
    pub fn hz(self) -> Option<u32> {
        match self {
            Mains::Auto => None,
            Mains::Hz50 => Some(50),
            Mains::Hz60 => Some(60),
        }
    }
}

/// The latest auto detection of any run (0: none yet).
static DETECTED: AtomicU32 = AtomicU32::new(0);

/// The mains frequency the latest auto detection found, if any.
pub fn last_detected() -> Option<u32> {
    match DETECTED.load(Ordering::Relaxed) {
        0 => None,
        hz => Some(hz),
    }
}

/// The hum filter's settings (`[dsp]` `dehum_*`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DehumSettings {
    pub enabled: bool,
    pub mains: Mains,
    /// Notched multiples above the fundamental.
    pub harmonics: u32,
    /// Q of every notch.
    pub q: f32,
    /// The rumble high-pass is on.
    pub rumble: bool,
    pub rumble_hz: f32,
}

impl Default for DehumSettings {
    fn default() -> DehumSettings {
        DehumSettings {
            enabled: false,
            mains: Mains::Auto,
            harmonics: DEFAULT_HARMONICS,
            q: DEFAULT_Q,
            rumble: true,
            rumble_hz: DEFAULT_RUMBLE_HZ,
        }
    }
}

impl DehumSettings {
    /// Every value in range (NaN takes the default).
    pub fn sanitized(&self) -> DehumSettings {
        let fix =
            |v: f32, d: f32, lo: f32, hi: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
        DehumSettings {
            enabled: self.enabled,
            mains: self.mains,
            harmonics: self.harmonics.clamp(MIN_HARMONICS, MAX_HARMONICS),
            q: fix(self.q, DEFAULT_Q, MIN_Q, MAX_Q),
            rumble: self.rumble,
            rumble_hz: fix(
                self.rumble_hz,
                DEFAULT_RUMBLE_HZ,
                MIN_RUMBLE_HZ,
                MAX_RUMBLE_HZ,
            ),
        }
    }
}

/// One Goertzel filter.
#[derive(Clone, Copy, Debug, Default)]
struct Goertzel {
    coeff: f64,
    s1: f64,
    s2: f64,
}

impl Goertzel {
    fn new(freq: f64, rate: f64) -> Goertzel {
        Goertzel {
            coeff: 2.0 * (2.0 * std::f64::consts::PI * freq / rate).cos(),
            s1: 0.0,
            s2: 0.0,
        }
    }

    #[inline]
    fn feed(&mut self, x: f64) {
        let s0 = x + self.coeff * self.s1 - self.s2;
        self.s2 = self.s1;
        self.s1 = s0;
    }

    fn power(&self) -> f64 {
        (self.s1 * self.s1 + self.s2 * self.s2 - self.coeff * self.s1 * self.s2).max(0.0)
    }

    fn clear(&mut self) {
        self.s1 = 0.0;
        self.s2 = 0.0;
    }
}

/// The auto detection of one run.
#[derive(Clone, Debug)]
struct Detector {
    /// Per candidate and harmonic: the line, 4 Hz below, 4 Hz above.
    probes: [Goertzel; PROBES],
    frames: usize,
    window: usize,
    decided: Option<u32>,
}

impl Detector {
    fn new(rate: u32) -> Detector {
        let fs = f64::from(rate);
        let mut probes = [Goertzel::default(); PROBES];
        for (ci, f0) in CANDIDATES.iter().enumerate() {
            for h in 0..DETECT_HARMONICS {
                let f = f64::from(*f0) * (h + 1) as f64;
                let at = (ci * DETECT_HARMONICS + h) * 3;
                probes[at] = Goertzel::new(f, fs);
                probes[at + 1] = Goertzel::new(f - PROBE_OFFSET_HZ, fs);
                probes[at + 2] = Goertzel::new(f + PROBE_OFFSET_HZ, fs);
            }
        }
        Detector {
            probes,
            frames: 0,
            window: (DETECT_SECONDS * fs).round().max(1.0) as usize,
            decided: None,
        }
    }

    fn restart(&mut self) {
        for p in self.probes.iter_mut() {
            p.clear();
        }
        self.frames = 0;
    }

    /// Feeds the channel average of `data`; the decision once there is one.
    fn feed(&mut self, data: &[f32], channels: usize) -> Option<u32> {
        let scale = 1.0 / channels as f64;
        for frame in data.chunks_exact(channels) {
            let x: f64 = frame
                .iter()
                .map(|v| if v.is_finite() { f64::from(*v) } else { 0.0 })
                .sum::<f64>()
                * scale;
            for p in self.probes.iter_mut() {
                p.feed(x);
            }
            self.frames += 1;
            if self.frames >= self.window {
                self.decided = self.decide();
                self.restart();
                if self.decided.is_some() {
                    return self.decided;
                }
            }
        }
        None
    }

    /// The candidate with a clear line, if any: each harmonic's line over its
    /// neighbours (dB), the mean of the two best harmonics (a note near one
    /// harmonic does not hide the others).
    fn decide(&self) -> Option<u32> {
        let floor = 1e-24 * (self.window as f64).powi(2);
        let score = |ci: usize| {
            let mut r = [0.0f64; DETECT_HARMONICS];
            for (h, v) in r.iter_mut().enumerate() {
                let at = (ci * DETECT_HARMONICS + h) * 3;
                let line = self.probes[at].power();
                let side = 0.5 * (self.probes[at + 1].power() + self.probes[at + 2].power());
                *v = 10.0 * ((line + floor) / (side + floor)).log10();
            }
            r.sort_by(|a, b| b.total_cmp(a));
            0.5 * (r[0] + r[1])
        };
        let (a, b) = (score(0), score(1));
        let (best, other, hz) = if a >= b {
            (a, b, CANDIDATES[0])
        } else {
            (b, a, CANDIDATES[1])
        };
        (best >= LINE_DB && best - other >= MARGIN_DB).then_some(hz)
    }
}

/// The hum filter for one run.
#[derive(Clone, Debug)]
pub struct DeHum {
    rate: u32,
    settings: DehumSettings,
    eq: ParametricEq,
    /// The fundamental the notches are at (`None` while auto has not decided).
    applied: Option<u32>,
    detector: Detector,
    detecting: bool,
}

impl DeHum {
    /// A switched-off filter at `rate`.
    pub fn new(rate: u32) -> DeHum {
        let rate = rate.max(1);
        let mut eq = ParametricEq::new(rate);
        eq.set_max_q(MAX_Q);
        DeHum {
            rate,
            settings: DehumSettings::default(),
            eq,
            applied: None,
            detector: Detector::new(rate),
            detecting: false,
        }
    }

    /// A filter already at `settings` (no fade-in).
    pub fn with_settings(rate: u32, settings: &DehumSettings) -> DeHum {
        let mut h = DeHum::new(rate);
        h.configure(settings);
        h.reset();
        h
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// The fundamental notched now (`None`: auto still listening, or none).
    pub fn mains(&self) -> Option<u32> {
        self.applied
    }

    /// Auto mode is still listening.
    pub fn is_detecting(&self) -> bool {
        self.detecting
    }

    /// Takes `settings` (clamped); changes fade over 10 ms. Does not allocate.
    pub fn configure(&mut self, settings: &DehumSettings) {
        let s = settings.sanitized();
        let was_auto = self.settings.mains == Mains::Auto;
        self.settings = s;
        match s.mains.hz() {
            Some(hz) => {
                self.applied = Some(hz);
                self.detecting = false;
            }
            None => {
                if !was_auto || self.applied.is_none() {
                    self.applied = self.detector.decided;
                }
                let was_detecting = self.detecting;
                self.detecting = s.enabled && self.applied.is_none();
                if self.detecting && !was_detecting {
                    self.detector.restart();
                }
            }
        }
        self.retarget();
    }

    /// Changes the sample rate: every filter is designed again and auto detection
    /// starts over (no fade: a new stream).
    pub fn set_sample_rate(&mut self, rate: u32) {
        let rate = rate.max(1);
        if rate == self.rate {
            return;
        }
        self.rate = rate;
        self.eq.set_sample_rate(rate);
        let decided = self.detector.decided;
        self.detector = Detector::new(rate);
        self.detector.decided = decided;
        self.retarget();
        self.eq.reset();
    }

    /// The bands for the current state.
    fn retarget(&mut self) {
        let s = self.settings;
        let mut bands = [Band::default(); MAX_BANDS];
        let mut n = 0;
        let top = MAX_NOTCH_FRACTION * f64::from(self.rate);
        if let Some(f0) = self.applied {
            for k in 1..=s.harmonics + 1 {
                let f = f64::from(f0 * k);
                if f >= top || n >= MAX_BANDS - BUTTERWORTH_4.len() {
                    break;
                }
                bands[n] = Band::new(BandKind::Notch, f as f32, 0.0, s.q);
                n += 1;
            }
        }
        if s.rumble {
            for q in BUTTERWORTH_4 {
                bands[n] = Band::new(BandKind::HighPass, s.rumble_hz, 0.0, q);
                n += 1;
            }
        }
        // Switching on: the bands first (still bypassed), then fade in; switching
        // off: fade out first.
        if s.enabled {
            self.eq.set_bands(&bands[..n]);
            self.eq.set_enabled(true);
        } else {
            self.eq.set_enabled(false);
            self.eq.set_bands(&bands[..n]);
        }
    }

    /// True while `process` changes the samples or auto mode listens; a chain may
    /// drop the stage once false.
    pub fn is_active(&self) -> bool {
        self.eq.is_active() || self.detecting
    }

    /// Filters `data` (interleaved, `channels` channels) in place. Never allocates.
    pub fn process(&mut self, data: &mut [f32], channels: usize) {
        if channels == 0 {
            return;
        }
        if self.detecting {
            if let Some(hz) = self.detector.feed(data, channels) {
                DETECTED.store(hz, Ordering::Relaxed);
                self.applied = Some(hz);
                self.detecting = false;
                self.retarget();
            }
        }
        self.eq.process(data, channels);
    }

    /// Clears the filter history and ends fades (seek, new track); an undecided
    /// detection starts its window again.
    pub fn reset(&mut self) {
        self.eq.reset();
        if self.detecting {
            self.detector.restart();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{channel, goertzel_power, music_like};
    use std::f64::consts::PI;

    /// `amp` at `f0` and each of `harmonics` multiples (phases spread).
    fn hum(rate: u32, secs: f32, f0: f64, harmonics: usize, amp: f32) -> Vec<f32> {
        let n = (f64::from(secs) * f64::from(rate)) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / f64::from(rate);
                (1..=harmonics + 1)
                    .map(|k| {
                        let a = f64::from(amp) / (k as f64).sqrt();
                        a * (2.0 * PI * f0 * k as f64 * t + 0.4 * k as f64).sin()
                    })
                    .sum::<f64>() as f32
            })
            .collect()
    }

    fn tone(rate: u32, secs: f32, f: f64, amp: f32) -> Vec<f32> {
        let n = (f64::from(secs) * f64::from(rate)) as usize;
        (0..n)
            .map(|i| (f64::from(amp) * (2.0 * PI * f * i as f64 / f64::from(rate)).sin()) as f32)
            .collect()
    }

    fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
        a.iter().zip(b).map(|(x, y)| x + y).collect()
    }

    fn on(mains: Mains) -> DehumSettings {
        DehumSettings {
            enabled: true,
            mains,
            ..DehumSettings::default()
        }
    }

    fn db(p: f32, q: f32) -> f64 {
        10.0 * (f64::from(p.max(1e-30)) / f64::from(q.max(1e-30))).log10()
    }

    /// Output over input power (dB) at `f` over the last `tail` samples.
    fn change_db(x: &[f32], y: &[f32], rate: u32, f: f32, tail: usize) -> f64 {
        let (a, b) = (&x[x.len() - tail..], &y[y.len() - tail..]);
        db(
            goertzel_power(b, rate as f32, f),
            goertzel_power(a, rate as f32, f),
        )
    }

    #[test]
    fn the_notches_take_out_the_hum_and_leave_the_music() {
        for (rate, f0) in [(44_100, 50.0), (48_000, 60.0), (96_000, 50.0)] {
            let x = add(&hum(rate, 4.0, f0, 5, 0.05), &tone(rate, 4.0, 1000.0, 0.3));
            let mains = if f0 == 50.0 { Mains::Hz50 } else { Mains::Hz60 };
            let mut h = DeHum::with_settings(rate, &on(mains));
            assert_eq!(h.mains(), Some(f0 as u32));
            let mut y = x.clone();
            for piece in y.chunks_mut(1000) {
                h.process(piece, 1);
            }
            let tail = 2 * rate as usize;
            for k in 1..=6 {
                let f = (f0 * k as f64) as f32;
                let d = change_db(&x, &y, rate, f, tail);
                assert!(d <= -40.0, "{rate} Hz: {f} Hz only {d:.1} dB");
            }
            let d = change_db(&x, &y, rate, 1000.0, tail);
            assert!(d.abs() < 0.1, "{rate} Hz: 1 kHz changed {d:.3} dB");
        }
    }

    #[test]
    fn every_harmonic_count_and_q_holds_the_limits() {
        let rate = 44_100;
        for harmonics in [MIN_HARMONICS, 3, MAX_HARMONICS] {
            for q in [MIN_Q, DEFAULT_Q, MAX_Q] {
                let s = DehumSettings {
                    harmonics,
                    q,
                    ..on(Mains::Hz60)
                };
                let x = add(
                    &hum(rate, 5.0, 60.0, harmonics as usize, 0.03),
                    &tone(rate, 5.0, 1000.0, 0.3),
                );
                let mut h = DeHum::with_settings(rate, &s);
                let mut y = x.clone();
                h.process(&mut y, 1);
                let tail = 2 * rate as usize;
                for k in 1..=harmonics + 1 {
                    let d = change_db(&x, &y, rate, (60 * k) as f32, tail);
                    assert!(d <= -40.0, "{harmonics} × Q {q}: {} Hz {d:.1} dB", 60 * k);
                }
                if q >= DEFAULT_Q && harmonics <= DEFAULT_HARMONICS {
                    let d = change_db(&x, &y, rate, 1000.0, tail);
                    assert!(d.abs() < 0.1, "{harmonics} × Q {q}: 1 kHz {d:.3} dB");
                }
            }
        }
    }

    #[test]
    fn auto_finds_the_mains_frequency() {
        let rate = 44_100;
        let music = music_like(rate, 5.0, 2, 4);
        for f0 in [50.0, 60.0] {
            let h1 = hum(rate, 5.0, f0, 5, 0.004);
            let mut x = music.clone();
            for (i, v) in x.iter_mut().enumerate() {
                *v += h1[i / 2];
            }
            let mut h = DeHum::with_settings(rate, &on(Mains::Auto));
            assert!(h.is_detecting() && h.mains().is_none());
            let mut y = x.clone();
            for piece in y.chunks_mut(2 * 2048) {
                h.process(piece, 2);
            }
            assert_eq!(h.mains(), Some(f0 as u32), "{f0} Hz");
            assert!(!h.is_detecting());
            assert!(last_detected().is_some());
            // Notched after the decision.
            let (xs, ys) = (channel(&x, 2, 0), channel(&y, 2, 0));
            let d = change_db(&xs, &ys, rate, (2.0 * f0) as f32, rate as usize);
            assert!(d < -20.0, "{f0}: {d:.1} dB");
        }
        // No hum: nothing decided, nothing filtered (rumble filter off).
        let s = DehumSettings {
            rumble: false,
            ..on(Mains::Auto)
        };
        let mut h = DeHum::with_settings(rate, &s);
        let mut y = music.clone();
        h.process(&mut y, 2);
        assert_eq!(h.mains(), None);
        assert!(h.is_active(), "still listening");
        assert!(y
            .iter()
            .zip(&music)
            .all(|(a, b)| a.to_bits() == b.to_bits()));
        // A manual frequency stops listening; auto again keeps the old decision.
        let mut h = DeHum::with_settings(rate, &on(Mains::Auto));
        h.configure(&on(Mains::Hz60));
        assert_eq!((h.mains(), h.is_detecting()), (Some(60), false));
        h.configure(&on(Mains::Auto));
        assert!(h.is_detecting(), "nothing decided yet");
    }

    #[test]
    fn the_rumble_filter_and_rate_changes() {
        let rate = 48_000;
        let x = add(&tone(rate, 3.0, 8.0, 0.3), &tone(rate, 3.0, 1000.0, 0.3));
        let s = DehumSettings {
            rumble: true,
            ..on(Mains::Hz50)
        };
        let mut h = DeHum::with_settings(rate, &s);
        let mut y = x.clone();
        h.process(&mut y, 1);
        let tail = rate as usize * 2;
        assert!(change_db(&x, &y, rate, 8.0, tail) < -25.0);
        assert!(change_db(&x, &y, rate, 1000.0, tail).abs() < 0.1);
        // The same filter moved to 192 kHz is designed again.
        h.set_sample_rate(192_000);
        assert_eq!(h.sample_rate(), 192_000);
        let x = add(
            &hum(192_000, 3.0, 50.0, 5, 0.05),
            &tone(192_000, 3.0, 1000.0, 0.3),
        );
        let mut y = x.clone();
        h.process(&mut y, 1);
        for k in 1..=6 {
            let d = change_db(&x, &y, 192_000, 50.0 * k as f32, 192_000);
            assert!(d <= -40.0, "192 kHz: {} Hz {d:.1} dB", 50 * k);
        }
        assert!(change_db(&x, &y, 192_000, 1000.0, 192_000).abs() < 0.1);
    }

    #[test]
    fn off_is_bit_identical_and_channels_are_filtered_alike() {
        let rate = 44_100;
        let one = add(&hum(rate, 3.0, 50.0, 5, 0.05), &tone(rate, 3.0, 440.0, 0.2));
        let ch = 6;
        let x: Vec<f32> = one
            .iter()
            .flat_map(|v| std::iter::repeat_n(*v, ch))
            .collect();
        let mut h = DeHum::with_settings(rate, &on(Mains::Hz50));
        let mut y = x.clone();
        for piece in y.chunks_mut(ch * 512) {
            h.process(piece, ch);
        }
        for c in 0..ch {
            let ys = channel(&y, ch, c);
            assert!(change_db(&one, &ys, rate, 100.0, rate as usize) < -40.0);
            assert_eq!(ys, channel(&y, ch, 0));
        }
        // Switched off: fades out, then leaves the samples untouched.
        h.configure(&DehumSettings::default());
        let mut z = x.clone();
        h.process(&mut z[..ch * 2048], ch);
        assert!(!h.is_active());
        let mut w = x.clone();
        h.process(&mut w, ch);
        assert!(w.iter().zip(&x).all(|(a, b)| a.to_bits() == b.to_bits()));
        // Values out of range are clamped.
        let wild = DehumSettings {
            harmonics: 40,
            q: f32::NAN,
            rumble_hz: 2.0,
            ..DehumSettings::default()
        }
        .sanitized();
        assert_eq!(
            (wild.harmonics, wild.q, wild.rumble_hz),
            (10, DEFAULT_Q, 10.0)
        );
        assert_eq!(Mains::parse("60"), Some(Mains::Hz60));
        assert_eq!(Mains::Auto.hz(), None);
    }
}
