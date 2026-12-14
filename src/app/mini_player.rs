//! The mini player (Faz 24): a small window above all others that stays on
//! screen while the main window is minimized or in the tray. The cover on the
//! left (a double click brings the main window back), the title and
//! `artist · album`, previous / play-pause / next, and a seek bar with the
//! time under them. View › Mini player opens and closes it; `state.toml`
//! keeps its rect (`[mini_player]`) and whether it is open (`[view]
//! mini_player`). Nothing is animated: only hover and pressed states change
//! the drawing. The window draws and forwards input; commands go through the
//! controller.

use crate::app::commands::{Chord, Cmd, KeyMap};
use crate::app::model::{Model, PlayStatus};
use crate::app::playback;
use crate::config::state::WindowState;
use crate::geom::{px, Rect};
use crate::library::track::format_duration;
use crate::sys::d2d::PathCmd::{self, Close, Line, Move};
use crate::sys::d2d::{
    Align, BitmapTarget, Canvas, DrawOutcome, Gfx, HwndTarget, PixelImage, Shape,
};
use crate::sys::window::{self, Mods, Show, WindowId, WindowKind, WindowSpec};
use crate::sys::SysResult;
use crate::ui::draw::Ctx;
use crate::ui::layout::{slider_frac_at, slider_parts};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::toolbar::{self, BtnState, ThumbState};
use crate::ui::{art, fmt, icons};

/// Client size in 96-DPI px: the height stays, the width can grow.
pub const SIZE: (i32, i32) = (380, 92);
pub const MIN: (i32, i32) = (300, 92);

// Metrics in 96-DPI px.
/// Between the cover and the texts; right margin.
const PAD_LEFT: i32 = 12;
const PAD_RIGHT: i32 = 10;
/// Transport buttons: squares with a small gap.
const BUTTON: i32 = 28;
const BUTTON_GAP: i32 = 2;
/// Title and `artist · album` rows (16 px line boxes, §7.2).
const ROW_Y: i32 = 17;
const ROW_H: i32 = 16;
const ROW_GAP: i32 = 2;
/// Between the texts and the buttons; between the seek bar and the time.
const TEXT_GAP: i32 = 8;
const TIME_GAP: i32 = 10;
/// The seek bar's hit area: as tall as the toolbar's slider (22 px).
const SEEK_Y: i32 = 56;
const SEEK_H: i32 = 22;

/// Previous, play / pause and next.
pub const BUTTON_CMDS: [Cmd; 3] = [Cmd::Previous, Cmd::PlayPause, Cmd::Next];

/// Identity of the cover bitmaps of the window's own render target.
const COVER_TAG: u64 = 0x4D50 << 48;

/// Where the parts of the window are, in client pixels.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// The cover: a square as tall as the window, on the left.
    pub cover: Rect,
    pub title: Rect,
    /// `artist · album`.
    pub sub: Rect,
    /// Previous, play / pause, next.
    pub buttons: [Rect; 3],
    /// The seek bar's hit area (a slider, [`crate::ui::layout::slider_parts`]).
    pub seek: Rect,
    /// The time, right-aligned (empty without one).
    pub time: Rect,
}

/// The parts of the window that take clicks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Cover,
    /// Index into [`BUTTON_CMDS`].
    Button(usize),
    Seek,
}

/// The layout of a `w`×`h` client area at `scale`; `time_w` is the measured
/// width of the time text (0 without one: the seek bar runs to the margin).
pub fn layout(w: i32, h: i32, scale: f32, time_w: i32) -> Layout {
    let p = |v: i32| px(v, scale);
    // Laid out for the fixed height; a taller client (never asked for)
    // centres the content.
    let dy = ((h - p(SIZE.1)) / 2).max(0);
    let side = h.clamp(0, w.max(0));
    let cover = Rect::new(0, 0, side, h.max(0));
    let x0 = cover.right() + p(PAD_LEFT);
    let right = (w - p(PAD_RIGHT)).max(x0);
    let (b, gap) = (p(BUTTON), p(BUTTON_GAP));
    let rows_top = dy + p(ROW_Y);
    let rows_bottom = rows_top + 2 * p(ROW_H) + p(ROW_GAP);
    let by = (rows_top + rows_bottom - b) / 2;
    let mut buttons = [Rect::ZERO; 3];
    let mut bx = right - 3 * b - 2 * gap;
    for r in &mut buttons {
        *r = Rect::new(bx, by, b, b);
        bx += b + gap;
    }
    let text_w = (buttons[0].x - p(TEXT_GAP) - x0).max(0);
    let title = Rect::new(x0, rows_top, text_w, p(ROW_H));
    let sub = Rect::new(x0, title.bottom() + p(ROW_GAP), text_w, p(ROW_H));
    let seek_y = dy + p(SEEK_Y);
    // The time sits on the middle of the slider's track.
    let track = slider_parts(Rect::new(x0, seek_y, 0, p(SEEK_H)), 0.0, scale).track;
    let mid = track.y + track.h / 2;
    let tw = time_w.clamp(0, right - x0);
    let time = Rect::new(right - tw, mid - p(ROW_H) / 2, tw, p(ROW_H));
    let seek_right = if tw > 0 { time.x - p(TIME_GAP) } else { right };
    let seek = Rect::new(x0, seek_y, (seek_right - x0).max(0), p(SEEK_H));
    Layout {
        cover,
        title,
        sub,
        buttons,
        seek,
        time,
    }
}

