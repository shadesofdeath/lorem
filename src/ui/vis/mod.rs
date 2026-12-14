//! Visualization panels of the custom layout (Faz 32): spectrum, peak meter,
//! spectrogram and oscilloscope.
//!
//! The samples come from the engine's tap ([`crate::audio::tap`]): what reaches
//! the device, read up to the frame being heard. Without an engine (the demo
//! fixture, snapshots) a synthetic signal stands in ([`synth`]). The controller
//! calls [`VisState::tick`] from its visualization timer — only while playing with
//! a panel on screen — and repaints the panels' rectangles; painting
//! ([`paint`]) only reads this state.

pub mod fft;
pub mod paint;
pub mod synth;

use super::layout_c::{self, Panel};
use crate::audio::tap::{Status, Tap, MAX_CHANNELS};
use crate::geom::Rect;
use std::cell::RefCell;

/// The four panels.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VisKind {
    Spectrum,
    PeakMeter,
    Spectrogram,
    Oscilloscope,
}

impl VisKind {
    pub const ALL: [VisKind; 4] = [
        VisKind::Spectrum,
        VisKind::PeakMeter,
        VisKind::Spectrogram,
        VisKind::Oscilloscope,
    ];

    pub fn panel(self) -> Panel {
        match self {
            VisKind::Spectrum => Panel::Spectrum,
            VisKind::PeakMeter => Panel::PeakMeter,
            VisKind::Spectrogram => Panel::Spectrogram,
            VisKind::Oscilloscope => Panel::Oscilloscope,
        }
    }

    pub fn of(p: Panel) -> Option<VisKind> {
        VisKind::ALL.into_iter().find(|k| k.panel() == p)
    }

    /// The panel's name (its calm state, the Customize Layout dialog).
    pub fn name(self) -> &'static str {
        match self {
            VisKind::Spectrum => crate::t!("vis.spectrum"),
            VisKind::PeakMeter => crate::t!("vis.peak_meter"),
            VisKind::Spectrogram => crate::t!("vis.spectrogram"),
            VisKind::Oscilloscope => crate::t!("vis.oscilloscope"),
        }
    }

    /// The panel's area in the custom layout (empty when it is not shown).
    pub fn rect(self, r: &layout_c::Rects) -> Rect {
        r.panel(self.panel())
    }
}

/// Spectrum bar counts of the context menu (0: as many as the width fits).
pub const BAR_CHOICES: [u16; 5] = [0, 16, 32, 64, 128];
/// Ranges (dB below full scale) of the spectrum and the spectrogram.
pub const RANGE_CHOICES: [u8; 3] = [60, 90, 120];
/// Ranges of the peak meter.
pub const METER_RANGES: [u8; 3] = [40, 60, 90];
/// Oscilloscope time spans in milliseconds.
pub const SCOPE_SPANS: [u8; 3] = [10, 20, 40];
/// Refresh rates of Preferences › Display (`display.vis_refresh_hz`).
pub const REFRESH_CHOICES: [u32; 2] = [30, 60];

/// The panels' options (their context menus; `state.toml [visualization]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Options {
    /// Spectrum bars: 0 follows the width, else one of [`BAR_CHOICES`].
    pub bars: u16,
    pub spectrum_peaks: bool,
    pub spectrum_range: u8,
    pub meter_peaks: bool,
    pub meter_range: u8,
    pub spectrogram_range: u8,
    /// Oscilloscope: left and right overlaid (else their mix).
    pub scope_stereo: bool,
    pub scope_ms: u8,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            bars: 0,
            spectrum_peaks: true,
            spectrum_range: 90,
            meter_peaks: true,
            meter_range: 60,
            spectrogram_range: 90,
            scope_stereo: false,
            scope_ms: 20,
        }
    }
}

/// `v` when it is one of `choices`, else `fallback`.
fn pick<T: Copy + PartialEq>(v: T, choices: &[T], fallback: T) -> T {
    if choices.contains(&v) {
        v
    } else {
        fallback
    }
}

impl Options {
    /// Every value one of its choices (unknown ones fall back to the defaults).
    pub fn sanitized(self) -> Options {
        let d = Options::default();
        Options {
            bars: pick(self.bars, &BAR_CHOICES, d.bars),
            spectrum_range: pick(self.spectrum_range, &RANGE_CHOICES, d.spectrum_range),
            meter_range: pick(self.meter_range, &METER_RANGES, d.meter_range),
            spectrogram_range: pick(self.spectrogram_range, &RANGE_CHOICES, d.spectrogram_range),
            scope_ms: pick(self.scope_ms, &SCOPE_SPANS, d.scope_ms),
            ..self
        }
    }

