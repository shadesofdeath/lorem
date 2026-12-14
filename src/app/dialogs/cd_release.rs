//! Choose a release (Faz 39): the MusicBrainz releases with an audio CD's
//! disc ID, best first — title, artist, date, country, label and which disc
//! of the release it is. Use release names the disc's tracks after the chosen
//! one (the playing disc's playlist items, or the Rip window's tracks).

use super::rip::paint_table_frame;
use super::{Action, Buttons, DialogWin, Env};
use crate::app::ripper::Purpose;
use crate::geom::{px, Rect};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::tags::musicbrainz::DiscRelease;
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::BUTTON_H;
use crate::ui::widgets::linelist::{LineList, Press};
use crate::ui::widgets::listview::draw_scrollbar;
use crate::{t, tn};

const PAD: i32 = 12;
/// Client size at 96 DPI, and the smallest.
pub const SIZE: (i32, i32) = (680, 300);
const MIN: (i32, i32) = (480, 240);
const HEAD_H: i32 = 22;
const CELL_PAD: i32 = 6;
/// Column widths as fractions of the rows' width.
const COLS: [f32; 6] = [0.26, 0.20, 0.13, 0.11, 0.22, 0.08];
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const WHEEL_LINES: u32 = 3;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Button(usize),
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    table: Rect,
}

/// A release's cells.
pub fn cells(r: &DiscRelease) -> [String; 6] {
    let rel = &r.release;
    let mut title = rel.title.clone();
    if let Some(m) = rel.media.get(r.medium) {
        if let Some(mt) = m.title.as_deref().filter(|t| !t.is_empty()) {
            title = format!("{title} ({mt})");
        }
    }
    let label = rel
        .labels
        .iter()
        .find_map(|l| {
            let name = l.name.as_deref().unwrap_or_default();
            match l.catalog_number.as_deref() {
                Some(c) if !name.is_empty() => Some(format!("{name} \u{00B7} {c}")),
                Some(c) => Some(c.to_string()),
                None if !name.is_empty() => Some(name.to_string()),
                None => None,
            }
        })
        .unwrap_or_default();
    let disc = match rel.media.get(r.medium) {
        Some(m) => format!("{}/{}", m.position, rel.media.len()),
        None => String::new(),
    };
    [
        title,
        rel.artist.clone(),
        rel.date.clone().unwrap_or_default(),
        rel.country.clone().unwrap_or_default(),
        label,
        disc,
    ]
}

fn heads() -> [&'static str; 6] {
    [
        t!("dialog.cd_release.col_title"),
        t!("dialog.cd_release.col_artist"),
        t!("dialog.cd_release.col_date"),
        t!("dialog.cd_release.col_country"),
        t!("dialog.cd_release.col_label"),
        t!("dialog.cd_release.col_disc"),
    ]
}

fn labels() -> [&'static str; 2] {
    [t!("dialog.cd_release.use"), t!("common.cancel")]
}

/// The columns' (x, width) over `w` pixels from `x`.
fn columns(x: i32, w: i32) -> Vec<(i32, i32)> {
    let mut out = Vec::with_capacity(COLS.len());
    let mut acc = 0.0f32;
    let mut left = x;
    for (i, f) in COLS.iter().enumerate() {
        acc += f;
        let right = if i + 1 == COLS.len() {
            x + w
        } else {
            x + (w as f32 * acc).round() as i32
        };
        out.push((left, (right - left).max(0)));
        left = right;
    }
    out
}

fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    len: usize,
    buttons: &mut Buttons,
    list: &mut LineList,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let inner_w = (w - 2 * pad).max(0);
    let header = Rect::new(pad, pad, inner_w, px(22, s));
    let buttons_r = Rect::new(pad, h - pad - bh, inner_w, bh);
    buttons.layout(gfx, buttons_r, s);
    let top = header.bottom() + px(6, s);
    let table = Rect::new(pad, top, inner_w, (buttons_r.y - px(12, s) - top).max(0));
    let hh = px(HEAD_H, s);
    list.set_rect(
        Rect::new(
            table.x,
            table.y + hh - 1,
            table.w,
            (table.h - hh + 1).max(0),
        ),
        s,
    );
    list.set_len(len);
    Layout { header, table }
}

struct Paint<'a> {
    l: &'a Layout,
    releases: &'a [DiscRelease],
    list: &'a LineList,
    buttons: &'a Buttons,
    focus: Option<Focus>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let header = tn!("dialog.cd_release.header", p.releases.len());
    c.text(&header, p.l.header, &cx.style_w(t.text, W_SEMIBOLD));
    let rows = p.list.rows_rect();
    let cols = columns(rows.x, rows.w);
    let focused = p.focus == Some(Focus::List);
    paint_table_frame(&cx, p.l.table, &cols, &heads(), focused);
    let cp = px(CELL_PAD, s);
    c.push_clip(rows);
    for (i, r) in p.list.visible() {
        let selected = p.list.selected == Some(i);
        let bg = if selected && focused {
            Some(t.selection)
        } else if selected {
            Some(t.selection_inactive)
        } else if p.list.hover == Some(i) {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            c.fill(r, bg);
        }
        let color = if selected && focused {
            t.selection_text
        } else {
            t.text
        };
        if let Some(rel) = p.releases.get(i) {
            for ((x, w), text) in cols.iter().zip(cells(rel)) {
                cx.text(
                    &text,
                    Rect::new(x + cp, r.y, (w - 2 * cp).max(0), r.h),
                    color,
                );
            }
        }
        if selected && focused {
            c.dotted_frame(r, t.selection_text);
        }
    }
    c.pop_clip();
    if let Some(sb) = p.list.scrollbar_rect() {
        draw_scrollbar(&cx, sb, p.list.thumb(), p.list.sb_state);
    }
    let bf = match p.focus {
        Some(Focus::Button(i)) => Some(i),
        _ => None,
    };
    p.buttons.draw(&cx, bf);
}

