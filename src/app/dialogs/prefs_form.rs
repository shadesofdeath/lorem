//! Declarative rows for the Preferences settings pages (§7.7, §17.2): group
//! titles, checkboxes, combos (their list is a [`super::DialogMenu`]),
//! horizontal sliders, text boxes (native EDIT), push buttons, read-only lines
//! and a preview line. A page is a list of [`Row`]s whose getters and setters
//! work on [`PrefsValues`]; [`FormPage`] lays the rows out, draws them and turns
//! keys and clicks into changes of the window's working copy ([`Working`]).
//!
//! Layout (§7.7, 96-DPI units scaled by the window DPI): rows 6 px apart, 18 px
//! before a group title, a label column as wide as the page's longest label
//! plus 12, controls after it, notes (`text.secondary`) after the control.
//! Checkboxes, titles and lines start at the left edge. Every page fits the
//! content area of the smallest window (640×480), so pages do not scroll.
//!
//! Keyboard: Tab order follows the rows (disabled rows are skipped); Space
//! toggles a checkbox, presses a button or opens a combo's list; on a closed
//! combo the arrows, Home / End and Page Up / Down pick the neighbouring entry,
//! a letter the next entry starting with it, F4 / Alt+Down / Alt+Up open the
//! list; on a slider Left / Down and Right / Up move one step, Page Down / Up
//! one page, Home / End to the ends. The wheel moves the slider under the mouse
//! (else the focused one) one step a notch.
//!
//! Texts (§18): the rows hold locale keys (labels, titles, lines, button
//! labels, cue banners, fixed combo entries); the texts built from the values
//! get the language as an argument. A page reads every text in its language
//! ([`FormPage::relabel`], the interface language when it is made) when it lays
//! out and paints, so a language change is a relabel and a new layout — and the
//! layout of either language can be computed without switching the process
//! language (the tests do).

use std::collections::BTreeSet;

use super::{style_edit, Env, PrefsCmd, PrefsValues};
use crate::app::commands::Cmd;
use crate::config::Settings;
use crate::geom::{px, Rect};
use crate::i18n::{self, Lang};
use crate::sys::edit::Edit;
use crate::sys::mmdevice::DeviceInfo;
use crate::sys::window::{Mods, WindowId};
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::formats::{self, FormatKind, Sample};
use crate::ui::layout::slider_frac_at;
use crate::ui::menu::{Item, Menu};
use crate::ui::widgets::controls::{
    self, ButtonLook, CheckLook, ComboLook, SliderLook, ThumbState, BUTTON_H, BUTTON_MIN_W,
    BUTTON_PAD, CHECK_BOX, CHECK_ROW, EDIT_H,
};

/// Height of a title, a line of text and a read-only value.
const LINE_H: i32 = 20;
/// Height of a combo, slider and preview line.
const CONTROL_H: i32 = 22;
/// Space between rows.
const GAP: i32 = 6;
/// Space before a group title.
const GROUP_GAP: i32 = 18;
/// Between the longest label and the controls.
const LABEL_GAP: i32 = 12;
/// Combo width; wide combos (device names) use [`WIDE_W`].
pub const COMBO_W: i32 = 200;
pub const WIDE_W: i32 = 320;
/// Slider track width and the gap before its value.
const SLIDER_W: i32 = 200;
const VALUE_GAP: i32 = 10;
/// Widest text box and preview line.
const TEXT_W: i32 = 360;
/// Between a control and its note.
const NOTE_GAP: i32 = 12;
/// Between push buttons, and between a text box and its button / unit.
const BUTTON_GAP: i32 = 6;
/// The checkbox square and the gap to its label: rows indented by this line
/// up with a checkbox label.
pub const CHECK_INDENT: i32 = CHECK_BOX + 6;

const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const EN_KILLFOCUS: u16 = 0x0200;

const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_F4: u32 = 0x73;

/// What the pages show that only the application knows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppInfo {
    /// Output › Device: the active render endpoints.
    pub devices: Vec<DeviceInfo>,
    /// Output › Device: the installed ASIO drivers (Faz 34), by name.
    pub asio: Vec<String>,
    /// Output › ASIO: the loaded driver's buffer, latency and format.
    pub asio_status: Option<crate::audio::asio::Status>,
    /// Output › the bit-perfect status line (`Bit-perfect: no (shared mode)`).
    pub bit_perfect: String,
    /// General › File types: whether Lorem's associations are registered.
    pub file_types: Option<bool>,
    /// Display › Formatting: the track the previews format (Faz 36).
    pub sample: Sample,
}

/// The values a window starts from before the application sends its own.
pub fn default_values() -> PrefsValues {
    PrefsValues {
        settings: Settings::default(),
        log_level: crate::util::log::Level::Info,
        keep_stop_after_current: false,
        quick_sel: Default::default(),
    }
}

pub type Getter<T> = fn(&PrefsValues) -> T;
pub type Setter<T> = fn(&mut PrefsValues, T);
/// Text in a language, built from the values and what the application
/// reported.
pub type TextFn = fn(Lang, &PrefsValues, &AppInfo) -> String;

/// The text of locale key `key` in `lang` ("" stays "").
pub fn text(lang: Lang, key: &'static str) -> &'static str {
    if key.is_empty() {
        ""
    } else {
        i18n::text_in(lang, key)
    }
}

/// The entries of a combo.
#[derive(Clone, Copy)]
pub enum Choices {
    /// Locale keys.
    Fixed(&'static [&'static str]),
    /// Built from the values and the application's data (devices), in a
    /// language.
    Dynamic(fn(Lang, &PrefsValues, &AppInfo) -> Vec<String>),
}

impl Choices {
    pub fn labels(&self, lang: Lang, v: &PrefsValues, info: &AppInfo) -> Vec<String> {
        match self {
            Choices::Fixed(keys) => keys.iter().map(|k| text(lang, k).to_string()).collect(),
            Choices::Dynamic(f) => f(lang, v, info),
        }
    }
}

pub struct Combo {
    pub choices: Choices,
    /// The entry shown.
    pub get: fn(&PrefsValues, &AppInfo) -> usize,
    /// Entry `i` was picked.
    pub set: fn(&mut PrefsValues, &AppInfo, usize),
    /// Width (96 DPI).
    pub width: i32,
}

/// A horizontal slider over whole units (tenths of a dB, milliseconds…):
/// `min..=max` on a grid of `step` (`min` is on it).
pub struct Slider {
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub page: i32,
    pub get: Getter<i32>,
    pub set: Setter<i32>,
    /// The value label in a language (`+1.5 dB`, `Off`).
    pub text: fn(Lang, i32) -> String,
}

impl Slider {
    fn clamp(&self, x: i32) -> i32 {
        x.clamp(self.min, self.max)
    }

    /// The nearest grid value.
    pub fn snap(&self, x: i32) -> i32 {
        let st = self.step.max(1);
        let k = ((x - self.min) as f32 / st as f32).round() as i32;
        self.clamp(self.min + k * st)
    }

    /// The next grid value above `x` (a value between grid values moves to
    /// its upper neighbour).
    pub fn up(&self, x: i32) -> i32 {
        let st = self.step.max(1);
        self.clamp(self.min + ((x - self.min).div_euclid(st) + 1) * st)
    }

    /// The next grid value below `x`.
    pub fn down(&self, x: i32) -> i32 {
        let st = self.step.max(1);
        let k = (x - self.min + st - 1).div_euclid(st);
        self.clamp(self.min + (k - 1) * st)
    }

    /// The value after key `vk` (`None`: not a slider key).
    pub fn key(&self, x: i32, vk: u32) -> Option<i32> {
        Some(match vk {
            VK_LEFT | VK_DOWN => self.down(x),
            VK_RIGHT | VK_UP => self.up(x),
            VK_NEXT => self.snap(x - self.page),
            VK_PRIOR => self.snap(x + self.page),
            VK_HOME => self.min,
            VK_END => self.max,
            _ => return None,
        })
    }

    fn frac(&self, x: i32) -> f32 {
        if self.max > self.min {
            (self.clamp(x) - self.min) as f32 / (self.max - self.min) as f32
        } else {
            0.0
        }
    }

    /// The grid value at fraction `f` of the track.
    fn at_frac(&self, f: f32) -> i32 {
        self.snap(self.min + ((self.max - self.min) as f32 * f.clamp(0.0, 1.0)).round() as i32)
    }
}

/// A one-line text box (native EDIT).
pub struct TextBox {
    /// Control id (`Event::Command` notifications).
    pub id: u16,
    /// Grey text while empty (locale key, "" for none).
    pub cue: &'static str,
    pub limit: usize,
    /// Width (96 DPI); 0 fills the row up to [`TEXT_W`].
    pub width: i32,
    /// Text after the box: a unit (`MB`), shown as it is in every language.
    pub unit: &'static str,
    /// A push button after the box (Browse…): its label's locale key.
    pub button: Option<(&'static str, PrefsCmd)>,
    pub get: fn(&PrefsValues) -> String,
    /// The text was edited (a text that is not valid keeps the old value).
    pub set: fn(&mut PrefsValues, &str),
}

pub enum Kind {
    /// A group title (Semibold): the row's label.
    Title,
    /// A line of fixed text: the row's label.
    Line,
    /// A checkbox; the row's label is its text.
    Check {
        get: Getter<bool>,
        set: Setter<bool>,
    },
    Combo(Combo),
    Slider(Slider),
    Text(TextBox),
    /// Push buttons that act at once (label locale keys).
    Buttons(&'static [(&'static str, PrefsCmd)]),
    /// A read-only value.
    Info(TextFn),
    /// A playlist group header drawn from the values (Display › Grouping);
    /// `empty`: the locale key of the text shown for an empty title.
    Preview {
        title: Getter<String>,
        empty: &'static str,
    },
    /// What a format string of `[display]` gives for [`AppInfo::sample`]
    /// (Display › Formatting, Faz 36), in a box under its text box; why the
    /// pattern is not used instead of a broken one.
    FormatPreview(FormatKind),
}

