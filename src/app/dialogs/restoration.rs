//! Vinyl restoration (Faz 48): click and hum removal in one fixed window
//! (440×392 at 96 DPI), opened by Configure… in the DSP Manager on either effect
//! (the keyboard starts in that effect's section).
//!
//! * **Click removal**: Remove clicks (the effect's switch: switching it on puts
//!   it back into the chain at its usual place, the front), Sensitivity 0–100 %,
//!   Also remove crackle, Output clicks only.
//! * **Hum removal**: Remove mains hum, Mains frequency (Auto · 50 Hz · 60 Hz;
//!   with Auto the frequency the latest detection found is shown beside it),
//!   Harmonics 1–10, Notch Q 5–100 (a logarithmic slider), Rumble filter and its
//!   cutoff 10–60 Hz.
//! * Each section's Reset brings its defaults back (its switch stays); Close.
//!
//! The controls of a switched-off effect are dimmed and take no input. Every
//! change is heard at once ([`Action::RestorationChanged`]); the application
//! saves the settings when the window closes.
//!
//! Keys: Tab / Shift+Tab move the focus, Space toggles or presses, the arrows,
//! PgUp / PgDn, Home / End move a slider or the mains choice, Space, F4 or
//! Alt+Down open the mains list, Enter and Esc close the window.

use super::{Action, Buttons, DialogMenu, DialogWin, Env};
use crate::app::commands::Cmd;
use crate::audio::dsp::declick::{self, DeclickSettings};
use crate::audio::dsp::dehum::{self, DehumSettings, Mains};
use crate::config::settings::DspSettings;
use crate::geom::{px, Rect};
use crate::i18n::{self, format, text_in, Lang};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, Mods, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::layout::slider_frac_at;
use crate::ui::menu::{Item, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{
    self, CheckLook, ComboLook, SliderLook, ThumbState, BUTTON_GAP, BUTTON_H, CHECK_BOX, CHECK_ROW,
};

/// Client size at 96 DPI (not resizable).
pub const CLIENT: (i32, i32) = (440, 392);
const PAD: i32 = 12;
/// The settings under an effect's switch are indented this much.
const INDENT: i32 = 20;
const ROW_GAP: i32 = 4;
const SECTION_GAP: i32 = 18;
const SLIDER_H: i32 = 22;
const COMBO_W: i32 = 120;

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

/// Buttons: Reset (clicks), Reset (hum), Close.
const RESET_CLICKS: usize = 0;
const RESET_HUM: usize = 1;
const CLOSE: usize = 2;
const BUTTONS: usize = 3;

fn button_labels() -> [&'static str; BUTTONS] {
    button_labels_in(i18n::lang())
}

fn button_labels_in(lang: Lang) -> [&'static str; BUTTONS] {
    [
        "dialog.restoration.reset",
        "dialog.restoration.reset",
        "dialog.restoration.close",
    ]
    .map(|k| text_in(lang, k))
}

/// What the window edits: `[dsp]` `declick_*` and `dehum_*`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RestorationState {
    pub declick: DeclickSettings,
    pub dehum: DehumSettings,
}

impl RestorationState {
    pub fn from_settings(d: &DspSettings) -> RestorationState {
        RestorationState {
            declick: d.declick(),
            dehum: d.dehum(),
        }
    }

    /// The click settings' defaults, the switch kept.
    fn reset_clicks(&mut self) -> bool {
        let fresh = DeclickSettings {
            enabled: self.declick.enabled,
            ..DeclickSettings::default()
        };
        std::mem::replace(&mut self.declick, fresh) != fresh
    }

    /// The hum settings' defaults, the switch kept.
    fn reset_hum(&mut self) -> bool {
        let fresh = DehumSettings {
            enabled: self.dehum.enabled,
            ..DehumSettings::default()
        };
        std::mem::replace(&mut self.dehum, fresh) != fresh
    }

    /// `c` takes input: the switches always, the rest while their effect (and,
    /// for the cutoff, the rumble filter) is on.
    fn enabled(&self, c: Ctl) -> bool {
        match c {
            Ctl::Sensitivity | Ctl::Crackle | Ctl::ClicksOnly => self.declick.enabled,
            Ctl::Mains | Ctl::Harmonics | Ctl::Q | Ctl::Rumble => self.dehum.enabled,
            Ctl::Cutoff => self.dehum.enabled && self.dehum.rumble,
            Ctl::ClickOn | Ctl::HumOn | Ctl::Button(_) => true,
        }
    }

    /// Flips a checkbox; false for another control.
    fn toggle(&mut self, c: Ctl) -> bool {
        let flag = match c {
            Ctl::ClickOn => &mut self.declick.enabled,
            Ctl::Crackle => &mut self.declick.crackle,
            Ctl::ClicksOnly => &mut self.declick.clicks_only,
            Ctl::HumOn => &mut self.dehum.enabled,
            Ctl::Rumble => &mut self.dehum.rumble,
            _ => return false,
        };
        *flag = !*flag;
        true
    }

    fn checked(&self, c: Ctl) -> bool {
        match c {
            Ctl::ClickOn => self.declick.enabled,
            Ctl::Crackle => self.declick.crackle,
            Ctl::ClicksOnly => self.declick.clicks_only,
            Ctl::HumOn => self.dehum.enabled,
            Ctl::Rumble => self.dehum.rumble,
            _ => false,
        }
    }

    /// Takes `mains`; true if it changed.
    fn set_mains(&mut self, mains: Mains) -> bool {
        std::mem::replace(&mut self.dehum.mains, mains) != mains
    }
}

