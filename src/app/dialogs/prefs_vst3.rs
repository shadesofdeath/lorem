//! Preferences › DSP › VST3 (Faz 38): where Lorem looks for VST3 effect plugins
//! and what it found. One list holds the plugin folders (the common
//! `%COMMONPROGRAMFILES%\VST3` one first, when it is scanned), the blacklist
//! (plugins that crashed Lorem while loading or processing; Re-enable takes one
//! off it) and the effects the last scan found, with their vendors. Under it:
//! "Also scan the common VST3 folder", Add folder… · Remove · Scan now ·
//! Re-enable and a status line.
//!
//! Every control acts at once ([`PrefsCmd`]`::Vst3*`, not kept with OK / Apply):
//! the application changes `[dsp] vst3_folders` / `vst3_system_folder`, asks the
//! plugin host and sends the new state back with [`Vst3Page::set_data`].

use super::{Buttons, PrefsCmd};
use crate::geom::{px, Rect};
use crate::i18n::{self, format, text_in, Lang};
use crate::sys::d2d::Gfx;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::widgets::controls::{self, CheckLook, BUTTON_H, CHECK_ROW};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::ui::widgets::listview::draw_scrollbar;

const GAP: i32 = 6;
const PAD: i32 = 6;
const INDENT: i32 = 16;
const INTRO_LINES: usize = 2;
/// The name column's share of a found plugin's row.
const NAME_SHARE: f32 = 0.5;

const ADD: usize = 0;
const REMOVE: usize = 1;
const SCAN: usize = 2;
const UNBLOCK: usize = 3;

/// A control of the page that takes the keyboard focus.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Vst3Item {
    List,
    System,
    Button(usize),
}

/// A blacklist entry as the page shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Blocked {
    /// `vst3:<class id>` or `module:<path>` (for Re-enable).
    pub key: String,
    pub name: String,
    pub path: String,
    /// `load` or `process`.
    pub stage: String,
    /// Unix seconds.
    pub when: u64,
}

/// What the page shows (from the settings and the plugin host).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vst3Data {
    pub folders: Vec<String>,
    pub system: bool,
    /// The common folder's path (`%COMMONPROGRAMFILES%\VST3`).
    pub system_path: String,
    pub blocked: Vec<Blocked>,
    /// The effects found: name and vendor.
    pub found: Vec<(String, String)>,
    /// Modules that could not be read.
    pub problems: usize,
    pub scanning: bool,
    /// The last scan of this session: modules loaded, from the cache, failed,
    /// blacklisted.
    pub last_scan: Option<(usize, usize, usize, usize)>,
}

/// A row of the list.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Title(String),
    /// A folder; `user`: its index in `folders` (the common one has none).
    Folder {
        path: String,
        user: Option<usize>,
    },
    /// A blacklist entry and its index.
    Blocked {
        name: String,
        detail: String,
        index: usize,
    },
    Found {
        name: String,
        vendor: String,
    },
    Empty(String),
}

fn tx(lang: Lang, key: &'static str) -> String {
    text_in(lang, key).to_string()
}