pub struct Row {
    /// Locale key of the label column text (combos, sliders, text boxes,
    /// previews; info and button rows when not empty), a checkbox's text, a
    /// title or a line ("" for none).
    pub label: &'static str,
    pub kind: Kind,
    /// Enabled while this returns true (`None`: always).
    pub enabled: Option<Getter<bool>>,
    /// Secondary text after the control.
    pub note: Option<TextFn>,
    /// Indent of rows that start at the left edge (96 DPI).
    pub indent: i32,
    /// Drawn in `text.secondary` (lines and info rows).
    pub secondary: bool,
}

impl Row {
    fn new(label: &'static str, kind: Kind) -> Row {
        Row {
            label,
            kind,
            enabled: None,
            note: None,
            indent: 0,
            secondary: false,
        }
    }

    pub fn title(text: &'static str) -> Row {
        Row::new(text, Kind::Title)
    }

    pub fn line(text: &'static str) -> Row {
        Row::new(text, Kind::Line)
    }

    pub fn check(label: &'static str, get: Getter<bool>, set: Setter<bool>) -> Row {
        Row::new(label, Kind::Check { get, set })
    }

    /// A combo with fixed entries.
    pub fn combo(
        label: &'static str,
        items: &'static [&'static str],
        get: fn(&PrefsValues, &AppInfo) -> usize,
        set: fn(&mut PrefsValues, &AppInfo, usize),
    ) -> Row {
        Row::combo_with(label, Choices::Fixed(items), get, set)
    }

    pub fn combo_with(
        label: &'static str,
        choices: Choices,
        get: fn(&PrefsValues, &AppInfo) -> usize,
        set: fn(&mut PrefsValues, &AppInfo, usize),
    ) -> Row {
        Row::new(
            label,
            Kind::Combo(Combo {
                choices,
                get,
                set,
                width: COMBO_W,
            }),
        )
    }

    pub fn slider(label: &'static str, s: Slider) -> Row {
        Row::new(label, Kind::Slider(s))
    }

    pub fn text(label: &'static str, b: TextBox) -> Row {
        Row::new(label, Kind::Text(b))
    }

    pub fn buttons(buttons: &'static [(&'static str, PrefsCmd)]) -> Row {
        Row::new("", Kind::Buttons(buttons))
    }

    pub fn info(label: &'static str, text: TextFn) -> Row {
        Row::new(label, Kind::Info(text))
    }

    /// A group header preview; `empty` is shown (secondary) for no title.
    pub fn preview(label: &'static str, empty: &'static str, title: Getter<String>) -> Row {
        Row::new(label, Kind::Preview { title, empty })
    }

    /// The result of format string `kind`, under the controls column.
    pub fn format_preview(kind: FormatKind) -> Row {
        Row::new("", Kind::FormatPreview(kind))
    }

    pub fn enabled_if(mut self, f: Getter<bool>) -> Row {
        self.enabled = Some(f);
        self
    }

    pub fn note(mut self, f: TextFn) -> Row {
        self.note = Some(f);
        self
    }

    pub fn indent(mut self, px96: i32) -> Row {
        self.indent = px96;
        self
    }

    pub fn secondary(mut self) -> Row {
        self.secondary = true;
        self
    }

    /// A combo as wide as [`WIDE_W`].
    pub fn wide(mut self) -> Row {
        if let Kind::Combo(c) = &mut self.kind {
            c.width = WIDE_W;
        }
        self
    }

    pub fn is_enabled(&self, v: &PrefsValues) -> bool {
        self.enabled.is_none_or(|f| f(v))
    }

    /// The label (title, line, checkbox text) in `lang`.
    pub fn label_in(&self, lang: Lang) -> &'static str {
        text(lang, self.label)
    }

    /// The label goes in the label column.
    fn uses_column(&self) -> bool {
        match self.kind {
            Kind::Combo(_)
            | Kind::Slider(_)
            | Kind::Text(_)
            | Kind::Preview { .. }
            | Kind::FormatPreview(_) => true,
            Kind::Info(_) | Kind::Buttons(_) => !self.label.is_empty(),
            Kind::Title | Kind::Line | Kind::Check { .. } => false,
        }
    }

    /// Height (96 DPI).
    fn height(&self) -> i32 {
        match &self.kind {
            Kind::Title | Kind::Line | Kind::Info(_) | Kind::FormatPreview(_) => LINE_H,
            Kind::Check { .. } => CHECK_ROW,
            Kind::Combo(_) | Kind::Slider(_) | Kind::Preview { .. } => CONTROL_H,
            Kind::Text(b) if b.button.is_some() => BUTTON_H,
            Kind::Text(_) => EDIT_H,
            Kind::Buttons(_) => BUTTON_H,
        }
    }
}

/// A focusable control of a page: the row and, for button rows, the button
/// (a text box's button is part 1).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub row: usize,
    pub part: usize,
}

impl Target {
    pub fn row(row: usize) -> Target {
        Target { row, part: 0 }
    }
}

/// What the window does after an input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    None,
    Redraw,
    /// A value of the working copy changed.
    Changed,
    /// A button that acts at once.
    Command(PrefsCmd),
    /// Open the combo's list (`keyboard`: opened with a key).
    OpenCombo {
        row: usize,
        keyboard: bool,
    },
}

/// A text box notification.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EditNote {
    pub target: Target,
    /// The box took the keyboard focus.
    pub focused: bool,
    /// The working copy changed.
    pub changed: bool,
}

#[derive(Clone, Debug, Default)]
struct RowLayout {
    /// The whole row.
    row: Rect,
    label: Rect,
    /// The control: checkbox (box and text), combo, slider hit area, text box
    /// frame, preview box; the text of title, line and info rows.
    ctrl: Rect,
    /// A slider's value, the unit after a text box.
    value: Rect,
    /// Button rows; a text box's button.
    buttons: Vec<Rect>,
    note: Rect,
}

/// A page of rows: layout, text boxes and mouse state.
pub struct FormPage {
    rows: Vec<Row>,
    /// The language the texts are read in (§18).
    lang: Lang,
    l: Vec<RowLayout>,
    edits: Vec<Option<Edit>>,
    hover: Option<Target>,
    /// A button held down with the mouse.
    pressed: Option<Target>,
    /// A slider dragged with the mouse.
    drag: Option<usize>,
    /// Wheel delta below one notch.
    wheel: i32,
    /// Bottom of the last row.
    bottom: i32,
}