/// Which section Configure… asked for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Section {
    Clicks,
    Hum,
}

/// The window's controls, in tab order (see [`ORDER`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Ctl {
    ClickOn,
    Sensitivity,
    Crackle,
    ClicksOnly,
    HumOn,
    Mains,
    Harmonics,
    Q,
    Rumble,
    Cutoff,
    Button(usize),
}

impl Ctl {
    /// The control belongs to the click section.
    fn in_clicks(self) -> bool {
        matches!(
            self,
            Ctl::ClickOn
                | Ctl::Sensitivity
                | Ctl::Crackle
                | Ctl::ClicksOnly
                | Ctl::Button(RESET_CLICKS)
        )
    }
}

/// Tab order: each section top to bottom, its Reset last; Close.
const ORDER: [Ctl; 13] = [
    Ctl::ClickOn,
    Ctl::Sensitivity,
    Ctl::Crackle,
    Ctl::ClicksOnly,
    Ctl::Button(RESET_CLICKS),
    Ctl::HumOn,
    Ctl::Mains,
    Ctl::Harmonics,
    Ctl::Q,
    Ctl::Rumble,
    Ctl::Cutoff,
    Ctl::Button(RESET_HUM),
    Ctl::Button(CLOSE),
];

/// The sliders: their range, steps and value texts.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Slider {
    Sensitivity,
    Harmonics,
    Q,
    Cutoff,
}

impl Slider {
    fn of(c: Ctl) -> Option<Slider> {
        match c {
            Ctl::Sensitivity => Some(Slider::Sensitivity),
            Ctl::Harmonics => Some(Slider::Harmonics),
            Ctl::Q => Some(Slider::Q),
            Ctl::Cutoff => Some(Slider::Cutoff),
            _ => None,
        }
    }

    fn ctl(self) -> Ctl {
        match self {
            Slider::Sensitivity => Ctl::Sensitivity,
            Slider::Harmonics => Ctl::Harmonics,
            Slider::Q => Ctl::Q,
            Slider::Cutoff => Ctl::Cutoff,
        }
    }

    /// (min, max) in whole units.
    fn range(self) -> (i32, i32) {
        match self {
            Slider::Sensitivity => (
                declick::MIN_SENSITIVITY as i32,
                declick::MAX_SENSITIVITY as i32,
            ),
            Slider::Harmonics => (dehum::MIN_HARMONICS as i32, dehum::MAX_HARMONICS as i32),
            Slider::Q => (dehum::MIN_Q as i32, dehum::MAX_Q as i32),
            Slider::Cutoff => (dehum::MIN_RUMBLE_HZ as i32, dehum::MAX_RUMBLE_HZ as i32),
        }
    }

    /// PgUp / PgDn step.
    fn page(self) -> i32 {
        match self {
            Slider::Sensitivity | Slider::Q => 10,
            Slider::Harmonics => 3,
            Slider::Cutoff => 5,
        }
    }

    /// The value in whole units.
    fn get(self, s: &RestorationState) -> i32 {
        match self {
            Slider::Sensitivity => s.declick.sensitivity as i32,
            Slider::Harmonics => s.dehum.harmonics as i32,
            Slider::Q => s.dehum.q.round() as i32,
            Slider::Cutoff => s.dehum.rumble_hz.round() as i32,
        }
    }

    /// Takes `v` (clamped); true if it changed.
    fn set(self, s: &mut RestorationState, v: i32) -> bool {
        let (lo, hi) = self.range();
        let v = v.clamp(lo, hi);
        if v == self.get(s) && self.exact(s) {
            return false;
        }
        match self {
            Slider::Sensitivity => s.declick.sensitivity = v as u32,
            Slider::Harmonics => s.dehum.harmonics = v as u32,
            Slider::Q => s.dehum.q = v as f32,
            Slider::Cutoff => s.dehum.rumble_hz = v as f32,
        }
        true
    }

    /// The stored value is on the slider's grid (a hand-written `dehum_q = 22.5`
    /// is not, until the slider moves).
    fn exact(self, s: &RestorationState) -> bool {
        match self {
            Slider::Q => s.dehum.q.fract() == 0.0,
            Slider::Cutoff => s.dehum.rumble_hz.fract() == 0.0,
            _ => true,
        }
    }

    /// 0–1 along the track (the Q logarithmically: 5, 10, 20, 50 and 100 spread
    /// evenly enough to set).
    fn frac(self, s: &RestorationState) -> f32 {
        let (lo, hi) = self.range();
        match self {
            Slider::Q => {
                let q = s.dehum.q.clamp(dehum::MIN_Q, dehum::MAX_Q);
                (q / dehum::MIN_Q).ln() / (dehum::MAX_Q / dehum::MIN_Q).ln()
            }
            _ => (self.get(s) - lo) as f32 / (hi - lo).max(1) as f32,
        }
    }

    /// The value at `f` along the track.
    fn at(self, f: f32) -> i32 {
        let (lo, hi) = self.range();
        let f = f.clamp(0.0, 1.0);
        match self {
            Slider::Q => (dehum::MIN_Q * (dehum::MAX_Q / dehum::MIN_Q).powf(f)).round() as i32,
            _ => lo + (f * (hi - lo) as f32).round() as i32,
        }
    }

    fn text(self, lang: Lang, s: &RestorationState) -> String {
        let v = self.get(s);
        match self {
            Slider::Sensitivity => {
                format(text_in(lang, "dialog.restoration.percent"), &[("n", &v)])
            }
            Slider::Harmonics | Slider::Q => v.to_string(),
            Slider::Cutoff => format(text_in(lang, "dialog.restoration.hz"), &[("value", &v)]),
        }
    }
}

