//! Parametric equalizer: up to [`MAX_BANDS`] peaking, shelving, pass, band-pass and
//! notch filters plus a preamp, for headphone correction profiles
//! (`config::autoeq`) and manual tuning.
//!
//! * Filters: the biquads of Robert Bristow-Johnson's "Audio EQ Cookbook", designed
//!   in `f64` and run in Direct Form I with `f64` state for up to [`MAX_CHANNELS`]
//!   channels (interleaved, in place). Parameters ([`Band`]): `freq_hz` 10–24 000 Hz,
//!   limited to [`MAX_FREQ_FRACTION`]·fs at the running rate; `gain_db` ±24 dB (peak
//!   and shelves only, ignored by the others); `q` 0.1–20.
//! * Q conventions: peak, band-pass and notch use the cookbook Q (centre frequency /
//!   bandwidth); low/high-pass use the resonance Q (1/√2 = Butterworth, −3 dB at
//!   `freq_hz`); the band-pass has 0 dB gain at `freq_hz`. Shelves use the cookbook Q
//!   too (`alpha = sin(w0) / 2Q`) with `freq_hz` at the shelf midpoint, where the gain
//!   is half the shelf gain in dB: Q = 1/√2 (cookbook slope S = 1) is the steepest
//!   shelf without overshoot, a smaller Q is gentler and a larger one adds a dip and
//!   a bump around the transition. This is Equalizer APO's `LSC`/`HSC … Q` form,
//!   which AutoEQ writes; the AutoEQ parser converts the other shelf spellings.
//! * Click-free changes: a band whose coefficients change crossfades from the old
//!   filter to the new one over 10 ms ([`RAMP_MS`]). Both run on the band's input and
//!   the output moves between them along a smoothstep curve (zero slope at both
//!   ends), so it gets neither a step nor a kink; the incoming filter starts from the
//!   outgoing one's history. A band switched on fades in from its input (the
//!   identity), one switched off fades out to it and then drops out. A change that
//!   arrives during a fade starts the next fade when the running one ends. The preamp
//!   follows the same curve in amplitude. A fading band runs two biquads, so it costs
//!   twice as much for those 10 ms. (Interpolating the coefficients instead was
//!   rejected: toward or from the identity, a filter with poles near z = 1 — a
//!   low-frequency shelf, a narrow notch — loses most of its effect within the first
//!   few percent of the ramp, which is nearly a jump.)
//! * Bit-identical bypass: switched off, or with the preamp at 0 dB and every band
//!   off or at 0 dB, `process` leaves the buffer untouched (once fades have ended).
//! * Denormals and NaN: state below 1e-200 is flushed to zero after every block, and
//!   non-finite state (NaN input) resets the filters instead of poisoning them.
//!
//! `process` never allocates (fixed-size state); a trailing partial frame is left
//! untouched and buffers with more than [`MAX_CHANNELS`] channels pass through
//! unchanged. [`Band`] and [`PeqSettings`] are plain serde structs for the settings;
//! [`PeqSettings::response_db`] gives the curve to draw.

use crate::config::settings::config_enum;
use serde::{Deserialize, Serialize, Serializer};
use std::f64::consts::PI;

/// Most bands one equalizer runs.
pub const MAX_BANDS: usize = 16;
/// Most channels `process` filters (more pass through unchanged).
pub const MAX_CHANNELS: usize = 8;
/// Lowest band frequency (Hz).
pub const MIN_FREQ_HZ: f32 = 10.0;
/// Highest band frequency (Hz).
pub const MAX_FREQ_HZ: f32 = 24_000.0;
/// Band frequencies are limited to this fraction of the sample rate (below Nyquist).
pub const MAX_FREQ_FRACTION: f64 = 0.49;
/// Gain limit of the peak and shelf bands (dB).
pub const MAX_GAIN_DB: f32 = 24.0;
/// Preamp limit (dB).
pub const MAX_PREAMP_DB: f32 = 24.0;
/// Lowest Q.
pub const MIN_Q: f32 = 0.1;
/// Highest Q.
pub const MAX_Q: f32 = 20.0;
/// Q of a new band: 1/√2 (Butterworth pass filters, the steepest plain shelf).
pub const DEFAULT_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Frequency of a new band (Hz).
pub const DEFAULT_FREQ_HZ: f32 = 1000.0;
/// Length of the crossfade a parameter change takes (ms).
pub const RAMP_MS: f32 = 10.0;
/// Sample rate the settings-level curve helpers use when none is given.
pub const REFERENCE_RATE: u32 = 48_000;

const DENORMAL_FLOOR: f64 = 1e-200;
/// [`PeqSettings::max_boost_db`] looks for the highest gain in this range (Hz), the
/// band AutoEQ's own preamp covers.
const BOOST_LOW_HZ: f64 = 20.0;
const BOOST_HIGH_HZ: f64 = 20_000.0;
/// Resolution of the coarse search for the highest gain (points per octave).
const BOOST_GRID_PER_OCTAVE: f64 = 48.0;

config_enum! {
    /// Filter type of a [`Band`] (settings spelling in quotes).
    pub enum BandKind {
        /// Peaking (bell) filter: `gain_db` at `freq_hz`, width from `q`.
        #[default]
        Peak = "peak",
        /// Low shelf: `gain_db` below `freq_hz` (the midpoint), slope from `q`.
        LowShelf = "low_shelf",
        /// High shelf: `gain_db` above `freq_hz` (the midpoint), slope from `q`.
        HighShelf = "high_shelf",
        /// 12 dB/octave low-pass at `freq_hz`, resonance `q`.
        LowPass = "low_pass",
        /// 12 dB/octave high-pass at `freq_hz`, resonance `q`.
        HighPass = "high_pass",
        /// Band-pass: 0 dB at `freq_hz`, width from `q`.
        BandPass = "band_pass",
        /// Notch (band-stop) at `freq_hz`, width from `q`.
        Notch = "notch",
    }
}

impl BandKind {
    /// Peak and shelves have a gain; pass, band-pass and notch filters ignore it.
    pub fn uses_gain(self) -> bool {
        matches!(
            self,
            BandKind::Peak | BandKind::LowShelf | BandKind::HighShelf
        )
    }
}

/// One equalizer band (plain parameters, as stored in the settings). Values out of
/// range are clamped when used ([`Band::sanitized`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Band {
    pub enabled: bool,
    pub kind: BandKind,
    /// Centre, corner or shelf midpoint frequency (Hz), 10–24 000.
    #[serde(serialize_with = "ser_f32")]
    pub freq_hz: f32,
    /// Gain (dB), ±24; only for peak and shelves.
    #[serde(serialize_with = "ser_f32")]
    pub gain_db: f32,
    /// Quality factor, 0.1–20 (see the module docs for the shelf convention).
    #[serde(serialize_with = "ser_f32")]
    pub q: f32,
}

impl Default for Band {
    /// An enabled 0 dB peak at 1 kHz with Q 1/√2 (no effect until its gain moves).
    fn default() -> Band {
        Band {
            enabled: true,
            kind: BandKind::Peak,
            freq_hz: DEFAULT_FREQ_HZ,
            gain_db: 0.0,
            q: DEFAULT_Q,
        }
    }
}

impl Band {
    /// An enabled band.
    pub fn new(kind: BandKind, freq_hz: f32, gain_db: f32, q: f32) -> Band {
        Band {
            enabled: true,
            kind,
            freq_hz,
            gain_db,
            q,
        }
    }

    /// The band with every value in range: frequency 10–24 000 Hz (NaN → 1 kHz),
    /// gain ±24 dB (NaN → 0), Q 0.1–20 (NaN → 1/√2); `-0.0` becomes `0.0`.
    pub fn sanitized(&self) -> Band {
        self.sanitized_q(MAX_Q)
    }

    /// [`Band::sanitized`] with another highest Q (the hum notches, Faz 48).
    pub(crate) fn sanitized_q(&self, max_q: f32) -> Band {
        Band {
            enabled: self.enabled,
            kind: self.kind,
            freq_hz: finite_or(self.freq_hz, DEFAULT_FREQ_HZ).clamp(MIN_FREQ_HZ, MAX_FREQ_HZ),
            gain_db: clamp_db(self.gain_db, MAX_GAIN_DB),
            q: finite_or(self.q, DEFAULT_Q).clamp(MIN_Q, max_q.max(MIN_Q)),
        }
    }

    /// True when the band does not change the signal: switched off, or a peak or
    /// shelf at 0 dB.
    pub fn is_identity(&self) -> bool {
        !self.enabled || (self.kind.uses_gain() && clamp_db(self.gain_db, MAX_GAIN_DB) == 0.0)
    }

