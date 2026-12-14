//! About (§7.7: 380×220, fixed): the logo (32 px), `Lorem`, the version,
//! `GPL-3.0-or-later`, Third-party licenses… and OK. Third-party licenses…
//! shows the THIRD_PARTY_LICENSES text in a read-only native box, in a
//! resizable window of its own (owned by About). Enter and Esc close either
//! window; Tab moves between the controls.
//!
//! Texts (§18) are read at layout and paint time; the window titles (native
//! texts) are set again by `relabel` after a language change. The licenses
//! themselves are legal texts and stay as they are written (English).

use super::lyrics_editor::to_crlf;
use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::build_info;
use crate::geom::{px, Rect};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::icons;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};

/// Client size of About (96 DPI).
pub const CLIENT: (i32, i32) = (380, 220);
/// Default and minimum client sizes of the licenses window (96 DPI).
pub const LICENSES_SIZE: (i32, i32) = (560, 440);
pub const LICENSES_MIN: (i32, i32) = (400, 300);
pub const LICENSE: &str = "GPL-3.0-or-later";
/// The third-party licenses (`THIRD_PARTY_LICENSES.md` at the repository root).
pub const LICENSES_TEXT: &str = include_str!("../../../THIRD_PARTY_LICENSES.md");

const PAD: i32 = 12;
/// Logo size, and the space between it and the text.
const LOGO: i32 = 32;
const LOGO_GAP: i32 = 16;
const LINE: i32 = 20;
const TEXT_ID: u16 = 280;
/// Characters the licenses box accepts (the EDIT default is 30,000).
const TEXT_LIMIT: usize = 1 << 20;
const EN_SETFOCUS: u16 = 0x0100;
const EN_KILLFOCUS: u16 = 0x0200;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const OK: usize = 1;
/// Snapshot mode: line height of the 12 px EDIT font and the width of the
/// EDIT's vertical scrollbar.
const EDIT_LINE_H: i32 = 16;
const EDIT_SCROLL_W: i32 = 17;

/// About's buttons: Third-party licenses… and OK (read at layout time, §18).
fn button_labels() -> [&'static str; 2] {
    [t!("about.licenses"), t!("common.ok")]
}

/// The lines next to the logo: name, version, license (the name and the
/// license identifier are the same in every language).
pub fn lines() -> [String; 3] {
    [
        build_info::NAME.to_string(),
        t!("about.version", version = build_info::VERSION),
        LICENSE.to_string(),
    ]
}

/// Where About draws its parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Layout {
    /// Top-left corner of the 32 px logo.
    logo: (i32, i32),
    /// The three lines.
    text: [Rect; 3],
    /// Third-party licenses… (left) and OK (right).
    buttons: [Rect; 2],
}

/// About's layout in `w`×`h`: the buttons at the bottom (licenses at the left,
/// OK at the right), the logo and the lines centred above them. `text_w`: the
/// widest line; `widths`: the button widths.
fn compute_layout((w, h): (i32, i32), s: f32, text_w: i32, widths: [i32; 2]) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let by = h - pad - bh;
    let buttons = [
        Rect::new(pad, by, widths[0], bh),
        Rect::new(w - pad - widths[1], by, widths[1], bh),
    ];
    let logo = px(LOGO, s);
    let gap = px(LOGO_GAP, s);
    let line = px(LINE, s);
    let block_h = 3 * line;
    let x0 = ((w - (logo + gap + text_w)) / 2).max(pad);
    let y0 = ((by - block_h) / 2).max(pad);
    let tx = x0 + logo + gap;
    let tw = text_w.min(w - pad - tx).max(0);
    Layout {
        logo: (x0, y0 + (block_h - logo) / 2),
        text: [0, 1, 2].map(|i| Rect::new(tx, y0 + i * line, tw, line)),
        buttons,
    }
}

fn measured_layout(gfx: &Gfx, size: (i32, i32), s: f32) -> Layout {
    layout_for(gfx, size, s, &lines(), button_labels())
}

