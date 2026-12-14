//! Playback › DSP Manager… (Faz 33): the order of the effects and the convolver,
//! in one fixed window (600×430 at 96 DPI).
//!
//! * **Active effects** (left): the chain in processing order, each with its
//!   on / off checkbox. Move up · Move down · Remove · Configure… beside it.
//!   Remove also switches the effect off; Configure… opens the effect's own
//!   window (Equalizer, Parametric EQ — which holds the crossfeed too —, Vinyl
//!   restoration for click and hum removal, Faz 48) or, for the convolver, moves
//!   the focus to its settings below.
//! * **Available effects** (right): the kinds not in the chain, then the scanned
//!   VST3 plugins (Faz 38) with their vendor; Add puts the selected one at the end
//!   of the chain, switched on.
//! * A note says what stays fixed around the chain (ReplayGain and channel
//!   mapping first; speed, resampling, fades and volume last); for a selected
//!   plugin it says its vendor and latency (reported, not compensated) or why it
//!   does not run. A plugin row shows its state on the right. Configure… opens a
//!   plugin's own editor (or the generic parameter window).
//! * **Convolver**: the impulse response file (Browse… · Clear), what was read
//!   from it (channels, length, rate; or why it cannot be used), Normalize to 0 dB
//!   peak gain, Align channel delays, Trim (−24…+12 dB, 0.5 dB steps) and Mix
//!   (0–100 % wet).
//! * Bottom row: the chain presets (a list: choosing one applies it), Save… (the
//!   combo turns into a name box, as in the Equalizer) and Delete, then Close.
//!
//! Every change goes out at once as [`Action::DspChanged`]; the window does no
//! file I/O ([`Action::ConvolverBrowse`] asks the application for the file
//! picker, [`Action::DspConfigure`] for another window). The application shows
//! the impulse response it loaded with [`DspManager::set_ir`].

use super::{style_edit, Action, Buttons, DialogMenu, DialogWin, Env};
use crate::app::commands::Cmd;
use crate::audio::dsp::chain::Effect;
use crate::audio::dsp::convolver::{
    ImpulseResponse, IrError, MAX_GAIN_DB, MAX_SECONDS, MIN_GAIN_DB,
};
use crate::audio::vst3::{Bypass, Status, Tuid};
use crate::config::settings::{ChainPreset, DspSettings};
use crate::geom::{px, Rect};
use crate::i18n::{self, format, text_in, Lang};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, Mods, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::{Ctx, BASE_PX, W_REGULAR, W_SEMIBOLD};
use crate::ui::layout::slider_frac_at;
use crate::ui::menu::{Item, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{
    self, CheckLook, ComboLook, SliderLook, ThumbState, BUTTON_GAP, BUTTON_H, CHECK_BOX, CHECK_ROW,
};
use crate::ui::widgets::linelist::{LineList, Press, ROW_H};

/// Client size at 96 DPI (not resizable).
pub const CLIENT: (i32, i32) = (600, 430);
const PAD: i32 = 12;
const TITLE_H: i32 = 20;
/// Rows the Active list shows (the Available list, a button row shorter, still
/// holds every kind).
const LIST_ROWS: i32 = 8;
const NOTE_H: i32 = 16;
const INFO_H: i32 = 18;
const SLIDER_H: i32 = 22;
const COMBO_W: i32 = 180;
/// Checkbox square + gap inside a list row (where a click toggles).
const ROW_CHECK: i32 = 6 + CHECK_BOX + 4;
/// Trim step and page (dB); mix step and page (percent).
pub const TRIM_STEP: f32 = 0.5;
const TRIM_PAGE: f32 = 3.0;
const MIX_PAGE: i32 = 10;
/// Longest preset name.
pub const MAX_NAME_CHARS: usize = 40;

const UP: usize = 0;
const DOWN: usize = 1;
const REMOVE: usize = 2;
const CONFIGURE: usize = 3;
const ADD: usize = 4;
const BROWSE: usize = 5;
const CLEAR: usize = 6;
const SAVE: usize = 7;
const DELETE: usize = 8;
const CLOSE: usize = 9;
const BUTTONS: usize = 10;

const NAME_ID: u16 = 261;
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
const VK_DELETE: u32 = 0x2E;
const VK_F4: u32 = 0x73;

/// The buttons' labels, read at layout time (§18).
fn button_labels() -> [&'static str; BUTTONS] {
    button_labels_in(i18n::lang())
}

fn button_labels_in(lang: Lang) -> [&'static str; BUTTONS] {
    [
        "dsp_manager.move_up",
        "dsp_manager.move_down",
        "dsp_manager.remove",
        "dsp_manager.configure",
        "dsp_manager.add",
        "dsp_manager.browse",
        "dsp_manager.clear",
        "dsp_manager.save_preset",
        "dsp_manager.delete_preset",
        "dsp_manager.close",
    ]
    .map(|k| text_in(lang, k))
}

/// The name of an effect in the lists.
pub fn effect_label(e: Effect) -> &'static str {
    effect_label_in(i18n::lang(), e)
}

fn effect_label_in(lang: Lang, e: Effect) -> &'static str {
    let key = match e {
        Effect::DeClick => "dsp_manager.declick",
        Effect::DeHum => "dsp_manager.dehum",
        Effect::Equalizer => "dsp_manager.equalizer",
        Effect::ParametricEq => "dsp_manager.parametric_eq",
        Effect::Crossfeed => "dsp_manager.crossfeed",
        Effect::Convolver => "dsp_manager.convolver",
        Effect::Vst3(_) => "dsp_manager.vst3_plugin",
    };
    text_in(lang, key)
}

fn index(e: Effect) -> usize {
    Effect::ALL.iter().position(|a| *a == e).unwrap_or(0)
}

/// A VST3 plugin the window knows: scanned, or in the chain (Faz 38).
#[derive(Clone, Debug, PartialEq)]
pub struct PluginEntry {
    pub id: Tuid,
    pub name: String,
    pub vendor: String,
    /// Offered under Available (scanned and not blacklisted).
    pub addable: bool,
    pub status: Status,
}

/// The short state at the right of a plugin's row.
fn status_short_in(lang: Lang, st: &Status) -> &'static str {
    let key = match st {
        Status::Idle | Status::Ready { .. } => "dsp_manager.vst3_tag",
        Status::Loading => "dsp_manager.vst3_loading",
        Status::Bypassed(_) => "dsp_manager.vst3_bypassed",
        Status::Failed(_) => "dsp_manager.vst3_failed",
        Status::Blocked => "dsp_manager.vst3_blocked",
        Status::Missing => "dsp_manager.vst3_missing",
    };
    text_in(lang, key)
}

/// The note line for a selected plugin.
fn plugin_note_in(lang: Lang, p: &PluginEntry) -> String {
    let tx = |k| text_in(lang, k);
    let vendor = if p.vendor.trim().is_empty() {
        String::new()
    } else {
        format!("{} \u{00B7} ", p.vendor.trim())
    };
    let line = match &p.status {
        Status::Ready { latency: 0 } => tx("dsp_manager.vst3_no_latency").to_string(),
        Status::Ready { latency } => format(tx("dsp_manager.vst3_latency"), &[("n", latency)]),
        Status::Idle => tx("dsp_manager.vst3_idle").to_string(),
        Status::Loading => tx("dsp_manager.vst3_loading_note").to_string(),
        Status::Bypassed(Bypass::Layout(n)) => {
            format(tx("dsp_manager.vst3_bypass_layout"), &[("n", n)])
        }
        Status::Bypassed(Bypass::Sample64) => tx("dsp_manager.vst3_bypass_64").to_string(),
        Status::Failed(reason) => format(tx("dsp_manager.vst3_failed_note"), &[("reason", reason)]),
        Status::Blocked => tx("dsp_manager.vst3_blocked_note").to_string(),
        Status::Missing => tx("dsp_manager.vst3_missing_note").to_string(),
    };
    format!("{vendor}{line}")
}

/// What the window edits: the chain, the effects' switches, the convolver and
/// the presets (`[dsp]` keys of the same names).
#[derive(Clone, Debug, PartialEq)]
pub struct DspState {
    /// `dsp.chain` as written (names this version does not know included).
    pub chain: Vec<String>,
    /// The switches, in [`Effect::ALL`] order.
    pub enabled: [bool; Effect::ALL.len()],
    pub file: String,
    pub normalize: bool,
    pub gain_db: f32,
    /// Percent wet.
    pub mix: u32,
    pub align: bool,
    pub presets: Vec<ChainPreset>,
    /// The plugin stages switched off (`dsp.vst3_off`).
    pub vst3_off: Vec<String>,
    /// The scanned plugins and those of the chain (not settings: the application
    /// fills them in from the plugin host).
    pub plugins: Vec<PluginEntry>,
}

