//! Parametric EQ window (Faz 26): the parametric equalizer, AutoEQ headphone
//! profiles and crossfeed in one resizable window (860×600, at least 760×540 at
//! 96 DPI).
//!
//! * Top row: Enabled, the preamp slider (−24…+24 dB) with its value, and Auto
//!   preamp ([`PeqSettings::recommended_preamp_db`]: room for the highest boost).
//! * Left: the frequency response (20 Hz–20 kHz on a log axis, at 48 kHz, a dot
//!   on each enabled band), the band table (# · type · frequency · gain · Q)
//!   with Add band / Remove band, and the selected band's fields under it.
//! * Right: the headphone profile — a search box over AutoEQ's index (loaded the
//!   first time the box gets the focus, see [`AutoEqService`]), the results,
//!   Load, Import… / Export… of `ParametricEQ.txt` files — and the crossfeed
//!   switch with its preset.
//! * Every change goes out at once as [`Action::PeqChanged`] (live): the
//!   application applies it to the engine and keeps it in `[dsp]`. The window
//!   does no file I/O: Import… and Export… ask the application
//!   ([`Action::PeqImport`], [`Action::PeqExport`]), which answers with
//!   [`PeqDialog::imported`] / [`PeqDialog::import_failed`] and
//!   [`PeqDialog::exported`] / [`PeqDialog::export_failed`].
//! * The fields take a number with a decimal point or comma and an optional unit
//!   (`1.5k`, `2 kHz`, `-3 dB`). Enter, Tab or leaving a field applies it; Up /
//!   Down step it (frequency 1/12 octave, gain 0.1 dB, Q 5 %), Page Up / Page
//!   Down further (half an octave, 1 dB, 25 %).
//! * Keys: Tab / Shift+Tab move through the controls, Esc closes (dropping a
//!   field being typed), Delete / Insert remove / add a band in the table, the
//!   arrows move the preamp (0.5 dB, Page Up / Page Down 3 dB), the lists and
//!   the combos; Enter in the search box or the results loads the selected
//!   profile.

use super::{style_edit, Action, Buttons, DialogMenu, DialogWin, Env};
use crate::app::autoeq::{AutoEqEvent, AutoEqService};
use crate::app::commands::Cmd;
use crate::audio::dsp::chain::Effect;
use crate::audio::dsp::crossfeed::{CrossfeedPreset, CrossfeedSettings};
use crate::audio::dsp::peq::{
    Band, BandKind, PeqSettings, MAX_BANDS, MAX_FREQ_HZ, MAX_GAIN_DB, MAX_PREAMP_DB, MAX_Q,
    MIN_FREQ_HZ, MIN_Q, REFERENCE_RATE,
};
use crate::config::autoeq::{self, IndexEntry, Profile, Warning, WarningKind};
use crate::config::settings::DspSettings;
use crate::geom::{px, Rect};
use crate::net::http::Http;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, Mods, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::ui::draw::{font, Ctx, BASE_PX, W_REGULAR, W_SEMIBOLD};
use crate::ui::layout::slider_frac_at;
use crate::ui::menu::{Item, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{
    self, CheckLook, ComboLook, SliderLook, ThumbState, BUTTON_GAP, BUTTON_H, CHECK_BOX, CHECK_ROW,
    EDIT_H,
};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::{t, tn};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Client size at 96 DPI when the window opens.
pub const SIZE: (i32, i32) = (860, 600);
/// Smallest client size at 96 DPI.
pub const MIN: (i32, i32) = (760, 540);
/// Largest file Import… reads (bytes); an Equalizer APO configuration is a few
/// kilobytes.
pub const IMPORT_LIMIT: u64 = 1 << 20;
/// Most search results listed (the status line counts them all).
pub const MAX_RESULTS: usize = 200;
/// How long a message stays in the status line (ms).
pub const STATUS_MS: u32 = 10_000;
/// Preamp slider: arrow keys and a wheel notch (dB); a drag snaps to it.
pub const PREAMP_STEP_DB: f32 = 0.5;
/// Preamp slider: Page Up / Page Down (dB).
pub const PREAMP_PAGE_DB: f32 = 3.0;
/// The curve is drawn for this sample rate (as `PeqSettings::max_boost_db`
/// measures).
const GRAPH_RATE: u32 = REFERENCE_RATE;

const PAD: i32 = 12;
const GAP: i32 = 12;
const ROW_GAP: i32 = 6;
const LABEL_GAP: i32 = 6;
/// Enabled → Preamp on the top row.
const GROUP_GAP: i32 = 18;
/// The headphone profile and crossfeed column.
const RIGHT_W: i32 = 300;
const TITLE_H: i32 = 20;
const TEXT_H: i32 = 16;
/// The band table's header.
const HEADER_H: i32 = 22;
/// A field's label → the field.
const FIELD_LABEL_GAP: i32 = 4;
/// Space after each band field.
const FIELD_GAP: i32 = 6;
const MIN_NUMBER_W: i32 = 36;
const SLIDER_W: i32 = 200;
const SLIDER_H: i32 = 22;
const GRAPH_MIN_H: i32 = 140;
const GRAPH_MAX_H: i32 = 360;
/// The band table keeps the scrollbar's width free, so that the header, the
/// rows and the fields stay aligned whether it shows or not.
const SCROLLBAR: i32 = crate::ui::layout_a::SCROLLBAR;
const CELL_PAD: i32 = 6;

/// `Event::App` message of the AutoEQ thread (window-local).
const APP_AUTOEQ: u32 = 1;
const STATUS_TIMER: usize = 1;
const FREQ_ID: u16 = 270;
const SEARCH_ID: u16 = 273;
const EN_SETFOCUS: u16 = 0x0100;
const EN_KILLFOCUS: u16 = 0x0200;
const EN_CHANGE: u16 = 0x0300;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_INSERT: u32 = 0x2D;
const VK_DELETE: u32 = 0x2E;
const VK_F4: u32 = 0x73;

const AUTO: usize = 0;
const ADD: usize = 1;
const REMOVE: usize = 2;
const LOAD: usize = 3;
const IMPORT: usize = 4;
const EXPORT: usize = 5;
const CLOSE: usize = 6;
const BUTTONS: usize = 7;

/// The window's push buttons. Its texts are read when it lays out and paints
/// (§18), so a language change shows after [`PeqDialog::relabel`].
fn button_labels() -> [&'static str; BUTTONS] {
    [
        t!("dialog.peq.auto_preamp"),
        t!("dialog.peq.add_band"),
        t!("dialog.peq.remove_band"),
        t!("dialog.peq.load"),
        t!("dialog.peq.import"),
        t!("dialog.peq.export"),
        t!("dialog.peq.close"),
    ]
}

/// A filter type as the window names it.
pub fn kind_label(kind: BandKind) -> &'static str {
    match kind {
        BandKind::Peak => t!("dialog.peq.kind_peak"),
        BandKind::LowShelf => t!("dialog.peq.kind_low_shelf"),
        BandKind::HighShelf => t!("dialog.peq.kind_high_shelf"),
        BandKind::LowPass => t!("dialog.peq.kind_low_pass"),
        BandKind::HighPass => t!("dialog.peq.kind_high_pass"),
        BandKind::BandPass => t!("dialog.peq.kind_band_pass"),
        BandKind::Notch => t!("dialog.peq.kind_notch"),
    }
}

fn preset_name(preset: Option<CrossfeedPreset>) -> &'static str {
    match preset {
        Some(CrossfeedPreset::Default) => t!("dialog.peq.preset_default"),
        Some(CrossfeedPreset::ChuMoy) => t!("dialog.peq.preset_chu_moy"),
        Some(CrossfeedPreset::JanMeier) => t!("dialog.peq.preset_jan_meier"),
        None => t!("dialog.peq.preset_custom"),
    }
}

/// `Default (700 Hz, 4.5 dB)`: the preset the crossfeed matches (or Custom) with
/// its cutoff and feed level.
pub fn crossfeed_text(s: &CrossfeedSettings) -> String {
    let s = s.sanitized();
    t!(
        "dialog.peq.preset_values",
        name = preset_name(CrossfeedPreset::matching(&s)),
        cutoff = format!("{:.0}", s.cutoff_hz),
        feed = format!("{:.1}", s.feed_db),
    )
}

/// A profile warning in the interface language (the `Display` of [`Warning`] is
/// for logs).
pub fn warning_text(w: &Warning) -> String {
    let line = w.line;
    match &w.kind {
        WarningKind::FilterOff => t!("dialog.peq.warn_filter_off", line = line),
        WarningKind::UnsupportedFilter(kind) => {
            t!(
                "dialog.peq.warn_unsupported_filter",
                line = line,
                kind = kind
            )
        }
        WarningKind::InvalidFilter => t!("dialog.peq.warn_invalid_filter", line = line),
        WarningKind::InvalidPreamp => t!("dialog.peq.warn_invalid_preamp", line = line),
        WarningKind::UnsupportedCommand(command) => t!(
            "dialog.peq.warn_unsupported_command",
            line = line,
            command = command
        ),
        WarningKind::ChannelSpecific => t!("dialog.peq.warn_channel", line = line),
        WarningKind::Unrecognized => t!("dialog.peq.warn_unrecognized", line = line),
        WarningKind::Clamped => t!("dialog.peq.warn_clamped", line = line),
        WarningKind::TooManyFilters { dropped } => t!(
            "dialog.peq.warn_too_many",
            line = line,
            max = MAX_BANDS,
            n = dropped
        ),
    }
}

/// `3 warnings, the first: line 7: …` for the status line; empty without
/// warnings.
fn warnings_text(warnings: &[Warning]) -> String {
    match warnings.first() {
        Some(first) => tn!(
            "dialog.peq.warnings",
            warnings.len(),
            first = warning_text(first)
        ),
        None => String::new(),
    }
}

/// `Sennheiser HD 650 (oratory1990)`, `AKG K371 (crinacle, GRAS 43AG-7)`: an
/// AutoEQ result as the window, the status line and `[dsp] peq_profile` name it.
pub fn entry_label(e: &IndexEntry) -> String {
    if e.rig.is_empty() {
        format!("{} ({})", e.name, e.source)
    } else {
        format!("{} ({}, {})", e.name, e.source, e.rig)
    }
}

/// The second text of a result: who measured it, and on what.
fn entry_source(e: &IndexEntry) -> String {
    if e.rig.is_empty() {
        e.source.clone()
    } else {
        format!("{} · {}", e.source, e.rig)
    }
}

/// The profile name of an imported file: its name without the extension and
/// AutoEQ's ` ParametricEQ` suffix.
pub fn import_name(file: &str) -> String {
    let stem = Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file)
        .trim();
    stem.strip_suffix("ParametricEQ")
        .map(str::trim_end)
        .filter(|s| !s.is_empty())
        .unwrap_or(stem)
        .to_string()
}

/// A band field.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Field {
    Freq,
    Gain,
    Q,
}

impl Field {
    pub const ALL: [Field; 3] = [Field::Freq, Field::Gain, Field::Q];

    fn index(self) -> usize {
        self as usize
    }

    fn id(self) -> u16 {
        FREQ_ID + self as u16
    }

    fn from_id(id: u16) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.id() == id)
    }
}