/// `2026-12-14` of Unix seconds (UTC).
fn date(when: u64) -> String {
    let days = (when / 86_400) as i64;
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// The list's rows in `lang`.
pub fn lines(lang: Lang, d: &Vst3Data) -> Vec<Line> {
    let mut out = Vec::new();
    let none = tx(lang, "prefs.vst3.none");
    out.push(Line::Title(tx(lang, "prefs.vst3.folders")));
    if d.system && !d.system_path.is_empty() {
        out.push(Line::Folder {
            path: format(
                text_in(lang, "prefs.vst3.common"),
                &[("path", &d.system_path)],
            ),
            user: None,
        });
    }
    for (i, f) in d.folders.iter().enumerate() {
        out.push(Line::Folder {
            path: f.clone(),
            user: Some(i),
        });
    }
    if d.folders.is_empty() && !(d.system && !d.system_path.is_empty()) {
        out.push(Line::Empty(none.clone()));
    }
    out.push(Line::Title(format(
        text_in(lang, "prefs.vst3.blocked"),
        &[("n", &d.blocked.len())],
    )));
    for (index, b) in d.blocked.iter().enumerate() {
        let stage = if b.stage == "load" {
            tx(lang, "prefs.vst3.crashed_load")
        } else {
            tx(lang, "prefs.vst3.crashed_process")
        };
        let detail = if b.when > 0 {
            format!("{stage} \u{00B7} {}", date(b.when))
        } else {
            stage
        };
        out.push(Line::Blocked {
            name: if b.name.trim().is_empty() {
                b.path.clone()
            } else {
                b.name.clone()
            },
            detail,
            index,
        });
    }
    if d.blocked.is_empty() {
        out.push(Line::Empty(none.clone()));
    }
    out.push(Line::Title(format(
        text_in(lang, "prefs.vst3.found"),
        &[("n", &d.found.len())],
    )));
    for (name, vendor) in &d.found {
        out.push(Line::Found {
            name: name.clone(),
            vendor: vendor.clone(),
        });
    }
    if d.found.is_empty() {
        out.push(Line::Empty(tx(lang, "prefs.vst3.none_found")));
    }
    out
}

/// The status line under the buttons.
pub fn status_text(lang: Lang, d: &Vst3Data) -> String {
    if d.scanning {
        return tx(lang, "prefs.vst3.scanning");
    }
    let mut parts = Vec::new();
    if let Some((loaded, cached, failed, skipped)) = d.last_scan {
        parts.push(format(
            text_in(lang, "prefs.vst3.scanned"),
            &[
                ("loaded", &loaded),
                ("cached", &cached),
                ("failed", &failed),
                ("skipped", &skipped),
            ],
        ));
    } else if d.problems > 0 {
        parts.push(format(
            text_in(lang, "prefs.vst3.problems"),
            &[("n", &d.problems)],
        ));
    }
    parts.join(" ")
}

fn button_labels_in(lang: Lang) -> [&'static str; 4] {
    [
        "prefs.vst3.add",
        "prefs.vst3.remove",
        "prefs.vst3.scan",
        "prefs.vst3.unblock",
    ]
    .map(|k| text_in(lang, k))
}

#[derive(Default)]
struct PageLayout {
    intro: Vec<(String, Rect)>,
    system: Rect,
    status: Rect,
}

/// The VST3 page of the Preferences window.
pub struct Vst3Page {
    data: Vst3Data,
    lines: Vec<Line>,
    list: LineList,
    buttons: Buttons,
    system_hover: bool,
    l: PageLayout,
}

impl Default for Vst3Page {
    fn default() -> Self {
        Vst3Page::new()
    }
}

impl Vst3Page {
    pub fn new() -> Vst3Page {
        let mut p = Vst3Page {
            data: Vst3Data::default(),
            lines: Vec::new(),
            list: LineList::new(None),
            buttons: Buttons::new(&button_labels_in(i18n::lang()), None),
            system_hover: false,
            l: PageLayout::default(),
        };
        p.rebuild();
        p
    }

    pub fn set_data(&mut self, d: Vst3Data) {
        if d != self.data {
            self.data = d;
            self.rebuild();
        }
    }

    pub fn data(&self) -> &Vst3Data {
        &self.data
    }

    /// The rows as they are now (tests).
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    fn rebuild(&mut self) {
        self.lines = lines(i18n::lang(), &self.data);
        self.list.set_len(self.lines.len());
        if self.list.selected.is_some_and(|i| i >= self.lines.len()) {
            self.list.selected = None;
        }
        self.update_enabled();
    }

    fn selected_line(&self) -> Option<&Line> {
        self.list.selected.and_then(|i| self.lines.get(i))
    }

    fn update_enabled(&mut self) {
        let sel = self.selected_line();
        let folder = matches!(sel, Some(Line::Folder { user: Some(_), .. }));
        let blocked = matches!(sel, Some(Line::Blocked { .. }));
        self.buttons.disabled = vec![false, !folder, self.data.scanning, !blocked];
    }

    pub fn relabel(&mut self) {
        self.buttons.labels = button_labels_in(i18n::lang()).to_vec();
        self.rebuild();
    }

    /// Lays the page out in `area`: the introduction, the list, the checkbox,
    /// the buttons and the status line.
    pub fn layout(&mut self, gfx: &Gfx, area: Rect, s: f32) {
        let (x, w) = (area.x, area.w);
        let gap = px(GAP, s);
        let row = px(crate::ui::widgets::linelist::ROW_H, s);
        let bh = px(BUTTON_H, s);
        let measure = |t: &str| gfx.measure(t, font(s, W_REGULAR)).ceil() as i32;
        let mut intro = super::about::wrap(crate::t!("prefs.vst3.intro"), w, measure);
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
        let status = Rect::new(x, area.bottom() - row, w, row);
        let by = status.y - px(2, s) - bh;
        let system = Rect::new(x, by - gap - px(CHECK_ROW, s), w, px(CHECK_ROW, s));
        let list = Rect::new(x, y, w, (system.y - gap - y).max(0));
        self.list.set_rect(list, s);
        let mut bx = x;
        self.buttons.rects = self
            .buttons
            .labels
            .iter()
            .map(|label| {
                let bw = controls::button_width(gfx, label, s);
                let r = Rect::new(bx, by, bw, bh);
                bx += bw + gap;
                r
            })
            .collect();
        self.l = PageLayout {
            intro,
            system,
            status,
        };
    }

    pub fn focus_order(&self) -> Vec<Vst3Item> {
        let mut v = vec![Vst3Item::List, Vst3Item::System];
        for i in 0..self.buttons.labels.len() {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                v.push(Vst3Item::Button(i));
            }
        }
        v
    }

    /// Up / Down / Page Up / Page Down / Home / End in the list.
    pub fn key(&mut self, vk: u32) -> bool {
        let used = self.list.key(vk);
        self.update_enabled();
        used
    }

    pub fn wheel(&mut self, delta: i32, lines: u32) {
        self.list.wheel(delta, lines);
    }

    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let list = self.list.mouse_move(x, y);
        let sh = self.l.system.contains(x, y);
        let changed = sh != self.system_hover;
        self.system_hover = sh;
        self.buttons.hover_at(x, y) | list | changed
    }

    pub fn leave(&mut self) {
        self.list.mouse_leave();
        self.buttons.hover = None;
        self.system_hover = false;
    }

    /// What pressing `item` (Space, Enter, a click) asks the application.
    pub fn press(&self, item: Vst3Item) -> Option<PrefsCmd> {
        match item {
            Vst3Item::List => None,
            Vst3Item::System => Some(PrefsCmd::Vst3SystemFolder(!self.data.system)),
            Vst3Item::Button(b) if self.buttons.disabled.get(b).copied().unwrap_or(false) => None,
            Vst3Item::Button(ADD) => Some(PrefsCmd::Vst3AddFolder),
            Vst3Item::Button(REMOVE) => match self.selected_line() {
                Some(Line::Folder { user: Some(i), .. }) => Some(PrefsCmd::Vst3RemoveFolder(*i)),
                _ => None,
            },
            Vst3Item::Button(SCAN) => Some(PrefsCmd::Vst3Scan),
            Vst3Item::Button(UNBLOCK) => match self.selected_line() {
                Some(Line::Blocked { index, .. }) => self
                    .data
                    .blocked
                    .get(*index)
                    .map(|b| PrefsCmd::Vst3Unblock(b.key.clone())),
                _ => None,
            },
            Vst3Item::Button(_) => None,
        }
    }

    /// A press: the control it is on, whether the mouse is captured and what a
    /// click on the checkbox asks for at once.
    pub fn mouse_down(&mut self, x: i32, y: i32) -> Option<(Vst3Item, bool, Option<PrefsCmd>)> {
        if let Some(i) = self.buttons.at(x, y) {
            if self.buttons.disabled.get(i).copied().unwrap_or(false) {
                return None;
            }
            self.buttons.pressed = Some(i);
            self.buttons.hover = Some(i);
            return Some((Vst3Item::Button(i), true, None));
        }
        if self.l.system.contains(x, y) {
            return Some((Vst3Item::System, false, self.press(Vst3Item::System)));
        }
        let r = match self.list.mouse_down(x, y) {
            Press::Thumb => Some((Vst3Item::List, true, None)),
            Press::Row(_) | Press::Track | Press::Empty => Some((Vst3Item::List, false, None)),
            Press::Outside => None,
        };
        self.update_enabled();
        r
    }

    /// A release: what a clicked button asks for.
    pub fn mouse_up(&mut self, x: i32, y: i32) -> Option<PrefsCmd> {
        self.list.mouse_up();
        let b = self.buttons.release(x, y)?;
        self.press(Vst3Item::Button(b))
    }

    pub fn cancel_press(&mut self) {
        self.list.mouse_up();
        self.buttons.pressed = None;
    }

    /// Selects row `i` (snapshot mode, tests).
    pub fn select(&mut self, i: usize) {
        self.list.select(i);
        self.update_enabled();
    }

    pub fn paint(&self, cx: &Ctx, focus: Option<Vst3Item>, cues: bool, active: bool) {
        let (c, t, s) = (cx.c, cx.t, cx.s);
        for (line, r) in &self.l.intro {
            cx.text(line, *r, t.text_secondary);
        }
        let list_focused = active && focus == Some(Vst3Item::List);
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
            let item = inner.inset(0, 0, 0, indent);
            match line {
                Line::Title(text) => c.text(text, inner, &cx.style_w(main, W_SEMIBOLD)),
                Line::Folder { path, user } => {
                    let color = if user.is_some() { main } else { second };
                    cx.text(path, item, color);
                }
                Line::Blocked { name, detail, .. } => {
                    let w = cx.measure(detail, W_REGULAR);
                    let dx = (item.right() - w).max(item.x);
                    cx.text_right(detail, Rect::new(dx, r.y, item.right() - dx, r.h), second);
                    cx.text(
                        name,
                        Rect::new(item.x, r.y, (dx - pad - item.x).max(0), r.h),
                        main,
                    );
                }
                Line::Found { name, vendor } => {
                    let nw = (item.w as f32 * NAME_SHARE) as i32;
                    cx.text(name, Rect::new(item.x, r.y, nw - pad, r.h), main);
                    cx.text(
                        vendor,
                        Rect::new(item.x + nw, r.y, (item.w - nw).max(0), r.h),
                        second,
                    );
                }
                Line::Empty(text) => cx.text(text, item, second),
            }
        }
        c.pop_clip();
        if let Some(sb) = self.list.scrollbar_rect() {
            draw_scrollbar(cx, sb, self.list.thumb(), self.list.sb_state);
        }
        if cues && list_focused {
            c.dotted_frame(rows, t.text);
        }
        controls::draw_checkbox(
            cx,
            self.l.system,
            crate::t!("prefs.vst3.system"),
            CheckLook {
                checked: self.data.system,
                hover: self.system_hover,
                focused: cues && focus == Some(Vst3Item::System),
                disabled: false,
            },
        );
        let bf = match focus {
            Some(Vst3Item::Button(i)) if cues => Some(i),
            _ => None,
        };
        self.buttons.draw(cx, bf);
        cx.text(
            &status_text(i18n::lang(), &self.data),
            self.l.status,
            t.text_secondary,
        );
    }
}