impl FormPage {
    /// The page without text boxes (snapshot mode, tests), in the interface
    /// language.
    pub fn new(rows: Vec<Row>) -> FormPage {
        let n = rows.len();
        FormPage {
            rows,
            lang: i18n::lang(),
            l: vec![RowLayout::default(); n],
            edits: (0..n).map(|_| None).collect(),
            hover: None,
            pressed: None,
            drag: None,
            wheel: 0,
            bottom: 0,
        }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    /// The language the page reads its texts in.
    pub fn lang(&self) -> Lang {
        self.lang
    }

    /// Creates the page's text boxes in `win` (hidden), filled from `v`.
    pub fn attach(&mut self, win: WindowId, env: &Env, scale: f32, v: &PrefsValues) {
        let lang = self.lang;
        for (row, slot) in self.rows.iter().zip(self.edits.iter_mut()) {
            let Kind::Text(b) = &row.kind else {
                continue;
            };
            match Edit::create(win, b.id, Rect::new(0, 0, 0, 0), false, 12) {
                Ok(mut e) => {
                    // Format strings in the format-string font (Faz 42).
                    if is_format_box(b.id) {
                        e.set_font_role(crate::sys::fonts::FontRole::Mono);
                    }
                    style_edit(&mut e, win, env.t, scale, env.t.control_bg);
                    e.set_limit(b.limit);
                    if !b.cue.is_empty() {
                        e.set_cue(text(lang, b.cue));
                    }
                    e.set_text(&(b.get)(v));
                    e.show(false);
                    *slot = Some(e);
                }
                Err(e) => crate::log_error!("preferences box: {e}"),
            }
        }
    }

    /// Shows or hides the text boxes with the page.
    pub fn show(&self, visible: bool) {
        for e in self.edits.iter().flatten() {
            e.show(visible);
        }
    }

    pub fn retheme(&mut self, win: WindowId, env: &Env, scale: f32) {
        for e in self.edits.iter_mut().flatten() {
            style_edit(e, win, env.t, scale, env.t.control_bg);
        }
    }

    /// The interface language changed (§18): the texts are read in `lang` from
    /// now on and the text boxes get their cue banners (native texts set at
    /// creation) anew. Lay the page out again afterwards: the label column
    /// and the buttons follow their texts.
    pub fn relabel(&mut self, lang: Lang) {
        self.lang = lang;
        for (row, e) in self.rows.iter().zip(&self.edits) {
            if let (Kind::Text(b), Some(e)) = (&row.kind, e) {
                if !b.cue.is_empty() {
                    e.set_cue(text(lang, b.cue));
                }
            }
        }
    }

    /// Lays the rows out in `area` with the texts of the page's language;
    /// `measure` gives a text's width in pixels.
    pub fn layout(&mut self, measure: &dyn Fn(&str, u16) -> i32, area: Rect, s: f32) {
        let lang = self.lang;
        let gap = px(GAP, s);
        let group_gap = px(GROUP_GAP, s);
        let bgap = px(BUTTON_GAP, s);
        let right = area.right();
        let col = self
            .rows
            .iter()
            .filter(|r| r.uses_column() && !r.label.is_empty())
            .map(|r| measure(r.label_in(lang), W_REGULAR))
            .max()
            .map_or(0, |w| w + px(LABEL_GAP, s));
        let col_x = area.x + col;
        let button_w = |key: &'static str| {
            (measure(text(lang, key), W_REGULAR) + 2 * px(BUTTON_PAD, s)).max(px(BUTTON_MIN_W, s))
        };
        let mut y = area.y;
        for (i, row) in self.rows.iter().enumerate() {
            if i > 0 {
                y += if matches!(row.kind, Kind::Title) {
                    group_gap
                } else {
                    gap
                };
            }
            let h = px(row.height(), s);
            let x = area.x + px(row.indent, s);
            let mut rl = RowLayout {
                row: Rect::new(area.x, y, area.w, h),
                ..RowLayout::default()
            };
            let cx = if row.uses_column() { col_x } else { x };
            if row.uses_column() {
                rl.label = Rect::new(x, y, (col_x - x).max(0), h);
            }
            let end = match &row.kind {
                Kind::Title | Kind::Line | Kind::Info(_) => {
                    rl.ctrl = Rect::new(cx, y, (right - cx).max(0), h);
                    right
                }
                Kind::Check { .. } => {
                    let w = px(CHECK_BOX, s)
                        + px(6, s)
                        + measure(row.label_in(lang), W_REGULAR)
                        + px(2, s);
                    rl.ctrl = Rect::new(x, y, w.min(right - x).max(0), h);
                    rl.ctrl.right()
                }
                Kind::Combo(c) => {
                    rl.ctrl = Rect::new(cx, y, px(c.width, s).min(right - cx).max(0), h);
                    rl.ctrl.right()
                }
                Kind::Slider(sl) => {
                    let vw = [sl.min, sl.min + sl.step, sl.max]
                        .iter()
                        .map(|&v| measure(&(sl.text)(lang, v), W_REGULAR))
                        .max()
                        .unwrap_or(0)
                        + px(4, s);
                    let vgap = px(VALUE_GAP, s);
                    let w = px(SLIDER_W, s).min(right - cx - vgap - vw).max(px(60, s));
                    rl.ctrl = Rect::new(cx, y, w, h);
                    rl.value = Rect::new(rl.ctrl.right() + vgap, y, vw, h);
                    rl.value.right()
                }
                Kind::Text(b) => {
                    let bw = b.button.as_ref().map_or(0, |&(l, _)| button_w(l) + bgap);
                    let uw = if b.unit.is_empty() {
                        0
                    } else {
                        measure(b.unit, W_REGULAR) + px(2, s) + bgap
                    };
                    let max_w = px(if b.width > 0 { b.width } else { TEXT_W }, s);
                    let w = max_w.min(right - cx - bw - uw).max(px(40, s));
                    let eh = px(EDIT_H, s).min(h);
                    rl.ctrl = Rect::new(cx, y + (h - eh) / 2, w, eh);
                    let mut e = rl.ctrl.right();
                    if uw > 0 {
                        rl.value = Rect::new(e + bgap, y, uw - bgap, h);
                        e = rl.value.right();
                    }
                    if let Some(&(l, _)) = b.button.as_ref() {
                        let r = Rect::new(e + bgap, y, button_w(l), h);
                        rl.buttons.push(r);
                        e = r.right();
                    }
                    e
                }
                Kind::Buttons(list) => {
                    let mut bx = cx;
                    for &(l, _) in list.iter() {
                        let w = button_w(l);
                        rl.buttons.push(Rect::new(bx, y, w, h));
                        bx += w + bgap;
                    }
                    rl.buttons.last().map_or(cx, |r| r.right())
                }
                Kind::Preview { .. } => {
                    rl.ctrl = Rect::new(cx, y, px(TEXT_W, s).min(right - cx).max(0), h);
                    rl.ctrl.right()
                }
                Kind::FormatPreview(_) => {
                    rl.ctrl = Rect::new(cx, y, (right - cx).max(0), h);
                    right
                }
            };
            if row.note.is_some() {
                let nx = end + px(NOTE_GAP, s);
                rl.note = Rect::new(nx, y, (right - nx).max(0), h);
            }
            self.l[i] = rl;
            y += h;
        }
        self.bottom = y;
        for (rl, e) in self.l.iter().zip(&self.edits) {
            if let Some(e) = e {
                e.set_rect(controls::edit_child_rect(rl.ctrl, s));
            }
        }
    }

    /// Bottom of the last row (after [`FormPage::layout`]).
    pub fn bottom(&self) -> i32 {
        self.bottom
    }

    /// The control rectangle of `row` (a combo's list opens below it).
    pub fn rect(&self, row: usize) -> Rect {
        self.l.get(row).map_or(Rect::default(), |rl| rl.ctrl)
    }

    /// Rectangle of a button (button rows, a text box's button).
    pub fn button_rect(&self, t: Target) -> Option<Rect> {
        let rl = self.l.get(t.row)?;
        match self.rows.get(t.row)?.kind {
            Kind::Text(_) if t.part == 1 => rl.buttons.first().copied(),
            Kind::Buttons(_) => rl.buttons.get(t.part).copied(),
            _ => None,
        }
    }

    /// Tab order of the enabled controls.
    pub fn focus_order(&self, v: &PrefsValues) -> Vec<Target> {
        let mut out = Vec::new();
        for (row, r) in self.rows.iter().enumerate() {
            if !r.is_enabled(v) {
                continue;
            }
            match &r.kind {
                Kind::Check { .. } | Kind::Combo(_) | Kind::Slider(_) => out.push(Target::row(row)),
                Kind::Text(b) => {
                    out.push(Target::row(row));
                    if b.button.is_some() {
                        out.push(Target { row, part: 1 });
                    }
                }
                Kind::Buttons(list) => out.extend((0..list.len()).map(|part| Target { row, part })),
                Kind::Title
                | Kind::Line
                | Kind::Info(_)
                | Kind::Preview { .. }
                | Kind::FormatPreview(_) => {}
            }
        }
        out
    }

    /// `t` is a text box.
    pub fn is_edit(&self, t: Target) -> bool {
        t.part == 0 && matches!(self.rows.get(t.row).map(|r| &r.kind), Some(Kind::Text(_)))
    }

    /// `t` is a push button (Enter presses it).
    pub fn is_button(&self, t: Target) -> bool {
        match self.rows.get(t.row).map(|r| &r.kind) {
            Some(Kind::Buttons(list)) => t.part < list.len(),
            Some(Kind::Text(b)) => t.part == 1 && b.button.is_some(),
            _ => false,
        }
    }

    /// Gives a text box the keyboard focus; `false` for the other controls
    /// (the window keeps it).
    pub fn focus_edit(&self, t: Target) -> bool {
        if !self.is_edit(t) {
            return false;
        }
        if let Some(e) = self.edits.get(t.row).and_then(Option::as_ref) {
            e.focus();
        }
        true
    }

    /// One of the page's text boxes has the keyboard focus.
    pub fn edit_has_focus(&self) -> bool {
        self.edits.iter().flatten().any(Edit::has_focus)
    }