impl DspState {
    pub fn from_settings(d: &DspSettings) -> DspState {
        DspState {
            vst3_off: d.vst3_off.clone(),
            plugins: Vec::new(),
            chain: d.chain.clone(),
            enabled: Effect::ALL.map(|e| d.is_enabled(e)),
            file: d.convolver_file.clone(),
            normalize: d.convolver_normalize,
            gain_db: d.convolver_gain_db,
            mix: d.convolver_mix,
            align: d.convolver_align,
            presets: d.chain_presets.clone(),
        }
    }

    /// Writes the window's keys into `d` (the others stay).
    pub fn apply_to(&self, d: &mut DspSettings) {
        d.chain = self.chain.clone();
        for (e, on) in Effect::ALL.into_iter().zip(self.enabled) {
            d.set_enabled(e, on);
        }
        d.convolver_file = self.file.clone();
        d.convolver_normalize = self.normalize;
        d.convolver_gain_db = self.gain_db;
        d.convolver_mix = self.mix;
        d.convolver_align = self.align;
        d.chain_presets = self.presets.clone();
        d.vst3_off = self.vst3_off.clone();
    }

    /// Runs `f` on the settings form of the state; takes its result when `f`
    /// says it changed something.
    fn edit(&mut self, f: impl FnOnce(&mut DspSettings) -> bool) -> bool {
        let mut d = DspSettings::default();
        self.apply_to(&mut d);
        let changed = f(&mut d);
        if changed {
            let plugins = std::mem::take(&mut self.plugins);
            *self = DspState::from_settings(&d);
            self.plugins = plugins;
        }
        changed
    }

    fn settings(&self) -> DspSettings {
        let mut d = DspSettings::default();
        self.apply_to(&mut d);
        d
    }

    /// The chain's effects, in order.
    pub fn active(&self) -> Vec<Effect> {
        self.settings().effects()
    }

    /// The kinds not in the chain, then the scanned plugins not in it.
    pub fn available(&self) -> Vec<Effect> {
        let active = self.active();
        let plugins = self
            .plugins
            .iter()
            .filter(|p| p.addable)
            .map(|p| Effect::Vst3(p.id));
        Effect::ALL
            .into_iter()
            .chain(plugins)
            .filter(|e| !active.contains(e))
            .collect()
    }

    pub fn is_enabled(&self, e: Effect) -> bool {
        match e {
            Effect::Vst3(_) => {
                let key = e.key();
                !self.vst3_off.iter().any(|k| k.eq_ignore_ascii_case(&key))
            }
            _ => self.enabled[index(e)],
        }
    }

    fn set_switch(&mut self, e: Effect, on: bool) {
        match e {
            Effect::Vst3(_) => {
                let key = e.key();
                self.vst3_off.retain(|k| !k.eq_ignore_ascii_case(&key));
                if !on {
                    self.vst3_off.push(key);
                }
            }
            _ => self.enabled[index(e)] = on,
        }
    }

    /// Switches the `i`th active effect on or off.
    pub fn toggle(&mut self, i: usize) -> bool {
        let Some(e) = self.active().get(i).copied() else {
            return false;
        };
        self.set_switch(e, !self.is_enabled(e));
        true
    }

    /// Configure… works for `e` (a plugin that is blocked, missing or failed has
    /// no editor to open).
    pub fn can_configure(&self, e: Effect) -> bool {
        match e.plugin() {
            None => true,
            Some(id) => self.plugin(id).is_some_and(|p| {
                !matches!(
                    p.status,
                    Status::Blocked | Status::Missing | Status::Failed(_)
                )
            }),
        }
    }

    /// The note line: what stays fixed around the chain, or the selected
    /// plugin's vendor and latency (or why it does not run).
    fn note_in(&self, lang: Lang, selected: Option<Effect>) -> String {
        match selected
            .and_then(Effect::plugin)
            .and_then(|id| self.plugin(id))
        {
            Some(p) => plugin_note_in(lang, p),
            None => text_in(lang, "dsp_manager.note").to_string(),
        }
    }

    /// What the window knows of plugin `id`.
    pub fn plugin(&self, id: Tuid) -> Option<&PluginEntry> {
        self.plugins.iter().find(|p| p.id == id)
    }

    /// The name of `e` in the lists (a plugin's own name).
    pub fn label(&self, e: Effect) -> String {
        self.label_in(i18n::lang(), e)
    }

    fn label_in(&self, lang: Lang, e: Effect) -> String {
        match e.plugin().and_then(|id| self.plugin(id)) {
            Some(p) if !p.name.trim().is_empty() => p.name.trim().to_string(),
            _ => effect_label_in(lang, e).to_string(),
        }
    }

    /// Moves the `i`th active effect one place up or down; its new place.
    pub fn move_by(&mut self, i: usize, up: bool) -> Option<usize> {
        let mut a = self.active();
        let j = if up { i.checked_sub(1)? } else { i + 1 };
        if i >= a.len() || j >= a.len() {
            return None;
        }
        a.swap(i, j);
        self.edit(|d| {
            d.set_effects(&a);
            true
        });
        Some(j)
    }

    /// Takes the `i`th active effect out of the chain (and switches it off).
    pub fn remove(&mut self, i: usize) -> Option<Effect> {
        let mut a = self.active();
        if i >= a.len() {
            return None;
        }
        let e = a.remove(i);
        self.edit(|d| {
            d.set_effects(&a);
            // A plugin's switch goes with it (`set_effects`).
            if e.plugin().is_none() {
                d.set_enabled(e, false);
            }
            true
        });
        Some(e)
    }

    /// Puts `e` at the end of the chain, switched on; its place.
    pub fn add(&mut self, e: Effect) -> usize {
        let mut a = self.active();
        if !a.contains(&e) {
            a.push(e);
        }
        self.edit(|d| {
            d.set_effects(&a);
            d.set_enabled(e, true);
            true
        });
        self.active().iter().position(|x| *x == e).unwrap_or(0)
    }

    /// The preset that holds the chain as it is now (order and switches of the
    /// effects in it), if any.
    pub fn matching_preset(&self) -> Option<usize> {
        let now = self.effective();
        self.presets.iter().position(|p| {
            let mut d = self.settings();
            d.chain_presets = vec![p.clone()];
            d.load_chain_preset(&p.name);
            DspState::from_settings(&d).effective() == now
        })
    }

    /// The active effects with their switches.
    fn effective(&self) -> Vec<(Effect, bool)> {
        self.active()
            .into_iter()
            .map(|e| (e, self.is_enabled(e)))
            .collect()
    }

    pub fn save_preset(&mut self, name: &str) -> bool {
        self.edit(|d| d.save_chain_preset(name))
    }

    pub fn load_preset(&mut self, i: usize) -> bool {
        let Some(name) = self.presets.get(i).map(|p| p.name.clone()) else {
            return false;
        };
        self.edit(|d| d.load_chain_preset(&name))
    }

    pub fn delete_preset(&mut self, i: usize) -> bool {
        let Some(name) = self.presets.get(i).map(|p| p.name.clone()) else {
            return false;
        };
        self.edit(|d| d.delete_chain_preset(&name))
    }

    /// Trim within its range on the 0.5 dB grid.
    pub fn set_gain(&mut self, db: f32) -> bool {
        let v = snap_gain(db);
        let changed = v != self.gain_db;
        self.gain_db = v;
        changed
    }

    pub fn set_mix(&mut self, p: i32) -> bool {
        let v = p.clamp(0, 100) as u32;
        let changed = v != self.mix;
        self.mix = v;
        changed
    }
}

