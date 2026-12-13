//! Gain utilities for the playback chain (README §8.1): dB conversions, the volume
//! slider's dB curve, a de-zippered volume stage, the pause/stop/skip fader, the
//! equal-power crossfade and the ReplayGain scale factor.
//!
//! All audio is interleaved `f32`. The `process` methods never allocate; a trailing
//! partial frame (when `buf.len()` is not a multiple of the channel count) is treated
//! as a frame of its own.

use std::f64::consts::FRAC_PI_2;

/// Lowest non-muted volume (README §8.1: −60…0 dB; slider position 0 = mute).
pub const VOLUME_MIN_DB: f32 = -60.0;
/// Length of the volume ramp used by the engine (README §8.1: "10 ms rampa").
pub const VOLUME_RAMP_MS: f32 = 10.0;
/// Default pause/stop fade (README §8.1; adjustable 0–500 ms).
pub const DEFAULT_FADE_MS: u32 = 150;
/// Upper end of the pause/stop fade setting.
pub const MAX_FADE_MS: u32 = 500;
/// Short fade used when the user skips tracks manually (README §8.1).
pub const SKIP_FADE_MS: u32 = 100;
/// Lower end of the ReplayGain preamp settings (README §8.1: −15…+15 dB).
pub const RG_PREAMP_MIN_DB: f32 = -15.0;
/// Upper end of the ReplayGain preamp settings.
pub const RG_PREAMP_MAX_DB: f32 = 15.0;

/// Decibels to a linear amplitude factor. `-inf` and NaN give 0.0 (silence) and
/// exactly 0 dB gives exactly 1.0.
pub fn db_to_lin(db: f32) -> f32 {
    if db == 0.0 {
        1.0
    } else if db.is_nan() || db == f32::NEG_INFINITY {
        0.0
    } else {
        10f64.powf(f64::from(db) / 20.0) as f32
    }
}

/// Linear amplitude factor to decibels. Zero, negative and NaN factors give `-inf`;
/// exactly 1.0 gives exactly 0 dB.
pub fn lin_to_db(lin: f32) -> f32 {
    if lin == 1.0 {
        0.0
    } else if lin.is_nan() || lin <= 0.0 {
        f32::NEG_INFINITY
    } else {
        (20.0 * f64::from(lin).log10()) as f32
    }
}

/// Volume slider position (0..=1) to dB on the slider's dB curve (README §7.3, §8.1).
///
/// `db = 40 · log10(pos)`, floored at [`VOLUME_MIN_DB`]: position 1 is 0 dB, 0.5 is
/// about −12 dB, 0.1 is −40 dB and every position at or below 10^-1.5 ≈ 0.0316 (but
/// above zero) is −60 dB. Position 0 (and NaN) is mute, returned as `f32::NEG_INFINITY`.
/// Positions above 1 are treated as 1.
pub fn slider_to_db(pos: f32) -> f32 {
    if pos.is_nan() || pos <= 0.0 {
        return f32::NEG_INFINITY;
    }
    if pos >= 1.0 {
        return 0.0;
    }
    ((40.0 * f64::from(pos).log10()) as f32).max(VOLUME_MIN_DB)
}

/// Inverse of [`slider_to_db`]: `pos = 10^(db / 40)`. `-inf`/NaN (mute) give 0;
/// finite values are clamped to −60…0 dB first, so −60 dB and anything quieter map to
/// ≈ 0.0316, the lowest non-muted position.
pub fn db_to_slider(db: f32) -> f32 {
    if db.is_nan() || db == f32::NEG_INFINITY {
        return 0.0;
    }
    if db >= 0.0 {
        return 1.0;
    }
    10f64.powf(f64::from(db.max(VOLUME_MIN_DB)) / 40.0) as f32
}

/// Tooltip text of the volume slider (README §7.3): `"Volume: -2.9 dB"`, one decimal,
/// or `"Volume: muted"` for `-inf`/NaN. Never prints "-0.0".
pub fn format_volume_tooltip(db: f32) -> String {
    if db.is_nan() || db == f32::NEG_INFINITY {
        return "Volume: muted".to_string();
    }
    let rounded = (db * 10.0).round() / 10.0;
    let shown = if rounded == 0.0 { 0.0 } else { rounded };
    format!("Volume: {shown:.1} dB")
}