    /// The text box with control id `id`.
    pub fn edit_row(&self, id: u16) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| matches!(&r.kind, Kind::Text(b) if b.id == id))
    }

    /// The text of the box in `row` changed to `text`: true when the working
    /// copy changed.
    pub fn edit_text(&self, row: usize, text: &str, v: &mut PrefsValues) -> bool {
        let Some(Kind::Text(b)) = self.rows.get(row).map(|r| &r.kind) else {
            return false;
        };
        let mut next = v.clone();
        (b.set)(&mut next, text);
        let changed = next != *v;
        if changed {
            *v = next;
        }
        changed
    }

    /// A text box notification (`EN_CHANGE`, `EN_SETFOCUS`, `EN_KILLFOCUS`):
    /// leaving a box shows its value again (an invalid number goes back).
    pub fn command(&mut self, id: u16, code: u16, v: &mut PrefsValues) -> Option<EditNote> {
        let row = self.edit_row(id)?;
        let target = Target::row(row);
        let e = self.edits.get(row).and_then(Option::as_ref)?;
        match code {
            EN_CHANGE => {
                let text = e.text();
                let changed = self.edit_text(row, &text, v);
                Some(EditNote {
                    target,
                    focused: false,
                    changed,
                })
            }
            EN_SETFOCUS => Some(EditNote {
                target,
                focused: true,
                changed: false,
            }),
            EN_KILLFOCUS => {
                if let Some(Kind::Text(b)) = self.rows.get(row).map(|r| &r.kind) {
                    let want = (b.get)(v);
                    if e.text() != want {
                        e.set_text(&want);
                    }
                }
                Some(EditNote {
                    target,
                    focused: false,
                    changed: false,
                })
            }
            _ => None,
        }
    }

    /// Shows the values in the text boxes whose text means something else.
    pub fn sync_edits(&self, v: &PrefsValues) {
        for (row, e) in self.rows.iter().zip(&self.edits) {
            let (Kind::Text(b), Some(e)) = (&row.kind, e) else {
                continue;
            };
            let mut shown = v.clone();
            (b.set)(&mut shown, &e.text());
            let want = (b.get)(v);
            if (b.get)(&shown) != want {
                e.set_text(&want);
            }
        }
    }

    /// Space (and Enter on a button) on `t`.
    pub fn press(&mut self, t: Target, v: &mut PrefsValues) -> Effect {
        let Some(r) = self.rows.get(t.row) else {
            return Effect::None;
        };
        if !r.is_enabled(v) {
            return Effect::None;
        }
        match &r.kind {
            Kind::Check { get, set } => {
                let on = !get(v);
                set(v, on);
                Effect::Changed
            }
            Kind::Combo(_) => Effect::OpenCombo {
                row: t.row,
                keyboard: true,
            },
            Kind::Buttons(list) => list
                .get(t.part)
                .map_or(Effect::None, |(_, c)| Effect::Command(c.clone())),
            Kind::Text(b) if t.part == 1 => b
                .button
                .as_ref()
                .map_or(Effect::None, |(_, c)| Effect::Command(c.clone())),
            _ => Effect::None,
        }
    }

    /// A key on `t` while the window has the focus (`None`: not used).
    pub fn key(
        &mut self,
        t: Target,
        vk: u32,
        mods: Mods,
        v: &mut PrefsValues,
        info: &AppInfo,
    ) -> Option<Effect> {
        let r = self.rows.get(t.row)?;
        if !r.is_enabled(v) {
            return None;
        }
        match &r.kind {
            Kind::Combo(c) => {
                let open = (matches!(vk, VK_DOWN | VK_UP) && mods.alt && !mods.ctrl)
                    || (vk == VK_F4 && !mods.any());
                if open {
                    return Some(Effect::OpenCombo {
                        row: t.row,
                        keyboard: true,
                    });
                }
                if mods.any() {
                    return None;
                }
                let labels = c.choices.labels(self.lang, v, info);
                let cur = (c.get)(v, info);
                let mut next = combo_step(cur, labels.len(), vk)?;
                // An empty entry separates groups (Output › Device): skipped.
                if labels.get(next).is_some_and(String::is_empty) {
                    next = combo_step(next, labels.len(), vk)
                        .filter(|&k| k != next)
                        .unwrap_or(cur);
                }
                Some(choose(r, self.lang, next, v, info))
            }
            Kind::Slider(sl) if !mods.ctrl && !mods.alt => {
                let next = sl.key((sl.get)(v), vk)?;
                Some(set_slider(sl, next, v))
            }
            _ => None,
        }
    }

    /// A character on `t`: a combo picks the next entry starting with it.
    pub fn char(&mut self, t: Target, c: char, v: &mut PrefsValues, info: &AppInfo) -> Effect {
        let Some(r) = self.rows.get(t.row).filter(|r| r.is_enabled(v)) else {
            return Effect::None;
        };
        let Kind::Combo(cb) = &r.kind else {
            return Effect::None;
        };
        let labels = cb.choices.labels(self.lang, v, info);
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        match type_ahead(&refs, Some((cb.get)(v, info)), c) {
            Some(i) => choose(r, self.lang, i, v, info),
            None => Effect::None,
        }
    }

    /// Entry `i` of the combo in `row` was picked from its list.
    pub fn choose(&mut self, row: usize, i: usize, v: &mut PrefsValues, info: &AppInfo) -> Effect {
        match self.rows.get(row) {
            Some(r) if r.is_enabled(v) => choose(r, self.lang, i, v, info),
            _ => Effect::None,
        }
    }

    /// The combo's list: its entries, the shown one checked.
    pub fn combo_menu(&self, row: usize, v: &PrefsValues, info: &AppInfo) -> Option<Menu> {
        let Kind::Combo(c) = &self.rows.get(row)?.kind else {
            return None;
        };
        let cur = (c.get)(v, info);
        let items = c
            .choices
            .labels(self.lang, v, info)
            .iter()
            .enumerate()
            .filter_map(|(i, label)| {
                let id = u16::try_from(i).ok()?;
                if label.is_empty() {
                    return Some(Item::sep());
                }
                // `&` marks mnemonics in menu labels.
                let label = label.replace('&', "&&");
                Some(Item::cmd(&label, Cmd::PrefsChoice(id)).checked(i == cur))
            })
            .collect();
        Some(Menu::new(items))
    }

    /// The entry a combo shows.
    pub fn combo_index(&self, row: usize, v: &PrefsValues, info: &AppInfo) -> Option<usize> {
        match &self.rows.get(row)?.kind {
            Kind::Combo(c) => Some((c.get)(v, info)),
            _ => None,
        }
    }

    /// The enabled control under the mouse.
    fn hit(&self, x: i32, y: i32, v: &PrefsValues) -> Option<Target> {
        let (row, (r, rl)) = self
            .rows
            .iter()
            .zip(&self.l)
            .enumerate()
            .find(|(_, (_, rl))| rl.row.contains(x, y))?;
        if !r.is_enabled(v) {
            return None;
        }
        match &r.kind {
            Kind::Check { .. } | Kind::Combo(_) | Kind::Slider(_) => {
                rl.ctrl.contains(x, y).then_some(Target::row(row))
            }
            Kind::Text(_) if rl.ctrl.contains(x, y) => Some(Target::row(row)),
            Kind::Text(_) => rl
                .buttons
                .first()
                .filter(|b| b.contains(x, y))
                .map(|_| Target { row, part: 1 }),
            Kind::Buttons(_) => rl
                .buttons
                .iter()
                .position(|b| b.contains(x, y))
                .map(|part| Target { row, part }),
            Kind::Title
            | Kind::Line
            | Kind::Info(_)
            | Kind::Preview { .. }
            | Kind::FormatPreview(_) => None,
        }
    }

    /// Mouse moved: true when something must be repainted.
    pub fn hover_at(&mut self, x: i32, y: i32, v: &PrefsValues) -> bool {
        let h = self.hit(x, y, v).filter(|t| !self.is_edit(*t));
        std::mem::replace(&mut self.hover, h) != h
    }

    pub fn leave(&mut self) {
        self.hover = None;
    }

    /// Left button down: the control hit, what to do and whether the window
    /// takes the mouse capture (buttons, sliders).
    pub fn mouse_down(
        &mut self,
        x: i32,
        y: i32,
        v: &mut PrefsValues,
        s: f32,
    ) -> Option<(Target, Effect, bool)> {
        let t = self.hit(x, y, v)?;
        let FormPage {
            rows,
            l,
            edits,
            hover,
            pressed,
            drag,
            ..
        } = self;
        let r = rows.get(t.row)?;
        Some(match &r.kind {
            Kind::Check { get, set } => {
                let on = !get(v);
                set(v, on);
                (t, Effect::Changed, false)
            }
            Kind::Combo(_) => (
                t,
                Effect::OpenCombo {
                    row: t.row,
                    keyboard: false,
                },
                false,
            ),
            Kind::Slider(sl) => {
                let val = sl.at_frac(slider_frac_at(l[t.row].ctrl, x, s));
                *drag = Some(t.row);
                let e = match set_slider(sl, val, v) {
                    Effect::None => Effect::Redraw,
                    e => e,
                };
                (t, e, true)
            }
            Kind::Text(_) if t.part == 0 => {
                if let Some(e) = edits.get(t.row).and_then(Option::as_ref) {
                    e.focus();
                }
                (t, Effect::Redraw, false)
            }
            Kind::Text(_) | Kind::Buttons(_) => {
                *pressed = Some(t);
                *hover = Some(t);
                (t, Effect::Redraw, true)
            }
            Kind::Title
            | Kind::Line
            | Kind::Info(_)
            | Kind::Preview { .. }
            | Kind::FormatPreview(_) => return None,
        })
    }

    /// A slider is being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// Mouse moved while dragging a slider.
    pub fn drag_to(&mut self, x: i32, v: &mut PrefsValues, s: f32) -> Effect {
        let Some(row) = self.drag else {
            return Effect::None;
        };
        let (Some(Kind::Slider(sl)), Some(rl)) =
            (self.rows.get(row).map(|r| &r.kind), self.l.get(row))
        else {
            return Effect::None;
        };
        set_slider(sl, sl.at_frac(slider_frac_at(rl.ctrl, x, s)), v)
    }

    /// Left button up: ends a drag, presses the button the press started on.
    pub fn mouse_up(&mut self, x: i32, y: i32, v: &mut PrefsValues) -> Effect {
        if self.drag.take().is_some() {
            return Effect::Redraw;
        }
        let Some(p) = self.pressed.take() else {
            return Effect::None;
        };
        if self.hit(x, y, v) == Some(p) {
            self.press(p, v)
        } else {
            Effect::Redraw
        }
    }

    /// The mouse capture was lost.
    pub fn cancel(&mut self) {
        self.pressed = None;
        self.drag = None;
    }

    /// Wheel: one step a notch on the slider under the mouse, else on the
    /// focused slider (up raises the value).
    pub fn wheel(
        &mut self,
        delta: i32,
        x: i32,
        y: i32,
        focus: Option<Target>,
        v: &mut PrefsValues,
    ) -> Effect {
        let is_slider = |row: usize| {
            self.rows
                .get(row)
                .is_some_and(|r| matches!(r.kind, Kind::Slider(_)) && r.is_enabled(v))
        };
        let under = self
            .l
            .iter()
            .position(|rl| rl.row.contains(x, y))
            .filter(|&row| is_slider(row));
        let Some(row) = under.or(focus.map(|t| t.row).filter(|&row| is_slider(row))) else {
            self.wheel = 0;
            return Effect::None;
        };
        self.wheel += delta;
        let notches = self.wheel / 120;
        if notches == 0 {
            return Effect::None;
        }
        self.wheel -= notches * 120;
        let Some(Kind::Slider(sl)) = self.rows.get(row).map(|r| &r.kind) else {
            return Effect::None;
        };
        let mut val = (sl.get)(v);
        for _ in 0..notches.abs() {
            val = if notches > 0 {
                sl.up(val)
            } else {
                sl.down(val)
            };
        }
        set_slider(sl, val, v)
    }

    /// Draws the page (texts in the page's language).
    pub fn paint(&self, cx: &Ctx, p: &FormPaint) {
        let t = cx.t;
        let lang = self.lang;
        for (i, (r, rl)) in self.rows.iter().zip(&self.l).enumerate() {
            let enabled = r.is_enabled(p.values);
            let fg = if enabled { t.text } else { t.text_disabled };
            let target = Target::row(i);
            let focused = p.focus == Some(target);
            let label = r.label_in(lang);
            if r.uses_column() && !label.is_empty() {
                cx.text(label, rl.label, fg);
            }
            let line_color = if r.secondary && enabled {
                t.text_secondary
            } else {
                fg
            };
            match &r.kind {
                Kind::Title => cx.c.text(label, rl.ctrl, &cx.style_w(t.text, W_SEMIBOLD)),
                Kind::Line => cx.text(label, rl.ctrl, line_color),
                Kind::Check { get, .. } => {
                    controls::draw_checkbox(
                        cx,
                        rl.ctrl,
                        label,
                        CheckLook {
                            checked: get(p.values),
                            hover: self.hover == Some(target),
                            focused: p.cues && focused,
                            disabled: !enabled,
                        },
                    );
                }
                Kind::Combo(c) => {
                    let labels = c.choices.labels(lang, p.values, p.info);
                    let text = labels
                        .get((c.get)(p.values, p.info))
                        .map_or("", String::as_str);
                    controls::draw_combo(
                        cx,
                        rl.ctrl,
                        text,
                        ComboLook {
                            hover: self.hover == Some(target),
                            open: p.open_combo == Some(i),
                            focused: p.active && focused,
                            disabled: !enabled,
                        },
                    );
                }
                Kind::Slider(sl) => {
                    let val = (sl.get)(p.values);
                    self.paint_slider(cx, rl.ctrl, sl.frac(val), i, enabled, p.cues && focused);
                    cx.c.text(&(sl.text)(lang, val), rl.value, &cx.style(fg).tnum(true));
                }
                Kind::Text(b) => {
                    let edit = self.edits.get(i).and_then(Option::as_ref);
                    let has_focus = edit.is_some_and(Edit::has_focus) || (p.texts && focused);
                    controls::draw_edit_frame(cx, rl.ctrl, has_focus);
                    if p.texts {
                        let er = controls::edit_child_rect(rl.ctrl, cx.s).inset(0, 0, 0, cx.px(3));
                        let value = (b.get)(p.values);
                        if value.is_empty() {
                            cx.text(text(lang, b.cue), er, t.text_secondary);
                        } else if is_format_box(b.id) {
                            // As the native box shows it (Faz 42).
                            let f = crate::ui::draw::font(cx.s, W_REGULAR)
                                .with_role(crate::sys::fonts::FontRole::Mono);
                            cx.c.text(&value, er, &crate::sys::d2d::TextStyle::new(f, fg));
                        } else {
                            cx.text(&value, er, fg);
                        }
                    }
                    if !b.unit.is_empty() {
                        cx.text(b.unit, rl.value, fg);
                    }
                    if let (Some(&(key, _)), Some(br)) = (b.button.as_ref(), rl.buttons.first()) {
                        let bt = Target { row: i, part: 1 };
                        self.paint_button(cx, *br, text(lang, key), bt, p, enabled);
                    }
                }
                Kind::Buttons(list) => {
                    for (k, (&(key, _), br)) in list.iter().zip(&rl.buttons).enumerate() {
                        let bt = Target { row: i, part: k };
                        self.paint_button(cx, *br, text(lang, key), bt, p, enabled);
                    }
                }
                Kind::Info(f) => cx.text(&f(lang, p.values, p.info), rl.ctrl, line_color),
                Kind::Preview { title, empty } => {
                    paint_preview(cx, rl.ctrl, &title(p.values), text(lang, empty))
                }
                Kind::FormatPreview(kind) => {
                    paint_format_preview(cx, rl.ctrl, lang, *kind, p.values, &p.info.sample)
                }
            }
            if let Some(note) = r.note {
                let color = if enabled {
                    t.text_secondary
                } else {
                    t.text_disabled
                };
                cx.text(&note(lang, p.values, p.info), rl.note, color);
            }
        }
    }

    fn paint_button(
        &self,
        cx: &Ctx,
        r: Rect,
        label: &str,
        bt: Target,
        p: &FormPaint,
        enabled: bool,
    ) {
        controls::draw_button(
            cx,
            r,
            label,
            ButtonLook {
                hover: self.hover == Some(bt),
                pressed: self.pressed == Some(bt) && self.hover == Some(bt),
                focused: p.cues && p.focus == Some(bt),
                default: false,
                disabled: !enabled,
            },
        );
    }

    /// Track, fill up to the thumb, thumb (`accent`, hover / drag shades;
    /// disabled: no fill and a `slider.disabled` thumb at the value) and the
    /// focus frame 2 px outside the thumb.
    /// The shared WinUI-style slider (`controls::draw_slider`), as in the
    /// toolbar, the Equalizer and the Speed window.
    fn paint_slider(&self, cx: &Ctx, hit: Rect, frac: f32, row: usize, enabled: bool, focus: bool) {
        let thumb = if !enabled {
            ThumbState::Disabled
        } else if self.drag == Some(row) {
            ThumbState::Drag
        } else if self.hover == Some(Target::row(row)) {
            ThumbState::Hover
        } else {
            ThumbState::Normal
        };
        let look = SliderLook {
            thumb,
            focused: focus && enabled,
            hide_disabled_thumb: false,
        };
        controls::draw_slider(cx, hit, frac, look);
    }
}

