//! Preferences › Plugins (Faz 30): what the `[plugins]` section of
//! `config.toml` holds — custom commands, event hooks and plugin processes —
//! with the problems validation finds in each entry and every plugin
//! process's state, then the settings file's path in a read-only box (the
//! path can be selected and copied) and Open data folder, the Advanced
//! page's button (the folder `config.toml` is in). The page shows; the
//! file is edited elsewhere and read again when it is saved.

use super::{style_edit, Buttons, Env};
use crate::app::plugins::{file_name, fill, places_text, problem_text, state_text, text};
use crate::geom::{px, Rect};
use crate::i18n::{self, Lang};
use crate::plugins::{validate, PluginState, PluginStatus, PluginsConfig, Problem, Section};
use crate::sys::d2d::Gfx;
use crate::sys::edit::Edit;
use crate::sys::window::WindowId;
use crate::t;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::widgets::controls::{self, BUTTON_H, EDIT_H};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::ui::widgets::listview::draw_scrollbar;

/// Control id of the settings file box.
pub const PATH_ID: u16 = 290;
const EN_SETFOCUS: u16 = 0x0100;

const GAP: i32 = 6;
/// Text inset of a row (as the line lists).
const PAD: i32 = 6;
/// Problems and notes under their entry.
const INDENT: i32 = 16;
/// Space between an entry's name and what it does.
const NAME_GAP: i32 = 12;
/// The name column's share of a row at most (long names are cut).
const NAME_SHARE: f32 = 0.45;
/// The introduction takes at most this many lines.
const INTRO_LINES: usize = 3;
/// Between the settings file's label and its box.
const LABEL_GAP: i32 = 2;

/// A control of the page that takes the keyboard focus.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PluginItem {
    List,
    Path,
    OpenFolder,
}

/// A row of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// A group: `Custom commands (2)`.
    Title(String),
    /// An entry: its name and what it does; `off` when switched off.
    Entry {
        name: String,
        detail: String,
        off: bool,
    },
    /// Under an entry: a problem (`strong` for one that stops the entry) or a
    /// process's last problem.
    Note { text: String, strong: bool },
    /// A group without entries.
    Empty(String),
}

fn name_or_unnamed(lang: Lang, name: &str) -> String {
    let n = name.trim();
    if n.is_empty() {
        text(lang, "prefs.plugins.unnamed")
    } else {
        n.to_string()
    }
}

/// `a · b · c` without the empty parts.
fn joined(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

fn notes(lang: Lang, problems: &[Problem], section: Section, index: usize, out: &mut Vec<Line>) {
    for p in problems
        .iter()
        .filter(|p| p.section == section && p.index == index)
    {
        out.push(Line::Note {
            text: problem_text(lang, p),
            strong: p.is_error(),
        });
    }
}

/// The list's rows in `lang`: each group with its entries, each entry with
/// its problems; a plugin process with its state (`status`, in configuration
/// order, from the running host) and its last problem.
pub fn lines(lang: Lang, cfg: &PluginsConfig, status: &[PluginStatus]) -> Vec<Line> {
    let problems = validate(cfg);
    let mut out = Vec::new();
    let off = text(lang, "prefs.plugins.off");
    let empty = text(lang, "prefs.plugins.none");
    let title = |key: &'static str, n: usize| Line::Title(fill(lang, key, &[("n", &n)]));

    out.push(title("prefs.plugins.commands", cfg.command.len()));
    for (i, c) in cfg.command.iter().enumerate() {
        out.push(Line::Entry {
            name: name_or_unnamed(lang, &c.name),
            detail: joined(&[
                file_name(&c.program).to_string(),
                places_text(lang, c),
                if c.enabled {
                    String::new()
                } else {
                    off.clone()
                },
            ]),
            off: !c.enabled,
        });
        notes(lang, &problems, Section::Command, i, &mut out);
    }
    if cfg.command.is_empty() {
        out.push(Line::Empty(empty.clone()));
    }

    out.push(title("prefs.plugins.hooks", cfg.hook.len()));
    for (i, h) in cfg.hook.iter().enumerate() {
        let event = h.event.trim();
        out.push(Line::Entry {
            name: if event.is_empty() {
                text(lang, "prefs.plugins.no_event")
            } else {
                event.to_string()
            },
            detail: joined(&[
                file_name(&h.program).to_string(),
                if h.enabled {
                    String::new()
                } else {
                    off.clone()
                },
            ]),
            off: !h.enabled,
        });
        notes(lang, &problems, Section::Hook, i, &mut out);
    }
    if cfg.hook.is_empty() {
        out.push(Line::Empty(empty.clone()));
    }

    out.push(title("prefs.plugins.processes", cfg.process.len()));
    for (i, p) in cfg.process.iter().enumerate() {
        // The host's status of this entry (same order; the name guards
        // against a host that has not caught up with an edit yet).
        let st = status
            .get(i)
            .filter(|s| s.name.eq_ignore_ascii_case(p.name.trim()));
        let state = match st {
            Some(s) => state_text(lang, s),
            None if !p.enabled => off.clone(),
            None => String::new(),
        };
        out.push(Line::Entry {
            name: name_or_unnamed(lang, &p.name),
            detail: joined(&[state, file_name(&p.program).to_string()]),
            off: !p.enabled,
        });
        let before = out.len();
        notes(lang, &problems, Section::Process, i, &mut out);
        let stopped_by_config = out[before..]
            .iter()
            .any(|l| matches!(l, Line::Note { strong: true, .. }));
        // An invalid entry's last problem repeats the problem above.
        if let Some(s) = st.filter(|_| !stopped_by_config) {
            if let Some(e) = s.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
                out.push(Line::Note {
                    text: fill(lang, "plugins.last_error", &[("text", &e.trim())]),
                    strong: s.state == PluginState::Failed,
                });
            }
        }
    }
    if cfg.process.is_empty() {
        out.push(Line::Empty(empty));
    }
    out
}

