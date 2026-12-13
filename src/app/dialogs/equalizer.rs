//! Equalizer window (§7.7 "Equalizer": 520×250, fixed; §8.1): Enabled
//! checkbox, preset combo, Save preset… · Reset on the top row, and eleven
//! vertical sliders below — Preamp and the ten bands (31 Hz … 16 kHz) — each
//! with its label above and its value (`+3.5`) below. Gains run from −12 to
//! +12 dB in 0.5 dB steps.
//!
//! * Every change goes out at once as [`Action::EqChanged`] (live preview).
//! * The combo lists the built-in presets, a separator and the user presets,
//!   and reads `Custom` while the gains match no preset.
//! * Save preset… turns the combo into a name box: Enter, Save preset… or
//!   leaving the box saves (when the name is valid), Esc cancels. The window
//!   does no file I/O: it sends [`Action::EqSavePreset`]; the application
//!   writes the file (`config::eq_presets::save`) and confirms with
//!   [`EqualizerDialog::preset_saved`].
//! * Sliders: drag (a click on the track moves the thumb there first), wheel
//!   (0.5 dB a notch), double-click = 0 dB; keys Up / Right +0.5, Down / Left
//!   −0.5, Page Up / Page Down ±3, Home +12, End −12.

use super::{style_edit, Action, Buttons, DialogMenu, DialogWin, Env};
use crate::app::commands::Cmd;
use crate::audio::dsp::eq::{builtin_presets, Preset, BAND_COUNT, MAX_GAIN_DB};
use crate::config::eq_presets::{self, MAX_NAME_CHARS};
use crate::config::settings::DspSettings;
use crate::geom::{px, Rect};
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, Mods, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::ui::draw::{font, Ctx, BASE_PX, W_REGULAR};
use crate::ui::menu::{Item, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{
    self, CheckLook, ComboLook, BUTTON_GAP, BUTTON_H, CHECK_BOX, EDIT_H,
};
use crate::ui::widgets::toolbar::ThumbState;
use crate::util::text::natural_cmp;
use crate::{i18n, t};

/// Client size at 96 DPI (the window is not resizable).
pub const CLIENT: (i32, i32) = (520, 250);
/// Preamp + the bands.
pub const SLIDERS: usize = 1 + BAND_COUNT;
/// Arrow keys and one wheel notch (dB); dragged values snap to it.
pub const STEP_DB: f32 = 0.5;
/// Page Up / Page Down (dB).
pub const PAGE_DB: f32 = 3.0;
/// Steps from one end of a slider to the other.
const SLIDER_STEPS: u32 = (2.0 * MAX_GAIN_DB / STEP_DB) as u32;
/// Labels of the band sliders (`audio::dsp::eq::BANDS_HZ`); the first slider
/// is Preamp (see [`slider_label`]).
pub const BAND_LABELS: [&str; BAND_COUNT] = [
    "31", "62", "125", "250", "500", "1k", "2k", "4k", "8k", "16k",
];

/// Label above slider `i`: Preamp, then the bands. Read at paint time (§18).
fn slider_label(i: usize) -> &'static str {
    match i.checked_sub(1) {
        None => t!("dialog.equalizer.preamp"),
        Some(b) => BAND_LABELS.get(b).copied().unwrap_or(""),
    }
}

const PAD: i32 = 12;
/// Space between the groups of the top row.
const GROUP_GAP: i32 = 12;
/// A label and its control.
const LABEL_GAP: i32 = 6;
/// Checkbox square → its label (§7.3).
const CHECK_GAP: i32 = 6;
const MIN_COMBO_W: i32 = 80;
/// Slider 24×140 (§7.7) with its label row above and value row below.
const SLIDER_W: i32 = 24;
const SLIDER_H: i32 = 140;
const LABEL_Y: i32 = 53;
const SLIDER_Y: i32 = 73;
const VALUE_Y: i32 = 217;
const TEXT_H: i32 = 16;
/// Slider centres: Preamp at the left padding, the ten bands 42 apart ending
/// at the right padding.
const PREAMP_CX: i32 = 32;
const BAND0_CX: i32 = 109;
const BAND_PITCH: i32 = 42;
/// Width of a band column (label, value, wheel area).
const COLUMN_W: i32 = 42;
/// The Preamp label may be wider than its column.
const PREAMP_LABEL_W: i32 = 64;
/// The seekbar's parts turned upright (§7.3: track 4, thumb 8×18): track at
/// x + 10, thumb 18×8 at x + 3.
const TRACK_X: i32 = 10;
const TRACK_W: i32 = 4;
const THUMB_X: i32 = 3;
const THUMB_W: i32 = 18;
const THUMB_H: i32 = 8;
/// The keyboard focus frame lies this far outside the slider.
const FOCUS_OUT: i32 = 2;

const NAME_ID: u16 = 260;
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
const VK_F4: u32 = 0x73;

/// Name of the built-in Flat preset: a stored value (`[dsp] eq_preset`), shown
/// translated (see [`preset_label`]).
const FLAT: &str = "Flat";
const SAVE: usize = 0;
const RESET: usize = 1;

/// Save preset…, Reset. The window's texts are read when it lays out and
/// paints (§18), so a language change shows after [`EqualizerDialog::relabel`].
fn button_labels() -> [&'static str; 2] {
    [
        t!("dialog.equalizer.save_preset"),
        t!("dialog.equalizer.reset"),
    ]
}

/// How the combo and its list show preset `name`: the built-in presets and
/// Custom in the interface language (§18); the stored names stay English and a
/// user preset keeps its own name.
fn preset_label(name: &str, builtin: bool) -> &str {
    if !builtin {
        return name;
    }
    match name {
        "Flat" => t!("dialog.equalizer.flat"),
        "Bass boost" => t!("dialog.equalizer.bass_boost"),
        "Treble boost" => t!("dialog.equalizer.treble_boost"),
        "Vocal" => t!("dialog.equalizer.vocal"),
        other => other,
    }
}

/// Keys of the names the combo shows for the built-in presets and Custom.
const SHOWN_RESERVED: [&str; 5] = [
    "dialog.equalizer.custom",
    "dialog.equalizer.flat",
    "dialog.equalizer.bass_boost",
    "dialog.equalizer.treble_boost",
    "dialog.equalizer.vocal",
];

/// The equalizer settings the window shows (the `[dsp]` keys).
#[derive(Clone, Debug, PartialEq)]
pub struct EqState {
    pub enabled: bool,
    pub preamp_db: f32,
    pub bands_db: [f32; BAND_COUNT],
    /// Name of the preset the gains match; empty = Custom.
    pub preset: String,
}

impl Default for EqState {
    fn default() -> EqState {
        EqState {
            enabled: false,
            preamp_db: 0.0,
            bands_db: [0.0; BAND_COUNT],
            preset: FLAT.to_string(),
        }
    }
}

impl From<&DspSettings> for EqState {
    fn from(d: &DspSettings) -> EqState {
        EqState {
            enabled: d.eq_enabled,
            preamp_db: d.eq_preamp_db,
            bands_db: d.eq_bands_db,
            preset: d.eq_preset.clone(),
        }
    }
}

/// A gain within ±12 dB (anything else → 0); `-0.0` becomes `0.0`.
fn clamp_db(db: f32) -> f32 {
    if db.is_finite() {
        // Adding +0.0 turns -0.0 into +0.0 and changes nothing else.
        db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB) + 0.0
    } else {
        0.0
    }
}

/// The nearest 0.5 dB step.
fn snap_db(db: f32) -> f32 {
    clamp_db((clamp_db(db) / STEP_DB).round() * STEP_DB)
}

