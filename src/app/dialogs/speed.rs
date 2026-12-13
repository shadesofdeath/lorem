//! Playback › Speed › Custom… (§7.4 menu, §8.1: 0.50–2.00×, step 0.05): a small
//! fixed window (320×124) with the speed slider, its value and the range ends,
//! OK · Cancel. A change is heard at once; OK keeps it, Cancel (Esc, closing the
//! window) goes back to the speed the window opened with.
//!
//! Keys on the slider: Left/Down −0.05, Right/Up +0.05, PgDn/PgUp ∓0.25, Home 0.50,
//! End 2.00; Enter is OK. The wheel steps 0.05 per notch.
//!
//! Every change is sent as [`Action::Speed`] (hundredths, `Cmd::Speed`).

use super::{Action, Buttons, DialogWin, Env};
use crate::geom::{px, Rect};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::layout::{slider_frac_at, slider_parts};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_GAP, BUTTON_H};
use crate::ui::widgets::toolbar::{draw_slider, ThumbState};

/// Client size (96 DPI).
pub const CLIENT: (i32, i32) = (320, 124);
const PAD: i32 = 12;
const LABEL_H: i32 = 20;
const SLIDER_H: i32 = 22;
/// Speed range and step, in hundredths.
pub const MIN: u16 = 50;
pub const MAX: u16 = 200;
pub const STEP: u16 = 5;
const PAGE: u16 = 25;
/// OK, Cancel; read at layout time (§18).
fn button_labels() -> [&'static str; 2] {
    [t!("common.ok"), t!("common.cancel")]
}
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

/// `p` hundredths snapped to the 0.05 grid inside 0.50–2.00.
pub fn snap(p: i32) -> u16 {
    let s = i32::from(STEP);
    let v = ((p + s / 2).div_euclid(s) * s).clamp(i32::from(MIN), i32::from(MAX));
    v as u16
}

/// `1.25×`.
pub fn label(p: u16) -> String {
    format!("{}.{:02}\u{00D7}", p / 100, p % 100)
}

fn frac(p: u16) -> f32 {
    f32::from(p - MIN) / f32::from(MAX - MIN)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Slider,
    Button(usize),
}

/// (value row, slider hit area, range row, [OK, Cancel]) for `widths`.
fn compute_layout(s: f32, widths: [i32; 2]) -> (Rect, Rect, Rect, [Rect; 2]) {
    let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
    let pad = px(PAD, s);
    let inner = w - 2 * pad;
    let value = Rect::new(pad, pad, inner, px(LABEL_H, s));
    let slider = Rect::new(pad, value.bottom() + px(6, s), inner, px(SLIDER_H, s));
    let range = Rect::new(pad, slider.bottom(), inner, px(16, s));
    let bh = px(BUTTON_H, s);
    let by = h - pad - bh;
    let cancel = Rect::new(w - pad - widths[1], by, widths[1], bh);
    let ok = Rect::new(cancel.x - px(BUTTON_GAP, s) - widths[0], by, widths[0], bh);
    (value, slider, range, [ok, cancel])
}

pub struct SpeedDialog {
    pub d: DialogWin,
    value: u16,
    original: u16,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    hover: bool,
    drag: bool,
    wheel: i32,
    rows: (Rect, Rect, Rect),
}

