//! The generic parameter window of a VST3 plugin without an editor of its own
//! (Faz 38; DSP Manager › Configure…): one row per parameter with its name, a
//! slider of its normalized value (0…1) and the plugin's text for the value.
//! Read-only parameters (meters) show their value without a thumb.
//!
//! Keys: Up/Down choose a row, Left/Right step its value (one step of a stepped
//! parameter, 1 % of a continuous one), PgUp/PgDn ten of those, Home/End the
//! ends; Enter or Esc closes. The wheel scrolls the rows. Every change goes out at
//! once as [`Action::Vst3Param`]; the window does not talk to the plugin (the
//! application sends the change to the plugin host, which answers with the
//! plugin's text through [`Vst3Params::changed`]).

use super::{Action, Buttons, DialogWin, Env};
use crate::audio::vst3::{ParamRow, Tuid};
use crate::geom::{px, Rect};
use crate::i18n::{self, format, text_in, Lang};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::layout::slider_frac_at;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, SliderLook, ThumbState, BUTTON_H};

/// Client size (96 DPI).
pub const CLIENT: (i32, i32) = (500, 380);
const PAD: i32 = 12;
const TITLE_H: i32 = 20;
const ROW: i32 = 26;
const NOTE_H: i32 = 16;
/// Share of a row for the name, and the value column's width.
const NAME_SHARE: f32 = 0.36;
const VALUE_W: i32 = 110;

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

fn title_in(lang: Lang, name: &str) -> String {
    format(text_in(lang, "vst3_params.title"), &[("name", &name)])
}

/// One step of parameter `p` (normalized).
pub fn step_of(p: &ParamRow) -> f64 {
    if p.steps > 0 {
        1.0 / f64::from(p.steps)
    } else {
        0.01
    }
}

