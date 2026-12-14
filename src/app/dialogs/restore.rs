//! File › Restore… (Faz 37): the confirmation for a backup that was read and
//! checked. It says when and by which Lorem the backup was made and what a
//! full restore replaces, then offers **Full restore** (Lorem restarts; the
//! current files are kept as `.before-restore` copies), **Ratings and
//! statistics only** (merged into the open library by file path; only when
//! the backup has a library) or Cancel, the default. Esc cancels.

use super::{Action, Buttons, DialogWin, Env};
use crate::config::backup::{self, Backup, Contents, Manifest, KEPT};
use crate::geom::{px, Rect};
use crate::i18n::{self, Lang};
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::{self, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::BUTTON_H;

/// Client width (96 DPI); the height follows the texts.
pub const WIDTH: i32 = 480;
const PAD: i32 = 16;
const LINE_H: i32 = 18;
const HEAD_H: i32 = 22;
const GAP: i32 = 10;
/// Indent of the listed parts, after their bullet.
const BULLET_W: i32 = 14;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

pub const FULL: usize = 0;
pub const STATS: usize = 1;
pub const CANCEL: usize = 2;

/// How to restore.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RestoreMode {
    Full,
    StatsOnly,
}

fn button_labels_in(lang: Lang) -> [&'static str; 3] {
    [
        i18n::text_in(lang, "backup.full"),
        i18n::text_in(lang, "backup.stats_only"),
        i18n::text_in(lang, "common.cancel"),
    ]
}

fn button_labels() -> [&'static str; 3] {
    button_labels_in(i18n::lang())
}

/// The texts of the window, in the interface language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texts {
    pub heading: String,
    pub from: String,
    pub replaces: String,
    pub parts: Vec<String>,
    pub full_note: String,
    pub stats_note: String,
    /// Ratings and statistics only is possible (the backup has a library).
    pub stats: bool,
}

impl Texts {
    pub fn of(manifest: &Manifest, contents: &Contents) -> Texts {
        Texts::of_in(i18n::lang(), manifest, contents)
    }

    pub fn of_in(lang: Lang, manifest: &Manifest, contents: &Contents) -> Texts {
        let text = |key: &'static str| i18n::text_in(lang, key).to_string();
        let date = backup::shown_date(&manifest.created);
        Texts {
            heading: text("backup.heading"),
            from: i18n::format(
                i18n::text_in(lang, "backup.from"),
                &[("date", &date), ("version", &manifest.app_version)],
            ),
            replaces: text("backup.replaces"),
            parts: contents.lines_in(lang),
            full_note: i18n::format(
                i18n::text_in(lang, "backup.full_note"),
                &[("suffix", &KEPT)],
            ),
            stats_note: text("backup.stats_note"),
            stats: contents.library,
        }
    }
}

/// Where everything goes (device pixels), and the client height it needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub heading: Rect,
    pub from: Rect,
    pub replaces: Rect,
    pub parts: Vec<Rect>,
    /// Wrapped lines of the two notes.
    pub notes: Vec<(String, Rect)>,
    pub height: i32,
}

/// Lays the texts out `w` device pixels wide at `scale`, and the buttons at
/// the bottom of the height it gives.
pub fn layout(gfx: &Gfx, texts: &Texts, w: i32, scale: f32, buttons: &mut Buttons) -> Layout {
    let s = scale;
    let pad = px(PAD, s);
    let line = px(LINE_H, s);
    let inner = (w - 2 * pad).max(0);
    let mut y = pad;
    let mut l = Layout {
        heading: Rect::new(pad, y, inner, px(HEAD_H, s)),
        ..Layout::default()
    };
    y += px(HEAD_H, s);
    l.from = Rect::new(pad, y, inner, line);
    y += line + px(GAP, s);
    l.replaces = Rect::new(pad, y, inner, line);
    y += line;
    let indent = px(BULLET_W, s);
    for _ in &texts.parts {
        l.parts
            .push(Rect::new(pad + indent, y, inner - indent, line));
        y += line;
    }
    let font = draw::font(s, W_REGULAR);
    let measure = |text: &str| gfx.measure(text, font).ceil() as i32;
    for (i, note) in [&texts.full_note, &texts.stats_note]
        .into_iter()
        .enumerate()
    {
        y += px(if i == 0 { GAP } else { GAP / 2 }, s);
        for text in super::about::wrap(note, inner, measure) {
            l.notes.push((text, Rect::new(pad, y, inner, line)));
            y += line;
        }
    }
    y += px(GAP + 6, s);
    let bh = px(BUTTON_H, s);
    buttons.layout(gfx, Rect::new(pad, y, inner, bh), s);
    buttons.disabled = vec![false, !texts.stats, false];
    l.height = y + bh + px(12, s);
    l
}

pub struct RestoreDialog {
    pub d: DialogWin,
    backup: Backup,
    texts: Texts,
    l: Layout,
    buttons: Buttons,
    focus: usize,
    cues: bool,
}