/// The layout for the lines `[name, version, license]` and the button
/// `labels` as measured with the UI font.
fn layout_for(
    gfx: &Gfx,
    size: (i32, i32),
    s: f32,
    lines: &[String; 3],
    labels: [&str; 2],
) -> Layout {
    let [name, version, license] = lines;
    let text_w = [
        gfx.measure(name, font(s, W_SEMIBOLD)),
        gfx.measure(version, font(s, W_REGULAR)),
        gfx.measure(license, font(s, W_REGULAR)),
    ]
    .into_iter()
    .fold(0.0f32, f32::max)
    .ceil() as i32
        + px(2, s);
    let widths = labels.map(|b| controls::button_width(gfx, b, s));
    compute_layout(size, s, text_w, widths)
}

pub struct AboutDialog {
    pub d: DialogWin,
    buttons: Buttons,
    /// The button with the keyboard focus.
    focus: usize,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    l: Layout,
    licenses: Option<LicensesWindow>,
}

impl AboutDialog {
    pub fn open(owner: WindowId, env: &Env) -> Option<AboutDialog> {
        let d = DialogWin::create(owner, t!("about.title"), CLIENT, CLIENT, false, env.t)?;
        let mut dlg = AboutDialog {
            d,
            buttons: Buttons::new(&button_labels(), Some(OK)),
            focus: OK,
            cues: false,
            l: Layout::default(),
            licenses: None,
        };
        dlg.layout(env);
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The licenses window, while it is open.
    pub fn licenses_win(&self) -> Option<WindowId> {
        self.licenses.as_ref().map(|w| w.d.win)
    }

    pub fn activate(&self) {
        match &self.licenses {
            Some(w) => w.activate(),
            None => {
                self.d.win.bring_to_front();
                self.d.win.focus();
            }
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        if let Some(w) = self.licenses.as_mut() {
            w.retheme(env);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window titles (native texts,
    /// set at creation) of About and the licenses window, and the buttons,
    /// whose widths follow their labels. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("about.title"));
        if let Some(w) = self.licenses.as_mut() {
            w.relabel(env);
        }
        self.layout(env);
    }

    /// The licenses window was destroyed.
    pub fn licenses_closed(&mut self) {
        self.licenses = None;
    }

    fn layout(&mut self, env: &Env) {
        self.l = measured_layout(env.gfx, (self.d.w, self.d.h), self.d.scale);
        self.buttons.labels = button_labels().to_vec();
        self.buttons.rects = self.l.buttons.to_vec();
        self.d.win.invalidate();
    }

    fn press(&mut self, i: usize, env: &Env, out: &mut Vec<Action>) {
        if i == OK {
            out.push(Action::Close);
            return;
        }
        match &self.licenses {
            Some(w) => w.activate(),
            None => self.licenses = LicensesWindow::open(self.d.win, env),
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
                self.layout(env);
                None
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            // System keys (Alt+F4, Alt+Space) go on to DefWindowProc.
            Event::KeyDown { vk, sys: false, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    // Two buttons: Tab and Shift+Tab both go to the other one.
                    VK_TAB => {
                        self.cues = true;
                        self.focus = 1 - self.focus.min(1);
                        self.d.win.invalidate();
                    }
                    VK_RETURN | VK_SPACE => self.press(self.focus, env, out),
                    _ => {}
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if self.buttons.hover_at(x, y) {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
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
                    self.focus = i;
                    self.d.win.set_capture();
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, env, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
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

    /// Events of the licenses window.
    pub fn licenses_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        self.licenses.as_mut()?.on_event(env, ev, out)
    }

    fn paint(&mut self, env: &Env) {
        let focus = (self.cues && self.d.win.has_focus()).then_some(self.focus);
        let AboutDialog { d, buttons, l, .. } = self;
        let (size, scale) = ((d.w, d.h), d.scale);
        d.draw(env.gfx, env.software, |c| {
            paint_about(c, env.t, scale, size, l, buttons, focus)
        });
    }
}

fn paint_about(
    c: &Canvas,
    t: &Tokens,
    s: f32,
    (w, h): (i32, i32),
    l: &Layout,
    buttons: &Buttons,
    focus: Option<usize>,
) {
    let cx = Ctx::new(c, t, s);
    c.fill(Rect::new(0, 0, w, h), t.chrome_bg);
    // The logo at 32 px: the 16 px design grid at twice the scale (§7.8).
    let (lx, ly) = l.logo;
    let k = s * LOGO as f32 / 16.0;
    c.shapes(icons::LOGO_SQUARE, lx as f32, ly as f32, k, t.icon);
    c.shapes(icons::LOGO_L, lx as f32, ly as f32, k, t.surface);
    let [name, version, license] = lines();
    c.text(&name, l.text[0], &cx.style_w(t.text, W_SEMIBOLD));
    cx.text(&version, l.text[1], t.text);
    cx.text(&license, l.text[2], t.text_secondary);
    buttons.draw(&cx, focus);
}

/// Snapshot mode (`--dialog about`, §20.2): About at its size, focused.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let l = measured_layout(gfx, (w, h), scale);
    let mut buttons = Buttons::new(&button_labels(), Some(OK));
    buttons.rects = l.buttons.to_vec();
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| {
        paint_about(c, t, scale, (w, h), &l, &buttons, None)
    })?;
    Ok(target)
}

// ----- Third-party licenses -----------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Text,
    Ok,
}

/// (text box frame, OK) for a client area of `w`×`h`; `ok_w` is OK's width.
fn licenses_layout((w, h): (i32, i32), s: f32, ok_w: i32) -> (Rect, Rect) {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let by = h - pad - bh;
    let ok = Rect::new(w - pad - ok_w, by, ok_w, bh);
    let frame = Rect::new(pad, pad, (w - 2 * pad).max(0), (by - 2 * pad).max(0));
    (frame, ok)
}

/// The licenses text in a read-only multi-line EDIT, and OK.
struct LicensesWindow {
    d: DialogWin,
    edit: Option<Edit>,
    ok: Buttons,
    focus: Focus,
    cues: bool,
    frame: Rect,
}

impl LicensesWindow {
    fn open(owner: WindowId, env: &Env) -> Option<LicensesWindow> {
        let d = DialogWin::create(
            owner,
            t!("about.licenses_title"),
            LICENSES_SIZE,
            LICENSES_MIN,
            true,
            env.t,
        )?;
        let mut w = LicensesWindow {
            d,
            edit: None,
            ok: Buttons::new(&[t!("common.ok")], Some(0)),
            focus: Focus::Text,
            cues: false,
            frame: Rect::default(),
        };
        w.layout(env);
        let s = w.d.scale;
        match Edit::create(w.d.win, TEXT_ID, controls::edit_inner(w.frame), true, 12) {
            Ok(mut e) => {
                style_edit(&mut e, w.d.win, env.t, s, env.t.surface);
                e.set_limit(TEXT_LIMIT);
                e.set_text(&to_crlf(LICENSES_TEXT));
                e.set_readonly(true);
                e.set_selection(0, 0);
                e.scroll_caret();
                w.edit = Some(e);
            }
            Err(e) => crate::log_error!("licenses box: {e}"),
        }
        w.d.win.show(window::Show::Normal);
        w.set_focus(Focus::Text);
        Some(w)
    }

    fn activate(&self) {
        self.d.win.bring_to_front();
        match (self.focus, &self.edit) {
            (Focus::Text, Some(e)) => e.focus(),
            _ => self.d.win.focus(),
        }
    }

    fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        if let Some(e) = self.edit.as_mut() {
            style_edit(e, self.d.win, env.t, s, env.t.surface);
        }
        self.d.retheme(env.t);
    }

    /// The interface language changed: the title and OK (the licenses stay).
    fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("about.licenses_title"));
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let label = t!("common.ok");
        let ok_w = controls::button_width(env.gfx, label, s);
        let (frame, ok) = licenses_layout((self.d.w, self.d.h), s, ok_w);
        self.frame = frame;
        self.ok.labels = vec![label];
        self.ok.rects = vec![ok];
        if let Some(e) = &self.edit {
            e.set_rect(controls::edit_inner(frame));
        }
        self.d.win.invalidate();
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match (f, &self.edit) {
            (Focus::Text, Some(e)) => e.focus(),
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn toggle_focus(&mut self) {
        self.cues = true;
        self.set_focus(if self.focus == Focus::Text {
            Focus::Ok
        } else {
            Focus::Text
        });
    }

    fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                self.layout(env);
                None
            }
            Event::Command {
                id: TEXT_ID, code, ..
            } => {
                if code == EN_SETFOCUS {
                    self.focus = Focus::Text;
                }
                if code == EN_SETFOCUS || code == EN_KILLFOCUS {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            // Keys forwarded by the read-only box: the others scroll it.
            Event::EditKey { vk, mods, .. } if !mods.alt => match vk {
                VK_ESCAPE | VK_RETURN => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_TAB if !mods.ctrl => {
                    self.toggle_focus();
                    Some(0)
                }
                _ => None,
            },
            // System keys (Alt+F4, Alt+Space) go on to DefWindowProc.
            Event::KeyDown { vk, sys: false, .. } => {
                match vk {
                    VK_ESCAPE | VK_RETURN | VK_SPACE => out.push(Action::Close),
                    VK_TAB => self.toggle_focus(),
                    _ => {}
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if self.ok.hover_at(x, y) {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.ok.hover = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if self.ok.at(x, y).is_some() {
                    self.ok.pressed = Some(0);
                    self.ok.hover = Some(0);
                    self.d.win.set_capture();
                    self.set_focus(Focus::Ok);
                } else if self.frame.contains(x, y) {
                    self.set_focus(Focus::Text);
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                if self.ok.release(x, y).is_some() {
                    out.push(Action::Close);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.ok.pressed = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus => {
                if let (Focus::Text, Some(e)) = (self.focus, &self.edit) {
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
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    fn paint(&mut self, env: &Env) {
        let focused = self.edit.as_ref().is_some_and(|e| e.has_focus());
        let ok_focus =
            (self.focus == Focus::Ok && self.cues && self.d.win.has_focus()).then_some(0);
        let LicensesWindow { d, ok, frame, .. } = self;
        let (size, scale, frame) = ((d.w, d.h), d.scale, *frame);
        d.draw(env.gfx, env.software, |c| {
            paint_licenses(c, env.t, scale, size, frame, focused, ok, ok_focus, None)
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_licenses(
    c: &Canvas,
    t: &Tokens,
    s: f32,
    (w, h): (i32, i32),
    frame: Rect,
    focused: bool,
    ok: &Buttons,
    ok_focus: Option<usize>,
    text: Option<&str>,
) {
    let cx = Ctx::new(c, t, s);
    c.fill(Rect::new(0, 0, w, h), t.chrome_bg);
    // The box: a document surface with the edit border (accent when focused).
    c.fill(frame, t.surface);
    c.frame(frame, if focused { t.accent } else { t.control_border }, 1);
    if let Some(text) = text {
        paint_text(&cx, controls::edit_inner(frame), text);
    }
    ok.draw(&cx, ok_focus);
}

/// Snapshot mode: the EDIT's lines from the top, wrapped at words as the
/// EDIT wraps them, and its vertical scrollbar.
fn paint_text(cx: &Ctx, area: Rect, text: &str) {
    let s = cx.s;
    let lh = px(EDIT_LINE_H, s);
    let sw = px(EDIT_SCROLL_W, s).min(area.w);
    let margin = px(4, s);
    let tw = (area.w - sw - 2 * margin).max(0);
    let lines = wrap(text, tw, |t| cx.measure(t, W_REGULAR));
    let sb = Rect::new(area.right() - sw, area.y, sw, area.h);
    draw_scrollbar(
        cx,
        sb,
        thumb_rect(sb, (lines.len() as i32 * lh) as u64, area.h, 0, false, s),
        ScrollState::Normal,
    );
    cx.c.push_clip(Rect::new(area.x, area.y, (area.w - sw).max(0), area.h));
    for (i, line) in lines.iter().enumerate() {
        let y = area.y + px(1, s) + i as i32 * lh;
        if y >= area.bottom() {
            break;
        }
        cx.text(line, Rect::new(area.x + margin, y, tw, lh), cx.t.text);
    }
    cx.c.pop_clip();
}

/// `text` broken into lines no wider than `width` at spaces (a longer word
/// stays whole on its own line).
pub(crate) fn wrap(text: &str, width: i32, measure: impl Fn(&str) -> i32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if line.is_empty() || measure(&candidate) <= width {
                line = candidate;
            } else {
                out.push(std::mem::replace(&mut line, word.to_string()));
            }
        }
        out.push(line);
    }
    out
}

/// Snapshot mode (`--dialog about:licenses`): the licenses window at its
/// default size, the box focused.
pub fn snapshot_licenses(gfx: &Gfx, t: &Tokens, scale: f32) -> SysResult<BitmapTarget> {
    let (w, h) = (px(LICENSES_SIZE.0, scale), px(LICENSES_SIZE.1, scale));
    let label = t!("common.ok");
    let (frame, ok_r) = licenses_layout((w, h), scale, controls::button_width(gfx, label, scale));
    let mut ok = Buttons::new(&[label], Some(0));
    ok.rects = vec![ok_r];
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| {
        paint_licenses(
            c,
            t,
            scale,
            (w, h),
            frame,
            true,
            &ok,
            None,
            Some(LICENSES_TEXT),
        )
    })?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::widgets::controls::BUTTON_GAP;

    /// The space between About's buttons is at least a button gap.
    fn buttons_apart(l: &Layout, s: f32) -> bool {
        l.buttons[0].right() + px(BUTTON_GAP, s) <= l.buttons[1].x
    }

    #[test]
    fn content() {
        let [name, version, license] = lines();
        assert_eq!(name, "Lorem");
        assert_eq!(version, format!("Version {}", env!("CARGO_PKG_VERSION")));
        assert_eq!(license, "GPL-3.0-or-later");
        assert!(LICENSES_TEXT.starts_with("# Third-party licenses"));
        for part in [
            "symphonia",
            "MPL-2.0",
            "libopus",
            "WavPack",
            "Monkey's Audio",
        ] {
            assert!(LICENSES_TEXT.contains(part), "{part}");
        }
        // The box gets Windows line ends only.
        let text = to_crlf(LICENSES_TEXT);
        assert_eq!(text.matches('\n').count(), text.matches("\r\n").count());
        // Unit tests run in English (no test changes the process language).
        assert_eq!(button_labels(), ["Third-party licenses\u{2026}", "OK"]);
    }

    /// The texts of About in Turkish (§18): the name and the license
    /// identifier stay, the rest is translated.
    #[test]
    fn turkish_texts() {
        use crate::i18n::{format, text_in, Lang};
        let tr = |k| text_in(Lang::Tr, k);
        assert_eq!(tr("about.title"), "Lorem hakk\u{0131}nda");
        assert_eq!(
            format(tr("about.version"), &[("version", &"1.2.3")]),
            "S\u{00FC}r\u{00FC}m 1.2.3"
        );
        assert_eq!(
            format(text_in(Lang::En, "about.version"), &[("version", &"1.2.3")]),
            "Version 1.2.3"
        );
        for key in ["about.licenses", "about.licenses_title"] {
            assert_ne!(tr(key), text_in(Lang::En, key), "{key}");
        }
    }

    /// Both buttons and the three lines fit the fixed window in either
    /// language, at every scale, with the real UI font.
    #[test]
    fn about_fits_in_both_languages() {
        use crate::i18n::{format, text_in, Lang};
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for lang in [Lang::En, Lang::Tr] {
            let labels = [text_in(lang, "about.licenses"), text_in(lang, "common.ok")];
            let version = format(
                text_in(lang, "about.version"),
                &[("version", &build_info::VERSION)],
            );
            let lines = [build_info::NAME.to_string(), version, LICENSE.to_string()];
            for s in [1.0f32, 1.25, 1.5, 2.0] {
                let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
                let l = layout_for(&gfx, (w, h), s, &lines, labels);
                assert!(buttons_apart(&l, s), "{lang:?} at {s}");
                assert!(l.buttons[0].x >= px(PAD, s), "{lang:?} at {s}");
                assert!(l.text[0].right() <= w - px(PAD, s), "{lang:?} at {s}");
                // The button labels fit their buttons (`button_width`).
                for (b, label) in l.buttons.iter().zip(labels) {
                    let need = gfx.measure(label, font(s, W_REGULAR)).ceil() as i32;
                    assert!(need + px(8, s) <= b.w, "{lang:?} at {s}: {label}");
                }
            }
        }
    }

    #[test]
    fn about_layout_at_every_scale() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let (w, h) = (px(CLIENT.0, s), px(CLIENT.1, s));
            let bw = [px(140, s), px(75, s)];
            let l = compute_layout((w, h), s, px(100, s), bw);
            let pad = px(PAD, s);
            // Buttons: bottom corners, 12 px from the edges.
            assert_eq!((l.buttons[0].x, l.buttons[0].bottom()), (pad, h - pad));
            assert_eq!(
                (l.buttons[1].right(), l.buttons[1].bottom()),
                (w - pad, h - pad)
            );
            assert!(buttons_apart(&l, s));
            // Logo and lines inside the area above the buttons, centred.
            let (lx, ly) = l.logo;
            let logo = px(LOGO, s);
            assert!(lx >= pad && ly >= pad && ly + logo < l.buttons[0].y);
            assert_eq!(l.text[0].x, lx + logo + px(LOGO_GAP, s));
            assert!(l.text[2].bottom() < l.buttons[0].y);
            assert!(l.text[0].right() <= w - pad);
            let left = lx;
            let right = w - l.text[0].right();
            assert!((left - right).abs() <= 2, "{s}: {left} {right}");
            assert_eq!(ly + logo / 2, l.text[1].y + l.text[1].h / 2, "{s}");
        }
        // At 96 DPI.
        let l = compute_layout(CLIENT, 1.0, 100, [140, 75]);
        assert_eq!(
            l.buttons,
            [Rect::new(12, 185, 140, 23), Rect::new(293, 185, 75, 23)]
        );
        assert_eq!(l.logo, (116, 76));
        assert_eq!(l.text[0], Rect::new(164, 62, 100, 20));
    }

    #[test]
    fn licenses_layout_follows_the_window() {
        for s in [1.0f32, 1.5, 2.0] {
            for size in [LICENSES_SIZE, LICENSES_MIN] {
                let (w, h) = (px(size.0, s), px(size.1, s));
                let (frame, ok) = licenses_layout((w, h), s, px(75, s));
                let pad = px(PAD, s);
                assert_eq!((frame.x, frame.y, frame.right()), (pad, pad, w - pad));
                assert_eq!(frame.bottom() + pad, ok.y);
                assert_eq!((ok.right(), ok.bottom()), (w - pad, h - pad));
            }
        }
    }

    #[test]
    fn wrapping() {
        let measure = |t: &str| t.chars().count() as i32;
        assert_eq!(
            wrap("one two three\n\nfour", 7, measure),
            ["one two", "three", "", "four"]
        );
        assert_eq!(wrap("abcdefghij kl", 4, measure), ["abcdefghij", "kl"]);
    }
}
