//! Layout A's Lyrics window (§7.7): a resizable tool window owned by the main
//! window, 360×520 (min 260×200), showing the lyrics panel of §13.4 with the
//! body padding of layout B's panel (8 10). Its rect is kept in `state.toml`
//! (`[lyrics_window]`). The window only draws and forwards input: the panel's
//! state and commands live in the controller.

use crate::app::dialogs::DialogWin;
use crate::config::state::WindowState;
use crate::geom::Rect;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::window::{Show, WindowId, WindowKind};
use crate::sys::SysResult;
use crate::ui::draw::Ctx;
use crate::ui::layout_b::LYRICS_PAD;
use crate::ui::lyrics::{self, LyricsPanel};
use crate::ui::tokens::Tokens;

/// Client size in 96-DPI px (§7.7).
pub const SIZE: (i32, i32) = (360, 520);
pub const MIN: (i32, i32) = (260, 200);

pub struct LyricsWindow {
    d: DialogWin,
}

impl LyricsWindow {
    /// Opens the window at its saved rect (`saved`, physical pixels at
    /// `saved.dpi`), else beside the owner's right edge.
    pub fn open(owner: WindowId, t: &Tokens, saved: &WindowState) -> Option<LyricsWindow> {
        let d = DialogWin::create_kind(
            owner,
            crate::t!("lyrics.title"),
            SIZE,
            MIN,
            WindowKind::Tool,
            t,
        )?;
        let win = d.win;
        let rect = match saved.rect() {
            Some(r) => {
                let k = win.dpi() as f32 / saved.dpi.max(1) as f32;
                Some(Rect::new(
                    r.x,
                    r.y,
                    (r.w as f32 * k).round() as i32,
                    (r.h as f32 * k).round() as i32,
                ))
            }
            None => {
                let o = owner.window_rect();
                let w = win.window_rect();
                Some(Rect::new(o.right() - w.w - 24, o.y + 120, w.w, w.h))
            }
        };
        if let Some(r) = rect {
            win.set_rect(fit_on_screen(r));
        }
        win.show(Show::NoActivate);
        Some(LyricsWindow { d })
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The text area in this window's client pixels.
    pub fn view(&self) -> Rect {
        view_rect(self.d.w, self.d.h, self.d.scale)
    }

    pub fn resized(&mut self, w: i32, h: i32) {
        self.d.resized(w, h);
    }

    pub fn dpi_changed(&mut self) {
        self.d.scale = self.d.win.scale();
        let (w, h) = self.d.win.client_size();
        self.d.resized(w, h);
    }

    pub fn retheme(&self, t: &Tokens) {
        self.d.retheme(t);
        self.relabel();
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation); the panel's texts are read when it paints. Also done
    /// by [`Self::retheme`].
    pub fn relabel(&self) {
        self.d.win.set_title(crate::t!("lyrics.title"));
        self.d.win.invalidate();
    }

    pub fn paint(
        &mut self,
        gfx: &Gfx,
        software: bool,
        t: &Tokens,
        scale: f32,
        panel: &LyricsPanel,
    ) {
        let (w, h) = (self.d.w, self.d.h);
        self.d
            .draw(gfx, software, |c| draw(c, t, scale, w, h, panel));
    }

    /// The rect to save (`None` while minimized or hidden).
    pub fn placement(&self) -> Option<WindowState> {
        let win = self.d.win;
        if !win.is_visible() || win.is_minimized() {
            return None;
        }
        let r = win.window_rect();
        Some(WindowState {
            x: Some(r.x),
            y: Some(r.y),
            w: Some(r.w),
            h: Some(r.h),
            maximized: false,
            dpi: win.dpi(),
        })
    }

    pub fn close(self) {
        self.d.win.destroy();
    }
}

/// Keeps a window rect inside the work area of its nearest monitor.
fn fit_on_screen(r: Rect) -> Rect {
    let work = crate::sys::window::work_area_at(r.x + r.w / 2, r.y + r.h / 2);
    let w = r.w.min(work.w);
    let h = r.h.min(work.h);
    let x = r.x.clamp(work.x, work.right() - w);
    let y = r.y.clamp(work.y, work.bottom() - h);
    Rect::new(x, y, w, h)
}

fn view_rect(w: i32, h: i32, scale: f32) -> Rect {
    let (v, hz) = (
        crate::geom::px(LYRICS_PAD.0, scale),
        crate::geom::px(LYRICS_PAD.1, scale),
    );
    Rect::new(0, 0, w, h).inset(v, hz, v, hz)
}

fn draw(c: &Canvas, t: &Tokens, scale: f32, w: i32, h: i32, panel: &LyricsPanel) {
    let cx = Ctx::new(c, t, scale);
    c.fill(Rect::new(0, 0, w, h), t.surface);
    lyrics::paint(&cx, view_rect(w, h, scale), panel);
}

/// `--dialog lyrics`: the window's client area at 360×520 with `panel`.
pub fn snapshot(gfx: &Gfx, t: &Tokens, scale: f32, panel: &LyricsPanel) -> SysResult<BitmapTarget> {
    let (w, h) = (
        crate::geom::px(SIZE.0, scale),
        crate::geom::px(SIZE.1, scale),
    );
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| draw(c, t, scale, w, h, panel))?;
    Ok(target)
}

/// The text area of the window at its default size (snapshots).
pub fn default_view(scale: f32) -> Rect {
    view_rect(
        crate::geom::px(SIZE.0, scale),
        crate::geom::px(SIZE.1, scale),
        scale,
    )
}