    /// Magnitude of this band alone (dB) at `freq_hz` for sample rate `rate`; 0 dB
    /// when it is an identity. Frequencies are clamped to 0…rate/2.
    pub fn response_db(&self, freq_hz: f64, rate: u32) -> f64 {
        let fs = rate_f64(rate);
        let c = Coeffs::design(self, fs);
        if c == Coeffs::IDENTITY {
            0.0
        } else {
            power_db(c.power_at(omega(freq_hz, fs)))
        }
    }
}

/// The equalizer as the settings store it: master switch, preamp and bands (only
/// the first [`MAX_BANDS`] are used).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeqSettings {
    pub enabled: bool,
    /// Preamp (dB), ±24; usually negative to make room for boosts.
    #[serde(serialize_with = "ser_f32")]
    pub preamp_db: f32,
    pub bands: Vec<Band>,
}

impl PeqSettings {
    /// Every value in range and at most [`MAX_BANDS`] bands.
    pub fn sanitized(&self) -> PeqSettings {
        PeqSettings {
            enabled: self.enabled,
            preamp_db: clamp_db(self.preamp_db, MAX_PREAMP_DB),
            bands: self
                .bands
                .iter()
                .take(MAX_BANDS)
                .map(Band::sanitized)
                .collect(),
        }
    }

    /// True when the equalizer would not change the signal: switched off, or the
    /// preamp at 0 dB and every band an identity.
    pub fn is_flat(&self) -> bool {
        !self.enabled
            || (clamp_db(self.preamp_db, MAX_PREAMP_DB) == 0.0
                && self.bands.iter().take(MAX_BANDS).all(Band::is_identity))
    }

    /// Combined magnitude (dB) at `freq_hz` for sample rate `rate`: the preamp plus
    /// every enabled band. The master switch is ignored, so a switched-off equalizer
    /// still shows the curve it would apply.
    pub fn response_db(&self, freq_hz: f64, rate: u32) -> f64 {
        response_db(self.preamp_db, &self.bands, freq_hz, rate)
    }

    /// [`PeqSettings::response_db`] for many frequencies (the coefficients are
    /// designed once).
    pub fn curve_db(&self, freqs_hz: &[f64], rate: u32) -> Vec<f64> {
        let fs = rate_f64(rate);
        let (set, _) = designed(&self.bands, fs);
        let preamp = f64::from(clamp_db(self.preamp_db, MAX_PREAMP_DB));
        freqs_hz
            .iter()
            .map(|&f| preamp + gain_db_of(&set, omega(f, fs)))
            .collect()
    }

    /// Highest gain of the bands (preamp excluded) between 20 Hz and 20 kHz at
    /// [`REFERENCE_RATE`], never below 0 dB.
    pub fn max_boost_db(&self) -> f64 {
        max_boost_db(&self.bands, REFERENCE_RATE)
    }

    /// The preamp that keeps the curve at or below 0 dB: −[`PeqSettings::max_boost_db`]
    /// rounded away from zero to 0.1 dB, limited to −24 dB (0 dB when nothing is
    /// boosted).
    pub fn recommended_preamp_db(&self) -> f64 {
        recommended_preamp(self.max_boost_db())
    }
}

/// The equalizer. Create it with the sample rate, [`ParametricEq::configure`] it from
/// the settings, call [`ParametricEq::process`]. Starts switched off (bypassed).
#[derive(Clone, Debug)]
pub struct ParametricEq {
    sample_rate: u32,
    enabled: bool,
    preamp_db: f32,
    bands: [Band; MAX_BANDS],
    band_count: usize,
    ramp_ms: f32,
    ramps: [BandRamp; MAX_BANDS],
    /// Number of bands fading.
    fading: usize,
    /// Filter history per channel and band.
    hist: [[BandHistory; MAX_BANDS]; MAX_CHANNELS],
    /// Last two cascade inputs (after the preamp) per channel.
    input_hist: [[f64; 2]; MAX_CHANNELS],
    /// Channel count the history belongs to.
    channels: usize,
    preamp: GainRamp,
    /// Highest band Q ([`MAX_Q`] unless a crate stage raised it).
    max_q: f32,
}

impl ParametricEq {
    /// A switched-off equalizer for `sample_rate`.
    pub fn new(sample_rate: u32) -> ParametricEq {
        ParametricEq {
            sample_rate: sample_rate.max(1),
            enabled: false,
            preamp_db: 0.0,
            bands: [Band::default(); MAX_BANDS],
            band_count: 0,
            ramp_ms: RAMP_MS,
            ramps: [BandRamp::default(); MAX_BANDS],
            fading: 0,
            hist: [[BandHistory::default(); MAX_BANDS]; MAX_CHANNELS],
            input_hist: [[0.0; 2]; MAX_CHANNELS],
            channels: 0,
            preamp: GainRamp::default(),
            max_q: MAX_Q,
        }
    }

    /// An equalizer already at `settings` (no fade).
    pub fn with_settings(sample_rate: u32, settings: &PeqSettings) -> ParametricEq {
        let mut eq = ParametricEq::new(sample_rate);
        eq.configure(settings);
        eq.reset();
        eq
    }