    /// Applies a context menu command; `true` when something changed.
    pub fn apply(&mut self, cmd: VisCmd) -> bool {
        let before = *self;
        match cmd {
            VisCmd::Bars(n) => self.bars = n,
            VisCmd::SpectrumPeaks => self.spectrum_peaks = !self.spectrum_peaks,
            VisCmd::MeterPeaks => self.meter_peaks = !self.meter_peaks,
            VisCmd::Range(VisKind::PeakMeter, db) => self.meter_range = db,
            VisCmd::Range(VisKind::Spectrogram, db) => self.spectrogram_range = db,
            VisCmd::Range(_, db) => self.spectrum_range = db,
            VisCmd::ScopeStereo(on) => self.scope_stereo = on,
            VisCmd::ScopeSpan(ms) => self.scope_ms = ms,
        }
        *self = self.sanitized();
        *self != before
    }

    /// The dB range a panel shows.
    pub fn range(&self, kind: VisKind) -> f32 {
        f32::from(match kind {
            VisKind::PeakMeter => self.meter_range,
            VisKind::Spectrogram => self.spectrogram_range,
            _ => self.spectrum_range,
        })
    }
}

/// Commands of the panels' context menus.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum VisCmd {
    Bars(u16),
    SpectrumPeaks,
    MeterPeaks,
    /// Range in dB of a panel.
    Range(VisKind, u8),
    ScopeStereo(bool),
    ScopeSpan(u8),
}

/// What the panels show.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// Stopped (or nothing heard yet): the calm empty state.
    #[default]
    Idle,
    /// The analysis of what is heard (kept while paused).
    Live,
    /// A DSD stream over DoP: nothing to analyse, a short note.
    Dop,
}

/// Where the samples come from: the engine's tap or the synthetic signal.
pub trait Source {
    fn status(&self) -> Option<Status>;
    /// See [`Tap::read`].
    fn read(&self, st: &Status, end: u64, out: &mut [f32]) -> usize;
}

impl Source for Tap {
    fn status(&self) -> Option<Status> {
        Tap::status(self)
    }

    fn read(&self, st: &Status, end: u64, out: &mut [f32]) -> usize {
        Tap::read(self, st, end, out)
    }
}

/// Fine log-frequency bands the analysis keeps (bars and spectrogram rows are
/// taken from them).
pub const BANDS: usize = 512;
pub const F_LO: f32 = 20.0;
pub const F_HI: f32 = 20_000.0;
/// Level of silence (dBFS) in the smoothed values.
pub const FLOOR_DB: f32 = -200.0;
/// Falls in dB per second: spectrum bars, held peaks, meter bars.
const BAR_FALL: f32 = 40.0;
const PEAK_FALL: f32 = 24.0;
const METER_FALL: f32 = 24.0;
/// Seconds a peak is held before it falls; seconds the clip mark stays lit.
const PEAK_HOLD: f32 = 0.8;
const METER_HOLD: f32 = 1.5;
const CLIP_HOLD: f32 = 2.0;
/// Window of the meter's RMS.
const RMS_SECONDS: f32 = 0.1;
/// Longest step of the smoothing (a stall or a seek does not jump).
const MAX_DT: f32 = 0.25;

/// Where the FFT bins of one fine band are.
#[derive(Copy, Clone, Debug, PartialEq)]
struct BandMap {
    /// Bins `lo..=hi` when the band holds at least one; else `lo` and `lo + 1`
    /// interpolated with `frac` at the band's centre.
    lo: u32,
    hi: u32,
    frac: f32,
    interp: bool,
    /// Above the Nyquist frequency: silent.
    none: bool,
}

/// Lower edge of fine band `i` (`i == BANDS`: the top edge) in Hz.
pub fn band_edge(i: usize) -> f32 {
    F_LO * (F_HI / F_LO).powf(i as f32 / BANDS as f32)
}

/// Horizontal position (0..1) of frequency `f` on the panels' log axis.
pub fn freq_pos(f: f32) -> f32 {
    ((f / F_LO).ln() / (F_HI / F_LO).ln()).clamp(0.0, 1.0)
}

fn band_maps(rate: u32, n: usize) -> Vec<BandMap> {
    let bin_hz = rate as f32 / n as f32;
    let last = (n / 2) as u32;
    (0..BANDS)
        .map(|i| {
            let (f0, f1) = (band_edge(i), band_edge(i + 1));
            if f0 >= rate as f32 / 2.0 {
                return BandMap {
                    lo: 0,
                    hi: 0,
                    frac: 0.0,
                    interp: false,
                    none: true,
                };
            }
            let (k0, k1) = (f0 / bin_hz, f1 / bin_hz);
            let lo = k0.ceil() as u32;
            let hi = (k1.floor() as u32).min(last);
            if lo <= hi && k1.floor() >= k0.ceil() {
                BandMap {
                    lo,
                    hi,
                    frac: 0.0,
                    interp: false,
                    none: false,
                }
            } else {
                let kc = (f0 * f1).sqrt() / bin_hz;
                let base = (kc.floor() as u32).min(last.saturating_sub(1));
                BandMap {
                    lo: base,
                    hi: base + 1,
                    frac: (kc - base as f32).clamp(0.0, 1.0),
                    interp: true,
                    none: false,
                }
            }
        })
        .collect()
}

