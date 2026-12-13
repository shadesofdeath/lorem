//! Format from file name (§7.7: 520×360, §11): a pattern such as
//! `%tracknumber% - %title%` and a preview list (File name → fields), OK ·
//! Cancel. Opened from Library › Tagging (OK writes the tags) or from the
//! Properties window (OK fills its fields).

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::app::tagedit::{fields_from_name, file_name_edits};
use crate::geom::{px, Rect};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::tags::filename::{parse_pattern, Pattern};
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_H, EDIT_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};
use crate::ui::widgets::props;

const PAD: i32 = 12;
const LABEL_W: i32 = 56;
const HEADER_H: i32 = 20;
const ROW_H: i32 = 19;
const SCROLL_W: i32 = 12;
const CELL_PAD: i32 = 6;
const PATTERN_ID: u16 = 240;
const EN_CHANGE: u16 = 0x0300;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
/// The pattern the window starts with (§7.7 example).
pub const DEFAULT_PATTERN: &str = "%tracknumber% - %title%";

/// OK, Cancel; like the other texts read at layout and paint time (§18).
fn button_labels() -> [&'static str; 2] {
    [t!("common.ok"), t!("common.cancel")]
}

/// Width of the label column: [`LABEL_W`], wider when the label (a longer
/// translation, §18) would not fit before the box.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let base = px(LABEL_W, s);
    let text = gfx.measure(
        t!("dialog.format.pattern"),
        crate::ui::draw::font(s, crate::ui::draw::W_REGULAR),
    );
    if text <= (base - px(4, s)) as f32 {
        base
    } else {
        text.ceil() as i32 + px(8, s)
    }
}

/// Where the fields go.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Library › Tagging: OK writes the tags.
    Write,
    /// The Properties window: OK fills its fields.
    Properties,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Pattern,
    Button(usize),
}

/// One preview line: the file name and what the pattern finds in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewRow {
    pub name: String,
    /// `Track number: 03 · Title: Paper Boats` (field names in the interface
    /// language, §18); `None` = no match.
    pub fields: Option<String>,
}

/// Preview of `pattern` over `paths` (error text when the pattern is invalid).
pub fn preview(paths: &[String], pattern: &str) -> (Vec<PreviewRow>, Option<String>) {
    let parsed: Result<Pattern, String> = parse_pattern(pattern).map_err(|e| e.to_string());
    let rows = paths
        .iter()
        .map(|p| {
            let name = p.rsplit(['\\', '/']).next().unwrap_or(p).to_string();
            let fields = parsed.as_ref().ok().and_then(|pat| {
                fields_from_name(p, pat).map(|f| {
                    f.iter()
                        .map(|(n, v)| format!("{}: {v}", props::field_label(n)))
                        .collect::<Vec<_>>()
                        .join(" \u{00B7} ")
                })
            });
            PreviewRow { name, fields }
        })
        .collect();
    (rows, parsed.err())
}

pub struct FormatDialog {
    pub d: DialogWin,
    paths: Vec<String>,
    target: Target,
    pattern: Option<Edit>,
    rows: Vec<PreviewRow>,
    error: Option<String>,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    scroll: i32,
    thumb_drag: Option<(i32, i32)>,
    l: Layout,
}

#[derive(Clone, Copy, Debug, Default)]
struct Layout {
    pattern: Rect,
    error: Rect,
    list: Rect,
    header: Rect,
    rows: Rect,
    sb: Option<Rect>,
    name_w: i32,
}

