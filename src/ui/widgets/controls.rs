//! Dialog controls (§7.3 "Push button", "Checkbox", "Text edit"): drawn with the
//! theme tokens; text input itself is a native EDIT placed inside an edit frame.

use crate::geom::Rect;
use crate::sys::d2d::{Align, Gfx};
use crate::ui::draw::{font, Ctx, W_REGULAR};
use crate::ui::icons;

/// Push button height (96 DPI).
pub const BUTTON_H: i32 = 23;
/// Minimum push button width (96 DPI).
pub const BUTTON_MIN_W: i32 = 75;
/// Horizontal text padding inside a push button (96 DPI).
pub const BUTTON_PAD: i32 = 12;
/// Gap between buttons in a row (96 DPI).
pub const BUTTON_GAP: i32 = 6;
/// Native text edit height including its 1 px frame (96 DPI).
pub const EDIT_H: i32 = 22;
/// Checkbox row height (96 DPI).
pub const CHECK_ROW: i32 = 22;
/// Checkbox square (96 DPI).
pub const CHECK_BOX: i32 = 13;

/// Visual state of a push button.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ButtonLook {
    pub hover: bool,
    pub pressed: bool,
    pub focused: bool,
    /// The dialog's default button (Enter): `accent` border.
    pub default: bool,
    pub disabled: bool,
}

/// Width of a push button for `label`: text + 12 px padding each side, at least 75.
pub fn button_width(gfx: &Gfx, label: &str, scale: f32) -> i32 {
    let text = gfx.measure(label, font(scale, W_REGULAR)).ceil() as i32;
    (text + 2 * crate::geom::px(BUTTON_PAD, scale)).max(crate::geom::px(BUTTON_MIN_W, scale))
}

/// Lays out buttons right-aligned in `row` (right to left order is reversed so
/// `labels[0]` is leftmost). Returns one rectangle per label.
pub fn button_row(gfx: &Gfx, labels: &[&str], row: Rect, scale: f32) -> Vec<Rect> {
    let gap = crate::geom::px(BUTTON_GAP, scale);
    let widths: Vec<i32> = labels.iter().map(|l| button_width(gfx, l, scale)).collect();
    let total: i32 = widths.iter().sum::<i32>() + gap * (widths.len().saturating_sub(1) as i32);
    let mut x = row.right() - total;
    widths
        .into_iter()
        .map(|w| {
            let r = Rect::new(x, row.y, w, row.h);
            x += w + gap;
            r
        })
        .collect()
}

pub fn draw_button(cx: &Ctx, r: Rect, label: &str, look: ButtonLook) {
    let t = cx.t;
    let (bg, border) = if look.disabled {
        (t.control_bg, t.control_border)
    } else if look.pressed {
        (t.pressed, t.pressed_border)
    } else if look.hover {
        (t.control_hover_bg, t.control_hover_border)
    } else {
        (t.control_bg, t.control_border)
    };
    cx.c.fill(r, bg);
    let border = if look.default && !look.disabled && !look.pressed && !look.hover {
        t.accent
    } else {
        border
    };
    cx.c.frame(r, border, 1);
    let color = if look.disabled {
        t.text_disabled
    } else {
        t.text
    };
    let style = cx.style(color).align(Align::Center);
    cx.c.text(label, r, &style);
    if look.focused && !look.disabled {
        let inset = cx.px(3);
        cx.c.dotted_frame(r.inset(inset, inset, inset, inset), t.text);
    }
}

/// Visual state of a checkbox row.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct CheckLook {
    pub checked: bool,
    pub hover: bool,
    pub focused: bool,
    pub disabled: bool,
}

/// Checkbox in a 22 px row: 13×13 box at the left, label 6 px to its right.
/// Returns the clickable rectangle (box + label).
pub fn draw_checkbox(cx: &Ctx, row: Rect, label: &str, look: CheckLook) -> Rect {
    let t = cx.t;
    let bs = cx.px(CHECK_BOX);
    let b = Rect::new(row.x, row.y + (row.h - bs) / 2, bs, bs);
    if look.checked {
        cx.c.fill(
            b,
            if look.disabled {
                t.text_disabled
            } else {
                t.accent
            },
        );
        cx.icon_at(icons::CHECKBOX_TICK, b.x, b.y, t.checkbox_tick);
    } else {
        cx.c.fill(b, t.surface);
        let border = if look.hover && !look.disabled {
            t.accent
        } else if look.disabled {
            t.text_disabled
        } else {
            t.checkbox_border
        };
        cx.c.frame(b, border, 1);
    }
    let gap = cx.px(6);
    let tw = cx.measure(label, W_REGULAR);
    let lr = Rect::new(b.right() + gap, row.y, tw + cx.px(2), row.h);
    let color = if look.disabled {
        t.text_disabled
    } else {
        t.text
    };
    cx.text(label, lr, color);
    if look.focused {
        let fh = cx.px(18).min(row.h);
        let fr = Rect::new(lr.x - cx.px(2), lr.y + (lr.h - fh) / 2, lr.w + cx.px(2), fh);
        cx.c.dotted_frame(fr, t.text);
    }
    Rect::new(row.x, row.y, lr.right() - row.x, row.h)
}