/// `db` on the 0.5 dB grid within the trim range (NaN → 0).
pub fn snap_gain(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    let v = ((db / TRIM_STEP).round() * TRIM_STEP).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

/// `−3.0 dB`, `+2.5 dB`, `0.0 dB`.
pub fn format_gain(db: f32) -> String {
    gain_text(i18n::lang(), db)
}

fn gain_text(lang: Lang, db: f32) -> String {
    let v = snap_gain(db);
    let value = if v == 0.0 {
        "0.0".to_string()
    } else {
        format!("{v:+.1}").replace('-', "\u{2212}")
    };
    format(text_in(lang, "dsp_manager.db"), &[("value", &value)])
}

fn percent_text(lang: Lang, n: u32) -> String {
    format(text_in(lang, "dsp_manager.percent"), &[("n", &n)])
}

/// What is known about the impulse response file.
#[derive(Clone, Debug, PartialEq)]
pub enum IrInfo {
    /// No file chosen.
    None,
    Loading,
    Ready {
        channels: usize,
        seconds: f64,
        rate: u32,
    },
    Failed(IrError),
}

impl IrInfo {
    pub fn of(r: &Result<std::sync::Arc<ImpulseResponse>, IrError>) -> IrInfo {
        match r {
            Ok(ir) => IrInfo::Ready {
                channels: ir.channels(),
                seconds: ir.seconds(),
                rate: ir.rate(),
            },
            Err(e) => IrInfo::Failed(e.clone()),
        }
    }

    /// The line under the file box (§18: read at paint time).
    pub fn text(&self) -> String {
        self.text_in(i18n::lang())
    }

    fn text_in(&self, lang: Lang) -> String {
        let tx = |k| text_in(lang, k);
        match self {
            IrInfo::None => tx("dsp_manager.ir_none").to_string(),
            IrInfo::Loading => tx("dsp_manager.ir_loading").to_string(),
            IrInfo::Ready {
                channels,
                seconds,
                rate,
            } => {
                let ch = match channels {
                    1 => tx("dsp_manager.mono"),
                    2 => tx("dsp_manager.stereo"),
                    _ => tx("dsp_manager.true_stereo"),
                };
                let seconds = format!("{seconds:.2}");
                format(
                    tx("dsp_manager.ir_info"),
                    &[("channels", &ch), ("seconds", &seconds), ("rate", rate)],
                )
            }
            IrInfo::Failed(e) => format(
                tx("dsp_manager.ir_error"),
                &[("reason", &error_text_in(lang, e))],
            ),
        }
    }
}

/// Why an impulse response cannot be used, in the interface language.
pub fn error_text(e: &IrError) -> String {
    error_text_in(i18n::lang(), e)
}

fn error_text_in(lang: Lang, e: &IrError) -> String {
    let tx = |k| text_in(lang, k);
    match e {
        IrError::NotFound => tx("dsp_manager.err_not_found").to_string(),
        IrError::Unreadable(why) => format(tx("dsp_manager.err_unreadable"), &[("error", why)]),
        IrError::Channels(n) => format(tx("dsp_manager.err_channels"), &[("n", n)]),
        IrError::TooLong => format(tx("dsp_manager.err_too_long"), &[("max", &MAX_SECONDS)]),
        IrError::Empty => tx("dsp_manager.err_empty").to_string(),
        IrError::Silent => tx("dsp_manager.err_silent").to_string(),
    }
}

/// The file box's text: the file name (the folder is in the tooltip-less box's
/// way), or a placeholder.
fn file_text(file: &str) -> (String, bool) {
    let f = file.trim();
    if f.is_empty() {
        return (t!("dsp_manager.no_file").to_string(), false);
    }
    let name = std::path::Path::new(f)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| f.to_string());
    (name, true)
}