/// `v` on the parameter's grid inside 0…1.
pub fn snap(p: &ParamRow, v: f64) -> f64 {
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        p.value
    };
    if p.steps > 0 {
        let n = f64::from(p.steps);
        (v * n).round() / n
    } else {
        v
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Layout {
    title: Rect,
    list: Rect,
    note: Rect,
    close: Rect,
}

fn compute_layout(s: f32, close_w: i32) -> Layout {
    let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let title = Rect::new(pad, pad, w - 2 * pad, px(TITLE_H, s));
    let by = h - pad - bh;
    let close = Rect::new(w - pad - close_w, by, close_w, bh);
    let note = Rect::new(
        pad,
        by + (bh - px(NOTE_H, s)) / 2,
        close.x - 2 * pad,
        px(NOTE_H, s),
    );
    let ly = title.bottom() + px(4, s);
    let list = Rect::new(pad, ly, w - 2 * pad, by - px(10, s) - ly);
    Layout {
        title,
        list,
        note,
        close,
    }
}

/// Parts of row `r`: name, slider, value.
fn row_parts(r: Rect, s: f32) -> (Rect, Rect, Rect) {
    let pad = px(8, s);
    let name_w = (r.w as f32 * NAME_SHARE) as i32;
    let name = Rect::new(r.x + pad, r.y, name_w - pad, r.h);
    let vw = px(VALUE_W, s);
    let value = Rect::new(r.right() - pad - vw, r.y, vw, r.h);
    let sx = name.right() + pad;
    let slider = Rect::new(
        sx,
        r.y + (r.h - px(22, s)) / 2,
        (value.x - pad - sx).max(0),
        px(22, s),
    );
    (name, slider, value)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Close,
}

pub struct Vst3Params {
    pub d: DialogWin,
    pub id: Tuid,
    name: String,
    rows: Vec<ParamRow>,
    selected: Option<usize>,
    top: usize,
    hover: Option<usize>,
    drag: Option<usize>,
    wheel: i32,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    l: Layout,
}

impl Vst3Params {
    pub fn open(
        owner: WindowId,
        env: &Env,
        id: Tuid,
        name: &str,
        rows: Vec<ParamRow>,
    ) -> Option<Vst3Params> {
        let title = title_in(i18n::lang(), name);
        let d = DialogWin::create(owner, &title, CLIENT, CLIENT, false, env.t)?;
        let mut dlg = Vst3Params {
            d,
            id,
            name: name.to_string(),
            selected: (!rows.is_empty()).then_some(0),
            rows,
            top: 0,
            hover: None,
            drag: None,
            wheel: 0,
            buttons: Buttons::new(&[crate::t!("dsp_manager.close")], Some(0)),
            focus: Focus::List,
            cues: false,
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

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.relabel(env);
    }

    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(&title_in(i18n::lang(), &self.name));
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let label = crate::t!("dsp_manager.close");
        self.l = compute_layout(s, controls::button_width(env.gfx, label, s));
        self.buttons.labels = vec![label];
        self.buttons.rects = vec![self.l.close];
        self.d.win.invalidate();
    }

    /// The plugin host sent the parameters (again).
    pub fn set_rows(&mut self, rows: Vec<ParamRow>) {
        self.rows = rows;
        if self.selected.is_some_and(|i| i >= self.rows.len()) || self.selected.is_none() {
            self.selected = (!self.rows.is_empty()).then_some(0);
        }
        self.top = self.top.min(self.rows.len().saturating_sub(1));
        self.d.win.invalidate();
    }

    /// A parameter changed (here, or in the plugin).
    pub fn changed(&mut self, param: u32, value: f64, text: &str) {
        if let Some(r) = self.rows.iter_mut().find(|r| r.id == param) {
            r.value = value;
            r.text = text.to_string();
            self.d.win.invalidate();
        }
    }

    fn visible_rows(&self) -> usize {
        let h = (self.l.list.h - 2).max(0);
        (h / px(ROW, self.d.scale)).max(1) as usize
    }

    fn row_rect(&self, i: usize) -> Option<Rect> {
        if i < self.top || i >= self.top + self.visible_rows() {
            return None;
        }
        let rh = px(ROW, self.d.scale);
        let y = self.l.list.y + 1 + (i - self.top) as i32 * rh;
        Some(Rect::new(self.l.list.x + 1, y, self.l.list.w - 2, rh))
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        (self.top..self.rows.len()).find(|&i| self.row_rect(i).is_some_and(|r| r.contains(x, y)))
    }

    fn ensure_visible(&mut self, i: usize) {
        let n = self.visible_rows();
        if i < self.top {
            self.top = i;
        } else if i >= self.top + n {
            self.top = i + 1 - n;
        }
    }

    fn set_value(&mut self, i: usize, v: f64, out: &mut Vec<Action>) {
        let Some(r) = self.rows.get_mut(i) else {
            return;
        };
        if r.read_only {
            return;
        }
        let v = snap(r, v);
        if (v - r.value).abs() > 1e-9 {
            r.value = v;
            out.push(Action::Vst3Param {
                id: self.id,
                param: r.id,
                value: v,
            });
            self.d.win.invalidate();
        }
    }

    fn step(&mut self, steps: f64, out: &mut Vec<Action>) {
        let Some(i) = self.selected else {
            return;
        };
        if let Some(r) = self.rows.get(i) {
            let v = r.value + steps * step_of(r);
            self.set_value(i, v, out);
        }
    }

    fn drag_to(&mut self, i: usize, x: i32, out: &mut Vec<Action>) {
        let Some(r) = self.row_rect(i) else {
            return;
        };
        let (_, slider, _) = row_parts(r, self.d.scale);
        let f = slider_frac_at(slider, x, self.d.scale);
        self.set_value(i, f64::from(f), out);
    }

    fn select(&mut self, i: usize) {
        if i < self.rows.len() {
            self.selected = Some(i);
            self.ensure_visible(i);
            self.d.win.invalidate();
        }
    }

    fn key(&mut self, vk: u32, shift: bool, out: &mut Vec<Action>) {
        match vk {
            VK_ESCAPE | VK_RETURN => out.push(Action::Close),
            VK_TAB => {
                let _ = shift;
                self.cues = true;
                self.focus = if self.focus == Focus::List {
                    Focus::Close
                } else {
                    Focus::List
                };
                self.d.win.invalidate();
            }
            VK_SPACE if self.focus == Focus::Close => out.push(Action::Close),
            _ if self.focus != Focus::List => {}
            VK_UP => {
                self.cues = true;
                let i = self.selected.map_or(0, |i| i.saturating_sub(1));
                self.select(i);
            }
            VK_DOWN => {
                self.cues = true;
                let i = self.selected.map_or(0, |i| i + 1);
                self.select(i.min(self.rows.len().saturating_sub(1)));
            }
            VK_LEFT => self.step(-1.0, out),
            VK_RIGHT => self.step(1.0, out),
            VK_NEXT => self.step(-10.0, out),
            VK_PRIOR => self.step(10.0, out),
            VK_HOME => {
                if let Some(i) = self.selected {
                    self.set_value(i, 0.0, out);
                }
            }
            VK_END => {
                if let Some(i) = self.selected {
                    self.set_value(i, 1.0, out);
                }
            }
            _ => {}
        }
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                None
            }
            Event::KeyDown { vk, mods, .. } if !mods.alt => {
                self.key(vk, mods.shift, out);
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                self.wheel += delta;
                let notches = self.wheel / 120;
                if notches != 0 {
                    self.wheel -= notches * 120;
                    let max = self.rows.len().saturating_sub(self.visible_rows());
                    let top = self.top as i64 - i64::from(notches) * 3;
                    self.top = top.clamp(0, max as i64) as usize;
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some(i) = self.drag {
                    self.drag_to(i, x, out);
                }
                let hover = self.row_at(x, y);
                if self.buttons.hover_at(x, y) || hover != self.hover {
                    self.hover = hover;
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.focus = Focus::Close;
                    self.d.win.set_capture();
                } else if let Some(i) = self.row_at(x, y) {
                    self.focus = Focus::List;
                    self.select(i);
                    let on_slider = self
                        .row_rect(i)
                        .is_some_and(|r| row_parts(r, self.d.scale).1.contains(x, y));
                    if on_slider && !self.rows[i].read_only {
                        self.drag = Some(i);
                        self.d.win.set_capture();
                        self.drag_to(i, x, out);
                    }
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                self.drag = None;
                if self.buttons.release(x, y).is_some() {
                    out.push(Action::Close);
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
        let focused = self.d.win.has_focus();
        let p = Paint {
            l: &self.l,
            name: &self.name,
            rows: &self.rows,
            selected: self.selected,
            hover: self.hover,
            drag: self.drag,
            top: self.top,
            visible: self.visible_rows(),
            list_focus: focused && self.focus == Focus::List,
            buttons: &self.buttons,
            button_focus: (focused && self.cues && self.focus == Focus::Close).then_some(0),
            scale: self.d.scale,
        };
        let Vst3Params { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

struct Paint<'a> {
    l: &'a Layout,
    name: &'a str,
    rows: &'a [ParamRow],
    selected: Option<usize>,
    hover: Option<usize>,
    drag: Option<usize>,
    top: usize,
    visible: usize,
    list_focus: bool,
    buttons: &'a Buttons,
    button_focus: Option<usize>,
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    let s = p.scale;
    let l = p.l;
    let lang = i18n::lang();
    c.fill(
        Rect::new(0, 0, px(CLIENT.0, s), px(CLIENT.1, s)),
        t.chrome_bg,
    );
    c.text(p.name, l.title, &cx.style_w(t.text, W_SEMIBOLD));
    c.fill(l.list, t.surface);
    c.frame(l.list, if p.list_focus { t.accent } else { t.line }, 1);
    let rh = px(ROW, s);
    let inner = Rect::new(l.list.x + 1, l.list.y + 1, l.list.w - 2, l.list.h - 2);
    c.push_clip(inner);
    if p.rows.is_empty() {
        cx.text(
            text_in(lang, "vst3_params.none"),
            Rect::new(inner.x + px(8, s), inner.y, inner.w - px(16, s), rh),
            t.text_secondary,
        );
    }
    for (k, row) in p.rows.iter().enumerate().skip(p.top).take(p.visible + 1) {
        let r = Rect::new(inner.x, inner.y + (k - p.top) as i32 * rh, inner.w, rh);
        let selected = p.selected == Some(k);
        let bg = if selected && p.list_focus {
            Some(t.selection)
        } else if selected {
            Some(t.selection_inactive)
        } else if p.hover == Some(k) {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            c.fill(r, bg);
        }
        let (main_c, second_c) = if selected && p.list_focus {
            (t.selection_text, t.selection_text)
        } else if selected {
            (t.text, t.text)
        } else {
            (t.text, t.text_secondary)
        };
        let (name_r, slider_r, value_r) = row_parts(r, s);
        let title = if row.units.is_empty() || row.text.contains(row.units.as_str()) {
            row.title.clone()
        } else {
            format!("{} ({})", row.title, row.units)
        };
        cx.text(&title, name_r, main_c);
        let thumb = if row.read_only {
            ThumbState::Disabled
        } else if p.drag == Some(k) {
            ThumbState::Drag
        } else if p.hover == Some(k) {
            ThumbState::Hover
        } else {
            ThumbState::Normal
        };
        controls::draw_slider(
            &cx,
            slider_r,
            row.value.clamp(0.0, 1.0) as f32,
            SliderLook {
                thumb,
                focused: false,
                hide_disabled_thumb: false,
            },
        );
        cx.text_right(&row.text, value_r, second_c);
    }
    c.pop_clip();
    cx.text(text_in(lang, "vst3_params.note"), l.note, t.text_secondary);
    p.buttons.draw(&cx, p.button_focus);
}

/// Fake parameters for the snapshot (`--dialog vst3-params`).
pub fn demo_rows() -> Vec<ParamRow> {
    let row = |id: u32, title: &str, units: &str, value: f64, text: &str, steps: i32| ParamRow {
        id,
        title: title.into(),
        units: units.into(),
        value,
        text: text.into(),
        steps,
        read_only: false,
    };
    let mut rows = vec![
        row(0, "Mix", "%", 0.35, "35 %", 0),
        row(1, "Decay", "s", 0.42, "2.10 s", 0),
        row(2, "Pre-delay", "ms", 0.12, "24 ms", 0),
        row(3, "Damping", "", 0.6, "60.0", 0),
        row(4, "Low cut", "Hz", 0.25, "120 Hz", 0),
        row(5, "High cut", "kHz", 0.8, "12.0 kHz", 0),
        row(6, "Mode", "", 0.5, "Hall", 2),
        row(7, "Freeze", "", 0.0, "Off", 1),
        row(8, "Width", "%", 1.0, "100 %", 0),
    ];
    rows.push(ParamRow {
        read_only: true,
        ..row(9, "Output level", "dB", 0.7, "\u{2212}6.2 dB", 0)
    });
    rows
}

/// Snapshot mode (§20.2): the window with fake parameters, the keyboard on the
/// second row.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let label = crate::t!("dsp_manager.close");
    let l = compute_layout(scale, controls::button_width(gfx, label, scale));
    let mut buttons = Buttons::new(&[label], Some(0));
    buttons.rects = vec![l.close];
    let rows = demo_rows();
    let visible = ((l.list.h - 2).max(0) / px(ROW, scale)).max(1) as usize;
    let p = Paint {
        l: &l,
        name: "Plate Reverb",
        rows: &rows,
        selected: Some(1),
        hover: None,
        drag: None,
        top: 0,
        visible,
        list_focus: true,
        buttons: &buttons,
        button_focus: None,
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_snap_to_the_steps_of_the_parameter() {
        let rows = demo_rows();
        let cont = &rows[0];
        assert_eq!(step_of(cont), 0.01);
        assert_eq!(snap(cont, 1.7), 1.0);
        assert_eq!(snap(cont, -0.2), 0.0);
        assert_eq!(snap(cont, f64::NAN), cont.value);
        let mode = &rows[6];
        assert_eq!(step_of(mode), 0.5);
        assert_eq!(snap(mode, 0.3), 0.5);
        assert_eq!(snap(mode, 0.2), 0.0);
        let freeze = &rows[7];
        assert_eq!(snap(freeze, 0.6), 1.0);
    }

    #[test]
    fn the_layout_fits_at_every_scale() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let l = compute_layout(s, px(75, s));
            let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
            assert!(l.list.bottom() < l.close.y, "{s}");
            assert_eq!(l.close.right(), w - px(PAD, s));
            assert_eq!(l.close.bottom(), h - px(PAD, s));
            assert!(l.note.right() < l.close.x);
            let r = Rect::new(l.list.x + 1, l.list.y + 1, l.list.w - 2, px(ROW, s));
            let (name, slider, value) = row_parts(r, s);
            assert!(name.right() < slider.x && slider.right() < value.x, "{s}");
            assert!(slider.w >= px(150, s), "{s}");
            assert!(value.right() <= r.right());
            // At least eight rows show.
            assert!((l.list.h - 2) / px(ROW, s) >= 8, "{s}");
        }
    }

    #[test]
    fn titles_in_both_languages() {
        for lang in [Lang::En, Lang::Tr] {
            let t = title_in(lang, "Plate Reverb");
            assert!(t.contains("Plate Reverb") && !t.contains('{'), "{t}");
            assert!(!text_in(lang, "vst3_params.note").is_empty());
            assert!(!text_in(lang, "vst3_params.none").is_empty());
        }
    }
}