/// `v` rounded to a multiple of `unit` (1, 0.5, 0.1 or 0.01: dividing by the
/// inverse gives the nearest `f32` to the decimal); `-0.0` becomes `0.0`.
fn round_to(v: f32, unit: f32) -> f32 {
    let inv = (1.0 / unit).round();
    let r = (v * inv).round() / inv;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

/// Frequencies are kept to 0.1 Hz below 100 Hz and to 1 Hz above.
fn round_freq(f: f32) -> f32 {
    if f < 99.95 {
        round_to(f, 0.1)
    } else {
        f.round()
    }
}

/// `31.5`, `40`, `105`, `8800`: a frequency as the table (with ` Hz`) and the
/// field show it.
pub fn format_freq(f: f32) -> String {
    let r = round_freq(f);
    if (r - r.round()).abs() < 1e-3 {
        format!("{r:.0}")
    } else {
        format!("{r:.1}")
    }
}

/// `+6.5`, `-3.1`, `0.0`.
pub fn format_gain(db: f32) -> String {
    let r = round_to(db, 0.1);
    if r.abs() < 0.05 {
        "0.0".to_string()
    } else {
        format!("{r:+.1}")
    }
}

/// `0.70`, `1.42`.
pub fn format_q(q: f32) -> String {
    format!("{:.2}", round_to(q, 0.01))
}

/// `-6.4 dB`: the preamp's value.
fn db_text(db: f32) -> String {
    format!("{} dB", format_gain(db))
}

/// Reads what was typed in a field: a number with a decimal point or comma and
/// the field's optional unit (`Hz`, `kHz` or `k` for the frequency — the last
/// two multiply by 1000 —, `dB` for the gain), spaces around. In a frequency a
/// separator three digits from the end is a thousands separator (`1.500`,
/// `2,950`), as `config::autoeq` reads `Fc`. `None`: not such a number.
pub fn parse_field(text: &str, field: Field) -> Option<f32> {
    let lower = text.trim().to_ascii_lowercase().replace(',', ".");
    let units: &[(&str, f32)] = match field {
        Field::Freq => &[("khz", 1000.0), ("hz", 1.0), ("k", 1000.0)],
        Field::Gain => &[("db", 1.0)],
        Field::Q => &[],
    };
    let (number, scale) = units
        .iter()
        .find_map(|&(unit, m)| lower.strip_suffix(unit).map(|rest| (rest.trim_end(), m)))
        .unwrap_or((lower.as_str(), 1.0));
    let number = match number.split_once('.') {
        Some((int, frac))
            if field == Field::Freq
                && !int.is_empty()
                && int.bytes().all(|b| b.is_ascii_digit())
                && frac.len() == 3
                && frac.bytes().all(|b| b.is_ascii_digit()) =>
        {
            format!("{int}{frac}")
        }
        _ => number.to_string(),
    };
    let v = number.parse::<f32>().ok()? * scale;
    v.is_finite().then_some(v)
}

/// `v` one Up / Down step further (`page`: Page Up / Page Down), rounded as the
/// field keeps it and within range. A step always moves the value unless it is
/// at the end of the range.
pub fn step_field(field: Field, v: f32, up: bool, page: bool) -> f32 {
    let dir = if up { 1.0 } else { -1.0 };
    let (next, unit, lo, hi) = match field {
        Field::Freq => {
            let octaves: f32 = if page { 0.5 } else { 1.0 / 12.0 };
            let unit = if v < 99.95 { 0.1 } else { 1.0 };
            (v * (dir * octaves).exp2(), unit, MIN_FREQ_HZ, MAX_FREQ_HZ)
        }
        Field::Gain => {
            let step: f32 = if page { 1.0 } else { 0.1 };
            (v + dir * step, 0.1, -MAX_GAIN_DB, MAX_GAIN_DB)
        }
        Field::Q => {
            let factor: f32 = if page { 1.25 } else { 1.05 };
            (v * factor.powf(dir), 0.01, MIN_Q, MAX_Q)
        }
    };
    let mut r = round_to(next, unit);
    if (r - v).abs() < unit / 2.0 {
        r = v + dir * unit;
    }
    let r = round_to(r.clamp(lo, hi), unit);
    match field {
        Field::Freq => round_freq(r),
        _ => r,
    }
}

/// Preamp values: −24…+24 dB in 0.1 dB.
fn clamp_preamp(db: f32) -> f32 {
    round_to(db.clamp(-MAX_PREAMP_DB, MAX_PREAMP_DB), 0.1)
}

/// Position of the preamp on its slider (0 = −24 dB).
fn preamp_frac(db: f32) -> f32 {
    (clamp_preamp(db) + MAX_PREAMP_DB) / (2.0 * MAX_PREAMP_DB)
}

/// The preamp at slider position `frac`, snapped to [`PREAMP_STEP_DB`].
fn preamp_at(frac: f32) -> f32 {
    round_to(
        frac.clamp(0.0, 1.0) * 2.0 * MAX_PREAMP_DB - MAX_PREAMP_DB,
        PREAMP_STEP_DB,
    )
}

/// The texts of the band fields (empty without a band).
fn field_texts(band: Option<Band>) -> [String; 3] {
    match band {
        Some(b) => [
            format_freq(b.freq_hz),
            format_gain(b.gain_db),
            format_q(b.q),
        ],
        None => Default::default(),
    }
}

/// A field is there for a selected band; the gain only for filters that have one.
fn field_shown(band: Option<Band>, field: Field) -> bool {
    band.is_some_and(|b| field != Field::Gain || b.kind.uses_gain())
}

/// What the window edits: the `[dsp]` keys `peq_*` and `crossfeed_*`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeqState {
    pub peq: PeqSettings,
    /// Name of the headphone profile the bands came from; empty when none.
    pub profile: String,
    pub crossfeed: CrossfeedSettings,
}

/// The switches show whether the effects are heard: switched on and in the DSP
/// chain (Faz 33).
impl From<&DspSettings> for PeqState {
    fn from(d: &DspSettings) -> PeqState {
        let mut peq = d.peq();
        peq.enabled = d.is_on(Effect::ParametricEq);
        let mut crossfeed = d.crossfeed();
        crossfeed.enabled = d.is_on(Effect::Crossfeed);
        PeqState {
            peq,
            profile: d.peq_profile.clone(),
            crossfeed,
        }
    }
}

/// The window's data without the window.
#[derive(Clone, Debug, PartialEq)]
struct Model {
    s: PeqState,
    /// The band the fields show.
    selected: Option<usize>,
}

impl Model {
    fn new(state: PeqState) -> Model {
        let s = PeqState {
            peq: state.peq.sanitized(),
            profile: state.profile,
            crossfeed: state.crossfeed.sanitized(),
        };
        let selected = (!s.peq.bands.is_empty()).then_some(0);
        Model { s, selected }
    }

    fn band(&self) -> Option<Band> {
        self.s.peq.bands.get(self.selected?).copied()
    }

    fn set_enabled(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.s.peq.enabled, on) != on
    }

    /// Clamped to ±24 dB and rounded to 0.1 dB.
    fn set_preamp(&mut self, db: f32) -> bool {
        let v = clamp_preamp(db);
        std::mem::replace(&mut self.s.peq.preamp_db, v) != v
    }

    /// The preamp that keeps the curve at or below 0 dB.
    fn auto_preamp(&mut self) -> bool {
        self.set_preamp(self.s.peq.recommended_preamp_db() as f32)
    }

    /// Adds a 0 dB peak after the selected band — between it and the next one, or
    /// an octave above it (below near 20 kHz) — and selects it. False when the
    /// table is full.
    fn add_band(&mut self) -> bool {
        let bands = &mut self.s.peq.bands;
        if bands.len() >= MAX_BANDS {
            return false;
        }
        let at = self
            .selected
            .map_or(bands.len(), |i| (i + 1).min(bands.len()));
        let before = at.checked_sub(1).and_then(|i| bands.get(i));
        let freq = match (before, bands.get(at)) {
            (Some(a), Some(b)) => (a.freq_hz * b.freq_hz).sqrt(),
            (Some(a), None) if a.freq_hz * 2.0 <= 20_000.0 => a.freq_hz * 2.0,
            (Some(a), None) => a.freq_hz / 2.0,
            (None, Some(b)) => b.freq_hz / 2.0,
            (None, None) => Band::default().freq_hz,
        };
        let band = Band {
            freq_hz: round_freq(freq.clamp(20.0, 20_000.0)),
            ..Band::default()
        };
        bands.insert(at, band);
        self.selected = Some(at);
        true
    }

    /// Removes the selected band; the selection stays where it was. Without
    /// bands nothing is left of a profile, so its name goes too.
    fn remove_band(&mut self) -> bool {
        let Some(i) = self.selected.filter(|&i| i < self.s.peq.bands.len()) else {
            return false;
        };
        self.s.peq.bands.remove(i);
        let n = self.s.peq.bands.len();
        self.selected = n.checked_sub(1).map(|last| i.min(last));
        if n == 0 {
            self.s.profile.clear();
        }
        true
    }

    /// Band `i` becomes `b` (values clamped).
    fn set_band(&mut self, i: usize, b: Band) -> bool {
        let b = b.sanitized();
        match self.s.peq.bands.get_mut(i) {
            Some(old) if *old != b => {
                *old = b;
                true
            }
            _ => false,
        }
    }

    /// A downloaded or imported profile replaces the preamp and the bands and
    /// switches the equalizer on.
    fn apply_profile(&mut self, name: &str, p: &Profile) {
        self.s.peq = p.to_settings().sanitized();
        self.s.profile = name.trim().to_string();
        self.selected = (!self.s.peq.bands.is_empty()).then_some(0);
    }

    /// The equalizer as a `ParametricEQ.txt` (Equalizer APO / AutoEQ format).
    fn export_text(&self) -> String {
        autoeq::to_text(self.s.peq.preamp_db, &self.s.peq.bands)
    }

    /// The file name Export… offers: AutoEQ's `<profile> ParametricEQ.txt`, the
    /// characters Windows does not allow in names replaced.
    fn export_name(&self) -> String {
        let profile = self.s.profile.trim();
        let base = if profile.is_empty() { "Lorem" } else { profile };
        let clean: String = base
            .chars()
            .map(|c| {
                if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        format!("{clean} ParametricEQ.txt")
    }

    fn set_crossfeed(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.s.crossfeed.enabled, on) != on
    }

    /// The preset's cutoff and feed level; on / off stays as it is.
    fn set_preset(&mut self, preset: CrossfeedPreset) -> bool {
        let next = CrossfeedSettings {
            enabled: self.s.crossfeed.enabled,
            ..preset.settings()
        };
        std::mem::replace(&mut self.s.crossfeed, next) != next
    }
}

/// Text widths the layout needs.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
struct Widths {
    /// Checkboxes with their labels: Enabled, the band's On, Crossfeed.
    enabled: i32,
    band_on: i32,
    crossfeed: i32,
    preamp: i32,
    /// The widest preamp value (`+24.0 dB`).
    value: i32,
    preset: i32,
    buttons: [i32; BUTTONS],
}

impl Widths {
    fn measure(gfx: &Gfx, s: f32) -> Widths {
        let m = |text: &str| gfx.measure(text, font(s, W_REGULAR)).ceil() as i32;
        // As `controls::draw_checkbox` lays the box and its label out.
        let check = |label: &str| px(CHECK_BOX, s) + px(6, s) + m(label) + px(2, s);
        Widths {
            enabled: check(t!("dialog.peq.enabled")),
            band_on: check(t!("dialog.peq.band_on")),
            crossfeed: check(t!("dialog.peq.crossfeed_enabled")),
            preamp: m(t!("dialog.peq.preamp")),
            value: m("+24.0 dB").max(m("-24.0 dB")) + px(4, s),
            preset: m(t!("dialog.peq.crossfeed_preset")),
            buttons: button_labels().map(|b| controls::button_width(gfx, b, s)),
        }
    }
}

/// Where everything is (client pixels).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
struct Layout {
    enabled: Rect,
    preamp_label: Rect,
    /// The preamp slider's hit area.
    slider: Rect,
    preamp_value: Rect,
    graph: Rect,
    bands_title: Rect,
    /// The band table's header; its bottom line is the list's top border.
    header: Rect,
    table: Rect,
    /// The table's columns (x, width): number, type, frequency, gain, Q.
    cols: [(i32, i32); 5],
    /// The labels over the type combo and the three fields.
    field_labels: [Rect; 4],
    band_on: Rect,
    kind: Rect,
    fields: [Rect; 3],
    profile_title: Rect,
    profile_line: Rect,
    search: Rect,
    results: Rect,
    index_status: Rect,
    crossfeed_title: Rect,
    crossfeed: Rect,
    preset_label: Rect,
    preset: Rect,
    status: Rect,
    buttons: [Rect; BUTTONS],
}

/// The band table's columns (x, width) in `r` (the rows without the scrollbar):
/// the number (`num_w`), then type, frequency, gain and Q sharing the rest.
fn columns(r: Rect, num_w: i32) -> [(i32, i32); 5] {
    const SHARE: [f32; 4] = [0.34, 0.24, 0.22, 0.20];
    let num_w = num_w.min(r.w.max(0));
    let rest = (r.w - num_w).max(0);
    let mut out = [(r.x, num_w); 5];
    let mut x = r.x + num_w;
    for (i, share) in SHARE.iter().enumerate() {
        let w = if i + 1 == SHARE.len() {
            r.right() - x
        } else {
            (rest as f32 * share).round() as i32
        };
        out[i + 1] = (x, w.max(0));
        x += w.max(0);
    }
    out
}

