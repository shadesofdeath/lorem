//! Paint context: canvas + tokens + scale, with small helpers shared by widgets.

use super::tokens::Tokens;
use crate::geom::{px, Color, Rect};
use crate::sys::d2d::{Align, Canvas, Font, Shape, TextStyle};

pub const W_REGULAR: u16 = 400;
pub const W_SEMIBOLD: u16 = 600;
/// Base UI font size at 96 DPI (§7.2: 9 pt = 12 px).
pub const BASE_PX: f32 = 12.0;
/// Corner radius of push buttons, combos, edit frames and hover / pressed
/// backgrounds of toolbar and menu bar items (96 DPI; Faz 18).
pub const CONTROL_RADIUS: i32 = 4;

pub struct Ctx<'a, 'b> {
    pub c: &'a Canvas<'b>,
    pub t: &'a Tokens,
    pub s: f32,
}

impl<'a, 'b> Ctx<'a, 'b> {
    pub fn new(c: &'a Canvas<'b>, t: &'a Tokens, s: f32) -> Ctx<'a, 'b> {
        Ctx { c, t, s }
    }

    pub fn px(&self, v: i32) -> i32 {
        px(v, self.s)
    }

    pub fn font(&self, weight: u16) -> Font {
        font(self.s, weight)
    }

    pub fn style(&self, color: Color) -> TextStyle {
        TextStyle::new(self.font(W_REGULAR), color)
    }

    pub fn style_w(&self, color: Color, weight: u16) -> TextStyle {
        TextStyle::new(self.font(weight), color)
    }

    pub fn text(&self, s: &str, r: Rect, color: Color) {
        self.c.text(s, r, &self.style(color));
    }

    pub fn text_right(&self, s: &str, r: Rect, color: Color) {
        self.c.text(s, r, &self.style(color).align(Align::Right));
    }

    pub fn measure(&self, s: &str, weight: u16) -> i32 {
        self.c.measure(s, self.font(weight)).ceil() as i32
    }

    /// Draws a 16×16 design-grid icon centred in `r`.
    pub fn icon(&self, shapes: &[Shape], r: Rect, color: Color) {
        let size = self.px(16);
        let x = r.x + (r.w - size) / 2;
        let y = r.y + (r.h - size) / 2;
        self.c.shapes(shapes, x as f32, y as f32, self.s, color);
    }

    /// Icon drawn with its 16×16 box at an exact position.
    pub fn icon_at(&self, shapes: &[Shape], x: i32, y: i32, color: Color) {
        self.c.shapes(shapes, x as f32, y as f32, self.s, color);
    }

    /// [`CONTROL_RADIUS`] in whole device pixels.
    pub fn radius(&self) -> f32 {
        self.px(CONTROL_RADIUS) as f32
    }

    /// Fills `r` with its corners rounded to `radius` device pixels.
    pub fn fill_round(&self, r: Rect, radius: f32, color: Color) {
        fill_round(self.c, r, radius, color);
    }

    /// Fills `r` as a pill: the short side's ends are half circles (slider
    /// tracks).
    pub fn fill_pill(&self, r: Rect, color: Color) {
        fill_round(self.c, r, r.w.min(r.h) as f32 / 2.0, color);
    }

    /// A rounded box: `fill` inside a 1 px `border` (both opaque).
    pub fn round_box(&self, r: Rect, radius: f32, fill: Color, border: Color) {
        if border != fill {
            fill_round(self.c, r, radius, border);
            fill_round(self.c, r.inset_all(1), (radius - 1.0).max(0.0), fill);
        } else {
            fill_round(self.c, r, radius, fill);
        }
    }

    /// A 1 px rounded outline drawn inside `r` over whatever is below it
    /// (focus rings).
    pub fn round_frame(&self, r: Rect, radius: f32, color: Color) {
        round_frame(self.c, r, radius, color);
    }

    /// A filled disc (`d` device pixels across) centred on (`x`, `y`).
    pub fn disc(&self, x: f32, y: f32, d: f32, color: Color) {
        let disc = Shape::Circle {
            cx: x,
            cy: y,
            r: d / 2.0,
            stroke: 0.0,
        };
        self.c.shapes(&[disc], 0.0, 0.0, 1.0, color);
    }