impl RestoreDialog {
    pub fn open(owner: WindowId, env: &Env, backup: Backup) -> Option<RestoreDialog> {
        let texts = Texts::of(&backup.manifest, &backup.contents);
        // The height at 96 DPI; the window scales it.
        let mut buttons = Buttons::new(&button_labels(), Some(CANCEL));
        let h = layout(env.gfx, &texts, WIDTH, 1.0, &mut buttons).height;
        let d = DialogWin::create(
            owner,
            t!("backup.title"),
            (WIDTH, h),
            // Not resizable; a relabelled window may get shorter.
            (WIDTH, 120),
            false,
            env.t,
        )?;
        let mut dlg = RestoreDialog {
            d,
            backup,
            texts,
            l: Layout::default(),
            buttons,
            focus: CANCEL,
            cues: false,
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
    }

    /// The theme or the language changed (§18): texts, title and layout anew.
    pub fn retheme(&mut self, env: &Env) {
        self.texts = Texts::of(&self.backup.manifest, &self.backup.contents);
        self.buttons.labels = button_labels().to_vec();
        self.d.win.set_title(t!("backup.title"));
        self.d.retheme(env.t);
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        self.l = layout(
            env.gfx,
            &self.texts,
            self.d.w,
            self.d.scale,
            &mut self.buttons,
        );
        // Wrapped differently at this scale or in this language: fit it.
        if self.l.height != self.d.h {
            self.d.win.set_client_size(self.d.w, self.l.height);
        }
        self.d.win.invalidate();
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match pressed(i, &self.buttons.disabled) {
            Pressed::Nothing => {}
            Pressed::Cancel => out.push(Action::Close),
            Pressed::Restore(mode) => {
                out.push(Action::Restore(Box::new(self.backup.clone()), mode));
                out.push(Action::Close);
            }
        }
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        self.focus = next_button(self.focus, &self.buttons.disabled, back);
        self.d.win.invalidate();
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
                    self.l = layout(env.gfx, &self.texts, w, self.d.scale, &mut self.buttons);
                }
                Some(0)
            }
            Event::KeyDown {
                vk,
                mods,
                sys: false,
                ..
            } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN | VK_SPACE => self.press(self.focus, out),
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
        let focus = (self.cues && self.d.win.has_focus()).then_some(self.focus);
        let RestoreDialog {
            d,
            texts,
            l,
            buttons,
            ..
        } = self;
        let size = (d.w, d.h);
        let scale = d.scale;
        d.draw(env.gfx, env.software, |c| {
            paint(c, env.t, scale, size, texts, l, buttons, focus)
        });
    }
}

/// What pressing button `i` does.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Pressed {
    /// A disabled button.
    Nothing,
    Cancel,
    Restore(RestoreMode),
}

fn pressed(i: usize, disabled: &[bool]) -> Pressed {
    if disabled.get(i).copied().unwrap_or(false) {
        return Pressed::Nothing;
    }
    match i {
        FULL => Pressed::Restore(RestoreMode::Full),
        STATS => Pressed::Restore(RestoreMode::StatsOnly),
        _ => Pressed::Cancel,
    }
}

/// The button Tab (`back`: Shift+Tab) moves to from `focus`, skipping
/// disabled ones.
fn next_button(focus: usize, disabled: &[bool], back: bool) -> usize {
    let enabled: Vec<usize> = (0..3)
        .filter(|&i| !disabled.get(i).copied().unwrap_or(false))
        .collect();
    let n = enabled.len().max(1);
    let cur = enabled.iter().position(|&i| i == focus).unwrap_or(0);
    let next = if back {
        (cur + n - 1) % n
    } else {
        (cur + 1) % n
    };
    enabled.get(next).copied().unwrap_or(CANCEL)
}

#[allow(clippy::too_many_arguments)]
fn paint(
    c: &Canvas,
    t: &Tokens,
    s: f32,
    (w, h): (i32, i32),
    texts: &Texts,
    l: &Layout,
    buttons: &Buttons,
    focus: Option<usize>,
) {
    let cx = Ctx::new(c, t, s);
    c.fill(Rect::new(0, 0, w, h), t.chrome_bg);
    c.text(&texts.heading, l.heading, &cx.style_w(t.text, W_SEMIBOLD));
    cx.text(&texts.from, l.from, t.text_secondary);
    cx.text(&texts.replaces, l.replaces, t.text);
    let bullet = px(BULLET_W, s);
    for (text, r) in texts.parts.iter().zip(&l.parts) {
        cx.text(
            "\u{2022}",
            Rect::new(r.x - bullet + px(3, s), r.y, bullet, r.h),
            t.text_secondary,
        );
        cx.text(text, *r, t.text);
    }
    for (text, r) in &l.notes {
        cx.text(text, *r, t.text_secondary);
    }
    buttons.draw(&cx, focus);
}