    /// The sample rate the coefficients are designed for.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Changes the sample rate: recomputes every coefficient and clears the state
    /// (no fade; a new stream starts).
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let rate = sample_rate.max(1);
        if rate == self.sample_rate {
            return;
        }
        self.sample_rate = rate;
        self.retarget();
        self.reset();
    }

    /// Takes over `settings` (values clamped, bands beyond [`MAX_BANDS`] ignored).
    /// Changed bands and the preamp crossfade to their new values over [`RAMP_MS`],
    /// so this may be called between `process` calls while playing. Does not
    /// allocate.
    pub fn configure(&mut self, settings: &PeqSettings) {
        self.enabled = settings.enabled;
        self.preamp_db = clamp_db(settings.preamp_db, MAX_PREAMP_DB);
        self.store_bands(&settings.bands);
        self.retarget();
    }

    /// Switches the whole equalizer on or off (with a fade).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.retarget();
    }

    /// Sets the preamp (dB, clamped to ±24; with a fade).
    pub fn set_preamp_db(&mut self, db: f32) {
        self.preamp_db = clamp_db(db, MAX_PREAMP_DB);
        self.retarget();
    }

    /// Replaces the bands (the first [`MAX_BANDS`]; with fades).
    pub fn set_bands(&mut self, bands: &[Band]) {
        self.store_bands(bands);
        self.retarget();
    }

    /// Length of the fades of later changes (ms, 0–1000; [`RAMP_MS`] by default). 0
    /// switches coefficients at once, keeping the filter history (offline use).
    pub fn set_ramp_ms(&mut self, ms: f32) {
        self.ramp_ms = finite_or(ms, RAMP_MS).clamp(0.0, 1000.0);
    }

    /// Raises (or lowers) the highest band Q above [`MAX_Q`] for a crate stage
    /// with narrow notches (Faz 48: hum removal); call before `configure`.
    pub(crate) fn set_max_q(&mut self, q: f32) {
        self.max_q = finite_or(q, MAX_Q).clamp(MIN_Q, 1000.0);
    }

    /// Master switch.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Preamp after clamping (dB).
    pub fn preamp_db(&self) -> f32 {
        self.preamp_db
    }

    /// The configured bands after clamping.
    pub fn bands(&self) -> &[Band] {
        self.bands.get(..self.band_count).unwrap_or(&[])
    }

    /// The configuration as settings (allocates; not for the audio thread).
    pub fn settings(&self) -> PeqSettings {
        PeqSettings {
            enabled: self.enabled,
            preamp_db: self.preamp_db,
            bands: self.bands().to_vec(),
        }
    }

    /// True when the configuration is an identity (switched off, or preamp 0 dB and
    /// every band an identity). A fade toward it may still be running: see
    /// [`ParametricEq::is_active`].
    pub fn is_flat(&self) -> bool {
        !self.enabled || (self.preamp_db == 0.0 && self.bands().iter().all(Band::is_identity))
    }

    /// True while `process` changes the samples (a band or the preamp is active or
    /// still fading). When false the buffer is left bit-identical, and a chain may
    /// drop the stage.
    pub fn is_active(&self) -> bool {
        !self.is_bypassed()
    }

    /// Filters `buf` (interleaved, `channels` channels) in place. Never allocates.
    /// A change of `channels` clears the filter history; 0 or more than
    /// [`MAX_CHANNELS`] channels leave the buffer untouched.
    pub fn process(&mut self, buf: &mut [f32], channels: usize) {
        if channels == 0 || channels > MAX_CHANNELS {
            return;
        }
        if channels != self.channels {
            self.channels = channels;
            self.clear_history();
        }
        if self.is_bypassed() {
            self.track_input(buf);
            return;
        }
        // Bands after the last active one stay idle for the whole block: fades start
        // in `configure` (between blocks) or on a band that is already fading.
        let span = self
            .ramps
            .iter()
            .rposition(BandRamp::is_active)
            .map_or(0, |i| i + 1);
        for frame in buf.chunks_exact_mut(channels) {
            let g = self.preamp.next_gain();
            for (s, (bands, ih)) in frame
                .iter_mut()
                .zip(self.hist.iter_mut().zip(self.input_hist.iter_mut()))
            {
                let mut x = f64::from(*s) * g;
                *ih = [x, ih[0]];
                for (r, h) in self.ramps.iter().zip(bands.iter_mut()).take(span) {
                    if r.fading {
                        let a = if r.cur_identity {
                            x
                        } else {
                            h.cur.run(&r.cur, x)
                        };
                        let b = if r.next_identity {
                            x
                        } else {
                            h.next.run(&r.next, x)
                        };
                        x = a + r.weight * (b - a);
                        h.out = [x, h.out[0]];
                    } else if !r.cur_identity {
                        x = h.cur.run(&r.cur, x);
                    }
                }
                *s = x as f32;
            }
            if self.fading > 0 {
                self.advance_fades();
            }
        }
        self.end_block();
    }

    /// Clears the filter history and completes every fade at once (seek, new track).
    pub fn reset(&mut self) {
        for r in self.ramps.iter_mut() {
            r.cur = r.target;
            r.cur_identity = r.target == Coeffs::IDENTITY;
            r.fading = false;
        }
        self.fading = 0;
        self.preamp.finish();
        self.clear_history();
    }

    /// Combined magnitude (dB) of the configured preamp and bands at `freq_hz` for
    /// sample rate `rate` (like [`PeqSettings::response_db`]: the master switch is
    /// ignored).
    pub fn response_db(&self, freq_hz: f64, rate: u32) -> f64 {
        response_db(self.preamp_db, self.bands(), freq_hz, rate)
    }

    /// Highest gain of the bands (preamp excluded) between 20 Hz and 20 kHz (or
    /// Nyquist) at the running sample rate, never below 0 dB.
    pub fn max_boost_db(&self) -> f64 {
        max_boost_db(self.bands(), self.sample_rate)
    }

    /// −[`ParametricEq::max_boost_db`] rounded away from zero to 0.1 dB (limited to
    /// −24 dB): the preamp that keeps a full-scale signal from clipping.
    pub fn recommended_preamp_db(&self) -> f64 {
        recommended_preamp(self.max_boost_db())
    }

    fn store_bands(&mut self, bands: &[Band]) {
        for (i, dst) in self.bands.iter_mut().enumerate() {
            *dst = bands
                .get(i)
                .map_or_else(Band::default, |b| b.sanitized_q(self.max_q));
        }
        self.band_count = bands.len().min(MAX_BANDS);
    }

    fn ramp_frames(&self) -> u32 {
        // Float-to-int `as` saturates; the value is non-negative here.
        (f64::from(self.ramp_ms) * 0.001 * f64::from(self.sample_rate)).round() as u32
    }

    /// Designs the target of every band and of the preamp, and starts a fade for
    /// each band that changed (unless it is fading: the next fade starts when that
    /// one ends).
    fn retarget(&mut self) {
        // A band about to fade in starts from the signal's real history.
        self.sync_idle();
        let fs = f64::from(self.sample_rate);
        let frames = self.ramp_frames();
        for b in 0..MAX_BANDS {
            let target = match self.bands.get(b) {
                Some(band) if self.enabled && b < self.band_count => {
                    Coeffs::design_q(band, fs, self.max_q)
                }
                _ => Coeffs::IDENTITY,
            };
            let Some(r) = self.ramps.get_mut(b) else {
                continue;
            };
            r.target = target;
            let start = !r.fading && r.cur != target;
            if frames == 0 {
                // Instant switch: the history stays (Direct Form I keeps the signal).
                self.finish_fade(b);
                if let Some(r) = self.ramps.get_mut(b) {
                    r.cur = target;
                    r.cur_identity = target == Coeffs::IDENTITY;
                }
            } else if start {
                self.start_fade(b, frames);
            }
        }
        if frames == 0 {
            // Bands that stopped take their idle history.
            self.sync_idle();
        }
        let preamp = if self.enabled {
            db_to_gain(self.preamp_db)
        } else {
            1.0
        };
        self.preamp.set(preamp, frames);
    }

    /// Starts fading band `b` from its running filter to its target.
    fn start_fade(&mut self, b: usize, frames: u32) {
        let Some(r) = self.ramps.get_mut(b) else {
            return;
        };
        if r.fading {
            return;
        }
        r.next = r.target;
        r.next_identity = r.target == Coeffs::IDENTITY;
        r.fading = true;
        r.pos = 0;
        r.len = frames.max(1);
        r.weight = smoothstep(1.0 / f64::from(r.len));
        let from_identity = r.cur_identity;
        self.fading += 1;
        for bands in self.hist.iter_mut() {
            if let Some(h) = bands.get_mut(b) {
                h.next = h.cur;
                h.out = if from_identity {
                    [h.cur.x1, h.cur.x2]
                } else {
                    [h.cur.y1, h.cur.y2]
                };
            }
        }
    }

    /// Moves every fading band one frame on; a finished fade hands over to the
    /// incoming filter and starts the next fade if the target moved meanwhile.
    fn advance_fades(&mut self) {
        for b in 0..MAX_BANDS {
            let done = match self.ramps.get_mut(b) {
                Some(r) if r.fading => {
                    r.pos += 1;
                    if r.pos < r.len {
                        r.weight = smoothstep(f64::from(r.pos + 1) / f64::from(r.len));
                        false
                    } else {
                        true
                    }
                }
                _ => false,
            };
            if done {
                self.finish_fade(b);
                if self.ramps.get(b).is_some_and(|r| r.target != r.cur) {
                    self.start_fade(b, self.ramp_frames().max(1));
                }
            }
        }
    }

    /// Ends the fade of band `b` (if any): the incoming filter becomes the running one.
    fn finish_fade(&mut self, b: usize) {
        let Some(r) = self.ramps.get_mut(b) else {
            return;
        };
        if !r.fading {
            return;
        }
        r.cur = r.next;
        r.cur_identity = r.next_identity;
        r.fading = false;
        let idle = r.cur_identity;
        self.fading = self.fading.saturating_sub(1);
        for bands in self.hist.iter_mut() {
            if let Some(h) = bands.get_mut(b) {
                // An identity's history is its input, which its last outputs equal.
                h.cur = if idle { History::idle(h.out) } else { h.next };
            }
        }
    }

    fn is_bypassed(&self) -> bool {
        !self.preamp.is_ramping()
            && self.preamp.cur == 1.0
            && !self.ramps.iter().any(BandRamp::is_active)
    }

    fn clear_history(&mut self) {
        self.hist = [[BandHistory::default(); MAX_BANDS]; MAX_CHANNELS];
        self.input_hist = [[0.0; 2]; MAX_CHANNELS];
    }

    /// Bypassed blocks still record the last two input frames, so that a band that
    /// starts later begins from the real signal.
    fn track_input(&mut self, buf: &[f32]) {
        let channels = self.channels.max(1);
        let frames = buf.len() / channels;
        if frames == 0 {
            return;
        }
        let sample = |frame: usize, c: usize| {
            buf.get(frame * channels + c)
                .map_or(0.0, |&v| finite_or(f64::from(v), 0.0))
        };
        for (c, ih) in self.input_hist.iter_mut().enumerate().take(channels) {
            let last = sample(frames - 1, c);
            let before = if frames >= 2 {
                sample(frames - 2, c)
            } else {
                ih[0]
            };
            *ih = [last, before];
        }
    }

    /// Per-block housekeeping: NaN recovery, idle-band history sync and denormal
    /// flushing.
    fn end_block(&mut self) {
        let used = self.channels;
        let finite = self
            .hist
            .iter()
            .take(used)
            .flatten()
            .all(BandHistory::is_finite)
            && self
                .input_hist
                .iter()
                .take(used)
                .flatten()
                .all(|v| v.is_finite());
        if !finite {
            self.clear_history();
        }
        self.sync_idle();
    }

    /// Idle bands are identities: their history is the signal entering them, i.e.
    /// the output of the nearest active band before them (or the cascade input).
    fn sync_idle(&mut self) {
        for (bands, ih) in self.hist.iter_mut().zip(self.input_hist.iter_mut()) {
            for v in ih.iter_mut() {
                flush(v);
            }
            let mut prev = *ih;
            for (h, r) in bands.iter_mut().zip(self.ramps.iter()) {
                if r.is_active() {
                    h.flush_denormals();
                    prev = h.output(r);
                } else {
                    h.cur = History::idle(prev);
                }
            }
        }
    }
}