impl Layout {
    /// The part under (`x`, `y`), enabled or not.
    pub fn hit(&self, x: i32, y: i32) -> Option<Part> {
        if self.cover.contains(x, y) {
            Some(Part::Cover)
        } else if let Some(i) = self.buttons.iter().position(|r| r.contains(x, y)) {
            Some(Part::Button(i))
        } else if self.seek.contains(x, y) {
            Some(Part::Seek)
        } else {
            None
        }
    }
}

/// What the window shows, built from the model: compared after every event,
/// a change repaints the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    /// A track is playing or paused (else the stopped texts).
    pub active: bool,
    pub paused: bool,
    /// The title (stopped: the status bar's "Stopped.").
    pub title: String,
    /// `artist · album`, a stream's station (stopped: the status bar's
    /// `46 tracks | 3:37:23`).
    pub sub: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// The seek bar takes clicks (a track with a known length, not radio);
    /// the time then shows the length too.
    pub seek: bool,
    /// Previous, play / pause, next can be clicked.
    pub enabled: [bool; 3],
    /// Identity of the cover shown: the art panel's image while playing.
    pub art: Option<u64>,
}

impl View {
    /// `art`: the art panel's image (`UiState::art`), the playing track's
    /// cover while one plays.
    pub fn new(m: &Model, art: Option<&PixelImage>) -> View {
        let e = crate::ui::paint::button_enabled(m);
        let enabled = [e[3], e[1], e[4]];
        let now = m.now.as_ref().filter(|_| m.status != PlayStatus::Stopped);
        let Some(n) = now else {
            // The status bar's texts (§6.3).
            return View {
                title: fmt::status_left(m),
                sub: fmt::status_right(m),
                enabled,
                ..View::default()
            };
        };
        let info = &n.info;
        let (title, sub) = if info.is_stream() {
            match n.stream_title.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => (s.to_string(), info.display_title()),
                None => (info.display_title(), String::new()),
            }
        } else {
            let artist = if info.artist.is_empty() {
                &info.album_artist
            } else {
                &info.artist
            };
            let parts: Vec<&str> = [artist.as_str(), info.album.as_str()]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
            (info.display_title(), parts.join(" \u{00B7} "))
        };
        View {
            active: true,
            paused: m.status == PlayStatus::Paused,
            title,
            sub,
            position_ms: n.position_ms,
            duration_ms: n.duration_ms,
            seek: playback::can_seek(m),
            enabled,
            art: art.map(|a| a.id),
        }
    }

    /// The seek bar's position.
    pub fn frac(&self) -> f32 {
        if self.seek && self.duration_ms > 0 {
            (self.position_ms as f64 / self.duration_ms as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// `1:23 / 4:56`, the elapsed time alone without a length, nothing when
    /// stopped; while the seek bar is dragged (`drag`), the time under the
    /// pointer.
    pub fn time(&self, drag: Option<f32>) -> String {
        if !self.active {
            return String::new();
        }
        if !self.seek {
            return format_duration(self.position_ms);
        }
        let pos = match drag {
            Some(f) => self.seek_ms(f),
            None => self.position_ms,
        };
        format!(
            "{} / {}",
            format_duration(pos),
            format_duration(self.duration_ms)
        )
    }

    /// The position at seek bar fraction `f`.
    pub fn seek_ms(&self, f: f32) -> u64 {
        (self.duration_ms as f64 * f.clamp(0.0, 1.0) as f64) as u64
    }

    /// `part` takes clicks.
    pub fn enabled(&self, part: Part) -> bool {
        match part {
            Part::Cover => true,
            Part::Button(i) => self.enabled.get(i).copied().unwrap_or(false),
            Part::Seek => self.seek,
        }
    }
}

/// The part under (`x`, `y`) that takes clicks.
pub fn part_at(l: &Layout, v: &View, x: i32, y: i32) -> Option<Part> {
    l.hit(x, y).filter(|&p| v.enabled(p))
}

/// Pointer state: a button hovered or pressed, the seek bar dragged.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct Pointer {
    pub hover: Option<Part>,
    pub pressed: Option<Part>,
    /// The seek bar's fraction under the pointer while it is dragged.
    pub seek_drag: Option<f32>,
}

/// What a released click asks for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Click {
    /// Previous, play / pause or next.
    Command(Cmd),
    /// Seek to this position (ms).
    Seek(u64),
}