/// Amplitude to dBFS, silence at [`FLOOR_DB`].
pub fn to_db(amplitude: f32) -> f32 {
    fft::db(amplitude).max(FLOOR_DB)
}

/// Fraction (0..1) of a panel's height or width for `db` in a `range` dB scale.
pub fn db_frac(db: f32, range: f32) -> f32 {
    ((db + range) / range).clamp(0.0, 1.0)
}

/// Level per fine band and its held peaks (dBFS).
#[derive(Clone, Debug, PartialEq)]
pub struct Spectrum {
    /// Smoothed: instant rise, [`BAR_FALL`] dB/s fall.
    pub level: Vec<f32>,
    pub peak: Vec<f32>,
    hold: Vec<f32>,
    /// This tick's unsmoothed levels (the spectrogram's column).
    pub raw: Vec<f32>,
}

impl Default for Spectrum {
    fn default() -> Spectrum {
        Spectrum {
            level: vec![FLOOR_DB; BANDS],
            peak: vec![FLOOR_DB; BANDS],
            hold: vec![0.0; BANDS],
            raw: vec![FLOOR_DB; BANDS],
        }
    }
}

impl Spectrum {
    /// Takes this tick's `raw` levels into the smoothed ones after `dt` seconds.
    fn smooth(&mut self, dt: f32) {
        for i in 0..BANDS {
            let raw = self.raw[i];
            self.level[i] = raw.max(self.level[i] - BAR_FALL * dt).max(FLOOR_DB);
            fall_peak(
                &mut self.peak[i],
                &mut self.hold[i],
                raw,
                dt,
                PEAK_HOLD,
                PEAK_FALL,
            );
        }
    }

    /// Highest smoothed level and held peak of fine bands `from..to`.
    pub fn range_max(&self, from: usize, to: usize) -> (f32, f32) {
        let to = to.clamp(from + 1, BANDS);
        let from = from.min(to - 1);
        let level = self.level[from..to]
            .iter()
            .copied()
            .fold(FLOOR_DB, f32::max);
        let peak = self.peak[from..to].iter().copied().fold(FLOOR_DB, f32::max);
        (level, peak)
    }
}

/// A held peak: rises at once, stays `hold` seconds, then falls `fall` dB/s.
fn fall_peak(peak: &mut f32, left: &mut f32, v: f32, dt: f32, hold: f32, fall: f32) {
    if v >= *peak {
        *peak = v;
        *left = hold;
    } else if *left > 0.0 {
        *left -= dt;
    } else {
        *peak = (*peak - fall * dt).max(v).max(FLOOR_DB);
    }
}

/// Peak meter of up to [`MAX_CHANNELS`] channels (dBFS).
#[derive(Clone, Debug, PartialEq)]
pub struct Meter {
    pub channels: usize,
    /// Highest sample since the last tick, smoothed (instant rise).
    pub peak: [f32; MAX_CHANNELS],
    /// RMS of the last [`RMS_SECONDS`], smoothed the same way.
    pub rms: [f32; MAX_CHANNELS],
    /// Held peak and its seconds left.
    pub hold: [f32; MAX_CHANNELS],
    hold_left: [f32; MAX_CHANNELS],
    /// Seconds the clip mark stays lit (a sample reached 0 dBFS).
    pub clip: [f32; MAX_CHANNELS],
}

impl Default for Meter {
    fn default() -> Meter {
        Meter {
            channels: 2,
            peak: [FLOOR_DB; MAX_CHANNELS],
            rms: [FLOOR_DB; MAX_CHANNELS],
            hold: [FLOOR_DB; MAX_CHANNELS],
            hold_left: [0.0; MAX_CHANNELS],
            clip: [0.0; MAX_CHANNELS],
        }
    }
}

impl Meter {
    /// Updates channel `c` with the highest absolute sample of the new frames and
    /// the RMS of the recent ones, `dt` seconds after the last tick.
    pub fn update(&mut self, c: usize, peak: f32, rms: f32, dt: f32) {
        let (p, r) = (to_db(peak), to_db(rms));
        self.peak[c] = p.max(self.peak[c] - METER_FALL * dt).max(FLOOR_DB);
        self.rms[c] = r.max(self.rms[c] - METER_FALL * dt).max(FLOOR_DB);
        fall_peak(
            &mut self.hold[c],
            &mut self.hold_left[c],
            p,
            dt,
            METER_HOLD,
            METER_FALL,
        );
        if peak >= 1.0 {
            self.clip[c] = CLIP_HOLD;
        } else {
            self.clip[c] = (self.clip[c] - dt).max(0.0);
        }
    }
}