/// Fade state of one band (shared by all channels).
#[derive(Clone, Copy, Debug)]
struct BandRamp {
    /// The running filter; [`Coeffs::IDENTITY`] while the band is idle.
    cur: Coeffs,
    /// The filter fading in while `fading`.
    next: Coeffs,
    /// The latest request.
    target: Coeffs,
    cur_identity: bool,
    next_identity: bool,
    fading: bool,
    /// Frames of the fade done, and its length.
    pos: u32,
    len: u32,
    /// Weight of `next` in the coming frame.
    weight: f64,
}

impl Default for BandRamp {
    fn default() -> BandRamp {
        BandRamp {
            cur: Coeffs::IDENTITY,
            next: Coeffs::IDENTITY,
            target: Coeffs::IDENTITY,
            cur_identity: true,
            next_identity: true,
            fading: false,
            pos: 0,
            len: 0,
            weight: 0.0,
        }
    }
}

impl BandRamp {
    /// The band is processed: a filter runs or a fade is under way.
    fn is_active(&self) -> bool {
        self.fading || !self.cur_identity
    }
}

/// Filter history of one band in one channel.
#[derive(Clone, Copy, Debug, Default)]
struct BandHistory {
    /// History of the running filter (of the band's input while idle).
    cur: History,
    /// History of the incoming filter while fading.
    next: History,
    /// Last two outputs of the band while fading.
    out: [f64; 2],
}

impl BandHistory {
    /// The band's last two outputs.
    fn output(&self, r: &BandRamp) -> [f64; 2] {
        if r.fading {
            self.out
        } else if r.cur_identity {
            [self.cur.x1, self.cur.x2]
        } else {
            [self.cur.y1, self.cur.y2]
        }
    }

    fn is_finite(&self) -> bool {
        self.cur.is_finite()
            && self.next.is_finite()
            && self.out[0].is_finite()
            && self.out[1].is_finite()
    }

    fn flush_denormals(&mut self) {
        self.cur.flush_denormals();
        self.next.flush_denormals();
        for v in self.out.iter_mut() {
            flush(v);
        }
    }
}

/// Direct Form I history of one biquad.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct History {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl History {
    /// The history of an identity filter whose last two inputs were `p`.
    fn idle(p: [f64; 2]) -> History {
        let [p1, p2] = p;
        History {
            x1: p1,
            x2: p2,
            y1: p1,
            y2: p2,
        }
    }

    /// One sample through the biquad `c`.
    #[inline]
    fn run(&mut self, c: &Coeffs, x: f64) -> f64 {
        // History terms first: only `b0 · x` waits for the input, which keeps the
        // dependency chain through the cascade short.
        let acc = c.b1 * self.x1 + c.b2 * self.x2 - c.a2 * self.y2 - c.a1 * self.y1;
        let y = c.b0 * x + acc;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    fn is_finite(&self) -> bool {
        self.x1.is_finite() && self.x2.is_finite() && self.y1.is_finite() && self.y2.is_finite()
    }

    fn flush_denormals(&mut self) {
        for v in [&mut self.x1, &mut self.x2, &mut self.y1, &mut self.y2] {
            flush(v);
        }
    }
}

/// Preamp gain with a smoothstep ramp.
#[derive(Clone, Copy, Debug)]
struct GainRamp {
    /// Gain of the last frame.
    cur: f64,
    from: f64,
    target: f64,
    pos: u32,
    /// Ramp length in frames; 0 when not ramping.
    len: u32,
}

impl Default for GainRamp {
    fn default() -> GainRamp {
        GainRamp {
            cur: 1.0,
            from: 1.0,
            target: 1.0,
            pos: 0,
            len: 0,
        }
    }
}

impl GainRamp {
    /// Ramps from the current gain to `target` over `frames` (0: at once).
    fn set(&mut self, target: f64, frames: u32) {
        if target == self.target {
            return;
        }
        self.target = target;
        if frames == 0 {
            self.finish();
        } else {
            self.from = self.cur;
            self.pos = 0;
            self.len = frames;
        }
    }

    /// The gain for the next frame.
    #[inline]
    fn next_gain(&mut self) -> f64 {
        if self.len > 0 {
            self.pos += 1;
            if self.pos >= self.len {
                self.finish();
            } else {
                let t = smoothstep(f64::from(self.pos) / f64::from(self.len));
                self.cur = self.from + (self.target - self.from) * t;
            }
        }
        self.cur
    }

    fn finish(&mut self) {
        self.cur = self.target;
        self.len = 0;
    }

    fn is_ramping(&self) -> bool {
        self.len > 0
    }
}