/// The command a key runs in the mini player: the user's shortcut when it is
/// one of playback (play, pause, stop, previous, next, random, seeking, the
/// volume) or View › Mini player itself; other keys are the system's (Alt+F4,
/// Alt+Space).
pub fn key_command(keys: &KeyMap, vk: u32, mods: Mods) -> Option<Cmd> {
    let chord = Chord {
        vk: u16::try_from(vk).ok()?,
        ctrl: mods.ctrl,
        shift: mods.shift,
        alt: mods.alt,
        win: false,
    };
    keys.lookup(chord).filter(|c| {
        matches!(
            c,
            Cmd::Play
                | Cmd::Pause
                | Cmd::PlayPause
                | Cmd::Stop
                | Cmd::Previous
                | Cmd::Next
                | Cmd::Random
                | Cmd::SeekBack
                | Cmd::SeekForward
                | Cmd::VolumeUp
                | Cmd::VolumeDown
                | Cmd::MiniPlayer
        )
    })
}

/// The cover made for the window from the art panel's image.
struct Cover {
    /// Identity of the image it was made from, and the square's side.
    src: u64,
    side: i32,
    img: PixelImage,
}

pub struct MiniPlayer {
    win: WindowId,
    target: Option<HwndTarget>,
    scale: f32,
    w: i32,
    h: i32,
    view: View,
    pointer: Pointer,
    /// The layout of the last paint (hit testing).
    l: Layout,
    cover: Option<Cover>,
    /// Covers made so far (their bitmap identities).
    covers: u64,
}

impl MiniPlayer {
    /// Opens the window (not activated) at its saved rect (`saved`, physical
    /// pixels at `saved.dpi`), else at the bottom right of the work area of
    /// the monitor of `near` (the main window).
    pub fn open(t: &Tokens, saved: &WindowState, near: Rect) -> Option<MiniPlayer> {
        // No owner: an owned window is hidden with its minimized owner.
        let win = window::create(&WindowSpec {
            kind: WindowKind::Floating,
            title: crate::t!("mini_player.title"),
            owner: None,
            client_size: SIZE,
            min_client: MIN,
            popup_rect: None,
        })
        .map_err(|e| crate::log_error!("mini player window: {e}"))
        .ok()?;
        win.set_titlebar_theme(t.dark, Some(t.caption));
        let outer = win.window_rect();
        let rect = match saved.rect() {
            // The height follows the client height (fixed by the window).
            Some(r) => {
                let k = win.dpi() as f32 / saved.dpi.max(1) as f32;
                Rect::new(r.x, r.y, (r.w as f32 * k).round() as i32, outer.h)
            }
            None => {
                let work = window::work_area_at(near.x + near.w / 2, near.y + near.h / 2);
                let m = px(24, win.scale());
                Rect::new(
                    work.right() - outer.w - m,
                    work.bottom() - outer.h - m,
                    outer.w,
                    outer.h,
                )
            }
        };
        win.set_rect(fit_on_screen(rect));
        let (w, h) = win.client_size();
        let scale = win.scale();
        win.show(Show::NoActivate);
        Some(MiniPlayer {
            win,
            target: None,
            scale,
            w,
            h,
            view: View::default(),
            pointer: Pointer::default(),
            l: layout(w, h, scale, 0),
            cover: None,
            covers: 0,
        })
    }

    pub fn win(&self) -> WindowId {
        self.win
    }

    /// Rebuilds what the window shows from the model and the art panel's
    /// image; repaints when it changed (position, track, play / pause, cover).
    pub fn update(&mut self, m: &Model, art: Option<&PixelImage>) {
        let v = View::new(m, art);
        if v != self.view {
            self.view = v;
            self.win.invalidate();
        }
    }

    pub fn paint(&mut self, gfx: &Gfx, software: bool, t: &Tokens, art: Option<&PixelImage>) {
        if self.target.is_none() {
            self.target = gfx.hwnd_target(self.win, software).ok();
        }
        self.make_cover(art);
        let Some(target) = &self.target else {
            return;
        };
        let (w, h, s) = (self.w, self.h, self.scale);
        let (view, pointer) = (&self.view, &self.pointer);
        let cover = self.cover.as_ref().map(|c| &c.img);
        let mut l = self.l;
        let out = target.draw(gfx, |c| l = draw(c, t, s, w, h, view, cover, pointer));
        self.l = l;
        if out == DrawOutcome::Recreate {
            self.target = None;
            self.win.invalidate();
        }
    }

    /// Shrinks the art panel's image to the cover square once per image and
    /// size; only the shown cover keeps a device bitmap.
    fn make_cover(&mut self, art: Option<&PixelImage>) {
        let Some(a) = art.filter(|a| self.view.art == Some(a.id)) else {
            if self.cover.take().is_some() {
                if let Some(t) = &self.target {
                    t.retain_images(|_| false);
                }
            }
            return;
        };
        let side = self.h.max(1);
        if self
            .cover
            .as_ref()
            .is_some_and(|c| c.src == a.id && c.side == side)
        {
            return;
        }
        self.covers += 1;
        let img = shrink(a, side as u32, COVER_TAG | self.covers);
        let id = img.id;
        if let Some(t) = &self.target {
            t.retain_images(|i| i == id);
        }
        self.cover = Some(Cover {
            src: a.id,
            side,
            img,
        });
    }