/// Peak and RMS of channel `c` in interleaved `buf` (`ch` channels): the peak over
/// the last `peak_frames` frames, the RMS over the last `rms_frames`.
pub fn peak_rms(
    buf: &[f32],
    ch: usize,
    c: usize,
    peak_frames: usize,
    rms_frames: usize,
) -> (f32, f32) {
    let frames = buf.len() / ch.max(1);
    let peak_from = frames - peak_frames.clamp(1, frames.max(1)).min(frames);
    let rms_from = frames - rms_frames.clamp(1, frames.max(1)).min(frames);
    let mut peak = 0.0f32;
    let mut sum = 0.0f64;
    for f in rms_from.min(peak_from)..frames {
        let s = buf[f * ch + c];
        if f >= peak_from {
            peak = peak.max(s.abs());
        }
        if f >= rms_from {
            sum += f64::from(s) * f64::from(s);
        }
    }
    let n = frames - rms_from;
    let rms = if n > 0 {
        (sum / n as f64).sqrt() as f32
    } else {
        0.0
    };
    (peak, rms)
}

/// Intensity columns of the spectrogram (one per tick, newest on the right) and
/// the image painting makes of them.
#[derive(Debug)]
pub struct Spectrogram {
    pub w: usize,
    pub h: usize,
    /// `w` columns of `h` intensities (row 0 at the top: the highest frequency),
    /// a ring whose next column is `head`.
    cols: Vec<u8>,
    head: usize,
    /// Columns written so far (painting catches up from its last one).
    pub rev: u64,
    /// The image painting keeps up to date ([`paint`]).
    pub(crate) image: RefCell<paint::SpectrogramImage>,
}

impl Default for Spectrogram {
    fn default() -> Spectrogram {
        Spectrogram {
            w: 0,
            h: 0,
            cols: Vec::new(),
            head: 0,
            rev: 0,
            image: RefCell::new(paint::SpectrogramImage::new()),
        }
    }
}

impl Spectrogram {
    /// Resizes to `w`×`h` pixels, keeping the newest columns (scaled vertically).
    pub fn fit(&mut self, w: usize, h: usize) {
        if (w, h) == (self.w, self.h) {
            return;
        }
        let mut cols = vec![0u8; w * h];
        if self.w > 0 && self.h > 0 && h > 0 {
            for j in 0..w.min(self.w) {
                let old = self.column(self.w - 1 - j);
                let dst = (w - 1 - j) * h;
                for y in 0..h {
                    cols[dst + y] = old[y * self.h / h];
                }
            }
        }
        self.cols = cols;
        self.w = w;
        self.h = h;
        self.head = 0;
        self.rev += 1;
        self.image.borrow_mut().invalidate();
    }

    /// Column `x` (0: the oldest kept) top to bottom.
    pub fn column(&self, x: usize) -> &[u8] {
        let i = (self.head + x) % self.w.max(1);
        &self.cols[i * self.h..(i + 1) * self.h]
    }

    /// Adds the newest column from fine band levels (dBFS) in a `range` dB scale.
    fn push(&mut self, raw: &[f32], range: f32) {
        if self.w == 0 || self.h == 0 {
            return;
        }
        let h = self.h;
        let col = &mut self.cols[self.head * h..(self.head + 1) * h];
        for (y, v) in col.iter_mut().enumerate() {
            // Row y covers the fine bands of its slice of the log axis (top: high).
            let a = (h - 1 - y) * BANDS / h;
            let b = ((h - y) * BANDS / h).max(a + 1);
            let db = raw[a..b.min(BANDS)]
                .iter()
                .copied()
                .fold(FLOOR_DB, f32::max);
            *v = (db_frac(db, range) * 255.0).round() as u8;
        }
        self.head = (self.head + 1) % self.w;
        self.rev += 1;
    }

    fn clear(&mut self) {
        self.cols.fill(0);
        self.head = 0;
        self.rev += 1;
        self.image.borrow_mut().invalidate();
    }
}

/// The oscilloscope's samples: the last span from a rising zero crossing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    /// Left (or the mix) and right (empty when mixed) samples.
    pub left: Vec<f32>,
    pub right: Vec<f32>,
}

/// Index in `mono` where a span of `span` samples starts so that it ends as late as
/// possible and starts on a rising zero crossing (a stable picture); `None` when
/// none is within `look` samples before the latest start.
pub fn trigger(mono: &[f32], span: usize, look: usize) -> Option<usize> {
    let latest = mono.len().checked_sub(span)?;
    let earliest = latest.saturating_sub(look).max(1);
    (earliest..=latest)
        .rev()
        .find(|&i| mono[i - 1] < 0.0 && mono[i] >= 0.0)
}

/// Which panels are on screen and their sizes (physical pixels).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub spectrum: bool,
    pub meter: bool,
    pub spectrogram: Option<(usize, usize)>,
    pub scope: bool,
}

impl Shown {
    /// The panels the custom layout shows (`r`, zero sizes when hidden).
    pub fn of(r: &layout_c::Rects, scale: f32) -> Shown {
        let inner = paint::spectrogram_area(r.spectrogram, scale);
        Shown {
            spectrum: !r.spectrum.is_empty(),
            meter: !r.peak_meter.is_empty(),
            spectrogram: (!r.spectrogram.is_empty())
                .then(|| (inner.w.max(0) as usize, inner.h.max(0) as usize)),
            scope: !r.oscilloscope.is_empty(),
        }
    }

