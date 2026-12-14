//! Dialog controls (§7.3 "Push button", "Checkbox", "Text edit", "Slider"):
//! drawn with the theme tokens; text input itself is a native EDIT placed
//! inside an edit frame.
//!
//! Faz 18: push buttons, combos and edit frames have 4 px corners, checkboxes
//! 3 px; keyboard focus is a 1 px `accent` ring; sliders have a fully rounded
//! 4 px track and a round thumb (a disc with an accent dot that grows on hover
//! and shrinks while dragged).

use crate::geom::{px, Rect};
use crate::sys::d2d::{Align, Gfx};
use crate::ui::draw::{font, Ctx, W_REGULAR};
use crate::ui::icons;
use crate::ui::layout::{slider_parts, SliderParts};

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
/// Checkbox corner radius (96 DPI).
const CHECK_RADIUS: i32 = 3;
/// The slider thumb's accent dot: normal, hovered, dragged (96 DPI).
const DOT: i32 = 8;
const DOT_HOVER: i32 = 10;
const DOT_DRAG: i32 = 6;
/// The slider focus ring lies this far outside the thumb (96 DPI).
const FOCUS_GAP: i32 = 2;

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
    let border = if look.default && !look.disabled && !look.pressed && !look.hover {
        t.accent
    } else {
        border
    };
    let rad = cx.radius();
    cx.round_box(r, rad, bg, border);
    let color = if look.disabled {
        t.text_disabled
    } else {
        t.text
    };
    let style = cx.style(color).align(Align::Center);
    cx.c.text(label, r, &style);
    if look.focused && !look.disabled {
        draw_focus_ring(cx, r.inset_all(cx.px(2)), rad - cx.px(2) as f32);
    }
}

/// Keyboard focus: a 1 px `accent` ring (§7.1 `focus`), rounded like the
/// control inside it.
pub fn draw_focus_ring(cx: &Ctx, r: Rect, radius: f32) {
    cx.round_frame(r, radius.max(0.0), cx.t.accent);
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
    let rad = cx.px(CHECK_RADIUS) as f32;
    if look.checked {
        let fill = if look.disabled {
            t.text_disabled
        } else {
            t.accent
        };
        cx.fill_round(b, rad, fill);
        cx.icon_at(icons::CHECKBOX_TICK, b.x, b.y, t.checkbox_tick);
    } else {
        let border = if look.hover && !look.disabled {
            t.accent
        } else if look.disabled {
            t.text_disabled
        } else {
            t.checkbox_border
        };
        cx.round_box(b, rad, t.surface, border);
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
        let fr = Rect::new(lr.x - cx.px(3), lr.y + (lr.h - fh) / 2, lr.w + cx.px(4), fh);
        draw_focus_ring(cx, fr, rad);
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
    cx.round_box(r, cx.radius(), bg, border);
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
    let border = if focused { t.accent } else { t.control_border };
    cx.round_box(r, cx.radius(), bg, border);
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
    let font_px = crate::sys::fonts::ui_px((crate::ui::draw::BASE_PX * scale).round() as i32);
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
    let font_px = crate::sys::fonts::ui_px((crate::ui::draw::BASE_PX * scale).round() as i32);
    let h = ((font_px as f32 * 1.4).round() as i32 + 2).min(area.h);
    Rect::new(area.x, area.y + (area.h - h) / 2, area.w, h)
}

/// Visual state of a slider thumb.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum ThumbState {
    #[default]
    Normal,
    Hover,
    Drag,
    Disabled,
}

/// Visual state of a slider (§7.3 "Slider", §7.6 "Slider başparmağı").
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SliderLook {
    pub thumb: ThumbState,
    /// Keyboard focus: a 1 px `accent` ring 2 px outside the thumb (the gap
    /// is cleared to `chrome.bg`).
    pub focused: bool,
    /// A disabled slider shows no thumb (the seekbar while stopped or on a
    /// stream); otherwise a `slider.disabled` dot marks the value.
    pub hide_disabled_thumb: bool,
}

/// A horizontal slider in its hit area (toolbar seekbar and volume,
/// Preferences, Playback speed): the track, the fill up to the value when
/// enabled, and the round thumb. The geometry is [`slider_parts`].
pub fn draw_slider(cx: &Ctx, hit: Rect, frac: f32, look: SliderLook) {
    let p = slider_parts(hit, frac, cx.s);
    draw_slider_parts(cx, &p, look);
}

/// Draws slider parts of either orientation: a fully rounded track
/// (`slider.track`), the fill in `accent` (none when disabled) and the thumb
/// on the knob square: a disc (`slider.thumb` with a 1 px
/// `slider.thumb.border`) carrying an accent dot of 8 px, 10 px on hover and
/// 6 px while dragged (`accent`, `accent.hover`, `accent.pressed`).
pub fn draw_slider_parts(cx: &Ctx, p: &SliderParts, look: SliderLook) {
    draw_slider_band(cx, p, look, None);
}

/// [`draw_slider_parts`] with a `band` (a pill and its colour) drawn over the
/// track and under the fill: the seekbar's A-B loop span (Faz 43).
pub fn draw_slider_band(
    cx: &Ctx,
    p: &SliderParts,
    look: SliderLook,
    band: Option<(Rect, crate::geom::Color)>,
) {
    let t = cx.t;
    let disabled = look.thumb == ThumbState::Disabled;
    cx.fill_pill(p.track, t.slider_track);
    if let Some((r, color)) = band.filter(|_| !disabled) {
        cx.fill_pill(r, color);
    }
    if !disabled && !p.fill.is_empty() {
        cx.fill_pill(p.fill, t.slider_fill);
    }
    if disabled && look.hide_disabled_thumb {
        return;
    }
    // The thumb's centre: on the track's axis, at the knob's middle along it.
    let horizontal = p.track.w >= p.track.h;
    let (x, y) = if horizontal {
        (
            p.knob.x as f32 + p.knob.w as f32 / 2.0,
            p.track.y as f32 + p.track.h as f32 / 2.0,
        )
    } else {
        (
            p.track.x as f32 + p.track.w as f32 / 2.0,
            p.knob.y as f32 + p.knob.h as f32 / 2.0,
        )
    };
    let d = p.knob.w.min(p.knob.h) as f32;
    let focused = look.focused && !disabled;
    let ring = d + 2.0 * (cx.px(FOCUS_GAP) + 1) as f32;
    if focused {
        // The gap inside the focus ring is cleared (sliders sit on
        // `chrome.bg`), so the track does not run through it.
        cx.disc(x, y, ring - 2.0, t.chrome_bg);
    }
    if t.slider_thumb_border != t.slider_thumb {
        cx.disc(x, y, d, t.slider_thumb_border);
        cx.disc(x, y, d - 2.0, t.slider_thumb);
    } else {
        cx.disc(x, y, d, t.slider_thumb);
    }
    let (dot, color) = match look.thumb {
        ThumbState::Normal => (DOT, t.accent),
        ThumbState::Hover => (DOT_HOVER, t.accent_hover),
        ThumbState::Drag => (DOT_DRAG, t.accent_pressed),
        ThumbState::Disabled => (DOT, t.slider_disabled),
    };
    cx.disc(x, y, px(dot, cx.s) as f32, color);
    if focused {
        cx.ring(x, y, ring, t.accent);
    }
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