/// The backup the snapshots show: made on 14 December 2026 with everything in it.
pub fn demo_backup() -> Backup {
    let files = [
        "data/config.toml",
        "data/state.toml",
        "data/playlists/playlists.toml",
        "data/playlists/1.m3u8",
        "data/playlists/2.m3u8",
        "data/playlists/3.m3u8",
        "data/playlists/4.m3u8",
        "data/eq/Late night.toml",
        "data/eq/Warm.toml",
        "data/positions.tsv",
        "data/library.db",
    ];
    let manifest = Manifest {
        format: backup::FORMAT,
        app: "Lorem".into(),
        app_version: crate::build_info::VERSION.into(),
        created: "2026-12-14T18:30:15".into(),
        schema_version: crate::library::db::SCHEMA_VERSION,
        files: files
            .iter()
            .map(|p| backup::ManifestFile {
                path: p.to_string(),
                size: 0,
                crc32: 0,
            })
            .collect(),
    };
    Backup {
        path: "C:\\Users\\Demo\\Documents\\Lorem-backup-2026-12-14.lorembackup".into(),
        contents: Contents::of(&manifest),
        manifest,
    }
}

/// Snapshot mode (`--dialog restore`, `restore:nolibrary`): the window for
/// [`demo_backup`] (without its library), keyboard focus on Cancel.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, library: bool) -> SysResult<BitmapTarget> {
    let mut b = demo_backup();
    b.contents.library = library;
    let texts = Texts::of(&b.manifest, &b.contents);
    let w = px(WIDTH, scale);
    let mut buttons = Buttons::new(&button_labels(), Some(CANCEL));
    let l = layout(gfx, &texts, w, scale, &mut buttons);
    let h = l.height;
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| {
        paint(c, t, scale, (w, h), &texts, &l, &buttons, None)
    })?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text fits its line and the buttons fit the row, in English and
    /// Turkish, at 100 % and 150 %; the notes wrap within the window.
    #[test]
    fn the_window_fits_its_texts() {
        let gfx = Gfx::new().unwrap();
        for lang in [Lang::En, Lang::Tr] {
            for s in [1.0f32, 1.5] {
                let b = demo_backup();
                let texts = Texts::of_in(lang, &b.manifest, &b.contents);
                assert_eq!(texts.parts.len(), 6, "{lang:?}");
                let w = px(WIDTH, s);
                let mut buttons = Buttons::new(&button_labels_in(lang), Some(CANCEL));
                let l = layout(&gfx, &texts, w, s, &mut buttons);
                let font = draw::font(s, W_REGULAR);
                let fits = |text: &str, r: Rect, f| {
                    assert!(
                        gfx.measure(text, f) <= r.w as f32,
                        "{lang:?} {s}: “{text}” does not fit {}",
                        r.w
                    );
                };
                fits(&texts.heading, l.heading, draw::font(s, W_SEMIBOLD));
                fits(&texts.from, l.from, font);
                fits(&texts.replaces, l.replaces, font);
                for (text, r) in texts.parts.iter().zip(&l.parts) {
                    fits(text, *r, font);
                }
                assert!(l.notes.len() >= 2);
                for (text, r) in &l.notes {
                    fits(text, *r, font);
                }
                let pad = px(PAD, s);
                assert!(buttons.rects[0].x >= pad, "{lang:?} {s}: buttons");
                assert!(buttons.rects[2].right() <= w - pad);
                assert!(buttons.rects[0].y > l.notes.last().unwrap().1.bottom());
                assert!(l.height >= buttons.rects[0].bottom() + px(8, s));
                // Nothing left of the texts' keys.
                for text in texts.parts.iter().chain([&texts.from, &texts.full_note]) {
                    assert!(!text.contains('{') && !text.contains("backup."), "{text}");
                }
            }
        }
    }

    #[test]
    fn buttons_choose_and_tab_skips_the_disabled_one() {
        let all = [false; 3];
        assert_eq!(pressed(FULL, &all), Pressed::Restore(RestoreMode::Full));
        assert_eq!(
            pressed(STATS, &all),
            Pressed::Restore(RestoreMode::StatsOnly)
        );
        assert_eq!(pressed(CANCEL, &all), Pressed::Cancel);
        let no_stats = [false, true, false];
        assert_eq!(pressed(STATS, &no_stats), Pressed::Nothing);
        // Tab from Cancel (the default) wraps to Full restore.
        assert_eq!(next_button(CANCEL, &all, false), FULL);
        assert_eq!(next_button(FULL, &all, false), STATS);
        assert_eq!(next_button(FULL, &all, true), CANCEL);
        assert_eq!(next_button(FULL, &no_stats, false), CANCEL);
        assert_eq!(next_button(CANCEL, &no_stats, true), FULL);
    }

    #[test]
    fn stats_only_needs_a_library() {
        let gfx = Gfx::new().unwrap();
        let mut b = demo_backup();
        let mut buttons = Buttons::new(&button_labels(), Some(CANCEL));
        let texts = Texts::of_in(Lang::En, &b.manifest, &b.contents);
        layout(&gfx, &texts, WIDTH, 1.0, &mut buttons);
        assert_eq!(buttons.disabled, [false, false, false]);
        b.contents.library = false;
        let texts = Texts::of_in(Lang::En, &b.manifest, &b.contents);
        assert_eq!(texts.parts.len(), 5);
        layout(&gfx, &texts, WIDTH, 1.0, &mut buttons);
        assert_eq!(buttons.disabled, [false, true, false]);
        assert_eq!(buttons.default, Some(CANCEL));
    }
}
