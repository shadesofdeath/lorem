//! Playlist tabs: A style (§7.4) and B style (§7.5).

use crate::geom::{px, Rect};
use crate::ui::draw::Ctx;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TabStyle {
    A,
    B,
}

/// Tab rectangles. A: 2 px left gap, padding 0 10, 1 px borders overlapping by 1 px;
/// the active tab is full height, inactive tabs are 21 px. B: padding 0 12, full height.
pub fn tab_rects(
    style: TabStyle,
    strip: Rect,
    scale: f32,
    labels: &[String],
    active: usize,
    measure: &dyn Fn(&str) -> f32,
) -> Vec<Rect> {
    let mut out = Vec::with_capacity(labels.len());
    match style {
        TabStyle::A => {
            let pad = px(10, scale);
            let inactive_h = px(21, scale);
            let mut x = strip.x + px(2, scale);
            for (i, l) in labels.iter().enumerate() {
                let w = measure(l).ceil() as i32 + 2 * pad + 2;
                let r = if i == active {
                    Rect::new(x, strip.y, w, strip.h)
                } else {
                    // Bottom aligned on the strip line (which stays visible below it).
                    Rect::new(x, strip.bottom() - 1 - inactive_h, w, inactive_h)
                };
                out.push(r);
                x += w - 1;
            }
        }
        TabStyle::B => {
            let pad = px(12, scale);
            let mut x = strip.x;
            for l in labels {
                let w = measure(l).ceil() as i32 + 2 * pad + 1;
                out.push(Rect::new(x, strip.y, w, strip.h));
                x += w;
            }
        }
    }
    out
}

pub fn draw(
    cx: &Ctx,
    style: TabStyle,
    strip: Rect,
    rects: &[Rect],
    labels: &[String],
    active: usize,
    hover: Option<usize>,
) {
    let t = cx.t;
    match style {
        TabStyle::A => {
            cx.c.fill(strip, t.chrome_bg);
            cx.c.hline(strip.x, strip.bottom() - 1, strip.w, t.line);
            // Inactive first, the active tab last so it covers its neighbours' borders.
            for (i, (r, l)) in rects.iter().zip(labels.iter()).enumerate() {
                if i == active {
                    continue;
                }
                let bg = if hover == Some(i) {
                    t.tab_hover
                } else {
                    t.chrome_bg
                };
                cx.c.fill(*r, bg);
                cx.c.hline(r.x, r.y, r.w, t.line);
                cx.c.vline(r.x, r.y, r.h, t.line);
                cx.c.vline(r.right() - 1, r.y, r.h, t.line);
                let text_r = Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 1);
                let color = if hover == Some(i) {
                    t.tab_hover_text
                } else {
                    t.text
                };
                cx.c.text(
                    l,
                    text_r,
                    &cx.style(color).align(crate::sys::d2d::Align::Center),
                );
            }
            if let (Some(r), Some(l)) = (rects.get(active), labels.get(active)) {
                cx.c.fill(*r, t.surface);
                cx.c.hline(r.x, r.y, r.w, t.line);
                cx.c.vline(r.x, r.y, r.h, t.line);
                cx.c.vline(r.right() - 1, r.y, r.h, t.line);
                let text_r = Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2);
                cx.c.text(
                    l,
                    text_r,
                    &cx.style(t.text).align(crate::sys::d2d::Align::Center),
                );
            }
        }
        TabStyle::B => {
            cx.c.fill(strip, t.chrome_bg);
            let top = cx.px(2);
            for (i, (r, l)) in rects.iter().zip(labels.iter()).enumerate() {
                let is_active = i == active;
                let is_hover = hover == Some(i) && !is_active;
                let bg = if is_active {
                    t.header_bg
                } else if is_hover {
                    t.tab_hover
                } else {
                    t.chrome_bg
                };
                cx.c.fill(*r, bg);
                if is_active {
                    cx.c.fill(Rect::new(r.x, r.y, r.w - 1, top), t.accent);
                }
                cx.c.vline(r.right() - 1, r.y, r.h, t.line);
                let color = if is_active || is_hover {
                    t.text
                } else {
                    t.text_secondary
                };
                let text_r = Rect::new(r.x, r.y + top, r.w - 1, r.h - top);
                cx.c.text(
                    l,
                    text_r,
                    &cx.style(color).align(crate::sys::d2d::Align::Center),
                );
            }
        }
    }
}