    /// A 1 px ring whose outer edge is `d` device pixels across.
    pub fn ring(&self, x: f32, y: f32, d: f32, color: Color) {
        let ring = Shape::Circle {
            cx: x,
            cy: y,
            r: d / 2.0 - 0.5,
            stroke: 1.0,
        };
        self.c.shapes(&[ring], 0.0, 0.0, 1.0, color);
    }
}

/// The radius actually used for `r`: at most half its shorter side; below
/// 1 px the corners stay square.
fn fit_radius(r: Rect, radius: f32) -> f32 {
    let rad = radius.min(r.w as f32 / 2.0).min(r.h as f32 / 2.0);
    if rad < 1.0 {
        0.0
    } else {
        rad
    }
}

/// Rounded fill: the straight parts are aliased rectangles (crisp edges), the
/// corners antialiased discs drawn first so the rectangles cover their inner
/// edges.
fn fill_round(c: &Canvas, r: Rect, radius: f32, color: Color) {
    if r.is_empty() || color.is_transparent() {
        return;
    }
    let rad = fit_radius(r, radius);
    if rad == 0.0 {
        c.fill(r, color);
        return;
    }
    let k = rad.ceil() as i32;
    let (l, t) = (r.x as f32 + rad, r.y as f32 + rad);
    let (rt, b) = (r.right() as f32 - rad, r.bottom() as f32 - rad);
    let disc = |cx: f32, cy: f32| Shape::Circle {
        cx,
        cy,
        r: rad,
        stroke: 0.0,
    };
    c.shapes(
        &[disc(l, t), disc(rt, t), disc(l, b), disc(rt, b)],
        0.0,
        0.0,
        1.0,
        color,
    );
    c.fill(Rect::new(r.x + k, r.y, r.w - 2 * k, r.h), color);
    c.fill(Rect::new(r.x, r.y + k, k, r.h - 2 * k), color);
    c.fill(Rect::new(r.right() - k, r.y + k, k, r.h - 2 * k), color);
}

/// Rounded 1 px outline: crisp straight lines, each corner a 1 px arc clipped
/// to its corner square.
fn round_frame(c: &Canvas, r: Rect, radius: f32, color: Color) {
    if r.w < 2 || r.h < 2 || color.is_transparent() {
        return;
    }
    let rad = fit_radius(r, radius);
    if rad == 0.0 {
        c.frame(r, color, 1);
        return;
    }
    let k = rad.ceil() as i32;
    c.hline(r.x + k, r.y, r.w - 2 * k, color);
    c.hline(r.x + k, r.bottom() - 1, r.w - 2 * k, color);
    c.vline(r.x, r.y + k, r.h - 2 * k, color);
    c.vline(r.right() - 1, r.y + k, r.h - 2 * k, color);
    let corners = [
        (r.x, r.y, r.x as f32 + rad, r.y as f32 + rad),
        (r.right() - k, r.y, r.right() as f32 - rad, r.y as f32 + rad),
        (
            r.x,
            r.bottom() - k,
            r.x as f32 + rad,
            r.bottom() as f32 - rad,
        ),
        (
            r.right() - k,
            r.bottom() - k,
            r.right() as f32 - rad,
            r.bottom() as f32 - rad,
        ),
    ];
    for (x, y, cx, cy) in corners {
        c.push_clip(Rect::new(x, y, k, k));
        let arc = Shape::Circle {
            cx,
            cy,
            r: rad - 0.5,
            stroke: 1.0,
        };
        c.shapes(&[arc], 0.0, 0.0, 1.0, color);
        c.pop_clip();
    }
}

/// The interface font at DPI scale `scale`: 12 px (§7.2) times the interface
/// font size of Preferences › Colors and Fonts (Faz 42; exactly 12 px × scale
/// at 100 %), in the interface family.
pub fn font(scale: f32, weight: u16) -> Font {
    let k = crate::sys::fonts::ui_scale();
    if k == 1.0 {
        Font::new(BASE_PX * scale, weight)
    } else {
        Font::new(BASE_PX * scale * k, weight)
    }
}

/// The playlist rows' font (Faz 42): the interface font unless the playlist
/// has a family or size of its own.
pub fn list_font(scale: f32, weight: u16) -> Font {
    let k = crate::sys::fonts::playlist_factor();
    let size = if k == 1.0 {
        BASE_PX * scale
    } else {
        BASE_PX * scale * k
    };
    Font::new(size, weight).with_role(crate::sys::fonts::FontRole::Playlist)
}
