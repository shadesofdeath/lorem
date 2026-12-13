//! File › Add location… (README §14.1): one box for an `http://` or `https://`
//! address — a stream or a `.pls` / `.m3u` link. OK appends it to the active
//! playlist as a URL item; it stays disabled until the address looks valid.

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::geom::{px, Rect};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_H, EDIT_H};

/// Client size (96 DPI).
pub const CLIENT: (i32, i32) = (480, 104);
const PAD: i32 = 12;
const LABEL_W: i32 = 40;
const URL_ID: u16 = 230;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

/// OK, Cancel; like the other texts read at layout and paint time (§18).
fn button_labels() -> [&'static str; 2] {
    [t!("common.ok"), t!("common.cancel")]
}

/// Width of the label column: [`LABEL_W`], wider when the label (a longer
/// translation, §18) would not fit before the box.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let base = px(LABEL_W, s);
    let text = gfx.measure(
        t!("dialog.location.url"),
        crate::ui::draw::font(s, crate::ui::draw::W_REGULAR),
    );
    if text <= (base - px(4, s)) as f32 {
        base
    } else {
        text.ceil() as i32 + px(8, s)
    }
}

/// The address to add, or `None` when `text` is not an `http://` / `https://` URL
/// with a host.
pub fn parse(text: &str) -> Option<String> {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let ok = !host.is_empty()
        && !host.starts_with(':')
        && !t.chars().any(|c| c.is_whitespace() || c.is_control());
    ok.then(|| t.to_string())
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Url,
    Button(usize),
}

pub struct LocationDialog {
    pub d: DialogWin,
    url: Option<Edit>,
    /// The hint under the box (shown while the text is not a valid address).
    hint: bool,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    url_r: Rect,
    hint_r: Rect,
}