fn compute_layout(w: i32, h: i32, s: f32, wd: &Widths) -> Layout {
    let p = |v: i32| px(v, s);
    let (pad, gap, rg) = (p(PAD), p(GAP), p(ROW_GAP));
    let (bh, eh, th, tt, cr) = (p(BUTTON_H), p(EDIT_H), p(TEXT_H), p(TITLE_H), p(CHECK_ROW));
    let mut buttons = [Rect::default(); BUTTONS];
    // Top row: Enabled, Preamp: slider value, Auto preamp.
    let top = pad;
    let enabled = Rect::new(pad, top + (bh - cr) / 2, wd.enabled, cr);
    let preamp_label = Rect::new(enabled.right() + p(GROUP_GAP), top, wd.preamp, bh);
    let slider = Rect::new(
        preamp_label.right() + p(LABEL_GAP),
        top + (bh - p(SLIDER_H)) / 2,
        p(SLIDER_W),
        p(SLIDER_H),
    );
    let preamp_value = Rect::new(slider.right() + p(LABEL_GAP), top, wd.value, bh);
    buttons[AUTO] = Rect::new(preamp_value.right() + gap, top, wd.buttons[AUTO], bh);
    // Bottom row: the status line and Close.
    let bottom = h - pad - bh;
    buttons[CLOSE] = Rect::new(w - pad - wd.buttons[CLOSE], bottom, wd.buttons[CLOSE], bh);
    let status = Rect::new(pad, bottom, (buttons[CLOSE].x - gap - pad).max(0), bh);
    let col_top = top + bh + gap;
    let col_bottom = bottom - gap;
    let right_w = p(RIGHT_W);
    let left_x = pad;
    let left_w = (w - 2 * pad - gap - right_w).max(0);
    let right_x = left_x + left_w + gap;
    // Left column: the graph and the table share the height left by the Bands
    // row and the fields.
    let editor_h = th + p(FIELD_LABEL_GAP) + eh;
    let fixed = gap + bh + rg + gap + editor_h;
    let flex = (col_bottom - col_top - fixed).max(0);
    let graph_h = (flex / 2).clamp(p(GRAPH_MIN_H), p(GRAPH_MAX_H)).min(flex);
    let graph = Rect::new(left_x, col_top, left_w, graph_h);
    let ty = graph.bottom() + gap;
    buttons[REMOVE] = Rect::new(
        left_x + left_w - wd.buttons[REMOVE],
        ty,
        wd.buttons[REMOVE],
        bh,
    );
    buttons[ADD] = Rect::new(
        buttons[REMOVE].x - p(BUTTON_GAP) - wd.buttons[ADD],
        ty,
        wd.buttons[ADD],
        bh,
    );
    let bands_title = Rect::new(left_x, ty, (buttons[ADD].x - gap - left_x).max(0), bh);
    let editor_top = col_bottom - editor_h;
    let header = Rect::new(left_x, ty + bh + rg, left_w, p(HEADER_H));
    let list_top = header.bottom() - 1;
    let table = Rect::new(
        left_x,
        list_top,
        left_w,
        (editor_top - gap - list_top).max(0),
    );
    let inner = table.inset_all(1);
    // The number column is as wide as the On checkbox under it.
    let num_w = (wd.band_on + p(FIELD_GAP)).max(p(MIN_NUMBER_W));
    let rows = Rect::new(inner.x, inner.y, (inner.w - p(SCROLLBAR)).max(0), inner.h);
    let cols = columns(rows, num_w);
    let fy = editor_top + th + p(FIELD_LABEL_GAP);
    let field = |i: usize, last: bool| {
        let (x, cw) = cols[i];
        let right = if last {
            table.right()
        } else {
            x + cw - p(FIELD_GAP)
        };
        Rect::new(x, fy, (right - x).max(0), eh)
    };
    let kind = field(1, false);
    let fields = [field(2, false), field(3, false), field(4, true)];
    let label = |r: Rect| Rect::new(r.x, editor_top, r.w, th);
    let field_labels = [
        label(kind),
        label(fields[0]),
        label(fields[1]),
        label(fields[2]),
    ];
    let band_on = Rect::new(left_x, fy, wd.band_on, eh);
    // Right column: profile title and name, search box and results; at the
    // bottom the buttons and the crossfeed group.
    let profile_title = Rect::new(right_x, col_top, right_w, tt);
    let profile_line = Rect::new(right_x, profile_title.bottom(), right_w, th);
    let search = Rect::new(right_x, profile_line.bottom() + rg, right_w, eh);
    let preset_y = col_bottom - eh;
    let preset_label = Rect::new(right_x, preset_y, wd.preset, eh);
    let preset_x = preset_label.right() + p(LABEL_GAP);
    let preset = Rect::new(
        preset_x,
        preset_y,
        (right_x + right_w - preset_x).max(0),
        eh,
    );
    let crossfeed = Rect::new(right_x, preset_y - rg - cr, wd.crossfeed.min(right_w), cr);
    let crossfeed_title = Rect::new(right_x, crossfeed.y - tt, right_w, tt);
    let by = crossfeed_title.y - gap - bh;
    buttons[LOAD] = Rect::new(right_x, by, wd.buttons[LOAD], bh);
    buttons[EXPORT] = Rect::new(
        right_x + right_w - wd.buttons[EXPORT],
        by,
        wd.buttons[EXPORT],
        bh,
    );
    buttons[IMPORT] = Rect::new(
        buttons[EXPORT].x - p(BUTTON_GAP) - wd.buttons[IMPORT],
        by,
        wd.buttons[IMPORT],
        bh,
    );
    let index_status = Rect::new(right_x, by - rg - th, right_w, th);
    let results_y = search.bottom() + rg;
    let results = Rect::new(
        right_x,
        results_y,
        right_w,
        (index_status.y - rg - results_y).max(0),
    );
    Layout {
        enabled,
        preamp_label,
        slider,
        preamp_value,
        graph,
        bands_title,
        header,
        table,
        cols,
        field_labels,
        band_on,
        kind,
        fields,
        profile_title,
        profile_line,
        search,
        results,
        index_status,
        crossfeed_title,
        crossfeed,
        preset_label,
        preset,
        status,
        buttons,
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Enabled,
    Preamp,
    Button(usize),
    Table,
    BandOn,
    Kind,
    Field(Field),
    Search,
    Results,
    Crossfeed,
    Preset,
}

/// What the mouse is over (the lists and the buttons keep their own).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum Hot {
    #[default]
    None,
    Enabled,
    Preamp,
    BandOn,
    Kind,
    Crossfeed,
    Preset,
}

/// The two combos.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Combo {
    Kind,
    Preset,
}

/// AutoEQ's index as far as the window knows it.
#[derive(Debug, Default)]
enum Index {
    /// Not asked for yet (the search box has not had the focus).
    #[default]
    NotLoaded,
    Loading,
    Ready(Vec<IndexEntry>),
    Failed(String),
}

fn entries_of(index: &Index) -> &[IndexEntry] {
    match index {
        Index::Ready(entries) => entries,
        _ => &[],
    }
}

/// The line under the results: a download, the index's state or the matches.
fn index_status(index: &Index, query: &str, matches: usize, downloading: Option<&str>) -> String {
    if let Some(name) = downloading {
        return t!("dialog.peq.downloading", name = name);
    }
    match index {
        Index::NotLoaded => t!("dialog.peq.credit").to_string(),
        Index::Loading => t!("dialog.peq.index_loading").to_string(),
        Index::Failed(e) => t!("dialog.peq.index_failed", error = e),
        Index::Ready(entries) if query.trim().is_empty() => {
            tn!("dialog.peq.index_ready", entries.len())
        }
        Index::Ready(_) if matches == 0 => t!("dialog.peq.no_matches").to_string(),
        Index::Ready(_) => tn!("dialog.peq.matches", matches),
    }
}

/// The hint in the results list before anything is searched for.
fn search_hint(hits: &[usize], query: &str) -> Option<&'static str> {
    (hits.is_empty() && query.trim().is_empty()).then(|| t!("dialog.peq.search_hint"))
}

/// A key on a closed combo: the entry it selects.
fn combo_step(cur: Option<usize>, n: usize, vk: u32) -> Option<usize> {
    let last = n.checked_sub(1)?;
    Some(match (vk, cur) {
        (VK_HOME, _) | (VK_UP | VK_LEFT | VK_DOWN | VK_RIGHT, None) => 0,
        (VK_END, _) => last,
        (VK_UP | VK_LEFT, Some(i)) => i.saturating_sub(1),
        (VK_DOWN | VK_RIGHT, Some(i)) => (i + 1).min(last),
        _ => return None,
    })
}

fn kind_menu(cur: BandKind) -> Menu {
    Menu::new(
        BandKind::ALL
            .iter()
            .zip(0u16..)
            .map(|(&k, i)| Item::cmd(kind_label(k), Cmd::PeqChoice(i)).checked(k == cur))
            .collect(),
    )
}

fn preset_menu(cur: Option<CrossfeedPreset>) -> Menu {
    Menu::new(
        CrossfeedPreset::ALL
            .iter()
            .zip(0u16..)
            .map(|(&p, i)| {
                // `&` marks mnemonics in menu labels.
                let label = crossfeed_text(&p.settings()).replace('&', "&&");
                Item::cmd(&label, Cmd::PeqChoice(i)).checked(Some(p) == cur)
            })
            .collect(),
    )
}

pub struct PeqDialog {
    pub d: DialogWin,
    m: Model,
    l: Layout,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    hot: Hot,
    /// The preamp slider is being dragged.
    drag: bool,
    /// Wheel delta over the slider not yet worth a step.
    wheel: i32,
    table: LineList,
    results: LineList,
    menu: Option<(DialogMenu, Combo)>,
    /// Frequency, gain and Q.
    fields: [Option<Edit>; 3],
    /// The text each field was last given: typing makes them differ.
    synced: [String; 3],
    search: Option<Edit>,
    query: String,
    service: AutoEqService,
    index: Index,
    /// The results: indices into the index, best first.
    hits: Vec<usize>,
    /// Every match (the list shows at most [`MAX_RESULTS`]).
    matches: usize,
    /// Number of the last profile download asked for.
    seq: u64,
    /// The profile being downloaded.
    downloading: Option<String>,
    status: String,
    /// Closing: what the fields hold no longer counts.
    closing: bool,
}

