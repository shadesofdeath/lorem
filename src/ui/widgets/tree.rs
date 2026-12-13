//! Library tree of layout B (§7.5 "Ağaç (B)"): the visible rows of a
//! [`Tree`] with arrows, labels and counts/years, plus selection, focus, hover
//! and the "No matches" line.

use crate::geom::Rect;
use crate::library::tree::{Arrow, Tree};
use crate::ui::draw::Ctx;
use crate::ui::icons;

pub const ROW_H: i32 = 20;
/// Indent: 4 + level × 14.
const INDENT: i32 = 4;
const LEVEL: i32 = 14;
/// Arrow area 16×20.
const ARROW_W: i32 = 16;
/// Gap left of the count/year, right padding.
const DETAIL_GAP: i32 = 8;
const PAD_RIGHT: i32 = 8;
/// "No matches" padding: top, right, bottom, left.
const EMPTY_PAD: (i32, i32, i32, i32) = (6, 10, 6, 34);

/// What to draw.
pub struct TreeView<'a> {
    pub tree: &'a Tree,
    /// Physical pixels scrolled.
    pub scroll_y: i32,
    pub hover: Option<usize>,
    /// The tree has the keyboard focus.
    pub focused: bool,
}

/// Height of all rows (physical pixels).
pub fn content_height(tree: &Tree, s: f32) -> i32 {
    tree.row_count() as i32 * crate::geom::px(ROW_H, s)
}

/// Row under `y` (client coordinates).
pub fn row_at(area: Rect, tree: &Tree, scroll_y: i32, y: i32, s: f32) -> Option<usize> {
    if y < area.y || y >= area.bottom() {
        return None;
    }
    let i = ((y - area.y + scroll_y) / crate::geom::px(ROW_H, s)) as usize;
    (i < tree.row_count()).then_some(i)
}

/// Whether `x` is on the arrow of a row at `level`.
pub fn on_arrow(area: Rect, level: usize, x: i32, s: f32) -> bool {
    let ax = area.x + crate::geom::px(INDENT + level as i32 * LEVEL, s);
    x >= ax && x < ax + crate::geom::px(ARROW_W, s)
}

pub fn draw(cx: &Ctx, area: Rect, v: &TreeView) {
    let t = cx.t;
    cx.c.fill(area, t.surface);
    if v.tree.no_matches() {
        let (pt, pr, pb, pl) = EMPTY_PAD;
        let r = area.inset(cx.px(pt), cx.px(pr), cx.px(pb), cx.px(pl));
        cx.text(
            crate::t!("tree.no_matches"),
            Rect::new(r.x, r.y, r.w, cx.px(ROW_H)),
            t.text_secondary,
        );
        return;
    }
    let row_h = cx.px(ROW_H);
    if row_h <= 0 {
        return;
    }
    cx.c.push_clip(area);
    let first = (v.scroll_y / row_h).max(0) as usize;
    let mut y = area.y + first as i32 * row_h - v.scroll_y;
    let mut i = first;
    while y < area.bottom() {
        let Some(row) = v.tree.row(i) else {
            break;
        };
        let r = Rect::new(area.x, y, area.w, row_h);
        let active = row.selected && v.focused;
        let bg = if active {
            Some(t.selection)
        } else if row.selected {
            Some(t.selection_inactive)
        } else if v.hover == Some(i) {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            cx.c.fill(r, bg);
        }
        if active {
            let f = r.inset_all(1);
            if t.focus_dotted {
                cx.c.dotted_frame(f, t.focus_on_selection);
            } else {
                cx.c.frame(f, t.accent, 1);
            }
        }
        // Counts on the inactive selection use the text colour: `text.secondary`
        // there is under 4.5:1 in the dark theme.
        let (text, secondary) = if active {
            (t.selection_text, t.selection_text)
        } else if row.selected {
            (t.text, t.text)
        } else {
            (t.text, t.text_secondary)
        };
        let ax = area.x + cx.px(INDENT + row.level as i32 * LEVEL);
        let aw = cx.px(ARROW_W);
        let shape = match row.arrow {
            Arrow::Collapsed => Some(icons::CHEVRON_RIGHT),
            Arrow::Expanded => Some(icons::CHEVRON_DOWN),
            Arrow::None => None,
        };
        if let Some(shape) = shape {
            cx.icon(shape, Rect::new(ax, y, aw, row_h), secondary);
        }
        let label_x = ax + aw;
        let right = area.right() - cx.px(PAD_RIGHT);
        let mut label_right = right;
        if !row.detail.is_empty() {
            let dw = cx.measure(row.detail, crate::ui::draw::W_REGULAR);
            let dx = (right - dw).max(label_x);
            cx.text_right(row.detail, Rect::new(dx, y, right - dx, row_h), secondary);
            label_right = dx - cx.px(DETAIL_GAP);
        }
        if label_right > label_x {
            cx.text(
                row.label,
                Rect::new(label_x, y, label_right - label_x, row_h),
                text,
            );
        }
        y += row_h;
        i += 1;
    }
    cx.c.pop_clip();
}