/// Positions of the page's parts.
#[derive(Default)]
struct PageLayout {
    /// The introduction, broken into lines.
    intro: Vec<(String, Rect)>,
    label: Rect,
    /// The settings file box's frame.
    path: Rect,
}

/// The Plugins page of the Preferences window.
pub struct PluginsPage {
    config: PluginsConfig,
    status: Vec<PluginStatus>,
    /// The settings file's path.
    path: String,
    lines: Vec<Line>,
    list: LineList,
    edit: Option<Edit>,
    /// Open data folder.
    button: Buttons,
    l: PageLayout,
}

fn open_label() -> &'static str {
    t!("prefs.advanced.open_data_folder")
}

impl PluginsPage {
    /// The page of the Preferences window `win`, with a hidden read-only box.
    pub fn new(win: WindowId, env: &Env, scale: f32) -> PluginsPage {
        let mut page = PluginsPage::detached();
        match Edit::create(win, PATH_ID, Rect::new(0, 0, 0, 0), false, 12) {
            Ok(mut e) => {
                style_edit(&mut e, win, env.t, scale, env.t.control_bg);
                e.set_readonly(true);
                e.show(false);
                page.edit = Some(e);
            }
            Err(e) => crate::log_error!("preferences box: {e}"),
        }
        page
    }

    /// Without the box (snapshot mode draws its text).
    pub fn detached() -> PluginsPage {
        let mut page = PluginsPage {
            config: PluginsConfig::default(),
            status: Vec::new(),
            path: String::new(),
            lines: Vec::new(),
            list: LineList::new(None),
            edit: None,
            button: Buttons::new(&[open_label()], None),
            l: PageLayout::default(),
        };
        page.rebuild();
        page
    }

    /// The `[plugins]` section in effect.
    pub fn set_config(&mut self, cfg: &PluginsConfig) {
        if *cfg != self.config {
            self.config = cfg.clone();
            self.rebuild();
        }
    }

    /// The plugin processes' states (`PluginHost::status`).
    pub fn set_status(&mut self, status: Vec<PluginStatus>) {
        if status != self.status {
            self.status = status;
            self.rebuild();
        }
    }

    /// The settings file's path.
    pub fn set_path(&mut self, path: &str) {
        if path != self.path {
            self.path = path.to_string();
            if let Some(e) = &self.edit {
                e.set_text(path);
            }
        }
    }

    /// The rows as they are now (tests).
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    fn rebuild(&mut self) {
        self.lines = lines(i18n::lang(), &self.config, &self.status);
        self.list.set_len(self.lines.len());
    }

    /// Shows or hides the box with the page.
    pub fn show(&self, visible: bool) {
        if let Some(e) = &self.edit {
            e.show(visible);
        }
    }

    pub fn retheme(&mut self, win: WindowId, env: &Env, scale: f32) {
        if let Some(e) = self.edit.as_mut() {
            style_edit(e, win, env.t, scale, env.t.control_bg);
        }
        self.relabel();
    }