#[cfg(test)]
impl FormPage {
    /// After [`FormPage::layout`] in `area` with `measure`: every text of the
    /// page (in its language) that would not fit where it is drawn — cut off
    /// with an ellipsis, or overlapping the control after it — described for
    /// a test failure. Values and application data come from `v` and `info`.
    pub fn cut_texts(
        &self,
        measure: &dyn Fn(&str, u16) -> i32,
        area: Rect,
        s: f32,
        v: &PrefsValues,
        info: &AppInfo,
    ) -> Vec<String> {
        let lang = self.lang;
        let right = area.right();
        let mut out = Vec::new();
        let cut = |what: &str, text: &str, weight: u16, room: i32| {
            let w = measure(text, weight);
            (w > room).then(|| format!("{what} {text:?}: {w} > {room}"))
        };
        for (r, rl) in self.rows.iter().zip(&self.l) {
            let label = r.label_in(lang);
            if r.uses_column() && !label.is_empty() {
                out.extend(cut("label", label, W_REGULAR, rl.label.w));
            }
            match &r.kind {
                Kind::Title => out.extend(cut("title", label, W_SEMIBOLD, rl.ctrl.w)),
                Kind::Line => out.extend(cut("line", label, W_REGULAR, rl.ctrl.w)),
                Kind::Info(f) => out.extend(cut("info", &f(lang, v, info), W_REGULAR, rl.ctrl.w)),
                Kind::Check { .. } => {
                    let room = rl.ctrl.w - px(CHECK_BOX, s) - px(6, s);
                    out.extend(cut("checkbox", label, W_REGULAR, room));
                }
                Kind::Combo(c) => {
                    // As `controls::draw_combo` places its text.
                    let room = rl.ctrl.w - px(6, s) - px(3, s) - px(16, s);
                    for entry in c.choices.labels(lang, v, info) {
                        out.extend(cut("combo entry", &entry, W_REGULAR, room));
                    }
                }
                Kind::Slider(sl) => {
                    if rl.ctrl.w < px(60, s) || rl.value.right() > right {
                        out.push(format!("slider {label:?} squeezed"));
                    }
                    for x in [sl.min, sl.min + sl.step, sl.max, (sl.get)(v)] {
                        let value = (sl.text)(lang, x);
                        out.extend(cut("slider value", &value, W_REGULAR, rl.value.w));
                    }
                }
                Kind::Text(b) => {
                    if rl.ctrl.w < px(40, s) {
                        out.push(format!("text box {label:?} squeezed"));
                    }
                    let room = controls::edit_child_rect(rl.ctrl, s).w - px(3, s);
                    out.extend(cut("cue", text(lang, b.cue), W_REGULAR, room));
                    if !b.unit.is_empty() {
                        out.extend(cut("unit", b.unit, W_REGULAR, rl.value.w));
                    }
                }
                Kind::Buttons(_) => {}
                Kind::Preview { empty, .. } => {
                    // As `paint_preview` places its text.
                    let room = rl.ctrl.w - 2 - px(13, s);
                    out.extend(cut("preview", text(lang, empty), W_REGULAR, room));
                }
                Kind::FormatPreview(_) => {
                    // Every reason a pattern is not used and the empty
                    // result, as `paint_format_preview` places them.
                    let room = rl.ctrl.w - 2 - px(13, s);
                    for e in pattern_errors() {
                        let msg = formats::error_text_in(lang, &e);
                        out.extend(cut("format error", &msg, W_REGULAR, room));
                    }
                    let empty = text(lang, "format_strings.empty");
                    out.extend(cut("format preview", empty, W_REGULAR, room));
                }
            }
            let last_button = match &r.kind {
                Kind::Buttons(list) => list.last().map(|&(k, _)| k),
                Kind::Text(b) => b.button.as_ref().map(|&(k, _)| k),
                _ => None,
            };
            if let (Some(key), Some(b)) = (last_button, rl.buttons.last()) {
                if b.right() > right {
                    let label = text(lang, key);
                    out.push(format!("button {label:?}: {} > {right}", b.right()));
                }
            }
            if let Some(note) = r.note {
                let note = note(lang, v, info);
                out.extend(cut("note", &note, W_REGULAR, rl.note.w));
            }
        }
        out
    }
}

/// How a page is drawn.
pub struct FormPaint<'a> {
    pub values: &'a PrefsValues,
    pub info: &'a AppInfo,
    /// The control with the keyboard focus.
    pub focus: Option<Target>,
    /// Focus rectangles are shown (after keyboard use).
    pub cues: bool,
    /// The window has the keyboard focus (a focused combo gets its border).
    pub active: bool,
    /// The combo whose list is open.
    pub open_combo: Option<usize>,
    /// Snapshot mode: draw the text boxes' text (no native boxes).
    pub texts: bool,
}