/// The mains choice as shown in its combo.
fn mains_text(lang: Lang, m: Mains) -> String {
    match m.hz() {
        None => text_in(lang, "dialog.restoration.mains_auto").to_string(),
        Some(hz) => format(text_in(lang, "dialog.restoration.mains_hz"), &[("hz", &hz)]),
    }
}

/// Beside the combo with Auto: what the latest detection found.
fn detected_text(lang: Lang, found: Option<u32>) -> String {
    match found {
        Some(hz) => format(text_in(lang, "dialog.restoration.detected"), &[("hz", &hz)]),
        None => text_in(lang, "dialog.restoration.not_detected").to_string(),
    }
}

/// Text widths the layout follows (device pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Widths {
    buttons: [i32; BUTTONS],
    label: i32,
    value: i32,
    combo: i32,
    click_on: i32,
    crackle: i32,
    clicks_only: i32,
    hum_on: i32,
    rumble: i32,
}

impl Widths {
    fn measure(gfx: &Gfx, s: f32) -> Widths {
        Widths::measure_in(gfx, s, i18n::lang())
    }

    fn measure_in(gfx: &Gfx, s: f32, lang: Lang) -> Widths {
        let m = |t: &str| gfx.measure(t, crate::ui::draw::font(s, W_REGULAR)).ceil() as i32;
        let tx = |k: &'static str| text_in(lang, k);
        // As `controls::draw_checkbox` lays the box and its label out.
        let check = |k: &'static str| px(CHECK_BOX, s) + px(6, s) + m(tx(k)) + px(2, s);
        let full = RestorationState {
            declick: DeclickSettings {
                sensitivity: declick::MAX_SENSITIVITY,
                ..DeclickSettings::default()
            },
            dehum: DehumSettings {
                q: dehum::MAX_Q,
                harmonics: dehum::MAX_HARMONICS,
                rumble_hz: dehum::MAX_RUMBLE_HZ,
                ..DehumSettings::default()
            },
        };
        let value = [
            Slider::Sensitivity,
            Slider::Harmonics,
            Slider::Q,
            Slider::Cutoff,
        ]
        .iter()
        .map(|sl| m(&sl.text(lang, &full)))
        .max()
        .unwrap_or(0);
        let combo = Mains::ALL
            .iter()
            .map(|v| m(&mains_text(lang, *v)))
            .max()
            .unwrap_or(0)
            + px(6 + 16 + 3 + 6, s);
        Widths {
            buttons: button_labels_in(lang).map(|b| controls::button_width(gfx, b, s)),
            label: [
                "dialog.restoration.sensitivity",
                "dialog.restoration.mains",
                "dialog.restoration.harmonics",
                "dialog.restoration.q",
                "dialog.restoration.cutoff",
            ]
            .into_iter()
            .map(|k| m(tx(k)))
            .max()
            .unwrap_or(0),
            value: value.max(px(40, s)),
            combo,
            click_on: check("dialog.restoration.clicks_on"),
            crackle: check("dialog.restoration.crackle"),
            clicks_only: check("dialog.restoration.clicks_only"),
            hum_on: check("dialog.restoration.hum_on"),
            rumble: check("dialog.restoration.rumble"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Layout {
    click_title: Rect,
    click_on: Rect,
    sens_label: Rect,
    sens: Rect,
    sens_value: Rect,
    crackle: Rect,
    clicks_only: Rect,
    separator: Rect,
    hum_title: Rect,
    hum_on: Rect,
    mains_label: Rect,
    mains: Rect,
    mains_info: Rect,
    harm_label: Rect,
    harm: Rect,
    harm_value: Rect,
    q_label: Rect,
    q: Rect,
    q_value: Rect,
    rumble: Rect,
    cutoff_label: Rect,
    cutoff: Rect,
    cutoff_value: Rect,
    buttons: [Rect; BUTTONS],
    /// The lowest control above the Close row.
    content_bottom: i32,
}

impl Layout {
    /// The rectangle of `c` (where a click lands; a slider's hit area).
    fn rect(&self, c: Ctl) -> Rect {
        match c {
            Ctl::ClickOn => self.click_on,
            Ctl::Sensitivity => self.sens,
            Ctl::Crackle => self.crackle,
            Ctl::ClicksOnly => self.clicks_only,
            Ctl::HumOn => self.hum_on,
            Ctl::Mains => self.mains,
            Ctl::Harmonics => self.harm,
            Ctl::Q => self.q,
            Ctl::Rumble => self.rumble,
            Ctl::Cutoff => self.cutoff,
            Ctl::Button(i) => self.buttons.get(i).copied().unwrap_or_default(),
        }
    }
}

fn compute_layout(s: f32, w: &Widths) -> Layout {
    let (cw, ch) = (px(CLIENT.0, s), px(CLIENT.1, s));
    let (pad, gap, bh) = (px(PAD, s), px(ROW_GAP, s), px(BUTTON_H, s));
    let (check_h, sh) = (px(CHECK_ROW, s), px(SLIDER_H, s));
    let inner = cw - 2 * pad;
    let lx = pad + px(INDENT, s);
    let sx = lx + w.label + px(12, s);
    let vx = cw - pad - w.value;
    let slider = |y: i32| Rect::new(sx, y, (vx - px(12, s) - sx).max(0), sh);
    let check = |x: i32, y: i32, width: i32| Rect::new(x, y, width.min(cw - pad - x), check_h);
    let mut l = Layout::default();
    let mut y = pad;
    // Click removal.
    l.buttons[RESET_CLICKS] = Rect::new(
        cw - pad - w.buttons[RESET_CLICKS],
        y,
        w.buttons[RESET_CLICKS],
        bh,
    );
    l.click_title = Rect::new(
        pad,
        y,
        inner - w.buttons[RESET_CLICKS] - px(BUTTON_GAP, s),
        bh,
    );
    y += bh + gap;
    l.click_on = check(pad, y, w.click_on);
    y += check_h + gap;
    l.sens_label = Rect::new(lx, y, w.label, sh);
    l.sens = slider(y);
    l.sens_value = Rect::new(vx, y, w.value, sh);
    y += sh + gap;
    l.crackle = check(lx, y, w.crackle);
    y += check_h;
    l.clicks_only = check(lx, y, w.clicks_only);
    y += check_h;
    // The line between the sections.
    let half = px(SECTION_GAP, s) / 2;
    l.separator = Rect::new(pad, y + half, inner, px(1, s).max(1));
    y += 2 * half;
    // Hum removal.
    l.buttons[RESET_HUM] = Rect::new(cw - pad - w.buttons[RESET_HUM], y, w.buttons[RESET_HUM], bh);
    l.hum_title = Rect::new(pad, y, inner - w.buttons[RESET_HUM] - px(BUTTON_GAP, s), bh);
    y += bh + gap;
    l.hum_on = check(pad, y, w.hum_on);
    y += check_h + gap;
    l.mains_label = Rect::new(lx, y, w.label, bh);
    l.mains = Rect::new(sx, y, px(COMBO_W, s).max(w.combo), bh);
    let ix = l.mains.right() + px(10, s);
    l.mains_info = Rect::new(ix, y, (cw - pad - ix).max(0), bh);
    y += bh + gap + px(2, s);
    l.harm_label = Rect::new(lx, y, w.label, sh);
    l.harm = slider(y);
    l.harm_value = Rect::new(vx, y, w.value, sh);
    y += sh + gap;
    l.q_label = Rect::new(lx, y, w.label, sh);
    l.q = slider(y);
    l.q_value = Rect::new(vx, y, w.value, sh);
    y += sh + gap;
    l.rumble = check(lx, y, w.rumble);
    y += check_h + gap;
    l.cutoff_label = Rect::new(lx, y, w.label, sh);
    l.cutoff = slider(y);
    l.cutoff_value = Rect::new(vx, y, w.value, sh);
    y += sh;
    l.content_bottom = y;
    l.buttons[CLOSE] = Rect::new(
        cw - pad - w.buttons[CLOSE],
        ch - pad - bh,
        w.buttons[CLOSE],
        bh,
    );
    l
}

pub struct RestorationDialog {
    pub d: DialogWin,
    s: RestorationState,
    buttons: Buttons,
    focus: Ctl,
    cues: bool,
    hot: Option<Ctl>,
    drag: Option<Slider>,
    wheel: i32,
    menu: Option<DialogMenu>,
    /// The detection shown (to repaint when it changes).
    shown: Option<u32>,
    l: Layout,
}

impl RestorationDialog {
    /// Opens the window at `state` with the keyboard in `section`.
    pub fn open(
        owner: WindowId,
        env: &Env,
        state: RestorationState,
        section: Section,
    ) -> Option<RestorationDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.restoration.title"),
            CLIENT,
            CLIENT,
            false,
            env.t,
        )?;
        let mut dlg = RestorationDialog {
            d,
            s: state,
            buttons: Buttons::new(&button_labels(), Some(CLOSE)),
            focus: Ctl::ClickOn,
            cues: false,
            hot: None,
            drag: None,
            wheel: 0,
            menu: None,
            shown: dehum::last_detected(),
            l: Layout::default(),
        };
        dlg.show_section(section);
        dlg.layout(env);
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The mains list, while open.
    pub fn popup(&self) -> Option<WindowId> {
        self.menu.as_ref().map(|m| m.win())
    }

    pub fn paint_popup(&mut self, env: &Env) {
        if let Some(m) = self.menu.as_mut() {
            m.paint(env);
        }
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    /// Configure… asked for `section`: the keyboard goes to its switch.
    pub fn show_section(&mut self, section: Section) {
        self.focus = match section {
            Section::Clicks => Ctl::ClickOn,
            Section::Hum => Ctl::HumOn,
        };
        self.d.win.invalidate();
    }

    /// The settings changed elsewhere (DSP Manager, a reloaded `config.toml`).
    pub fn set_state(&mut self, state: RestorationState) {
        if state != self.s {
            self.s = state;
            self.fix_focus();
            self.d.win.invalidate();
        }
    }

    /// Repaints when the mains detection found something new (called from the
    /// application's timer).
    pub fn poll(&mut self) {
        let now = dehum::last_detected();
        if now != self.shown {
            self.shown = now;
            self.d.win.invalidate();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        if let Some(m) = &self.menu {
            m.win().invalidate();
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the title and the layout, which
    /// follows the texts. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.restoration.title"));
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let w = Widths::measure(env.gfx, s);
        self.l = compute_layout(s, &w);
        self.buttons.labels = button_labels().to_vec();
        self.buttons.rects = self.l.buttons.to_vec();
        self.d.win.invalidate();
    }

    fn changed(&mut self, out: &mut Vec<Action>) {
        self.fix_focus();
        out.push(Action::RestorationChanged(self.s));
        self.d.win.invalidate();
    }

    /// A control that was switched off gives the focus to its section's switch.
    fn fix_focus(&mut self) {
        if !self.s.enabled(self.focus) {
            self.focus = if self.focus.in_clicks() {
                Ctl::ClickOn
            } else {
                Ctl::HumOn
            };
        }
    }

    fn press(&mut self, b: usize, out: &mut Vec<Action>) {
        match b {
            RESET_CLICKS => {
                if self.s.reset_clicks() {
                    self.changed(out);
                }
            }
            RESET_HUM => {
                if self.s.reset_hum() {
                    self.changed(out);
                }
            }
            _ => out.push(Action::Close),
        }
    }

    fn toggle(&mut self, c: Ctl, out: &mut Vec<Action>) {
        if self.s.enabled(c) && self.s.toggle(c) {
            self.changed(out);
        }
    }

    fn set_slider(&mut self, sl: Slider, v: i32, out: &mut Vec<Action>) {
        if self.s.enabled(sl.ctl()) && sl.set(&mut self.s, v) {
            self.changed(out);
        }
    }

    fn step_slider(&mut self, sl: Slider, steps: i32, out: &mut Vec<Action>) {
        let v = sl.get(&self.s) + steps;
        self.set_slider(sl, v, out);
    }

    fn drag_to(&mut self, sl: Slider, x: i32, out: &mut Vec<Action>) {
        let f = slider_frac_at(self.l.rect(sl.ctl()), x, self.d.scale);
        self.set_slider(sl, sl.at(f), out);
    }

    /// The next (or previous) mains choice.
    fn step_mains(&mut self, by: i32, out: &mut Vec<Action>) {
        let all = Mains::ALL;
        let i = all
            .iter()
            .position(|m| *m == self.s.dehum.mains)
            .unwrap_or(0) as i32;
        let j = (i + by).clamp(0, all.len() as i32 - 1) as usize;
        if self.s.enabled(Ctl::Mains) && self.s.set_mains(all[j]) {
            self.changed(out);
        }
    }

    fn mains_menu(&self) -> Menu {
        let lang = i18n::lang();
        Menu::new(
            Mains::ALL
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    Item::cmd(&mains_text(lang, *m), Cmd::DspChoice(i as u16))
                        .checked(*m == self.s.dehum.mains)
                })
                .collect(),
        )
    }

    fn open_menu(&mut self, env: &Env, keyboard: bool) {
        if self.menu.is_some() || !self.s.enabled(Ctl::Mains) {
            return;
        }
        self.menu = DialogMenu::open(
            self.d.win,
            self.mains_menu(),
            self.l.mains,
            keyboard,
            env,
            self.d.scale,
        );
        if keyboard {
            let hot = Mains::ALL.iter().position(|m| *m == self.s.dehum.mains);
            if let Some(level) = self.menu.as_mut().and_then(|m| m.stack.levels.first_mut()) {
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

    /// Tab order over the controls that take input.
    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let usable: Vec<Ctl> = ORDER.into_iter().filter(|c| self.s.enabled(*c)).collect();
        let n = usable.len();
        let cur = usable.iter().position(|c| *c == self.focus).unwrap_or(0);
        self.focus = usable[if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        }];
        self.d.win.invalidate();
    }

    fn ctl_at(&self, x: i32, y: i32) -> Option<Ctl> {
        ORDER
            .into_iter()
            .filter(|c| !matches!(c, Ctl::Button(_)))
            .find(|c| self.l.rect(*c).contains(x, y))
    }

    fn key(&mut self, env: &Env, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        if mods.alt && !(vk == VK_DOWN && self.focus == Ctl::Mains) {
            return false;
        }
        match vk {
            VK_TAB => {
                self.next_focus(mods.shift);
                return true;
            }
            VK_ESCAPE => {
                out.push(Action::Close);
                return true;
            }
            _ => {}
        }
        let nav = matches!(
            vk,
            VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
        );
        if nav || vk == VK_SPACE {
            self.cues = true;
        }
        if let Some(sl) = Slider::of(self.focus) {
            let (lo, hi) = sl.range();
            match vk {
                VK_LEFT | VK_DOWN => self.step_slider(sl, -1, out),
                VK_RIGHT | VK_UP => self.step_slider(sl, 1, out),
                VK_NEXT => self.step_slider(sl, -sl.page(), out),
                VK_PRIOR => self.step_slider(sl, sl.page(), out),
                VK_HOME => self.set_slider(sl, lo, out),
                VK_END => self.set_slider(sl, hi, out),
                VK_RETURN => out.push(Action::Close),
                _ => return false,
            }
            return true;
        }
        match self.focus {
            Ctl::Button(b) => match vk {
                VK_RETURN | VK_SPACE => self.press(b, out),
                _ => return false,
            },
            Ctl::Mains => match vk {
                VK_DOWN if mods.alt => self.open_menu(env, true),
                VK_SPACE | VK_F4 => self.open_menu(env, true),
                VK_UP | VK_LEFT | VK_PRIOR | VK_HOME => {
                    let by = if matches!(vk, VK_PRIOR | VK_HOME) {
                        -2
                    } else {
                        -1
                    };
                    self.step_mains(by, out);
                }
                VK_DOWN | VK_RIGHT | VK_NEXT | VK_END => {
                    let by = if matches!(vk, VK_NEXT | VK_END) { 2 } else { 1 };
                    self.step_mains(by, out);
                }
                VK_RETURN => out.push(Action::Close),
                _ => return false,
            },
            c => match vk {
                VK_SPACE => self.toggle(c, out),
                VK_RETURN => out.push(Action::Close),
                _ => return false,
            },
        }
        true
    }

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, out: &mut Vec<Action>) {
        if let Some(i) = self.buttons.at(x, y) {
            self.buttons.pressed = Some(i);
            self.buttons.hover = Some(i);
            self.focus = Ctl::Button(i);
            self.d.win.set_capture();
            self.d.win.invalidate();
            return;
        }
        let Some(c) = self.ctl_at(x, y).filter(|c| self.s.enabled(*c)) else {
            return;
        };
        self.focus = c;
        if let Some(sl) = Slider::of(c) {
            self.drag = Some(sl);
            self.d.win.set_capture();
            self.drag_to(sl, x, out);
        } else if c == Ctl::Mains {
            self.open_menu(env, false);
        } else {
            self.toggle(c, out);
        }
        self.d.win.invalidate();
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some(m) = self.menu.as_mut() {
            if let Some(o) = m.on_event(env, &ev) {
                match o {
                    Outcome::Invoke(cmd) => {
                        self.close_menu();
                        if let Cmd::DspChoice(i) = cmd {
                            let m = Mains::ALL.get(usize::from(i)).copied();
                            if let Some(m) = m.filter(|_| self.s.enabled(Ctl::Mains)) {
                                if self.s.set_mains(m) {
                                    self.changed(out);
                                }
                            }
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
            Event::DpiChanged { dpi } => {
                self.close_menu();
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                None
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.d.resized(w, h);
                }
                Some(0)
            }
            Event::KeyDown { vk, mods, .. } => self.key(env, vk, mods, out).then_some(0),
            Event::Wheel { delta, x, y, .. } => {
                let sl = self
                    .ctl_at(x, y)
                    .and_then(Slider::of)
                    .or_else(|| Slider::of(self.focus));
                if let Some(sl) = sl {
                    self.wheel += delta;
                    let notches = self.wheel / 120;
                    if notches != 0 {
                        self.wheel -= notches * 120;
                        self.step_slider(sl, notches, out);
                    }
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some(sl) = self.drag {
                    self.drag_to(sl, x, out);
                }
                let hot = self.ctl_at(x, y).filter(|c| self.s.enabled(*c));
                if self.buttons.hover_at(x, y) || hot != self.hot {
                    self.hot = hot;
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hot = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                self.mouse_down(env, x, y, out);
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
                    self.press(b, out);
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
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    fn paint(&mut self, env: &Env) {
        let focused = self.cues && self.d.win.has_focus() && self.menu.is_none();
        self.shown = dehum::last_detected();
        let p = Paint {
            l: self.l,
            s: self.s,
            focus: focused.then_some(self.focus),
            hot: self.hot,
            drag: self.drag,
            open: self.menu.is_some(),
            found: self.shown,
            buttons: &self.buttons,
            scale: self.d.scale,
        };
        let RestorationDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

struct Paint<'a> {
    l: Layout,
    s: RestorationState,
    /// The keyboard focus, when its cues show.
    focus: Option<Ctl>,
    hot: Option<Ctl>,
    drag: Option<Slider>,
    /// The mains list is open.
    open: bool,
    found: Option<u32>,
    buttons: &'a Buttons,
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    let s = p.scale;
    let l = &p.l;
    let lang = i18n::lang();
    c.fill(
        Rect::new(0, 0, px(CLIENT.0, s), px(CLIENT.1, s)),
        t.chrome_bg,
    );
    let title = |r: Rect, text: &str| c.text(text, r, &cx.style_w(t.text, W_SEMIBOLD));
    let label =
        |r: Rect, text: &str, on: bool| cx.text(text, r, if on { t.text } else { t.text_disabled });
    let check = |ctl: Ctl, r: Rect, key: &'static str| {
        let look = CheckLook {
            checked: p.s.checked(ctl),
            hover: p.hot == Some(ctl),
            focused: p.focus == Some(ctl),
            disabled: !p.s.enabled(ctl),
        };
        controls::draw_checkbox(&cx, r, text_in(lang, key), look);
    };
    let slider = |sl: Slider, label_r: Rect, r: Rect, value_r: Rect, key: &'static str| {
        let ctl = sl.ctl();
        let on = p.s.enabled(ctl);
        label(label_r, text_in(lang, key), on);
        let thumb = if !on {
            ThumbState::Disabled
        } else if p.drag == Some(sl) {
            ThumbState::Drag
        } else if p.hot == Some(ctl) {
            ThumbState::Hover
        } else {
            ThumbState::Normal
        };
        let look = SliderLook {
            thumb,
            focused: p.focus == Some(ctl),
            hide_disabled_thumb: false,
        };
        controls::draw_slider(&cx, r, sl.frac(&p.s), look);
        cx.text_right(
            &sl.text(lang, &p.s),
            value_r,
            if on { t.text } else { t.text_disabled },
        );
    };
    // Click removal.
    title(l.click_title, t!("dialog.restoration.clicks"));
    check(Ctl::ClickOn, l.click_on, "dialog.restoration.clicks_on");
    slider(
        Slider::Sensitivity,
        l.sens_label,
        l.sens,
        l.sens_value,
        "dialog.restoration.sensitivity",
    );
    check(Ctl::Crackle, l.crackle, "dialog.restoration.crackle");
    check(
        Ctl::ClicksOnly,
        l.clicks_only,
        "dialog.restoration.clicks_only",
    );
    c.fill(l.separator, t.line_soft);
    // Hum removal.
    title(l.hum_title, t!("dialog.restoration.hum"));
    check(Ctl::HumOn, l.hum_on, "dialog.restoration.hum_on");
    let mains_on = p.s.enabled(Ctl::Mains);
    label(l.mains_label, t!("dialog.restoration.mains"), mains_on);
    let look = ComboLook {
        hover: p.hot == Some(Ctl::Mains),
        open: p.open,
        focused: p.focus == Some(Ctl::Mains),
        disabled: !mains_on,
    };
    controls::draw_combo(&cx, l.mains, &mains_text(lang, p.s.dehum.mains), look);
    if p.s.dehum.mains == Mains::Auto {
        let info = detected_text(lang, p.found);
        cx.text(
            &info,
            l.mains_info,
            if mains_on {
                t.text_secondary
            } else {
                t.text_disabled
            },
        );
    }
    slider(
        Slider::Harmonics,
        l.harm_label,
        l.harm,
        l.harm_value,
        "dialog.restoration.harmonics",
    );
    slider(Slider::Q, l.q_label, l.q, l.q_value, "dialog.restoration.q");
    check(Ctl::Rumble, l.rumble, "dialog.restoration.rumble");
    slider(
        Slider::Cutoff,
        l.cutoff_label,
        l.cutoff,
        l.cutoff_value,
        "dialog.restoration.cutoff",
    );
    let button_focus = match p.focus {
        Some(Ctl::Button(i)) => Some(i),
        _ => None,
    };
    p.buttons.draw(&cx, button_focus);
}

/// Snapshot variants (`--dialog restoration[:hum|off|manual]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Demo {
    /// Both effects on, Auto has found 50 Hz; the keyboard on Click removal.
    Clicks,
    /// Both on, the keyboard on the hum section; crackle and clicks only on.
    Hum,
    /// Both off: everything below the switches dimmed.
    Off,
    /// Hum removal at 60 Hz with ten harmonics, the rumble filter off.
    Manual,
}

impl Demo {
    pub fn parse(variant: Option<&str>) -> Demo {
        match variant {
            Some("hum") => Demo::Hum,
            Some("off") => Demo::Off,
            Some("manual") => Demo::Manual,
            _ => Demo::Clicks,
        }
    }
}

fn demo_state(demo: Demo) -> (RestorationState, Ctl, Option<u32>) {
    let mut s = RestorationState {
        declick: DeclickSettings {
            enabled: true,
            ..DeclickSettings::default()
        },
        dehum: DehumSettings {
            enabled: true,
            ..DehumSettings::default()
        },
    };
    match demo {
        Demo::Clicks => (s, Ctl::Sensitivity, Some(50)),
        Demo::Hum => {
            s.declick.crackle = true;
            s.declick.clicks_only = true;
            s.declick.sensitivity = 70;
            (s, Ctl::Mains, None)
        }
        Demo::Off => {
            s.declick.enabled = false;
            s.dehum.enabled = false;
            (s, Ctl::ClickOn, Some(60))
        }
        Demo::Manual => {
            s.dehum.mains = Mains::Hz60;
            s.dehum.harmonics = 10;
            s.dehum.q = 50.0;
            s.dehum.rumble = false;
            (s, Ctl::Q, Some(60))
        }
    }
}

/// Snapshot mode (§20.2): the window for `demo` with keyboard cues on.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, demo: Demo) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let l = compute_layout(scale, &Widths::measure(gfx, scale));
    let (s, focus, found) = demo_state(demo);
    let mut buttons = Buttons::new(&button_labels(), Some(CLOSE));
    buttons.rects = l.buttons.to_vec();
    let p = Paint {
        l,
        s,
        focus: Some(focus),
        hot: None,
        drag: None,
        open: false,
        found,
        buttons: &buttons,
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> RestorationState {
        RestorationState::from_settings(&DspSettings::default())
    }

    #[test]
    fn the_state_follows_the_settings_and_resets_keep_the_switches() {
        let mut d = DspSettings {
            declick_enabled: true,
            declick_sensitivity: 80,
            dehum_mains: Mains::Hz60,
            dehum_q: 12.0,
            ..DspSettings::default()
        };
        let mut s = RestorationState::from_settings(&d);
        assert_eq!(s.declick.sensitivity, 80);
        assert_eq!(s.dehum.mains, Mains::Hz60);
        assert!(s.reset_clicks());
        assert!(s.declick.enabled, "the switch stays");
        assert_eq!(s.declick.sensitivity, declick::DEFAULT_SENSITIVITY);
        assert!(!s.reset_clicks(), "nothing left to reset");
        assert!(s.reset_hum());
        assert_eq!(s.dehum, DehumSettings::default());
        d.set_declick(&s.declick);
        d.set_dehum(&s.dehum);
        assert_eq!(RestorationState::from_settings(&d), s);
    }

    #[test]
    fn switched_off_controls_take_no_input() {
        let mut s = state();
        for c in [
            Ctl::Sensitivity,
            Ctl::Crackle,
            Ctl::Mains,
            Ctl::Q,
            Ctl::Cutoff,
        ] {
            assert!(!s.enabled(c), "{c:?}");
        }
        assert!(s.enabled(Ctl::ClickOn) && s.enabled(Ctl::HumOn));
        assert!(s.toggle(Ctl::HumOn));
        assert!(s.enabled(Ctl::Q) && s.enabled(Ctl::Cutoff));
        assert!(s.toggle(Ctl::Rumble));
        assert!(
            !s.enabled(Ctl::Cutoff),
            "the cutoff follows the rumble filter"
        );
        assert!(!s.toggle(Ctl::Q), "not a checkbox");
    }

    #[test]
    fn sliders_stay_on_their_grids() {
        let mut s = state();
        assert!(Slider::Sensitivity.set(&mut s, 140));
        assert_eq!(s.declick.sensitivity, 100);
        assert!(!Slider::Sensitivity.set(&mut s, 100));
        assert!(Slider::Harmonics.set(&mut s, 0));
        assert_eq!(s.dehum.harmonics, 1);
        assert!(Slider::Cutoff.set(&mut s, 75));
        assert_eq!(s.dehum.rumble_hz, 60.0);
        // The Q slider is logarithmic: both ends and the default in between.
        assert_eq!(Slider::Q.at(0.0), 5);
        assert_eq!(Slider::Q.at(1.0), 100);
        assert_eq!(Slider::Q.at(0.5), 22);
        s.dehum.q = 30.0;
        let f = Slider::Q.frac(&s);
        assert!((f - 0.598).abs() < 0.01, "{f}");
        assert_eq!(Slider::Q.at(f), 30);
        // A hand-written fraction is put on the grid by the first move.
        s.dehum.q = 22.5;
        assert!(Slider::Q.set(&mut s, 23));
        assert!(!Slider::Q.set(&mut s, 23));
        for sl in [
            Slider::Sensitivity,
            Slider::Harmonics,
            Slider::Q,
            Slider::Cutoff,
        ] {
            let (lo, hi) = sl.range();
            assert_eq!(sl.at(0.0), lo);
            assert_eq!(sl.at(1.0), hi);
        }
    }

    #[test]
    fn texts_in_both_languages() {
        let s = state();
        for lang in [Lang::En, Lang::Tr] {
            for m in Mains::ALL {
                assert!(!mains_text(lang, *m).is_empty());
            }
            assert!(detected_text(lang, Some(50)).contains("50"));
            assert!(!detected_text(lang, None).contains('{'));
            for sl in [
                Slider::Sensitivity,
                Slider::Harmonics,
                Slider::Q,
                Slider::Cutoff,
            ] {
                assert!(!sl.text(lang, &s).contains(['{', '}']));
            }
        }
        assert_eq!(Slider::Sensitivity.text(Lang::En, &s), "50 %");
        assert_eq!(Slider::Sensitivity.text(Lang::Tr, &s), "%50");
        assert_eq!(Slider::Cutoff.text(Lang::En, &s), "20 Hz");
        assert_eq!(mains_text(Lang::Tr, Mains::Auto), "Otomatik");
        assert_eq!(mains_text(Lang::En, Mains::Hz60), "60 Hz");
        assert_ne!(
            text_in(Lang::Tr, "dialog.restoration.title"),
            text_in(Lang::En, "dialog.restoration.title")
        );
    }

    #[test]
    fn the_layout_fits_in_english_and_turkish_at_every_scale() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for lang in [Lang::En, Lang::Tr] {
            for s in [1.0f32, 1.25, 1.5, 2.0] {
                let w = Widths::measure_in(&gfx, s, lang);
                let l = compute_layout(s, &w);
                let (cw, ch) = (px(CLIENT.0, s), px(CLIENT.1, s));
                let pad = px(PAD, s);
                let inside = |r: Rect| {
                    r.x >= pad - 1
                        && r.y >= pad - 1
                        && r.right() <= cw - pad + 1
                        && r.bottom() <= ch - pad + 1
                };
                for c in ORDER {
                    let r = l.rect(c);
                    assert!(inside(r), "{lang:?} {s}: {c:?} {r:?} outside the window");
                }
                for r in [
                    l.click_title,
                    l.hum_title,
                    l.mains_info,
                    l.sens_value,
                    l.q_label,
                ] {
                    assert!(inside(r), "{lang:?} {s}: {r:?}");
                }
                // Room above Close; nothing clipped.
                assert!(
                    l.content_bottom + px(12, s) <= l.buttons[CLOSE].y,
                    "{lang:?} {s}: {} / {}",
                    l.content_bottom,
                    l.buttons[CLOSE].y
                );
                assert!(l.crackle.w >= w.crackle && l.clicks_only.w >= w.clicks_only);
                assert!(l.rumble.w >= w.rumble && l.hum_on.w >= w.hum_on);
                assert!(l.sens.w >= px(150, s), "{lang:?} {s}: slider {}", l.sens.w);
                assert!(l.mains.w >= w.combo);
                // No two controls overlap.
                for (i, a) in ORDER.iter().enumerate() {
                    for b in &ORDER[i + 1..] {
                        let (ra, rb) = (l.rect(*a), l.rect(*b));
                        let apart = ra.right() <= rb.x
                            || rb.right() <= ra.x
                            || ra.bottom() <= rb.y
                            || rb.bottom() <= ra.y;
                        assert!(apart, "{lang:?} {s}: {a:?} and {b:?} overlap");
                    }
                }
                let m = |t: &str, weight| {
                    gfx.measure(t, crate::ui::draw::font(s, weight)).ceil() as i32
                };
                let tx = |k: &'static str| text_in(lang, k);
                for (k, r) in [
                    ("dialog.restoration.clicks", l.click_title),
                    ("dialog.restoration.hum", l.hum_title),
                ] {
                    assert!(m(tx(k), W_SEMIBOLD) <= r.w, "{lang:?} {s}: {k}");
                }
                for found in [Some(50), Some(60), None] {
                    let t = detected_text(lang, found);
                    assert!(m(&t, W_REGULAR) <= l.mains_info.w, "{lang:?} {s}: {t}");
                }
            }
        }
    }
}
