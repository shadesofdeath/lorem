//! Preferences window (§7.7: 720×520, min 640×480): page list on the left
//! (180 px, rows 20), the page on the right (padding 12, row spacing 6, Semibold
//! group titles), OK · Cancel · Apply at the bottom right. The Library page
//! (§17.2) manages the library folders, Integrations (§16) the scrobbling
//! services and Discord; the other pages arrive in Phase 15. Click a page or
//! press Ctrl+Tab to switch.

use super::prefs_integrations::{self as integ, IntegrationsPage, Item};
use super::{Action, Buttons, DialogWin, Env, PrefsValues};
use crate::geom::{px, Rect};
use crate::library::db::Folder;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, CheckLook, BUTTON_H, CHECK_ROW};
use crate::util::text::format_thousands;

const PAD: i32 = 12;
const LIST_W: i32 = 180;
const ROW: i32 = 20;
const GAP: i32 = 6;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;
const VK_DELETE: u32 = 0x2E;

const PAGES: [&str; 2] = ["Library", "Integrations"];
const LIBRARY: usize = 0;
const INTEGRATIONS: usize = 1;
/// Bottom row: OK · Cancel · Apply.
const BOTTOM: [&str; 3] = ["OK", "Cancel", "Apply"];
/// Library page: Add… · Remove · Rescan.
const FOLDER_BUTTONS: [&str; 3] = ["Add\u{2026}", "Remove", "Rescan"];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Folders,
    FolderButton(usize),
    Watch,
    Bottom(usize),
    /// A control of the Integrations page.
    Integ(Item),
}

pub struct PrefsWindow {
    pub d: DialogWin,
    folders: Vec<Folder>,
    selected: Option<usize>,
    /// "Watch for changes" as shown (applied with Apply / OK).
    watch: bool,
    /// The value in the database.
    watch_saved: bool,
    counts: Option<(u64, u64)>,
    bottom: Buttons,
    folder_buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    watch_hover: bool,
    l: Layout,
    /// The page shown (index into `PAGES`).
    page: usize,
    integ: IntegrationsPage,
}

#[derive(Default)]
struct Layout {
    pages: Rect,
    /// Right of the page list, above the bottom buttons.
    content: Rect,
    title: Rect,
    list: Rect,
    watch: Rect,
    stats: Rect,
}

impl PrefsWindow {
    pub fn open(owner: WindowId, env: &Env) -> Option<PrefsWindow> {
        let d = DialogWin::create(owner, "Preferences", (720, 520), (640, 480), true, env.t)?;
        let integ = IntegrationsPage::new(d.win, env, d.scale);
        let mut w = PrefsWindow {
            d,
            folders: Vec::new(),
            selected: None,
            watch: true,
            watch_saved: true,
            counts: None,
            bottom: Buttons::new(&BOTTOM, Some(0)),
            folder_buttons: Buttons::new(&FOLDER_BUTTONS, None),
            focus: Focus::Folders,
            cues: false,
            watch_hover: false,
            l: Layout::default(),
            page: LIBRARY,
            integ,
        };
        w.layout(env);
        w.update_enabled();
        w.d.win.show(window::Show::Normal);
        w.d.win.focus();
        Some(w)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
    }

    pub fn retheme(&mut self, env: &Env) {
        self.integ.retheme(self.d.win, env, self.d.scale);
        self.d.retheme(env.t);
    }

    /// The values of the settings pages (as saved): shown until edited.
    pub fn set_values(&mut self, _values: PrefsValues) {}

    /// Integrations page: the saved settings and the services' status.
    pub fn set_integrations(&mut self, values: integ::Values, status: integ::Status) {
        self.integ.set(values, status);
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// Integrations page: a new status (connection, token check).
    pub fn set_integration_status(&mut self, status: integ::Status) {
        self.integ.set_status(status);
        self.update_enabled();
        self.d.win.invalidate();
    }

    /// Shows page `page` (Preferences › Integrations from elsewhere, Ctrl+Tab).
    pub fn set_page(&mut self, page: usize) {
        if page >= PAGES.len() || page == self.page {
            return;
        }
        self.page = page;
        self.integ.show(page == INTEGRATIONS);
        self.set_focus(match page {
            INTEGRATIONS => Focus::Integ(Item::LastFm),
            _ => Focus::Folders,
        });
    }

    /// Moves the keyboard focus: to a text box, or back to the window.
    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        let edit = matches!(f, Focus::Integ(i) if self.integ.focus_item(i));
        if !edit {
            self.d.win.focus();
        }
        self.d.win.invalidate();
    }