    pub fn resized(&mut self, w: i32, h: i32) {
        self.w = w;
        self.h = h;
        self.scale = self.win.scale();
        if let Some(t) = &self.target {
            t.resize(w, h);
        }
        self.win.invalidate();
    }

    pub fn dpi_changed(&mut self) {
        let (w, h) = self.win.client_size();
        self.resized(w, h);
    }

    /// The theme changed: title bar colours, the title and a repaint.
    pub fn retheme(&self, t: &Tokens) {
        self.win.set_titlebar_theme(t.dark, Some(t.caption));
        self.relabel();
    }

    /// The interface language changed (§18): the window title; the texts
    /// follow with the next [`Self::update`].
    pub fn relabel(&self) {
        self.win.set_title(crate::t!("mini_player.title"));
        self.win.invalidate();
    }

    /// The rect to save (`None` while minimized or hidden).
    pub fn placement(&self) -> Option<WindowState> {
        let win = self.win;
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
        self.win.destroy();
    }

    /// The pointer moved: the hovered part, or the dragged seek bar.
    pub fn mouse_move(&mut self, x: i32, y: i32) {
        if self.pointer.seek_drag.is_some() {
            let f = slider_frac_at(self.l.seek, x, self.scale);
            if self.pointer.seek_drag != Some(f) {
                self.pointer.seek_drag = Some(f);
                self.win.invalidate();
            }
            return;
        }
        let hover = part_at(&self.l, &self.view, x, y);
        if hover != self.pointer.hover {
            self.pointer.hover = hover;
            self.win.invalidate();
        }
    }

    pub fn mouse_leave(&mut self) {
        if self.pointer.hover.take().is_some() {
            self.win.invalidate();
        }
    }

    /// Left button down: presses a button or starts a seek; returns the part
    /// (the caller brings the main window back on a double click on the cover).
    pub fn mouse_down(&mut self, x: i32, y: i32) -> Option<Part> {
        let part = part_at(&self.l, &self.view, x, y)?;
        match part {
            Part::Button(_) => {
                self.pointer.pressed = Some(part);
                self.pointer.hover = Some(part);
                self.win.set_capture();
            }
            Part::Seek => {
                self.pointer.seek_drag = Some(slider_frac_at(self.l.seek, x, self.scale));
                self.win.set_capture();
            }
            Part::Cover => return Some(part),
        }
        self.win.invalidate();
        Some(part)
    }

    /// Left button up: a click on the pressed button, or the end of a seek.
    pub fn mouse_up(&mut self, x: i32, y: i32) -> Option<Click> {
        if let Some(f) = self.pointer.seek_drag.take() {
            self.release();
            return self.view.seek.then(|| Click::Seek(self.view.seek_ms(f)));
        }
        let pressed = self.pointer.pressed.take()?;
        self.release();
        let over = part_at(&self.l, &self.view, x, y);
        self.pointer.hover = over;
        match pressed {
            Part::Button(i) if over == Some(pressed) => {
                BUTTON_CMDS.get(i).map(|&c| Click::Command(c))
            }
            _ => None,
        }
    }

    /// The mouse capture went elsewhere: a press or a seek drag is dropped.
    pub fn capture_lost(&mut self) {
        let pressed = self.pointer.pressed.take();
        let dragged = self.pointer.seek_drag.take();
        if pressed.is_some() || dragged.is_some() {
            self.win.invalidate();
        }
    }

    fn release(&self) {
        if self.win.has_capture() {
            WindowId::release_capture();
        }
        self.win.invalidate();
    }
}

/// Keeps a window rect inside the work area of its nearest monitor.
fn fit_on_screen(r: Rect) -> Rect {
    let work = window::work_area_at(r.x + r.w / 2, r.y + r.h / 2);
    let w = r.w.min(work.w);
    let h = r.h.min(work.h);
    let x = r.x.clamp(work.x, work.right() - w);
    let y = r.y.clamp(work.y, work.bottom() - h);
    Rect::new(x, y, w, h)
}

