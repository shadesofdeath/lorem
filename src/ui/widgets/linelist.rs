//! A scrolling list of one-line rows for windows (Faz 23; also the organizer
//! preview and the statistics lists): a main text and a second text (right
//! aligned, or in a second column from `split`), one selected row with the
//! keyboard focus, hover, the mouse wheel, a scrollbar with a draggable thumb
//! and Up / Down / Page Up / Page Down / Home / End. It holds no data: the
//! owner gives the row count and, when painting, each visible row's texts.

use super::listview::{draw_scrollbar, thumb_rect, ScrollState};
use crate::geom::{px, Rect};
use crate::sys::d2d::Align;
use crate::ui::draw::Ctx;

/// Row height at 96 DPI.
pub const ROW_H: i32 = 20;
/// Scrollbar width at 96 DPI (as the playlist's).
const SCROLLBAR: i32 = crate::ui::layout_a::SCROLLBAR;
const TEXT_PAD: i32 = 6;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;

/// What a mouse press hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    /// A row (now selected).
    Row(usize),
    /// The scrollbar thumb (dragging until [`LineList::mouse_up`]).
    Thumb,
    /// The scrollbar track: scrolled by a page.
    Track,
    /// The list but no row (below the last one).
    Empty,
    Outside,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LineList {
    /// The whole list (frame, rows and scrollbar), client coordinates.
    pub rect: Rect,
    pub len: usize,
    pub selected: Option<usize>,
    pub hover: Option<usize>,
    /// Pixels scrolled from the top.
    pub scroll_y: i64,
    pub sb_state: ScrollState,
    /// The second text's column starts at this fraction of the row width;
    /// `None`: it is right aligned after the main text.
    pub split: Option<f32>,
    pub scale: f32,
    /// Thumb drag: the press `y` and the scroll position then.
    drag: Option<(i32, i64)>,
}

impl Default for LineList {
    fn default() -> LineList {
        LineList {
            rect: Rect::default(),
            len: 0,
            selected: None,
            hover: None,
            scroll_y: 0,
            sb_state: ScrollState::Normal,
            split: None,
            scale: 1.0,
            drag: None,
        }
    }
}

impl LineList {
    pub fn new(split: Option<f32>) -> LineList {
        LineList {
            split,
            ..LineList::default()
        }
    }

    pub fn row_h(&self) -> i32 {
        px(ROW_H, self.scale).max(1)
    }

    /// Places the list; keeps the scroll position inside the new size.
    pub fn set_rect(&mut self, r: Rect, scale: f32) {
        self.rect = r;
        self.scale = scale;
        self.scroll_to(self.scroll_y);
    }

    /// A new row count: the selection and the scroll position stay inside it.
    pub fn set_len(&mut self, len: usize) {
        self.len = len;
        if self.selected.is_some_and(|i| i >= len) {
            self.selected = len.checked_sub(1);
        }
        if self.hover.is_some_and(|i| i >= len) {
            self.hover = None;
        }
        self.scroll_to(self.scroll_y);
    }

    /// Inside the 1 px frame.
    fn inner(&self) -> Rect {
        self.rect.inset_all(1)
    }

    fn overflows(&self) -> bool {
        self.content_h() > self.inner().h.max(0) as u64
    }

    /// The rows' area (left of the scrollbar when there is one).
    pub fn rows_rect(&self) -> Rect {
        let inner = self.inner();
        if self.overflows() {
            let sb = px(SCROLLBAR, self.scale);
            Rect::new(inner.x, inner.y, (inner.w - sb).max(0), inner.h)
        } else {
            inner
        }
    }

    pub fn scrollbar_rect(&self) -> Option<Rect> {
        if !self.overflows() {
            return None;
        }
        let inner = self.inner();
        let sb = px(SCROLLBAR, self.scale);
        Some(Rect::new(inner.right() - sb, inner.y, sb, inner.h))
    }

    fn content_h(&self) -> u64 {
        self.len as u64 * self.row_h() as u64
    }

    fn max_scroll(&self) -> i64 {
        (self.content_h() as i64 - self.inner().h.max(0) as i64).max(0)
    }

