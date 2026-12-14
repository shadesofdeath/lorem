//! "New autoplaylist…" (§10.4): a query and a sort field. The query is checked
//! as you type (errors in `text.secondary` under the box); OK creates the
//! read-only playlist, named after the query with " (auto)". The playlist
//! manager's "Edit query…" (Faz 40) opens it on an autoplaylist's query and
//! sort; OK then changes that playlist (its name stays).

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::app::library::parse_sort;
use crate::geom::{px, Rect};
use crate::library::query;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_H, EDIT_H};

const PAD: i32 = 12;
const LABEL_W: i32 = 56;
const QUERY_ID: u16 = 210;
const SORT_ID: u16 = 211;
const EN_CHANGE: u16 = 0x0300;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
/// Longest query text used as the playlist name.
const NAME_MAX: usize = 40;

/// OK, Cancel; like the other texts read at layout and paint time (§18).
fn button_labels() -> [&'static str; 2] {
    [t!("common.ok"), t!("common.cancel")]
}

/// Query:, Sort by:.
fn labels() -> [&'static str; 2] {
    [
        t!("dialog.autoplaylist.query"),
        t!("dialog.autoplaylist.sort"),
    ]
}

/// Width of the label column: [`LABEL_W`], wider when a label (a longer
/// translation, §18) would not fit before its box.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let base = px(LABEL_W, s);
    let font = crate::ui::draw::font(s, crate::ui::draw::W_REGULAR);
    let text = labels()
        .iter()
        .map(|l| gfx.measure(l, font))
        .fold(0.0f32, f32::max);
    if text <= (base - px(4, s)) as f32 {
        base
    } else {
        text.ceil() as i32 + px(8, s)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Query,
    Sort,
    Button(usize),
}

pub struct AutoplaylistDialog {
    pub d: DialogWin,
    query: Option<Edit>,
    sort: Option<Edit>,
    error: Option<String>,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    query_r: Rect,
    sort_r: Rect,
    error_r: Rect,
    /// Edit query…: the id of the autoplaylist being changed.
    edit: Option<u32>,
}

/// The window title: new, or editing an autoplaylist.
fn title(edit: Option<u32>) -> &'static str {
    if edit.is_some() {
        t!("dialog.autoplaylist.edit_title")
    } else {
        t!("dialog.autoplaylist.title")
    }
}

/// Playlist name for a query: its text, shortened.
fn name_for(q: &str) -> String {
    let q = q.trim();
    if q.chars().count() <= NAME_MAX {
        return q.to_string();
    }
    let mut s: String = q.chars().take(NAME_MAX - 1).collect();
    s.push('\u{2026}');
    s
}

impl AutoplaylistDialog {
    pub fn open(owner: WindowId, env: &Env) -> Option<AutoplaylistDialog> {
        Self::open_with(owner, env, None, "", "")
    }

    /// Edit query… (Faz 40): the window on autoplaylist `id`'s `query` and
    /// `sort`.
    pub fn open_edit(
        owner: WindowId,
        env: &Env,
        id: u32,
        query: &str,
        sort: &str,
    ) -> Option<AutoplaylistDialog> {
        Self::open_with(owner, env, Some(id), query, sort)
    }

