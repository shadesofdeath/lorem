//! Edit lyrics (§7.7: 520×480): a native multi-line EDIT (Segoe UI 12 px, not
//! monospace) holding the track's lyrics, Save · Cancel. Resizable; the text
//! box follows the window. Enter inserts a new line; Tab moves to the
//! buttons, Ctrl+Enter saves, Esc closes.
//!
//! Save returns [`Action::LyricsSave`] (LF line ends) followed by
//! [`Action::Close`].

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::geom::{px, Rect};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_GAP, BUTTON_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};

const PAD: i32 = 12;
/// Default and minimum client sizes (96 DPI).
pub const SIZE: (i32, i32) = (520, 480);
pub const MIN_SIZE: (i32, i32) = (360, 300);
const TEXT_ID: u16 = 260;
/// Characters the box accepts (the EDIT default is 30,000).
const TEXT_LIMIT: usize = 1 << 20;
const EN_SETFOCUS: u16 = 0x0100;
const EN_KILLFOCUS: u16 = 0x0200;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

/// Save, Cancel; read at layout time (§18).
fn button_labels() -> [&'static str; 2] {
    [t!("common.save"), t!("common.cancel")]
}
/// Snapshot mode: line height of the 12 px EDIT font and the width of the
/// EDIT's vertical scrollbar.
const LINE_H: i32 = 16;
const EDIT_SCROLL_W: i32 = 17;

/// Text for the EDIT: every line end (LF, CRLF or CR) as CRLF.
pub fn to_crlf(text: &str) -> String {
    from_crlf(text).replace('\n', "\r\n")
}

/// Text from the EDIT: every line end as LF.
pub fn from_crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Text,
    Button(usize),
}

/// (text box frame, [Save, Cancel]) for a client area of `w`×`h`; `widths`
/// are the button widths.
fn compute_layout((w, h): (i32, i32), s: f32, widths: [i32; 2]) -> (Rect, [Rect; 2]) {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let by = h - pad - bh;
    let cancel = Rect::new(w - pad - widths[1], by, widths[1], bh);
    let save = Rect::new(cancel.x - px(BUTTON_GAP, s) - widths[0], by, widths[0], bh);
    let frame = Rect::new(pad, pad, (w - 2 * pad).max(0), (by - 2 * pad).max(0));
    (frame, [save, cancel])
}

pub struct LyricsEditorDialog {
    pub d: DialogWin,
    edit: Option<Edit>,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    frame: Rect,
}