    /// Ctrl+Tab / Ctrl+Shift+Tab.
    fn cycle_page(&mut self, back: bool) {
        let n = PAGES.len();
        self.set_page(if back {
            (self.page + n - 1) % n
        } else {
            (self.page + 1) % n
        });
    }

    fn page_at(&self, x: i32, y: i32) -> Option<usize> {
        let inner = self.l.pages.inset(1, 1, 1, 1);
        if !inner.contains(x, y) {
            return None;
        }
        let i = ((y - inner.y) / px(ROW, self.d.scale).max(1)) as usize;
        (i < PAGES.len()).then_some(i)
    }

    /// Hands the page's requests to the application.
    fn integ_actions(&mut self, acts: Vec<integ::IntegrationAction>, out: &mut Vec<Action>) {
        out.extend(acts.into_iter().map(Action::Integrations));
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn integ_press(&mut self, item: Item, out: &mut Vec<Action>) {
        let mut acts = Vec::new();
        self.integ.press(item, &mut acts);
        self.integ_actions(acts, out);
    }

    /// Folder list from the library (watch flag: on unless every folder is off).
    pub fn set_folders(&mut self, folders: Vec<Folder>) {
        let watch = folders.is_empty() || folders.iter().any(|f| f.watch);
        if self.watch == self.watch_saved {
            self.watch = watch;
        }
        self.watch_saved = watch;
        self.selected = self.selected.filter(|&i| i < folders.len());
        self.folders = folders;
        self.update_enabled();
        self.d.win.invalidate();
    }

    pub fn set_counts(&mut self, tracks: u64, albums: u64) {
        self.counts = Some((tracks, albums));
        self.d.win.invalidate();
    }

    fn update_enabled(&mut self) {
        self.folder_buttons.disabled =
            vec![false, self.selected.is_none(), self.folders.is_empty()];
        let dirty = self.watch != self.watch_saved || self.integ.is_dirty();
        self.bottom.disabled = vec![false, false, !dirty];
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            &mut self.bottom,
            &mut self.folder_buttons,
        );
        self.integ.layout(env.gfx, self.l.content, self.d.scale);
    }

    fn folder_at(&self, x: i32, y: i32) -> Option<usize> {
        let inner = self.l.list.inset(1, 1, 1, 1);
        if !inner.contains(x, y) {
            return None;
        }
        let i = ((y - inner.y) / px(ROW, self.d.scale).max(1)) as usize;
        (i < self.folders.len()).then_some(i)
    }