impl LocationDialog {
    pub fn open(owner: WindowId, env: &Env) -> Option<LocationDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.location.title"),
            CLIENT,
            CLIENT,
            false,
            env.t,
        )?;
        let mut dlg = LocationDialog {
            d,
            url: None,
            hint: false,
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Url,
            cues: false,
            url_r: Rect::default(),
            hint_r: Rect::default(),
        };
        dlg.layout(env);
        let s = dlg.d.scale;
        match Edit::create(
            dlg.d.win,
            URL_ID,
            controls::edit_child_rect(dlg.url_r, s),
            false,
            12,
        ) {
            Ok(mut e) => {
                style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                e.set_limit(2048);
                e.set_cue("http://example.com/stream");
                dlg.url = Some(e);
            }
            Err(e) => crate::log_error!("location box: {e}"),
        }
        dlg.validate();
        dlg.d.win.show(window::Show::Normal);
        if let Some(e) = &dlg.url {
            e.focus();
        }
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        if let Some(e) = &self.url {
            e.focus();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        if let Some(e) = self.url.as_mut() {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation) and a new layout, since the label column and the buttons
    /// follow their texts. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.location.title"));
        self.layout(env);
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        (self.url_r, self.hint_r) =
            compute_layout(env.gfx, (self.d.w, self.d.h), s, &mut self.buttons);
        if let Some(e) = &self.url {
            e.set_rect(controls::edit_child_rect(self.url_r, s));
        }
    }

    fn text(&self) -> String {
        self.url.as_ref().map(|e| e.text()).unwrap_or_default()
    }

    /// OK is enabled only for a valid address; the hint shows for other text.
    fn validate(&mut self) -> Option<String> {
        let text = self.text();
        let url = parse(&text);
        self.hint = url.is_none() && !text.trim().is_empty();
        self.buttons.disabled = vec![url.is_none(), false];
        self.d.win.invalidate();
        url
    }

    fn accept(&mut self, out: &mut Vec<Action>) {
        if let Some(url) = self.validate() {
            out.push(Action::AddLocation(url));
            out.push(Action::Close);
        }
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => self.accept(out),
            _ => out.push(Action::Close),
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match f {
            Focus::Url => {
                if let Some(e) = &self.url {
                    e.focus();
                }
            }
            Focus::Button(_) => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let mut order = vec![Focus::Url];
        for i in 0..self.buttons.labels.len() {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Button(i));
            }
        }
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let n = order.len();
        self.set_focus(
            order[if back {
                (cur + n - 1) % n
            } else {
                (cur + 1) % n
            }],
        );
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
            Event::Command { id, code, .. } if id == URL_ID => {
                if code == EN_CHANGE {
                    self.validate();
                } else if code == EN_SETFOCUS {
                    self.focus = Focus::Url;
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_RETURN => {
                    self.accept(out);
                    Some(0)
                }
                VK_TAB => {
                    self.next_focus(mods.shift);
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        Focus::Url if vk == VK_RETURN => self.accept(out),
                        Focus::Url => {}
                    },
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
                    self.d.win.set_capture();
                    self.set_focus(Focus::Button(i));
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
                    self.press(i, out);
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

    fn paint(&mut self, env: &Env) {
        let url_focus = self.url.as_ref().is_some_and(|e| e.has_focus());
        let button_focus = match self.focus {
            Focus::Button(i) if self.cues && self.d.win.has_focus() => Some(i),
            _ => None,
        };
        let LocationDialog {
            d,
            hint,
            buttons,
            url_r,
            hint_r,
            ..
        } = self;
        let p = Paint {
            url_r: *url_r,
            hint_r: *hint_r,
            hint: *hint,
            buttons,
            url_focus,
            button_focus,
            text: None,
            size: (d.w, d.h),
            scale: d.scale,
        };
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// (address box, hint line); lays out the buttons.
fn compute_layout(gfx: &Gfx, (w, h): (i32, i32), s: f32, buttons: &mut Buttons) -> (Rect, Rect) {
    let pad = px(PAD, s);
    let x = pad + label_w(gfx, s);
    let ew = (w - x - pad).max(0);
    let url = Rect::new(x, pad, ew, px(EDIT_H, s));
    let hint = Rect::new(x, url.bottom() + px(3, s), ew, px(16, s));
    let bh = px(BUTTON_H, s);
    buttons.labels = button_labels().to_vec();
    buttons.layout(
        gfx,
        Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh),
        s,
    );
    (url, hint)
}

struct Paint<'a> {
    url_r: Rect,
    hint_r: Rect,
    hint: bool,
    buttons: &'a Buttons,
    url_focus: bool,
    button_focus: Option<usize>,
    /// Snapshot mode has no native EDIT: the text drawn in its place.
    text: Option<&'a str>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let pad = px(PAD, s);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    cx.text(
        t!("dialog.location.url"),
        Rect::new(pad, p.url_r.y, p.url_r.x - pad, p.url_r.h),
        t.text,
    );
    controls::draw_edit_frame(&cx, p.url_r, p.url_focus);
    if let Some(text) = p.text {
        let er = controls::edit_child_rect(p.url_r, s);
        cx.text(text, er.inset(0, 0, 0, px(3, s)), t.text);
    }
    if p.hint {
        cx.text(t!("dialog.location.hint"), p.hint_r, t.text_secondary);
    }
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode (`--dialog add-location`, §20.2): the window with `text` typed.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, text: &str) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let (url_r, hint_r) = compute_layout(gfx, (w, h), scale, &mut buttons);
    let valid = parse(text).is_some();
    buttons.disabled = vec![!valid, false];
    let p = Paint {
        url_r,
        hint_r,
        hint: !valid && !text.trim().is_empty(),
        buttons: &buttons,
        url_focus: true,
        button_focus: None,
        text: Some(text),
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

    #[test]
    fn addresses_need_a_scheme_and_a_host() {
        assert_eq!(
            parse("  http://radio.example:8000/live  ").as_deref(),
            Some("http://radio.example:8000/live")
        );
        assert_eq!(
            parse("HTTPS://radio.example/list.pls").as_deref(),
            Some("HTTPS://radio.example/list.pls")
        );
        assert!(parse("radio.example/live").is_none());
        assert!(parse("http://").is_none());
        assert!(parse("http:///live").is_none());
        assert!(parse("http://:8000/").is_none());
        assert!(parse("http://a b/").is_none());
        assert!(parse("ftp://radio.example/").is_none());
        assert!(parse("").is_none());
    }
}