/// Visual state of a combo box.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ComboLook {
    pub hover: bool,
    /// Its list is open (drawn like hover).
    pub open: bool,
    /// Keyboard focus: `accent` border (§7.6 "Combo").
    pub focused: bool,
    pub disabled: bool,
}

/// Combo box (§7.3 "Order combo": text inset 6, arrow 16×16 at right 3 / top 3,
/// 1 px border; §7.6: `control`, hover / open `control.hover`, focus border
/// `accent`). Disabled: `control` colours with `text.disabled` / `icon.disabled`.
pub fn draw_combo(cx: &Ctx, r: Rect, text: &str, look: ComboLook) {
    let t = cx.t;
    let (bg, mut border) = if !look.disabled && (look.hover || look.open) {
        (t.control_hover_bg, t.control_hover_border)
    } else {
        (t.control_bg, t.control_border)
    };
    if look.focused && !look.disabled {
        border = t.accent;
    }
    cx.c.fill(r, bg);
    cx.c.frame(r, border, 1);
    let arrow = cx.px(16);
    let ax = r.right() - cx.px(3) - arrow;
    let ay = r.y + cx.px(3);
    let text_r = Rect::new(r.x + cx.px(6), r.y, (ax - r.x - cx.px(6)).max(0), r.h);
    let (text_c, icon_c) = if look.disabled {
        (t.text_disabled, t.icon_disabled)
    } else {
        (t.text, t.icon)
    };
    cx.text(text, text_r, text_c);
    cx.icon_at(icons::CHEVRON_DOWN, ax, ay, icon_c);
}

/// The 1 px frame around a native EDIT (`control` border, `accent` when focused)
/// and its background. Returns the inner rectangle the EDIT occupies.
pub fn draw_edit_frame(cx: &Ctx, r: Rect, focused: bool) -> Rect {
    frame_with(cx, r, focused, cx.t.control_bg)
}

/// A search box frame (§7.1: `control.bg`, dark `#222327`).
pub fn draw_search_frame(cx: &Ctx, r: Rect, focused: bool) -> Rect {
    frame_with(cx, r, focused, cx.t.search_bg)
}

fn frame_with(cx: &Ctx, r: Rect, focused: bool, bg: crate::geom::Color) -> Rect {
    let t = cx.t;
    cx.c.fill(r, bg);
    cx.c.frame(r, if focused { t.accent } else { t.control_border }, 1);
    edit_inner(r)
}

/// Inside of an edit frame (1 px border).
pub fn edit_inner(r: Rect) -> Rect {
    r.inset(1, 1, 1, 1)
}

/// The native EDIT child sits inside the frame, sized to one text line and
/// centred vertically (a single-line EDIT draws its text at the top).
pub fn edit_child_rect(frame: Rect, scale: f32) -> Rect {
    let inner = edit_inner(frame);
    let font_px = (crate::ui::draw::BASE_PX * scale).round() as i32;
    let h = ((font_px as f32 * 1.4).round() as i32 + 2).min(inner.h);
    let pad = crate::geom::px(4, scale);
    Rect::new(
        inner.x + pad,
        inner.y + (inner.h - h) / 2,
        (inner.w - 2 * pad).max(0),
        h,
    )
}

/// A one-line native EDIT centred vertically in `area`, full width (the
/// layout B search box, where the magnifier sets the left edge).
pub fn edit_line_rect(area: Rect, scale: f32) -> Rect {
    let font_px = (crate::ui::draw::BASE_PX * scale).round() as i32;
    let h = ((font_px as f32 * 1.4).round() as i32 + 2).min(area.h);
    Rect::new(area.x, area.y + (area.h - h) / 2, area.w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_child_is_centred_inside_the_frame() {
        let f = Rect::new(10, 10, 200, 22);
        let r = edit_child_rect(f, 1.0);
        assert!(r.y >= 11 && r.bottom() <= 31);
        let (top, bottom) = (r.y - 11, 31 - r.bottom());
        assert!((top - bottom).abs() <= 1, "{top} {bottom}");
        assert_eq!(r.x, 15);
    }
}