    pub fn any(&self) -> bool {
        self.spectrum || self.meter || self.spectrogram.is_some() || self.scope
    }
}

/// Everything the panels show plus the analysis' work buffers.
pub struct VisState {
    pub opts: Options,
    pub mode: Mode,
    pub spectrum: Spectrum,
    pub meter: Meter,
    pub spectrogram: Spectrogram,
    pub scope: Scope,
    /// Device run and format the analysis follows.
    gen: u64,
    rate: u32,
    channels: usize,
    /// Last frame analysed.
    heard: u64,
    fft: fft::Fft,
    maps: Vec<BandMap>,
    buf: Vec<f32>,
    mono: Vec<f32>,
    amps: Vec<f32>,
}

impl Default for VisState {
    fn default() -> VisState {
        VisState::new(Options::default())
    }
}

impl std::fmt::Debug for VisState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisState")
            .field("opts", &self.opts)
            .field("mode", &self.mode)
            .field("rate", &self.rate)
            .field("heard", &self.heard)
            .finish_non_exhaustive()
    }
}

impl VisState {
    pub fn new(opts: Options) -> VisState {
        VisState {
            opts: opts.sanitized(),
            mode: Mode::Idle,
            spectrum: Spectrum::default(),
            meter: Meter::default(),
            spectrogram: Spectrogram::default(),
            scope: Scope::default(),
            gen: 0,
            rate: 0,
            channels: 0,
            heard: 0,
            fft: fft::Fft::new(2),
            maps: Vec::new(),
            buf: Vec::new(),
            mono: Vec::new(),
            amps: Vec::new(),
        }
    }

    /// Back to the calm empty state (stopped); `true` when something changed.
    pub fn reset(&mut self) -> bool {
        if self.mode == Mode::Idle && self.gen == 0 {
            return false;
        }
        self.mode = Mode::Idle;
        self.spectrum = Spectrum::default();
        let channels = self.meter.channels;
        self.meter = Meter {
            channels,
            ..Meter::default()
        };
        self.spectrogram.clear();
        self.scope = Scope::default();
        self.gen = 0;
        self.heard = 0;
        true
    }

    /// Follows the panels' sizes (the spectrogram's buffer).
    pub fn fit(&mut self, shown: &Shown) {
        if let Some((w, h)) = shown.spectrogram {
            self.spectrogram.fit(w, h);
        }
    }

    /// Prepares the buffers for a device format.
    fn follow(&mut self, st: &Status) {
        let ch = st.channels.clamp(1, MAX_CHANNELS);
        if st.gen == self.gen && st.rate == self.rate && ch == self.channels {
            return;
        }
        let n = fft::size_for(st.rate);
        if self.fft.n() != n || self.rate != st.rate {
            self.fft = fft::Fft::new(n);
            self.maps = band_maps(st.rate, n);
            self.amps = vec![0.0; n / 2 + 1];
        }
        self.buf = vec![0.0; n * ch];
        self.mono = vec![0.0; n];
        self.gen = st.gen;
        self.rate = st.rate;
        self.channels = ch;
        self.heard = st.heard;
        self.meter.channels = ch;
    }

    /// Analyses what was heard since the last tick for the panels in `shown`;
    /// `true` when the panels changed (repaint them).
    pub fn tick(&mut self, src: &dyn Source, shown: &Shown) -> bool {
        self.fit(shown);
        let Some(st) = src.status() else {
            return self.reset();
        };
        if st.dop {
            let changed = self.mode != Mode::Dop;
            if changed {
                self.reset();
                self.mode = Mode::Dop;
            }
            return changed;
        }
        let fresh = st.gen != self.gen;
        self.follow(&st);
        let new = st.heard.saturating_sub(self.heard);
        if !fresh && new == 0 && self.mode == Mode::Live {
            return false;
        }
        let rate = st.rate.max(1) as f32;
        let dt = if fresh || st.heard < self.heard {
            1.0 / 30.0
        } else {
            (new as f32 / rate).min(MAX_DT)
        };
        self.heard = st.heard;
        let ch = self.channels;
        let got = src.read(&st, st.heard, &mut self.buf);
        if got == 0 && self.mode != Mode::Live {
            // Nothing copied yet (the tap just started): stay calm.
            return false;
        }
        self.mode = Mode::Live;
        let n = self.mono.len();
        for (f, m) in self.mono.iter_mut().enumerate() {
            let frame = &self.buf[f * ch..(f + 1) * ch];
            *m = frame.iter().sum::<f32>() / ch as f32;
        }
        if shown.meter {
            // A fresh run has no previous tick: the whole window counts.
            let peak_frames = if fresh { n } else { (new as usize).clamp(1, n) };
            let rms_frames = (rate * RMS_SECONDS) as usize;
            for c in 0..ch {
                let (p, r) = peak_rms(&self.buf, ch, c, peak_frames, rms_frames);
                self.meter.update(c, p, r, dt);
            }
        }
        if shown.spectrum || shown.spectrogram.is_some() {
            self.fft.amplitudes(&self.mono, &mut self.amps);
            for (i, m) in self.maps.iter().enumerate() {
                self.spectrum.raw[i] = to_db(band_amplitude(m, &self.amps));
            }
            self.spectrum.smooth(dt);
            if shown.spectrogram.is_some() {
                let range = self.opts.range(VisKind::Spectrogram);
                self.spectrogram.push(&self.spectrum.raw, range);
            }
        }
        if shown.scope {
            self.scope_from_buffer(rate);
        }
        true
    }