/// A key's move on a slider.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Step {
    Up,
    Down,
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// Up / Right +0.5, Down / Left −0.5, Page Up / Page Down ±3, Home top
/// (+12), End bottom (−12).
fn key_step(vk: u32) -> Option<Step> {
    Some(match vk {
        VK_UP | VK_RIGHT => Step::Up,
        VK_DOWN | VK_LEFT => Step::Down,
        VK_PRIOR => Step::PageUp,
        VK_NEXT => Step::PageDown,
        VK_HOME => Step::Top,
        VK_END => Step::Bottom,
        _ => return None,
    })
}

/// A slider value after a step: the next 0.5 dB step up / down (a value
/// between steps moves to its neighbour), ±3 dB on the 0.5 dB grid, or an end.
fn stepped(db: f32, step: Step) -> f32 {
    let q = clamp_db(db) / STEP_DB;
    clamp_db(match step {
        Step::Up => ((q + 1e-3).floor() + 1.0) * STEP_DB,
        Step::Down => ((q - 1e-3).ceil() - 1.0) * STEP_DB,
        Step::PageUp => snap_db(db + PAGE_DB),
        Step::PageDown => snap_db(db - PAGE_DB),
        Step::Top => MAX_GAIN_DB,
        Step::Bottom => -MAX_GAIN_DB,
    })
}

/// Value label under a slider: `+3.5`, `-12.0`, `0.0`.
pub fn format_db(db: f32) -> String {
    let r = (clamp_db(db) * 10.0).round() / 10.0;
    if r.abs() < 0.05 {
        "0.0".to_string()
    } else {
        format!("{r:+.1}")
    }
}

/// The name a preset is saved under (cleaned), or `None` when it is empty or
/// reserved (a built-in preset or `Custom`, also as the combo shows them in
/// any interface language, §18).
pub fn valid_name(text: &str) -> Option<String> {
    let name = eq_presets::clean_name(text);
    let shown = [i18n::Lang::En, i18n::Lang::Tr].iter().any(|&lang| {
        SHOWN_RESERVED
            .iter()
            .any(|&k| eq_presets::same_name(i18n::text_in(lang, k), &name))
    });
    (!name.is_empty() && !eq_presets::is_reserved(&name) && !shown).then_some(name)
}

/// Preset picked by a key on the closed combo: Up / Left previous, Down /
/// Right next (the first one from Custom), Home first, End last. `None` when
/// the selection stays.
fn combo_step(selected: Option<usize>, n: usize, vk: u32) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let next = match (vk, selected) {
        (VK_HOME, _) => 0,
        (VK_END, _) => n - 1,
        (VK_UP | VK_LEFT, Some(i)) => i.checked_sub(1)?,
        (VK_DOWN | VK_RIGHT, Some(i)) => (i + 1 < n).then_some(i + 1)?,
        (VK_UP | VK_LEFT | VK_DOWN | VK_RIGHT, None) => 0,
        _ => return None,
    };
    (Some(next) != selected).then_some(next)
}

/// Parts of a vertical slider: track 4 px wide over the full height, thumb
/// 18×8 travelling so its centre spans the track (+12 dB at the top), and the
/// fill from the 0 dB point to the thumb centre.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct VParts {
    track: Rect,
    fill: Rect,
    thumb: Rect,
}

fn travel(hit: Rect, s: f32) -> i32 {
    (hit.h - px(THUMB_H, s)).max(0)
}

/// 0 at +12 dB (top) … 1 at −12 dB (bottom).
fn frac(db: f32) -> f32 {
    (MAX_GAIN_DB - clamp_db(db)) / (2.0 * MAX_GAIN_DB)
}

fn thumb_rect(hit: Rect, db: f32, s: f32) -> Rect {
    let y = hit.y + (travel(hit, s) as f32 * frac(db)).round() as i32;
    Rect::new(hit.x + px(THUMB_X, s), y, px(THUMB_W, s), px(THUMB_H, s))
}

/// The value (on the 0.5 dB grid) of a thumb whose top edge is at `top`.
fn db_at(hit: Rect, top: i32, s: f32) -> f32 {
    let f = ((top - hit.y) as f32 / travel(hit, s).max(1) as f32).clamp(0.0, 1.0);
    snap_db(MAX_GAIN_DB - f * 2.0 * MAX_GAIN_DB)
}

fn vparts(hit: Rect, db: f32, s: f32) -> VParts {
    let track = Rect::new(hit.x + px(TRACK_X, s), hit.y, px(TRACK_W, s), hit.h);
    let thumb = thumb_rect(hit, db, s);
    let half = thumb.h / 2;
    let zero = thumb_rect(hit, 0.0, s).y + half;
    let centre = thumb.y + half;
    let (a, b) = (zero.min(centre), zero.max(centre));
    VParts {
        track,
        fill: Rect::new(track.x, a, track.w, b - a),
        thumb,
    }
}

/// Measured text and button widths the layout needs.
#[derive(Copy, Clone, Debug)]
struct Widths {
    /// "Enabled" text.
    enabled: i32,
    /// "Preset:" text.
    preset: i32,
    /// Save preset…, Reset.
    buttons: [i32; 2],
}

