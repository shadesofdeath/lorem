//! Small geometry and colour types shared by the UI and the `sys` wrappers.

/// Integer rectangle in physical pixels (x, y = top-left; w, h = size).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const ZERO: Rect = Rect {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };

    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub const fn right(&self) -> i32 {
        self.x + self.w
    }

    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// Shrinks the rectangle by the given padding (top, right, bottom, left).
    pub fn inset(&self, top: i32, right: i32, bottom: i32, left: i32) -> Rect {
        Rect {
            x: self.x + left,
            y: self.y + top,
            w: (self.w - left - right).max(0),
            h: (self.h - top - bottom).max(0),
        }
    }

    pub fn inset_all(&self, d: i32) -> Rect {
        self.inset(d, d, d, d)
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let x1 = self.x.max(o.x);
        let y1 = self.y.max(o.y);
        let x2 = self.right().min(o.right());
        let y2 = self.bottom().min(o.bottom());
        if x2 <= x1 || y2 <= y1 {
            Rect::ZERO
        } else {
            Rect::new(x1, y1, x2 - x1, y2 - y1)
        }
    }

    pub fn intersects(&self, o: &Rect) -> bool {
        !self.intersect(o).is_empty()
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        let x1 = self.x.min(o.x);
        let y1 = self.y.min(o.y);
        let x2 = self.right().max(o.right());
        let y2 = self.bottom().max(o.bottom());
        Rect::new(x1, y1, x2 - x1, y2 - y1)
    }

    pub fn offset(&self, dx: i32, dy: i32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }

    /// Centre a `w`×`h` box inside this rectangle (integer, floor).
    pub fn center_box(&self, w: i32, h: i32) -> Rect {
        Rect::new(self.x + (self.w - w) / 2, self.y + (self.h - h) / 2, w, h)
    }
}

/// sRGB colour with straight alpha.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Color = Color {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    pub const BLACK: Color = Color::hex(0x000000);
    pub const WHITE: Color = Color::hex(0xFFFFFF);

    /// Opaque colour from `0xRRGGBB`.
    pub const fn hex(v: u32) -> Color {
        Color {
            r: ((v >> 16) & 0xFF) as u8,
            g: ((v >> 8) & 0xFF) as u8,
            b: (v & 0xFF) as u8,
            a: 0xFF,
        }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 0xFF }
    }

    pub fn is_transparent(&self) -> bool {
        self.a == 0
    }

    /// `0xRRGGBB` value (alpha dropped).
    pub const fn to_rgb(&self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Mix `self` over `base` with weight `t` (0..=1) — used only for derived values
    /// that the design spec defines as mixes (e.g. dark selection = accent 24 % + surface).
    pub fn mix(&self, base: Color, t: f32) -> Color {
        let m = |a: u8, b: u8| -> u8 {
            let v = (a as f32) * t + (b as f32) * (1.0 - t);
            v.round().clamp(0.0, 255.0) as u8
        };
        Color::rgb(m(self.r, base.r), m(self.g, base.g), m(self.b, base.b))
    }

    /// WCAG relative luminance.
    pub fn luminance(&self) -> f32 {
        fn ch(c: u8) -> f32 {
            let c = c as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * ch(self.r) + 0.7152 * ch(self.g) + 0.0722 * ch(self.b)
    }

    /// WCAG contrast ratio between two colours.
    pub fn contrast(&self, other: Color) -> f32 {
        let a = self.luminance();
        let b = other.luminance();
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }
}

/// Scale helper: multiply a 96-DPI design value by the DPI scale and round to whole pixels.
#[inline]
pub fn px(v: i32, scale: f32) -> i32 {
    ((v as f32) * scale).round() as i32
}

/// Same for fractional design values.
#[inline]
pub fn pxf(v: f32, scale: f32) -> i32 {
    (v * scale).round() as i32
}

/// Whether there are `rects` and each lies wholly inside one of `areas` (empty
/// areas hold nothing).
pub fn all_within(rects: &[Rect], areas: &[Rect]) -> bool {
    !rects.is_empty()
        && rects
            .iter()
            .all(|r| areas.iter().any(|a| !a.is_empty() && a.intersect(r) == *r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rects_within_areas() {
        let areas = [Rect::new(0, 0, 100, 100), Rect::new(200, 0, 50, 50)];
        assert!(all_within(&[Rect::new(10, 10, 20, 20)], &areas));
        assert!(all_within(
            &[Rect::new(0, 0, 100, 100), Rect::new(210, 10, 5, 5)],
            &areas
        ));
        // Across two areas, outside, or nothing at all.
        assert!(!all_within(&[Rect::new(90, 0, 120, 10)], &areas));
        assert!(!all_within(
            &[Rect::new(10, 10, 20, 20), Rect::new(150, 0, 5, 5)],
            &areas
        ));
        assert!(!all_within(&[], &areas));
        assert!(!all_within(&[Rect::new(0, 0, 0, 0)], &[Rect::ZERO]));
    }

    #[test]
    fn rect_basics() {
        let r = Rect::new(10, 20, 100, 50);
        assert_eq!(r.right(), 110);
        assert_eq!(r.bottom(), 70);
        assert!(r.contains(10, 20));
        assert!(!r.contains(110, 20));
        assert_eq!(r.inset(1, 2, 3, 4), Rect::new(14, 21, 94, 46));
        assert_eq!(
            r.intersect(&Rect::new(50, 0, 100, 30)),
            Rect::new(50, 20, 60, 10)
        );
        assert!(r.intersect(&Rect::new(200, 0, 5, 5)).is_empty());
        assert_eq!(r.center_box(20, 10), Rect::new(50, 40, 20, 10));
    }

    #[test]
    fn color_hex_and_contrast() {
        let c = Color::hex(0x0078D7);
        assert_eq!((c.r, c.g, c.b, c.a), (0x00, 0x78, 0xD7, 0xFF));
        assert_eq!(c.to_rgb(), 0x0078D7);
        let ratio = Color::BLACK.contrast(Color::WHITE);
        assert!((ratio - 21.0).abs() < 0.01);
        // dark selection token: accent 24 % over surface
        let sel = Color::hex(0x4DB6AC).mix(Color::hex(0x1A1B1E), 0.24);
        assert_eq!(sel.to_rgb(), 0x264040);
    }

    #[test]
    fn scaling() {
        assert_eq!(px(24, 1.25), 30);
        assert_eq!(px(17, 1.5), 26);
        assert_eq!(pxf(0.5, 2.0), 1);
    }
}
