//! Menu bar (§7.3: 20 px, item padding 0 7, 1 px border on hover/press, left gap 2).

use crate::geom::{px, Rect};
use crate::ui::draw::Ctx;
use crate::ui::layout::m;

/// Top-level menus: label and the UTF-16 index of the mnemonic character.
pub const MENUS: [(&str, u32); 6] = [
    ("File", 0),
    ("Edit", 0),
    ("View", 0),
    ("Playback", 0),
    ("Library", 0),
    ("Help", 0),
];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ItemState {
    Normal,
    Hover,
    Open,
}

/// Item rectangles; `measure` returns the text width in pixels.
pub fn item_rects(
    bar: Rect,
    scale: f32,
    labels: &[&str],
    measure: &dyn Fn(&str) -> f32,
) -> Vec<Rect> {
    let pad = px(m::MENU_ITEM_PAD_X, scale);
    let mut x = bar.x + px(m::MENUBAR_LEFT, scale);
    labels
        .iter()
        .map(|l| {
            let w = measure(l).ceil() as i32 + 2 * pad;
            let r = Rect::new(x, bar.y, w, bar.h);
            x += w;
            r
        })
        .collect()
}

pub fn draw(
    cx: &Ctx,
    bar: Rect,
    items: &[Rect],
    labels: &[(String, u32)],
    state: &dyn Fn(usize) -> ItemState,
    mnemonics: bool,
) {
    let t = cx.t;
    cx.c.fill(bar, t.menubar_bg);
    for (i, (r, (label, mn))) in items.iter().zip(labels.iter()).enumerate() {
        match state(i) {
            ItemState::Normal => {}
            ItemState::Hover => {
                cx.c.fill(*r, t.hover_chrome);
                cx.c.frame(*r, t.hover_chrome_border, 1);
            }
            ItemState::Open => {
                cx.c.fill(*r, t.pressed);
                cx.c.frame(*r, t.pressed_border, 1);
            }
        }
        let style = cx
            .style(t.text)
            .align(crate::sys::d2d::Align::Center)
            .underline(if mnemonics { Some(*mn) } else { None });
        cx.c.text(label, *r, &style);
    }
}