/// Volume stage: moves linearly (in amplitude) toward the target gain over a fixed
/// ramp (10 ms in the engine) so that volume changes never click.
#[derive(Clone, Debug)]
pub struct VolumeRamp {
    sample_rate: u32,
    channels: usize,
    ramp_ms: f32,
    current: f32,
    target: f32,
    step: f32,
    remaining: u32,
}

impl VolumeRamp {
    /// A unity-gain stage. `ramp_ms` is the time a gain change takes (clamped ≥ 0).
    pub fn new(sample_rate: u32, channels: usize, ramp_ms: f32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            ramp_ms: if ramp_ms.is_finite() {
                ramp_ms.max(0.0)
            } else {
                VOLUME_RAMP_MS
            },
            current: 1.0,
            target: 1.0,
            step: 0.0,
            remaining: 0,
        }
    }

    /// Changes the stream format; a ramp in progress restarts toward the same target.
    pub fn set_format(&mut self, sample_rate: u32, channels: usize) {
        self.sample_rate = sample_rate.max(1);
        self.channels = channels.max(1);
        if self.remaining > 0 {
            self.start_ramp();
        }
    }

    /// Ramps toward `db` (`-inf` = mute) over the configured ramp time.
    pub fn set_target_db(&mut self, db: f32) {
        self.target = db_to_lin(db);
        self.start_ramp();
    }

    /// Jumps to `db` without a ramp (use when no audio is playing, e.g. at start-up).
    pub fn set_immediate_db(&mut self, db: f32) {
        let g = db_to_lin(db);
        self.current = g;
        self.target = g;
        self.step = 0.0;
        self.remaining = 0;
    }

    /// True when the stage is exactly 0 dB and not ramping, i.e. `process` is a no-op
    /// (bit-perfect path).
    pub fn is_unity(&self) -> bool {
        self.remaining == 0 && self.current == 1.0
    }

    /// The linear gain that will be applied to the next frame (before its ramp step).
    pub fn gain(&self) -> f32 {
        self.current
    }

    /// Applies the gain in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        if self.remaining == 0 {
            let g = self.current;
            if g == 1.0 {
                return;
            }
            if g == 0.0 {
                buf.fill(0.0);
                return;
            }
            for s in buf.iter_mut() {
                *s *= g;
            }
            return;
        }
        for frame in buf.chunks_mut(self.channels) {
            if self.remaining > 0 {
                self.remaining -= 1;
                self.current = if self.remaining == 0 {
                    self.target
                } else {
                    self.current + self.step
                };
            }
            let g = self.current;
            for s in frame.iter_mut() {
                *s *= g;
            }
        }
    }

    fn start_ramp(&mut self) {
        let frames = (f64::from(self.ramp_ms) * 0.001 * f64::from(self.sample_rate)).round() as u32;
        if frames == 0 || self.current == self.target {
            self.current = self.target;
            self.step = 0.0;
            self.remaining = 0;
            return;
        }
        self.remaining = frames;
        self.step = (self.target - self.current) / frames as f32;
    }
}

/// State of a [`Fader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FadeState {
    /// Full level; `process` leaves the audio untouched.
    Idle,
    /// Rising toward full level.
    FadingIn,
    /// Falling toward silence.
    FadingOut,
    /// Fade-out finished; `process` writes zeros.
    Silent,
}

/// Pause/stop fade (README §8.1: default 150 ms, 0–500 ms) and the 100 ms manual-skip
/// fade. The gain follows a smoothstep curve (zero slope at both ends) of a position
/// that moves at a constant rate, so reversing a fade half-way continues from the
/// current level without a jump. A fade-in from a fresh (Idle) fader does nothing:
/// call [`Fader::set_silent`] (or `fade_out(0)`) first.
#[derive(Clone, Debug)]
pub struct Fader {
    sample_rate: u32,
    channels: usize,
    state: FadeState,
    pos: f64,
    step: f64,
}