    /// The oscilloscope's samples from the analysis buffer.
    fn scope_from_buffer(&mut self, rate: f32) {
        let n = self.mono.len();
        let span = ((rate * f32::from(self.opts.scope_ms) / 1000.0) as usize).clamp(2, n);
        let look = ((rate / 40.0) as usize).min(n - span);
        let start = trigger(&self.mono, span, look).unwrap_or(n - span);
        let ch = self.channels;
        self.scope.left.clear();
        self.scope.right.clear();
        if self.opts.scope_stereo && ch >= 2 {
            for f in start..start + span {
                self.scope.left.push(self.buf[f * ch]);
                self.scope.right.push(self.buf[f * ch + 1]);
            }
        } else {
            self.scope
                .left
                .extend_from_slice(&self.mono[start..start + span]);
        }
    }

    /// The scope follows a new channel choice at once from the last analysis.
    pub fn options_changed(&mut self) {
        if self.mode == Mode::Live && self.rate > 0 {
            let rate = self.rate as f32;
            self.scope_from_buffer(rate);
        }
    }
}

/// Snapshot mode: the panels as after a run of refreshes (30 per second) of the
/// synthetic signal up to playback position `ms` — enough for the spectrogram's
/// width and the held peaks — so pictures are complete and reproducible.
/// `playing`: playing or paused (stopped is the calm state).
pub fn prime(v: &mut VisState, shown: &Shown, playing: bool, ms: u64) {
    if !shown.any() || !playing {
        v.reset();
        return;
    }
    let ticks = shown.spectrogram.map_or(0, |(w, _)| w) + 45;
    let end = synth::Synth::at_ms(ms, true).heard;
    let step = u64::from(synth::RATE) / 30;
    let first = end.saturating_sub((ticks as u64 - 1) * step);
    let mut src = synth::Rendered::new(first.saturating_sub(fft::MAX_N as u64), end);
    for i in (0..ticks as u64).rev() {
        src.heard = end.saturating_sub(i * step);
        v.tick(&src, shown);
    }
}