impl SpeedDialog {
    /// Opens the window at `speed` (1.00 = 1×).
    pub fn open(owner: WindowId, env: &Env, speed: f32) -> Option<SpeedDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.speed.title"),
            CLIENT,
            CLIENT,
            false,
            env.t,
        )?;
        let value = snap((speed * 100.0).round() as i32);
        let mut dlg = SpeedDialog {
            d,
            value,
            original: value,
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Slider,
            cues: false,
            hover: false,
            drag: false,
            wheel: 0,
            rows: (Rect::default(), Rect::default(), Rect::default()),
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

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation) and the buttons, whose widths follow their labels. Also
    /// done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.speed.title"));
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let labels = button_labels();
        let widths = labels.map(|b| controls::button_width(env.gfx, b, s));
        let (value, slider, range, buttons) = compute_layout(s, widths);
        self.rows = (value, slider, range);
        self.buttons.labels = labels.to_vec();
        self.buttons.rects = buttons.to_vec();
        self.d.win.invalidate();
    }

    fn set(&mut self, p: i32, out: &mut Vec<Action>) {
        let v = snap(p);
        if v != self.value {
            self.value = v;
            out.push(Action::Speed(v));
            self.d.win.invalidate();
        }
    }

    fn cancel(&mut self, out: &mut Vec<Action>) {
        if self.value != self.original {
            out.push(Action::Speed(self.original));
        }
        out.push(Action::Close);
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => out.push(Action::Close),
            _ => self.cancel(out),
        }
    }

    fn drag_to(&mut self, x: i32, out: &mut Vec<Action>) {
        let f = slider_frac_at(self.rows.1, x, self.d.scale);
        let p = f32::from(MIN) + f * f32::from(MAX - MIN);
        self.set(p.round() as i32, out);
    }

    /// Tab order: slider, OK, Cancel.
    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = [Focus::Slider, Focus::Button(0), Focus::Button(1)];
        let n = order.len();
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        self.focus = order[if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        }];
        self.d.win.invalidate();
    }

    fn key(&mut self, vk: u32, shift: bool, out: &mut Vec<Action>) {
        let v = i32::from(self.value);
        let (step, page) = (i32::from(STEP), i32::from(PAGE));
        match vk {
            VK_ESCAPE => self.cancel(out),
            VK_TAB => self.next_focus(shift),
            VK_RETURN => match self.focus {
                Focus::Button(i) => self.press(i, out),
                Focus::Slider => out.push(Action::Close),
            },
            VK_SPACE => {
                if let Focus::Button(i) = self.focus {
                    self.press(i, out);
                }
            }
            _ if self.focus != Focus::Slider => {}
            VK_LEFT | VK_DOWN => self.cue_and_set(v - step, out),
            VK_RIGHT | VK_UP => self.cue_and_set(v + step, out),
            VK_NEXT => self.cue_and_set(v - page, out),
            VK_PRIOR => self.cue_and_set(v + page, out),
            VK_HOME => self.cue_and_set(i32::from(MIN), out),
            VK_END => self.cue_and_set(i32::from(MAX), out),
            _ => {}
        }
    }

    fn cue_and_set(&mut self, p: i32, out: &mut Vec<Action>) {
        self.cues = true;
        self.set(p, out);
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
                self.layout(env);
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
                    self.set(i32::from(self.value) + notches * i32::from(STEP), out);
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if self.drag {
                    self.drag_to(x, out);
                }
                let hover = self.rows.1.contains(x, y);
                if self.buttons.hover_at(x, y) || hover != self.hover {
                    self.hover = hover;
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover = false;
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
                    self.focus = Focus::Button(i);
                    self.d.win.set_capture();
                } else if self.rows.1.contains(x, y) {
                    self.focus = Focus::Slider;
                    self.drag = true;
                    self.d.win.set_capture();
                    self.drag_to(x, out);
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
                self.drag = false;
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.drag = false;
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                self.cancel(out);
                Some(0)
            }
            _ => None,
        }
    }

    fn paint(&mut self, env: &Env) {
        let focused = self.cues && self.d.win.has_focus();
        let thumb = if self.drag {
            ThumbState::Drag
        } else if self.hover {
            ThumbState::Hover
        } else {
            ThumbState::Normal
        };
        let p = Paint {
            rows: self.rows,
            value: self.value,
            thumb,
            slider_focus: focused && self.focus == Focus::Slider,
            buttons: &self.buttons,
            button_focus: match self.focus {
                Focus::Button(i) if focused => Some(i),
                _ => None,
            },
            scale: self.d.scale,
        };
        let SpeedDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

struct Paint<'a> {
    rows: (Rect, Rect, Rect),
    value: u16,
    thumb: ThumbState,
    slider_focus: bool,
    buttons: &'a Buttons,
    button_focus: Option<usize>,
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    let (w, h) = (px(CLIENT.0, p.scale), px(CLIENT.1, p.scale));
    c.fill(Rect::new(0, 0, w, h), t.chrome_bg);
    let (value, slider, range) = p.rows;
    cx.text(t!("dialog.speed.speed"), value, t.text);
    cx.text_right(&label(p.value), value, t.text);
    draw_slider(&cx, slider, frac(p.value), p.thumb);
    if p.slider_focus {
        let thumb = slider_parts(slider, frac(p.value), p.scale).thumb;
        let r = Rect::new(
            thumb.x - cx.px(2),
            thumb.y - cx.px(2),
            thumb.w + cx.px(4),
            thumb.h + cx.px(4),
        );
        if t.focus_dotted {
            c.dotted_frame(r, t.focus);
        } else {
            c.frame(r, t.accent, 1);
        }
    }
    cx.text(&label(MIN), range, t.text_secondary);
    cx.text_right(&label(MAX), range, t.text_secondary);
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode (`--dialog speed`, §20.2): the window at `p` hundredths with the
/// keyboard focus on the slider.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, p: u16) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let widths = button_labels().map(|b| controls::button_width(gfx, b, scale));
    let (value, slider, range, rects) = compute_layout(scale, widths);
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    buttons.rects = rects.to_vec();
    let paint_data = Paint {
        rows: (value, slider, range),
        value: snap(i32::from(p)),
        thumb: ThumbState::Normal,
        slider_focus: true,
        buttons: &buttons,
        button_focus: None,
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &paint_data))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_snap_to_the_grid_and_range() {
        assert_eq!(snap(125), 125);
        assert_eq!(snap(127), 125);
        assert_eq!(snap(128), 130);
        assert_eq!(snap(10), MIN);
        assert_eq!(snap(-40), MIN);
        assert_eq!(snap(260), MAX);
        assert_eq!(label(100), "1.00\u{00D7}");
        assert_eq!(label(55), "0.55\u{00D7}");
        assert_eq!(label(200), "2.00\u{00D7}");
        assert_eq!(frac(MIN), 0.0);
        assert_eq!(frac(MAX), 1.0);
    }

    #[test]
    fn layout_at_96_dpi_and_every_scale() {
        let (value, slider, range, b) = compute_layout(1.0, [75, 75]);
        assert_eq!(value, Rect::new(12, 12, 296, 20));
        assert_eq!(slider, Rect::new(12, 38, 296, 22));
        assert_eq!(range, Rect::new(12, 60, 296, 16));
        assert_eq!(b, [Rect::new(152, 89, 75, 23), Rect::new(233, 89, 75, 23)]);
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let bw = px(75, s);
            let (_, slider, range, b) = compute_layout(s, [bw, bw]);
            let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
            assert!(range.bottom() <= b[0].y, "{s}");
            assert_eq!(b[1].right(), w - px(PAD, s));
            assert_eq!(b[1].bottom(), h - px(PAD, s));
            assert_eq!(slider.right(), w - px(PAD, s));
        }
    }
}