pub struct ReleaseDialog {
    d: DialogWin,
    purpose: Purpose,
    letter: char,
    releases: Vec<DiscRelease>,
    list: LineList,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    l: Layout,
}

impl ReleaseDialog {
    /// The window for the releases of the disc in `letter` (`selected` first
    /// selected), read for `purpose`.
    pub fn open(
        owner: WindowId,
        env: &Env,
        purpose: Purpose,
        letter: char,
        releases: Vec<DiscRelease>,
        selected: usize,
    ) -> Option<ReleaseDialog> {
        let d = DialogWin::create(owner, t!("dialog.cd_release.title"), SIZE, MIN, true, env.t)?;
        let mut dlg = ReleaseDialog {
            d,
            purpose,
            letter,
            releases,
            list: LineList::new(None),
            buttons: Buttons::new(&labels(), Some(0)),
            focus: Focus::List,
            cues: false,
            l: Layout::default(),
        };
        dlg.layout(env);
        dlg.list
            .select(selected.min(dlg.releases.len().saturating_sub(1)));
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn letter(&self) -> char {
        self.letter
    }

    pub fn purpose(&self) -> Purpose {
        self.purpose
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            self.releases.len(),
            &mut self.buttons,
            &mut self.list,
        );
        self.d.win.invalidate();
    }

    fn choose(&self, out: &mut Vec<Action>) {
        if let Some(i) = self.list.selected {
            out.push(Action::CdRelease {
                purpose: self.purpose,
                letter: self.letter,
                index: i,
            });
        }
        out.push(Action::Close);
    }

    fn press(&self, i: usize, out: &mut Vec<Action>) {
        if i == 0 {
            self.choose(out);
        } else {
            out.push(Action::Close);
        }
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
                None
            }
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => {
                        self.cues = true;
                        self.focus = match (self.focus, mods.shift) {
                            (Focus::List, false) => Focus::Button(0),
                            (Focus::List, true) => Focus::Button(1),
                            (Focus::Button(0), false) => Focus::Button(1),
                            (Focus::Button(1), true) => Focus::Button(0),
                            _ => Focus::List,
                        };
                    }
                    VK_RETURN => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        Focus::List => self.choose(out),
                    },
                    VK_SPACE => {
                        if let Focus::Button(i) = self.focus {
                            self.press(i, out);
                        }
                    }
                    _ if self.focus == Focus::List => {
                        self.cues = true;
                        self.list.key(vk);
                    }
                    _ => {}
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                self.list.wheel(delta, WHEEL_LINES);
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if self.buttons.hover_at(x, y) | self.list.mouse_move(x, y) {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.list.mouse_leave();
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
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.focus = Focus::Button(i);
                    self.d.win.set_capture();
                } else {
                    match self.list.mouse_down(x, y) {
                        Press::Row(_) => {
                            self.focus = Focus::List;
                            if double {
                                self.choose(out);
                            }
                        }
                        Press::Thumb => self.d.win.set_capture(),
                        Press::Track | Press::Empty => self.focus = Focus::List,
                        Press::Outside => {}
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
                self.list.mouse_up();
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.list.mouse_up();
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
        let window_focus = self.d.win.has_focus();
        let p = Paint {
            l: &self.l,
            releases: &self.releases,
            list: &self.list,
            buttons: &self.buttons,
            focus: (window_focus && (self.cues || self.focus == Focus::List)).then_some(self.focus),
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Snapshot mode (`--dialog cd-release`): the demo disc's two releases.
pub fn demo_snapshot(gfx: &Gfx, t: &Tokens, scale: f32) -> SysResult<BitmapTarget> {
    let m = super::rip::demo_model("setup");
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let mut buttons = Buttons::new(&labels(), Some(0));
    let mut list = LineList::new(None);
    let l = compute_layout(
        gfx,
        (w, h),
        scale,
        m.releases.len(),
        &mut buttons,
        &mut list,
    );
    list.select(0);
    let p = Paint {
        l: &l,
        releases: &m.releases,
        list: &list,
        buttons: &buttons,
        focus: Some(Focus::List),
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
    fn releases_show_their_label_and_disc() {
        let m = super::super::rip::demo_model("setup");
        let first = cells(&m.releases[0]);
        assert_eq!(first[0], "Low Tide Radio");
        assert_eq!(first[1], "Northern Static");
        assert_eq!(first[2], "2019-03-08");
        assert_eq!(first[3], "GB");
        assert_eq!(first[5], "1/1");
        let second = cells(&m.releases[1]);
        assert_eq!(second[3], "XE");
    }
}