/// Paints the client area; returns the layout it used.
#[allow(clippy::too_many_arguments)]
fn draw(
    c: &Canvas,
    t: &Tokens,
    s: f32,
    w: i32,
    h: i32,
    v: &View,
    cover: Option<&PixelImage>,
    p: &Pointer,
) -> Layout {
    let cx = Ctx::new(c, t, s);
    let time = v.time(p.seek_drag);
    let time_style = cx.style(t.text_secondary).align(Align::Right).tnum(true);
    let time_w = c.gfx().measure_style(&time, &time_style).ceil() as i32;
    let l = layout(w, h, s, time_w);
    c.clear(t.chrome_bg);
    draw_cover(&cx, l.cover, cover);
    c.text(&v.title, l.title, &cx.style(t.text));
    c.text(&v.sub, l.sub, &cx.style(t.text_secondary));
    let play = if v.active && !v.paused {
        icons::PAUSE
    } else {
        icons::PLAY
    };
    let glyphs = [icons::PREVIOUS, play, icons::NEXT];
    for (i, (r, glyph)) in l.buttons.iter().zip(glyphs).enumerate() {
        let part = Some(Part::Button(i));
        let st = if !v.enabled(Part::Button(i)) {
            BtnState::Disabled
        } else if p.pressed == part && p.hover == part {
            BtnState::Pressed
        } else if p.hover == part && p.pressed.is_none() {
            BtnState::Hover
        } else {
            BtnState::Normal
        };
        // As the toolbar's buttons (§7.3).
        let (bg, color) = match st {
            BtnState::Normal => (None, t.icon),
            BtnState::Hover => (Some((t.hover_chrome, t.hover_chrome_border)), t.icon),
            BtnState::Pressed => (Some((t.pressed, t.pressed_border)), t.icon),
            BtnState::Disabled => (None, t.icon_disabled),
        };
        if let Some((fill, border)) = bg {
            cx.round_box(*r, cx.radius(), fill, border);
        }
        cx.icon(glyph, *r, color);
    }
    let thumb = if !v.seek {
        ThumbState::Disabled
    } else if p.seek_drag.is_some() {
        ThumbState::Drag
    } else if p.hover == Some(Part::Seek) {
        ThumbState::Hover
    } else {
        ThumbState::Normal
    };
    let frac = p.seek_drag.filter(|_| v.seek).unwrap_or_else(|| v.frac());
    toolbar::draw_slider(&cx, l.seek, frac, thumb);
    c.text(&time, l.time, &time_style);
    l
}

/// The cover, or a neutral square with a note when there is none (stopped,
/// radio, no art found).
fn draw_cover(cx: &Ctx, r: Rect, img: Option<&PixelImage>) {
    let t = cx.t;
    cx.c.fill(r, t.surface);
    match img {
        Some(i) => cx.c.image(i, art::fit_square(i, r)),
        None => {
            cx.c.vline(r.right() - 1, r.y, r.h, t.line);
            let size = (r.h * 2 / 5).max(1);
            let x = r.x + (r.w - size) / 2;
            let y = r.y + (r.h - size) / 2;
            cx.c.shapes(
                NOTE,
                x as f32,
                y as f32,
                size as f32 / 16.0,
                t.icon_disabled,
            );
        }
    }
}

/// Two beamed eighth notes in a 16×16 grid: the empty cover's glyph.
const NOTE: &[Shape] = &[
    Shape::Circle {
        cx: 4.75,
        cy: 12.0,
        r: 2.25,
        stroke: 0.0,
    },
    Shape::Circle {
        cx: 11.75,
        cy: 10.5,
        r: 2.25,
        stroke: 0.0,
    },
    Shape::Rect {
        x: 6.0,
        y: 4.0,
        w: 1.0,
        h: 8.0,
    },
    Shape::Rect {
        x: 13.0,
        y: 2.5,
        w: 1.0,
        h: 8.0,
    },
    Shape::Path {
        cmds: NOTE_BEAM,
        stroke: 0.0,
    },
];

const NOTE_BEAM: &[PathCmd] = &[
    Move(6.0, 4.0),
    Line(14.0, 2.5),
    Line(14.0, 4.5),
    Line(6.0, 6.0),
    Close,
];

/// Shrinks `img` (premultiplied BGRA) to fit a `side`×`side` square, keeping
/// its shape, by averaging the source pixels each new pixel covers: Direct2D's
/// linear filter skips pixels when it shrinks more than twice. An image that
/// already fits is copied. The result has the identity `id`.
pub fn shrink(img: &PixelImage, side: u32, id: u64) -> PixelImage {
    let (sw, sh) = (img.w as usize, img.h as usize);
    let side = side.max(1) as usize;
    if sw == 0 || sh == 0 || img.data.len() < sw * sh * 4 {
        return PixelImage {
            w: 0,
            h: 0,
            data: Vec::new(),
            id,
        };
    }
    if sw <= side && sh <= side {
        return PixelImage { id, ..img.clone() };
    }
    let (dw, dh) = if sw >= sh {
        (side, ((side * sh + sw / 2) / sw).max(1))
    } else {
        (((side * sw + sh / 2) / sh).max(1), side)
    };
    let xs = spans(sw, dw);
    let ys = spans(sh, dh);
    // Each source row shrunk to `dw` pixels, then the rows to `dh`.
    let mut rows = vec![0f32; sh * dw * 4];
    for (src, dst) in img
        .data
        .chunks_exact(sw * 4)
        .zip(rows.chunks_exact_mut(dw * 4))
    {
        for (taps, out) in xs.iter().zip(dst.chunks_exact_mut(4)) {
            for &(i, wt) in taps {
                for (o, &v) in out.iter_mut().zip(&src[i * 4..i * 4 + 4]) {
                    *o += v as f32 * wt;
                }
            }
        }
    }
    let mut data = vec![0u8; dw * dh * 4];
    for (taps, dst) in ys.iter().zip(data.chunks_exact_mut(dw * 4)) {
        let mut acc = vec![0f32; dw * 4];
        for &(j, wt) in taps {
            for (a, &v) in acc.iter_mut().zip(&rows[j * dw * 4..(j + 1) * dw * 4]) {
                *a += v * wt;
            }
        }
        for (o, a) in dst.iter_mut().zip(acc) {
            *o = a.round().clamp(0.0, 255.0) as u8;
        }
    }
    PixelImage {
        w: dw as u32,
        h: dh as u32,
        data,
        id,
    }
}