/// Amplitude of one fine band: its highest bin, or the interpolation at its
/// centre when it is narrower than a bin.
fn band_amplitude(m: &BandMap, amps: &[f32]) -> f32 {
    if m.none || amps.is_empty() {
        return 0.0;
    }
    let get = |k: u32| amps.get(k as usize).copied().unwrap_or(0.0);
    if m.interp {
        get(m.lo) * (1.0 - m.frac) + get(m.hi) * m.frac
    } else {
        (m.lo..=m.hi).map(get).fold(0.0, f32::max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_and_kinds_map_both_ways() {
        for k in VisKind::ALL {
            assert_eq!(VisKind::of(k.panel()), Some(k));
        }
        assert_eq!(VisKind::of(Panel::Lyrics), None);
        assert_eq!(VisKind::of(Panel::Library), None);
    }

    #[test]
    fn bands_cover_the_log_axis() {
        assert!((band_edge(0) - 20.0).abs() < 1e-3);
        assert!((band_edge(BANDS) - 20_000.0).abs() < 0.5);
        assert!((band_edge(BANDS / 2) - 632.456).abs() < 0.01);
        assert!((freq_pos(200.0) - 1.0 / 3.0).abs() < 1e-4);
        assert!((freq_pos(2000.0) - 2.0 / 3.0).abs() < 1e-4);
        assert_eq!(freq_pos(5.0), 0.0);
        assert_eq!(freq_pos(30_000.0), 1.0);
        // 48 kHz, 4096 points: narrow low bands interpolate, wide ones take bins.
        let maps = band_maps(48_000, 4096);
        assert!(maps[0].interp && !maps[0].none);
        let top = maps[BANDS - 1];
        assert!(!top.interp && top.lo <= top.hi);
        // 1 kHz is bin 85.33: its band holds bin 85 or interpolates around it.
        let i = (freq_pos(1000.0) * BANDS as f32) as usize;
        assert!((84..=86).contains(&maps[i].lo), "{:?}", maps[i]);
        // 22.05 kHz Nyquist at 44.1 kHz is above 20 kHz: every band is mapped.
        assert!(band_maps(44_100, 4096).iter().all(|m| !m.none));
        // 8 kHz: everything above 4 kHz is silent.
        let low = band_maps(8_000, 1024);
        assert!(low[BANDS - 1].none && !low[0].none);
    }

    #[test]
    fn db_conversion_and_scale() {
        assert_eq!(to_db(1.0), 0.0);
        assert!((to_db(0.5) + 6.0206).abs() < 1e-3);
        assert_eq!(to_db(0.0), FLOOR_DB);
        assert_eq!(db_frac(0.0, 90.0), 1.0);
        assert_eq!(db_frac(-45.0, 90.0), 0.5);
        assert_eq!(db_frac(-120.0, 90.0), 0.0);
        assert_eq!(db_frac(6.0, 60.0), 1.0);
    }

    #[test]
    fn peak_and_rms_of_a_channel() {
        // Stereo: left a full-scale square, right a quarter.
        let mut buf = Vec::new();
        for f in 0..1000 {
            let s = if f % 2 == 0 { 1.0 } else { -1.0 };
            buf.push(s);
            buf.push(s * 0.25);
        }
        let (p, r) = peak_rms(&buf, 2, 0, 100, 1000);
        assert_eq!(p, 1.0);
        assert!((r - 1.0).abs() < 1e-6);
        let (p, r) = peak_rms(&buf, 2, 1, 100, 1000);
        assert_eq!(p, 0.25);
        assert!((r - 0.25).abs() < 1e-6);
        // A sine's RMS is its peak / √2 (−3.01 dB).
        let sine: Vec<f32> = (0..4800)
            .map(|i| (2.0 * std::f32::consts::PI * 100.0 * i as f32 / 48_000.0).sin())
            .collect();
        let (p, r) = peak_rms(&sine, 1, 0, 4800, 4800);
        assert!((to_db(p)).abs() < 0.01);
        assert!((to_db(r) + 3.01).abs() < 0.02, "{}", to_db(r));
        // Windows longer than the buffer are clamped.
        let (p, _) = peak_rms(&sine[..10], 1, 0, 1000, 1000);
        assert!(p > 0.0);
        assert_eq!(peak_rms(&[], 1, 0, 10, 10), (0.0, 0.0));
    }

    #[test]
    fn peaks_hold_then_fall_and_clips_stay_lit() {
        let mut m = Meter::default();
        m.update(0, 1.0, 0.7, 0.1);
        assert_eq!(m.peak[0], 0.0);
        assert_eq!(m.hold[0], 0.0);
        assert!(m.clip[0] > 0.0);
        // Silence: the bar falls at once, the held peak waits METER_HOLD.
        for _ in 0..10 {
            m.update(0, 0.0, 0.0, 0.1);
        }
        assert!((m.peak[0] + METER_FALL).abs() < 1e-3, "{}", m.peak[0]);
        assert_eq!(m.hold[0], 0.0, "held for 1.5 s");
        assert!(m.clip[0] > 0.0, "clip mark lit for 2 s");
        for _ in 0..6 {
            m.update(0, 0.0, 0.0, 0.1);
        }
        assert!(m.hold[0] < 0.0, "falling after the hold");
        for _ in 0..5 {
            m.update(0, 0.0, 0.0, 0.1);
        }
        assert_eq!(m.clip[0], 0.0);
        // Spectrum bands: instant rise, timed fall.
        let mut s = Spectrum::default();
        s.raw[10] = -6.0;
        s.smooth(0.1);
        assert_eq!((s.level[10], s.peak[10]), (-6.0, -6.0));
        s.raw[10] = FLOOR_DB;
        s.smooth(0.1);
        assert!((s.level[10] + 6.0 + BAR_FALL * 0.1).abs() < 1e-3);
        assert_eq!(s.peak[10], -6.0);
        assert_eq!(s.range_max(0, BANDS), (s.level[10], -6.0));
        assert_eq!(s.range_max(500, 900).0, FLOOR_DB);
    }

    #[test]
    fn the_scope_starts_on_a_rising_zero_crossing() {
        // A sine of 100 samples per cycle, 1000 samples.
        let mono: Vec<f32> = (0..1000)
            .map(|i| (2.0 * std::f32::consts::PI * (i as f32 + 30.0) / 100.0).sin())
            .collect();
        let t = trigger(&mono, 200, 150).expect("crossing");
        assert!((650..=800).contains(&t), "{t}");
        assert!(mono[t - 1] < 0.0 && mono[t] >= 0.0);
        // No crossing (silence above zero) or too short.
        assert_eq!(trigger(&[0.5; 100], 50, 50), None);
        assert_eq!(trigger(&[0.5; 10], 50, 50), None);
    }

    #[test]
    fn options_apply_and_sanitize() {
        let mut o = Options::default();
        assert!(o.apply(VisCmd::Bars(64)));
        assert_eq!(o.bars, 64);
        assert!(!o.apply(VisCmd::Bars(64)));
        assert!(o.apply(VisCmd::SpectrumPeaks));
        assert!(!o.spectrum_peaks);
        assert!(o.apply(VisCmd::Range(VisKind::Spectrogram, 120)));
        assert_eq!(o.spectrogram_range, 120);
        assert!(o.apply(VisCmd::Range(VisKind::PeakMeter, 90)));
        assert_eq!((o.meter_range, o.range(VisKind::PeakMeter)), (90, 90.0));
        assert!(o.apply(VisCmd::ScopeStereo(true)));
        assert!(o.apply(VisCmd::ScopeSpan(40)));
        // Unknown values fall back to the defaults.
        assert!(!o.apply(VisCmd::Bars(17)) || o.bars == 0);
        let odd = Options {
            bars: 3,
            spectrum_range: 7,
            meter_range: 1,
            spectrogram_range: 200,
            scope_ms: 99,
            ..Options::default()
        }
        .sanitized();
        assert_eq!(odd, Options::default());
    }

    /// A source of a given signal: `f(frame)` for both channels.
    struct Fn1 {
        heard: u64,
        f: fn(u64) -> f32,
        dop: bool,
    }

    impl Source for Fn1 {
        fn status(&self) -> Option<Status> {
            Some(Status {
                rate: 48_000,
                channels: 2,
                dop: self.dop,
                running: true,
                gen: 1,
                written: self.heard,
                valid_from: 0,
                heard: self.heard,
            })
        }
        fn read(&self, _st: &Status, end: u64, out: &mut [f32]) -> usize {
            let frames = out.len() / 2;
            for (i, fr) in out.chunks_exact_mut(2).enumerate() {
                let at = (end + i as u64).saturating_sub(frames as u64);
                fr[0] = (self.f)(at);
                fr[1] = (self.f)(at) * 0.5;
            }
            frames
        }
    }

    fn sine_1k(f: u64) -> f32 {
        (2.0 * std::f64::consts::PI * 1000.0 * f as f64 / 48_000.0).sin() as f32
    }

    #[test]
    fn a_tick_analyses_what_is_heard() {
        let mut v = VisState::default();
        let shown = Shown {
            spectrum: true,
            meter: true,
            spectrogram: Some((100, 64)),
            scope: true,
        };
        let mut src = Fn1 {
            heard: 48_000,
            f: sine_1k,
            dop: false,
        };
        assert!(v.tick(&src, &shown));
        assert_eq!(v.mode, Mode::Live);
        // The spectrum peaks at 1 kHz at about the mix's level (L 0 dB, R −6 dB:
        // the mix is 0.75, −2.5 dB).
        let (i, db) = v
            .spectrum
            .raw
            .iter()
            .enumerate()
            .fold(
                (0, FLOOR_DB),
                |a, (i, d)| if *d > a.1 { (i, *d) } else { a },
            );
        let f = band_edge(i);
        assert!((900.0..1100.0).contains(&f), "{f} Hz");
        assert!((db + 2.5).abs() < 1.6, "{db} dB");
        // Meter: left peaks at 0 dBFS (clip mark), right at −6.
        assert!(v.meter.peak[0] > -0.1 && v.meter.clip[0] > 0.0);
        assert!((v.meter.peak[1] + 6.02).abs() < 0.1);
        assert!((v.meter.rms[0] + 3.01).abs() < 0.1);
        // The scope shows 20 ms (960 samples) of the mix from a rising crossing.
        assert_eq!(v.scope.left.len(), 960);
        assert!(v.scope.right.is_empty());
        assert!(v.scope.left[0] >= 0.0 && v.scope.left[0] < 0.1);
        // One spectrogram column.
        assert_eq!(v.spectrogram.rev, 2);
        // Nothing new heard (paused): no repaint, the picture stays.
        assert!(!v.tick(&src, &shown));
        assert_eq!(v.mode, Mode::Live);
        // Stereo scope.
        v.opts.scope_stereo = true;
        src.heard += 1600;
        assert!(v.tick(&src, &shown));
        assert_eq!((v.scope.left.len(), v.scope.right.len()), (960, 960));
        // A DoP stream: the note, nothing else.
        src.dop = true;
        assert!(v.tick(&src, &shown));
        assert_eq!(v.mode, Mode::Dop);
        assert!(!v.tick(&src, &shown));
        // Stopped.
        assert!(v.reset());
        assert_eq!(v.mode, Mode::Idle);
        assert!(!v.reset());
    }

    #[test]
    fn the_spectrogram_scrolls_and_resizes() {
        let mut s = Spectrogram::default();
        s.fit(4, 8);
        let mut raw = vec![FLOOR_DB; BANDS];
        raw[BANDS - 1] = 0.0; // the top row lit
        s.push(&raw, 90.0);
        raw[BANDS - 1] = FLOOR_DB;
        raw[0] = -45.0; // the bottom row half
        s.push(&raw, 90.0);
        assert_eq!(s.column(3)[7], 128);
        assert_eq!(s.column(3)[0], 0);
        assert_eq!(s.column(2)[0], 255);
        assert_eq!(s.column(0), [0; 8]);
        // Taller and narrower: the newest columns stay, scaled.
        s.fit(2, 16);
        assert_eq!(s.column(1)[15], 128);
        assert_eq!(s.column(0)[0], 255);
        assert_eq!(s.column(0)[1], 255);
        s.clear();
        assert!(s.column(1).iter().all(|v| *v == 0));
    }
}