    fn apply(&mut self, out: &mut Vec<Action>) {
        if self.watch != self.watch_saved {
            out.push(Action::SetWatch(self.watch));
            self.watch_saved = self.watch;
        }
        if let Some(a) = self.integ.take_save() {
            out.push(Action::Integrations(a));
        }
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn bottom_press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => {
                self.apply(out);
                out.push(Action::Close);
            }
            1 => out.push(Action::Close),
            _ => self.apply(out),
        }
    }

    fn folder_press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => out.push(Action::PickFolder),
            1 => {
                if let Some(f) = self.selected.and_then(|k| self.folders.get(k)) {
                    out.push(Action::RemoveFolder(f.path.clone()));
                }
            }
            _ => out.push(Action::Rescan),
        }
    }

    fn toggle_watch(&mut self) {
        self.watch = !self.watch;
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        let mut order = Vec::new();
        if self.page == INTEGRATIONS {
            order.extend(self.integ.focus_order().into_iter().map(Focus::Integ));
        } else {
            order.push(Focus::Folders);
            for i in 0..FOLDER_BUTTONS.len() {
                if !self
                    .folder_buttons
                    .disabled
                    .get(i)
                    .copied()
                    .unwrap_or(false)
                {
                    order.push(Focus::FolderButton(i));
                }
            }
            order.push(Focus::Watch);
        }
        for i in 0..BOTTOM.len() {
            if !self.bottom.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Bottom(i));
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
                self.integ.retheme(self.d.win, env, self.d.scale);
                self.layout(env);
                None
            }
            Event::Command { id, code, .. } if id == integ::TOKEN_ID || id == integ::CLIENT_ID => {
                if let Some(item) = self.integ.command(id, code) {
                    self.focus = Focus::Integ(item);
                }
                self.update_enabled();
                self.d.win.invalidate();
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_RETURN => {
                    self.bottom_press(0, out);
                    Some(0)
                }
                VK_TAB => {
                    self.cues = true;
                    if mods.ctrl {
                        self.cycle_page(mods.shift);
                    } else {
                        self.next_focus(mods.shift);
                    }
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                if matches!(vk, VK_TAB | VK_UP | VK_DOWN) {
                    self.cues = true;
                }
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB if mods.ctrl => self.cycle_page(mods.shift),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN => match self.focus {
                        Focus::FolderButton(i) => self.folder_press(i, out),
                        Focus::Bottom(i) => self.bottom_press(i, out),
                        Focus::Integ(item @ (Item::Account | Item::Validate)) => {
                            self.integ_press(item, out)
                        }
                        _ => self.bottom_press(0, out),
                    },
                    VK_SPACE => match self.focus {
                        Focus::FolderButton(i) => self.folder_press(i, out),
                        Focus::Bottom(i) => self.bottom_press(i, out),
                        Focus::Watch => self.toggle_watch(),
                        Focus::Integ(item) => self.integ_press(item, out),
                        Focus::Folders => {}
                    },
                    VK_UP | VK_DOWN if self.focus == Focus::Folders && !self.folders.is_empty() => {
                        let n = self.folders.len();
                        let cur = self.selected.unwrap_or(0);
                        self.selected = Some(if vk == VK_UP {
                            cur.saturating_sub(1)
                        } else {
                            (cur + 1).min(n - 1)
                        });
                        self.update_enabled();
                        self.d.win.invalidate();
                    }
                    VK_DELETE if self.focus == Focus::Folders => self.folder_press(1, out),
                    _ => {}
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let mut dirty = self.bottom.hover_at(x, y);
                if self.page == INTEGRATIONS {
                    dirty |= self.integ.hover_at(x, y);
                } else {
                    dirty |= self.folder_buttons.hover_at(x, y);
                    let wh = self.l.watch.contains(x, y);
                    if wh != self.watch_hover {
                        self.watch_hover = wh;
                        dirty = true;
                    }
                }
                if dirty {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.bottom.hover = None;
                self.folder_buttons.hover = None;
                self.watch_hover = false;
                self.integ.leave();
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                let mut keep_focus = false;
                if let Some(i) = self.bottom.at(x, y) {
                    self.bottom.pressed = Some(i);
                    self.bottom.hover = Some(i);
                    self.focus = Focus::Bottom(i);
                    self.d.win.set_capture();
                } else if let Some(p) = self.page_at(x, y) {
                    self.set_page(p);
                    keep_focus = true;
                } else if self.page == INTEGRATIONS {
                    let mut acts = Vec::new();
                    if let Some((item, capture)) = self.integ.mouse_down(x, y, &mut acts) {
                        self.focus = Focus::Integ(item);
                        keep_focus = matches!(item, Item::Token | Item::ClientId);
                        if capture {
                            self.d.win.set_capture();
                        }
                    }
                    self.integ_actions(acts, out);
                } else if let Some(i) = self.folder_buttons.at(x, y) {
                    self.folder_buttons.pressed = Some(i);
                    self.folder_buttons.hover = Some(i);
                    self.focus = Focus::FolderButton(i);
                    self.d.win.set_capture();
                } else if self.l.watch.contains(x, y) {
                    self.focus = Focus::Watch;
                    self.toggle_watch();
                } else if self.l.list.contains(x, y) {
                    self.focus = Focus::Folders;
                    self.selected = self.folder_at(x, y);
                    self.update_enabled();
                }
                if !keep_focus {
                    self.d.win.focus();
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
                if let Some(i) = self.bottom.release(x, y) {
                    self.bottom_press(i, out);
                }
                if self.page == INTEGRATIONS {
                    let mut acts = Vec::new();
                    self.integ.mouse_up(x, y, &mut acts);
                    self.integ_actions(acts, out);
                } else if let Some(i) = self.folder_buttons.release(x, y) {
                    self.folder_press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.bottom.pressed = None;
                self.folder_buttons.pressed = None;
                self.integ.cancel_press();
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
        let has_focus = self.d.win.has_focus();
        let edit_focus = matches!(self.focus, Focus::Integ(Item::Token | Item::ClientId))
            && self.page == INTEGRATIONS
            && !has_focus;
        let PrefsWindow {
            d,
            folders,
            selected,
            watch,
            counts,
            bottom,
            folder_buttons,
            focus,
            cues,
            watch_hover,
            l,
            page,
            integ,
            ..
        } = self;
        let p = Paint {
            folders,
            selected: *selected,
            watch: *watch,
            counts: *counts,
            bottom,
            folder_buttons,
            focus: *focus,
            has_focus,
            cues: *cues && has_focus,
            watch_hover: *watch_hover,
            l,
            page: *page,
            integ,
            active: has_focus || edit_focus,
            texts: false,
            size: (d.w, d.h),
            scale: d.scale,
        };
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    bottom: &mut Buttons,
    folder_buttons: &mut Buttons,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let row_y = h - pad - bh;
    bottom.layout(gfx, Rect::new(pad, row_y, (w - 2 * pad).max(0), bh), s);
    let pages = Rect::new(pad, pad, px(LIST_W, s), (row_y - 2 * pad).max(0));
    let x = pages.right() + pad;
    let cw = (w - x - pad).max(0);
    let content = Rect::new(x, pad, cw, pages.h);
    let gap = px(GAP, s);
    let title = Rect::new(x, pad, cw, px(ROW, s));
    let list = Rect::new(x, title.bottom() + gap, cw, px(ROW, s) * 10 + 2);
    let by = list.bottom() + gap;
    // Add… · Remove · Rescan, left-aligned under the list.
    let mut bx = x;
    folder_buttons.rects = FOLDER_BUTTONS
        .iter()
        .map(|label| {
            let bw = controls::button_width(gfx, label, s);
            let r = Rect::new(bx, by, bw, bh);
            bx += bw + gap;
            r
        })
        .collect();
    let watch = Rect::new(x, by + bh + gap, cw, px(CHECK_ROW, s));
    let stats = Rect::new(x, watch.bottom() + gap, cw, px(ROW, s));
    Layout {
        pages,
        content,
        title,
        list,
        watch,
        stats,
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    folders: &'a [Folder],
    selected: Option<usize>,
    watch: bool,
    counts: Option<(u64, u64)>,
    bottom: &'a Buttons,
    folder_buttons: &'a Buttons,
    focus: Focus,
    has_focus: bool,
    cues: bool,
    watch_hover: bool,
    l: &'a Layout,
    page: usize,
    integ: &'a IntegrationsPage,
    /// The window or one of its text boxes has the keyboard focus.
    active: bool,
    /// Snapshot mode: draw the text boxes' text.
    texts: bool,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    // Page list.
    c.fill(l.pages, t.surface);
    c.frame(l.pages, t.line, 1);
    let row = px(ROW, s);
    for (i, name) in PAGES.iter().enumerate() {
        let r = Rect::new(
            l.pages.x + 1,
            l.pages.y + 1 + i as i32 * row,
            l.pages.w - 2,
            row,
        );
        let selected = i == p.page;
        if selected {
            c.fill(
                r,
                if p.active {
                    t.selection
                } else {
                    t.selection_inactive
                },
            );
        }
        let color = if selected && p.active {
            t.selection_text
        } else {
            t.text
        };
        cx.text(name, r.inset(0, px(6, s), 0, px(6, s)), color);
    }
    let bf = match p.focus {
        Focus::Bottom(i) if p.cues => Some(i),
        _ => None,
    };
    if p.page == INTEGRATIONS {
        let focus = match p.focus {
            Focus::Integ(item) if p.cues || matches!(item, Item::Token | Item::ClientId) => {
                Some(item)
            }
            _ => None,
        };
        p.integ.paint(&cx, focus, p.texts);
        p.bottom.draw(&cx, bf);
        return;
    }
    // Library page.
    cx.c.text("Folders", l.title, &cx.style_w(t.text, W_SEMIBOLD));
    c.fill(l.list, t.surface);
    c.frame(l.list, t.line, 1);
    let inner = l.list.inset(1, 1, 1, 1);
    let list_active = p.has_focus && p.focus == Focus::Folders;
    c.push_clip(inner);
    for (i, f) in p.folders.iter().enumerate() {
        let r = Rect::new(inner.x, inner.y + i as i32 * row, inner.w, row);
        let sel = p.selected == Some(i);
        if sel {
            c.fill(
                r,
                if list_active {
                    t.selection
                } else {
                    t.selection_inactive
                },
            );
        }
        let color = if sel && list_active {
            t.selection_text
        } else {
            t.text
        };
        cx.text(&f.path, r.inset(0, px(6, s), 0, px(6, s)), color);
    }
    c.pop_clip();
    if p.cues && p.focus == Focus::Folders {
        c.dotted_frame(inner, t.text);
    }
    let fb = match p.focus {
        Focus::FolderButton(i) if p.cues => Some(i),
        _ => None,
    };
    p.folder_buttons.draw(&cx, fb);
    controls::draw_checkbox(
        &cx,
        l.watch,
        "Watch for changes",
        CheckLook {
            checked: p.watch,
            hover: p.watch_hover,
            focused: p.cues && p.focus == Focus::Watch,
            disabled: false,
        },
    );
    if let Some((tracks, albums)) = p.counts {
        let stats = format!(
            "{} tracks \u{00B7} {} albums",
            format_thousands(tracks),
            format_thousands(albums)
        );
        cx.text(&stats, l.stats, t.text_secondary);
    }
    p.bottom.draw(&cx, bf);
}

/// Snapshot mode (`--dialog preferences:Library`, `preferences:Integrations`,
/// `preferences:Integrations:nokey`, §20.2): the window at its default size,
/// focused, with `folders` (the first one selected) or the demo integrations.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    page: &str,
    folders: &[Folder],
    counts: Option<(u64, u64)>,
) -> Result<BitmapTarget, String> {
    let (page, variant) = page.split_once(':').unwrap_or((page, ""));
    let index = match PAGES
        .iter()
        .position(|p| p.eq_ignore_ascii_case(page.trim()))
    {
        Some(i) => i,
        None if page.trim().is_empty() => LIBRARY,
        None => {
            return Err(format!(
                "preferences page {page:?} is not available (pages: {})",
                PAGES.join(", ")
            ))
        }
    };
    let (w, h) = (px(720, scale), px(520, scale));
    let mut bottom = Buttons::new(&BOTTOM, Some(0));
    let mut folder_buttons = Buttons::new(&FOLDER_BUTTONS, None);
    let l = compute_layout(gfx, (w, h), scale, &mut bottom, &mut folder_buttons);
    let selected = (!folders.is_empty()).then_some(0);
    folder_buttons.disabled = vec![false, selected.is_none(), folders.is_empty()];
    bottom.disabled = vec![false, false, true];
    let mut integ = IntegrationsPage::detached();
    if index == INTEGRATIONS {
        let (values, status) = demo_integrations(variant.trim().eq_ignore_ascii_case("nokey"));
        integ.set(values, status);
        integ.layout(gfx, l.content, scale);
    }
    let p = Paint {
        folders,
        selected,
        watch: folders.is_empty() || folders.iter().any(|f| f.watch),
        counts,
        bottom: &bottom,
        folder_buttons: &folder_buttons,
        focus: if index == INTEGRATIONS {
            Focus::Integ(Item::LastFm)
        } else {
            Focus::Folders
        },
        has_focus: true,
        cues: false,
        watch_hover: false,
        l: &l,
        page: index,
        integ: &integ,
        active: true,
        texts: true,
        size: (w, h),
        scale,
    };
    let target = gfx
        .bitmap_target(w as u32, h as u32)
        .map_err(|e| e.to_string())?;
    target
        .draw(gfx, |c| paint(c, t, &p))
        .map_err(|e| e.to_string())?;
    Ok(target)
}

/// Snapshot values of the Integrations page: connected to Last.fm with a valid
/// ListenBrainz token (placeholders, no real account), or without a Last.fm
/// API key (`no_key`: the disabled group) and nothing set up.
fn demo_integrations(no_key: bool) -> (integ::Values, integ::Status) {
    if no_key {
        return (integ::Values::default(), integ::Status::default());
    }
    let values = integ::Values {
        lastfm_enabled: true,
        lb_enabled: true,
        lb_token: "00000000-0000-0000-0000-000000000000".into(),
        discord_enabled: false,
        discord_client_id: String::new(),
    };
    let status = integ::Status {
        has_key: true,
        lastfm: integ::LastFmStatus::Connected("example-user".into()),
        lb: integ::LbStatus::Valid("example-user".into()),
        lb_token: values.lb_token.clone(),
    };
    (values, status)
}