impl Fader {
    /// A fader at full level (Idle).
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
            state: FadeState::Idle,
            pos: 1.0,
            step: 0.0,
        }
    }

    /// Changes the stream format, keeping the remaining fade time.
    pub fn set_format(&mut self, sample_rate: u32, channels: usize) {
        let sample_rate = sample_rate.max(1);
        self.step *= f64::from(self.sample_rate) / f64::from(sample_rate);
        self.sample_rate = sample_rate;
        self.channels = channels.max(1);
    }

    /// Fades up to full level; a full 0 → 1 sweep takes `ms` (0 = instantly).
    pub fn fade_in(&mut self, ms: u32) {
        if ms == 0 {
            self.pos = 1.0;
            self.state = FadeState::Idle;
            return;
        }
        if self.state == FadeState::Idle {
            return;
        }
        self.step = self.step_for(ms);
        self.state = FadeState::FadingIn;
    }

    /// Fades down to silence; a full 1 → 0 sweep takes `ms` (0 = instantly).
    pub fn fade_out(&mut self, ms: u32) {
        if ms == 0 {
            self.pos = 0.0;
            self.state = FadeState::Silent;
            return;
        }
        if self.state == FadeState::Silent {
            return;
        }
        self.step = self.step_for(ms);
        self.state = FadeState::FadingOut;
    }

    /// Jumps to silence (same as `fade_out(0)`).
    pub fn set_silent(&mut self) {
        self.fade_out(0);
    }

    /// Jumps back to full level (same as `fade_in(0)`).
    pub fn reset(&mut self) {
        self.fade_in(0);
    }

    /// Current state.
    pub fn state(&self) -> FadeState {
        self.state
    }

    /// Current linear gain (0..=1).
    pub fn gain(&self) -> f32 {
        smoothstep(self.pos) as f32
    }

    /// Applies the fade in place. Idle leaves the buffer bit-identical; Silent zeroes it.
    pub fn process(&mut self, buf: &mut [f32]) {
        match self.state {
            FadeState::Idle => return,
            FadeState::Silent => {
                buf.fill(0.0);
                return;
            }
            FadeState::FadingIn | FadeState::FadingOut => {}
        }
        for frame in buf.chunks_mut(self.channels) {
            match self.state {
                FadeState::Idle => continue,
                FadeState::Silent => {
                    frame.fill(0.0);
                    continue;
                }
                FadeState::FadingIn => {
                    self.pos += self.step;
                    if self.pos >= 1.0 {
                        self.pos = 1.0;
                        self.state = FadeState::Idle;
                    }
                }
                FadeState::FadingOut => {
                    self.pos -= self.step;
                    if self.pos <= 0.0 {
                        self.pos = 0.0;
                        self.state = FadeState::Silent;
                    }
                }
            }
            let g = smoothstep(self.pos) as f32;
            for s in frame.iter_mut() {
                *s *= g;
            }
        }
    }

    fn step_for(&self, ms: u32) -> f64 {
        let frames = (f64::from(ms) * 0.001 * f64::from(self.sample_rate))
            .round()
            .max(1.0);
        1.0 / frames
    }
}

fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Equal-power crossfade. `out` holds the outgoing track's interleaved samples and is
/// overwritten with `out · cos(θ) + incoming · sin(θ)`, where `θ = π/2 · frame /
/// total_frames` and `frame = start_frame + i` is the position of the i-th frame of
/// `out` within the whole crossfade. Successive calls with advancing `start_frame`
/// therefore produce one continuous fade. Frames at or past `total_frames` (or with
/// `total_frames == 0`) are pure `incoming`; samples missing from a short `incoming`
/// count as silence.
pub fn crossfade_into(
    out: &mut [f32],
    incoming: &[f32],
    channels: usize,
    start_frame: u64,
    total_frames: u64,
) {
    let channels = channels.max(1);
    let mut inc = incoming.iter();
    for (i, frame) in out.chunks_mut(channels).enumerate() {
        let pos = start_frame.saturating_add(i as u64);
        let (g_out, g_in) = if total_frames == 0 || pos >= total_frames {
            (0.0, 1.0)
        } else {
            let theta = FRAC_PI_2 * pos as f64 / total_frames as f64;
            (theta.cos(), theta.sin())
        };
        for s in frame.iter_mut() {
            let x = inc.next().copied().unwrap_or(0.0);
            *s = (f64::from(*s) * g_out + f64::from(x) * g_in) as f32;
        }
    }
}