    /// The interface language changed (§18): the button and the rows; the
    /// window lays the page out again afterwards.
    pub fn relabel(&mut self) {
        self.button.labels = vec![open_label()];
        self.rebuild();
    }

    /// Lays the page out in `area`: the introduction, the list, then the
    /// settings file's label and, under it, its box (the whole width but
    /// the button's: a path is long) and Open data folder.
    pub fn layout(&mut self, gfx: &Gfx, area: Rect, s: f32) {
        let (x, w) = (area.x, area.w);
        let gap = px(GAP, s);
        let row = px(crate::ui::widgets::linelist::ROW_H, s);
        let bh = px(BUTTON_H, s);
        let eh = px(EDIT_H, s);
        let measure = |t: &str| gfx.measure(t, font(s, W_REGULAR)).ceil() as i32;
        let mut intro = super::about::wrap(t!("prefs.plugins.intro"), w, measure);
        intro.truncate(INTRO_LINES);
        let mut y = area.y;
        let intro = intro
            .into_iter()
            .map(|line| {
                let r = Rect::new(x, y, w, row);
                y += row;
                (line, r)
            })
            .collect();
        y += gap;
        let bottom_y = area.bottom() - bh;
        let label = Rect::new(x, bottom_y - px(LABEL_GAP, s) - row, w, row);
        let list = Rect::new(x, y, w, (label.y - gap - y).max(0));
        self.list.set_rect(list, s);
        let bw = controls::button_width(gfx, open_label(), s);
        let path = Rect::new(x, bottom_y + (bh - eh) / 2, (w - bw - gap).max(0), eh);
        self.button.rects = vec![Rect::new(area.right() - bw, bottom_y, bw, bh)];
        if let Some(e) = &self.edit {
            e.set_rect(controls::edit_child_rect(path, s));
        }
        self.l = PageLayout { intro, label, path };
    }

    pub fn focus_order(&self) -> Vec<PluginItem> {
        vec![PluginItem::List, PluginItem::Path, PluginItem::OpenFolder]
    }

    /// Gives `item` the keyboard focus if it is the box; false otherwise
    /// (the window keeps it).
    pub fn focus_item(&self, item: PluginItem) -> bool {
        match (&self.edit, item) {
            (Some(e), PluginItem::Path) => {
                e.focus();
                e.select_all();
                true
            }
            _ => false,
        }
    }

    /// `EN_SETFOCUS` from the box: it has the focus now.
    pub fn command(&self, code: u16) -> Option<PluginItem> {
        (code == EN_SETFOCUS).then_some(PluginItem::Path)
    }

    /// Up / Down / Page Up / Page Down / Home / End in the list.
    pub fn key(&mut self, vk: u32) -> bool {
        self.list.key(vk)
    }

    pub fn wheel(&mut self, delta: i32, lines: u32) {
        self.list.wheel(delta, lines);
    }