impl FormatDialog {
    pub fn open(
        owner: WindowId,
        env: &Env,
        paths: Vec<String>,
        target: Target,
    ) -> Option<FormatDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.format.title"),
            (520, 360),
            (520, 360),
            false,
            env.t,
        )?;
        let mut dlg = FormatDialog {
            d,
            paths,
            target,
            pattern: None,
            rows: Vec::new(),
            error: None,
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Pattern,
            cues: false,
            scroll: 0,
            thumb_drag: None,
            l: Layout::default(),
        };
        dlg.layout(env);
        let s = dlg.d.scale;
        let r = controls::edit_child_rect(dlg.l.pattern, s);
        match Edit::create(dlg.d.win, PATTERN_ID, r, false, 12) {
            Ok(mut e) => {
                style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                e.set_limit(512);
                e.set_text(DEFAULT_PATTERN);
                e.select_all();
                dlg.pattern = Some(e);
            }
            Err(e) => crate::log_error!("pattern box: {e}"),
        }
        dlg.update();
        dlg.d.win.show(window::Show::Normal);
        if let Some(e) = &dlg.pattern {
            e.focus();
        }
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        if let Some(e) = &self.pattern {
            e.focus();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        if let Some(e) = self.pattern.as_mut() {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation), the preview (it names the fields) and a new layout,
    /// since the label column and the buttons follow their texts. Also done by
    /// [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.format.title"));
        self.update();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn text(&self) -> String {
        self.pattern.as_ref().map(|e| e.text()).unwrap_or_default()
    }

    /// Recomputes the preview; OK needs a valid pattern that fits a file.
    fn update(&mut self) {
        let (rows, error) = preview(&self.paths, &self.text());
        let any = rows.iter().any(|r| r.fields.is_some());
        self.rows = rows;
        self.error = error;
        self.buttons.disabled = vec![!any, false];
        if self.focus == Focus::Button(0) && !any {
            self.focus = Focus::Pattern;
        }
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            self.paths.len(),
            &mut self.buttons,
        );
        if let Some(e) = &self.pattern {
            e.set_rect(controls::edit_child_rect(self.l.pattern, self.d.scale));
        }
        self.set_scroll(self.scroll);
    }

    fn max_scroll(&self) -> i32 {
        (self.paths.len() as i32 * px(ROW_H, self.d.scale) - self.l.rows.h).max(0)
    }

    fn set_scroll(&mut self, v: i32) {
        let v = v.clamp(0, self.max_scroll());
        if v != self.scroll {
            self.scroll = v;
            self.d.win.invalidate();
        }
    }

    fn thumb(&self) -> Option<Rect> {
        thumb_rect(
            self.l.sb?,
            (self.paths.len() as i32 * px(ROW_H, self.d.scale)) as u64,
            self.l.rows.h,
            self.scroll as i64,
            true,
            self.d.scale,
        )
    }

    fn accept(&mut self, out: &mut Vec<Action>) {
        let text = self.text();
        let Ok(p) = parse_pattern(&text) else {
            return;
        };
        if self.buttons.disabled.first().copied().unwrap_or(true) {
            return;
        }
        match self.target {
            Target::Write => {
                let edits = file_name_edits(&self.paths, &p);
                if !edits.is_empty() {
                    out.push(Action::WriteTags(edits));
                }
            }
            Target::Properties => out.push(Action::FormatPattern(text.trim().to_string())),
        }
        out.push(Action::Close);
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
            Focus::Pattern => {
                if let Some(e) = &self.pattern {
                    e.focus();
                }
            }
            Focus::Button(_) => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let mut order = vec![Focus::Pattern];
        for i in 0..2 {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Button(i));
            }
        }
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
                id: PATTERN_ID,
                code,
                ..
            } => {
                if code == EN_CHANGE {
                    self.update();
                } else if code == 0x0100 {
                    self.focus = Focus::Pattern;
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
                        Focus::Pattern if vk == VK_RETURN => self.accept(out),
                        Focus::Pattern => {}
                    },
                    _ => {}
                }
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                let lines = window::wheel_scroll_lines().clamp(1, 20) as i32;
                let step = delta * lines * px(ROW_H, self.d.scale) / 120;
                self.set_scroll(self.scroll - step);
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some((grab, s0)) = self.thumb_drag {
                    if let (Some(sb), Some(th)) = (self.l.sb, self.thumb()) {
                        let track = (sb.h - th.h).max(1);
                        let v = s0
                            + ((y - grab) as i64 * self.max_scroll() as i64 / track as i64) as i32;
                        self.set_scroll(v);
                    }
                    return Some(0);
                }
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
                } else if let (Some(sb), Some(th)) = (self.l.sb, self.thumb()) {
                    if th.contains(x, y) {
                        self.thumb_drag = Some((y, self.scroll));
                        self.d.win.set_capture();
                    } else if sb.contains(x, y) {
                        let page = self.l.rows.h - px(ROW_H, self.d.scale);
                        self.set_scroll(if y < th.y {
                            self.scroll - page
                        } else {
                            self.scroll + page
                        });
                    }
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
                self.thumb_drag = None;
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.thumb_drag = None;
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
        let pattern_focus = self.pattern.as_ref().is_some_and(|e| e.has_focus());
        let button_focus = match self.focus {
            Focus::Button(i) if self.cues && self.d.win.has_focus() => Some(i),
            _ => None,
        };
        let p = Paint {
            l: self.l,
            rows: &self.rows,
            error: self.error.as_deref(),
            buttons: &self.buttons,
            pattern_focus,
            button_focus,
            scroll: self.scroll,
            thumb: self.thumb(),
            dragging: self.thumb_drag.is_some(),
            text: None,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        let FormatDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    n: usize,
    buttons: &mut Buttons,
) -> Layout {
    let pad = px(PAD, s);
    let x = pad + label_w(gfx, s);
    let pattern = Rect::new(x, pad, (w - x - pad).max(0), px(EDIT_H, s));
    let error = Rect::new(
        x,
        pattern.bottom() + px(3, s),
        (w - x - pad).max(0),
        px(16, s),
    );
    let bh = px(BUTTON_H, s);
    let row = Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh);
    buttons.labels = button_labels().to_vec();
    buttons.layout(gfx, row, s);
    let top = error.bottom() + px(6, s);
    let list = Rect::new(pad, top, (w - 2 * pad).max(0), (row.y - pad - top).max(0));
    let inner = list.inset_all(1);
    let header = Rect::new(inner.x, inner.y, inner.w, px(HEADER_H, s).min(inner.h));
    let body = Rect::new(
        inner.x,
        header.bottom(),
        inner.w,
        (inner.bottom() - header.bottom()).max(0),
    );
    let (rows, sb) = if n as i32 * px(ROW_H, s) > body.h {
        let sw = px(SCROLL_W, s);
        (
            Rect::new(body.x, body.y, (body.w - sw).max(0), body.h),
            Some(Rect::new(body.right() - sw, body.y, sw, body.h)),
        )
    } else {
        (body, None)
    };
    Layout {
        pattern,
        error,
        list,
        header,
        rows,
        sb,
        name_w: rows.w * 2 / 5,
    }
}