    pub fn scroll_to(&mut self, y: i64) {
        self.scroll_y = y.clamp(0, self.max_scroll());
    }

    /// Scrolls the least needed to show row `i` whole.
    pub fn ensure_visible(&mut self, i: usize) {
        let h = self.row_h() as i64;
        let top = i as i64 * h;
        let view = self.inner().h.max(0) as i64;
        if top < self.scroll_y {
            self.scroll_to(top);
        } else if top + h > self.scroll_y + view {
            self.scroll_to(top + h - view);
        }
    }

    pub fn select(&mut self, i: usize) {
        if i < self.len {
            self.selected = Some(i);
            self.ensure_visible(i);
        }
    }

    /// Rows a page holds (at least one).
    fn page(&self) -> usize {
        (self.inner().h.max(0) / self.row_h()).max(1) as usize
    }

    pub fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        let rows = self.rows_rect();
        if !rows.contains(x, y) {
            return None;
        }
        let i = ((y - rows.y) as i64 + self.scroll_y) / self.row_h() as i64;
        let i = usize::try_from(i).ok()?;
        (i < self.len).then_some(i)
    }

    pub fn thumb(&self) -> Option<Rect> {
        let sb = self.scrollbar_rect()?;
        thumb_rect(
            sb,
            self.content_h(),
            self.inner().h,
            self.scroll_y,
            false,
            self.scale,
        )
    }

    /// A navigation key: `true` when the selection moved.
    pub fn key(&mut self, vk: u32) -> bool {
        if self.len == 0 {
            return false;
        }
        let last = self.len - 1;
        let cur = self.selected;
        let next = match (vk, cur) {
            (VK_UP, None) | (VK_DOWN, None) | (VK_HOME, _) => 0,
            (VK_END, _) => last,
            (VK_UP, Some(i)) => i.saturating_sub(1),
            (VK_DOWN, Some(i)) => (i + 1).min(last),
            (VK_PRIOR, i) => i.unwrap_or(0).saturating_sub(self.page()),
            (VK_NEXT, i) => (i.unwrap_or(0) + self.page()).min(last),
            _ => return false,
        };
        self.select(next);
        cur != Some(next)
    }

    /// A wheel notch is `delta` 120: `lines` rows.
    pub fn wheel(&mut self, delta: i32, lines: u32) {
        let step = lines.max(1) as i64 * self.row_h() as i64 * delta as i64 / 120;
        self.scroll_to(self.scroll_y - step);
    }

    pub fn mouse_down(&mut self, x: i32, y: i32) -> Press {
        if let Some(sb) = self.scrollbar_rect() {
            if sb.contains(x, y) {
                return match self.thumb() {
                    Some(th) if th.contains(x, y) => {
                        self.drag = Some((y, self.scroll_y));
                        self.sb_state = ScrollState::Drag;
                        Press::Thumb
                    }
                    Some(th) => {
                        let page = self.inner().h.max(0) as i64 - self.row_h() as i64;
                        let page = page.max(self.row_h() as i64);
                        let dir = if y < th.y { -1 } else { 1 };
                        self.scroll_to(self.scroll_y + dir * page);
                        Press::Track
                    }
                    None => Press::Track,
                };
            }
        }
        if let Some(i) = self.row_at(x, y) {
            self.select(i);
            return Press::Row(i);
        }
        if self.rect.contains(x, y) {
            Press::Empty
        } else {
            Press::Outside
        }
    }

    /// Hover and thumb dragging: `true` when the list must be repainted.
    pub fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        if let Some((y0, s0)) = self.drag {
            let Some(sb) = self.scrollbar_rect() else {
                return false;
            };
            let Some(th) = self.thumb() else {
                return false;
            };
            let free = (sb.h - th.h).max(1) as i64;
            let before = self.scroll_y;
            self.scroll_to(s0 + (y - y0) as i64 * self.max_scroll() / free);
            return before != self.scroll_y;
        }
        let hover = self.row_at(x, y);
        let sb = match self.thumb() {
            Some(th) if th.contains(x, y) => ScrollState::Hover,
            _ => ScrollState::Normal,
        };
        let changed = hover != self.hover || sb != self.sb_state;
        self.hover = hover;
        self.sb_state = sb;
        changed
    }

    pub fn mouse_up(&mut self) {
        self.drag = None;
        if self.sb_state == ScrollState::Drag {
            self.sb_state = ScrollState::Normal;
        }
    }

    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub fn mouse_leave(&mut self) -> bool {
        let changed = self.hover.is_some() || self.sb_state == ScrollState::Hover;
        self.hover = None;
        if self.sb_state == ScrollState::Hover {
            self.sb_state = ScrollState::Normal;
        }
        changed
    }

    /// The rows in view: (index, rectangle).
    pub fn visible(&self) -> Vec<(usize, Rect)> {
        let rows = self.rows_rect();
        let h = self.row_h();
        if rows.is_empty() || self.len == 0 {
            return Vec::new();
        }
        let first = (self.scroll_y / h as i64) as usize;
        let mut y = rows.y + (first as i64 * h as i64 - self.scroll_y) as i32;
        let mut out = Vec::new();
        let mut i = first;
        while i < self.len && y < rows.bottom() {
            out.push((i, Rect::new(rows.x, y, rows.w, h)));
            y += h;
            i += 1;
        }
        out
    }

    /// Frame, rows and scrollbar; `texts(i)` gives row `i`'s main and second
    /// text. `focused`: the window has the keyboard on this list (the
    /// selection in the accent colour, else the inactive selection colour).
    pub fn draw(&self, cx: &Ctx, focused: bool, texts: impl Fn(usize) -> (String, String)) {
        let pad = px(TEXT_PAD, cx.s);
        self.draw_rows(cx, focused, |i, r, main_c, second_c| {
            let (main, second) = texts(i);
            let inner = Rect::new(r.x + pad, r.y, (r.w - 2 * pad).max(0), r.h);
            match self.split {
                Some(f) => {
                    let split_x = inner.x + (inner.w as f32 * f.clamp(0.0, 1.0)) as i32;
                    let main_r = Rect::new(inner.x, r.y, (split_x - inner.x - pad).max(0), r.h);
                    cx.text(&main, main_r, main_c);
                    let second_r = Rect::new(split_x, r.y, (inner.right() - split_x).max(0), r.h);
                    cx.text(&second, second_r, second_c);
                }
                None => {
                    let mut main_right = inner.right();
                    if !second.is_empty() {
                        let w = cx.measure(&second, crate::ui::draw::W_REGULAR);
                        let x = (inner.right() - w).max(inner.x);
                        let style = cx.style(second_c).align(Align::Right);
                        cx.c.text(&second, Rect::new(x, r.y, inner.right() - x, r.h), &style);
                        main_right = x - pad;
                    }
                    cx.text(
                        &main,
                        Rect::new(inner.x, r.y, (main_right - inner.x).max(0), r.h),
                        main_c,
                    );
                }
            }
        });
    }

    /// Frame, row backgrounds and scrollbar like [`LineList::draw`]; `row(i, r,
    /// main, second)` paints row `i`'s content in `r` (clipped to the rows) with
    /// the main and second text colours for its state (tables with columns).
    pub fn draw_rows(
        &self,
        cx: &Ctx,
        focused: bool,
        row: impl Fn(usize, Rect, crate::geom::Color, crate::geom::Color),
    ) {
        let t = cx.t;
        let c = cx.c;
        c.fill(self.rect, t.surface);
        c.frame(self.rect, if focused { t.accent } else { t.line }, 1);
        let rows = self.rows_rect();
        c.push_clip(rows);
        for (i, r) in self.visible() {
            let selected = self.selected == Some(i);
            let bg = if selected && focused {
                Some(t.selection)
            } else if selected {
                Some(t.selection_inactive)
            } else if self.hover == Some(i) {
                Some(t.hover_row)
            } else {
                None
            };
            if let Some(bg) = bg {
                c.fill(r, bg);
            }
            // As the tree and the playlist: on a selection the second text
            // takes the text colour (`text.secondary` is under 4.5:1 there).
            let (main_c, second_c) = if selected && focused {
                (t.selection_text, t.selection_text)
            } else if selected {
                (t.text, t.text)
            } else {
                (t.text, t.text_secondary)
            };
            row(i, r, main_c, second_c);
        }
        c.pop_clip();
        if let Some(sb) = self.scrollbar_rect() {
            draw_scrollbar(cx, sb, self.thumb(), self.sb_state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(len: usize) -> LineList {
        let mut l = LineList::new(None);
        // 10 rows of 20 px fit inside the frame (202 = 200 + 2 × 1 px).
        l.set_rect(Rect::new(10, 10, 300, 202), 1.0);
        l.set_len(len);
        l
    }

    #[test]
    fn geometry_and_scrolling() {
        let mut l = list(5);
        assert!(l.scrollbar_rect().is_none());
        assert_eq!(l.rows_rect(), Rect::new(11, 11, 298, 200));
        assert_eq!(l.row_at(20, 11), Some(0));
        assert_eq!(l.row_at(20, 11 + 99), Some(4));
        assert_eq!(l.row_at(20, 11 + 101), None, "below the last row");
        l.set_len(40);
        let sb = l.scrollbar_rect().expect("scrollbar");
        assert_eq!(sb, Rect::new(292, 11, 17, 200));
        assert_eq!(l.rows_rect().w, 298 - 17);
        l.scroll_to(10_000);
        assert_eq!(l.scroll_y, 40 * 20 - 200);
        l.scroll_to(-5);
        assert_eq!(l.scroll_y, 0);
        l.wheel(-120, 3);
        assert_eq!(l.scroll_y, 60);
        l.ensure_visible(0);
        assert_eq!(l.scroll_y, 0);
        l.ensure_visible(20);
        assert_eq!(l.scroll_y, 21 * 20 - 200);
        let v = l.visible();
        assert_eq!(v.first().map(|(i, _)| *i), Some(11));
        // Fewer rows: the scroll position follows.
        l.set_len(12);
        assert_eq!(l.scroll_y, 12 * 20 - 200);
    }

    #[test]
    fn keys_move_the_selection() {
        let mut l = list(40);
        assert!(l.key(VK_DOWN));
        assert_eq!(l.selected, Some(0));
        assert!(l.key(VK_NEXT));
        assert_eq!(l.selected, Some(10));
        assert!(l.key(VK_END));
        assert_eq!(l.selected, Some(39));
        assert_eq!(l.scroll_y, 40 * 20 - 200, "the last row is in view");
        assert!(!l.key(VK_DOWN), "already last");
        assert!(l.key(VK_PRIOR));
        assert_eq!(l.selected, Some(29));
        assert!(l.key(VK_HOME));
        assert_eq!((l.selected, l.scroll_y), (Some(0), 0));
        assert!(!l.key(0x41), "not a navigation key");
        l.set_len(3);
        assert_eq!(l.selected, Some(0));
        l.selected = Some(2);
        l.set_len(1);
        assert_eq!(l.selected, Some(0));
        l.set_len(0);
        assert_eq!(l.selected, None);
        assert!(!l.key(VK_DOWN));
    }

    #[test]
    fn mouse_selects_scrolls_and_drags() {
        let mut l = list(40);
        assert_eq!(l.mouse_down(20, 11 + 45), Press::Row(2));
        assert_eq!(l.selected, Some(2));
        assert_eq!(l.mouse_down(5, 5), Press::Outside);
        // Track below the thumb: a page down (the view less one row).
        assert_eq!(l.mouse_down(300, 200), Press::Track);
        assert_eq!(l.scroll_y, 180);
        l.scroll_to(0);
        let th = l.thumb().expect("thumb");
        assert_eq!(l.mouse_down(300, th.y + 2), Press::Thumb);
        assert!(l.dragging());
        // Dragging the thumb over its free run scrolls to the end.
        let free = l.scrollbar_rect().expect("sb").h - th.h;
        assert!(l.mouse_move(300, th.y + 2 + free));
        assert_eq!(l.scroll_y, 600);
        l.mouse_up();
        assert!(!l.dragging());
        assert!(l.mouse_move(20, 15));
        assert_eq!(l.hover, Some(30));
        assert!(l.mouse_leave());
        assert_eq!(l.hover, None);
    }
}
