//! Paint context: canvas + tokens + scale, with small helpers shared by widgets.

use super::tokens::Tokens;
use crate::geom::{px, Color, Rect};
use crate::sys::d2d::{Align, Canvas, Font, Shape, TextStyle};

pub const W_REGULAR: u16 = 400;
pub const W_SEMIBOLD: u16 = 600;
/// Base UI font size at 96 DPI (§7.2: 9 pt = 12 px).
pub const BASE_PX: f32 = 12.0;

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
}

pub fn font(scale: f32, weight: u16) -> Font {
    Font::new(BASE_PX * scale, weight)
}