impl LyricsEditorDialog {
    /// Opens the editor with `text` (any line ends).
    pub fn open(owner: WindowId, env: &Env, text: &str) -> Option<LyricsEditorDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.lyrics_editor.title"),
            SIZE,
            MIN_SIZE,
            true,
            env.t,
        )?;
        let mut dlg = LyricsEditorDialog {
            d,
            edit: None,
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Text,
            cues: false,
            frame: Rect::default(),
        };
        dlg.layout(env);
        let s = dlg.d.scale;
        match Edit::create(
            dlg.d.win,
            TEXT_ID,
            controls::edit_inner(dlg.frame),
            true,
            12,
        ) {
            Ok(mut e) => {
                style_edit(&mut e, dlg.d.win, env.t, s, env.t.surface);
                e.set_limit(TEXT_LIMIT);
                e.set_text(&to_crlf(text));
                e.set_selection(0, 0);
                e.scroll_caret();
                dlg.edit = Some(e);
            }
            Err(e) => crate::log_error!("lyrics editor box: {e}"),
        }
        dlg.d.win.show(window::Show::Normal);
        if let Some(e) = &dlg.edit {
            e.focus();
        }
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        match (self.focus, &self.edit) {
            (Focus::Text, Some(e)) => e.focus(),
            _ => self.d.win.focus(),
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        if let Some(e) = self.edit.as_mut() {
            style_edit(e, self.d.win, env.t, s, env.t.surface);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation) and the buttons, whose widths follow their labels. Also
    /// done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.lyrics_editor.title"));
        self.layout(env);
    }

    /// The text as it is now (LF line ends).
    pub fn text(&self) -> String {
        self.edit
            .as_ref()
            .map(|e| from_crlf(&e.text()))
            .unwrap_or_default()
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let labels = button_labels();
        let widths = labels.map(|b| controls::button_width(env.gfx, b, s));
        let (frame, buttons) = compute_layout((self.d.w, self.d.h), s, widths);
        self.frame = frame;
        self.buttons.labels = labels.to_vec();
        self.buttons.rects = buttons.to_vec();
        if let Some(e) = &self.edit {
            e.set_rect(controls::edit_inner(frame));
        }
        self.d.win.invalidate();
    }

    fn save(&mut self, out: &mut Vec<Action>) {
        out.push(Action::LyricsSave(self.text()));
        out.push(Action::Close);
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => self.save(out),
            _ => out.push(Action::Close),
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match (f, &self.edit) {
            (Focus::Text, Some(e)) => e.focus(),
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    /// Tab order: text, Save, Cancel.
    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = [Focus::Text, Focus::Button(0), Focus::Button(1)];
        let n = order.len();
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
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
                    self.d.win.invalidate();
                } else if code == EN_KILLFOCUS {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            // Keys forwarded by the EDIT: everything else (Enter included) edits.
            Event::EditKey { vk, mods, .. } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_TAB if !mods.ctrl => {
                    self.next_focus(mods.shift);
                    Some(0)
                }
                VK_RETURN if mods.ctrl && !mods.alt => {
                    self.save(out);
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN if mods.ctrl => self.save(out),
                    VK_RETURN | VK_SPACE => {
                        if let Focus::Button(i) = self.focus {
                            self.press(i, out);
                        }
                    }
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
        let button_focus = match self.focus {
            Focus::Button(i) if self.cues && self.d.win.has_focus() => Some(i),
            _ => None,
        };
        let p = Paint {
            frame: self.frame,
            focused,
            buttons: &self.buttons,
            button_focus,
            text: None,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        let LyricsEditorDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Everything the dialog draws (shared by the window and snapshot mode).
struct Paint<'a> {
    frame: Rect,
    focused: bool,
    buttons: &'a Buttons,
    button_focus: Option<usize>,
    /// Snapshot mode has no native EDIT: the text drawn in its place.
    text: Option<&'a str>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    // The box: a document surface with the edit border (accent when focused).
    c.fill(p.frame, t.surface);
    c.frame(
        p.frame,
        if p.focused {
            t.accent
        } else {
            t.control_border
        },
        1,
    );
    if let Some(text) = p.text {
        paint_text(&cx, controls::edit_inner(p.frame), text);
    }
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode: the EDIT's lines (from the top) and its vertical scrollbar.
fn paint_text(cx: &Ctx, area: Rect, text: &str) {
    let s = cx.s;
    let lh = px(LINE_H, s);
    let lines: Vec<&str> = text.lines().collect();
    let sw = px(EDIT_SCROLL_W, s).min(area.w);
    let sb = Rect::new(area.right() - sw, area.y, sw, area.h);
    let content_h = lines.len() as i32 * lh;
    draw_scrollbar(
        cx,
        sb,
        thumb_rect(sb, content_h as u64, area.h, 0, false, s),
        ScrollState::Normal,
    );
    let margin = px(3, s);
    let tw = (area.w - sw - 2 * margin).max(0);
    cx.c.push_clip(Rect::new(area.x, area.y, (area.w - sw).max(0), area.h));
    for (i, line) in lines.iter().enumerate() {
        let y = area.y + i as i32 * lh;
        if y >= area.bottom() {
            break;
        }
        cx.text(line, Rect::new(area.x + margin, y, tw, lh), cx.t.text);
    }
    cx.c.pop_clip();
}

/// Snapshot mode (`--dialog lyrics-editor`, §20.2): `text` in the focused box.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, text: &str) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let widths = button_labels().map(|b| controls::button_width(gfx, b, scale));
    let (frame, rects) = compute_layout((w, h), scale, widths);
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    buttons.rects = rects.to_vec();
    let p = Paint {
        frame,
        focused: true,
        buttons: &buttons,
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
    fn line_ends_convert() {
        assert_eq!(to_crlf("a\nb\r\nc\rd"), "a\r\nb\r\nc\r\nd");
        assert_eq!(to_crlf("one\n\ntwo\n"), "one\r\n\r\ntwo\r\n");
        assert_eq!(from_crlf("a\r\nb\rc\nd"), "a\nb\nc\nd");
        let text = "[00:12.00]Salt on the window\n\n[00:19.00]counting the ferries";
        assert_eq!(from_crlf(&to_crlf(text)), text);
        assert_eq!(to_crlf(""), "");
    }

    #[test]
    fn layout_at_96_dpi() {
        let (frame, b) = compute_layout(SIZE, 1.0, [75, 75]);
        assert_eq!(frame, Rect::new(12, 12, 496, 421));
        assert_eq!(
            b,
            [Rect::new(352, 445, 75, 23), Rect::new(433, 445, 75, 23)]
        );
        assert_eq!(controls::edit_inner(frame), Rect::new(13, 13, 494, 419));
    }

    #[test]
    fn layout_fits_at_every_scale_and_the_minimum_size() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            for size in [SIZE, MIN_SIZE] {
                let (w, h) = (px(size.0, s), px(size.1, s));
                let bw = px(75, s);
                let (frame, b) = compute_layout((w, h), s, [bw, bw]);
                let pad = px(PAD, s);
                assert_eq!((frame.x, frame.y), (pad, pad));
                assert_eq!(frame.right(), w - pad);
                assert!(frame.w > 0 && frame.h > 0);
                assert_eq!(frame.bottom() + pad, b[0].y, "{s}");
                assert_eq!(b[1].right(), w - pad);
                assert_eq!(b[1].bottom(), h - pad);
                assert!(b[0].right() < b[1].x);
                assert!(b[0].x > pad);
            }
        }
    }
}