/// Inputs of [`replaygain_scale`]; `gain_db`/`peak` come from the track or album tags
/// selected by the ReplayGain mode (README §8.1).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReplayGainParams {
    /// `REPLAYGAIN_*_GAIN` in dB, `None` when the file is untagged.
    pub gain_db: Option<f32>,
    /// `REPLAYGAIN_*_PEAK` as a linear sample peak (1.0 = full scale).
    pub peak: Option<f32>,
    /// Preamp for tagged files (−15…+15 dB).
    pub preamp_db: f32,
    /// Preamp for untagged files (−15…+15 dB).
    pub untagged_preamp_db: f32,
    /// Limit the scale so that `peak · scale ≤ 1`.
    pub prevent_clipping: bool,
}

/// Linear ReplayGain scale (README §8.1): tagged files get `gain + preamp`, untagged
/// files only the untagged preamp. Preamps are clamped to ±15 dB (the settings range);
/// a non-finite gain counts as untagged. With clipping prevention and a positive
/// finite peak the scale is limited to `1 / peak`.
pub fn replaygain_scale(p: &ReplayGainParams) -> f32 {
    let preamp = |db: f32| {
        if db.is_finite() {
            db.clamp(RG_PREAMP_MIN_DB, RG_PREAMP_MAX_DB)
        } else {
            0.0
        }
    };
    let db = match p.gain_db.filter(|g| g.is_finite()) {
        Some(gain) => gain + preamp(p.preamp_db),
        None => preamp(p.untagged_preamp_db),
    };
    let mut scale = db_to_lin(db);
    if p.prevent_clipping {
        if let Some(peak) = p.peak.filter(|pk| pk.is_finite() && *pk > 0.0) {
            scale = scale.min(1.0 / peak);
        }
    }
    scale
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, tol: f32) -> bool {
        (a - b).abs() <= tol
    }

    #[test]
    fn db_lin_conversions() {
        assert_eq!(db_to_lin(0.0), 1.0);
        assert_eq!(db_to_lin(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_lin(f32::NAN), 0.0);
        assert!(close(db_to_lin(-6.0206), 0.5, 1e-5));
        assert!(close(db_to_lin(20.0), 10.0, 1e-5));
        assert_eq!(lin_to_db(1.0), 0.0);
        assert_eq!(lin_to_db(0.0), f32::NEG_INFINITY);
        assert_eq!(lin_to_db(-1.0), f32::NEG_INFINITY);
        assert!(close(lin_to_db(0.5), -6.0206, 1e-4));
        for db in [-60.0f32, -12.5, -0.1, 3.0, 12.0] {
            assert!(close(lin_to_db(db_to_lin(db)), db, 1e-4));
        }
    }

    #[test]
    fn slider_curve() {
        assert_eq!(slider_to_db(0.0), f32::NEG_INFINITY);
        assert_eq!(slider_to_db(-0.5), f32::NEG_INFINITY);
        assert_eq!(slider_to_db(f32::NAN), f32::NEG_INFINITY);
        assert_eq!(slider_to_db(1.0), 0.0);
        assert_eq!(slider_to_db(1.5), 0.0);
        assert!(close(slider_to_db(0.5), -12.0412, 1e-3));
        assert!(close(slider_to_db(0.1), -40.0, 1e-3));
        assert_eq!(slider_to_db(0.01), VOLUME_MIN_DB);
        assert_eq!(slider_to_db(1e-6), VOLUME_MIN_DB);
        // Monotonic over the whole range.
        let mut last = f32::NEG_INFINITY;
        for i in 1..=1000 {
            let db = slider_to_db(i as f32 / 1000.0);
            assert!(db >= last);
            last = db;
        }
    }

    #[test]
    fn slider_inverse() {
        assert_eq!(db_to_slider(f32::NEG_INFINITY), 0.0);
        assert_eq!(db_to_slider(0.0), 1.0);
        assert_eq!(db_to_slider(6.0), 1.0);
        assert!(close(db_to_slider(-60.0), 0.031_622_8, 1e-6));
        assert!(close(db_to_slider(-90.0), 0.031_622_8, 1e-6));
        for db in [-60.0f32, -40.0, -12.0, -2.9, -0.5] {
            assert!(close(slider_to_db(db_to_slider(db)), db, 1e-3));
        }
        for pos in [0.05f32, 0.2, 0.5, 0.9, 1.0] {
            assert!(close(db_to_slider(slider_to_db(pos)), pos, 1e-5));
        }
    }

    #[test]
    fn tooltip_text() {
        assert_eq!(format_volume_tooltip(-2.9), "Volume: -2.9 dB");
        assert_eq!(format_volume_tooltip(-2.94), "Volume: -2.9 dB");
        assert_eq!(format_volume_tooltip(0.0), "Volume: 0.0 dB");
        assert_eq!(format_volume_tooltip(-0.04), "Volume: 0.0 dB");
        assert_eq!(format_volume_tooltip(-60.0), "Volume: -60.0 dB");
        assert_eq!(format_volume_tooltip(f32::NEG_INFINITY), "Volume: muted");
        assert_eq!(format_volume_tooltip(slider_to_db(0.0)), "Volume: muted");
    }

    #[test]
    fn volume_ramp_unity_is_bit_exact() {
        let mut v = VolumeRamp::new(44_100, 2, VOLUME_RAMP_MS);
        assert!(v.is_unity());
        let src: Vec<f32> = (0..1000)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 51.0)
            .collect();
        let mut buf = src.clone();
        v.process(&mut buf);
        assert_eq!(buf, src);
        v.set_target_db(0.0);
        assert!(v.is_unity());
    }

    #[test]
    fn volume_ramp_reaches_target_in_10_ms() {
        let rate = 48_000;
        let mut v = VolumeRamp::new(rate, 2, 10.0);
        v.set_target_db(-6.0206);
        assert!(!v.is_unity());
        let frames = 480; // 10 ms
        let mut buf = vec![1.0f32; (frames + 100) * 2];
        v.process(&mut buf);
        let target = db_to_lin(-6.0206);
        // Strictly decreasing during the ramp, both channels identical.
        for i in 1..frames {
            assert!(buf[i * 2] < buf[(i - 1) * 2]);
            assert_eq!(buf[i * 2], buf[i * 2 + 1]);
        }
        assert!(buf[0] < 1.0 && buf[0] > 0.99);
        // Exactly at the target from the last ramp frame on.
        for i in frames - 1..frames + 100 {
            assert_eq!(buf[i * 2], target);
        }
        assert!(close(v.gain(), 0.5, 1e-5));
        // Per-frame change never exceeds the ramp slope.
        let max_step = buf
            .chunks_exact(2)
            .zip(buf.chunks_exact(2).skip(1))
            .map(|(a, b)| (a[0] - b[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step <= 0.5 / frames as f32 * 1.01);
    }

    #[test]
    fn volume_immediate_mute_and_format_change() {
        let mut v = VolumeRamp::new(44_100, 1, 10.0);
        v.set_immediate_db(f32::NEG_INFINITY);
        let mut buf = vec![0.7f32; 64];
        v.process(&mut buf);
        assert!(buf.iter().all(|&s| s == 0.0));
        v.set_immediate_db(-20.0);
        let mut buf = vec![1.0f32; 4];
        v.process(&mut buf);
        assert!(buf.iter().all(|&s| close(s, 0.1, 1e-6)));
        // A ramp restarted by a format change still ends exactly on target.
        v.set_target_db(0.0);
        let mut buf = vec![1.0f32; 100];
        v.process(&mut buf);
        v.set_format(96_000, 2);
        let mut buf = vec![1.0f32; 2 * 960];
        v.process(&mut buf);
        assert!(v.is_unity());
        assert_eq!(buf[buf.len() - 1], 1.0);
        // Zero-length ramps switch instantly.
        let mut v = VolumeRamp::new(44_100, 1, 0.0);
        v.set_target_db(-6.0206);
        assert!(close(v.gain(), 0.5, 1e-5));
    }

    #[test]
    fn fader_fade_out_then_silent() {
        let rate = 44_100;
        let mut f = Fader::new(rate, 2);
        assert_eq!(f.state(), FadeState::Idle);
        let src = vec![0.5f32; 2 * 10_000];
        let mut buf = src.clone();
        f.process(&mut buf);
        assert_eq!(buf, src, "Idle must be bit-identical");

        f.fade_out(DEFAULT_FADE_MS);
        assert_eq!(f.state(), FadeState::FadingOut);
        let frames = (rate as usize * 150) / 1000; // 6615
        let mut buf = vec![1.0f32; 2 * (frames + 500)];
        f.process(&mut buf);
        assert_eq!(f.state(), FadeState::Silent);
        for i in 1..frames {
            assert!(buf[i * 2] <= buf[(i - 1) * 2]);
            assert_eq!(buf[i * 2], buf[i * 2 + 1]);
        }
        assert!(buf[0] > 0.999);
        assert!(buf[frames / 2 * 2] > 0.45 && buf[frames / 2 * 2] < 0.55);
        assert!(buf[(frames - 1) * 2..].iter().all(|&s| s < 1e-6));
        assert!(buf[frames * 2..].iter().all(|&s| s == 0.0));
        // Silent keeps writing zeros.
        let mut buf = vec![1.0f32; 64];
        f.process(&mut buf);
        assert!(buf.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn fader_fade_in_and_instant_switches() {
        let mut f = Fader::new(48_000, 1);
        f.fade_in(150); // already at full level
        assert_eq!(f.state(), FadeState::Idle);
        f.fade_out(0);
        assert_eq!(f.state(), FadeState::Silent);
        f.fade_in(SKIP_FADE_MS);
        assert_eq!(f.state(), FadeState::FadingIn);
        let mut buf = vec![1.0f32; 4800 + 100];
        f.process(&mut buf);
        assert_eq!(f.state(), FadeState::Idle);
        assert!(buf[0] < 1e-5);
        for w in buf.windows(2).take(4800) {
            assert!(w[1] >= w[0]);
        }
        assert!(buf[4800..].iter().all(|&s| s == 1.0));
        f.fade_out(0);
        f.fade_in(0);
        assert_eq!(f.state(), FadeState::Idle);
        assert_eq!(f.gain(), 1.0);
    }

    #[test]
    fn fader_reversal_is_continuous() {
        let mut f = Fader::new(48_000, 1);
        f.fade_out(100);
        let mut a = vec![1.0f32; 1200]; // a quarter of the fade
        f.process(&mut a);
        let level = f.gain();
        assert!(level > 0.5 && level < 1.0);
        f.fade_in(100);
        let mut b = vec![1.0f32; 10];
        f.process(&mut b);
        // No jump at the reversal point.
        assert!((b[0] - a[a.len() - 1]).abs() < 1e-3);
        assert!(b[9] > b[0]);
    }

    #[test]
    fn crossfade_equal_power() {
        let total = 1000u64;
        let mut out_only = vec![1.0f32; 2 * 1000];
        crossfade_into(&mut out_only, &[0.0; 2000], 2, 0, total);
        let mut in_only = vec![0.0f32; 2 * 1000];
        crossfade_into(&mut in_only, &[1.0; 2000], 2, 0, total);
        assert_eq!(out_only[0], 1.0);
        assert_eq!(in_only[0], 0.0);
        for (go, gi) in out_only.iter().zip(&in_only) {
            assert!(close(go * go + gi * gi, 1.0, 1e-5));
        }
        // Midpoint: both at -3 dB.
        assert!(close(out_only[1000], std::f32::consts::FRAC_1_SQRT_2, 1e-3));
        assert!(close(in_only[1000], std::f32::consts::FRAC_1_SQRT_2, 1e-3));
        // Outgoing gain decreases monotonically.
        for w in out_only.chunks_exact(2).collect::<Vec<_>>().windows(2) {
            assert!(w[1][0] <= w[0][0]);
        }
    }

    #[test]
    fn crossfade_chunked_matches_whole() {
        let a: Vec<f32> = (0..2000).map(|i| (i as f32 * 0.01).sin()).collect();
        let b: Vec<f32> = (0..2000).map(|i| (i as f32 * 0.023).cos()).collect();
        let mut whole = a.clone();
        crossfade_into(&mut whole, &b, 2, 0, 1000);
        let mut chunked = a.clone();
        for (k, (o, inc)) in chunked.chunks_mut(256).zip(b.chunks(256)).enumerate() {
            crossfade_into(o, inc, 2, (k * 128) as u64, 1000);
        }
        assert_eq!(whole, chunked);
    }

    #[test]
    fn crossfade_edges() {
        // Past the end and zero length: pure incoming.
        let mut out = vec![1.0f32; 4];
        crossfade_into(&mut out, &[0.25; 4], 2, 10, 10);
        assert_eq!(out, vec![0.25; 4]);
        let mut out = vec![1.0f32; 4];
        crossfade_into(&mut out, &[0.5; 4], 2, 0, 0);
        assert_eq!(out, vec![0.5; 4]);
        // Short incoming counts as silence.
        let mut out = vec![1.0f32; 4];
        crossfade_into(&mut out, &[], 2, 0, 4);
        assert_eq!(out[0], 1.0);
        assert!(out[2] < 1.0);
    }

    #[test]
    fn replaygain_rules() {
        let tagged = ReplayGainParams {
            gain_db: Some(-6.53),
            peak: Some(0.988_123),
            preamp_db: 0.0,
            untagged_preamp_db: -3.0,
            prevent_clipping: true,
        };
        assert!(close(replaygain_scale(&tagged), db_to_lin(-6.53), 1e-6));
        let with_preamp = ReplayGainParams {
            preamp_db: 3.0,
            ..tagged
        };
        assert!(close(
            replaygain_scale(&with_preamp),
            db_to_lin(-3.53),
            1e-6
        ));
        // Untagged: only the untagged preamp.
        let untagged = ReplayGainParams {
            gain_db: None,
            peak: None,
            ..tagged
        };
        assert!(close(replaygain_scale(&untagged), db_to_lin(-3.0), 1e-6));
        let nan_gain = ReplayGainParams {
            gain_db: Some(f32::NAN),
            ..untagged
        };
        assert!(close(replaygain_scale(&nan_gain), db_to_lin(-3.0), 1e-6));
        // Clipping prevention limits the scale to 1 / peak.
        let loud = ReplayGainParams {
            gain_db: Some(6.0),
            peak: Some(0.9),
            preamp_db: 0.0,
            untagged_preamp_db: 0.0,
            prevent_clipping: true,
        };
        assert!(close(replaygain_scale(&loud), 1.0 / 0.9, 1e-6));
        let unprotected = ReplayGainParams {
            prevent_clipping: false,
            ..loud
        };
        assert!(close(replaygain_scale(&unprotected), db_to_lin(6.0), 1e-6));
        // Preamps are clamped to the settings range.
        let wild = ReplayGainParams {
            gain_db: Some(0.0),
            peak: None,
            preamp_db: 40.0,
            untagged_preamp_db: 0.0,
            prevent_clipping: false,
        };
        assert!(close(replaygain_scale(&wild), db_to_lin(15.0), 1e-5));
        assert_eq!(replaygain_scale(&ReplayGainParams::default()), 1.0);
    }
}