impl Widths {
    fn measure(gfx: &Gfx, s: f32) -> Widths {
        let text = |t: &str| gfx.measure(t, font(s, W_REGULAR)).ceil() as i32;
        Widths {
            enabled: text(t!("dialog.equalizer.enabled")),
            preset: text(t!("dialog.equalizer.preset")),
            buttons: button_labels().map(|b| controls::button_width(gfx, b, s)),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct Layout {
    /// Checkbox row: box + label, the clickable part.
    check: Rect,
    preset_label: Rect,
    /// The combo; the name box takes its place while naming.
    combo: Rect,
    /// Save preset…, Reset.
    buttons: [Rect; 2],
    /// Per slider (Preamp first): label above, slider, value below, and the
    /// whole column (wheel area).
    labels: [Rect; SLIDERS],
    sliders: [Rect; SLIDERS],
    values: [Rect; SLIDERS],
    columns: [Rect; SLIDERS],
}

/// Centre x of slider `i` (0 = Preamp) at 96 DPI.
fn slider_cx(i: usize) -> i32 {
    if i == 0 {
        PREAMP_CX
    } else {
        BAND0_CX + BAND_PITCH * (i as i32 - 1)
    }
}

/// `(x, w)` of the 96-DPI span `a..b`, its edges scaled separately so
/// neighbours never overlap.
fn span(a: i32, b: i32, s: f32) -> (i32, i32) {
    (px(a, s), px(b, s) - px(a, s))
}

/// The whole window at scale `s` (it has one size).
fn compute_layout(s: f32, w: Widths) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let check_w = px(CHECK_BOX, s) + px(CHECK_GAP, s) + w.enabled + px(2, s);
    let check = Rect::new(pad, pad, check_w, bh);
    let preset_label = Rect::new(check.right() + px(GROUP_GAP, s), pad, w.preset, bh);
    let reset = Rect::new(
        px(CLIENT.0, s) - pad - w.buttons[RESET],
        pad,
        w.buttons[RESET],
        bh,
    );
    let save = Rect::new(
        reset.x - px(BUTTON_GAP, s) - w.buttons[SAVE],
        pad,
        w.buttons[SAVE],
        bh,
    );
    let combo_x = preset_label.right() + px(LABEL_GAP, s);
    // §7.3: combos and text boxes are 22 high.
    let combo = Rect::new(
        combo_x,
        pad,
        (save.x - px(GROUP_GAP, s) - combo_x).max(px(MIN_COMBO_W, s)),
        px(EDIT_H, s),
    );
    let (ly, lh) = span(LABEL_Y, LABEL_Y + TEXT_H, s);
    let (vy, vh) = span(VALUE_Y, VALUE_Y + TEXT_H, s);
    let column = |i: usize, w: i32| {
        let cx = slider_cx(i);
        span(cx - w / 2, cx + w / 2, s)
    };
    Layout {
        check,
        preset_label,
        combo,
        buttons: [save, reset],
        labels: std::array::from_fn(|i| {
            let (x, w) = column(i, if i == 0 { PREAMP_LABEL_W } else { COLUMN_W });
            Rect::new(x, ly, w, lh)
        }),
        sliders: std::array::from_fn(|i| {
            Rect::new(
                px(slider_cx(i) - SLIDER_W / 2, s),
                px(SLIDER_Y, s),
                px(SLIDER_W, s),
                px(SLIDER_H, s),
            )
        }),
        values: std::array::from_fn(|i| {
            let (x, w) = column(i, COLUMN_W);
            Rect::new(x, vy, w, vh)
        }),
        columns: std::array::from_fn(|i| {
            let (x, w) = column(i, COLUMN_W);
            Rect::new(x, ly, w, vy + vh - ly)
        }),
    }
}

/// The window's settings and preset list without the window.
#[derive(Clone, Debug, PartialEq)]
struct Model {
    enabled: bool,
    /// Preamp, then the bands (dB, ±12).
    values: [f32; SLIDERS],
    /// Built-in presets, then the user presets in natural name order.
    presets: Vec<Preset>,
    /// Number of built-in presets at the start of `presets`.
    builtin: usize,
    /// The preset the gains match; `None` = Custom.
    selected: Option<usize>,
}

impl Model {
    fn new(state: &EqState, user: &[Preset]) -> Model {
        let mut user = user.to_vec();
        user.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        let mut values = [0.0; SLIDERS];
        values[0] = clamp_db(state.preamp_db);
        for (v, &b) in values[1..].iter_mut().zip(state.bands_db.iter()) {
            *v = clamp_db(b);
        }
        let mut m = Model {
            enabled: state.enabled,
            values,
            presets: eq_presets::merged(&user),
            builtin: builtin_presets().len(),
            selected: None,
        };
        m.rematch(&state.preset);
        m
    }

    fn bands(&self) -> [f32; BAND_COUNT] {
        std::array::from_fn(|i| self.values[i + 1])
    }

    /// Selects the preset the gains match, `preferred` (a name) first.
    fn rematch(&mut self, preferred: &str) {
        self.selected =
            eq_presets::find_matching(&self.presets, self.values[0], &self.bands(), preferred);
    }

    /// Name of the matching preset; empty for Custom.
    fn preset_name(&self) -> &str {
        self.selected
            .and_then(|i| self.presets.get(i))
            .map_or("", |p| p.name.as_str())
    }

    /// What the combo shows: the preset's name (a built-in one translated,
    /// §18), or Custom.
    fn combo_text(&self) -> &str {
        match self.preset_name() {
            "" => t!("dialog.equalizer.custom"),
            name => preset_label(name, self.selected.is_some_and(|i| i < self.builtin)),
        }
    }

    fn state(&self) -> EqState {
        EqState {
            enabled: self.enabled,
            preamp_db: self.values[0],
            bands_db: self.bands(),
            preset: self.preset_name().to_string(),
        }
    }

    fn action(&self) -> Action {
        Action::EqChanged {
            enabled: self.enabled,
            preamp_db: self.values[0],
            bands_db: self.bands(),
            preset: self.preset_name().to_string(),
        }
    }

    /// Sets slider `i`; false when nothing changed.
    fn set_value(&mut self, i: usize, db: f32) -> bool {
        let db = clamp_db(db);
        match self.values.get_mut(i) {
            Some(v) if (*v - db).abs() > 1e-4 => *v = db,
            _ => return false,
        }
        let keep = self.preset_name().to_string();
        self.rematch(&keep);
        true
    }

    /// Loads preset `i`; false when nothing changed.
    fn select(&mut self, i: usize) -> bool {
        let Some(p) = self.presets.get(i) else {
            return false;
        };
        let mut values = [0.0; SLIDERS];
        values[0] = clamp_db(p.preamp_db);
        for (v, &b) in values[1..].iter_mut().zip(p.bands_db.iter()) {
            *v = clamp_db(b);
        }
        let changed = values != self.values || self.selected != Some(i);
        self.values = values;
        self.selected = Some(i);
        changed
    }

    /// Reset: every gain 0 dB (Flat); false when nothing changed.
    fn reset(&mut self) -> bool {
        let before = (self.values, self.selected);
        self.values = [0.0; SLIDERS];
        self.rematch(FLAT);
        (self.values, self.selected) != before
    }

    /// What the name box starts with: a user preset's own name (saving
    /// replaces it), else nothing.
    fn suggested_name(&self) -> String {
        match self.selected {
            Some(i) if i >= self.builtin => self.preset_name().to_string(),
            _ => String::new(),
        }
    }

    /// A user preset was saved: it joins the list (replacing one of the same
    /// name) and is selected when the gains match it.
    fn add_user(&mut self, p: Preset) {
        if eq_presets::is_reserved(&p.name) {
            return;
        }
        let name = p.name.clone();
        let mut user: Vec<Preset> = self.presets[self.builtin.min(self.presets.len())..]
            .iter()
            .filter(|q| !eq_presets::same_name(&q.name, &name))
            .cloned()
            .collect();
        user.push(p);
        user.sort_by(|a, b| natural_cmp(&a.name, &b.name));
        self.presets = eq_presets::merged(&user);
        self.rematch(&name);
    }

    /// The preset list for the combo: built-ins, a separator, user presets;
    /// the selected one checked.
    fn menu(&self) -> Menu {
        let mut items = Vec::with_capacity(self.presets.len() + 1);
        for (i, p) in self.presets.iter().enumerate() {
            let Ok(id) = u16::try_from(i) else {
                break;
            };
            if i == self.builtin {
                items.push(Item::sep());
            }
            // `&` marks mnemonics in menu labels.
            let label = preset_label(&p.name, i < self.builtin).replace('&', "&&");
            items.push(Item::cmd(&label, Cmd::EqPreset(id)).checked(self.selected == Some(i)));
        }
        Menu::new(items)
    }

    /// Menu item of the selected preset (the separator counts).
    fn menu_index(&self) -> Option<usize> {
        self.selected.map(|i| i + usize::from(i >= self.builtin))
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Enabled,
    /// The combo, or the name box while naming.
    Combo,
    Button(usize),
    Slider(usize),
}

/// What the mouse is over.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum Hot {
    #[default]
    None,
    Enabled,
    Combo,
    Slider(usize),
}

pub struct EqualizerDialog {
    pub d: DialogWin,
    m: Model,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    hot: Hot,
    /// Slider being dragged and where its thumb was grabbed (y from its top).
    drag: Option<(usize, i32)>,
    /// Wheel delta not yet worth a step: (slider, delta).
    wheel: (usize, i32),
    menu: Option<DialogMenu>,
    /// Save preset… name box: created on first use, then shown and hidden.
    name_edit: Option<Edit>,
    naming: bool,
    l: Layout,
}

impl EqualizerDialog {
    /// Opens the window for `state` with the user presets (from
    /// `config::eq_presets::load`).
    pub fn open(
        owner: WindowId,
        env: &Env,
        state: EqState,
        user_presets: Vec<Preset>,
    ) -> Option<EqualizerDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.equalizer.title"),
            CLIENT,
            CLIENT,
            false,
            env.t,
        )?;
        let mut dlg = EqualizerDialog {
            d,
            m: Model::new(&state, &user_presets),
            buttons: Buttons::new(&button_labels(), Some(SAVE)),
            focus: Focus::Enabled,
            cues: false,
            hot: Hot::None,
            drag: None,
            wheel: (0, 0),
            menu: None,
            name_edit: None,
            naming: false,
            l: Layout::default(),
        };
        dlg.layout(env);
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The preset list popup, while open.
    pub fn popup(&self) -> Option<WindowId> {
        self.menu.as_ref().map(|m| m.win())
    }

    /// Paints the preset list popup.
    pub fn paint_popup(&mut self, env: &Env) {
        if let Some(m) = self.menu.as_mut() {
            m.paint(env);
        }
    }

    /// Brings the window to the front (Equalizer… while it is open).
    pub fn activate(&self) {
        self.d.win.bring_to_front();
        match (&self.name_edit, self.naming) {
            (Some(e), true) => e.focus(),
            _ => self.d.win.focus(),
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        if let Some(e) = self.name_edit.as_mut() {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        if let Some(m) = &self.menu {
            m.win().invalidate();
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the native texts set at creation
    /// (window title, the name box's cue banner) and a new layout, since the
    /// top row follows its texts. An open preset list keeps its labels until it
    /// closes. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.equalizer.title"));
        if let Some(e) = &self.name_edit {
            e.set_cue(t!("dialog.equalizer.name_cue"));
        }
        self.layout(env);
    }

    /// The settings shown.
    pub fn state(&self) -> EqState {
        self.m.state()
    }

    /// The settings changed elsewhere (Preferences › DSP): show `state`. Sends
    /// nothing.
    pub fn set_state(&mut self, state: EqState) {
        let user = self.m.presets[self.m.builtin.min(self.m.presets.len())..].to_vec();
        self.m = Model::new(&state, &user);
        self.d.win.invalidate();
    }

    /// The application saved the preset of an [`Action::EqSavePreset`]: it
    /// joins the list (replacing one of the same name) and is selected when the
    /// gains still match it — then an [`Action::EqChanged`] carries the new
    /// preset name.
    pub fn preset_saved(&mut self, preset: Preset, out: &mut Vec<Action>) {
        let before = self.m.preset_name().to_string();
        self.m.add_user(preset);
        if self.m.preset_name() != before {
            out.push(self.m.action());
        }
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(s, Widths::measure(env.gfx, s));
        self.buttons.labels = button_labels().to_vec();
        self.buttons.rects = self.l.buttons.to_vec();
        if let Some(e) = &self.name_edit {
            e.set_rect(controls::edit_child_rect(self.l.combo, s));
        }
        self.d.win.invalidate();
    }

    /// Something changed: tell the application, repaint.
    fn changed(&mut self, out: &mut Vec<Action>) {
        out.push(self.m.action());
        self.d.win.invalidate();
    }

    fn set_slider(&mut self, i: usize, db: f32, out: &mut Vec<Action>) {
        if self.m.set_value(i, db) {
            self.changed(out);
        }
    }

    fn toggle(&mut self, out: &mut Vec<Action>) {
        self.m.enabled = !self.m.enabled;
        self.changed(out);
    }

    fn select_preset(&mut self, i: usize, out: &mut Vec<Action>) {
        if self.m.select(i) {
            self.changed(out);
        }
    }

    fn press(&mut self, env: &Env, b: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(b).copied().unwrap_or(false) {
            return;
        }
        if b == SAVE {
            if self.naming {
                self.end_naming(true, out);
            } else {
                self.begin_naming(env);
            }
        } else if b == RESET && self.m.reset() {
            self.changed(out);
        }
    }

    fn name_text(&self) -> String {
        self.name_edit
            .as_ref()
            .map(|e| e.text())
            .unwrap_or_default()
    }

    /// Save preset… is unavailable while the name box holds no valid name.
    fn update_enabled(&mut self) {
        let invalid = self.naming && valid_name(&self.name_text()).is_none();
        self.buttons.disabled = vec![invalid, false];
    }

    /// Save preset…: the name box replaces the combo.
    fn begin_naming(&mut self, env: &Env) {
        if self.naming {
            return;
        }
        self.close_menu();
        let s = self.d.scale;
        let r = controls::edit_child_rect(self.l.combo, s);
        if self.name_edit.is_none() {
            let font_px = (BASE_PX * s).round() as i32;
            match Edit::create(self.d.win, NAME_ID, r, false, font_px) {
                Ok(mut e) => {
                    style_edit(&mut e, self.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(MAX_NAME_CHARS);
                    e.set_cue(t!("dialog.equalizer.name_cue"));
                    self.name_edit = Some(e);
                }
                Err(e) => {
                    crate::log_error!("equalizer name box: {e}");
                    return;
                }
            }
        }
        self.naming = true;
        self.focus = Focus::Combo;
        self.hot = Hot::None;
        let text = self.m.suggested_name();
        if let Some(e) = &self.name_edit {
            e.set_rect(r);
            e.set_text(&text);
            e.select_all();
            e.show(true);
            e.focus();
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// Closes the name box; `commit` sends the preset when the name is valid.
    fn end_naming(&mut self, commit: bool, out: &mut Vec<Action>) {
        if !self.naming {
            return;
        }
        let text = self.name_text();
        self.naming = false;
        if let Some(e) = &self.name_edit {
            let had_focus = e.has_focus();
            e.show(false);
            if had_focus {
                self.d.win.focus();
            }
        }
        if let Some(name) = valid_name(&text).filter(|_| commit) {
            out.push(Action::EqSavePreset(Preset {
                name,
                preamp_db: self.m.values[0],
                bands_db: self.m.bands(),
            }));
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn open_menu(&mut self, env: &Env, keyboard: bool) {
        if self.naming || self.menu.is_some() {
            return;
        }
        self.menu = DialogMenu::open(
            self.d.win,
            self.m.menu(),
            self.l.combo,
            keyboard,
            env,
            self.d.scale,
        );
        if keyboard {
            // The list opens on the selected preset.
            let hot = self.m.menu_index();
            if let Some(level) = self
                .menu
                .as_mut()
                .and_then(|m| m.stack.levels.first_mut())
                .filter(|_| hot.is_some())
            {
                level.hot = hot;
            }
        }
        self.d.win.invalidate();
    }

    fn close_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            m.close();
        }
        self.d.win.invalidate();
    }

    fn set_focus(&mut self, f: Focus, out: &mut Vec<Action>) {
        if self.naming && f != Focus::Combo {
            self.end_naming(true, out);
        }
        self.focus = f;
        match (&self.name_edit, self.naming && f == Focus::Combo) {
            (Some(e), true) => e.focus(),
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    /// Tab order: Enabled, the combo (or name box), the enabled buttons, then
    /// Preamp and the bands.
    fn next_focus(&mut self, back: bool, out: &mut Vec<Action>) {
        self.cues = true;
        let mut order = vec![Focus::Enabled, Focus::Combo];
        for b in 0..self.buttons.labels.len() {
            if !self.buttons.disabled.get(b).copied().unwrap_or(false) {
                order.push(Focus::Button(b));
            }
        }
        order.extend((0..SLIDERS).map(Focus::Slider));
        let n = order.len();
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let next = order[if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        }];
        self.set_focus(next, out);
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some(m) = self.menu.as_mut() {
            if let Some(o) = m.on_event(env, &ev) {
                match o {
                    Outcome::Invoke(cmd) => {
                        self.close_menu();
                        if let Cmd::EqPreset(i) = cmd {
                            self.select_preset(usize::from(i), out);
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
                self.layout(env);
                None
            }
            Event::Command {
                id: NAME_ID, code, ..
            } => {
                match code {
                    EN_SETFOCUS => {
                        self.focus = Focus::Combo;
                        self.d.win.invalidate();
                    }
                    EN_CHANGE => {
                        self.update_enabled();
                        self.d.win.invalidate();
                    }
                    // Focus notifications arrive after the handler that moved
                    // the focus; leaving the box saves (as tab renaming does).
                    EN_KILLFOCUS => {
                        let refocused = self.name_edit.as_ref().is_some_and(|e| e.has_focus());
                        if self.naming && !refocused {
                            self.end_naming(true, out);
                        }
                    }
                    _ => {}
                }
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_RETURN => {
                    if valid_name(&self.name_text()).is_some() {
                        self.end_naming(true, out);
                    }
                    Some(0)
                }
                VK_ESCAPE => {
                    self.end_naming(false, out);
                    Some(0)
                }
                VK_TAB if !mods.ctrl => {
                    self.next_focus(mods.shift, out);
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => self.key(env, vk, mods, out).then_some(0),
            Event::Wheel { delta, x, y, .. } => {
                self.wheel(delta, x, y, out);
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some((i, grab)) = self.drag {
                    let db = db_at(self.l.sliders[i], y - grab, self.d.scale);
                    self.set_slider(i, db, out);
                    return Some(0);
                }
                let mut changed = self.buttons.hover_at(x, y);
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
                self.drag = None;
                if let Some(b) = self.buttons.release(x, y) {
                    self.press(env, b, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.drag = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus => {
                if let (Some(e), true) = (&self.name_edit, self.naming) {
                    e.focus();
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                // Closing the window drops an unfinished name.
                self.end_naming(false, out);
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    /// A key while the window (not the name box) has the focus; false when
    /// it is not used.
    fn key(&mut self, env: &Env, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        match vk {
            VK_TAB if !mods.ctrl && !mods.alt => {
                self.next_focus(mods.shift, out);
                return true;
            }
            VK_ESCAPE if !mods.any() => {
                out.push(Action::Close);
                return true;
            }
            _ => {}
        }
        match self.focus {
            Focus::Combo => {
                let open = (vk == VK_DOWN && mods.alt && !mods.ctrl)
                    || ((vk == VK_F4 || vk == VK_SPACE) && !mods.any());
                if open {
                    self.open_menu(env, true);
                    return true;
                }
                if !mods.any()
                    && matches!(vk, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_HOME | VK_END)
                {
                    self.cues = true;
                    if let Some(i) = combo_step(self.m.selected, self.m.presets.len(), vk) {
                        self.select_preset(i, out);
                    }
                    self.d.win.invalidate();
                    return true;
                }
            }
            Focus::Slider(i) if !mods.ctrl && !mods.alt => {
                if let Some(step) = key_step(vk) {
                    self.cues = true;
                    let v = stepped(self.m.values[i], step);
                    self.set_slider(i, v, out);
                    self.d.win.invalidate();
                    return true;
                }
            }
            _ => {}
        }
        match vk {
            VK_SPACE if !mods.any() => {
                match self.focus {
                    Focus::Enabled => self.toggle(out),
                    Focus::Button(b) => self.press(env, b, out),
                    _ => return false,
                }
                true
            }
            // Enter: the focused button, else the default one (Save preset…).
            VK_RETURN if !mods.alt => {
                let b = match self.focus {
                    Focus::Button(b) => b,
                    _ => SAVE,
                };
                self.press(env, b, out);
                true
            }
            _ => false,
        }
    }

    /// Wheel over a slider's column (or with a slider focused): 0.5 dB a
    /// notch, up raises the gain.
    fn wheel(&mut self, delta: i32, x: i32, y: i32, out: &mut Vec<Action>) {
        let focused = match self.focus {
            Focus::Slider(i) => Some(i),
            _ => None,
        };
        let Some(i) = self
            .l
            .columns
            .iter()
            .position(|c| c.contains(x, y))
            .or(focused)
        else {
            return;
        };
        if self.wheel.0 != i {
            self.wheel = (i, 0);
        }
        self.wheel.1 += delta;
        let notches = self.wheel.1 / 120;
        if notches == 0 {
            return;
        }
        self.wheel.1 -= notches * 120;
        let step = if notches > 0 { Step::Up } else { Step::Down };
        let mut v = self.m.values[i];
        for _ in 0..notches.unsigned_abs().min(2 * SLIDER_STEPS) {
            v = stepped(v, step);
        }
        self.set_slider(i, v, out);
    }

    fn hot_at(&self, x: i32, y: i32) -> Hot {
        if self.l.check.contains(x, y) {
            Hot::Enabled
        } else if !self.naming && self.l.combo.contains(x, y) {
            Hot::Combo
        } else if let Some(i) = self.l.sliders.iter().position(|r| r.contains(x, y)) {
            Hot::Slider(i)
        } else {
            Hot::None
        }
    }

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool, out: &mut Vec<Action>) {
        // A click outside the name box ends naming first (saving the gains as
        // they were); a click on Save preset… does only that.
        if self.naming && !self.l.combo.contains(x, y) {
            let on_save = self.buttons.at(x, y) == Some(SAVE);
            self.end_naming(true, out);
            if on_save {
                self.focus = Focus::Button(SAVE);
                self.d.win.invalidate();
                return;
            }
        }
        if let Some(b) = self.buttons.at(x, y) {
            self.buttons.pressed = Some(b);
            self.buttons.hover = Some(b);
            self.d.win.set_capture();
            self.set_focus(Focus::Button(b), out);
            return;
        }
        if self.l.check.contains(x, y) {
            self.set_focus(Focus::Enabled, out);
            self.toggle(out);
            return;
        }
        if self.l.combo.contains(x, y) {
            self.set_focus(Focus::Combo, out);
            self.open_menu(env, false);
            return;
        }
        let Some(i) = self.l.sliders.iter().position(|r| r.contains(x, y)) else {
            return;
        };
        self.set_focus(Focus::Slider(i), out);
        if double {
            self.set_slider(i, 0.0, out);
            return;
        }
        let hit = self.l.sliders[i];
        let thumb = thumb_rect(hit, self.m.values[i], self.d.scale);
        // The thumb is grabbed where it was hit; a click on the track brings
        // the thumb's centre to the pointer.
        let grab = if thumb.contains(x, y) {
            y - thumb.y
        } else {
            thumb.h / 2
        };
        self.drag = Some((i, grab));
        self.d.win.set_capture();
        let db = db_at(hit, y - grab, self.d.scale);
        self.set_slider(i, db, out);
        self.d.win.invalidate();
    }

    fn paint(&mut self, env: &Env) {
        let win_focus = self.d.win.has_focus();
        let cues = self.cues && win_focus;
        let edit_focus = self.naming && self.name_edit.as_ref().is_some_and(|e| e.has_focus());
        let p = Paint {
            l: self.l,
            enabled: self.m.enabled,
            values: self.m.values,
            combo_text: self.m.combo_text(),
            hot: self.hot,
            drag: self.drag.map(|d| d.0),
            check_focus: cues && self.focus == Focus::Enabled,
            combo_focus: win_focus && !self.naming && self.focus == Focus::Combo,
            combo_open: self.menu.is_some(),
            naming: self.naming.then_some(Naming {
                focused: edit_focus,
                text: None,
            }),
            buttons: &self.buttons,
            button_focus: match self.focus {
                Focus::Button(b) if cues => Some(b),
                _ => None,
            },
            slider_focus: match self.focus {
                Focus::Slider(i) if cues => Some(i),
                _ => None,
            },
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        let EqualizerDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// The name box as drawn.
#[derive(Copy, Clone, Debug)]
struct Naming<'a> {
    focused: bool,
    /// Snapshot mode has no native EDIT: the text drawn in its place.
    text: Option<&'a str>,
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: Layout,
    enabled: bool,
    values: [f32; SLIDERS],
    combo_text: &'a str,
    hot: Hot,
    drag: Option<usize>,
    check_focus: bool,
    combo_focus: bool,
    combo_open: bool,
    naming: Option<Naming<'a>>,
    buttons: &'a Buttons,
    button_focus: Option<usize>,
    slider_focus: Option<usize>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = &p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    controls::draw_checkbox(
        &cx,
        l.check,
        t!("dialog.equalizer.enabled"),
        CheckLook {
            checked: p.enabled,
            hover: p.hot == Hot::Enabled,
            focused: p.check_focus,
            disabled: false,
        },
    );
    cx.text(t!("dialog.equalizer.preset"), l.preset_label, t.text);
    match p.naming {
        Some(n) => {
            controls::draw_edit_frame(&cx, l.combo, n.focused);
            if let Some(text) = n.text {
                let er = controls::edit_child_rect(l.combo, s);
                cx.text(text, er.inset(0, 0, 0, px(3, s)), t.text);
            }
        }
        None => controls::draw_combo(
            &cx,
            l.combo,
            p.combo_text,
            ComboLook {
                hover: p.hot == Hot::Combo,
                open: p.combo_open,
                focused: p.combo_focus,
                disabled: false,
            },
        ),
    }
    p.buttons.draw(&cx, p.button_focus);
    let label_style = cx.style(t.text).align(Align::Center);
    let value_style = cx.style(t.text).align(Align::Center).tnum(true);
    for i in 0..SLIDERS {
        c.text(slider_label(i), l.labels[i], &label_style);
        let st = if p.drag == Some(i) {
            ThumbState::Drag
        } else if p.drag.is_none() && p.hot == Hot::Slider(i) {
            ThumbState::Hover
        } else {
            ThumbState::Normal
        };
        draw_vslider(&cx, l.sliders[i], p.values[i], st);
        if p.slider_focus == Some(i) {
            draw_focus(&cx, l.sliders[i].inset_all(-px(FOCUS_OUT, s)));
        }
        c.text(&format_db(p.values[i]), l.values[i], &value_style);
    }
}

/// Track `slider.track`, fill `accent`; thumb `accent`, hover `accent.hover`,
/// dragged `accent.pressed` (§7.6 "Slider başparmağı").
fn draw_vslider(cx: &Ctx, hit: Rect, db: f32, st: ThumbState) {
    let t = cx.t;
    let parts = vparts(hit, db, cx.s);
    cx.c.fill(parts.track, t.slider_track);
    cx.c.fill(parts.fill, t.accent);
    let thumb = match st {
        ThumbState::Normal => t.accent,
        ThumbState::Hover => t.accent_hover,
        ThumbState::Drag => t.accent_pressed,
        ThumbState::Disabled => t.slider_disabled,
    };
    cx.c.fill(parts.thumb, thumb);
}

/// Keyboard focus rectangle (§7.1 `focus`: light 1 px dotted, dark 1 px solid
/// `accent`).
fn draw_focus(cx: &Ctx, r: Rect) {
    if cx.t.focus_dotted {
        cx.c.dotted_frame(r, cx.t.focus);
    } else {
        cx.c.frame(r, cx.t.accent, 1);
    }
}

/// Snapshot mode (`--dialog equalizer[:save]`, §20.2): `state` with the
/// `user` presets; `focus` puts the keyboard focus (with cues) on that slider;
/// `naming` shows the Save preset… name box (focused) holding that text.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    state: &EqState,
    user: &[Preset],
    focus: Option<usize>,
    naming: Option<&str>,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let m = Model::new(state, user);
    let l = compute_layout(scale, Widths::measure(gfx, scale));
    let mut buttons = Buttons::new(&button_labels(), Some(SAVE));
    buttons.rects = l.buttons.to_vec();
    buttons.disabled = vec![naming.is_some_and(|n| valid_name(n).is_none()), false];
    let p = Paint {
        l,
        enabled: m.enabled,
        values: m.values,
        combo_text: m.combo_text(),
        hot: Hot::None,
        drag: None,
        check_focus: false,
        combo_focus: false,
        combo_open: false,
        naming: naming.map(|text| Naming {
            focused: true,
            text: Some(text),
        }),
        buttons: &buttons,
        button_focus: None,
        slider_focus: focus.filter(|&i| i < SLIDERS && naming.is_none()),
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::eq_presets::CUSTOM;

    fn preset(name: &str, preamp_db: f32, bands_db: [f32; BAND_COUNT]) -> Preset {
        Preset {
            name: name.to_string(),
            preamp_db,
            bands_db,
        }
    }

    fn builtin(name: &str) -> Preset {
        builtin_presets()
            .into_iter()
            .find(|p| p.name == name)
            .expect("built-in preset")
    }

    fn state_of(p: &Preset, name: &str) -> EqState {
        EqState {
            enabled: true,
            preamp_db: p.preamp_db,
            bands_db: p.bands_db,
            preset: name.to_string(),
        }
    }

    /// Every value on the 0.5 dB grid.
    fn grid() -> impl DoubleEndedIterator<Item = f32> {
        (-24..=24).map(|k| k as f32 * STEP_DB)
    }

    #[test]
    fn slider_values_map_to_positions_and_back() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let hit = Rect::new(px(97, s), px(SLIDER_Y, s), px(SLIDER_W, s), px(SLIDER_H, s));
            let th = px(THUMB_H, s);
            // +12 at the top, −12 at the bottom, 0 dB in the middle.
            assert_eq!(thumb_rect(hit, MAX_GAIN_DB, s).y, hit.y, "{s}");
            assert_eq!(
                thumb_rect(hit, -MAX_GAIN_DB, s).bottom(),
                hit.bottom(),
                "{s}"
            );
            let mid = thumb_rect(hit, 0.0, s);
            assert!((mid.y + th / 2 - (hit.y + hit.h / 2)).abs() <= 1, "{s}");
            let mut last = hit.y - 1;
            for v in grid().rev() {
                let thumb = thumb_rect(hit, v, s);
                assert!(
                    thumb.y > last,
                    "{s} {v}: thumb moves down as the gain falls"
                );
                last = thumb.y;
                // A thumb grabbed and let go where it is keeps its value.
                assert_eq!(db_at(hit, thumb.y, s), v, "{s} {v}");
                assert!(thumb.x >= hit.x && thumb.right() <= hit.right());
            }
            // Beyond the ends the value stays at the ends.
            assert_eq!(db_at(hit, hit.y - 50, s), MAX_GAIN_DB);
            assert_eq!(db_at(hit, hit.bottom() + 50, s), -MAX_GAIN_DB);
            // A click on the track brings the thumb's centre to the pointer.
            let click = |y: i32| db_at(hit, y - th / 2, s);
            assert_eq!(click(hit.y), MAX_GAIN_DB, "{s}");
            assert_eq!(click(hit.y + hit.h / 2), 0.0, "{s}");
            assert_eq!(click(hit.bottom() - 1), -MAX_GAIN_DB, "{s}");
        }
    }

    #[test]
    fn vertical_slider_parts_at_96_dpi() {
        let hit = Rect::new(139, 73, 24, 140);
        let p = vparts(hit, 0.0, 1.0);
        assert_eq!(p.track, Rect::new(149, 73, 4, 140));
        assert_eq!(p.thumb, Rect::new(142, 139, 18, 8));
        assert_eq!(p.fill.h, 0, "no fill at 0 dB");
        // +3.5 dB: thumb at 73 + round(132 × 8.5 / 24) = 120; fill up from 143.
        let p = vparts(hit, 3.5, 1.0);
        assert_eq!(p.thumb, Rect::new(142, 120, 18, 8));
        assert_eq!(p.fill, Rect::new(149, 124, 4, 19));
        // −3 dB: the fill runs down from the 0 dB point to the thumb centre.
        let p = vparts(hit, -3.0, 1.0);
        assert_eq!(p.thumb, Rect::new(142, 156, 18, 8));
        assert_eq!(p.fill, Rect::new(149, 143, 4, 17));
        let p = vparts(hit, MAX_GAIN_DB, 1.0);
        assert_eq!(p.fill, Rect::new(149, 77, 4, 66));
    }

    #[test]
    fn keyboard_steps() {
        assert_eq!(key_step(VK_UP), Some(Step::Up));
        assert_eq!(key_step(VK_RIGHT), Some(Step::Up));
        assert_eq!(key_step(VK_DOWN), Some(Step::Down));
        assert_eq!(key_step(VK_LEFT), Some(Step::Down));
        assert_eq!(key_step(VK_PRIOR), Some(Step::PageUp));
        assert_eq!(key_step(VK_NEXT), Some(Step::PageDown));
        assert_eq!(key_step(VK_HOME), Some(Step::Top));
        assert_eq!(key_step(VK_END), Some(Step::Bottom));
        assert_eq!(key_step(VK_SPACE), None);
        for v in grid() {
            assert_eq!(stepped(v, Step::Up), (v + 0.5).min(12.0), "{v}");
            assert_eq!(stepped(v, Step::Down), (v - 0.5).max(-12.0), "{v}");
            assert_eq!(stepped(v, Step::PageUp), (v + 3.0).min(12.0), "{v}");
            assert_eq!(stepped(v, Step::PageDown), (v - 3.0).max(-12.0), "{v}");
            assert_eq!(stepped(v, Step::Top), 12.0);
            assert_eq!(stepped(v, Step::Bottom), -12.0);
        }
        // Values between steps (hand-written files) move to a neighbour.
        assert_eq!(stepped(0.25, Step::Up), 0.5);
        assert_eq!(stepped(0.25, Step::Down), 0.0);
        assert_eq!(stepped(-0.3, Step::Up), 0.0);
        assert_eq!(stepped(-0.3, Step::Down), -0.5);
        assert_eq!(stepped(0.1, Step::PageUp), 3.0);
        assert_eq!(stepped(11.9, Step::Up), 12.0);
        // Floating point noise does not swallow a step.
        assert_eq!(stepped(0.999_999, Step::Up), 1.5);
        assert_eq!(stepped(1.000_001, Step::Down), 0.5);
        assert!(stepped(-0.5, Step::Up).is_sign_positive());
    }

    #[test]
    fn value_labels() {
        assert_eq!(format_db(3.5), "+3.5");
        assert_eq!(format_db(12.0), "+12.0");
        assert_eq!(format_db(-12.0), "-12.0");
        assert_eq!(format_db(-1.5), "-1.5");
        assert_eq!(format_db(0.0), "0.0");
        assert_eq!(format_db(-0.0), "0.0");
        assert_eq!(format_db(0.04), "0.0");
        assert_eq!(format_db(0.25), "+0.3");
        assert_eq!(format_db(f32::NAN), "0.0");
        assert_eq!(format_db(40.0), "+12.0");
    }

    #[test]
    fn preset_names() {
        assert_eq!(
            valid_name("  Late   night "),
            Some("Late night".to_string())
        );
        assert_eq!(valid_name(""), None);
        assert_eq!(valid_name(" \t "), None);
        assert_eq!(valid_name("flat"), None);
        assert_eq!(valid_name("VOCAL"), None);
        assert_eq!(valid_name("Custom"), None);
        assert_eq!(valid_name("Flat 2"), Some("Flat 2".to_string()));
        // The names the combo shows in another language are reserved too (§18).
        for key in SHOWN_RESERVED {
            let shown = i18n::text_in(i18n::Lang::Tr, key);
            assert_eq!(valid_name(shown), None, "{shown}");
        }
    }

    #[test]
    fn only_builtin_presets_are_translated() {
        // Tests run in English: the labels are the stored names.
        assert_eq!(preset_label("Bass boost", true), "Bass boost");
        assert_eq!(preset_label("Flat", false), "Flat");
        assert_eq!(preset_label("Late night", true), "Late night");
        for p in builtin_presets() {
            assert_eq!(preset_label(&p.name, true), p.name);
        }
    }

    #[test]
    fn presets_match_the_sliders() {
        let bass = builtin("Bass boost");
        let mut m = Model::new(&state_of(&bass, "Bass boost"), &[]);
        assert_eq!(m.combo_text(), "Bass boost");
        assert_eq!(m.state().preset, "Bass boost");
        // Moving a slider away from the preset: Custom (empty preset name).
        assert!(m.set_value(3, 0.0));
        assert_eq!(m.combo_text(), CUSTOM);
        assert_eq!(m.state().preset, "");
        assert!(!m.set_value(3, 0.0), "same value: no change");
        // Back to the preset's value: the preset again.
        assert!(m.set_value(3, bass.bands_db[2]));
        assert_eq!(m.combo_text(), "Bass boost");
        // The preamp is part of a preset.
        assert!(m.set_value(0, 0.0));
        assert_eq!(m.combo_text(), CUSTOM);
        // A stored name that does not match the gains is not shown.
        let m = Model::new(&state_of(&bass, "Vocal"), &[]);
        assert_eq!(m.combo_text(), "Bass boost");
        let mut odd = bass.clone();
        odd.bands_db[9] = 5.0;
        let m = Model::new(&state_of(&odd, "Bass boost"), &[]);
        assert_eq!((m.combo_text(), m.selected), (CUSTOM, None));
    }

    #[test]
    fn user_presets_in_the_model() {
        let zero = preset("Zero", 0.0, [0.0; BAND_COUNT]);
        let mut loud = [0.0; BAND_COUNT];
        loud[0] = 6.0;
        let user = vec![
            preset("loud 10", 0.0, loud),
            preset("Loud 9", -1.0, loud),
            zero.clone(),
            preset("FLAT", 1.0, loud),
        ];
        let flat = EqState::default();
        let m = Model::new(&flat, &user);
        let names: Vec<&str> = m.presets.iter().map(|p| p.name.as_str()).collect();
        // Built-ins first; user presets in natural order; "FLAT" cannot shadow Flat.
        assert_eq!(
            names,
            [
                "Flat",
                "Bass boost",
                "Treble boost",
                "Vocal",
                "Loud 9",
                "loud 10",
                "Zero"
            ]
        );
        assert_eq!(m.builtin, 4);
        assert_eq!(m.combo_text(), "Flat");
        // Two presets with flat gains: the stored name decides.
        let m = Model::new(&state_of(&zero, "zero"), &user);
        assert_eq!(m.combo_text(), "Zero");
        // The list: built-ins, separator, user presets; the selected one checked.
        let menu = m.menu();
        assert_eq!(menu.items.len(), 8);
        assert!(menu.items[4].is_separator());
        assert_eq!(menu.items[7].label, "Zero");
        assert_eq!(menu.items[7].check, crate::ui::menu::Check::Checked);
        assert_eq!(menu.items[0].check, crate::ui::menu::Check::None);
        assert_eq!(m.menu_index(), Some(7));
        assert_eq!(
            menu.items[5].action,
            crate::ui::menu::Action::Cmd(Cmd::EqPreset(4))
        );
        // Choosing a preset loads its gains.
        let mut m = Model::new(&flat, &user);
        assert!(m.select(5));
        assert_eq!(m.combo_text(), "loud 10");
        assert_eq!(m.values[1], 6.0);
        assert!(!m.select(5), "already selected");
        assert!(!m.select(99));
        // Reset: Flat.
        assert!(m.reset());
        assert_eq!((m.combo_text(), m.values), ("Flat", [0.0; SLIDERS]));
        assert!(!m.reset());
        // An ampersand is not a mnemonic.
        let m = Model::new(&flat, &[preset("R&B", 0.0, loud)]);
        assert_eq!(m.menu().items[5].label, "R&&B");
    }

    #[test]
    fn saved_presets_join_the_list() {
        let mut m = Model::new(
            &EqState::default(),
            &[preset("Mine", 0.0, [1.0; BAND_COUNT])],
        );
        assert_eq!(m.suggested_name(), "", "built-in selected: empty name box");
        m.set_value(1, 4.0);
        assert_eq!(m.combo_text(), CUSTOM);
        let mut bands = [0.0; BAND_COUNT];
        bands[0] = 4.0;
        // Saved under a new name: added in order and selected.
        m.add_user(preset("Bright", 0.0, bands));
        let names: Vec<&str> = m.presets[m.builtin..]
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["Bright", "Mine"]);
        assert_eq!(m.combo_text(), "Bright");
        assert_eq!(m.suggested_name(), "Bright");
        // Saved again under the same name (other case): replaced, not doubled.
        m.set_value(2, -2.0);
        bands[1] = -2.0;
        m.add_user(preset("BRIGHT", 0.0, bands));
        let names: Vec<&str> = m.presets[m.builtin..]
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(names, ["BRIGHT", "Mine"]);
        assert_eq!(m.combo_text(), "BRIGHT");
        // A saved preset whose gains no longer match is listed, not selected.
        m.set_value(3, 1.0);
        m.add_user(preset("Old", 0.0, [0.0; BAND_COUNT]));
        assert_eq!(m.combo_text(), CUSTOM);
        assert_eq!(m.presets.len(), m.builtin + 3);
        // Reserved names never join.
        m.add_user(preset("vocal", 0.0, [0.0; BAND_COUNT]));
        assert_eq!(m.presets.len(), m.builtin + 3);
    }

    #[test]
    fn combo_keys_change_the_preset() {
        assert_eq!(combo_step(Some(2), 6, VK_UP), Some(1));
        assert_eq!(combo_step(Some(2), 6, VK_LEFT), Some(1));
        assert_eq!(combo_step(Some(2), 6, VK_DOWN), Some(3));
        assert_eq!(combo_step(Some(2), 6, VK_RIGHT), Some(3));
        assert_eq!(combo_step(Some(0), 6, VK_UP), None);
        assert_eq!(combo_step(Some(5), 6, VK_DOWN), None);
        assert_eq!(combo_step(Some(3), 6, VK_HOME), Some(0));
        assert_eq!(combo_step(Some(3), 6, VK_END), Some(5));
        assert_eq!(combo_step(Some(5), 6, VK_END), None);
        assert_eq!(combo_step(None, 6, VK_DOWN), Some(0));
        assert_eq!(combo_step(None, 6, VK_UP), Some(0));
        assert_eq!(combo_step(None, 6, VK_END), Some(5));
        assert_eq!(combo_step(Some(1), 6, VK_SPACE), None);
        assert_eq!(combo_step(None, 0, VK_DOWN), None);
    }

    #[test]
    fn state_comes_from_the_settings() {
        let mut d = DspSettings::default();
        assert_eq!(EqState::from(&d), EqState::default());
        d.eq_enabled = true;
        d.eq_preset = "Vocal".into();
        d.eq_bands_db[4] = 2.0;
        d.eq_preamp_db = -2.0;
        let s = EqState::from(&d);
        assert!(s.enabled);
        assert_eq!(
            (s.preset.as_str(), s.preamp_db, s.bands_db[4]),
            ("Vocal", -2.0, 2.0)
        );
        // Out-of-range values are clamped when shown.
        let m = Model::new(
            &EqState {
                preamp_db: 40.0,
                ..s
            },
            &[],
        );
        assert_eq!(m.values[0], 12.0);
        match m.action() {
            Action::EqChanged {
                enabled,
                preamp_db,
                bands_db,
                preset,
            } => {
                assert!(enabled);
                assert_eq!((preamp_db, bands_db[4], preset.as_str()), (12.0, 2.0, ""));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    const W96: Widths = Widths {
        enabled: 41,
        preset: 38,
        buttons: [90, 75],
    };

    fn inside(r: Rect, w: i32, h: i32) -> bool {
        r.x >= 0 && r.y >= 0 && r.w > 0 && r.h > 0 && r.right() <= w && r.bottom() <= h
    }

    #[test]
    fn layout_at_96_dpi() {
        let l = compute_layout(1.0, W96);
        assert_eq!(l.check, Rect::new(12, 12, 62, 23));
        assert_eq!(l.preset_label, Rect::new(86, 12, 38, 23));
        assert_eq!(l.combo, Rect::new(130, 12, 195, 22));
        assert_eq!(
            l.buttons,
            [Rect::new(337, 12, 90, 23), Rect::new(433, 12, 75, 23)]
        );
        assert_eq!(l.sliders[0], Rect::new(20, 73, 24, 140));
        assert_eq!(l.sliders[1], Rect::new(97, 73, 24, 140));
        assert_eq!(l.sliders[10], Rect::new(475, 73, 24, 140));
        assert_eq!(l.labels[0], Rect::new(0, 53, 64, 16));
        assert_eq!(l.labels[1], Rect::new(88, 53, 42, 16));
        assert_eq!(l.values[10], Rect::new(466, 217, 42, 16));
        assert_eq!(l.columns[10], Rect::new(466, 53, 42, 180));
        // The last column ends at the right padding, like Reset.
        assert_eq!(l.columns[10].right(), 508);
        assert_eq!(l.buttons[1].right(), 508);
    }

    #[test]
    fn layout_fits_at_every_scale() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
            let widths = Widths {
                enabled: (W96.enabled as f32 * s).ceil() as i32,
                preset: (W96.preset as f32 * s).ceil() as i32,
                buttons: W96.buttons.map(|b| px(b, s)),
            };
            let l = compute_layout(s, widths);
            let top = [l.check, l.preset_label, l.combo, l.buttons[0], l.buttons[1]];
            for r in top
                .iter()
                .chain(&l.labels)
                .chain(&l.sliders)
                .chain(&l.values)
            {
                assert!(inside(*r, w, h), "{s} {r:?}");
            }
            // The top row runs left to right without overlaps.
            for pair in top.windows(2) {
                assert!(pair[0].right() < pair[1].x, "{s} {pair:?}");
            }
            assert_eq!(l.buttons[1].right(), w - px(PAD, s), "{s}");
            let top_bottom = top.iter().map(|r| r.bottom()).max().unwrap_or(0);
            for i in 0..SLIDERS {
                let (lab, sl, val) = (l.labels[i], l.sliders[i], l.values[i]);
                assert_eq!((sl.w, sl.h), (px(SLIDER_W, s), px(SLIDER_H, s)), "{s}");
                assert!(top_bottom < lab.y, "{s} {i}");
                assert!(lab.bottom() < sl.y && sl.bottom() < val.y, "{s} {i}");
                assert!(l.columns[i].contains(sl.x + sl.w / 2, sl.y));
                // Label and value are centred on the slider (±1 px).
                let c = sl.x + sl.w / 2;
                assert!((lab.x + lab.w / 2 - c).abs() <= 1, "{s} {i}");
                assert!((val.x + val.w / 2 - c).abs() <= 1, "{s} {i}");
                // The focus frame (2 px outside) stays clear of the neighbours.
                let frame = sl.inset_all(-px(FOCUS_OUT, s));
                if i + 1 < SLIDERS {
                    assert!(frame.right() < l.sliders[i + 1].x, "{s} {i}");
                    assert!(l.columns[i].right() <= l.columns[i + 1].x, "{s} {i}");
                }
                assert!(inside(frame, w, h), "{s} {i}");
            }
        }
    }
}