/// Fake data for the snapshot (`--dialog preferences:vst3`): a user folder, a
/// blacklisted plugin and the found effects (no real products).
pub fn demo_data() -> Vst3Data {
    Vst3Data {
        folders: vec![r"D:\Audio\Plug-ins\VST3".into()],
        system: true,
        system_path: r"C:\Program Files\Common Files\VST3".into(),
        blocked: vec![Blocked {
            key: "vst3:4C6F72656D44656D6F00000000000003".into(),
            name: "Glitchy Delay".into(),
            path: r"C:\Program Files\Common Files\VST3\Glitchy Delay.vst3\Contents\x86_64-win\Glitchy Delay.vst3".into(),
            stage: "process".into(),
            when: 1_797_206_400,
        }],
        found: vec![
            ("Plate Reverb".into(), "Example Audio".into()),
            ("Soft Limiter".into(), "Northwind Lab".into()),
            ("Stereo Imager".into(), "Sample Works".into()),
            ("Tape Saturator".into(), "Example Audio".into()),
        ],
        problems: 0,
        scanning: false,
        last_scan: Some((2, 5, 0, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_the_data() {
        let d = demo_data();
        let rows = lines(Lang::En, &d);
        assert_eq!(rows[0], Line::Title("Plug-in folders".into()));
        assert!(
            matches!(&rows[1], Line::Folder { user: None, path } if path.contains("Common Files"))
        );
        assert!(matches!(&rows[2], Line::Folder { user: Some(0), .. }));
        assert_eq!(rows[3], Line::Title("Blocked plug-ins (1)".into()));
        assert_eq!(
            rows[4],
            Line::Blocked {
                name: "Glitchy Delay".into(),
                detail: "Crashed while processing \u{00B7} 2026-12-14".into(),
                index: 0
            }
        );
        assert_eq!(rows[5], Line::Title("Found effects (4)".into()));
        assert_eq!(rows.len(), 10);
        // Nothing at all.
        let rows = lines(Lang::Tr, &Vst3Data::default());
        assert_eq!(rows.len(), 6);
        assert!(rows.iter().all(|r| !matches!(r, Line::Folder { .. })));
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(951_782_400), "2000-02-29");
    }

    #[test]
    fn buttons_act_on_the_selected_row() {
        let mut p = Vst3Page::new();
        p.set_data(demo_data());
        assert_eq!(p.press(Vst3Item::Button(REMOVE)), None);
        assert_eq!(
            p.press(Vst3Item::Button(ADD)),
            Some(PrefsCmd::Vst3AddFolder)
        );
        assert_eq!(p.press(Vst3Item::Button(SCAN)), Some(PrefsCmd::Vst3Scan));
        assert_eq!(
            p.press(Vst3Item::System),
            Some(PrefsCmd::Vst3SystemFolder(false))
        );
        // The common folder cannot be removed; the user's can.
        p.select(1);
        assert_eq!(p.press(Vst3Item::Button(REMOVE)), None);
        p.select(2);
        assert_eq!(
            p.press(Vst3Item::Button(REMOVE)),
            Some(PrefsCmd::Vst3RemoveFolder(0))
        );
        p.select(4);
        assert_eq!(
            p.press(Vst3Item::Button(UNBLOCK)),
            Some(PrefsCmd::Vst3Unblock(
                "vst3:4C6F72656D44656D6F00000000000003".into()
            ))
        );
        assert!(p.focus_order().contains(&Vst3Item::Button(UNBLOCK)));
        // No scan while one runs.
        let mut d = demo_data();
        d.scanning = true;
        p.set_data(d.clone());
        assert_eq!(p.press(Vst3Item::Button(SCAN)), None);
        assert_eq!(status_text(Lang::En, &d), "Scanning for plug-ins…");
    }

    #[test]
    fn texts_in_both_languages() {
        for lang in [Lang::En, Lang::Tr] {
            let s = status_text(lang, &demo_data());
            assert!(
                s.contains('2') && s.contains('5') && !s.contains('{'),
                "{s}"
            );
            for l in button_labels_in(lang) {
                assert!(!l.is_empty());
            }
            for row in lines(lang, &demo_data()) {
                let text = match row {
                    Line::Title(t) | Line::Empty(t) => t,
                    Line::Folder { path, .. } => path,
                    Line::Blocked { detail, .. } => detail,
                    Line::Found { name, .. } => name,
                };
                assert!(!text.is_empty() && !text.contains('{'), "{text}");
            }
        }
    }

    /// The buttons fit the smallest window in both languages (real UI font).
    #[test]
    fn the_buttons_fit() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for lang in [Lang::En, Lang::Tr] {
            for s in [1.0f32, 1.5, 2.0] {
                let area = super::super::prefs::content_rect((px(640, s), px(480, s)), s);
                let widths: i32 = button_labels_in(lang)
                    .iter()
                    .map(|b| controls::button_width(&gfx, b, s) + px(GAP, s))
                    .sum();
                assert!(widths <= area.w, "{lang:?} at {s}: {widths} > {}", area.w);
                let check = gfx
                    .measure(text_in(lang, "prefs.vst3.system"), font(s, W_REGULAR))
                    .ceil() as i32;
                assert!(check + px(30, s) <= area.w, "{lang:?} at {s}");
            }
        }
    }
}