    /// Hover and thumb dragging: true when the page must be repainted.
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let list = self.list.mouse_move(x, y);
        self.button.hover_at(x, y) | list
    }

    pub fn leave(&mut self) {
        self.list.mouse_leave();
        self.button.hover = None;
    }

    /// A press: the control it is on and whether the mouse is captured.
    pub fn mouse_down(&mut self, x: i32, y: i32) -> Option<(PluginItem, bool)> {
        if let Some(i) = self.button.at(x, y) {
            self.button.pressed = Some(i);
            self.button.hover = Some(i);
            return Some((PluginItem::OpenFolder, true));
        }
        if self.l.path.contains(x, y) {
            return Some((PluginItem::Path, false));
        }
        match self.list.mouse_down(x, y) {
            Press::Thumb => Some((PluginItem::List, true)),
            Press::Row(_) | Press::Track | Press::Empty => Some((PluginItem::List, false)),
            Press::Outside => None,
        }
    }

    /// A release: true when Open data folder was clicked.
    pub fn mouse_up(&mut self, x: i32, y: i32) -> bool {
        self.list.mouse_up();
        self.button.release(x, y).is_some()
    }

    pub fn cancel_press(&mut self) {
        self.list.mouse_up();
        self.button.pressed = None;
    }

    /// Draws the page. `focus`: the control with the keyboard focus;
    /// `cues`: focus rectangles shown; `active`: the window has the
    /// keyboard; `texts`: draw the box's text (snapshot mode).
    pub fn paint(
        &self,
        cx: &Ctx,
        focus: Option<PluginItem>,
        cues: bool,
        active: bool,
        texts: bool,
    ) {
        let (c, t, s) = (cx.c, cx.t, cx.s);
        for (line, r) in &self.l.intro {
            cx.text(line, *r, t.text_secondary);
        }
        let list_focused = active && focus == Some(PluginItem::List);
        let rect = self.list.rect;
        c.fill(rect, t.surface);
        c.frame(rect, if list_focused { t.accent } else { t.line }, 1);
        let rows = self.list.rows_rect();
        c.push_clip(rows);
        let pad = px(PAD, s);
        let indent = px(INDENT, s);
        for (i, r) in self.list.visible() {
            let Some(line) = self.lines.get(i) else {
                continue;
            };
            let selected = self.list.selected == Some(i);
            let bg = match (selected, list_focused, line) {
                (true, true, _) => Some(t.selection),
                (true, false, _) => Some(t.selection_inactive),
                _ if self.list.hover == Some(i) => Some(t.hover_row),
                (_, _, Line::Title(_)) => Some(t.group_bg),
                _ => None,
            };
            if let Some(bg) = bg {
                c.fill(r, bg);
            }
            let on_selection = selected && list_focused;
            let main = if on_selection {
                t.selection_text
            } else {
                t.text
            };
            let second = if on_selection {
                t.selection_text
            } else if selected {
                t.text
            } else {
                t.text_secondary
            };
            let inner = Rect::new(r.x + pad, r.y, (r.w - 2 * pad).max(0), r.h);
            match line {
                Line::Title(text) => c.text(text, inner, &cx.style_w(main, W_SEMIBOLD)),
                Line::Entry { name, detail, off } => {
                    let name_c = if *off { second } else { main };
                    let most = (inner.w as f32 * NAME_SHARE) as i32;
                    let name_w = cx.measure(name, W_REGULAR).min(most);
                    cx.text(name, Rect::new(inner.x, r.y, name_w, r.h), name_c);
                    let dx = inner.x + name_w + px(NAME_GAP, s);
                    cx.text(
                        detail,
                        Rect::new(dx, r.y, (inner.right() - dx).max(0), r.h),
                        second,
                    );
                }
                Line::Note { text, strong } => {
                    let color = if *strong { main } else { second };
                    cx.text(text, inner.inset(0, 0, 0, indent), color);
                }
                Line::Empty(text) => cx.text(text, inner.inset(0, 0, 0, indent), second),
            }
        }
        c.pop_clip();
        if let Some(sb) = self.list.scrollbar_rect() {
            draw_scrollbar(cx, sb, self.list.thumb(), self.list.sb_state);
        }
        if cues && list_focused {
            c.dotted_frame(rows, t.text);
        }
        // The settings file.
        cx.text(t!("prefs.plugins.file"), self.l.label, t.text);
        let box_focus =
            focus == Some(PluginItem::Path) || self.edit.as_ref().is_some_and(Edit::has_focus);
        controls::draw_edit_frame(cx, self.l.path, box_focus);
        if texts {
            let er = controls::edit_child_rect(self.l.path, s).inset(0, 0, 0, px(3, s));
            cx.text(&self.path, er, t.text);
        }
        let bf = (cues && focus == Some(PluginItem::OpenFolder)).then_some(0);
        self.button.draw(cx, bf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{CommandConfig, HookConfig, ProcessConfig, ShowIn};

    fn config() -> PluginsConfig {
        PluginsConfig {
            command: vec![CommandConfig {
                name: "Tag editor".into(),
                program: r"C:\Tools\tageditor.exe".into(),
                show_in: vec![ShowIn::Row, ShowIn::Playback],
                ..CommandConfig::default()
            }],
            hook: vec![HookConfig {
                event: "lunch_break".into(),
                program: "notify.exe".into(),
                ..HookConfig::default()
            }],
            process: vec![
                ProcessConfig {
                    name: "scrobbler".into(),
                    program: "scrobbler.exe".into(),
                    ..ProcessConfig::default()
                },
                ProcessConfig {
                    name: "lights".into(),
                    program: "lights.exe".into(),
                    ..ProcessConfig::default()
                },
            ],
        }
    }

    fn status() -> Vec<PluginStatus> {
        vec![
            PluginStatus {
                name: "scrobbler".into(),
                state: PluginState::Running,
                pid: Some(4312),
                restarts: 0,
                last_error: None,
            },
            PluginStatus {
                name: "lights".into(),
                state: PluginState::Failed,
                pid: None,
                restarts: 3,
                last_error: Some("exited with code 1: no bridge".into()),
            },
        ]
    }

    fn entry(name: &str, detail: &str, off: bool) -> Line {
        Line::Entry {
            name: name.into(),
            detail: detail.into(),
            off,
        }
    }

    fn note(text: &str, strong: bool) -> Line {
        Line::Note {
            text: text.into(),
            strong,
        }
    }

    #[test]
    fn rows_in_english() {
        assert_eq!(
            lines(Lang::En, &config(), &status()),
            [
                Line::Title("Custom commands (1)".into()),
                entry(
                    "Tag editor",
                    "tageditor.exe · Playlist rows, Playback menu",
                    false
                ),
                Line::Title("Event hooks (1)".into()),
                entry("lunch_break", "notify.exe", false),
                note("Error: unknown event \"lunch_break\"", true),
                Line::Title("Plugin processes (2)".into()),
                entry("scrobbler", "Running (PID 4312) · scrobbler.exe", false),
                entry("lights", "Failed · lights.exe", false),
                note("Last problem: exited with code 1: no bridge", true),
            ]
        );
    }

    #[test]
    fn rows_in_turkish() {
        let mut cfg = config();
        cfg.command[0].enabled = false;
        cfg.process.truncate(1);
        let rows = lines(Lang::Tr, &cfg, &status()[..1]);
        assert_eq!(
            rows,
            [
                Line::Title("Özel komutlar (1)".into()),
                entry(
                    "Tag editor",
                    "tageditor.exe · Çalma listesi satırları, Çalma menüsü · kapalı",
                    true
                ),
                Line::Title("Olay kancaları (1)".into()),
                entry("lunch_break", "notify.exe", false),
                note("Hata: bilinmeyen olay \"lunch_break\"", true),
                Line::Title("Eklenti süreçleri (1)".into()),
                entry("scrobbler", "Çalışıyor (PID 4312) · scrobbler.exe", false),
            ]
        );
    }

    #[test]
    fn empty_groups_and_invalid_entries() {
        let rows = lines(Lang::En, &PluginsConfig::default(), &[]);
        assert_eq!(
            rows,
            [
                Line::Title("Custom commands (0)".into()),
                Line::Empty("None".into()),
                Line::Title("Event hooks (0)".into()),
                Line::Empty("None".into()),
                Line::Title("Plugin processes (0)".into()),
                Line::Empty("None".into()),
            ]
        );
        // A process without a program: the problem, not the host's copy of
        // it; a status for another name is not shown.
        let cfg = PluginsConfig {
            process: vec![ProcessConfig {
                name: String::new(),
                program: String::new(),
                ..ProcessConfig::default()
            }],
            ..PluginsConfig::default()
        };
        let st = PluginStatus {
            name: String::new(),
            state: PluginState::Failed,
            pid: None,
            restarts: 0,
            last_error: Some("program is empty".into()),
        };
        let rows = lines(Lang::En, &cfg, &[st]);
        assert_eq!(
            rows[5..],
            [
                entry("(no name)", "Failed", false),
                note("Error: name is empty", true),
                note("Error: program is empty", true),
            ]
        );
        let other = PluginStatus {
            name: "someone else".into(),
            state: PluginState::Running,
            pid: Some(1),
            restarts: 0,
            last_error: None,
        };
        let rows = lines(Lang::En, &cfg, &[other]);
        assert_eq!(rows[5], entry("(no name)", "", false));
    }

    /// The settings file's label and a box of some width beside the button
    /// fit the smallest window in both languages (real UI font).
    #[test]
    fn the_file_row_fits() {
        use crate::i18n::text_in;
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for lang in [Lang::En, Lang::Tr] {
            for s in [1.0f32, 1.5, 2.0] {
                let area = super::super::prefs::content_rect((px(640, s), px(480, s)), s);
                let label = gfx
                    .measure(text_in(lang, "prefs.plugins.file"), font(s, W_REGULAR))
                    .ceil() as i32;
                assert!(label <= area.w, "{lang:?} at {s}");
                let button = controls::button_width(
                    &gfx,
                    text_in(lang, "prefs.advanced.open_data_folder"),
                    s,
                );
                // The default settings file path is about 300 px at 96 DPI.
                let room = area.w - button - px(GAP, s);
                assert!(room >= px(280, s), "{lang:?} at {s}: {room}");
            }
        }
    }
}