/// A group header as the playlist draws it in layout A (Semibold title, then
/// a `line` to the right edge) inside a `surface` box; `empty` (secondary)
/// when there is no title.
fn paint_preview(cx: &Ctx, r: Rect, title: &str, empty: &str) {
    let t = cx.t;
    cx.c.fill(r, t.surface);
    cx.c.frame(r, t.line, 1);
    let inner = r.inset(1, 1, 1, 1);
    // The text starts where the text box's text above it does.
    let text_r = Rect::new(
        inner.x + cx.px(7),
        inner.y,
        (inner.w - cx.px(13)).max(0),
        inner.h,
    );
    if title.trim().is_empty() {
        cx.text(empty, text_r, t.text_secondary);
        return;
    }
    cx.c.text(title, text_r, &cx.style_w(t.text, W_SEMIBOLD));
    let lx = text_r.x + cx.measure(title, W_SEMIBOLD) + cx.px(8);
    if lx < text_r.right() {
        cx.c.hline(lx, inner.y + inner.h / 2, text_r.right() - lx, t.line);
    }
}

/// Every error [`formats::compile`] can give (an unknown filter named
/// `shout`), for the layout tests.
#[cfg(test)]
pub fn pattern_errors() -> Vec<formats::PatternError> {
    use crate::playlist::titleformat::{Problem, ProblemKind};
    use formats::PatternError;
    let kinds = [
        ProblemKind::UnclosedBrace,
        ProblemKind::BadExpression,
        ProblemKind::UnknownFilter("shout".into()),
        ProblemKind::StrayKeyword,
        ProblemKind::UnclosedIf,
        ProblemKind::UnbalancedBracket,
    ];
    let mut out: Vec<PatternError> = kinds
        .into_iter()
        .map(|kind| PatternError::Syntax(Problem { pos: 0, kind }))
        .collect();
    out.push(PatternError::TooLong);
    out
}

/// Display › Formatting: what `kind`'s pattern in `v` gives for `sample` in
/// a `surface` box (`(empty)` in `text.secondary` for nothing), or why the
/// pattern is not used (no box, in `text`); both start where the text of the
/// box above does.
fn paint_format_preview(
    cx: &Ctx,
    r: Rect,
    lang: Lang,
    kind: FormatKind,
    v: &PrefsValues,
    sample: &Sample,
) {
    let t = cx.t;
    let inner = r.inset(1, 1, 1, 1);
    let text_r = Rect::new(
        inner.x + cx.px(7),
        inner.y,
        (inner.w - cx.px(13)).max(0),
        inner.h,
    );
    match formats::preview(kind, kind.get(&v.settings.display), sample) {
        Ok(shown) => {
            cx.c.fill(r, t.surface);
            cx.c.frame(r, t.line, 1);
            if shown.trim().is_empty() {
                cx.text(text(lang, "format_strings.empty"), text_r, t.text_secondary);
            } else {
                cx.c.text(&shown, text_r, &cx.style(t.text).tnum(true));
            }
        }
        Err(e) => cx.text(&formats::error_text_in(lang, &e), text_r, t.text),
    }
}

fn choose(r: &Row, lang: Lang, i: usize, v: &mut PrefsValues, info: &AppInfo) -> Effect {
    let Kind::Combo(c) = &r.kind else {
        return Effect::None;
    };
    if i >= c.choices.labels(lang, v, info).len() {
        return Effect::None;
    }
    let mut next = v.clone();
    (c.set)(&mut next, info, i);
    if next == *v {
        return Effect::None;
    }
    *v = next;
    Effect::Changed
}

fn set_slider(sl: &Slider, x: i32, v: &mut PrefsValues) -> Effect {
    let x = sl.clamp(x);
    if (sl.get)(v) == x {
        return Effect::None;
    }
    (sl.set)(v, x);
    Effect::Changed
}

/// A closed combo's key: the entry it moves to (`None`: not a combo key).
fn combo_step(cur: usize, n: usize, vk: u32) -> Option<usize> {
    let last = n.checked_sub(1)?;
    let cur = cur.min(last);
    Some(match vk {
        VK_UP | VK_LEFT => cur.saturating_sub(1),
        VK_DOWN | VK_RIGHT => (cur + 1).min(last),
        VK_HOME | VK_PRIOR => 0,
        VK_END | VK_NEXT => last,
        _ => return None,
    })
}

/// The next entry after `from` whose label starts with `c` (case ignored).
fn type_ahead(labels: &[&str], from: Option<usize>, c: char) -> Option<usize> {
    let c = c.to_lowercase().next()?;
    if c.is_control() || c.is_whitespace() {
        return None;
    }
    let n = labels.len();
    let start = from.map_or(0, |f| f + 1);
    (0..n).map(|k| (start + k) % n).find(|&i| {
        labels
            .get(i)
            .and_then(|l| l.trim_start().chars().next())
            .and_then(|f| f.to_lowercase().next())
            == Some(c)
    })
}

/// The working copy of the settings pages and the copy last saved or sent by
/// the application.
#[derive(Clone, Debug, PartialEq)]
pub struct Working {
    pub values: PrefsValues,
    pub saved: PrefsValues,
}

impl Working {
    pub fn new(values: PrefsValues) -> Working {
        Working {
            saved: values.clone(),
            values,
        }
    }

    /// The working copy differs from the saved one (Apply is enabled).
    pub fn is_dirty(&self) -> bool {
        self.values != self.saved
    }

    /// New values from the application: unsaved edits stay on top of them
    /// ([`merge_edits`]).
    pub fn rebase(&mut self, new: PrefsValues) {
        self.values = if self.is_dirty() {
            merge_edits(&new, &self.saved, &self.values)
        } else {
            new.clone()
        };
        self.saved = new;
    }

    /// The Integrations page saved its values: both copies take them, so
    /// `PrefsSave` carries what the application just stored.
    pub fn set_integrations(&mut self, v: &super::prefs_integrations::Values) {
        for s in [&mut self.values.settings, &mut self.saved.settings] {
            s.lastfm.enabled = v.lastfm_enabled;
            s.listenbrainz.enabled = v.lb_enabled;
            s.listenbrainz.token = v.lb_token.trim().to_string();
            s.discord.enabled = v.discord_enabled;
            s.discord.client_id = v.discord_client_id.trim().to_string();
        }
    }

    /// OK / Apply: the values to keep, if they changed.
    pub fn take_save(&mut self) -> Option<PrefsValues> {
        if !self.is_dirty() {
            return None;
        }
        self.saved = self.values.clone();
        Some(self.values.clone())
    }
}

/// Three-way merge: what the user edited (`edited` differs from `base`, per
/// `config.toml` key) keeps the edited value, everything else takes `current`
/// (the application's values now).
pub fn merge_edits(current: &PrefsValues, base: &PrefsValues, edited: &PrefsValues) -> PrefsValues {
    fn pick<T: PartialEq + Copy>(cur: T, base: T, edited: T) -> T {
        if edited != base {
            edited
        } else {
            cur
        }
    }
    PrefsValues {
        settings: merge_settings(&current.settings, &base.settings, &edited.settings)
            .unwrap_or_else(|| edited.settings.clone()),
        log_level: pick(current.log_level, base.log_level, edited.log_level),
        keep_stop_after_current: pick(
            current.keep_stop_after_current,
            base.keep_stop_after_current,
            edited.keep_stop_after_current,
        ),
        quick_sel: edited.quick_sel,
    }
}

/// A text box that holds a format string (Display › Grouping, Display ›
/// Formatting): drawn in the format-string font of Colors and Fonts.
fn is_format_box(id: u16) -> bool {
    id == super::prefs_pages::GROUPING_ID || super::prefs_pages::FORMAT_IDS.contains(&id)
}

