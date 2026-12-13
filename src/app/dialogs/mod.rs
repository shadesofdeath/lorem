//! Self-drawn dialog windows (§7.7): Library search, New autoplaylist and
//! Preferences. Each owns its window and render target; the application routes
//! the window's events to it and carries out the [`Action`]s it returns.

use super::controller::SendMode;
use crate::geom::{Color, Rect};
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Canvas, DrawOutcome, Gfx, HwndTarget};
use crate::sys::window::{self, WindowId, WindowKind, WindowSpec};
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook};

pub mod autoplaylist;
pub mod prefs;
pub mod search;

/// What a dialog asks the application to do.
#[derive(Debug)]
pub enum Action {
    /// Destroy the dialog.
    Close,
    /// Run Library search number `seq`.
    Search {
        seq: u64,
        query: String,
    },
    /// Library search results to a playlist.
    Send(Vec<TrackInfo>, SendMode),
    /// Create an autoplaylist.
    CreateAuto {
        name: String,
        query: String,
        sort: String,
    },
    /// Preferences › Library: show the folder picker and add the folder.
    PickFolder,
    RemoveFolder(String),
    Rescan,
    SetWatch(bool),
}

/// What dialogs need from the application while handling an event.
pub struct Env<'a> {
    pub gfx: &'a Gfx,
    pub t: &'a Tokens,
    pub software: bool,
}

/// Window, render target and size of a dialog.
pub struct DialogWin {
    pub win: WindowId,
    target: Option<HwndTarget>,
    pub scale: f32,
    pub w: i32,
    pub h: i32,
}

impl DialogWin {
    /// Creates the (hidden) dialog window; `client` and `min` are 96-DPI sizes.
    pub fn create(
        owner: WindowId,
        title: &str,
        client: (i32, i32),
        min: (i32, i32),
        resizable: bool,
        t: &Tokens,
    ) -> Option<DialogWin> {
        let win = window::create(&WindowSpec {
            kind: WindowKind::Dialog { resizable },
            title,
            owner: Some(owner),
            client_size: client,
            min_client: min,
            popup_rect: None,
        })
        .map_err(|e| crate::log_error!("dialog window: {e}"))
        .ok()?;
        win.set_titlebar_theme(t.dark, Some(t.caption));
        let (w, h) = win.client_size();
        Some(DialogWin {
            win,
            target: None,
            scale: win.scale(),
            w,
            h,
        })
    }

    pub fn draw(&mut self, gfx: &Gfx, software: bool, f: impl FnOnce(&Canvas)) {
        if self.target.is_none() {
            self.target = gfx.hwnd_target(self.win, software).ok();
        }
        let Some(t) = &self.target else {
            return;
        };
        if t.draw(gfx, f) == DrawOutcome::Recreate {
            self.target = None;
            self.win.invalidate();
        }
    }

    pub fn resized(&mut self, w: i32, h: i32) {
        self.w = w;
        self.h = h;
        if let Some(t) = &self.target {
            t.resize(w, h);
        }
        self.win.invalidate();
    }

    /// The theme changed: title bar colours and a repaint.
    pub fn retheme(&self, t: &Tokens) {
        self.win.set_titlebar_theme(t.dark, Some(t.caption));
        self.win.invalidate();
    }

    pub fn px(&self, v: i32) -> i32 {
        crate::geom::px(v, self.scale)
    }
}

/// A row of push buttons with hover / press / keyboard focus state.
#[derive(Default)]
pub struct Buttons {
    pub labels: Vec<&'static str>,
    pub rects: Vec<Rect>,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    /// Index of the default button (Enter), drawn with an `accent` border.
    pub default: Option<usize>,
    pub disabled: Vec<bool>,
}

impl Buttons {
    pub fn new(labels: &[&'static str], default: Option<usize>) -> Buttons {
        Buttons {
            labels: labels.to_vec(),
            default,
            disabled: vec![false; labels.len()],
            ..Default::default()
        }
    }

    /// Right-aligned in `row`.
    pub fn layout(&mut self, gfx: &Gfx, row: Rect, scale: f32) {
        self.rects = controls::button_row(gfx, &self.labels, row, scale);
    }

    pub fn at(&self, x: i32, y: i32) -> Option<usize> {
        self.rects
            .iter()
            .position(|r| r.contains(x, y))
            .filter(|&i| !self.disabled.get(i).copied().unwrap_or(false))
    }

    pub fn draw(&self, cx: &Ctx, focused: Option<usize>) {
        for (i, (r, label)) in self.rects.iter().zip(self.labels.iter()).enumerate() {
            let look = ButtonLook {
                hover: self.hover == Some(i),
                pressed: self.pressed == Some(i) && self.hover == Some(i),
                focused: focused == Some(i),
                default: self.default == Some(i),
                disabled: self.disabled.get(i).copied().unwrap_or(false),
            };
            controls::draw_button(cx, *r, label, look);
        }
    }

    /// Mouse moved: returns true when the hover changed.
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let h = self.at(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// Mouse released: the clicked button, if the press started on it.
    pub fn release(&mut self, x: i32, y: i32) -> Option<usize> {
        let p = self.pressed.take()?;
        (self.at(x, y) == Some(p)).then_some(p)
    }
}

/// Native EDIT colours (on `bg`), font and dark mode for a dialog's text box.
pub fn style_edit(
    edit: &mut crate::sys::edit::Edit,
    owner: WindowId,
    t: &Tokens,
    scale: f32,
    bg: Color,
) {
    owner.set_child_edit_colors(t.text, bg);
    edit.set_font_px((crate::ui::draw::BASE_PX * scale).round() as i32);
    edit.set_dark(t.dark);
}