struct Paint<'a> {
    l: Layout,
    rows: &'a [PreviewRow],
    error: Option<&'a str>,
    buttons: &'a Buttons,
    pattern_focus: bool,
    button_focus: Option<usize>,
    scroll: i32,
    thumb: Option<Rect>,
    dragging: bool,
    /// Snapshot mode has no native EDIT: the pattern drawn in its place.
    text: Option<&'a str>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    let pad = px(PAD, s);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    cx.text(
        t!("dialog.format.pattern"),
        Rect::new(pad, l.pattern.y, l.pattern.x - pad, l.pattern.h),
        t.text,
    );
    controls::draw_edit_frame(&cx, l.pattern, p.pattern_focus);
    if let Some(text) = p.text {
        let er = controls::edit_child_rect(l.pattern, s);
        cx.text(text, er.inset(0, 0, 0, px(3, s)), t.text);
    }
    if let Some(e) = p.error {
        cx.text(e, l.error, t.text_secondary);
    }
    c.fill(l.list, t.surface);
    c.frame(l.list, t.line, 1);
    let cp = px(CELL_PAD, s);
    let h = l.header;
    c.fill(h, t.header_bg);
    c.hline(h.x, h.bottom() - 1, h.w, t.line_header);
    c.vline(h.x + l.name_w - 1, h.y, h.h - 1, t.line_header);
    cx.text(
        t!("props.file_name"),
        Rect::new(h.x + cp, h.y, (l.name_w - 2 * cp).max(0), h.h - 1),
        t.text_header,
    );
    cx.text(
        t!("dialog.format.fields"),
        Rect::new(
            h.x + l.name_w + cp,
            h.y,
            (h.w - l.name_w - 2 * cp).max(0),
            h.h - 1,
        ),
        t.text_header,
    );
    let row_h = px(ROW_H, s);
    c.push_clip(l.rows);
    for (i, r) in p.rows.iter().enumerate() {
        let y = l.rows.y + i as i32 * row_h - p.scroll;
        if y + row_h <= l.rows.y || y >= l.rows.bottom() {
            continue;
        }
        cx.text(
            &r.name,
            Rect::new(l.rows.x + cp, y, (l.name_w - 2 * cp).max(0), row_h),
            t.text,
        );
        let vr = Rect::new(
            l.rows.x + l.name_w + cp,
            y,
            (l.rows.w - l.name_w - 2 * cp).max(0),
            row_h,
        );
        match &r.fields {
            Some(f) => cx.text(f, vr, t.text),
            None => cx.text(t!("dialog.format.no_match"), vr, t.text_disabled),
        }
    }
    c.pop_clip();
    if let Some(sb) = l.sb {
        let st = if p.dragging {
            ScrollState::Drag
        } else {
            ScrollState::Normal
        };
        draw_scrollbar(&cx, sb, p.thumb, st);
    }
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode (`--dialog format-from-file-name`, §20.2).
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    paths: &[String],
    pattern: &str,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(520, scale), px(360, scale));
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let l = compute_layout(gfx, (w, h), scale, paths.len(), &mut buttons);
    let (rows, error) = preview(paths, pattern);
    buttons.disabled = vec![!rows.iter().any(|r| r.fields.is_some()), false];
    let thumb = l.sb.and_then(|sb| {
        thumb_rect(
            sb,
            (paths.len() as i32 * px(ROW_H, scale)) as u64,
            l.rows.h,
            0,
            true,
            scale,
        )
    });
    let p = Paint {
        l,
        rows: &rows,
        error: error.as_deref(),
        buttons: &buttons,
        pattern_focus: true,
        button_focus: None,
        scroll: 0,
        thumb,
        dragging: false,
        text: Some(pattern),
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
    fn preview_lists_what_the_pattern_finds() {
        let paths = vec![
            "C:\\M\\03 - Paper Boats.flac".to_string(),
            "C:\\M\\cover.flac".to_string(),
        ];
        let (rows, err) = preview(&paths, DEFAULT_PATTERN);
        assert_eq!(err, None);
        assert_eq!(rows[0].name, "03 - Paper Boats.flac");
        assert_eq!(
            rows[0].fields.as_deref(),
            Some("Track number: 03 \u{00B7} Title: Paper Boats")
        );
        assert_eq!(rows[1].fields, None);
        let (rows, err) = preview(&paths, "%nope%");
        assert_eq!(err.as_deref(), Some("unknown field %nope%"));
        assert!(rows.iter().all(|r| r.fields.is_none()));
    }
}