    fn open_with(
        owner: WindowId,
        env: &Env,
        edit: Option<u32>,
        query: &str,
        sort: &str,
    ) -> Option<AutoplaylistDialog> {
        let d = DialogWin::create(owner, title(edit), (480, 130), (480, 130), false, env.t)?;
        let mut dlg = AutoplaylistDialog {
            d,
            query: None,
            sort: None,
            error: None,
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Query,
            cues: false,
            query_r: Rect::default(),
            sort_r: Rect::default(),
            error_r: Rect::default(),
            edit,
        };
        dlg.layout(env);
        let s = dlg.d.scale;
        for (id, r, cue) in [
            (QUERY_ID, dlg.query_r, t!("dialog.autoplaylist.query_cue")),
            (SORT_ID, dlg.sort_r, t!("dialog.autoplaylist.sort_cue")),
        ] {
            match Edit::create(dlg.d.win, id, controls::edit_child_rect(r, s), false, 12) {
                Ok(mut e) => {
                    style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(1024);
                    e.set_cue(cue);
                    if id == QUERY_ID {
                        e.set_text(query);
                        dlg.query = Some(e);
                    } else {
                        e.set_text(sort);
                        dlg.sort = Some(e);
                    }
                }
                Err(e) => crate::log_error!("autoplaylist box: {e}"),
            }
        }
        dlg.validate();
        dlg.d.win.show(window::Show::Normal);
        if let Some(e) = &dlg.query {
            e.focus();
        }
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        if let Some(e) = &self.query {
            e.focus();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        for e in [self.query.as_mut(), self.sort.as_mut()]
            .into_iter()
            .flatten()
        {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the native texts set at creation
    /// (window title, cue banners), the error line (checked again) and a new
    /// layout, since the label column and the buttons follow their texts. Also
    /// done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(title(self.edit));
        if let Some(e) = &self.query {
            e.set_cue(t!("dialog.autoplaylist.query_cue"));
        }
        if let Some(e) = &self.sort {
            e.set_cue(t!("dialog.autoplaylist.sort_cue"));
        }
        self.validate();
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        (self.query_r, self.error_r, self.sort_r) =
            compute_layout(env.gfx, (self.d.w, self.d.h), s, &mut self.buttons);
        if let Some(e) = &self.query {
            e.set_rect(controls::edit_child_rect(self.query_r, s));
        }
        if let Some(e) = &self.sort {
            e.set_rect(controls::edit_child_rect(self.sort_r, s));
        }
    }

    fn texts(&self) -> (String, String) {
        (
            self.query.as_ref().map(|e| e.text()).unwrap_or_default(),
            self.sort.as_ref().map(|e| e.text()).unwrap_or_default(),
        )
    }

    /// Checks both fields; OK is enabled only when they are valid.
    fn validate(&mut self) -> bool {
        let (q, sort) = self.texts();
        self.error = if q.trim().is_empty() {
            None
        } else if let Err(e) = query::compile(&q, 0) {
            Some(e.to_string())
        } else {
            parse_sort(&sort).err()
        };
        let ok = !q.trim().is_empty() && self.error.is_none();
        self.buttons.disabled = vec![!ok, false];
        self.d.win.invalidate();
        ok
    }

    fn accept(&mut self, out: &mut Vec<Action>) {
        if !self.validate() {
            return;
        }
        let (q, sort) = self.texts();
        out.push(match self.edit {
            Some(id) => Action::EditAuto {
                id,
                query: q.trim().to_string(),
                sort: sort.trim().to_string(),
            },
            None => Action::CreateAuto {
                name: name_for(&q),
                query: q.trim().to_string(),
                sort: sort.trim().to_string(),
            },
        });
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
            Focus::Query => {
                if let Some(e) = &self.query {
                    e.focus();
                }
            }
            Focus::Sort => {
                if let Some(e) = &self.sort {
                    e.focus();
                }
            }
            Focus::Button(_) => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let mut order = vec![Focus::Query, Focus::Sort];
        for i in 0..2 {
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
            Event::Command { id, code, .. } if id == QUERY_ID || id == SORT_ID => {
                if code == EN_CHANGE {
                    self.validate();
                } else if code == 0x0100 {
                    self.focus = if id == QUERY_ID {
                        Focus::Query
                    } else {
                        Focus::Sort
                    };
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
                        _ if vk == VK_RETURN => self.accept(out),
                        _ => {}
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
        let query_focus = self.query.as_ref().is_some_and(|e| e.has_focus());
        let sort_focus = self.sort.as_ref().is_some_and(|e| e.has_focus());
        let button_focus = match self.focus {
            Focus::Button(i) if self.cues && self.d.win.has_focus() => Some(i),
            _ => None,
        };
        let AutoplaylistDialog {
            d,
            error,
            buttons,
            query_r,
            sort_r,
            error_r,
            ..
        } = self;
        let p = Paint {
            query_r: *query_r,
            sort_r: *sort_r,
            error_r: *error_r,
            error: error.as_deref(),
            buttons,
            query_focus,
            sort_focus,
            button_focus,
            texts: None,
            size: (d.w, d.h),
            scale: d.scale,
        };
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// (query box, error line, sort box); lays out the buttons.
fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    buttons: &mut Buttons,
) -> (Rect, Rect, Rect) {
    let pad = px(PAD, s);
    let x = pad + label_w(gfx, s);
    let ew = (w - x - pad).max(0);
    let query = Rect::new(x, pad, ew, px(EDIT_H, s));
    let error = Rect::new(x, query.bottom() + px(3, s), ew, px(16, s));
    let sort = Rect::new(x, error.bottom() + px(3, s), ew, px(EDIT_H, s));
    let bh = px(BUTTON_H, s);
    buttons.labels = button_labels().to_vec();
    buttons.layout(
        gfx,
        Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh),
        s,
    );
    (query, error, sort)
}

/// Everything the dialog draws (shared by the window and snapshot mode).
struct Paint<'a> {
    query_r: Rect,
    sort_r: Rect,
    error_r: Rect,
    error: Option<&'a str>,
    buttons: &'a Buttons,
    query_focus: bool,
    sort_focus: bool,
    button_focus: Option<usize>,
    /// Snapshot mode has no native EDITs: (query, sort) drawn in their place.
    texts: Option<(&'a str, &'a str)>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let pad = px(PAD, s);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let label = |r: Rect, text: &str| {
        cx.text(text, Rect::new(pad, r.y, r.x - pad, r.h), t.text);
    };
    let [query, sort] = labels();
    label(p.query_r, query);
    label(p.sort_r, sort);
    controls::draw_edit_frame(&cx, p.query_r, p.query_focus);
    controls::draw_edit_frame(&cx, p.sort_r, p.sort_focus);
    if let Some((q, sort)) = p.texts {
        for (text, r) in [(q, p.query_r), (sort, p.sort_r)] {
            let er = controls::edit_child_rect(r, s);
            cx.text(text, er.inset(0, 0, 0, px(3, s)), t.text);
        }
    }
    if let Some(e) = p.error {
        cx.text(e, p.error_r, t.text_secondary);
    }
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode (`--dialog new-autoplaylist`, §20.2): the dialog with an
/// example query and sort field (validated like the real dialog).
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    query_text: &str,
    sort: &str,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(480, scale), px(130, scale));
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let (query_r, error_r, sort_r) = compute_layout(gfx, (w, h), scale, &mut buttons);
    let error = if query_text.trim().is_empty() {
        None
    } else if let Err(e) = query::compile(query_text, 0) {
        Some(e.to_string())
    } else {
        parse_sort(sort).err()
    };
    buttons.disabled = vec![query_text.trim().is_empty() || error.is_some(), false];
    let p = Paint {
        query_r,
        sort_r,
        error_r,
        error: error.as_deref(),
        buttons: &buttons,
        query_focus: true,
        sort_focus: false,
        button_focus: None,
        texts: Some((query_text, sort)),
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
    fn long_queries_are_shortened_for_the_name() {
        assert_eq!(name_for("  genre IS jazz "), "genre IS jazz");
        let long = "artist HAS a AND album HAS b AND title HAS c AND genre IS d";
        let n = name_for(long);
        assert_eq!(n.chars().count(), NAME_MAX);
        assert!(n.ends_with('\u{2026}'));
    }
}