fn merge_settings(current: &Settings, base: &Settings, edited: &Settings) -> Option<Settings> {
    use toml::Value;
    let (Value::Table(mut out), Value::Table(base), Value::Table(edited)) = (
        Value::try_from(current).ok()?,
        Value::try_from(base).ok()?,
        Value::try_from(edited).ok()?,
    ) else {
        return None;
    };
    for (section, ev) in &edited {
        let bv = base.get(section);
        match (ev, bv, out.get_mut(section)) {
            (Value::Table(et), Some(Value::Table(bt)), Some(Value::Table(ot))) => {
                let keys: BTreeSet<&String> = et.keys().chain(bt.keys()).collect();
                for k in keys {
                    let e = et.get(k);
                    if e == bt.get(k) {
                        continue;
                    }
                    match e {
                        Some(e) => {
                            ot.insert(k.clone(), e.clone());
                        }
                        None => {
                            ot.remove(k);
                        }
                    }
                }
            }
            _ if bv != Some(ev) => {
                out.insert(section.clone(), ev.clone());
            }
            _ => {}
        }
    }
    Value::Table(out).try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::{ReplayGainMode, Theme};
    use crate::util::log::Level;

    pub(super) fn measure(s: &str, _w: u16) -> i32 {
        s.chars().count() as i32 * 7
    }

    const AREA: Rect = Rect::new(204, 12, 504, 433);

    fn test_rows() -> Vec<Row> {
        vec![
            Row::title("Group"),
            Row::check(
                "Minimize to tray",
                |v| v.settings.general.minimize_to_tray,
                |v, on| v.settings.general.minimize_to_tray = on,
            ),
            Row::combo(
                "Theme:",
                &["System", "Light", "Dark"],
                |v, _| match v.settings.general.theme {
                    Theme::System => 0,
                    Theme::Light => 1,
                    Theme::Dark => 2,
                },
                |v, _, i| v.settings.general.theme = Theme::ALL[i.min(2)],
            ),
            Row::slider(
                "Preamp:",
                Slider {
                    min: -150,
                    max: 150,
                    step: 5,
                    page: 30,
                    get: |v| (v.settings.playback.rg_preamp_db * 10.0).round() as i32,
                    set: |v, x| v.settings.playback.rg_preamp_db = x as f32 / 10.0,
                    text: |_, x| format!("{x}"),
                },
            )
            .enabled_if(|v| v.settings.playback.replaygain != ReplayGainMode::Off),
            Row::line("Some text"),
            Row::buttons(&[
                ("Clear cache", PrefsCmd::ClearArtCache),
                ("Open data folder", PrefsCmd::OpenDataFolder),
            ]),
            Row::text(
                "Folder:",
                TextBox {
                    id: 900,
                    cue: "",
                    limit: 100,
                    width: 0,
                    unit: "",
                    button: Some(("Browse\u{2026}", PrefsCmd::PickLyricsFolder)),
                    get: |v| v.settings.lyrics.global_folder.clone(),
                    set: |v, s| v.settings.lyrics.global_folder = s.trim().to_string(),
                },
            ),
            Row::info("", |_, _, i| i.bit_perfect.clone()),
        ]
    }

    fn page() -> FormPage {
        let mut f = FormPage::new(test_rows());
        f.layout(&measure, AREA, 1.0);
        f
    }

    fn centre(r: Rect) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn focus_order_skips_titles_lines_and_disabled_rows() {
        let f = page();
        let mut v = default_values();
        let order = f.focus_order(&v);
        let t = |row, part| Target { row, part };
        assert_eq!(
            order,
            vec![
                t(1, 0),
                t(2, 0),
                t(3, 0),
                t(5, 0),
                t(5, 1),
                t(6, 0),
                t(6, 1)
            ]
        );
        v.settings.playback.replaygain = ReplayGainMode::Off;
        assert!(!f.focus_order(&v).contains(&t(3, 0)), "disabled slider");
        assert!(f.is_edit(t(6, 0)) && !f.is_edit(t(6, 1)));
        assert!(f.is_button(t(6, 1)) && f.is_button(t(5, 1)) && !f.is_button(t(2, 0)));
    }

    #[test]
    fn rows_are_spaced_by_the_metrics() {
        let f = page();
        // Title 20, gap 6, checkbox 22, gap 6, combo 22…
        assert_eq!(f.l[0].row, Rect::new(204, 12, 504, 20));
        assert_eq!(f.l[1].row.y, 38);
        assert_eq!(f.l[2].row.y, 66);
        assert_eq!(f.l[3].row.y, 94);
        // The label column: the longest label ("Preamp:", 7 × 7) + 12.
        assert_eq!(f.rect(2).x, 204 + 49 + 12);
        assert_eq!(f.rect(3).x, f.rect(2).x);
        assert_eq!(f.rect(2).w, COMBO_W);
        // Checkboxes and lines start at the left edge.
        assert_eq!(f.rect(1).x, 204);
        // Group gap before a title.
        let mut g = FormPage::new(vec![Row::title("A"), Row::line("x"), Row::title("B")]);
        g.layout(&measure, AREA, 1.0);
        assert_eq!(g.l[2].row.y, 12 + 20 + 6 + 20 + 18);
        assert_eq!(g.bottom(), g.l[2].row.bottom());
    }

    fn slider() -> Slider {
        Slider {
            min: -150,
            max: 150,
            step: 5,
            page: 30,
            get: |_| 0,
            set: |_, _| {},
            text: |_, x| x.to_string(),
        }
    }

    #[test]
    fn slider_steps_snap_and_clamp() {
        let s = slider();
        assert_eq!(s.key(0, VK_RIGHT), Some(5));
        assert_eq!(s.key(0, VK_UP), Some(5));
        assert_eq!(s.key(0, VK_LEFT), Some(-5));
        assert_eq!(s.key(0, VK_DOWN), Some(-5));
        assert_eq!(s.key(0, VK_PRIOR), Some(30));
        assert_eq!(s.key(0, VK_NEXT), Some(-30));
        assert_eq!(s.key(0, VK_HOME), Some(-150));
        assert_eq!(s.key(0, VK_END), Some(150));
        assert_eq!(s.key(0, 0x41), None);
        // Off-grid values move to their neighbours.
        assert_eq!(s.key(12, VK_RIGHT), Some(15));
        assert_eq!(s.key(12, VK_LEFT), Some(10));
        assert_eq!(s.key(-12, VK_RIGHT), Some(-10));
        assert_eq!(s.key(-12, VK_LEFT), Some(-15));
        // Clamped at the ends.
        assert_eq!(s.key(150, VK_RIGHT), Some(150));
        assert_eq!(s.key(-150, VK_LEFT), Some(-150));
        assert_eq!(s.key(140, VK_PRIOR), Some(150));
        assert_eq!(s.key(-140, VK_NEXT), Some(-150));
        assert_eq!(s.snap(13), 15);
        assert_eq!(s.snap(12), 10);
        assert_eq!(s.snap(400), 150);
        assert_eq!(s.at_frac(0.0), -150);
        assert_eq!(s.at_frac(1.0), 150);
        assert_eq!(s.at_frac(0.5), 0);
        assert!((s.frac(75) - 0.75).abs() < 1e-6);
    }

    #[test]
    fn slider_keys_change_the_working_copy() {
        let mut f = page();
        let mut v = default_values();
        let info = AppInfo::default();
        let t = Target::row(3);
        assert_eq!(
            f.key(t, VK_RIGHT, Mods::NONE, &mut v, &info),
            Some(Effect::Changed)
        );
        assert_eq!(v.settings.playback.rg_preamp_db, 0.5);
        assert_eq!(
            f.key(t, VK_END, Mods::NONE, &mut v, &info),
            Some(Effect::Changed)
        );
        assert_eq!(v.settings.playback.rg_preamp_db, 15.0);
        // At the end: used, nothing changes.
        assert_eq!(
            f.key(t, VK_RIGHT, Mods::NONE, &mut v, &info),
            Some(Effect::None)
        );
        // Ctrl / Alt combinations are not slider keys; a disabled slider takes none.
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        assert_eq!(f.key(t, VK_LEFT, ctrl, &mut v, &info), None);
        v.settings.playback.replaygain = ReplayGainMode::Off;
        assert_eq!(f.key(t, VK_LEFT, Mods::NONE, &mut v, &info), None);
        assert_eq!(v.settings.playback.rg_preamp_db, 15.0);
    }

    #[test]
    fn combo_index_maps_to_the_value() {
        let mut f = page();
        let mut v = default_values();
        let info = AppInfo::default();
        let t = Target::row(2);
        assert_eq!(f.combo_index(2, &v, &info), Some(0));
        assert_eq!(
            f.key(t, VK_DOWN, Mods::NONE, &mut v, &info),
            Some(Effect::Changed)
        );
        assert_eq!(v.settings.general.theme, Theme::Light);
        assert_eq!(
            f.key(t, VK_END, Mods::NONE, &mut v, &info),
            Some(Effect::Changed)
        );
        assert_eq!(v.settings.general.theme, Theme::Dark);
        assert_eq!(
            f.key(t, VK_DOWN, Mods::NONE, &mut v, &info),
            Some(Effect::None)
        );
        assert_eq!(
            f.key(t, VK_HOME, Mods::NONE, &mut v, &info),
            Some(Effect::Changed)
        );
        assert_eq!(v.settings.general.theme, Theme::System);
        // Type-ahead.
        assert_eq!(f.char(t, 'd', &mut v, &info), Effect::Changed);
        assert_eq!(v.settings.general.theme, Theme::Dark);
        assert_eq!(f.char(t, 'x', &mut v, &info), Effect::None);
        // F4, Alt+Down and Space open the list; picking an entry sets it.
        let alt = Mods {
            alt: true,
            ..Mods::NONE
        };
        let open = Effect::OpenCombo {
            row: 2,
            keyboard: true,
        };
        assert_eq!(
            f.key(t, VK_F4, Mods::NONE, &mut v, &info),
            Some(open.clone())
        );
        assert_eq!(f.key(t, VK_DOWN, alt, &mut v, &info), Some(open.clone()));
        assert_eq!(f.press(t, &mut v), open);
        assert_eq!(f.choose(2, 1, &mut v, &info), Effect::Changed);
        assert_eq!(v.settings.general.theme, Theme::Light);
        assert_eq!(f.choose(2, 1, &mut v, &info), Effect::None);
        assert_eq!(f.choose(2, 9, &mut v, &info), Effect::None);
        let menu = f.combo_menu(2, &v, &info).expect("menu");
        assert_eq!(menu.items.len(), 3);
        assert_eq!(menu.items[1].check, crate::ui::menu::Check::Checked);
        assert_eq!(
            menu.items[2].action,
            crate::ui::menu::Action::Cmd(Cmd::PrefsChoice(2))
        );
    }

    #[test]
    fn combo_steps() {
        assert_eq!(combo_step(1, 3, VK_UP), Some(0));
        assert_eq!(combo_step(0, 3, VK_UP), Some(0));
        assert_eq!(combo_step(1, 3, VK_RIGHT), Some(2));
        assert_eq!(combo_step(2, 3, VK_DOWN), Some(2));
        assert_eq!(combo_step(1, 3, VK_END), Some(2));
        assert_eq!(combo_step(1, 3, VK_PRIOR), Some(0));
        assert_eq!(combo_step(7, 3, VK_UP), Some(1));
        assert_eq!(combo_step(1, 3, VK_F4), None);
        assert_eq!(combo_step(0, 0, VK_DOWN), None);
        assert_eq!(
            type_ahead(&["Auto", "English", "T\u{fc}rk\u{e7}e"], Some(0), 't'),
            Some(2)
        );
        assert_eq!(
            type_ahead(&["Off", "Track", "Album"], Some(1), 't'),
            Some(1)
        );
        assert_eq!(type_ahead(&["Off", "Track"], None, ' '), None);
    }

    #[test]
    fn checkbox_space_and_click_toggle() {
        let mut f = page();
        let mut v = default_values();
        assert_eq!(f.press(Target::row(1), &mut v), Effect::Changed);
        assert!(v.settings.general.minimize_to_tray);
        let (x, y) = centre(f.rect(1));
        let r = f.mouse_down(x, y, &mut v, 1.0);
        assert_eq!(r, Some((Target::row(1), Effect::Changed, false)));
        assert!(!v.settings.general.minimize_to_tray);
        // Right of the label: nothing.
        let far = f.rect(1).right() + 20;
        assert_eq!(f.mouse_down(far, y, &mut v, 1.0), None);
        // Hover on the checkbox, none on the title.
        assert!(f.hover_at(x, y, &v));
        assert_eq!(f.hover, Some(Target::row(1)));
        assert!(f.hover_at(210, 20, &v));
        assert_eq!(f.hover, None);
    }

    #[test]
    fn slider_click_and_drag_set_the_value() {
        let mut f = page();
        let mut v = default_values();
        let hit = f.rect(3);
        let (_, y) = centre(hit);
        let r = f.mouse_down(hit.right() - 1, y, &mut v, 1.0);
        assert_eq!(r, Some((Target::row(3), Effect::Changed, true)));
        assert_eq!(v.settings.playback.rg_preamp_db, 15.0);
        assert!(f.dragging());
        assert_eq!(f.drag_to(hit.x, &mut v, 1.0), Effect::Changed);
        assert_eq!(v.settings.playback.rg_preamp_db, -15.0);
        assert_eq!(f.drag_to(hit.x - 50, &mut v, 1.0), Effect::None);
        assert_eq!(f.mouse_up(hit.x, y, &mut v), Effect::Redraw);
        assert!(!f.dragging());
        // Disabled: clicks do nothing.
        v.settings.playback.replaygain = ReplayGainMode::Off;
        assert_eq!(f.mouse_down(hit.right() - 1, y, &mut v, 1.0), None);
        assert_eq!(v.settings.playback.rg_preamp_db, -15.0);
    }

    #[test]
    fn wheel_steps_the_slider_under_the_mouse_or_the_focused_one() {
        let mut f = page();
        let mut v = default_values();
        let (x, y) = centre(f.rect(3));
        assert_eq!(f.wheel(120, x, y, None, &mut v), Effect::Changed);
        assert_eq!(v.settings.playback.rg_preamp_db, 0.5);
        // Half notches add up.
        assert_eq!(f.wheel(-60, x, y, None, &mut v), Effect::None);
        assert_eq!(f.wheel(-60, x, y, None, &mut v), Effect::Changed);
        assert_eq!(v.settings.playback.rg_preamp_db, 0.0);
        // Elsewhere: the focused slider, else nothing.
        let (cx, cy) = centre(f.rect(1));
        assert_eq!(
            f.wheel(-240, cx, cy, Some(Target::row(3)), &mut v),
            Effect::Changed
        );
        assert_eq!(v.settings.playback.rg_preamp_db, -1.0);
        assert_eq!(
            f.wheel(120, cx, cy, Some(Target::row(1)), &mut v),
            Effect::None
        );
    }

    #[test]
    fn buttons_act_on_release_over_the_same_button() {
        let mut f = page();
        let mut v = default_values();
        let b = f.button_rect(Target { row: 5, part: 1 }).expect("button");
        let (x, y) = centre(b);
        let r = f.mouse_down(x, y, &mut v, 1.0);
        assert_eq!(r, Some((Target { row: 5, part: 1 }, Effect::Redraw, true)));
        assert_eq!(
            f.mouse_up(x, y, &mut v),
            Effect::Command(PrefsCmd::OpenDataFolder)
        );
        // Released elsewhere: nothing.
        f.mouse_down(x, y, &mut v, 1.0);
        assert_eq!(f.mouse_up(x, y + 100, &mut v), Effect::Redraw);
        // Space on a button, and on a text box's button.
        assert_eq!(
            f.press(Target { row: 5, part: 0 }, &mut v),
            Effect::Command(PrefsCmd::ClearArtCache)
        );
        assert_eq!(
            f.press(Target { row: 6, part: 1 }, &mut v),
            Effect::Command(PrefsCmd::PickLyricsFolder)
        );
        assert_eq!(f.press(Target::row(6), &mut v), Effect::None);
        // The text box's button sits after the box; a click in the box focuses it.
        let tb = f.button_rect(Target { row: 6, part: 1 }).expect("browse");
        assert!(tb.x > f.rect(6).right());
        let (ex, ey) = centre(f.rect(6));
        assert_eq!(
            f.mouse_down(ex, ey, &mut v, 1.0),
            Some((Target::row(6), Effect::Redraw, false))
        );
    }

    #[test]
    fn text_edits_change_the_working_copy() {
        let f = page();
        let mut v = default_values();
        assert!(f.edit_text(6, "  D:\\Lyrics ", &mut v));
        assert_eq!(v.settings.lyrics.global_folder, "D:\\Lyrics");
        assert!(!f.edit_text(6, "D:\\Lyrics", &mut v));
        assert_eq!(f.edit_row(900), Some(6));
        assert_eq!(f.edit_row(901), None);
    }

    #[test]
    fn disabled_rows_ignore_input() {
        let mut f = page();
        let mut v = default_values();
        v.settings.playback.replaygain = ReplayGainMode::Off;
        let t = Target::row(3);
        assert_eq!(f.press(t, &mut v), Effect::None);
        let (x, y) = centre(f.rect(3));
        assert!(!f.hover_at(x, y, &v));
        assert_eq!(f.wheel(120, x, y, Some(t), &mut v), Effect::None);
        assert_eq!(v.settings.playback.rg_preamp_db, 0.0);
        // Enabled again once ReplayGain is on.
        v.settings.playback.replaygain = ReplayGainMode::Track;
        assert_eq!(f.press(t, &mut v), Effect::None, "sliders take no Space");
        assert_eq!(f.wheel(120, x, y, Some(t), &mut v), Effect::Changed);
    }

    #[test]
    fn apply_saves_exactly_the_edited_values() {
        let mut w = Working::new(default_values());
        assert!(!w.is_dirty());
        assert_eq!(w.take_save(), None);
        w.values.settings.playback.crossfade_s = 2.5;
        w.values.log_level = Level::Debug;
        assert!(w.is_dirty());
        let saved = w.take_save().expect("dirty");
        let mut expected = default_values();
        expected.settings.playback.crossfade_s = 2.5;
        expected.log_level = Level::Debug;
        assert_eq!(saved, expected);
        assert!(!w.is_dirty());
        assert_eq!(w.take_save(), None);
        // Editing back to the saved value is not a change.
        w.values.settings.playback.crossfade_s = 0.0;
        assert!(w.is_dirty());
        w.values.settings.playback.crossfade_s = 2.5;
        assert!(!w.is_dirty());
    }

    #[test]
    fn integrations_values_reach_both_copies() {
        let mut w = Working::new(default_values());
        w.values.settings.art.online = false;
        let v = super::super::prefs_integrations::Values {
            lastfm_enabled: true,
            lb_enabled: true,
            lb_token: " token ".into(),
            discord_enabled: true,
            discord_client_id: "123".into(),
        };
        w.set_integrations(&v);
        let saved = w.take_save().expect("dirty");
        assert!(saved.settings.lastfm.enabled && saved.settings.discord.enabled);
        assert_eq!(saved.settings.listenbrainz.token, "token");
        assert_eq!(saved.settings.discord.client_id, "123");
        assert!(!saved.settings.art.online);
    }

    #[test]
    fn new_values_keep_the_unsaved_edits() {
        let mut w = Working::new(default_values());
        // No edits: the new values replace both copies.
        let mut app = default_values();
        app.settings.playback.volume_db = -10.0;
        w.rebase(app.clone());
        assert_eq!(w.values, app);
        assert!(!w.is_dirty());
        // Edits stay; what changed elsewhere comes in.
        w.values.settings.playback.crossfade_s = 3.0;
        w.values.settings.general.theme = Theme::Dark;
        let mut app2 = app.clone();
        app2.settings.playback.volume_db = -20.0;
        app2.settings.general.theme = Theme::Light;
        app2.settings
            .shortcuts
            .keys
            .insert("Ctrl+O".into(), "file.open".into());
        app2.log_level = Level::Warn;
        w.rebase(app2.clone());
        assert_eq!(w.saved, app2);
        assert_eq!(w.values.settings.playback.volume_db, -20.0);
        assert_eq!(w.values.settings.playback.crossfade_s, 3.0);
        assert_eq!(
            w.values.settings.general.theme,
            Theme::Dark,
            "the edit wins"
        );
        assert_eq!(w.values.settings.shortcuts, app2.settings.shortcuts);
        assert_eq!(w.values.log_level, Level::Warn);
        let mut expected = app2.clone();
        expected.settings.playback.crossfade_s = 3.0;
        expected.settings.general.theme = Theme::Dark;
        assert_eq!(w.values, expected);
    }

    #[test]
    fn merge_handles_removed_keys() {
        let base = default_values();
        let mut edited = base.clone();
        let mut current = base.clone();
        current
            .settings
            .shortcuts
            .keys
            .insert("Ctrl+K".into(), "help.about".into());
        edited
            .settings
            .shortcuts
            .global
            .push("Ctrl+Alt+P:playback.playpause".into());
        let m = merge_edits(&current, &base, &edited);
        assert_eq!(m.settings.shortcuts.keys, current.settings.shortcuts.keys);
        assert_eq!(
            m.settings.shortcuts.global,
            edited.settings.shortcuts.global
        );
        // Removed in the edit: removed in the result.
        let m2 = merge_edits(&m, &m, &base);
        assert_eq!(m2, base);
    }
}