impl PeqDialog {
    /// Opens the window for `state`. AutoEQ downloads go through `http` (`None`:
    /// none) and the index is cached in `cache`.
    pub fn open(
        owner: WindowId,
        env: &Env,
        state: PeqState,
        http: Option<Arc<dyn Http>>,
        cache: Option<PathBuf>,
    ) -> Option<PeqDialog> {
        let d = DialogWin::create(owner, t!("dialog.peq.title"), SIZE, MIN, true, env.t)?;
        let service = AutoEqService::start(Some(d.win.poster()), APP_AUTOEQ, http, cache);
        let m = Model::new(state);
        let mut table = LineList::new(None);
        table.set_len(m.s.peq.bands.len());
        table.selected = m.selected;
        let mut dlg = PeqDialog {
            d,
            m,
            l: Layout::default(),
            buttons: Buttons::new(&button_labels(), Some(CLOSE)),
            focus: Focus::Enabled,
            cues: false,
            hot: Hot::None,
            drag: false,
            wheel: 0,
            table,
            results: LineList::new(None),
            menu: None,
            fields: [None, None, None],
            synced: Default::default(),
            search: None,
            query: String::new(),
            service,
            index: Index::NotLoaded,
            hits: Vec::new(),
            matches: 0,
            seq: 0,
            downloading: None,
            status: String::new(),
            closing: false,
        };
        dlg.create_edits(env);
        dlg.layout(env);
        dlg.sync_fields();
        dlg.update_buttons();
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The open combo list, if any.
    pub fn popup(&self) -> Option<WindowId> {
        self.menu.as_ref().map(|(m, _)| m.win())
    }

    /// Paints the open combo list.
    pub fn paint_popup(&mut self, env: &Env) {
        if let Some((m, _)) = self.menu.as_mut() {
            m.paint(env);
        }
    }

    /// Brings the window to the front (Parametric EQ… while it is open).
    pub fn activate(&self) {
        self.d.win.bring_to_front();
        if !self.focus_edit() {
            self.d.win.focus();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let (s, win) = (self.d.scale, self.d.win);
        for e in self.fields.iter_mut().flatten() {
            style_edit(e, win, env.t, s, env.t.control_bg);
        }
        if let Some(e) = self.search.as_mut() {
            style_edit(e, win, env.t, s, env.t.control_bg);
        }
        if let Some((m, _)) = &self.menu {
            m.win().invalidate();
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the native texts set at creation
    /// (title, the search box's cue banner) and a new layout, since the rows
    /// follow their texts. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.peq.title"));
        if let Some(e) = &self.search {
            e.set_cue(t!("dialog.peq.search_cue"));
        }
        self.layout(env);
    }

    /// The settings shown.
    pub fn state(&self) -> PeqState {
        self.m.s.clone()
    }

    /// The settings changed elsewhere (Preferences, the Playback menu, the
    /// configuration file): show `state`. Sends nothing; a field being typed in
    /// is dropped.
    pub fn set_state(&mut self, state: PeqState) {
        let selected = self.m.selected;
        self.m = Model::new(state);
        if let Some(i) = selected.filter(|&i| i < self.m.s.peq.bands.len()) {
            self.m.selected = Some(i);
        }
        self.close_menu();
        self.bands_changed();
    }

    /// Import…: the file picked (`name`, its file name) and its bytes. A profile
    /// with filters replaces the bands; otherwise nothing changes and the status
    /// line says why.
    pub fn imported(&mut self, name: &str, bytes: &[u8], out: &mut Vec<Action>) {
        let profile = autoeq::parse_bytes(bytes);
        if profile.bands.is_empty() {
            let mut text = t!("dialog.peq.no_filters", name = name);
            let warnings = warnings_text(&profile.warnings);
            if !warnings.is_empty() {
                text.push_str(" · ");
                text.push_str(&warnings);
            }
            self.set_status(text);
            return;
        }
        self.apply_profile(&import_name(name), &profile, true, out);
    }

    /// Import… could not read the file.
    pub fn import_failed(&mut self, name: &str, error: &str) {
        self.set_status(t!("dialog.peq.import_failed", name = name, error = error));
    }

    /// Export… wrote the file.
    pub fn exported(&mut self, path: &Path) {
        self.set_status(t!("dialog.peq.exported", path = path.display()));
    }

    /// Export… could not write the file.
    pub fn export_failed(&mut self, path: &Path, error: &str) {
        self.set_status(t!(
            "dialog.peq.export_failed",
            path = path.display(),
            error = error
        ));
    }

    fn create_edits(&mut self, env: &Env) {
        let (s, win) = (self.d.scale, self.d.win);
        let font_px = (BASE_PX * s).round() as i32;
        for f in Field::ALL {
            match Edit::create(win, f.id(), Rect::default(), false, font_px) {
                Ok(mut e) => {
                    style_edit(&mut e, win, env.t, s, env.t.control_bg);
                    e.set_limit(16);
                    self.fields[f.index()] = Some(e);
                }
                Err(e) => crate::log_error!("parametric EQ field: {e}"),
            }
        }
        match Edit::create(win, SEARCH_ID, Rect::default(), false, font_px) {
            Ok(mut e) => {
                style_edit(&mut e, win, env.t, s, env.t.control_bg);
                e.set_limit(100);
                e.set_cue(t!("dialog.peq.search_cue"));
                self.search = Some(e);
            }
            Err(e) => crate::log_error!("parametric EQ search box: {e}"),
        }
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let widths = Widths::measure(env.gfx, s);
        self.l = compute_layout(self.d.w, self.d.h, s, &widths);
        self.buttons.labels = button_labels().to_vec();
        self.buttons.rects = self.l.buttons.to_vec();
        self.table.set_rect(self.l.table, s);
        self.results.set_rect(self.l.results, s);
        self.place_edits();
        self.d.win.invalidate();
    }

    /// Puts the native boxes on their frames; a field without a band (or the gain
    /// of a filter without one) is hidden.
    fn place_edits(&mut self) {
        let s = self.d.scale;
        let band = self.m.band();
        let mut lost_focus = false;
        for f in Field::ALL {
            if let Some(e) = &self.fields[f.index()] {
                e.set_rect(controls::edit_child_rect(self.l.fields[f.index()], s));
                let shown = field_shown(band, f);
                lost_focus |= !shown && e.has_focus();
                e.show(shown);
            }
        }
        if let Some(e) = &self.search {
            e.set_rect(controls::edit_child_rect(self.l.search, s));
        }
        if lost_focus {
            self.focus = Focus::Table;
            self.d.win.focus();
        }
    }

    /// Gives the native box of the focused control the keyboard focus; false when
    /// the focus is elsewhere.
    fn focus_edit(&self) -> bool {
        let edit = match self.focus {
            Focus::Field(f) if field_shown(self.m.band(), f) => self.fields[f.index()].as_ref(),
            Focus::Search => self.search.as_ref(),
            _ => None,
        };
        match edit {
            Some(e) => {
                e.focus();
                true
            }
            None => false,
        }
    }

    /// Shows the selected band in the fields (and remembers what they were given,
    /// so that only typing makes them differ).
    fn sync_fields(&mut self) {
        for (i, text) in field_texts(self.m.band()).into_iter().enumerate() {
            if let Some(e) = &self.fields[i] {
                if e.text() != text {
                    e.set_text(&text);
                }
            }
            self.synced[i] = text;
        }
        self.place_edits();
    }

    fn update_buttons(&mut self) {
        let mut disabled = vec![false; BUTTONS];
        disabled[ADD] = self.m.s.peq.bands.len() >= MAX_BANDS;
        disabled[REMOVE] = self.m.band().is_none();
        disabled[LOAD] = self.selected_entry().is_none();
        if let Focus::Button(b) = self.focus {
            if disabled[b] {
                self.focus = Focus::Table;
            }
        }
        self.buttons.disabled = disabled;
    }

    /// Something changed: tell the application, repaint.
    fn changed(&mut self, out: &mut Vec<Action>) {
        out.push(Action::PeqChanged(self.m.s.clone()));
        self.d.win.invalidate();
    }

    /// The band list changed: the table, the fields and the buttons follow.
    fn bands_changed(&mut self) {
        self.table.set_len(self.m.s.peq.bands.len());
        self.table.selected = self.m.selected;
        if let Some(i) = self.m.selected {
            self.table.ensure_visible(i);
        }
        self.sync_fields();
        self.update_buttons();
        self.d.win.invalidate();
    }

    /// The table's selection moved (a click or a key): the fields show that band.
    fn table_moved(&mut self) {
        if self.table.selected != self.m.selected {
            self.m.selected = self.table.selected;
            self.sync_fields();
            self.update_buttons();
        }
        self.d.win.invalidate();
    }

    fn set_status(&mut self, text: String) {
        self.status = text;
        self.d.win.set_timer(STATUS_TIMER, STATUS_MS);
        self.d.win.invalidate();
    }

    fn toggle_enabled(&mut self, out: &mut Vec<Action>) {
        let on = !self.m.s.peq.enabled;
        if self.m.set_enabled(on) {
            self.changed(out);
        }
    }

    fn set_preamp(&mut self, db: f32, out: &mut Vec<Action>) {
        if self.m.set_preamp(db) {
            self.changed(out);
        }
    }

    fn drag_preamp(&mut self, x: i32, out: &mut Vec<Action>) {
        let f = slider_frac_at(self.l.slider, x, self.d.scale);
        self.set_preamp(preamp_at(f), out);
    }

    fn edit_band(&mut self, out: &mut Vec<Action>, f: impl FnOnce(&mut Band)) {
        let (Some(i), Some(mut b)) = (self.m.selected, self.m.band()) else {
            return;
        };
        f(&mut b);
        if self.m.set_band(i, b) {
            self.changed(out);
        }
    }

    fn toggle_band(&mut self, out: &mut Vec<Action>) {
        self.edit_band(out, |b| b.enabled = !b.enabled);
    }

    fn set_kind(&mut self, kind: BandKind, out: &mut Vec<Action>) {
        self.edit_band(out, |b| b.kind = kind);
        self.place_edits();
    }

    fn toggle_crossfeed(&mut self, out: &mut Vec<Action>) {
        let on = !self.m.s.crossfeed.enabled;
        if self.m.set_crossfeed(on) {
            self.changed(out);
        }
    }

    fn set_preset(&mut self, preset: CrossfeedPreset, out: &mut Vec<Action>) {
        if self.m.set_preset(preset) {
            self.changed(out);
        }
    }

    fn add_band(&mut self, out: &mut Vec<Action>) {
        if self.m.add_band() {
            self.bands_changed();
            self.changed(out);
        }
    }

    fn remove_band(&mut self, out: &mut Vec<Action>) {
        if self.m.remove_band() {
            self.bands_changed();
            self.changed(out);
        }
    }

    fn press(&mut self, b: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(b).copied().unwrap_or(true) {
            return;
        }
        match b {
            AUTO => {
                if self.m.auto_preamp() {
                    self.changed(out);
                }
            }
            ADD => self.add_band(out),
            REMOVE => self.remove_band(out),
            LOAD => self.load_selected(),
            IMPORT => out.push(Action::PeqImport),
            EXPORT => out.push(Action::PeqExport {
                text: self.m.export_text(),
                name: self.m.export_name(),
            }),
            _ => {
                self.commit_fields(out);
                self.closing = true;
                out.push(Action::Close);
            }
        }
    }

    /// Applies what was typed in `field` (nothing when it shows the band's value);
    /// what is not a number goes back to the value, with a word in the status
    /// line.
    fn commit_field(&mut self, field: Field, out: &mut Vec<Action>) {
        if self.closing {
            return;
        }
        let Some(text) = self.fields[field.index()].as_ref().map(Edit::text) else {
            return;
        };
        if text == self.synced[field.index()] || self.m.band().is_none() {
            return;
        }
        match parse_field(&text, field) {
            Some(v) => self.edit_band(out, |b| match field {
                Field::Freq => b.freq_hz = round_freq(v),
                Field::Gain => b.gain_db = round_to(v, 0.1),
                Field::Q => b.q = round_to(v, 0.01),
            }),
            None => self.set_status(t!("dialog.peq.not_a_number", text = text.trim())),
        }
        self.sync_fields();
    }

    fn commit_fields(&mut self, out: &mut Vec<Action>) {
        for f in Field::ALL {
            self.commit_field(f, out);
        }
    }

    /// Up / Down / Page Up / Page Down in a field: steps from what it holds (or
    /// from the band's value when that is not a number).
    fn step(&mut self, field: Field, vk: u32, out: &mut Vec<Action>) {
        let Some(b) = self.m.band() else {
            return;
        };
        let typed = self.fields[field.index()]
            .as_ref()
            .and_then(|e| parse_field(&e.text(), field));
        let cur = typed.unwrap_or(match field {
            Field::Freq => b.freq_hz,
            Field::Gain => b.gain_db,
            Field::Q => b.q,
        });
        let v = step_field(
            field,
            cur,
            matches!(vk, VK_UP | VK_PRIOR),
            matches!(vk, VK_PRIOR | VK_NEXT),
        );
        self.edit_band(out, |b| match field {
            Field::Freq => b.freq_hz = v,
            Field::Gain => b.gain_db = v,
            Field::Q => b.q = v,
        });
        self.sync_fields();
        if let Some(e) = &self.fields[field.index()] {
            e.select_all();
        }
    }

    /// The index is loaded the first time the search box gets the focus (and
    /// again after a failure).
    fn ensure_index(&mut self) {
        if matches!(self.index, Index::NotLoaded | Index::Failed(_)) {
            self.index = Index::Loading;
            self.service.load_index();
            self.d.win.invalidate();
        }
    }

    fn selected_entry(&self) -> Option<&IndexEntry> {
        let i = *self.hits.get(self.results.selected?)?;
        entries_of(&self.index).get(i)
    }

    fn query_changed(&mut self) {
        let q = self.search.as_ref().map(Edit::text).unwrap_or_default();
        if q != self.query {
            self.query = q;
            self.research();
        }
    }

    fn research(&mut self) {
        let all = autoeq::search(entries_of(&self.index), &self.query, usize::MAX);
        self.matches = all.len();
        self.hits = all.into_iter().take(MAX_RESULTS).collect();
        self.results.set_len(self.hits.len());
        self.results.selected = (!self.hits.is_empty()).then_some(0);
        self.results.scroll_to(0);
        self.update_buttons();
        self.d.win.invalidate();
    }

    /// Downloads the selected result's profile (applied when it arrives).
    fn load_selected(&mut self) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        self.seq += 1;
        self.downloading = Some(entry_label(&entry));
        self.service.fetch(self.seq, entry);
        self.d.win.invalidate();
    }

    fn autoeq_events(&mut self, out: &mut Vec<Action>) {
        for ev in self.service.take() {
            match ev {
                AutoEqEvent::Index(Ok(entries)) => {
                    self.index = Index::Ready(entries);
                    self.research();
                }
                AutoEqEvent::Index(Err(e)) => self.index = Index::Failed(e),
                AutoEqEvent::Profile { seq, entry, result } if seq == self.seq => {
                    self.downloading = None;
                    let name = entry_label(&entry);
                    match result {
                        Ok(p) => self.apply_profile(&name, &p, false, out),
                        Err(e) => {
                            self.set_status(t!("dialog.peq.load_failed", name = name, error = e))
                        }
                    }
                }
                AutoEqEvent::Profile { .. } => {}
            }
        }
        self.d.win.invalidate();
    }

    /// A profile replaces the bands; the status line says what came in and how
    /// many lines were skipped or changed.
    fn apply_profile(&mut self, name: &str, p: &Profile, imported: bool, out: &mut Vec<Action>) {
        self.m.apply_profile(name, p);
        self.bands_changed();
        let n = self.m.s.peq.bands.len();
        let name = self.m.s.profile.clone();
        let mut text = if imported {
            tn!("dialog.peq.imported", n, name = name)
        } else {
            tn!("dialog.peq.loaded", n, name = name)
        };
        let warnings = warnings_text(&p.warnings);
        if !warnings.is_empty() {
            text.push_str(" · ");
            text.push_str(&warnings);
        }
        self.set_status(text);
        self.changed(out);
    }

    fn open_menu(&mut self, env: &Env, which: Combo, keyboard: bool) {
        if self.menu.is_some() {
            return;
        }
        let (menu, anchor, hot) = match which {
            Combo::Kind => {
                let Some(b) = self.m.band() else {
                    return;
                };
                let hot = BandKind::ALL.iter().position(|&k| k == b.kind);
                (kind_menu(b.kind), self.l.kind, hot)
            }
            Combo::Preset => {
                let cur = CrossfeedPreset::matching(&self.m.s.crossfeed);
                let hot = cur.and_then(|p| CrossfeedPreset::ALL.iter().position(|&q| q == p));
                (preset_menu(cur), self.l.preset, hot)
            }
        };
        let Some(mut m) = DialogMenu::open(self.d.win, menu, anchor, keyboard, env, self.d.scale)
        else {
            return;
        };
        if keyboard {
            // The list opens on the current entry.
            if let (Some(level), Some(h)) = (m.stack.levels.first_mut(), hot) {
                level.hot = Some(h);
            }
        }
        self.menu = Some((m, which));
        self.d.win.invalidate();
    }

    fn close_menu(&mut self) {
        if let Some((m, _)) = self.menu.take() {
            m.close();
        }
        self.d.win.invalidate();
    }

    fn choose(&mut self, which: Combo, i: usize, out: &mut Vec<Action>) {
        match which {
            Combo::Kind => {
                if let Some(&k) = BandKind::ALL.get(i) {
                    self.set_kind(k, out);
                }
            }
            Combo::Preset => {
                if let Some(&p) = CrossfeedPreset::ALL.get(i) {
                    self.set_preset(p, out);
                }
            }
        }
    }

    /// Arrow keys, Home and End on a closed combo.
    fn combo_key(&mut self, which: Combo, vk: u32, out: &mut Vec<Action>) {
        match which {
            Combo::Kind => {
                let Some(b) = self.m.band() else {
                    return;
                };
                let cur = BandKind::ALL.iter().position(|&k| k == b.kind);
                if let Some(i) = combo_step(cur, BandKind::ALL.len(), vk) {
                    self.set_kind(BandKind::ALL[i], out);
                }
            }
            Combo::Preset => {
                let cur = CrossfeedPreset::matching(&self.m.s.crossfeed)
                    .and_then(|p| CrossfeedPreset::ALL.iter().position(|&q| q == p));
                if let Some(i) = combo_step(cur, CrossfeedPreset::ALL.len(), vk) {
                    self.set_preset(CrossfeedPreset::ALL[i], out);
                }
            }
        }
        self.d.win.invalidate();
    }

    /// The controls Tab visits, in order (what is disabled or hidden is skipped).
    fn focus_order(&self) -> Vec<Focus> {
        let on = |b: usize| !self.buttons.disabled.get(b).copied().unwrap_or(true);
        let band = self.m.band();
        let mut order = vec![Focus::Enabled, Focus::Preamp, Focus::Button(AUTO)];
        order.extend(
            [ADD, REMOVE]
                .into_iter()
                .filter(|&b| on(b))
                .map(Focus::Button),
        );
        order.push(Focus::Table);
        if band.is_some() {
            order.extend([Focus::BandOn, Focus::Kind]);
            order.extend(
                Field::ALL
                    .into_iter()
                    .filter(|&f| field_shown(band, f))
                    .map(Focus::Field),
            );
        }
        order.extend([Focus::Search, Focus::Results]);
        order.extend(
            [LOAD, IMPORT, EXPORT]
                .into_iter()
                .filter(|&b| on(b))
                .map(Focus::Button),
        );
        order.extend([Focus::Crossfeed, Focus::Preset, Focus::Button(CLOSE)]);
        order
    }

    fn next_focus(&mut self, back: bool, out: &mut Vec<Action>) {
        self.cues = true;
        let order = self.focus_order();
        let n = order.len();
        let next = match order.iter().position(|&f| f == self.focus) {
            Some(i) if back => order[(i + n - 1) % n],
            Some(i) => order[(i + 1) % n],
            None => order[0],
        };
        self.set_focus(next, out);
        if let Focus::Field(f) = next {
            if let Some(e) = &self.fields[f.index()] {
                e.select_all();
            }
        }
    }

    /// Moves the focus; leaving a field applies what was typed in it.
    fn set_focus(&mut self, f: Focus, out: &mut Vec<Action>) {
        if let Focus::Field(old) = self.focus {
            if f != self.focus {
                self.commit_field(old, out);
            }
        }
        self.focus = f;
        if !self.focus_edit() {
            self.d.win.focus();
        }
        self.d.win.invalidate();
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some((m, which)) = self.menu.as_mut() {
            let which = *which;
            if let Some(o) = m.on_event(env, &ev) {
                match o {
                    Outcome::Invoke(cmd) => {
                        self.close_menu();
                        if let Cmd::PeqChoice(i) = cmd {
                            self.choose(which, usize::from(i), out);
                        }
                    }
                    Outcome::Close => self.close_menu(),
                    _ => {}
                }
                return Some(0);
            }
            if let Event::Wheel { .. } = ev {
                return Some(0);
            }
        }
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::App {
                msg: APP_AUTOEQ, ..
            } => {
                self.autoeq_events(out);
                Some(0)
            }
            Event::Timer(STATUS_TIMER) => {
                self.d.win.kill_timer(STATUS_TIMER);
                self.status.clear();
                self.d.win.invalidate();
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.close_menu();
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.close_menu();
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                None
            }
            Event::Command { id, code, .. } => {
                self.edit_command(id, code, out);
                Some(0)
            }
            Event::EditKey { ctl, vk, mods } => self.edit_key(ctl, vk, mods, out).then_some(0),
            Event::KeyDown { vk, mods, .. } => self.key(env, vk, mods, out).then_some(0),
            Event::Wheel { delta, x, y, .. } => {
                self.wheel(delta, x, y, out);
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if self.drag {
                    self.drag_preamp(x, out);
                    return Some(0);
                }
                let mut changed = self.buttons.hover_at(x, y);
                changed |= self.table.mouse_move(x, y);
                changed |= self.results.mouse_move(x, y);
                let hot = self.hot_at(x, y);
                if hot != self.hot {
                    self.hot = hot;
                    changed = true;
                }
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hot = Hot::None;
                self.table.mouse_leave();
                self.results.mouse_leave();
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                double,
                ..
            } => {
                self.mouse_down(env, x, y, double, out);
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                WindowId::release_capture();
                self.drag = false;
                self.table.mouse_up();
                self.results.mouse_up();
                if let Some(b) = self.buttons.release(x, y) {
                    self.press(b, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.drag = false;
                self.table.mouse_up();
                self.results.mouse_up();
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus => {
                // Back to the window (Alt+Tab, a closed list): a box keeps the focus.
                self.focus_edit();
                self.d.win.invalidate();
                Some(0)
            }
            Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                self.commit_fields(out);
                self.closing = true;
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    /// Notifications of the native boxes.
    fn edit_command(&mut self, id: u16, code: u16, out: &mut Vec<Action>) {
        if self.closing {
            return;
        }
        if id == SEARCH_ID {
            match code {
                EN_SETFOCUS => {
                    self.focus = Focus::Search;
                    self.ensure_index();
                }
                EN_CHANGE => self.query_changed(),
                _ => {}
            }
            self.d.win.invalidate();
            return;
        }
        let Some(f) = Field::from_id(id) else {
            return;
        };
        match code {
            EN_SETFOCUS => self.focus = Focus::Field(f),
            // Focus notifications arrive after the handler that moved the focus;
            // a field left without Enter or Tab still applies what it holds.
            EN_KILLFOCUS => self.commit_field(f, out),
            _ => {}
        }
        self.d.win.invalidate();
    }

    /// Keys the native boxes pass on; false lets the box have them.
    fn edit_key(&mut self, ctl: WindowId, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        let field = Field::ALL.into_iter().find(|f| {
            self.fields[f.index()]
                .as_ref()
                .is_some_and(|e| e.id() == ctl)
        });
        let search = self.search.as_ref().is_some_and(|e| e.id() == ctl);
        if field.is_none() && !search {
            return false;
        }
        let plain = !mods.any();
        match vk {
            // Esc drops what is being typed and closes the window.
            VK_ESCAPE if plain => {
                self.closing = true;
                out.push(Action::Close);
            }
            VK_TAB if !mods.ctrl && !mods.alt => self.next_focus(mods.shift, out),
            VK_RETURN if plain => match field {
                Some(f) => {
                    self.commit_field(f, out);
                    if let Some(e) = &self.fields[f.index()] {
                        e.select_all();
                    }
                }
                None => self.load_selected(),
            },
            VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT if plain => match field {
                Some(f) => self.step(f, vk, out),
                // The search box moves the results' selection.
                None => {
                    self.cues = true;
                    if self.results.key(vk) {
                        self.update_buttons();
                    }
                    self.d.win.invalidate();
                }
            },
            _ => return false,
        }
        true
    }

    /// A key while the window (not a box) has the focus; false when it is not used.
    fn key(&mut self, env: &Env, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        let plain = !mods.any();
        match vk {
            VK_TAB if !mods.ctrl && !mods.alt => {
                self.next_focus(mods.shift, out);
                return true;
            }
            VK_ESCAPE if plain => {
                self.closing = true;
                out.push(Action::Close);
                return true;
            }
            _ => {}
        }
        match self.focus {
            Focus::Preamp if plain => {
                let step = match vk {
                    VK_LEFT | VK_DOWN => -PREAMP_STEP_DB,
                    VK_RIGHT | VK_UP => PREAMP_STEP_DB,
                    VK_NEXT => -PREAMP_PAGE_DB,
                    VK_PRIOR => PREAMP_PAGE_DB,
                    _ => 0.0,
                };
                if step != 0.0 {
                    self.cues = true;
                    self.set_preamp(self.m.s.peq.preamp_db + step, out);
                    self.d.win.invalidate();
                    return true;
                }
            }
            Focus::Table if plain => match vk {
                VK_DELETE => {
                    self.remove_band(out);
                    return true;
                }
                VK_INSERT => {
                    self.add_band(out);
                    return true;
                }
                _ => {
                    if self.table.key(vk) {
                        self.cues = true;
                        self.table_moved();
                        return true;
                    }
                }
            },
            Focus::Results if plain && self.results.key(vk) => {
                self.cues = true;
                self.update_buttons();
                self.d.win.invalidate();
                return true;
            }
            Focus::Kind | Focus::Preset => {
                let which = if self.focus == Focus::Kind {
                    Combo::Kind
                } else {
                    Combo::Preset
                };
                let open = (vk == VK_DOWN && mods.alt && !mods.ctrl)
                    || ((vk == VK_F4 || vk == VK_SPACE) && plain);
                if open {
                    self.open_menu(env, which, true);
                    return true;
                }
                if plain && matches!(vk, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END) {
                    self.cues = true;
                    self.combo_key(which, vk, out);
                    return true;
                }
            }
            _ => {}
        }
        match vk {
            VK_SPACE if plain => {
                match self.focus {
                    Focus::Enabled => self.toggle_enabled(out),
                    Focus::BandOn => self.toggle_band(out),
                    Focus::Crossfeed => self.toggle_crossfeed(out),
                    Focus::Button(b) => self.press(b, out),
                    _ => return false,
                }
                true
            }
            // Enter: the focused button; in the results Load, in the table the
            // band's frequency; elsewhere the default button (Close).
            VK_RETURN if !mods.alt => {
                match self.focus {
                    Focus::Button(b) => self.press(b, out),
                    Focus::Results => self.load_selected(),
                    Focus::Table if self.m.band().is_some() => {
                        self.cues = true;
                        self.set_focus(Focus::Field(Field::Freq), out);
                        if let Some(e) = &self.fields[Field::Freq.index()] {
                            e.select_all();
                        }
                    }
                    _ => self.press(CLOSE, out),
                }
                true
            }
            _ => false,
        }
    }

    /// The wheel scrolls the list under the pointer; over the slider it moves the
    /// preamp 0.5 dB a notch.
    fn wheel(&mut self, delta: i32, x: i32, y: i32, out: &mut Vec<Action>) {
        let lines = window::wheel_scroll_lines();
        if self.l.table.contains(x, y) {
            self.table.wheel(delta, lines);
        } else if self.l.results.contains(x, y) {
            self.results.wheel(delta, lines);
        } else if self.l.slider.contains(x, y) {
            self.wheel += delta;
            let notches = self.wheel / 120;
            if notches != 0 {
                self.wheel -= notches * 120;
                let v = self.m.s.peq.preamp_db + notches as f32 * PREAMP_STEP_DB;
                self.set_preamp(v, out);
            }
        }
        self.d.win.invalidate();
    }

    fn hot_at(&self, x: i32, y: i32) -> Hot {
        let band = self.m.band().is_some();
        let l = &self.l;
        if l.enabled.contains(x, y) {
            Hot::Enabled
        } else if l.slider.contains(x, y) {
            Hot::Preamp
        } else if band && l.band_on.contains(x, y) {
            Hot::BandOn
        } else if band && l.kind.contains(x, y) {
            Hot::Kind
        } else if l.crossfeed.contains(x, y) {
            Hot::Crossfeed
        } else if l.preset.contains(x, y) {
            Hot::Preset
        } else {
            Hot::None
        }
    }

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool, out: &mut Vec<Action>) {
        // The boxes take their own clicks: a click here ends typing in a field.
        self.commit_fields(out);
        if let Some(b) = self.buttons.at(x, y) {
            self.buttons.pressed = Some(b);
            self.buttons.hover = Some(b);
            self.d.win.set_capture();
            self.set_focus(Focus::Button(b), out);
            return;
        }
        let l = self.l;
        let band = self.m.band();
        if l.enabled.contains(x, y) {
            self.set_focus(Focus::Enabled, out);
            self.toggle_enabled(out);
        } else if l.slider.contains(x, y) {
            self.set_focus(Focus::Preamp, out);
            if double {
                self.set_preamp(0.0, out);
            } else {
                self.drag = true;
                self.d.win.set_capture();
                self.drag_preamp(x, out);
            }
        } else if l.table.contains(x, y) {
            self.set_focus(Focus::Table, out);
            match self.table.mouse_down(x, y) {
                Press::Row(_) => {
                    self.table_moved();
                    if double {
                        self.set_focus(Focus::Field(Field::Freq), out);
                        if let Some(e) = &self.fields[Field::Freq.index()] {
                            e.select_all();
                        }
                    }
                }
                Press::Thumb => self.d.win.set_capture(),
                _ => {}
            }
        } else if band.is_some() && l.band_on.contains(x, y) {
            self.set_focus(Focus::BandOn, out);
            self.toggle_band(out);
        } else if band.is_some() && l.kind.contains(x, y) {
            self.set_focus(Focus::Kind, out);
            self.open_menu(env, Combo::Kind, false);
        } else if let Some(f) = Field::ALL
            .into_iter()
            .find(|&f| field_shown(band, f) && l.fields[f.index()].contains(x, y))
        {
            self.set_focus(Focus::Field(f), out);
        } else if l.search.contains(x, y) {
            self.set_focus(Focus::Search, out);
        } else if l.results.contains(x, y) {
            self.set_focus(Focus::Results, out);
            match self.results.mouse_down(x, y) {
                Press::Row(_) => {
                    self.update_buttons();
                    if double {
                        self.load_selected();
                    }
                }
                Press::Thumb => self.d.win.set_capture(),
                _ => {}
            }
        } else if l.crossfeed.contains(x, y) {
            self.set_focus(Focus::Crossfeed, out);
            self.toggle_crossfeed(out);
        } else if l.preset.contains(x, y) {
            self.set_focus(Focus::Preset, out);
            self.open_menu(env, Combo::Preset, false);
        }
        self.d.win.invalidate();
    }

    fn paint(&mut self, env: &Env) {
        let win_focus = self.d.win.has_focus();
        let field_focus = Field::ALL.into_iter().find(|f| {
            self.fields[f.index()]
                .as_ref()
                .is_some_and(|e| e.has_focus())
        });
        let search_focus = self.search.as_ref().is_some_and(|e| e.has_focus());
        let status_line = index_status(
            &self.index,
            &self.query,
            self.matches,
            self.downloading.as_deref(),
        );
        let p = Paint {
            l: &self.l,
            m: &self.m,
            table: &self.table,
            results: &self.results,
            entries: entries_of(&self.index),
            hits: &self.hits,
            buttons: &self.buttons,
            focus: win_focus.then_some(self.focus),
            cues: self.cues && win_focus,
            field_focus,
            search_focus,
            hot: self.hot,
            drag: self.drag,
            menu: self.menu.as_ref().map(|(_, c)| *c),
            texts: None,
            search_text: None,
            hint: search_hint(&self.hits, &self.query),
            index_status: &status_line,
            status: &self.status,
            scale: self.d.scale,
            size: (self.d.w, self.d.h),
        };
        let PeqDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    m: &'a Model,
    table: &'a LineList,
    results: &'a LineList,
    entries: &'a [IndexEntry],
    hits: &'a [usize],
    buttons: &'a Buttons,
    /// The control with the keyboard focus while the window (not a box) has it.
    focus: Option<Focus>,
    /// Focus rectangles are shown.
    cues: bool,
    field_focus: Option<Field>,
    search_focus: bool,
    hot: Hot,
    drag: bool,
    menu: Option<Combo>,
    /// Snapshot mode has no native boxes: the texts drawn in their place.
    texts: Option<[&'a str; 3]>,
    search_text: Option<&'a str>,
    /// Shown in the empty results list (nothing searched for yet).
    hint: Option<&'a str>,
    index_status: &'a str,
    status: &'a str,
    scale: f32,
    size: (i32, i32),
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    let peq = &p.m.s.peq;
    let cue = |f: Focus| p.cues && p.focus == Some(f);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    // Top row.
    controls::draw_checkbox(
        &cx,
        l.enabled,
        t!("dialog.peq.enabled"),
        CheckLook {
            checked: peq.enabled,
            hover: p.hot == Hot::Enabled,
            focused: cue(Focus::Enabled),
            disabled: false,
        },
    );
    cx.text(t!("dialog.peq.preamp"), l.preamp_label, t.text);
    let thumb = if p.drag {
        ThumbState::Drag
    } else if p.hot == Hot::Preamp {
        ThumbState::Hover
    } else {
        ThumbState::Normal
    };
    controls::draw_slider(
        &cx,
        l.slider,
        preamp_frac(peq.preamp_db),
        SliderLook {
            thumb,
            focused: cue(Focus::Preamp),
            hide_disabled_thumb: false,
        },
    );
    c.text(
        &db_text(peq.preamp_db),
        l.preamp_value,
        &cx.style(t.text).tnum(true),
    );
    // Left column.
    paint_graph(&cx, l.graph, peq, p.m.selected);
    paint_title(&cx, l.bands_title, t!("dialog.peq.bands"));
    paint_table(&cx, p);
    paint_editor(&cx, p);
    // Right column.
    paint_title(&cx, l.profile_title, t!("dialog.peq.profile"));
    let profile = p.m.s.profile.trim();
    if profile.is_empty() {
        cx.text(
            t!("dialog.peq.no_profile"),
            l.profile_line,
            t.text_secondary,
        );
    } else {
        cx.text(
            &t!("dialog.peq.current", name = profile),
            l.profile_line,
            t.text,
        );
    }
    controls::draw_edit_frame(&cx, l.search, p.search_focus);
    if let Some(q) = p.search_text {
        let r = controls::edit_child_rect(l.search, s).inset(0, 0, 0, px(3, s));
        if q.is_empty() {
            cx.text(t!("dialog.peq.search_cue"), r, t.text_secondary);
        } else {
            cx.text(q, r, t.text);
        }
    }
    p.results.draw(&cx, p.focus == Some(Focus::Results), |i| {
        p.hits
            .get(i)
            .and_then(|&k| p.entries.get(k))
            .map(|e| (e.name.clone(), entry_source(e)))
            .unwrap_or_default()
    });
    if let Some(hint) = p.hint {
        let rows = p
            .results
            .rows_rect()
            .inset(0, px(CELL_PAD, s), 0, px(CELL_PAD, s));
        c.text(hint, rows, &cx.style(t.text_secondary).align(Align::Center));
    }
    cx.text(p.index_status, l.index_status, t.text_secondary);
    paint_title(&cx, l.crossfeed_title, t!("dialog.peq.crossfeed"));
    controls::draw_checkbox(
        &cx,
        l.crossfeed,
        t!("dialog.peq.crossfeed_enabled"),
        CheckLook {
            checked: p.m.s.crossfeed.enabled,
            hover: p.hot == Hot::Crossfeed,
            focused: cue(Focus::Crossfeed),
            disabled: false,
        },
    );
    cx.text(t!("dialog.peq.crossfeed_preset"), l.preset_label, t.text);
    controls::draw_combo(
        &cx,
        l.preset,
        &crossfeed_text(&p.m.s.crossfeed),
        ComboLook {
            hover: p.hot == Hot::Preset,
            open: p.menu == Some(Combo::Preset),
            focused: p.focus == Some(Focus::Preset),
            disabled: false,
        },
    );
    // Bottom row.
    cx.text(p.status, l.status, t.text);
    let button_focus = match p.focus {
        Some(Focus::Button(b)) if p.cues => Some(b),
        _ => None,
    };
    p.buttons.draw(&cx, button_focus);
}

/// A group title (Semibold, as the Preferences pages).
fn paint_title(cx: &Ctx, r: Rect, text: &str) {
    cx.c.text(text, r, &cx.style_w(cx.t.text, W_SEMIBOLD));
}

/// `+12`, `0`, `-6`: a level on the graph's axis.
fn level_label(db: f64) -> String {
    if db.abs() < 0.5 {
        "0".to_string()
    } else {
        format!("{db:+.0}")
    }
}

/// `20`, `500`, `1k`, `20k`: a frequency on the graph's axis.
fn freq_label(f: f64) -> String {
    if f >= 1000.0 {
        format!("{:.0}k", f / 1000.0)
    } else {
        format!("{f:.0}")
    }
}

/// The frequency response: 20 Hz–20 kHz on a log axis, ±12 dB or more in 6 dB
/// steps as the curve needs, a dot on each enabled band (a ring on the selected
/// one). A switched-off equalizer shows its curve in the disabled colour.
fn paint_graph(cx: &Ctx, r: Rect, peq: &PeqSettings, selected: Option<usize>) {
    let (c, t, s) = (cx.c, cx.t, cx.s);
    c.fill(r, t.surface);
    c.frame(r, t.line, 1);
    let inner = r.inset_all(1);
    if inner.w < px(80, s) || inner.h < px(60, s) {
        return;
    }
    let n = usize::try_from(inner.w / 2).unwrap_or(0).clamp(64, 1200);
    let freqs: Vec<f64> = (0..n)
        .map(|i| 20.0 * 1000f64.powf(i as f64 / (n - 1) as f64))
        .collect();
    let curve = peq.curve_db(&freqs, GRAPH_RATE);
    let peak = curve.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let range = ((peak / 6.0).ceil() * 6.0).clamp(12.0, 48.0);
    let step = if range <= 24.0 { 6.0 } else { 12.0 };
    let th = px(TEXT_H, s);
    let lw = cx
        .measure(&level_label(range), W_REGULAR)
        .max(cx.measure(&level_label(-range), W_REGULAR))
        + px(10, s);
    let plot = Rect::new(
        inner.x + lw,
        inner.y + px(10, s),
        (inner.w - lw - px(16, s)).max(1),
        (inner.h - px(16, s) - th).max(1),
    );
    let xf = |f: f64| plot.x as f64 + (f / 20.0).log10() / 3.0 * plot.w as f64;
    let yd = |db: f64| plot.y as f64 + (range - db) / (2.0 * range) * plot.h as f64;
    // Frequency grid: 1-2-5 lines with labels (the end ones inside the plot's
    // width), the others lighter.
    let label_w = px(40, s);
    for decade in [10.0f64, 100.0, 1000.0, 10_000.0] {
        for k in 1..10 {
            let f = decade * f64::from(k);
            if !(20.0..=20_000.0).contains(&f) {
                continue;
            }
            let x = xf(f).round() as i32;
            let major = matches!(k, 1 | 2 | 5);
            c.vline(x, plot.y, plot.h, if major { t.line } else { t.line_soft });
            if major {
                let (lx, align) = if f <= 20.0 {
                    (x, Align::Left)
                } else if f >= 20_000.0 {
                    (x - label_w, Align::Right)
                } else {
                    (x - label_w / 2, Align::Center)
                };
                let lr = Rect::new(lx, plot.bottom() + px(2, s), label_w, th);
                c.text(&freq_label(f), lr, &cx.style(t.text_secondary).align(align));
            }
        }
    }
    // Level grid, 0 dB stronger.
    let right = cx.style(t.text_secondary).align(Align::Right);
    let lines = (2.0 * range / step).round() as i32;
    for k in 0..=lines {
        let db = range - f64::from(k) * step;
        let y = yd(db).round() as i32;
        let color = if db.abs() < 0.5 {
            t.text_disabled
        } else {
            t.line
        };
        c.hline(plot.x, y, plot.w, color);
        let lr = Rect::new(inner.x, y - th / 2, lw - px(6, s), th);
        c.text(&level_label(db), lr, &right);
    }
    let color = if peq.enabled {
        t.accent
    } else {
        t.text_disabled
    };
    let pts: Vec<(f32, f32)> = freqs
        .iter()
        .zip(&curve)
        .map(|(&f, &db)| (xf(f) as f32, yd(db.clamp(-range, range)) as f32))
        .collect();
    c.push_clip(plot.inset_all(-px(6, s)));
    c.polyline(&pts, (2.0 * s).max(1.0), color);
    for (i, b) in peq.bands.iter().enumerate().take(MAX_BANDS) {
        if !b.enabled || !(20.0..=20_000.0).contains(&b.freq_hz) {
            continue;
        }
        let f = f64::from(b.freq_hz);
        let db = peq.response_db(f, GRAPH_RATE).clamp(-range, range);
        let (x, y) = (xf(f) as f32, yd(db) as f32);
        if selected == Some(i) {
            cx.ring(x, y, px(13, s) as f32, color);
        }
        cx.disc(x, y, px(7, s) as f32, color);
    }
    c.pop_clip();
}

/// The band table: the header strip and the rows (a switched-off band in the
/// secondary colour, `—` for the gain of a filter without one).
fn paint_table(cx: &Ctx, p: &Paint) {
    let (c, t, s) = (cx.c, cx.t, cx.s);
    let l = p.l;
    let pad = px(CELL_PAD, s);
    let h = l.header;
    c.fill(h, t.header_bg);
    c.frame(h, t.line, 1);
    let headers = [
        ("#", Align::Left),
        (t!("dialog.peq.col_type"), Align::Left),
        (t!("dialog.peq.col_freq"), Align::Right),
        (t!("dialog.peq.col_gain"), Align::Right),
        (t!("dialog.peq.col_q"), Align::Right),
    ];
    for (i, (label, align)) in headers.iter().enumerate() {
        let (x, w) = l.cols[i];
        if i > 0 {
            c.vline(x, h.y + 1, h.h - 2, t.line_header);
        }
        let r = Rect::new(x + pad, h.y, (w - 2 * pad).max(0), h.h);
        c.text(label, r, &cx.style(t.text_header).align(*align));
    }
    let bands = &p.m.s.peq.bands;
    p.table.draw_rows(
        cx,
        p.focus == Some(Focus::Table),
        |i, r, main_c, second_c| {
            let Some(b) = bands.get(i) else {
                return;
            };
            let color = if b.enabled { main_c } else { second_c };
            let gain = if b.kind.uses_gain() {
                format!("{} dB", format_gain(b.gain_db))
            } else {
                "—".to_string()
            };
            let cells = [
                ((i + 1).to_string(), Align::Left),
                (kind_label(b.kind).to_string(), Align::Left),
                (format!("{} Hz", format_freq(b.freq_hz)), Align::Right),
                (gain, Align::Right),
                (format_q(b.q), Align::Right),
            ];
            for (k, (text, align)) in cells.iter().enumerate() {
                let (x, w) = l.cols[k];
                let cr = Rect::new(x + pad, r.y, (w - 2 * pad).max(0), r.h);
                c.text(text, cr, &cx.style(color).align(*align).tnum(true));
            }
        },
    );
    if bands.is_empty() {
        let rows = p.table.rows_rect().inset(0, pad, 0, pad);
        c.text(
            t!("dialog.peq.no_bands"),
            rows,
            &cx.style(t.text_secondary).align(Align::Center),
        );
    }
}

/// The selected band's controls: On, the type combo and the three fields with
/// their labels; all disabled without a band.
fn paint_editor(cx: &Ctx, p: &Paint) {
    let (t, s) = (cx.t, cx.s);
    let l = p.l;
    let band = p.m.band();
    let on = band.is_some();
    let labels = [
        t!("dialog.peq.col_type"),
        t!("dialog.peq.freq"),
        t!("dialog.peq.gain"),
        t!("dialog.peq.col_q"),
    ];
    for (k, label) in labels.iter().enumerate() {
        let shown = match k {
            0 => on,
            _ => field_shown(band, Field::ALL[k - 1]),
        };
        let color = if shown { t.text } else { t.text_disabled };
        cx.text(label, l.field_labels[k], color);
    }
    controls::draw_checkbox(
        cx,
        l.band_on,
        t!("dialog.peq.band_on"),
        CheckLook {
            checked: band.is_some_and(|b| b.enabled),
            hover: on && p.hot == Hot::BandOn,
            focused: on && p.cues && p.focus == Some(Focus::BandOn),
            disabled: !on,
        },
    );
    controls::draw_combo(
        cx,
        l.kind,
        band.map_or("", |b| kind_label(b.kind)),
        ComboLook {
            hover: on && p.hot == Hot::Kind,
            open: p.menu == Some(Combo::Kind),
            focused: on && p.focus == Some(Focus::Kind),
            disabled: !on,
        },
    );
    for f in Field::ALL {
        let r = l.fields[f.index()];
        if field_shown(band, f) {
            let focused =
                p.field_focus == Some(f) || (p.texts.is_some() && p.focus == Some(Focus::Field(f)));
            controls::draw_edit_frame(cx, r, focused);
            if let Some(texts) = p.texts {
                let tr = controls::edit_child_rect(r, s).inset(0, 0, 0, px(3, s));
                cx.text(texts[f.index()], tr, t.text);
            }
        } else {
            // No band, or a filter without gain: an empty, disabled box.
            cx.round_box(r, cx.radius(), t.chrome_bg, t.line);
        }
    }
}

/// AutoEQ results of the snapshots (part of the real index's format).
const DEMO_INDEX: &str = "# Index\n\n\
- [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990\n\
- [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990\n\
- [Sennheiser HD 660 S](./oratory1990/over-ear/Sennheiser%20HD%20660%20S) by oratory1990\n\
- [Sennheiser HD 650](./crinacle/GRAS%2043AG-7%20over-ear/Sennheiser%20HD%20650) by crinacle on GRAS 43AG-7\n\
- [Sennheiser HD 6XX](./crinacle/GRAS%2043AG-7%20over-ear/Sennheiser%20HD%206XX) by crinacle on GRAS 43AG-7\n\
- [Sennheiser HD 660 S2](./crinacle/711%20over-ear/Sennheiser%20HD%20660%20S2) by crinacle on 711\n\
- [Sennheiser HD 600](./Rtings/over-ear/Sennheiser%20HD%20600) by Rtings\n\
- [Sennheiser HD 650](./Innerfidelity/over-ear/Sennheiser%20HD%20650) by Innerfidelity\n\
- [Sennheiser HD 600](./Headphone.com%20Legacy/over-ear/Sennheiser%20HD%20600) by Headphone.com Legacy\n\
- [AKG K371](./oratory1990/over-ear/AKG%20K371) by oratory1990\n\
- [Beyerdynamic DT 770 Pro 80 Ohm](./oratory1990/over-ear/Beyerdynamic%20DT%20770%20Pro%2080%20Ohm) by oratory1990\n\
- [Moondrop Aria](./crinacle/711%20in-ear/Moondrop%20Aria) by crinacle on 711\n";

/// oratory1990's Sennheiser HD 650 result, as AutoEQ publishes it (snapshots).
const DEMO_PROFILE: &str = "Preamp: -6.1 dB
Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70
Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42
Filter 3: ON PK Fc 118 Hz Gain -3.1 dB Q 0.50
Filter 4: ON PK Fc 37 Hz Gain 0.7 dB Q 3.96
Filter 5: ON PK Fc 3169 Hz Gain -1.7 dB Q 3.89
Filter 6: ON HSC Fc 10000 Hz Gain -2.1 dB Q 0.70
Filter 7: ON PK Fc 1227 Hz Gain -1.2 dB Q 2.53
Filter 8: ON PK Fc 2055 Hz Gain 1.2 dB Q 3.23
Filter 9: ON PK Fc 587 Hz Gain 0.4 dB Q 1.19
Filter 10: ON PK Fc 5332 Hz Gain -1.1 dB Q 5.75
";

/// A few hand-made bands (the snapshots' default page); the last one is off.
fn demo_state() -> PeqState {
    PeqState {
        peq: PeqSettings {
            enabled: true,
            preamp_db: -4.5,
            bands: vec![
                Band::new(BandKind::LowShelf, 105.0, 4.5, 0.71),
                Band::new(BandKind::Peak, 320.0, -2.0, 1.2),
                Band::new(BandKind::Peak, 2800.0, -3.0, 2.5),
                Band {
                    enabled: false,
                    ..Band::new(BandKind::HighShelf, 9000.0, 2.0, 0.71)
                },
            ],
        },
        profile: String::new(),
        crossfeed: CrossfeedSettings::default(),
    }
}

/// Snapshot mode (`--dialog parametric-eq[:page]`, §20.2), on canned data and
/// without network: `""` hand-made bands with the third one selected;
/// `"profile"` oratory1990's HD 650 profile just loaded, crossfeed on;
/// `"search"` AutoEQ results for `hd 6` with the search box focused.
pub fn demo_snapshot(gfx: &Gfx, t: &Tokens, scale: f32, page: &str) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let l = compute_layout(w, h, scale, &Widths::measure(gfx, scale));
    let entries = autoeq::parse_index(DEMO_INDEX);
    let (m, query, status) = match page {
        "profile" => {
            let profile = autoeq::parse(DEMO_PROFILE);
            let mut m = Model::new(PeqState::default());
            m.apply_profile(&entry_label(&entries[1]), &profile);
            m.set_crossfeed(true);
            let status = tn!(
                "dialog.peq.loaded",
                m.s.peq.bands.len(),
                name = m.s.profile.clone()
            );
            (m, "", status)
        }
        "search" => (Model::new(demo_state()), "hd 6", String::new()),
        _ => {
            let mut m = Model::new(demo_state());
            m.selected = Some(2);
            (m, "", String::new())
        }
    };
    let mut table = LineList::new(None);
    table.set_rect(l.table, scale);
    table.set_len(m.s.peq.bands.len());
    table.selected = m.selected;
    let all = autoeq::search(&entries, query, usize::MAX);
    let hits: Vec<usize> = all.iter().copied().take(MAX_RESULTS).collect();
    let mut results = LineList::new(None);
    results.set_rect(l.results, scale);
    results.set_len(hits.len());
    results.selected = (!hits.is_empty()).then_some(0);
    let index = if query.is_empty() {
        Index::NotLoaded
    } else {
        Index::Ready(entries.clone())
    };
    let status_line = index_status(&index, query, all.len(), None);
    let mut buttons = Buttons::new(&button_labels(), Some(CLOSE));
    buttons.rects = l.buttons.to_vec();
    buttons.disabled[ADD] = m.s.peq.bands.len() >= MAX_BANDS;
    buttons.disabled[REMOVE] = m.band().is_none();
    buttons.disabled[LOAD] = results.selected.is_none();
    let texts = field_texts(m.band());
    let searching = !query.is_empty();
    let p = Paint {
        l: &l,
        m: &m,
        table: &table,
        results: &results,
        entries: &entries,
        hits: &hits,
        buttons: &buttons,
        focus: (!searching).then_some(Focus::Table),
        cues: false,
        field_focus: None,
        search_focus: searching,
        hot: Hot::None,
        drag: false,
        menu: None,
        texts: Some([&texts[0], &texts[1], &texts[2]]),
        search_text: Some(query),
        hint: search_hint(&hits, query),
        index_status: &status_line,
        status: &status,
        scale,
        size: (w, h),
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{self, Lang};

    fn hd650() -> Profile {
        autoeq::parse(DEMO_PROFILE)
    }

    #[test]
    fn fields_read_numbers_with_units_and_either_decimal_mark() {
        let f = |s: &str| parse_field(s, Field::Freq);
        assert_eq!(f("105"), Some(105.0));
        assert_eq!(f(" 2950 Hz "), Some(2950.0));
        assert_eq!(f("1.5k"), Some(1500.0));
        assert_eq!(f("2 kHz"), Some(2000.0));
        assert_eq!(f("31,5"), Some(31.5));
        // Three digits after the mark: thousands (Turkish writes 1.500).
        assert_eq!(f("1.500"), Some(1500.0));
        assert_eq!(f("2,950"), Some(2950.0));
        assert_eq!(f("12.25"), Some(12.25));
        assert_eq!(f("5 dB"), None, "not a frequency unit");
        assert_eq!(f(""), None);
        assert_eq!(f("inf"), None);
        let g = |s: &str| parse_field(s, Field::Gain);
        assert_eq!(g("-3.1"), Some(-3.1));
        assert_eq!(g("+6,5 dB"), Some(6.5));
        assert_eq!(g("-2.500"), Some(-2.5), "no thousands in a gain");
        assert_eq!(g("3 Hz"), None);
        let q = |s: &str| parse_field(s, Field::Q);
        assert_eq!(q("0.70"), Some(0.7));
        assert_eq!(q("1,42"), Some(1.42));
        assert_eq!(q("abc"), None);
        assert_eq!(q("1 dB"), None);
    }

    #[test]
    fn values_are_shown_rounded() {
        assert_eq!(format_freq(31.5), "31.5");
        assert_eq!(format_freq(40.0), "40");
        assert_eq!(format_freq(104.6), "105");
        assert_eq!(format_freq(8800.0), "8800");
        assert_eq!(format_gain(6.44), "+6.4");
        assert_eq!(format_gain(-3.06), "-3.1");
        assert_eq!(format_gain(-0.04), "0.0");
        assert_eq!(format_q(0.7), "0.70");
        assert_eq!(format_q(1.416), "1.42");
        assert_eq!(db_text(-6.4), "-6.4 dB");
        assert_eq!(db_text(0.0), "0.0 dB");
        assert_eq!(freq_label(20.0), "20");
        assert_eq!(freq_label(1000.0), "1k");
        assert_eq!(freq_label(20_000.0), "20k");
        assert_eq!(level_label(12.0), "+12");
        assert_eq!(level_label(-6.0), "-6");
        assert_eq!(level_label(0.0), "0");
    }

    #[test]
    fn fields_step_in_their_units() {
        // A semitone up from 1 kHz, an octave in twelve steps.
        assert_eq!(step_field(Field::Freq, 1000.0, true, false), 1059.0);
        let mut f = 1000.0;
        for _ in 0..12 {
            f = step_field(Field::Freq, f, true, false);
        }
        assert!((f - 2000.0).abs() <= 3.0, "{f}");
        assert_eq!(step_field(Field::Freq, 1000.0, false, true), 707.0);
        assert_eq!(step_field(Field::Freq, 31.5, true, false), 33.4);
        // The ends hold.
        assert_eq!(
            step_field(Field::Freq, MAX_FREQ_HZ, true, true),
            MAX_FREQ_HZ
        );
        assert_eq!(
            step_field(Field::Freq, MIN_FREQ_HZ, false, false),
            MIN_FREQ_HZ
        );
        assert_eq!(step_field(Field::Gain, -3.1, true, false), -3.0);
        assert_eq!(step_field(Field::Gain, 0.0, false, true), -1.0);
        assert_eq!(
            step_field(Field::Gain, MAX_GAIN_DB, true, false),
            MAX_GAIN_DB
        );
        assert_eq!(step_field(Field::Q, 1.0, true, false), 1.05);
        assert_eq!(step_field(Field::Q, 1.0, true, true), 1.25);
        // Small values still move (0.1 × 1.05 rounds back to 0.1).
        assert_eq!(step_field(Field::Q, MIN_Q, true, false), 0.11);
        assert_eq!(step_field(Field::Q, MIN_Q, false, false), MIN_Q);
        assert_eq!(step_field(Field::Q, MAX_Q, true, true), MAX_Q);
    }

    #[test]
    fn the_preamp_slider_maps_its_range() {
        assert_eq!(preamp_frac(-MAX_PREAMP_DB), 0.0);
        assert_eq!(preamp_frac(0.0), 0.5);
        assert_eq!(preamp_frac(99.0), 1.0);
        assert_eq!(preamp_at(0.0), -MAX_PREAMP_DB);
        assert_eq!(preamp_at(0.5), 0.0);
        assert_eq!(preamp_at(1.0), MAX_PREAMP_DB);
        // A drag snaps to 0.5 dB (0.36 → −6.72 dB).
        assert_eq!(preamp_at(0.36), -6.5);
    }

    #[test]
    fn bands_are_added_removed_and_edited() {
        let mut m = Model::new(PeqState::default());
        assert_eq!(m.selected, None);
        assert!(!m.remove_band());
        // The first band: a 0 dB peak at 1 kHz, selected.
        assert!(m.add_band());
        assert_eq!(m.selected, Some(0));
        assert_eq!(m.band(), Some(Band::default()));
        // Then an octave above the selected one…
        assert!(m.add_band());
        assert_eq!(m.selected, Some(1));
        assert_eq!(m.s.peq.bands[1].freq_hz, 2000.0);
        // …or between it and the next one (the geometric mean).
        m.selected = Some(0);
        assert!(m.add_band());
        assert_eq!(m.selected, Some(1));
        assert_eq!(m.s.peq.bands[1].freq_hz, 1414.0);
        let freqs: Vec<f32> = m.s.peq.bands.iter().map(|b| b.freq_hz).collect();
        assert_eq!(freqs, [1000.0, 1414.0, 2000.0]);
        // Near 20 kHz the new band goes an octave down.
        let mut high = Model::new(PeqState {
            peq: PeqSettings {
                enabled: true,
                preamp_db: 0.0,
                bands: vec![Band::new(BandKind::Peak, 16_000.0, 0.0, 1.0)],
            },
            ..PeqState::default()
        });
        assert!(high.add_band());
        assert_eq!(high.s.peq.bands[1].freq_hz, 8000.0);
        // Editing: values are clamped; an unchanged band is no change.
        let b = Band::new(BandKind::LowShelf, 50_000.0, -40.0, 0.01);
        assert!(m.set_band(1, b));
        assert_eq!(
            m.s.peq.bands[1],
            Band::new(BandKind::LowShelf, MAX_FREQ_HZ, -MAX_GAIN_DB, MIN_Q)
        );
        assert!(!m.set_band(1, b));
        assert!(!m.set_band(9, b));
        // At most 16 bands.
        while m.add_band() {}
        assert_eq!(m.s.peq.bands.len(), MAX_BANDS);
        // Removing keeps the selection in place (or on the new last band).
        m.selected = Some(MAX_BANDS - 1);
        assert!(m.remove_band());
        assert_eq!(m.selected, Some(MAX_BANDS - 2));
        m.selected = Some(3);
        let next = m.s.peq.bands[4];
        assert!(m.remove_band());
        assert_eq!((m.selected, m.band()), (Some(3), Some(next)));
        // A profile's name stays while bands are edited, and goes with the last.
        m.s.profile = "HD 650".into();
        while m.s.peq.bands.len() > 1 {
            assert!(m.remove_band());
        }
        assert_eq!(m.s.profile, "HD 650");
        assert!(m.remove_band());
        assert_eq!((m.selected, m.s.profile.as_str()), (None, ""));
    }

    #[test]
    fn auto_preamp_makes_room_for_the_boost() {
        let mut m = Model::new(PeqState::from(&DspSettings::default()));
        // Nothing boosted: 0 dB.
        assert!(!m.auto_preamp());
        assert_eq!(m.s.peq.preamp_db, 0.0);
        m.apply_profile("HD 650", &hd650());
        m.s.peq.preamp_db = 0.0;
        assert!(m.auto_preamp());
        let want = m.s.peq.recommended_preamp_db();
        assert!((f64::from(m.s.peq.preamp_db) - want).abs() < 1e-4);
        assert!(
            (m.s.peq.preamp_db - -6.1).abs() <= 0.31,
            "{}",
            m.s.peq.preamp_db
        );
        // The curve now stays at or below 0 dB.
        let freqs: Vec<f64> = (0..=200)
            .map(|i| 20.0 * 1000f64.powf(f64::from(i) / 200.0))
            .collect();
        let top =
            m.s.peq
                .curve_db(&freqs, GRAPH_RATE)
                .into_iter()
                .fold(f64::MIN, f64::max);
        assert!(top <= 0.05, "{top}");
        // The preamp is kept in range and to 0.1 dB.
        assert!(m.set_preamp(-30.0));
        assert_eq!(m.s.peq.preamp_db, -MAX_PREAMP_DB);
        assert!(m.set_preamp(1.26));
        assert_eq!(m.s.peq.preamp_db, 1.3);
        assert!(!m.set_preamp(1.3));
    }

    #[test]
    fn a_profile_replaces_the_bands_and_exports_back() {
        let mut m = Model::new(demo_state());
        m.s.peq.enabled = false;
        m.selected = Some(3);
        let p = hd650();
        m.apply_profile(" Sennheiser HD 650 (oratory1990) ", &p);
        assert!(m.s.peq.enabled, "a profile switches the equalizer on");
        assert_eq!(m.s.peq.preamp_db, -6.1);
        assert_eq!(m.s.peq.bands.len(), 10);
        assert_eq!(
            m.s.peq.bands[0],
            Band::new(BandKind::LowShelf, 105.0, 6.4, 0.7)
        );
        assert_eq!(m.s.profile, "Sennheiser HD 650 (oratory1990)");
        assert_eq!(m.selected, Some(0));
        // Export writes what Import reads.
        let again = autoeq::parse(&m.export_text());
        assert!(again.warnings.is_empty(), "{:?}", again.warnings);
        assert_eq!(again.preamp_db, m.s.peq.preamp_db);
        assert_eq!(again.bands, m.s.peq.bands);
        // A switched-off band is written as OFF and comes back with a warning.
        m.s.peq.bands[2].enabled = false;
        let again = autoeq::parse(&m.export_text());
        assert_eq!(again.bands.len(), 9);
        assert_eq!(again.warnings[0].kind, WarningKind::FilterOff);
        assert_eq!(
            m.export_name(),
            "Sennheiser HD 650 (oratory1990) ParametricEQ.txt"
        );
        m.s.profile = "A/B: test?".into();
        assert_eq!(m.export_name(), "A_B_ test_ ParametricEQ.txt");
        m.s.profile.clear();
        assert_eq!(m.export_name(), "Lorem ParametricEQ.txt");
    }

    #[test]
    fn imported_files_are_named_without_the_autoeq_suffix() {
        assert_eq!(
            import_name("Sennheiser HD 650 ParametricEQ.txt"),
            "Sennheiser HD 650"
        );
        assert_eq!(import_name("my eq.txt"), "my eq");
        assert_eq!(import_name("ParametricEQ.txt"), "ParametricEQ");
        let e = &autoeq::parse_index(DEMO_INDEX)[3];
        assert_eq!(entry_label(e), "Sennheiser HD 650 (crinacle, GRAS 43AG-7)");
        assert_eq!(entry_source(e), "crinacle · GRAS 43AG-7");
    }

    #[test]
    fn state_comes_from_the_settings() {
        let mut d = DspSettings {
            peq_enabled: true,
            peq_preamp_db: -3.0,
            peq_profile: "HD 650".into(),
            crossfeed_enabled: true,
            crossfeed_cutoff_hz: 650.0,
            crossfeed_feed_db: 9.5,
            ..DspSettings::default()
        };
        d.peq_bands = vec![Band::new(BandKind::Notch, 50.0, 0.0, 30.0)];
        let s = PeqState::from(&d);
        assert_eq!(s.peq, d.peq());
        assert_eq!(s.profile, "HD 650");
        assert_eq!(s.crossfeed, CrossfeedPreset::JanMeier.settings());
        // The model holds them in range.
        let m = Model::new(s);
        assert_eq!(m.s.peq.bands[0].q, MAX_Q);
        assert_eq!(m.selected, Some(0));
    }

    #[test]
    fn crossfeed_presets_keep_the_switch() {
        let mut m = Model::new(PeqState::default());
        assert_eq!(crossfeed_text(&m.s.crossfeed), "Default (700 Hz, 4.5 dB)");
        assert!(m.set_preset(CrossfeedPreset::JanMeier));
        assert!(
            !m.s.crossfeed.enabled,
            "picking a preset does not switch it on"
        );
        assert_eq!(crossfeed_text(&m.s.crossfeed), "Jan Meier (650 Hz, 9.5 dB)");
        assert!(!m.set_preset(CrossfeedPreset::JanMeier));
        assert!(m.set_crossfeed(true));
        assert!(m.set_preset(CrossfeedPreset::ChuMoy));
        assert!(m.s.crossfeed.enabled);
        let custom = CrossfeedSettings {
            enabled: true,
            cutoff_hz: 800.0,
            feed_db: 7.0,
        };
        assert_eq!(crossfeed_text(&custom), "Custom (800 Hz, 7.0 dB)");
        let tr = i18n::text_in(Lang::Tr, "dialog.peq.preset_custom");
        assert_eq!(tr, "Özel");
        // Combo keys walk the presets.
        assert_eq!(combo_step(Some(0), 3, VK_DOWN), Some(1));
        assert_eq!(combo_step(Some(2), 3, VK_DOWN), Some(2));
        assert_eq!(combo_step(None, 3, VK_UP), Some(0));
        assert_eq!(combo_step(Some(1), 3, VK_END), Some(2));
        assert_eq!(combo_step(Some(1), 3, VK_SPACE), None);
    }

    #[test]
    fn profile_warnings_are_shown_in_the_interface_language() {
        let p = autoeq::parse(
            "Preamp: -3 dB\nFilter 1: ON AP Fc 100 Hz\nFilter 2: ON PK Fc 1000 Hz Gain 40 dB Q 1\n",
        );
        assert_eq!(p.warnings.len(), 2);
        assert_eq!(
            warning_text(&p.warnings[0]),
            "line 2: filter type AP not supported"
        );
        assert_eq!(
            warnings_text(&p.warnings),
            "2 warnings, the first: line 2: filter type AP not supported"
        );
        assert_eq!(warnings_text(&[]), "");
        let w = Warning {
            line: 30,
            kind: WarningKind::TooManyFilters { dropped: 4 },
        };
        assert_eq!(warning_text(&w), "line 30: more than 16 filters, 4 dropped");
        let tr = i18n::text_in(Lang::Tr, "dialog.peq.warn_too_many");
        assert_eq!(
            i18n::format(tr, &[("line", &30), ("max", &16), ("n", &4)]),
            "30. satır: 16 filtreden fazla, 4 filtre atıldı"
        );
    }

    #[test]
    fn the_status_line_follows_the_index() {
        let entries = autoeq::parse_index(DEMO_INDEX);
        assert_eq!(
            index_status(&Index::NotLoaded, "", 0, None),
            "Measurements from the AutoEQ project"
        );
        assert_eq!(
            index_status(&Index::Loading, "hd", 0, None),
            "Loading the AutoEQ index…"
        );
        let ready = Index::Ready(entries);
        assert_eq!(
            index_status(&ready, " ", 0, None),
            "12 headphones in the AutoEQ index"
        );
        assert_eq!(index_status(&ready, "hd 6", 9, None), "9 matches");
        assert_eq!(
            index_status(&ready, "zzz", 0, None),
            "No matching headphones"
        );
        assert_eq!(
            index_status(&ready, "hd", 9, Some("AKG K371 (oratory1990)")),
            "Downloading AKG K371 (oratory1990)…"
        );
        assert_eq!(
            index_status(&Index::Failed("HTTP status 500".into()), "", 0, None),
            "AutoEQ index unavailable: HTTP status 500"
        );
    }

    /// Widths at 96 DPI as measured (English) and wider (Turkish-like texts).
    const W96: [Widths; 2] = [
        Widths {
            enabled: 69,
            band_on: 36,
            crossfeed: 151,
            preamp: 48,
            value: 54,
            preset: 40,
            buttons: [88, 75, 88, 75, 75, 75, 75],
        },
        Widths {
            enabled: 54,
            band_on: 47,
            crossfeed: 166,
            preamp: 64,
            value: 54,
            preset: 68,
            buttons: [124, 78, 90, 75, 84, 88, 75],
        },
    ];

    fn inside(r: Rect, w: i32, h: i32) -> bool {
        r.x >= 0 && r.y >= 0 && r.w > 0 && r.h > 0 && r.right() <= w && r.bottom() <= h
    }

    fn scaled(wd: &Widths, s: f32) -> Widths {
        let sc = |v: i32| (v as f32 * s).ceil() as i32;
        Widths {
            enabled: sc(wd.enabled),
            band_on: sc(wd.band_on),
            crossfeed: sc(wd.crossfeed),
            preamp: sc(wd.preamp),
            value: sc(wd.value),
            preset: sc(wd.preset),
            buttons: wd.buttons.map(sc),
        }
    }

    #[test]
    fn layout_fits_at_every_size_and_scale() {
        for wd in &W96 {
            for s in [1.0f32, 1.25, 1.5, 2.0] {
                for (cw, ch) in [SIZE, MIN, (1400, 900)] {
                    let (w, h) = (px(cw, s), px(ch, s));
                    let l = compute_layout(w, h, s, &scaled(wd, s));
                    let all = [
                        l.enabled,
                        l.preamp_label,
                        l.slider,
                        l.preamp_value,
                        l.graph,
                        l.bands_title,
                        l.header,
                        l.table,
                        l.band_on,
                        l.kind,
                        l.profile_title,
                        l.profile_line,
                        l.search,
                        l.results,
                        l.index_status,
                        l.crossfeed_title,
                        l.crossfeed,
                        l.preset_label,
                        l.preset,
                        l.status,
                    ];
                    let ctx = format!("{s} {cw}x{ch} {wd:?}");
                    for r in all
                        .iter()
                        .chain(&l.fields)
                        .chain(&l.field_labels)
                        .chain(&l.buttons)
                    {
                        assert!(inside(*r, w, h), "{ctx} {r:?}");
                    }
                    // The top row runs left to right.
                    let top = [
                        l.enabled,
                        l.preamp_label,
                        l.slider,
                        l.preamp_value,
                        l.buttons[AUTO],
                    ];
                    for pair in top.windows(2) {
                        assert!(pair[0].right() < pair[1].x, "{ctx} {pair:?}");
                    }
                    // Left column, top to bottom.
                    let left = [
                        l.buttons[AUTO],
                        l.graph,
                        l.buttons[ADD],
                        l.header,
                        l.table,
                        l.field_labels[0],
                        l.kind,
                        l.buttons[CLOSE],
                    ];
                    for pair in left.windows(2) {
                        assert!(pair[0].y < pair[1].y, "{ctx} {pair:?}");
                    }
                    assert!(l.graph.bottom() < l.buttons[ADD].y, "{ctx}");
                    assert_eq!(l.header.bottom() - 1, l.table.y, "{ctx}");
                    assert!(l.table.bottom() < l.field_labels[0].y, "{ctx}");
                    assert!(l.field_labels[0].bottom() <= l.kind.y, "{ctx}");
                    assert!(l.kind.bottom() < l.status.y, "{ctx}");
                    assert!(l.graph.h >= px(GRAPH_MIN_H, s), "{ctx}");
                    // The table shows at least five bands.
                    assert!(l.table.h - 2 >= 5 * px(20, s), "{ctx}");
                    // Bands row: title, Add band, Remove band.
                    assert!(l.bands_title.right() < l.buttons[ADD].x, "{ctx}");
                    assert!(l.buttons[ADD].right() < l.buttons[REMOVE].x, "{ctx}");
                    assert_eq!(l.buttons[REMOVE].right(), l.graph.right(), "{ctx}");
                    // The fields run left to right under their columns.
                    let row = [l.band_on, l.kind, l.fields[0], l.fields[1], l.fields[2]];
                    for pair in row.windows(2) {
                        assert!(pair[0].right() < pair[1].x, "{ctx} {pair:?}");
                    }
                    assert_eq!(l.fields[2].right(), l.table.right(), "{ctx}");
                    for (k, r) in [l.kind, l.fields[0], l.fields[1], l.fields[2]]
                        .iter()
                        .enumerate()
                    {
                        assert_eq!(r.x, l.cols[k + 1].0, "{ctx}");
                        assert_eq!(l.field_labels[k].x, r.x, "{ctx}");
                    }
                    // The columns tile the rows.
                    for pair in l.cols.windows(2) {
                        assert_eq!(pair[0].0 + pair[0].1, pair[1].0, "{ctx}");
                    }
                    // The right column: left of nothing, beside the left one.
                    assert!(l.graph.right() < l.search.x, "{ctx}");
                    let right = [
                        l.profile_title,
                        l.profile_line,
                        l.search,
                        l.results,
                        l.index_status,
                        l.buttons[LOAD],
                        l.crossfeed_title,
                        l.crossfeed,
                        l.preset,
                    ];
                    for pair in right.windows(2) {
                        assert!(pair[0].bottom() <= pair[1].y, "{ctx} {pair:?}");
                    }
                    assert!(l.results.h >= 6 * px(20, s), "{ctx}");
                    assert!(l.buttons[LOAD].right() < l.buttons[IMPORT].x, "{ctx}");
                    assert!(l.buttons[IMPORT].right() < l.buttons[EXPORT].x, "{ctx}");
                    assert_eq!(l.buttons[EXPORT].right(), l.search.right(), "{ctx}");
                    assert!(l.preset_label.right() < l.preset.x, "{ctx}");
                    assert!(l.preset.bottom() < l.buttons[CLOSE].y, "{ctx}");
                    assert_eq!(l.buttons[CLOSE].right(), w - px(PAD, s), "{ctx}");
                    assert!(l.status.right() < l.buttons[CLOSE].x, "{ctx}");
                }
            }
        }
    }

    #[test]
    fn every_text_has_a_turkish_translation() {
        // The window's own keys exist in both languages and differ where they
        // should (the rest of the check is the i18n module's key parity test).
        for key in [
            "dialog.peq.title",
            "dialog.peq.auto_preamp",
            "dialog.peq.add_band",
            "dialog.peq.crossfeed_enabled",
            "dialog.peq.search_cue",
            "dialog.peq.kind_low_shelf",
        ] {
            assert_ne!(
                i18n::text_in(Lang::Tr, key),
                i18n::text_in(Lang::En, key),
                "{key}"
            );
        }
        assert_eq!(kind_label(BandKind::HighShelf), "High shelf");
        assert_eq!(
            i18n::text_in(Lang::Tr, "dialog.peq.kind_high_shelf"),
            "Yüksek raf"
        );
    }
}