/// A valid preset name (trimmed), or `None`.
pub fn valid_name(text: &str) -> Option<String> {
    let name: String = text.trim().chars().take(MAX_NAME_CHARS).collect();
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Active,
    Available,
    Button(usize),
    Normalize,
    Align,
    Trim,
    Mix,
    /// The preset combo, or the name box while naming.
    Combo,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum Hot {
    #[default]
    None,
    Normalize,
    Align,
    Trim,
    Mix,
    Combo,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Slider {
    Trim,
    Mix,
}

/// Text widths the layout follows (device pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Widths {
    buttons: [i32; BUTTONS],
    file_label: i32,
    slider_label: i32,
    value: i32,
    preset_label: i32,
    normalize: i32,
    align: i32,
}

impl Widths {
    fn measure(gfx: &Gfx, s: f32) -> Widths {
        Widths::measure_in(gfx, s, i18n::lang())
    }

    fn measure_in(gfx: &Gfx, s: f32, lang: Lang) -> Widths {
        let m = |t: &str| gfx.measure(t, crate::ui::draw::font(s, W_REGULAR)).ceil() as i32;
        let tx = |k| text_in(lang, k);
        // As `controls::draw_checkbox` lays the box and its label out.
        let check = |t: &str| px(CHECK_BOX, s) + px(6, s) + m(t) + px(2, s);
        Widths {
            buttons: button_labels_in(lang).map(|b| controls::button_width(gfx, b, s)),
            file_label: m(tx("dsp_manager.impulse")),
            slider_label: m(tx("dsp_manager.trim")).max(m(tx("dsp_manager.mix"))),
            value: m(&gain_text(lang, -24.0))
                .max(m(&percent_text(lang, 100)))
                .max(px(48, s)),
            preset_label: m(tx("dsp_manager.preset")),
            normalize: check(tx("dsp_manager.normalize")),
            align: check(tx("dsp_manager.align")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Layout {
    active_title: Rect,
    available_title: Rect,
    active: Rect,
    available: Rect,
    buttons: [Rect; BUTTONS],
    note: Rect,
    conv_title: Rect,
    file_label: Rect,
    file: Rect,
    info: Rect,
    normalize: Rect,
    align: Rect,
    trim_label: Rect,
    trim: Rect,
    trim_value: Rect,
    mix_label: Rect,
    mix: Rect,
    mix_value: Rect,
    preset_label: Rect,
    combo: Rect,
}

fn compute_layout(s: f32, w: &Widths) -> Layout {
    let (cw, ch) = (px(CLIENT.0, s), px(CLIENT.1, s));
    let (pad, gap, bh) = (px(PAD, s), px(BUTTON_GAP, s), px(BUTTON_H, s));
    let title_h = px(TITLE_H, s);
    let inner = cw - 2 * pad;
    let mut l = Layout::default();
    // The lists and the button column between them.
    let col_w = w.buttons[UP]
        .max(w.buttons[DOWN])
        .max(w.buttons[REMOVE])
        .max(w.buttons[CONFIGURE]);
    let lists_w = inner - col_w - 2 * pad;
    let active_w = lists_w * 11 / 20;
    let avail_w = lists_w - active_w;
    let col_x = pad + active_w + pad;
    let vx = col_x + col_w + pad;
    l.active_title = Rect::new(pad, pad, active_w, title_h);
    l.available_title = Rect::new(vx, pad, avail_w, title_h);
    let ly = pad + title_h + px(2, s);
    let list_h = LIST_ROWS * px(ROW_H, s) + 2;
    l.active = Rect::new(pad, ly, active_w, list_h);
    for (k, b) in [UP, DOWN, REMOVE].into_iter().enumerate() {
        l.buttons[b] = Rect::new(col_x, ly + k as i32 * (bh + gap), col_w, bh);
    }
    l.buttons[CONFIGURE] = Rect::new(col_x, l.active.bottom() - bh, col_w, bh);
    // Add lines up with Configure; the list above it holds whole rows (no row cut
    // in half at its bottom).
    l.buttons[ADD] = Rect::new(vx, l.buttons[CONFIGURE].y, w.buttons[ADD], bh);
    let row = px(ROW_H, s).max(1);
    let rows = ((l.buttons[ADD].y - gap - ly - 2) / row).max(1);
    l.available = Rect::new(vx, ly, avail_w, rows * row + 2);
    l.note = Rect::new(pad, l.active.bottom() + px(6, s), inner, px(NOTE_H, s));
    // The convolver.
    l.conv_title = Rect::new(pad, l.note.bottom() + px(12, s), inner, title_h);
    let fy = l.conv_title.bottom() + px(4, s);
    l.buttons[CLEAR] = Rect::new(cw - pad - w.buttons[CLEAR], fy, w.buttons[CLEAR], bh);
    l.buttons[BROWSE] = Rect::new(
        l.buttons[CLEAR].x - gap - w.buttons[BROWSE],
        fy,
        w.buttons[BROWSE],
        bh,
    );
    l.file_label = Rect::new(pad, fy, w.file_label, bh);
    let fx = l.file_label.right() + px(6, s);
    l.file = Rect::new(fx, fy, (l.buttons[BROWSE].x - gap - fx).max(0), bh);
    l.info = Rect::new(fx, l.file.bottom() + px(3, s), cw - pad - fx, px(INFO_H, s));
    let cy = l.info.bottom() + px(4, s);
    let check_h = px(CHECK_ROW, s);
    l.normalize = Rect::new(pad, cy, w.normalize, check_h);
    let ax = (l.normalize.right() + px(24, s)).max(pad + inner / 2);
    l.align = Rect::new(ax, cy, w.align.min(cw - pad - ax), check_h);
    let sh = px(SLIDER_H, s);
    let rows = [
        cy + check_h + px(6, s),
        cy + check_h + px(6, s) + sh + px(4, s),
    ];
    let sx = pad + w.slider_label + px(12, s);
    let vx2 = cw - pad - w.value;
    let slider = |y: i32| Rect::new(sx, y, (vx2 - px(12, s) - sx).max(0), sh);
    l.trim_label = Rect::new(pad, rows[0], w.slider_label, sh);
    l.trim = slider(rows[0]);
    l.trim_value = Rect::new(vx2, rows[0], w.value, sh);
    l.mix_label = Rect::new(pad, rows[1], w.slider_label, sh);
    l.mix = slider(rows[1]);
    l.mix_value = Rect::new(vx2, rows[1], w.value, sh);
    // Bottom row.
    let by = ch - pad - bh;
    l.preset_label = Rect::new(pad, by, w.preset_label, bh);
    l.combo = Rect::new(l.preset_label.right() + px(6, s), by, px(COMBO_W, s), bh);
    l.buttons[SAVE] = Rect::new(l.combo.right() + gap, by, w.buttons[SAVE], bh);
    l.buttons[DELETE] = Rect::new(l.buttons[SAVE].right() + gap, by, w.buttons[DELETE], bh);
    l.buttons[CLOSE] = Rect::new(cw - pad - w.buttons[CLOSE], by, w.buttons[CLOSE], bh);
    l
}

fn gain_frac(db: f32) -> f32 {
    (snap_gain(db) - MIN_GAIN_DB) / (MAX_GAIN_DB - MIN_GAIN_DB)
}

pub struct DspManager {
    pub d: DialogWin,
    s: DspState,
    ir: IrInfo,
    active: LineList,
    available: LineList,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    hot: Hot,
    drag: Option<Slider>,
    wheel: i32,
    menu: Option<DialogMenu>,
    name_edit: Option<Edit>,
    naming: bool,
    l: Layout,
}

impl DspManager {
    pub fn open(owner: WindowId, env: &Env, state: DspState, ir: IrInfo) -> Option<DspManager> {
        let d = DialogWin::create(owner, t!("dsp_manager.title"), CLIENT, CLIENT, false, env.t)?;
        let mut dlg = DspManager {
            d,
            s: state,
            ir,
            active: LineList::new(None),
            available: LineList::new(None),
            buttons: Buttons::new(&button_labels(), Some(CLOSE)),
            focus: Focus::Active,
            cues: false,
            hot: Hot::None,
            drag: None,
            wheel: 0,
            menu: None,
            name_edit: None,
            naming: false,
            l: Layout::default(),
        };
        dlg.sync_lists();
        if dlg.active.len > 0 {
            dlg.active.select(0);
        }
        dlg.layout(env);
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The preset list, while open.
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
        match (&self.name_edit, self.naming) {
            (Some(e), true) => e.focus(),
            _ => self.d.win.focus(),
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        if let Some(e) = self.name_edit.as_mut() {
            style_edit(e, self.d.win, env.t, self.d.scale, env.t.control_bg);
        }
        if let Some(m) = &self.menu {
            m.win().invalidate();
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): title, cue banner, layout.
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dsp_manager.title"));
        if let Some(e) = &self.name_edit {
            e.set_cue(t!("dsp_manager.name_cue"));
        }
        self.layout(env);
    }

    /// The settings changed elsewhere (Equalizer, Parametric EQ, the Playback
    /// menu, a reloaded `config.toml`): show `state`. Sends nothing.
    pub fn set_state(&mut self, state: DspState) {
        if state != self.s {
            self.s = state;
            self.sync_lists();
            self.update_enabled();
            self.d.win.invalidate();
        }
    }

    /// What the application knows about the impulse response file.
    pub fn set_ir(&mut self, ir: IrInfo) {
        self.ir = ir;
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(s, &Widths::measure(env.gfx, s));
        self.buttons.labels = button_labels().to_vec();
        self.buttons.rects = self.l.buttons.to_vec();
        self.active.set_rect(self.l.active, s);
        self.available.set_rect(self.l.available, s);
        if let Some(e) = &self.name_edit {
            e.set_rect(controls::edit_child_rect(self.l.combo, s));
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn sync_lists(&mut self) {
        self.active.set_len(self.s.active().len());
        self.available.set_len(self.s.available().len());
        if self.available.selected.is_none() && self.available.len > 0 {
            self.available.selected = Some(0);
        }
    }

    fn update_enabled(&mut self) {
        let n = self.active.len;
        let sel = self.active.selected.filter(|&i| i < n);
        let mut off = [false; BUTTONS];
        off[UP] = sel.is_none_or(|i| i == 0);
        off[DOWN] = sel.is_none_or(|i| i + 1 >= n);
        off[REMOVE] = sel.is_none();
        off[CONFIGURE] = !sel
            .and_then(|i| self.s.active().get(i).copied())
            .is_some_and(|e| self.s.can_configure(e));
        off[ADD] = self.available.selected.is_none() || self.available.len == 0;
        off[CLEAR] = self.s.file.trim().is_empty();
        off[SAVE] = self.naming && valid_name(&self.name_text()).is_none();
        off[DELETE] = self.s.matching_preset().is_none();
        self.buttons.disabled = off.to_vec();
    }

    fn changed(&mut self, out: &mut Vec<Action>) {
        out.push(Action::DspChanged(Box::new(self.s.clone())));
        self.sync_lists();
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn selected_active(&self) -> Option<Effect> {
        self.active
            .selected
            .and_then(|i| self.s.active().get(i).copied())
    }

    fn press(&mut self, env: &Env, b: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(b).copied().unwrap_or(false) {
            return;
        }
        match b {
            UP | DOWN => self.move_selected(b == UP, out),
            REMOVE => self.remove_selected(out),
            CONFIGURE => self.configure(out),
            ADD => self.add_selected(out),
            BROWSE => out.push(Action::ConvolverBrowse),
            CLEAR => {
                self.s.file.clear();
                self.ir = IrInfo::None;
                self.changed(out);
            }
            SAVE => {
                if self.naming {
                    self.end_naming(true, out);
                } else {
                    self.begin_naming(env);
                }
            }
            DELETE => {
                if let Some(i) = self.s.matching_preset() {
                    self.s.delete_preset(i);
                    self.changed(out);
                }
            }
            _ => out.push(Action::Close),
        }
    }

    fn move_selected(&mut self, up: bool, out: &mut Vec<Action>) {
        let Some(i) = self.active.selected else {
            return;
        };
        if let Some(j) = self.s.move_by(i, up) {
            self.active.select(j);
            self.changed(out);
        }
    }

    fn remove_selected(&mut self, out: &mut Vec<Action>) {
        let Some(i) = self.active.selected else {
            return;
        };
        if let Some(e) = self.s.remove(i) {
            self.sync_lists();
            if let Some(j) = self.s.available().iter().position(|x| *x == e) {
                self.available.select(j);
            }
            self.changed(out);
        }
    }

    fn add_selected(&mut self, out: &mut Vec<Action>) {
        let Some(e) = self
            .available
            .selected
            .and_then(|i| self.s.available().get(i).copied())
        else {
            return;
        };
        let at = self.s.add(e);
        self.sync_lists();
        self.active.select(at);
        self.changed(out);
    }

    fn toggle_row(&mut self, i: usize, out: &mut Vec<Action>) {
        if self.s.toggle(i) {
            self.changed(out);
        }
    }

    fn configure(&mut self, out: &mut Vec<Action>) {
        match self.selected_active() {
            Some(Effect::Convolver) => {
                self.cues = true;
                self.set_focus(Focus::Button(BROWSE), out);
            }
            Some(e) => out.push(Action::DspConfigure(e)),
            None => {}
        }
    }

    fn set_gain(&mut self, db: f32, out: &mut Vec<Action>) {
        if self.s.set_gain(db) {
            self.changed(out);
        }
    }

    fn set_mix(&mut self, p: i32, out: &mut Vec<Action>) {
        if self.s.set_mix(p) {
            self.changed(out);
        }
    }

    fn step_slider(&mut self, which: Slider, steps: i32, out: &mut Vec<Action>) {
        match which {
            Slider::Trim => self.set_gain(self.s.gain_db + steps as f32 * TRIM_STEP, out),
            Slider::Mix => self.set_mix(self.s.mix as i32 + steps, out),
        }
    }

    fn drag_to(&mut self, which: Slider, x: i32, out: &mut Vec<Action>) {
        let s = self.d.scale;
        match which {
            Slider::Trim => {
                let f = slider_frac_at(self.l.trim, x, s);
                self.set_gain(MIN_GAIN_DB + f * (MAX_GAIN_DB - MIN_GAIN_DB), out);
            }
            Slider::Mix => {
                let f = slider_frac_at(self.l.mix, x, s);
                self.set_mix((f * 100.0).round() as i32, out);
            }
        }
    }

    fn name_text(&self) -> String {
        self.name_edit
            .as_ref()
            .map(|e| e.text())
            .unwrap_or_default()
    }

    /// Save…: the name box replaces the combo, holding the shown preset's name.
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
                    e.set_cue(t!("dsp_manager.name_cue"));
                    self.name_edit = Some(e);
                }
                Err(e) => {
                    crate::log_error!("DSP manager name box: {e}");
                    return;
                }
            }
        }
        self.naming = true;
        self.focus = Focus::Combo;
        self.hot = Hot::None;
        let text = self
            .s
            .matching_preset()
            .and_then(|i| self.s.presets.get(i))
            .map(|p| p.name.clone())
            .unwrap_or_default();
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
        match valid_name(&text).filter(|_| commit) {
            Some(name) if self.s.save_preset(&name) => self.changed(out),
            _ => {
                self.update_enabled();
                self.d.win.invalidate();
            }
        }
    }

    fn preset_menu(&self) -> Menu {
        let cur = self.s.matching_preset();
        if self.s.presets.is_empty() {
            return Menu::new(vec![Item::cmd(
                t!("dsp_manager.no_presets"),
                Cmd::DspChoice(0),
            )
            .enabled(false)]);
        }
        Menu::new(
            self.s
                .presets
                .iter()
                .enumerate()
                .map(|(i, p)| Item::cmd(&p.name, Cmd::DspChoice(i as u16)).checked(cur == Some(i)))
                .collect(),
        )
    }

    fn open_menu(&mut self, env: &Env, keyboard: bool) {
        if self.naming || self.menu.is_some() {
            return;
        }
        self.menu = DialogMenu::open(
            self.d.win,
            self.preset_menu(),
            self.l.combo,
            keyboard,
            env,
            self.d.scale,
        );
        if keyboard {
            let hot = self.s.matching_preset();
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

    /// Tab order: Active, its buttons, Available, Add, the convolver's controls,
    /// the preset row, Close (disabled buttons are skipped).
    fn focus_order(&self) -> Vec<Focus> {
        let b = |i: usize| Focus::Button(i);
        let all = [
            Focus::Active,
            b(UP),
            b(DOWN),
            b(REMOVE),
            b(CONFIGURE),
            Focus::Available,
            b(ADD),
            b(BROWSE),
            b(CLEAR),
            Focus::Normalize,
            Focus::Align,
            Focus::Trim,
            Focus::Mix,
            Focus::Combo,
            b(SAVE),
            b(DELETE),
            b(CLOSE),
        ];
        all.into_iter()
            .filter(|f| match f {
                Focus::Button(i) => !self.buttons.disabled.get(*i).copied().unwrap_or(false),
                _ => true,
            })
            .collect()
    }

    fn next_focus(&mut self, back: bool, out: &mut Vec<Action>) {
        self.cues = true;
        let order = self.focus_order();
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
                        if let Cmd::DspChoice(i) = cmd {
                            if self.s.load_preset(usize::from(i)) {
                                self.changed(out);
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
                self.on_wheel(delta, x, y, out);
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some(which) = self.drag {
                    self.drag_to(which, x, out);
                    return Some(0);
                }
                let mut changed = self.buttons.hover_at(x, y);
                changed |= self.active.mouse_move(x, y);
                changed |= self.available.mouse_move(x, y);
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
                self.active.mouse_leave();
                self.available.mouse_leave();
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
                self.active.mouse_up();
                self.available.mouse_up();
                if let Some(b) = self.buttons.release(x, y) {
                    self.press(env, b, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.drag = None;
                self.active.mouse_up();
                self.available.mouse_up();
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
                self.end_naming(false, out);
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    fn hot_at(&self, x: i32, y: i32) -> Hot {
        let l = &self.l;
        if l.normalize.contains(x, y) {
            Hot::Normalize
        } else if l.align.contains(x, y) {
            Hot::Align
        } else if l.trim.contains(x, y) {
            Hot::Trim
        } else if l.mix.contains(x, y) {
            Hot::Mix
        } else if !self.naming && l.combo.contains(x, y) {
            Hot::Combo
        } else {
            Hot::None
        }
    }

    fn on_wheel(&mut self, delta: i32, x: i32, y: i32, out: &mut Vec<Action>) {
        let lines = window::wheel_scroll_lines();
        if self.l.active.contains(x, y) {
            self.active.wheel(delta, lines);
            self.d.win.invalidate();
            return;
        }
        if self.l.available.contains(x, y) {
            self.available.wheel(delta, lines);
            self.d.win.invalidate();
            return;
        }
        let which = if self.l.trim.contains(x, y) {
            Slider::Trim
        } else if self.l.mix.contains(x, y) {
            Slider::Mix
        } else {
            match self.focus {
                Focus::Trim => Slider::Trim,
                Focus::Mix => Slider::Mix,
                _ => return,
            }
        };
        self.wheel += delta;
        let notches = self.wheel / 120;
        if notches != 0 {
            self.wheel -= notches * 120;
            self.step_slider(which, notches, out);
        }
    }

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool, out: &mut Vec<Action>) {
        if self.naming && !self.l.combo.contains(x, y) {
            self.end_naming(true, out);
        }
        if let Some(i) = self.buttons.at(x, y) {
            self.buttons.pressed = Some(i);
            self.buttons.hover = Some(i);
            self.set_focus(Focus::Button(i), out);
            self.d.win.set_capture();
            return;
        }
        let s = self.d.scale;
        if self.l.active.contains(x, y) {
            self.set_focus(Focus::Active, out);
            match self.active.mouse_down(x, y) {
                Press::Row(i) => {
                    let on_box = x < self.active.rows_rect().x + px(ROW_CHECK, s);
                    if on_box {
                        self.toggle_row(i, out);
                    } else if double {
                        self.configure(out);
                    }
                }
                Press::Thumb => self.d.win.set_capture(),
                _ => {}
            }
            self.update_enabled();
            self.d.win.invalidate();
            return;
        }
        if self.l.available.contains(x, y) {
            self.set_focus(Focus::Available, out);
            match self.available.mouse_down(x, y) {
                Press::Row(_) if double => self.add_selected(out),
                Press::Thumb => self.d.win.set_capture(),
                _ => {}
            }
            self.update_enabled();
            self.d.win.invalidate();
            return;
        }
        match self.hot_at(x, y) {
            Hot::Normalize => {
                self.set_focus(Focus::Normalize, out);
                self.s.normalize = !self.s.normalize;
                self.changed(out);
            }
            Hot::Align => {
                self.set_focus(Focus::Align, out);
                self.s.align = !self.s.align;
                self.changed(out);
            }
            Hot::Trim => {
                self.set_focus(Focus::Trim, out);
                self.drag = Some(Slider::Trim);
                self.d.win.set_capture();
                if double {
                    self.set_gain(0.0, out);
                } else {
                    self.drag_to(Slider::Trim, x, out);
                }
            }
            Hot::Mix => {
                self.set_focus(Focus::Mix, out);
                self.drag = Some(Slider::Mix);
                self.d.win.set_capture();
                self.drag_to(Slider::Mix, x, out);
            }
            Hot::Combo => {
                self.set_focus(Focus::Combo, out);
                self.open_menu(env, false);
            }
            Hot::None => {}
        }
        self.d.win.invalidate();
    }

    /// A key while the window (not the name box) has the focus; false when unused.
    fn key(&mut self, env: &Env, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        if mods.alt && !(vk == VK_DOWN && self.focus == Focus::Combo) {
            return false;
        }
        match vk {
            VK_TAB if !mods.ctrl => {
                self.next_focus(mods.shift, out);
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
        if nav || vk == VK_SPACE || vk == VK_DELETE {
            self.cues = true;
        }
        match self.focus {
            Focus::Active => match vk {
                VK_UP | VK_DOWN if mods.ctrl => self.move_selected(vk == VK_UP, out),
                VK_SPACE => {
                    if let Some(i) = self.active.selected {
                        self.toggle_row(i, out);
                    }
                }
                VK_DELETE => self.remove_selected(out),
                VK_RETURN => self.configure(out),
                _ if nav => {
                    if self.active.key(vk) {
                        self.update_enabled();
                    }
                    self.d.win.invalidate();
                }
                _ => return false,
            },
            Focus::Available => match vk {
                VK_RETURN | VK_SPACE => self.add_selected(out),
                _ if nav => {
                    if self.available.key(vk) {
                        self.update_enabled();
                    }
                    self.d.win.invalidate();
                }
                _ => return false,
            },
            Focus::Button(b) => match vk {
                VK_RETURN | VK_SPACE => self.press(env, b, out),
                _ => return false,
            },
            Focus::Normalize | Focus::Align => match vk {
                VK_SPACE => {
                    if self.focus == Focus::Normalize {
                        self.s.normalize = !self.s.normalize;
                    } else {
                        self.s.align = !self.s.align;
                    }
                    self.changed(out);
                }
                VK_RETURN => out.push(Action::Close),
                _ => return false,
            },
            Focus::Trim | Focus::Mix => {
                let which = if self.focus == Focus::Trim {
                    Slider::Trim
                } else {
                    Slider::Mix
                };
                let page = match which {
                    Slider::Trim => (TRIM_PAGE / TRIM_STEP) as i32,
                    Slider::Mix => MIX_PAGE,
                };
                match vk {
                    VK_LEFT | VK_DOWN => self.step_slider(which, -1, out),
                    VK_RIGHT | VK_UP => self.step_slider(which, 1, out),
                    VK_NEXT => self.step_slider(which, -page, out),
                    VK_PRIOR => self.step_slider(which, page, out),
                    VK_HOME => match which {
                        Slider::Trim => self.set_gain(MIN_GAIN_DB, out),
                        Slider::Mix => self.set_mix(0, out),
                    },
                    VK_END => match which {
                        Slider::Trim => self.set_gain(MAX_GAIN_DB, out),
                        Slider::Mix => self.set_mix(100, out),
                    },
                    VK_RETURN => out.push(Action::Close),
                    _ => return false,
                }
            }
            Focus::Combo => match vk {
                VK_SPACE | VK_RETURN | VK_F4 | VK_DOWN => self.open_menu(env, true),
                _ => return false,
            },
        }
        true
    }

    fn paint(&mut self, env: &Env) {
        let focused = self.d.win.has_focus();
        let edit_focus = self.naming && self.name_edit.as_ref().is_some_and(|e| e.has_focus());
        let cue = |f: Focus| focused && self.cues && self.focus == f;
        let thumb = |which: Slider, hot: Hot| {
            if self.drag == Some(which) {
                ThumbState::Drag
            } else if self.hot == hot {
                ThumbState::Hover
            } else {
                ThumbState::Normal
            }
        };
        let p = Paint {
            l: &self.l,
            s: &self.s,
            ir: &self.ir,
            active: &self.active,
            available: &self.available,
            active_focus: focused && self.focus == Focus::Active,
            available_focus: focused && self.focus == Focus::Available,
            buttons: &self.buttons,
            button_focus: match self.focus {
                Focus::Button(b) if focused && self.cues => Some(b),
                _ => None,
            },
            normalize: CheckLook {
                checked: self.s.normalize,
                hover: self.hot == Hot::Normalize,
                focused: cue(Focus::Normalize),
                disabled: false,
            },
            align: CheckLook {
                checked: self.s.align,
                hover: self.hot == Hot::Align,
                focused: cue(Focus::Align),
                disabled: false,
            },
            trim: SliderLook {
                thumb: thumb(Slider::Trim, Hot::Trim),
                focused: cue(Focus::Trim),
                hide_disabled_thumb: false,
            },
            mix: SliderLook {
                thumb: thumb(Slider::Mix, Hot::Mix),
                focused: cue(Focus::Mix),
                hide_disabled_thumb: false,
            },
            combo: ComboLook {
                hover: self.hot == Hot::Combo,
                open: self.menu.is_some(),
                focused: (focused && self.focus == Focus::Combo) || edit_focus,
                disabled: false,
            },
            naming: self.naming,
            scale: self.d.scale,
        };
        let DspManager { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

struct Paint<'a> {
    l: &'a Layout,
    s: &'a DspState,
    ir: &'a IrInfo,
    active: &'a LineList,
    available: &'a LineList,
    active_focus: bool,
    available_focus: bool,
    buttons: &'a Buttons,
    button_focus: Option<usize>,
    normalize: CheckLook,
    align: CheckLook,
    trim: SliderLook,
    mix: SliderLook,
    combo: ComboLook,
    /// The name box covers the combo.
    naming: bool,
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    let s = p.scale;
    let l = p.l;
    c.fill(
        Rect::new(0, 0, px(CLIENT.0, s), px(CLIENT.1, s)),
        t.chrome_bg,
    );
    let title = |r: Rect, text: &str| c.text(text, r, &cx.style_w(t.text, W_SEMIBOLD));
    title(l.active_title, t!("dsp_manager.active"));
    title(l.available_title, t!("dsp_manager.available"));
    let active = p.s.active();
    let check_pad = px(6, s);
    let lang = i18n::lang();
    p.active
        .draw_rows(&cx, p.active_focus, |i, r, main_c, second_c| {
            let Some(e) = active.get(i).copied() else {
                return;
            };
            let look = CheckLook {
                checked: p.s.is_enabled(e),
                ..CheckLook::default()
            };
            let row = Rect::new(r.x + check_pad, r.y, px(CHECK_BOX, s), r.h);
            controls::draw_checkbox(&cx, row, "", look);
            let tx = r.x + px(ROW_CHECK, s);
            let mut right = r.right() - check_pad;
            // A plugin's state at the right.
            if let Some(pl) = e.plugin().and_then(|id| p.s.plugin(id)) {
                let state = status_short_in(lang, &pl.status);
                let w = cx.measure(state, W_REGULAR);
                let x = (right - w).max(tx);
                cx.text_right(state, Rect::new(x, r.y, right - x, r.h), second_c);
                right = x - px(8, s);
            }
            cx.text(
                &p.s.label(e),
                Rect::new(tx, r.y, (right - tx).max(0), r.h),
                main_c,
            );
        });
    let available = p.s.available();
    p.available.draw(&cx, p.available_focus, |i| {
        let Some(e) = available.get(i).copied() else {
            return (String::new(), String::new());
        };
        let vendor = e
            .plugin()
            .and_then(|id| p.s.plugin(id))
            .map(|pl| pl.vendor.trim().to_string())
            .unwrap_or_default();
        (p.s.label(e), vendor)
    });
    let selected = p.active.selected.and_then(|i| active.get(i).copied());
    cx.text(&p.s.note_in(lang, selected), l.note, t.text_secondary);
    // The convolver.
    title(l.conv_title, t!("dsp_manager.convolver"));
    cx.text(t!("dsp_manager.impulse"), l.file_label, t.text);
    let inner = controls::draw_edit_frame(&cx, l.file, false);
    let (name, real) = file_text(&p.s.file);
    let text_r = Rect::new(
        inner.x + px(5, s),
        inner.y,
        (inner.w - px(10, s)).max(0),
        inner.h,
    );
    cx.text(&name, text_r, if real { t.text } else { t.text_secondary });
    let info = if p.s.file.trim().is_empty() {
        IrInfo::None
    } else {
        p.ir.clone()
    };
    let info_c = if matches!(info, IrInfo::Failed(_)) {
        t.text
    } else {
        t.text_secondary
    };
    cx.text(&info.text(), l.info, info_c);
    controls::draw_checkbox(&cx, l.normalize, t!("dsp_manager.normalize"), p.normalize);
    controls::draw_checkbox(&cx, l.align, t!("dsp_manager.align"), p.align);
    cx.text(t!("dsp_manager.trim"), l.trim_label, t.text);
    controls::draw_slider(&cx, l.trim, gain_frac(p.s.gain_db), p.trim);
    cx.text_right(&format_gain(p.s.gain_db), l.trim_value, t.text);
    cx.text(t!("dsp_manager.mix"), l.mix_label, t.text);
    controls::draw_slider(&cx, l.mix, p.s.mix.min(100) as f32 / 100.0, p.mix);
    let percent = percent_text(i18n::lang(), p.s.mix.min(100));
    cx.text_right(&percent, l.mix_value, t.text);
    // Bottom row.
    cx.text(t!("dsp_manager.preset"), l.preset_label, t.text);
    if p.naming {
        controls::draw_edit_frame(&cx, l.combo, true);
    } else {
        let shown =
            p.s.matching_preset()
                .and_then(|i| p.s.presets.get(i))
                .map_or(t!("dsp_manager.preset_none"), |p| p.name.as_str());
        controls::draw_combo(&cx, l.combo, shown, p.combo);
    }
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot variants (`--dialog dsp-manager[:convolver|error|restoration]`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Demo {
    /// The default chain, the crossfeed off, no impulse response.
    Chain,
    /// The convolver in the chain with a loaded impulse response.
    Convolver,
    /// The convolver's file cannot be used.
    Error,
    /// Click and hum removal at the front of the chain (Faz 48).
    Restoration,
    /// VST3 plugins (Faz 38): two in the chain (one selected, with its latency),
    /// one blocked, more available with their vendors (fake data).
    Plugins,
}

impl Demo {
    pub fn parse(variant: Option<&str>) -> Demo {
        match variant {
            Some("convolver") => Demo::Convolver,
            Some("error") => Demo::Error,
            Some("restoration") => Demo::Restoration,
            Some("vst3") => Demo::Plugins,
            _ => Demo::Chain,
        }
    }
}

/// The fake plugins of the snapshots (no real products).
pub fn demo_plugins() -> Vec<PluginEntry> {
    let entry = |n: u32, name: &str, vendor: &str, status: Status| PluginEntry {
        id: Tuid::new(0x4C6F_7265, 0x6D44_656D, 0x6F00_0000, n),
        name: name.into(),
        vendor: vendor.into(),
        addable: !matches!(status, Status::Blocked),
        status,
    };
    vec![
        entry(
            1,
            "Plate Reverb",
            "Example Audio",
            Status::Ready { latency: 256 },
        ),
        entry(2, "Tape Saturator", "Example Audio", Status::Idle),
        entry(3, "Glitchy Delay", "Sample Works", Status::Blocked),
        entry(4, "Stereo Imager", "Sample Works", Status::Idle),
        entry(5, "Soft Limiter", "Northwind Lab", Status::Idle),
    ]
}

fn demo_state(demo: Demo) -> (DspState, IrInfo) {
    let mut d = DspSettings {
        eq_enabled: true,
        chain_presets: vec![
            ChainPreset {
                name: "Headphones".into(),
                chain: vec!["parametric_eq".into(), "crossfeed".into()],
                enabled: vec!["parametric_eq".into(), "crossfeed".into()],
            },
            ChainPreset {
                name: "Room".into(),
                chain: vec!["equalizer".into(), "convolver".into()],
                enabled: vec!["equalizer".into(), "convolver".into()],
            },
        ],
        ..DspSettings::default()
    };
    d.peq_enabled = true;
    let ir = match demo {
        Demo::Chain => IrInfo::None,
        Demo::Convolver => {
            d.set_effects(&[Effect::Equalizer, Effect::Convolver]);
            d.convolver_enabled = true;
            d.convolver_file = r"C:\Users\Public\Impulses\Living room (left-right).wav".into();
            d.convolver_gain_db = -3.0;
            d.convolver_mix = 80;
            d.convolver_align = true;
            IrInfo::Ready {
                channels: 2,
                seconds: 2.0,
                rate: 48_000,
            }
        }
        Demo::Error => {
            d.set_effects(&[
                Effect::Equalizer,
                Effect::ParametricEq,
                Effect::Crossfeed,
                Effect::Convolver,
            ]);
            d.convolver_enabled = true;
            d.convolver_file = r"D:\Impulses\Hall 5.1.wav".into();
            IrInfo::Failed(IrError::Channels(6))
        }
        Demo::Restoration => {
            d.set_effects(&[
                Effect::DeClick,
                Effect::DeHum,
                Effect::Equalizer,
                Effect::ParametricEq,
                Effect::Crossfeed,
            ]);
            d.declick_enabled = true;
            d.dehum_enabled = true;
            IrInfo::None
        }
        Demo::Plugins => {
            let p = demo_plugins();
            d.set_effects(&[
                Effect::Equalizer,
                Effect::Vst3(p[0].id),
                Effect::Crossfeed,
                Effect::Vst3(p[2].id),
            ]);
            IrInfo::None
        }
    };
    let mut s = DspState::from_settings(&d);
    if demo == Demo::Plugins {
        s.plugins = demo_plugins();
    }
    (s, ir)
}

/// Snapshot mode (§20.2): the window for `demo` with the keyboard on the Active
/// list.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, demo: Demo) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let l = compute_layout(scale, &Widths::measure(gfx, scale));
    let (s, ir) = demo_state(demo);
    let mut active = LineList::new(None);
    active.set_rect(l.active, scale);
    active.set_len(s.active().len());
    active.select(match demo {
        Demo::Convolver | Demo::Restoration | Demo::Plugins => 1,
        _ => 0,
    });
    let mut available = LineList::new(None);
    available.set_rect(l.available, scale);
    available.set_len(s.available().len());
    available.selected = (available.len > 0).then_some(0);
    let mut buttons = Buttons::new(&button_labels(), Some(CLOSE));
    buttons.rects = l.buttons.to_vec();
    let n = active.len;
    let sel = active.selected.unwrap_or(0);
    let mut off = [false; BUTTONS];
    off[UP] = sel == 0;
    off[DOWN] = sel + 1 >= n;
    off[ADD] = available.len == 0;
    off[CLEAR] = s.file.is_empty();
    off[DELETE] = s.matching_preset().is_none();
    buttons.disabled = off.to_vec();
    let p = Paint {
        l: &l,
        s: &s,
        ir: &ir,
        active: &active,
        available: &available,
        active_focus: true,
        available_focus: false,
        buttons: &buttons,
        button_focus: None,
        normalize: CheckLook {
            checked: s.normalize,
            ..CheckLook::default()
        },
        align: CheckLook {
            checked: s.align,
            ..CheckLook::default()
        },
        trim: SliderLook::default(),
        mix: SliderLook::default(),
        combo: ComboLook::default(),
        naming: false,
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::chain;

    fn state() -> DspState {
        DspState::from_settings(&DspSettings::default())
    }

    #[test]
    fn the_state_maps_the_settings_both_ways() {
        let mut d = DspSettings {
            chain: vec!["crossfeed".into(), "vst3:Later".into(), "equalizer".into()],
            eq_enabled: true,
            convolver_file: "ir.wav".into(),
            convolver_gain_db: -6.5,
            convolver_mix: 40,
            convolver_align: true,
            convolver_normalize: false,
            ..DspSettings::default()
        };
        d.save_chain_preset("A");
        let s = DspState::from_settings(&d);
        assert_eq!(s.active(), [Effect::Crossfeed, Effect::Equalizer]);
        assert_eq!(
            s.available(),
            [
                Effect::DeClick,
                Effect::DeHum,
                Effect::ParametricEq,
                Effect::Convolver
            ]
        );
        let mut back = DspSettings::default();
        s.apply_to(&mut back);
        assert_eq!(back, d);
        // Moving keeps the unknown name after the known ones.
        let mut s = s;
        assert_eq!(s.move_by(1, true), Some(0));
        assert_eq!(s.chain, ["equalizer", "crossfeed", "vst3:Later"]);
        assert_eq!(s.move_by(0, true), None);
        assert_eq!(s.move_by(1, false), None);
    }

    #[test]
    fn remove_add_and_toggle_follow_the_chain() {
        let mut s = state();
        assert_eq!(s.active(), chain::DEFAULT_CHAIN);
        s.enabled[index(Effect::ParametricEq)] = true;
        // Remove switches off; the effect becomes available.
        assert_eq!(s.remove(1), Some(Effect::ParametricEq));
        assert!(!s.is_enabled(Effect::ParametricEq));
        assert_eq!(
            s.available(),
            [
                Effect::DeClick,
                Effect::DeHum,
                Effect::ParametricEq,
                Effect::Convolver
            ]
        );
        assert_eq!(s.remove(5), None);
        // Add puts it last, switched on.
        assert_eq!(s.add(Effect::Convolver), 2);
        assert!(s.is_enabled(Effect::Convolver));
        assert_eq!(
            s.active(),
            [Effect::Equalizer, Effect::Crossfeed, Effect::Convolver]
        );
        assert!(s.toggle(0));
        assert!(s.is_enabled(Effect::Equalizer));
        assert!(!s.toggle(7));
        // Faz 48: the restoration effects are added like any other, and their
        // switches go back to the settings.
        assert_eq!(s.add(Effect::DeHum), 3);
        assert_eq!(s.add(Effect::DeClick), 4);
        assert!(s.is_enabled(Effect::DeClick) && s.is_enabled(Effect::DeHum));
        let mut d = DspSettings::default();
        s.apply_to(&mut d);
        assert!(d.declick_enabled && d.dehum_enabled);
        assert!(d.is_on(Effect::DeClick) && d.is_on(Effect::DeHum));
        assert_eq!(s.remove(4), Some(Effect::DeClick));
        s.apply_to(&mut d);
        assert!(!d.declick_enabled && !d.effects().contains(&Effect::DeClick));
    }

    #[test]
    fn presets_save_match_load_and_delete() {
        let mut s = state();
        assert_eq!(s.matching_preset(), None);
        assert!(s.save_preset("Plain"));
        assert_eq!(s.matching_preset(), Some(0));
        s.add(Effect::Convolver);
        assert_eq!(s.matching_preset(), None, "the chain changed");
        assert!(s.save_preset("Room"));
        assert_eq!(s.matching_preset(), Some(1));
        assert!(s.load_preset(0));
        assert_eq!(s.active(), chain::DEFAULT_CHAIN);
        assert!(!s.is_enabled(Effect::Convolver));
        assert_eq!(s.matching_preset(), Some(0));
        assert!(s.delete_preset(0));
        assert_eq!(s.presets.len(), 1);
        assert!(!s.load_preset(3));
        assert_eq!(valid_name("  "), None);
        assert_eq!(valid_name(" Room "), Some("Room".into()));
        assert_eq!(
            valid_name(&"x".repeat(60)).map(|n| n.len()),
            Some(MAX_NAME_CHARS)
        );
    }

    #[test]
    fn trim_and_mix_stay_on_their_grids() {
        let mut s = state();
        assert!(s.set_gain(-3.3));
        assert_eq!(s.gain_db, -3.5);
        assert!(!s.set_gain(-3.4));
        s.set_gain(99.0);
        assert_eq!(s.gain_db, MAX_GAIN_DB);
        s.set_gain(f32::NAN);
        assert_eq!(s.gain_db, 0.0);
        assert!(s.set_mix(40));
        assert!(s.set_mix(150));
        assert_eq!(s.mix, 100);
        s.set_mix(-4);
        assert_eq!(s.mix, 0);
        assert_eq!(gain_frac(MIN_GAIN_DB), 0.0);
        assert_eq!(gain_frac(MAX_GAIN_DB), 1.0);
    }

    #[test]
    fn texts_in_both_languages() {
        for lang in [Lang::En, Lang::Tr] {
            for e in Effect::ALL {
                assert!(!effect_label_in(lang, e).is_empty());
            }
            let ready = IrInfo::Ready {
                channels: 4,
                seconds: 2.0,
                rate: 48_000,
            };
            let text = ready.text_in(lang);
            assert!(text.contains("2.00") && text.contains("48000"), "{text}");
            for e in [
                IrError::NotFound,
                IrError::Unreadable("bad header".into()),
                IrError::Channels(3),
                IrError::TooLong,
                IrError::Empty,
                IrError::Silent,
            ] {
                let t = IrInfo::Failed(e).text_in(lang);
                assert!(!t.contains(['{', '}']), "{t}");
            }
            for info in [IrInfo::None, IrInfo::Loading] {
                assert!(!info.text_in(lang).is_empty());
            }
            assert!(gain_text(lang, -3.0).contains("3.0"));
            assert!(percent_text(lang, 80).contains("80"));
        }
        assert_ne!(
            text_in(Lang::Tr, "dsp_manager.title"),
            text_in(Lang::En, "dsp_manager.title")
        );
        assert_eq!(gain_text(Lang::En, -3.0), "\u{2212}3.0 dB");
        assert_eq!(gain_text(Lang::En, 0.0), "0.0 dB");
        assert_eq!(gain_text(Lang::En, 2.5), "+2.5 dB");
        assert_eq!(percent_text(Lang::Tr, 80), "%80");
        assert_eq!(
            IrInfo::Failed(IrError::Channels(6)).text_in(Lang::En),
            "Not used: 6 channels (1, 2 or 4 are supported). Audio passes through unchanged."
        );
        assert_eq!(file_text(r"C:\IR\room.wav"), ("room.wav".into(), true));
        assert!(!file_text("").1);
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
                let all = [
                    l.active,
                    l.available,
                    l.note,
                    l.conv_title,
                    l.file_label,
                    l.file,
                    l.info,
                    l.normalize,
                    l.align,
                    l.trim_label,
                    l.trim,
                    l.trim_value,
                    l.mix,
                    l.mix_value,
                    l.preset_label,
                    l.combo,
                ];
                for r in all.iter().chain(l.buttons.iter()) {
                    assert!(inside(*r), "{lang:?} {s}: {r:?} outside the window");
                }
                // Top to bottom without overlaps.
                assert!(
                    l.buttons[REMOVE].bottom() <= l.buttons[CONFIGURE].y,
                    "{lang:?} {s}"
                );
                assert!(l.buttons[ADD].bottom() <= l.active.bottom());
                assert!(l.active.bottom() <= l.note.y);
                assert!(l.note.bottom() < l.conv_title.y);
                assert!(l.info.bottom() <= l.normalize.y);
                assert!(l.normalize.right() <= l.align.x, "{lang:?} {s}");
                assert!(l.align.right() <= cw - pad, "{lang:?} {s}");
                assert!(l.align.w >= w.align, "{lang:?} {s}: align label clipped");
                assert!(l.mix.bottom() + px(8, s) <= l.combo.y);
                // The lists and the column do not touch; the boxes keep room.
                assert!(l.active.right() < l.buttons[UP].x);
                assert!(l.buttons[UP].right() < l.available.x);
                assert!(
                    l.file.w >= px(150, s),
                    "{lang:?} {s}: file box {}",
                    l.file.w
                );
                assert!(l.trim.w >= px(200, s));
                assert!(l.buttons[DELETE].right() + px(BUTTON_GAP, s) <= l.buttons[CLOSE].x);
                let kinds = Effect::ALL.len() as i32;
                assert!(l.available.h >= kinds * px(ROW_H, s) + 2, "every kind fits");
                assert!(l.active.h >= kinds * px(ROW_H, s) + 2, "a full chain fits");
                // The column holds its longest label.
                for b in [UP, DOWN, REMOVE, CONFIGURE] {
                    assert!(l.buttons[b].w >= w.buttons[b]);
                }
                // The texts fit their rows as painted.
                let m = |t: &str, weight| {
                    gfx.measure(t, crate::ui::draw::font(s, weight)).ceil() as i32
                };
                let tx = |k| text_in(lang, k);
                assert!(
                    m(tx("dsp_manager.note"), W_REGULAR) <= l.note.w,
                    "{lang:?} {s} note"
                );
                let titles = [
                    (tx("dsp_manager.active"), l.active_title),
                    (tx("dsp_manager.available"), l.available_title),
                    (tx("dsp_manager.convolver"), l.conv_title),
                ];
                for (t, r) in titles {
                    assert!(m(t, W_SEMIBOLD) <= r.w, "{lang:?} {s}: {t}");
                }
                let row = l.active.w - 2 - px(ROW_CHECK, s) - px(6, s) - px(14, s);
                for e in Effect::ALL {
                    let t = effect_label_in(lang, e);
                    assert!(m(t, W_REGULAR) <= row, "{lang:?} {s}: {t}");
                    assert!(m(t, W_REGULAR) <= l.available.w - 2 - px(12, s) - px(14, s));
                }
                let lines = [
                    IrInfo::None,
                    IrInfo::Ready {
                        channels: 4,
                        seconds: 10.0,
                        rate: 192_000,
                    },
                    IrInfo::Failed(IrError::Channels(6)),
                    IrInfo::Failed(IrError::TooLong),
                    IrInfo::Failed(IrError::NotFound),
                ];
                for info in lines {
                    let t = info.text_in(lang);
                    assert!(m(&t, W_REGULAR) <= l.info.w, "{lang:?} {s}: {t}");
                }
                assert!(m(tx("dsp_manager.preset_none"), W_REGULAR) <= l.combo.w - px(28, s));
            }
        }
    }
}