/// Biquad coefficients normalised by a0:
/// `y = b0·x + b1·x₋₁ + b2·x₋₂ − a1·y₋₁ − a2·y₋₂`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Coeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coeffs {
    const IDENTITY: Coeffs = Coeffs {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// RBJ "Audio EQ Cookbook" design of `band` (clamped first) at `fs`; exactly
    /// [`Coeffs::IDENTITY`] for an identity band.
    fn design(band: &Band, fs: f64) -> Coeffs {
        Coeffs::design_q(band, fs, MAX_Q)
    }

    /// [`Coeffs::design`] with another highest Q.
    fn design_q(band: &Band, fs: f64, max_q: f32) -> Coeffs {
        let b = band.sanitized_q(max_q);
        if b.is_identity() {
            return Coeffs::IDENTITY;
        }
        let w0 = 2.0 * PI * effective_freq(&b, fs) / fs;
        let (sin, cos) = w0.sin_cos();
        // 1 − cos(w0) without cancellation at low frequencies.
        let one_minus_cos = 2.0 * (0.5 * w0).sin().powi(2);
        let one_plus_cos = 2.0 - one_minus_cos;
        let alpha = sin / (2.0 * f64::from(b.q));
        let a = 10f64.powf(f64::from(b.gain_db) / 40.0);
        let k = 2.0 * a.sqrt() * alpha;
        let (b0, b1, b2, a0, a1, a2) = match b.kind {
            BandKind::Peak => (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            ),
            BandKind::LowShelf => (
                a * ((a + 1.0) - (a - 1.0) * cos + k),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - k),
                (a + 1.0) + (a - 1.0) * cos + k,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - k,
            ),
            BandKind::HighShelf => (
                a * ((a + 1.0) + (a - 1.0) * cos + k),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - k),
                (a + 1.0) - (a - 1.0) * cos + k,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - k,
            ),
            BandKind::LowPass => (
                one_minus_cos / 2.0,
                one_minus_cos,
                one_minus_cos / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            BandKind::HighPass => (
                one_plus_cos / 2.0,
                -one_plus_cos,
                one_plus_cos / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            BandKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            BandKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        };
        Coeffs {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// `|H(e^jw)|²`, in the form of the cookbook notes (`φ = sin²(w/2)`) that stays
    /// accurate at low frequencies.
    fn power_at(self, w: f64) -> f64 {
        let s = (0.5 * w).sin();
        let phi = s * s;
        let Coeffs { b0, b1, b2, a1, a2 } = self;
        let num = (b0 + b1 + b2).powi(2) - 4.0 * (b0 * b1 + 4.0 * b0 * b2 + b1 * b2) * phi
            + 16.0 * b0 * b2 * phi * phi;
        let den =
            (1.0 + a1 + a2).powi(2) - 4.0 * (a1 + 4.0 * a2 + a1 * a2) * phi + 16.0 * a2 * phi * phi;
        if den > 0.0 && den.is_finite() {
            (num / den).max(0.0)
        } else {
            1.0
        }
    }
}

/// `3t² − 2t³` for `t` in 0…1: rises from 0 to 1 with zero slope at both ends.
pub(crate) fn smoothstep(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn flush(v: &mut f64) {
    if v.abs() < DENORMAL_FLOOR {
        *v = 0.0;
    }
}

/// The frequency a band runs at: `freq_hz` limited to [`MAX_FREQ_FRACTION`]·fs.
fn effective_freq(band: &Band, fs: f64) -> f64 {
    f64::from(band.freq_hz).min(MAX_FREQ_FRACTION * fs)
}

/// The non-identity bands among the first [`MAX_BANDS`], designed at `fs`, and
/// their running frequencies.
fn designed(bands: &[Band], fs: f64) -> (Vec<Coeffs>, Vec<f64>) {
    bands
        .iter()
        .take(MAX_BANDS)
        .filter_map(|b| {
            let c = Coeffs::design(b, fs);
            (c != Coeffs::IDENTITY).then(|| (c, effective_freq(&b.sanitized(), fs)))
        })
        .unzip()
}

fn gain_db_of(set: &[Coeffs], w: f64) -> f64 {
    set.iter().map(|c| power_db(c.power_at(w))).sum()
}

fn response_db(preamp_db: f32, bands: &[Band], freq_hz: f64, rate: u32) -> f64 {
    let fs = rate_f64(rate);
    let w = omega(freq_hz, fs);
    let bands_db: f64 = bands
        .iter()
        .take(MAX_BANDS)
        .map(|b| {
            let c = Coeffs::design(b, fs);
            if c == Coeffs::IDENTITY {
                0.0
            } else {
                power_db(c.power_at(w))
            }
        })
        .sum();
    f64::from(clamp_db(preamp_db, MAX_PREAMP_DB)) + bands_db
}

/// Highest combined gain of `bands` between 20 Hz and min(20 kHz, Nyquist): a
/// 1/48-octave grid plus every band's frequency, refined by a golden-section search
/// around the best point. Never below 0 dB.
fn max_boost_db(bands: &[Band], rate: u32) -> f64 {
    let fs = rate_f64(rate);
    let (set, centres) = designed(bands, fs);
    if set.is_empty() {
        return 0.0;
    }
    let at = |u: f64| gain_db_of(&set, 2.0 * PI * u.exp2() / fs);
    let lo = BOOST_LOW_HZ.min(0.5 * fs).log2();
    let hi = BOOST_HIGH_HZ.min(0.5 * fs).log2();
    let mut best_u = lo;
    let mut best = at(lo);
    // Float-to-int `as` saturates; the value is small and non-negative.
    let steps = ((hi - lo).max(0.0) * BOOST_GRID_PER_OCTAVE).ceil() as u32;
    let candidates = (1..=steps)
        .map(|i| (lo + f64::from(i) / BOOST_GRID_PER_OCTAVE).min(hi))
        .chain(
            centres
                .iter()
                .map(|f| f.log2())
                .filter(|u| (lo..=hi).contains(u)),
        );
    for u in candidates {
        let v = at(u);
        if v > best {
            best = v;
            best_u = u;
        }
    }
    // Golden-section refinement within one grid step on either side.
    let inv_phi = (5f64.sqrt() - 1.0) / 2.0;
    let (mut a, mut b) = (
        (best_u - 1.0 / BOOST_GRID_PER_OCTAVE).max(lo),
        (best_u + 1.0 / BOOST_GRID_PER_OCTAVE).min(hi),
    );
    let mut c = b - inv_phi * (b - a);
    let mut d = a + inv_phi * (b - a);
    let (mut fc, mut fd) = (at(c), at(d));
    for _ in 0..40 {
        if fc > fd {
            b = d;
            d = c;
            fd = fc;
            c = b - inv_phi * (b - a);
            fc = at(c);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + inv_phi * (b - a);
            fd = at(d);
        }
    }
    best.max(fc).max(fd).max(0.0)
}

fn recommended_preamp(max_boost_db: f64) -> f64 {
    if max_boost_db.is_nan() || max_boost_db <= 0.0 {
        return 0.0;
    }
    let tenths = (max_boost_db * 10.0 - 1e-9).ceil();
    let db = (-tenths / 10.0).max(-f64::from(MAX_PREAMP_DB));
    if db == 0.0 {
        0.0
    } else {
        db
    }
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

fn power_db(power: f64) -> f64 {
    10.0 * power.max(1e-30).log10()
}

fn rate_f64(rate: u32) -> f64 {
    f64::from(rate.max(1))
}

fn db_to_gain(db: f32) -> f64 {
    if db == 0.0 {
        1.0
    } else {
        10f64.powf(f64::from(db) / 20.0)
    }
}

/// `db` clamped to ±`max`; NaN and infinities give 0, `-0.0` gives `0.0`.
fn clamp_db(db: f32, max: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    let v = db.clamp(-max, max);
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

fn finite_or<T: Into<f64> + Copy>(v: T, default: T) -> T {
    if v.into().is_finite() {
        v
    } else {
        default
    }
}

/// Serializes an `f32` as the `f64` of its shortest decimal form, so that `-2.9` is
/// written as `-2.9`, not `-2.9000000953674316` (like `config.toml`'s numbers).
pub(crate) fn ser_f32<S: Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(v.to_string().parse().unwrap_or(f64::from(*v)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{goertzel_power, max_abs_step, sine, white_noise};

    fn settings(preamp_db: f32, bands: &[Band]) -> PeqSettings {
        PeqSettings {
            enabled: true,
            preamp_db,
            bands: bands.to_vec(),
        }
    }

    /// Measured gain (dB) of a steady sine at `freq` through `eq` (state reset first).
    fn measured_db(eq: &mut ParametricEq, rate: u32, freq: f32) -> f64 {
        eq.reset();
        let mut x = sine(freq, rate, 0.6, 0.25, 1);
        let reference = x.clone();
        eq.process(&mut x, 1);
        let skip = rate as usize / 5;
        let out_p = goertzel_power(&x[skip..], rate as f32, freq);
        let in_p = goertzel_power(&reference[skip..], rate as f32, freq);
        10.0 * f64::from(out_p / in_p).log10()
    }

    fn assert_close(got: f64, want: f64, tol: f64, what: &str) {
        assert!((got - want).abs() <= tol, "{what}: got {got}, want {want}");
    }

    #[test]
    fn flat_and_disabled_settings_are_bit_identical() {
        let boosted = [Band::new(BandKind::Peak, 1000.0, 6.0, 1.0)];
        let flat = [
            Band::new(BandKind::Peak, 1000.0, 0.0, 1.0),
            Band::new(BandKind::LowShelf, 100.0, 0.0, 0.7),
            Band::new(BandKind::HighShelf, 8000.0, -0.0, 0.7),
            Band {
                enabled: false,
                ..Band::new(BandKind::LowPass, 200.0, 0.0, 0.7)
            },
        ];
        let cases = [
            PeqSettings::default(),
            PeqSettings {
                enabled: false,
                ..settings(-6.0, &boosted)
            },
            settings(0.0, &[]),
            settings(0.0, &flat),
        ];
        for s in &cases {
            assert!(s.is_flat(), "{s:?}");
            for (rate, ch) in [(44_100, 2), (48_000, 1), (96_000, 6)] {
                let mut eq = ParametricEq::new(rate);
                eq.configure(s);
                assert!(eq.is_flat());
                assert!(!eq.is_active(), "{s:?}");
                let src = white_noise(ch * 10_000, 1.0, rate);
                let mut buf = src.clone();
                eq.process(&mut buf, ch);
                assert_eq!(buf, src);
            }
        }
        assert!(!settings(0.0, &boosted).is_flat());
        assert!(!settings(-1.0, &[]).is_flat());
    }

    #[test]
    fn peak_band_gain_matches_design_and_theory() {
        let rate = 48_000;
        for (freq, gain, q) in [(1000.0, 12.0, 1.0), (100.0, -9.0, 4.0), (6000.0, 24.0, 0.5)] {
            let band = Band::new(BandKind::Peak, freq, gain, q);
            let mut eq = ParametricEq::with_settings(rate, &settings(0.0, &[band]));
            let centre = measured_db(&mut eq, rate, freq);
            assert_close(centre, f64::from(gain), 0.05, "measured centre gain");
            assert_close(
                band.response_db(f64::from(freq), rate),
                f64::from(gain),
                1e-9,
                "theory",
            );
            // Measurement and theory agree off-centre as well.
            for f in [freq * 0.5, freq * 1.3, freq * 3.0] {
                let m = measured_db(&mut eq, rate, f);
                assert_close(m, eq.response_db(f64::from(f), rate), 0.05, "off-centre");
            }
        }
    }

    #[test]
    fn shelf_plateaus_and_midpoint() {
        let rate = 44_100;
        let low = Band::new(BandKind::LowShelf, 200.0, 8.0, DEFAULT_Q);
        assert_close(low.response_db(10.0, rate), 8.0, 0.05, "low shelf plateau");
        assert_close(
            low.response_db(200.0, rate),
            4.0,
            1e-6,
            "low shelf midpoint",
        );
        assert_close(low.response_db(10_000.0, rate), 0.0, 0.01, "low shelf top");
        let high = Band::new(BandKind::HighShelf, 4000.0, -6.0, DEFAULT_Q);
        assert_close(high.response_db(20.0, rate), 0.0, 0.01, "high shelf bottom");
        assert_close(
            high.response_db(4000.0, rate),
            -3.0,
            1e-6,
            "high shelf midpoint",
        );
        assert_close(
            high.response_db(21_000.0, rate),
            -6.0,
            0.3,
            "high shelf plateau",
        );
        // No overshoot at Q 1/√2; a higher Q adds a bump next to the transition.
        let max_gentle = (1..400)
            .map(|i| low.response_db(f64::from(i) * 5.0, rate))
            .fold(f64::MIN, f64::max);
        assert!(max_gentle <= 8.0 + 1e-6, "{max_gentle}");
        let steep = Band { q: 2.0, ..low };
        let max_steep = (1..400)
            .map(|i| steep.response_db(f64::from(i) * 5.0, rate))
            .fold(f64::MIN, f64::max);
        assert!(max_steep > 8.5, "{max_steep}");
        // The processed signal follows the design.
        let mut eq = ParametricEq::with_settings(rate, &settings(0.0, &[low, high]));
        for f in [50.0f32, 200.0, 1000.0, 4000.0, 12_000.0] {
            let m = measured_db(&mut eq, rate, f);
            assert_close(
                m,
                eq.response_db(f64::from(f), rate),
                0.05,
                "shelves measured",
            );
        }
    }

    #[test]
    fn pass_band_pass_and_notch_shapes() {
        let rate = 48_000;
        let lp = Band::new(BandKind::LowPass, 1000.0, 9.0, DEFAULT_Q);
        assert_close(
            lp.response_db(1000.0, rate),
            -3.0103,
            0.001,
            "low-pass corner",
        );
        assert_close(lp.response_db(50.0, rate), 0.0, 0.01, "low-pass passband");
        let two_octaves = lp.response_db(4000.0, rate);
        assert!(two_octaves < -22.0 && two_octaves > -26.0, "{two_octaves}");
        let hp = Band::new(BandKind::HighPass, 100.0, 0.0, DEFAULT_Q);
        assert_close(
            hp.response_db(100.0, rate),
            -3.0103,
            0.001,
            "high-pass corner",
        );
        assert_close(
            hp.response_db(5000.0, rate),
            0.0,
            0.01,
            "high-pass passband",
        );
        assert!(hp.response_db(25.0, rate) < -22.0);
        let bp = Band::new(BandKind::BandPass, 2000.0, -12.0, 2.0);
        assert_close(bp.response_db(2000.0, rate), 0.0, 1e-9, "band-pass peak");
        assert!(bp.response_db(200.0, rate) < -20.0);
        let notch = Band::new(BandKind::Notch, 3000.0, 0.0, 5.0);
        assert!(notch.response_db(3000.0, rate) < -100.0);
        assert_close(notch.response_db(300.0, rate), 0.0, 0.01, "notch far below");
        // The gain is ignored by these kinds: never identities when enabled.
        assert!(!lp.is_identity() && !Band { gain_db: 0.0, ..bp }.is_identity());
        // Measured response of the cascade follows the design.
        let mut eq = ParametricEq::with_settings(rate, &settings(-3.0, &[lp, hp, notch]));
        for f in [60.0f32, 100.0, 440.0, 1000.0, 2500.0] {
            let m = measured_db(&mut eq, rate, f);
            assert_close(
                m,
                eq.response_db(f64::from(f), rate),
                0.05,
                "cascade measured",
            );
        }
        let at_notch = measured_db(&mut eq, rate, 3000.0);
        assert!(at_notch < -40.0, "notch measured {at_notch}");
    }

    #[test]
    fn preamp_scales_the_signal() {
        let mut eq = ParametricEq::with_settings(44_100, &settings(-6.0, &[]));
        assert!(eq.is_active());
        let src = white_noise(2 * 1000, 0.5, 3);
        let mut buf = src.clone();
        eq.process(&mut buf, 2);
        let g = db_to_gain(-6.0) as f32;
        for (o, i) in buf.iter().zip(&src) {
            assert!((o - i * g).abs() < 1e-6);
        }
        let s = settings(-6.0, &[]);
        assert_close(s.response_db(1000.0, 44_100), -6.0, 1e-9, "preamp curve");
    }

    #[test]
    fn values_are_clamped() {
        let wild = Band {
            enabled: true,
            kind: BandKind::Peak,
            freq_hz: 1.0,
            gain_db: 40.0,
            q: 100.0,
        };
        let s = wild.sanitized();
        assert_eq!(
            (s.freq_hz, s.gain_db, s.q),
            (MIN_FREQ_HZ, MAX_GAIN_DB, MAX_Q)
        );
        let nan = Band {
            enabled: true,
            kind: BandKind::LowShelf,
            freq_hz: f32::NAN,
            gain_db: f32::NAN,
            q: f32::INFINITY,
        }
        .sanitized();
        assert_eq!(
            (nan.freq_hz, nan.gain_db, nan.q),
            (DEFAULT_FREQ_HZ, 0.0, DEFAULT_Q)
        );
        let high = Band {
            freq_hz: 99_000.0,
            gain_db: -99.0,
            q: 0.0,
            ..wild
        }
        .sanitized();
        assert_eq!(
            (high.freq_hz, high.gain_db, high.q),
            (MAX_FREQ_HZ, -MAX_GAIN_DB, MIN_Q)
        );
        let mut eq = ParametricEq::new(48_000);
        eq.configure(&settings(-50.0, &[wild]));
        assert_eq!(eq.preamp_db(), -MAX_PREAMP_DB);
        assert_eq!(eq.bands(), &[s]);
        // Filtering is identical to asking for the limits directly.
        let mut reference = ParametricEq::new(48_000);
        reference.configure(&settings(-24.0, &[s]));
        eq.reset();
        reference.reset();
        let src = white_noise(4800, 0.5, 9);
        let (mut a, mut r) = (src.clone(), src);
        eq.process(&mut a, 1);
        reference.process(&mut r, 1);
        assert_eq!(a, r);
    }

    #[test]
    fn frequencies_stay_below_nyquist() {
        // A 20 kHz peak at 22.05 kHz runs at 0.49·fs and stays stable.
        let band = Band::new(BandKind::Peak, 20_000.0, 12.0, 2.0);
        let mut eq = ParametricEq::with_settings(22_050, &settings(0.0, &[band]));
        let mut noise = white_noise(22_050, 0.5, 4);
        eq.process(&mut noise, 1);
        assert!(noise.iter().all(|s| s.is_finite() && s.abs() < 10.0));
        let limit = MAX_FREQ_FRACTION * 22_050.0;
        assert_close(eq.response_db(limit, 22_050), 12.0, 1e-6, "clamped centre");
        // The same band is where it was asked for at 48 kHz.
        assert_close(band.response_db(20_000.0, 48_000), 12.0, 1e-6, "unclamped");
    }

    #[test]
    fn sample_rate_change_recomputes_coefficients() {
        let band = Band::new(BandKind::Peak, 1000.0, 6.0, 1.0);
        let mut eq = ParametricEq::with_settings(44_100, &settings(0.0, &[band]));
        eq.set_sample_rate(96_000);
        assert_eq!(eq.sample_rate(), 96_000);
        let g = measured_db(&mut eq, 96_000, 1000.0);
        assert_close(g, 6.0, 0.05, "after rate change");
        assert_eq!(eq.bands(), &[band]);
    }

    #[test]
    fn only_sixteen_bands_are_used() {
        let bands: Vec<Band> = (0..20)
            .map(|i| Band::new(BandKind::Peak, 100.0 + 500.0 * i as f32, 1.0, 2.0))
            .collect();
        let s = settings(0.0, &bands);
        let mut eq = ParametricEq::new(48_000);
        eq.configure(&s);
        assert_eq!(eq.bands().len(), MAX_BANDS);
        assert_eq!(eq.settings().bands, bands[..MAX_BANDS].to_vec());
        assert_eq!(s.sanitized().bands.len(), MAX_BANDS);
        // Band 17 (at 8.1 kHz) does not count.
        let with = s.response_db(8100.0, 48_000);
        let without = settings(0.0, &bands[..MAX_BANDS]).response_db(8100.0, 48_000);
        assert_eq!(with, without);
    }

    #[test]
    fn gain_changes_while_running_do_not_click() {
        let rate = 44_100;
        let amp = 0.2;
        let x = sine(1000.0, rate, 2.0, amp, 2);
        let mut eq = ParametricEq::new(rate);
        let mut s = settings(0.0, &[Band::new(BandKind::Peak, 1000.0, 0.0, 1.41)]);
        eq.configure(&s);
        let mut out = Vec::with_capacity(x.len());
        for (i, block) in x.chunks(2 * 1024).enumerate() {
            match i {
                20 => s.bands[0].gain_db = 12.0,
                40 => {
                    s.bands[0].gain_db = -12.0;
                    s.preamp_db = -12.0;
                }
                60 => {
                    s.bands[0].gain_db = 0.0;
                    s.preamp_db = 0.0;
                }
                _ => {}
            }
            eq.configure(&s);
            let mut b = block.to_vec();
            eq.process(&mut b, 2);
            out.extend_from_slice(&b);
        }
        // The loudest steady state is +12 dB; its natural sample step bounds any jump.
        let boosted_step =
            2.0 * std::f32::consts::PI * 1000.0 / rate as f32 * amp * db_to_gain(12.0) as f32;
        let step = max_abs_step(&out, 2);
        assert!(
            step < boosted_step * 1.05,
            "max step {step} vs {boosted_step}"
        );
        for f in out.chunks_exact(2) {
            assert_eq!(f[0], f[1]);
        }
        // Back to flat: bypassed again and the output is the input.
        assert!(!eq.is_active());
        let tail = out.len() - 2 * 4096;
        for (o, i) in out[tail..].iter().zip(&x[tail..]) {
            assert_eq!(o, i);
        }
    }

    const TONE_AMP: f32 = 0.25;

    /// Peak level above ~6 kHz (four 2nd-order high-passes, 48 dB/octave) after the
    /// first 0.1 s. A 200 Hz tone and resonances below 1 kHz drop by more than
    /// 100 dB, so what remains is the broadband energy of a step or a kink.
    fn click_level(x: &[f32], rate: u32) -> f32 {
        let hp = Band::new(BandKind::HighPass, 6000.0, 0.0, DEFAULT_Q);
        let mut eq = ParametricEq::with_settings(rate, &settings(0.0, &[hp; 4]));
        let mut y = x.to_vec();
        eq.process(&mut y, 1);
        y.iter()
            .skip(rate as usize / 10)
            .fold(0.0, |m, v| m.max(v.abs()))
    }

    /// A 200 Hz tone through `eq`, with `change` applied after 0.25 s.
    fn run_with_change(eq: &mut ParametricEq, change: impl Fn(&mut ParametricEq)) -> Vec<f32> {
        let rate = eq.sample_rate();
        let x = sine(200.0, rate, 0.6, TONE_AMP, 1);
        let mut out = Vec::with_capacity(x.len());
        for (i, block) in x.chunks(441).enumerate() {
            if i == 25 {
                change(eq);
            }
            let mut b = block.to_vec();
            eq.process(&mut b, 1);
            out.extend_from_slice(&b);
        }
        out
    }

    #[test]
    fn retuning_a_resonant_band_crossfades_without_a_click() {
        let rate = 44_100;
        // A +24 dB, Q 5 band on the tone moved two octaves up: its stored energy
        // rings out at the new frequency, but the output has no step or kink.
        let start = settings(-24.0, &[Band::new(BandKind::Peak, 200.0, 24.0, 5.0)]);
        let moved = settings(-24.0, &[Band::new(BandKind::Peak, 800.0, 24.0, 5.0)]);
        let mut faded = ParametricEq::with_settings(rate, &start);
        let smooth = run_with_change(&mut faded, |eq| eq.configure(&moved));
        let mut switched = ParametricEq::with_settings(rate, &start);
        switched.set_ramp_ms(0.0);
        let abrupt = run_with_change(&mut switched, |eq| eq.configure(&moved));
        let (soft, hard) = (click_level(&smooth, rate), click_level(&abrupt, rate));
        assert!(soft < TONE_AMP * 1e-5, "crossfade: {soft}");
        assert!(hard > soft * 20.0, "switch {hard} vs crossfade {soft}");
        // Both settle on the new response.
        let tail = smooth.len() - 4410;
        for (a, b) in smooth[tail..].iter().zip(&abrupt[tail..]) {
            assert!((a - b).abs() < 1e-5, "{a} vs {b}");
        }
    }

    #[test]
    fn switching_bands_and_the_equalizer_crossfades_without_a_click() {
        let rate = 44_100;
        let shelf = Band::new(BandKind::LowShelf, 300.0, 12.0, DEFAULT_Q);
        let notch = Band::new(BandKind::Notch, 200.0, 0.0, 2.0);
        let on = settings(-12.0, &[shelf, notch]);
        let off = PeqSettings {
            enabled: false,
            ..on.clone()
        };
        let no_notch = settings(
            -12.0,
            &[
                shelf,
                Band {
                    enabled: false,
                    ..notch
                },
            ],
        );
        let low_pass = settings(0.0, &[Band::new(BandKind::LowPass, 150.0, 0.0, 4.0)]);
        let shelf_kind = settings(
            -12.0,
            &[
                Band {
                    kind: BandKind::HighShelf,
                    ..shelf
                },
                notch,
            ],
        );
        let cases = [
            (&off, &on),
            (&on, &off),
            (&on, &no_notch),
            (&no_notch, &on),
            (&on, &low_pass),
            (&off, &low_pass),
            (&on, &shelf_kind),
        ];
        for (from, to) in cases {
            let mut eq = ParametricEq::with_settings(rate, from);
            let out = run_with_change(&mut eq, |eq| eq.configure(to));
            let level = click_level(&out, rate);
            assert!(level < TONE_AMP * 1e-5, "{from:?} -> {to:?}: {level}");
        }
        // Switched off and faded out: bit-identical again.
        let mut eq = ParametricEq::with_settings(rate, &on);
        let _ = run_with_change(&mut eq, |eq| eq.configure(&off));
        assert!(!eq.is_active());
        let src = white_noise(5000, 0.5, 8);
        let mut buf = src.clone();
        eq.process(&mut buf, 1);
        assert_eq!(buf, src);
    }

    #[test]
    fn fades_take_ten_milliseconds() {
        let rate = 48_000;
        // Preamp: strictly falling for 480 frames (10 ms), then exactly at the target.
        let mut eq = ParametricEq::new(rate);
        eq.configure(&settings(-6.0, &[]));
        let mut buf = vec![1.0f32; 600];
        eq.process(&mut buf, 1);
        let g = db_to_gain(-6.0) as f32;
        for w in buf[..480].windows(2) {
            assert!(w[1] < w[0]);
        }
        assert!(buf[479..].iter().all(|&s| s == g), "{}", buf[479]);
        // A band switched off is gone after 480 frames.
        let band = Band::new(BandKind::Peak, 1000.0, 6.0, 1.0);
        let mut eq = ParametricEq::with_settings(rate, &settings(0.0, &[band]));
        eq.configure(&settings(0.0, &[]));
        let mut noise = white_noise(479, 0.5, 1);
        eq.process(&mut noise, 1);
        assert!(eq.is_active());
        let mut one = [0.25f32];
        eq.process(&mut one, 1);
        assert!(!eq.is_active());
    }

    #[test]
    fn a_change_during_a_fade_follows_it() {
        let rate = 48_000;
        let fs = f64::from(rate);
        let at = |gain: f32| Band::new(BandKind::Peak, 1000.0, gain, 1.0);
        let mut eq = ParametricEq::new(rate);
        eq.configure(&settings(0.0, &[at(6.0)]));
        let mut noise = white_noise(100, 0.5, 5);
        eq.process(&mut noise, 1);
        eq.configure(&settings(0.0, &[at(12.0)]));
        // The first fade (to +6 dB) ends at frame 480, then the second one runs.
        let mut noise = white_noise(380, 0.5, 6);
        eq.process(&mut noise, 1);
        assert!(eq.ramps[0].fading);
        assert_eq!(eq.ramps[0].next, Coeffs::design(&at(12.0), fs));
        let mut noise = white_noise(479, 0.5, 7);
        eq.process(&mut noise, 1);
        assert!(eq.ramps[0].fading);
        let mut noise = white_noise(1, 0.5, 8);
        eq.process(&mut noise, 1);
        assert!(!eq.ramps[0].fading);
        assert_eq!(eq.ramps[0].cur, Coeffs::design(&at(12.0), fs));
        assert_eq!(eq.fading, 0);
    }

    #[test]
    fn channels_are_independent_and_layout_changes_reset() {
        let rate = 44_100;
        let band = Band::new(BandKind::Peak, 440.0, 8.0, 1.0);
        let mut eq = ParametricEq::with_settings(rate, &settings(-2.0, &[band]));
        let mono = sine(440.0, rate, 0.2, 0.5, 1);
        let mut buf: Vec<f32> = mono.iter().flat_map(|&v| [v, 0.0]).collect();
        eq.process(&mut buf, 2);
        assert!(buf.iter().skip(1).step_by(2).all(|&s| s == 0.0));
        assert!(buf.iter().step_by(2).any(|&s| s.abs() > 0.5));
        // 8 channels are filtered, 9 pass through, 0 is a no-op.
        let src = white_noise(8 * 100, 0.5, 2);
        let mut eight = src.clone();
        eq.process(&mut eight, 8);
        assert_ne!(eight, src);
        let mut nine = white_noise(9 * 100, 0.5, 2);
        let copy = nine.clone();
        eq.process(&mut nine, 9);
        assert_eq!(nine, copy);
        eq.process(&mut nine, 0);
        assert_eq!(nine, copy);
        // Mono after stereo: same result as a fresh equalizer.
        let mut fresh = ParametricEq::with_settings(rate, &settings(-2.0, &[band]));
        let (mut a, mut b) = (mono.clone(), mono);
        eq.process(&mut a, 1);
        fresh.process(&mut b, 1);
        assert_eq!(a, b);
    }

    #[test]
    fn partial_frame_is_left_untouched() {
        let mut eq = ParametricEq::with_settings(44_100, &settings(-6.0, &[]));
        let mut buf = vec![1.0f32; 5];
        eq.process(&mut buf, 2);
        assert!(buf[0] < 0.6);
        assert_eq!(buf[4], 1.0);
    }

    #[test]
    fn nan_input_recovers_and_silence_flushes_to_zero() {
        let bands = [
            Band::new(BandKind::Peak, 60.0, 12.0, 4.0),
            Band::new(BandKind::HighShelf, 8000.0, -12.0, 0.7),
            Band::new(BandKind::LowPass, 15_000.0, 0.0, 0.7),
        ];
        let mut eq = ParametricEq::with_settings(44_100, &settings(0.0, &bands));
        let mut buf = vec![0.5f32; 256];
        buf[100] = f32::NAN;
        eq.process(&mut buf, 1);
        let mut next = sine(500.0, 44_100, 0.05, 0.5, 1);
        eq.process(&mut next, 1);
        assert!(next.iter().all(|s| s.is_finite()));
        // Also during a fade.
        eq.configure(&settings(-3.0, &bands[..1]));
        let mut buf = vec![0.5f32; 256];
        buf[10] = f32::NAN;
        eq.process(&mut buf, 1);
        let mut next = sine(500.0, 44_100, 0.05, 0.5, 1);
        eq.process(&mut next, 1);
        assert!(next.iter().all(|s| s.is_finite()));
        let mut silence = vec![0.0f32; 44_100 * 30];
        eq.process(&mut silence, 1);
        let mut probe = vec![0.0f32; 512];
        eq.process(&mut probe, 1);
        assert!(probe.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn max_boost_and_recommended_preamp() {
        let single = settings(0.0, &[Band::new(BandKind::Peak, 1000.0, 6.0, 1.0)]);
        assert_close(single.max_boost_db(), 6.0, 0.001, "single peak");
        assert_eq!(single.recommended_preamp_db(), -6.0);
        // Two overlapping peaks add up between them.
        let pair = settings(
            0.0,
            &[
                Band::new(BandKind::Peak, 1000.0, 6.0, 0.7),
                Band::new(BandKind::Peak, 1400.0, 6.0, 0.7),
            ],
        );
        let pair_max = pair.max_boost_db();
        let dense = (0..20_000)
            .map(|i| pair.response_db(800.0 + f64::from(i) * 0.05, REFERENCE_RATE))
            .fold(f64::MIN, f64::max);
        assert_close(pair_max, dense, 0.001, "overlap");
        assert!(pair_max > 11.0);
        // A narrow peak between grid points is found.
        let narrow = settings(0.0, &[Band::new(BandKind::Peak, 3333.0, 3.3, 20.0)]);
        assert_close(narrow.max_boost_db(), 3.3, 0.001, "narrow");
        assert_eq!(narrow.recommended_preamp_db(), -3.3);
        // Cuts only: nothing to make room for.
        let cut = settings(-3.0, &[Band::new(BandKind::Peak, 1000.0, -6.0, 1.0)]);
        assert_eq!(cut.max_boost_db(), 0.0);
        assert_eq!(cut.recommended_preamp_db(), 0.0);
        // A low shelf boost is highest at the bottom of the range.
        let shelf = settings(0.0, &[Band::new(BandKind::LowShelf, 105.0, 6.4, 0.7)]);
        let at_20 = shelf.response_db(20.0, REFERENCE_RATE);
        assert_close(shelf.max_boost_db(), at_20, 1e-6, "shelf");
        // Huge boosts are limited to the preamp range.
        let loud: Vec<Band> = (0..4)
            .map(|_| Band::new(BandKind::Peak, 500.0, 24.0, 1.0))
            .collect();
        assert_eq!(settings(0.0, &loud).recommended_preamp_db(), -24.0);
        // The equalizer gives the same answer at its own rate.
        let eq = ParametricEq::with_settings(REFERENCE_RATE, &single);
        assert_close(eq.max_boost_db(), single.max_boost_db(), 1e-9, "eq");
        assert_eq!(eq.recommended_preamp_db(), -6.0);
    }

    #[test]
    fn curve_matches_point_responses() {
        let s = settings(
            -4.0,
            &[
                Band::new(BandKind::LowShelf, 90.0, 5.0, 0.7),
                Band::new(BandKind::Peak, 2500.0, -3.0, 2.0),
                Band::new(BandKind::HighPass, 20.0, 0.0, 0.7),
            ],
        );
        let freqs = [10.0, 50.0, 1000.0, 2500.0, 19_000.0];
        let curve = s.curve_db(&freqs, 44_100);
        for (f, c) in freqs.iter().zip(&curve) {
            assert_close(*c, s.response_db(*f, 44_100), 1e-9, "curve");
        }
        // Disabled bands drop out; the master switch is ignored.
        let mut off = s.clone();
        off.enabled = false;
        off.bands[1].enabled = false;
        assert_close(
            off.response_db(2500.0, 44_100),
            s.response_db(2500.0, 44_100) + 3.0,
            0.01,
            "disabled band",
        );
    }

    #[test]
    fn settings_round_trip_through_toml_and_json() {
        let s = PeqSettings {
            enabled: true,
            preamp_db: -6.1,
            bands: vec![
                Band::new(BandKind::LowShelf, 105.0, 6.4, 0.7),
                Band {
                    enabled: false,
                    ..Band::new(BandKind::Notch, 3169.0, 0.0, 3.89)
                },
                Band::new(BandKind::HighPass, 20.0, 0.0, DEFAULT_Q),
            ],
        };
        let text = toml::to_string(&s).expect("toml");
        assert!(text.contains("preamp_db = -6.1\n"), "{text}");
        assert!(text.contains("kind = \"low_shelf\""), "{text}");
        assert!(text.contains("q = 0.7\n"), "{text}");
        let back: PeqSettings = toml::from_str(&text).expect("parse toml");
        assert_eq!(back, s);
        let json = serde_json::to_string(&s).expect("json");
        let back: PeqSettings = serde_json::from_str(&json).expect("parse json");
        assert_eq!(back, s);
        // Missing keys take their defaults; spellings are case-insensitive.
        let partial: PeqSettings =
            toml::from_str("enabled = true\n[[bands]]\nkind = \"HIGH_SHELF\"\ngain_db = 2\n")
                .expect("partial");
        assert_eq!(
            partial.bands,
            vec![Band {
                kind: BandKind::HighShelf,
                gain_db: 2.0,
                ..Band::default()
            }]
        );
        assert!(toml::from_str::<PeqSettings>("[[bands]]\nkind = \"wobble\"\n").is_err());
        assert_eq!(BandKind::parse(" Band_Pass "), Some(BandKind::BandPass));
        assert_eq!(BandKind::ALL.len(), 7);
    }

    #[test]
    fn smoothstep_shape() {
        assert_eq!(smoothstep(0.0), 0.0);
        assert_eq!(smoothstep(1.0), 1.0);
        assert_eq!(smoothstep(0.5), 0.5);
        assert_eq!(smoothstep(-1.0), 0.0);
        assert_eq!(smoothstep(2.0), 1.0);
        let slope_end = (smoothstep(1.0) - smoothstep(1.0 - 1e-6)) / 1e-6;
        assert!(slope_end < 1e-5);
    }
}