/// For each of `dst` new pixels, the source pixels it covers and their shares
/// (summing to 1).
fn spans(src: usize, dst: usize) -> Vec<Vec<(usize, f32)>> {
    let k = src as f64 / dst as f64;
    (0..dst)
        .map(|i| {
            let a = i as f64 * k;
            let b = ((i + 1) as f64 * k).min(src as f64);
            let mut taps = Vec::new();
            let mut j = a.floor() as usize;
            while j < src && (j as f64) < b {
                let lo = (j as f64).max(a);
                let hi = ((j + 1) as f64).min(b);
                if hi > lo {
                    taps.push((j, ((hi - lo) / (b - a)) as f32));
                }
                j += 1;
            }
            taps
        })
        .collect()
}

/// `--dialog mini-player[:width]`: the client area at its default size (or
/// `width` 96-DPI px wide) showing `m`, with the art panel's image `art`.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    m: &Model,
    art: Option<&PixelImage>,
    width: Option<i32>,
) -> SysResult<BitmapTarget> {
    let w = px(width.unwrap_or(SIZE.0).max(MIN.0), scale);
    let h = px(SIZE.1, scale);
    let view = View::new(m, art);
    let cover = art
        .filter(|a| view.art == Some(a.id))
        .map(|a| shrink(a, h as u32, COVER_TAG));
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| {
        draw(
            c,
            t,
            scale,
            w,
            h,
            &view,
            cover.as_ref(),
            &Pointer::default(),
        );
    })?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{text_in, Lang};

    fn at(r: Rect) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn layout_at_the_default_size() {
        let l = layout(380, 92, 1.0, 62);
        assert_eq!(l.cover, Rect::new(0, 0, 92, 92));
        // Buttons right-aligned at the margin, centred on the two text rows.
        assert_eq!(l.buttons[2].right(), 370);
        assert_eq!(l.buttons[0], Rect::new(282, 20, 28, 28));
        assert_eq!(l.buttons[1].x, 312);
        assert_eq!(l.title, Rect::new(104, 17, 170, 16));
        assert_eq!(l.sub, Rect::new(104, 35, 170, 16));
        let rows_mid = (l.title.y + l.sub.bottom()) / 2;
        assert_eq!(l.buttons[0].y + l.buttons[0].h / 2, rows_mid);
        // The seek bar under the texts and the buttons, the time at its right.
        assert_eq!(l.time, Rect::new(308, 59, 62, 16));
        assert_eq!(l.seek, Rect::new(104, 56, 194, 22));
        assert_eq!(l.seek.right() + 10, l.time.x);
        // Without a time the seek bar runs to the margin.
        assert_eq!(layout(380, 92, 1.0, 0).seek.right(), 370);
        // Nothing overlaps.
        let parts = [l.cover, l.title, l.sub, l.seek, l.time];
        for (i, a) in parts.iter().chain(&l.buttons).enumerate() {
            for b in parts.iter().chain(&l.buttons).skip(i + 1) {
                assert!(!a.intersects(b), "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn layout_keeps_its_shape_at_other_widths_and_scales() {
        for (w, s) in [
            (300, 1.0),
            (380, 1.0),
            (640, 1.0),
            (1200, 1.0),
            (570, 1.5),
            (450, 1.5),
        ] {
            let (cw, ch) = (px(w, s), px(SIZE.1, s));
            let l = layout(cw, ch, s, px(62, s));
            assert_eq!(l.cover, Rect::new(0, 0, ch, ch), "{w} {s}");
            assert_eq!(l.buttons[2].right(), cw - px(PAD_RIGHT, s), "{w} {s}");
            assert!(l.title.w > 0 && l.title.right() < l.buttons[0].x, "{w} {s}");
            assert!(l.seek.w > px(80, s), "{w} {s}: {:?}", l.seek);
            assert_eq!(l.seek.x, l.title.x);
            assert!(l.time.right() <= cw && l.seek.bottom() <= ch, "{w} {s}");
            for (i, r) in l.buttons.iter().enumerate() {
                assert_eq!(r.w, px(BUTTON, s));
                assert_eq!(l.hit(at(*r).0, at(*r).1), Some(Part::Button(i)));
            }
            assert_eq!(l.hit(at(l.cover).0, at(l.cover).1), Some(Part::Cover));
            assert_eq!(l.hit(at(l.seek).0, at(l.seek).1), Some(Part::Seek));
            assert_eq!(l.hit(at(l.title).0, at(l.title).1), None);
            assert_eq!(l.hit(at(l.time).0, at(l.time).1), None);
            // The texts gain what the window gains.
            let wider = layout(cw + 100, ch, s, px(62, s));
            assert_eq!(wider.title.w, l.title.w + 100);
            assert_eq!(wider.seek.w, l.seek.w + 100);
        }
        // At scale 1.5 everything is half as large again.
        let l = layout(570, 138, 1.5, 93);
        assert_eq!(l.cover, Rect::new(0, 0, 138, 138));
        assert_eq!(l.buttons[0], Rect::new(423, 30, 42, 42));
        assert_eq!(l.title, Rect::new(156, 26, 255, 24));
        assert_eq!(l.seek.y, 84);
    }

    #[test]
    fn views_of_playing_paused_and_stopped() {
        let m = Model::demo(PlayStatus::Playing);
        let v = View::new(&m, None);
        assert!(v.active && !v.paused && v.seek);
        assert_eq!(v.title, "Harbour Lights");
        assert_eq!(v.sub, "Northern Static \u{00B7} Low Tide Radio");
        assert_eq!(v.time(None), "1:23 / 4:56");
        assert!((v.frac() - 83.0 / 296.0).abs() < 1e-3);
        assert_eq!(v.enabled, [true; 3]);
        assert_eq!(v.art, None);
        // While the seek bar is dragged the time is the one under the pointer.
        assert_eq!(v.time(Some(0.5)), "2:28 / 4:56");
        assert_eq!(v.seek_ms(1.5), 296_000);

        let p = View::new(&Model::demo(PlayStatus::Paused), None);
        assert!(p.active && p.paused);
        assert_eq!(p.time(None), "1:23 / 4:56");

        // Stopped: the status bar's texts, no time, no seeking, no cover.
        let s = View::new(&Model::demo(PlayStatus::Stopped), None);
        assert!(!s.active && !s.seek);
        assert_eq!(s.title, "Stopped.");
        assert_eq!(s.sub, "46 tracks | 3:37:23");
        assert_eq!(s.time(None), "");
        assert_eq!(s.frac(), 0.0);
        assert_eq!(s.enabled, [true; 3]);
        assert_eq!(text_in(Lang::Tr, "status.stopped"), "Durduruldu.");
        // Nothing to play: the buttons are disabled.
        let empty = View::new(&Model::new(), None);
        assert_eq!(empty.enabled, [false; 3]);
    }

    #[test]
    fn the_view_changes_with_the_position_track_status_and_cover() {
        let mut m = Model::demo(PlayStatus::Playing);
        let a = View::new(&m, None);
        assert_eq!(View::new(&m, None), a);
        if let Some(n) = m.now.as_mut() {
            n.position_ms += 1000;
        }
        let b = View::new(&m, None);
        assert_ne!(b, a);
        let img = PixelImage {
            w: 2,
            h: 2,
            data: vec![255; 16],
            id: 7,
        };
        assert_eq!(View::new(&m, Some(&img)).art, Some(7));
        m.status = PlayStatus::Paused;
        assert_ne!(View::new(&m, None), b);
        // Stopped, the art panel's image (the focused track's) is not shown.
        let s = Model::demo(PlayStatus::Stopped);
        assert_eq!(View::new(&s, Some(&img)).art, None);
    }

    #[test]
    fn streams_show_the_stream_title_and_cannot_seek() {
        let mut m = Model::demo(PlayStatus::Playing);
        if let Some(n) = m.now.as_mut() {
            let mut info = (*n.info).clone();
            info.path = "https://radio.example/stream".into();
            info.title = "Night Radio".into();
            n.info = std::sync::Arc::new(info);
            n.duration_ms = 0;
            n.stream_title = Some("Someone - Something".into());
        }
        let v = View::new(&m, None);
        assert_eq!(v.title, "Someone - Something");
        assert_eq!(v.sub, "Night Radio");
        assert!(!v.seek);
        assert_eq!(v.time(None), "1:23");
        assert_eq!(v.time(Some(0.5)), "1:23");
        if let Some(n) = m.now.as_mut() {
            n.stream_title = None;
        }
        let v = View::new(&m, None);
        assert_eq!((v.title.as_str(), v.sub.as_str()), ("Night Radio", ""));
    }

    #[test]
    fn disabled_parts_take_no_clicks() {
        let l = layout(380, 92, 1.0, 62);
        let playing = View::new(&Model::demo(PlayStatus::Playing), None);
        let stopped = View::new(&Model::demo(PlayStatus::Stopped), None);
        let empty = View::new(&Model::new(), None);
        let (sx, sy) = at(l.seek);
        assert_eq!(part_at(&l, &playing, sx, sy), Some(Part::Seek));
        assert_eq!(part_at(&l, &stopped, sx, sy), None);
        let (bx, by) = at(l.buttons[1]);
        assert_eq!(part_at(&l, &stopped, bx, by), Some(Part::Button(1)));
        assert_eq!(part_at(&l, &empty, bx, by), None);
        // The cover always answers (a double click shows the main window).
        assert_eq!(part_at(&l, &empty, 10, 10), Some(Part::Cover));
        assert_eq!(BUTTON_CMDS, [Cmd::Previous, Cmd::PlayPause, Cmd::Next]);
    }

    #[test]
    fn keys_run_only_playback_shortcuts() {
        let keys = KeyMap::defaults();
        let none = Mods::NONE;
        let ctrl = Mods {
            ctrl: true,
            ..Mods::NONE
        };
        let alt = Mods {
            alt: true,
            ..Mods::NONE
        };
        assert_eq!(key_command(&keys, 0x20, none), Some(Cmd::Pause));
        assert_eq!(key_command(&keys, 0x27, ctrl), Some(Cmd::Next));
        assert_eq!(key_command(&keys, 0x25, ctrl), Some(Cmd::Previous));
        assert_eq!(key_command(&keys, 0x25, alt), Some(Cmd::SeekBack));
        assert_eq!(key_command(&keys, 0x26, ctrl), Some(Cmd::VolumeUp));
        // Not playback: Ctrl+O (Open), Ctrl+L (Lyrics), Del (Remove), Alt+F4.
        assert_eq!(key_command(&keys, u32::from(b'O'), ctrl), None);
        assert_eq!(key_command(&keys, u32::from(b'L'), ctrl), None);
        assert_eq!(key_command(&keys, 0x2E, none), None);
        assert_eq!(key_command(&keys, 0x73, alt), None);
        // A shortcut of View › Mini player closes it from inside.
        let mut bound = KeyMap::defaults();
        let chord = Chord {
            vk: u16::from(b'M'),
            ctrl: true,
            shift: true,
            alt: false,
            win: false,
        };
        bound.bindings.push((chord, Cmd::MiniPlayer));
        let ctrl_shift = Mods {
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            key_command(&bound, u32::from(b'M'), ctrl_shift),
            Some(Cmd::MiniPlayer)
        );
    }

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> PixelImage {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&f(x, y));
            }
        }
        PixelImage { w, h, data, id: 1 }
    }

    #[test]
    fn shrink_averages_the_covered_pixels() {
        // 4×4 in 2×2 blocks of one value each: each block becomes a pixel.
        let img = image(4, 4, |x, y| {
            let v = [10, 50, 90, 200][((y / 2) * 2 + x / 2) as usize];
            [v, v, v, 255]
        });
        let s = shrink(&img, 2, 9);
        assert_eq!((s.w, s.h, s.id), (2, 2, 9));
        let px: Vec<u8> = s.data.chunks(4).map(|p| p[0]).collect();
        assert_eq!(px, [10, 50, 90, 200]);
        assert!(s.data.chunks(4).all(|p| p[3] == 255));
        // Fractional coverage: 0, 90, 180 into two pixels → 30 and 150.
        let row = image(3, 3, |x, _| {
            let v = [0, 90, 180][x as usize];
            [v, 0, 0, 255]
        });
        let s = shrink(&row, 2, 2);
        assert_eq!((s.w, s.h), (2, 2));
        assert_eq!((s.data[0], s.data[4]), (30, 150));
        // A checkerboard averages to grey, not to every other pixel.
        let checker = image(300, 300, |x, y| {
            let v = if (x + y) % 2 == 0 { 0 } else { 254 };
            [v, v, v, 255]
        });
        let s = shrink(&checker, 92, 3);
        assert_eq!((s.w, s.h), (92, 92));
        assert!(
            s.data.chunks(4).all(|p| (120..=134).contains(&p[0])),
            "grey"
        );
    }

    #[test]
    fn shrink_keeps_the_shape_and_copies_what_fits() {
        let wide = image(300, 150, |_, _| [1, 2, 3, 255]);
        let s = shrink(&wide, 92, 5);
        assert_eq!((s.w, s.h), (92, 46));
        assert!(s.data.chunks(4).all(|p| p == [1, 2, 3, 255]));
        let tall = image(100, 400, |_, _| [0, 0, 0, 255]);
        assert_eq!((shrink(&tall, 92, 5).w, shrink(&tall, 92, 5).h), (23, 92));
        let small = image(64, 64, |x, _| [x as u8, 0, 0, 255]);
        let s = shrink(&small, 92, 6);
        assert_eq!((s.w, s.h, s.id), (64, 64, 6));
        assert_eq!(s.data, small.data);
        let broken = PixelImage {
            w: 10,
            h: 10,
            data: vec![0; 12],
            id: 1,
        };
        assert_eq!(shrink(&broken, 92, 4).w, 0);
    }

    #[test]
    fn texts_exist_in_both_languages() {
        assert_eq!(text_in(Lang::En, "mini_player.title"), "Mini player");
        assert_eq!(text_in(Lang::Tr, "mini_player.title"), "Mini oynatıcı");
        assert_eq!(text_in(Lang::En, "menu.view.mini_player"), "&Mini player");
        assert_eq!(text_in(Lang::Tr, "menu.view.mini_player"), "&Mini oynatıcı");
    }
}
