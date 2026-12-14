//! The filter panel of the custom layout (Faz 32b): a search box (Faz 32c) over
//! one to four value lists over the library, stacked top to bottom. Each list has
//! a small header (the field name and what is selected), an "All" row, one row
//! per value with its track count, and layout B's thin scrollbar while its rows
//! overflow. The search box is the library panel's (same place, size and native
//! EDIT); its text narrows the tracks list 0 starts from.
//!
//! The lists share the height below the search box equally. When it is too short
//! for every list to show its header and [`MIN_ROWS`] rows, the lists other than
//! the focused one fold to their header; when even that leaves the focused list
//! no full row, only the focused list shows (Tab moves between them). Lists
//! scroll by whole rows, so no row is ever cut at the top.

use super::controls;
use super::listview::{self, ScrollState};
use crate::geom::{px, Rect};
use crate::library::facets::{FacetValue, Field, Level, ListResult, MAX_LISTS};
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::icons;
use crate::ui::layout_b::{SEARCH_H, SEARCH_ICON, SEARCH_ICON_GAP, SEARCH_PAD};
use crate::util::text::format_thousands;
use std::collections::HashSet;

/// Header height (layout B's lyrics header).
pub const HEADER_H: i32 = 22;
/// Row height (the library tree's).
pub const ROW_H: i32 = 20;
/// Rows every list keeps before the lists other than the focused one fold.
pub const MIN_ROWS: i32 = 2;
/// Text inset left and right.
const PAD: i32 = 10;
/// Gap between a label and its count, and between the header's two texts.
const GAP: i32 = 8;

/// One list: its field, the values the library sent, the selected keys and the
/// keyboard cursor. Row 0 is "All", row `i + 1` is `values[i]`.
#[derive(Clone, Debug, PartialEq)]
pub struct FacetList {
    pub field: Field,
    pub values: Vec<FacetValue>,
    /// Keys of the selected values; empty = All (no filter at this level).
    pub selected: HashSet<String>,
    /// Focused row.
    pub cursor: usize,
    /// Start of a Shift range.
    pub anchor: usize,
    /// Physical pixels scrolled (whole rows, see [`snap_scroll`]).
    pub scroll: i32,
    /// Tracks the lists above let through (the All row's count).
    pub tracks: u32,
}

impl FacetList {
    pub fn new(field: Field) -> FacetList {
        FacetList {
            field,
            values: Vec::new(),
            selected: HashSet::new(),
            cursor: 0,
            anchor: 0,
            scroll: 0,
            tracks: 0,
        }
    }

    /// The All row and the values.
    pub fn rows(&self) -> usize {
        self.values.len() + 1
    }

    /// Row `row` is highlighted: All while nothing is selected.
    pub fn is_selected(&self, row: usize) -> bool {
        match row.checked_sub(1) {
            None => self.selected.is_empty(),
            Some(i) => self
                .values
                .get(i)
                .is_some_and(|v| self.selected.contains(&v.key)),
        }
    }

    /// The text of row `row` (type-to-find, tests).
    pub fn label(&self, row: usize) -> String {
        match row.checked_sub(1) {
            None => all_label(self.values.len()),
            Some(i) => self
                .values
                .get(i)
                .map(|v| value_label(self.field, &v.label).to_string())
                .unwrap_or_default(),
        }
    }

    /// The selected keys, those shown first in display order (a request keeps the
    /// others too: the library drops what it does not find).
    pub fn keys(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .values
            .iter()
            .filter(|v| self.selected.contains(&v.key))
            .map(|v| v.key.clone())
            .collect();
        let mut rest: Vec<String> = self
            .selected
            .iter()
            .filter(|k| !out.contains(k))
            .cloned()
            .collect();
        rest.sort();
        out.extend(rest);
        out
    }

    /// New values from the library: the selection becomes the keys it kept, the
    /// cursor follows its value.
    pub fn apply(&mut self, r: ListResult) {
        let cursor_key = self
            .cursor
            .checked_sub(1)
            .and_then(|i| self.values.get(i))
            .map(|v| v.key.clone());
        self.field = r.field;
        self.values = r.values;
        self.selected = r.selected.into_iter().collect();
        self.tracks = r.tracks;
        self.cursor = match cursor_key {
            Some(k) => self
                .values
                .iter()
                .position(|v| v.key == k)
                .map_or(0, |i| i + 1),
            None => 0,
        };
        self.anchor = self.anchor.min(self.rows() - 1);
    }
}

/// The panel: its lists and the one with the keyboard focus.
#[derive(Clone, Debug, PartialEq)]
pub struct FilterPanel {
    pub lists: Vec<FacetList>,
    /// The focused list (the one kept open when the others fold).
    pub focus: usize,
    /// The lists must be asked for (not yet, or the library changed meanwhile).
    pub stale: bool,
    /// The library answered at least once.
    pub loaded: bool,
    /// Tracks in the library.
    pub total: u32,
    /// List whose scrollbar thumb is being dragged.
    pub thumb_drag: Option<usize>,
    /// The search box text as typed (the native EDIT's); blank = no search.
    pub search: String,
    /// The search box has the keyboard focus (the panel's pane is focused then
    /// too, but no list shows the active selection).
    pub search_focused: bool,
}

impl Default for FilterPanel {
    fn default() -> FilterPanel {
        FilterPanel {
            lists: Field::DEFAULT.into_iter().map(FacetList::new).collect(),
            focus: 0,
            stale: true,
            loaded: false,
            total: 0,
            thumb_drag: None,
            search: String::new(),
            search_focused: false,
        }
    }
}

impl FilterPanel {
    /// The panel with these fields (at least one, at most [`MAX_LISTS`], each
    /// once), nothing selected.
    pub fn with_fields(fields: &[Field]) -> FilterPanel {
        let mut lists: Vec<FacetList> = Vec::new();
        for &f in fields {
            if lists.len() < MAX_LISTS && !lists.iter().any(|l| l.field == f) {
                lists.push(FacetList::new(f));
            }
        }
        if lists.is_empty() {
            return FilterPanel::default();
        }
        FilterPanel {
            lists,
            ..FilterPanel::default()
        }
    }

    /// The request for the library: each list's field and selected keys.
    pub fn levels(&self) -> Vec<Level> {
        self.lists
            .iter()
            .map(|l| Level {
                field: l.field,
                selected: l.keys(),
            })
            .collect()
    }
}

/// The search box at the top of the panel, placed as the library panel's.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchRects {
    /// The frame.
    pub frame: Rect,
    pub icon: Rect,
    /// Right of the icon, inside the frame: the native EDIT goes on one text line
    /// centred in it ([`controls::edit_line_rect`]).
    pub edit: Rect,
    /// Below the box: the lists.
    pub lists: Rect,
}

/// The search box of the panel `area` (as `layout_c`'s library search box).
pub fn search_box(area: Rect, s: f32) -> SearchRects {
    let (pt, pr, pb, pl) = SEARCH_PAD;
    let frame = Rect::new(
        area.x + px(pl, s),
        area.y + px(pt, s),
        (area.w - px(pl, s) - px(pr, s)).max(0),
        px(SEARCH_H, s).min((area.h - px(pt, s)).max(0)),
    );
    let icon = px(SEARCH_ICON, s);
    let inset = (frame.h - icon).max(0) / 2;
    let icon = Rect::new(frame.x + inset, frame.y + inset, icon, icon);
    let edit_x = icon.right() + px(SEARCH_ICON_GAP, s);
    let edit = Rect::new(
        edit_x,
        frame.y + 1,
        (frame.right() - 1 - inset - edit_x).max(0),
        (frame.h - 2).max(0),
    );
    let top = (frame.bottom() + px(pb, s)).min(area.bottom());
    SearchRects {
        frame,
        icon,
        edit,
        lists: Rect::new(area.x, top, area.w, area.bottom() - top),
    }
}

/// The parts of one list.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ListRects {
    pub header: Rect,
    /// The rows, short of the scrollbar (empty when the list is folded).
    pub rows: Rect,
    /// Zero width while the rows fit.
    pub scrollbar: Rect,
}

/// Height of every row of `list` (physical pixels).
pub fn content_h(list: &FacetList, s: f32) -> i32 {
    list.rows() as i32 * px(ROW_H, s)
}

/// How the lists share the height below the search box.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Share {
    /// Equal shares.
    Equal,
    /// The others fold to their header.
    Fold,
    /// Only the focused list shows.
    Alone,
}

/// The lists' rectangles in the panel `area`, below its search box (see the
/// module docs).
pub fn layout(area: Rect, panel: &FilterPanel, s: f32) -> Vec<ListRects> {
    let n = panel.lists.len() as i32;
    if n == 0 || area.is_empty() {
        return Vec::new();
    }
    let area = search_box(area, s).lists;
    let header = px(HEADER_H, s);
    let row = px(ROW_H, s);
    let share = area.h / n;
    let mode = if share >= header + MIN_ROWS * row {
        Share::Equal
    } else if area.h - (n - 1) * header >= header + row {
        Share::Fold
    } else {
        Share::Alone
    };
    let focus = panel.focus.min(panel.lists.len() - 1);
    let mut out = Vec::with_capacity(panel.lists.len());
    let mut y = area.y;
    for (i, list) in panel.lists.iter().enumerate() {
        let h = match mode {
            Share::Equal if i as i32 == n - 1 => area.bottom() - y,
            Share::Equal => share,
            Share::Fold if i == focus => (area.h - (n - 1) * header).max(0),
            Share::Fold => header,
            Share::Alone if i == focus => area.h,
            Share::Alone => 0,
        };
        let h = h.min(area.bottom() - y).max(0);
        let head = Rect::new(area.x, y, area.w, header.min(h));
        let body = Rect::new(area.x, head.bottom(), area.w, (h - head.h).max(0));
        let sbw = px(listview_scrollbar_w(), s);
        let (rows, scrollbar) = if body.h > 0 && content_h(list, s) > body.h {
            (
                Rect::new(body.x, body.y, (body.w - sbw).max(0), body.h),
                Rect::new(body.right() - sbw, body.y, sbw.min(body.w), body.h),
            )
        } else {
            (body, Rect::new(body.right(), body.y, 0, body.h))
        };
        out.push(ListRects {
            header: head,
            rows,
            scrollbar,
        });
        y += h;
    }
    out
}

/// Layout B's thin scrollbar width (96-DPI units).
fn listview_scrollbar_w() -> i32 {
    crate::ui::layout_c::SCROLLBAR
}

/// The largest scroll offset of a list: whole rows, enough for the last row to
/// show in full (the space below it may then be a little more than a row short).
pub fn max_scroll(r: &ListRects, list: &FacetList, s: f32) -> i32 {
    let rh = px(ROW_H, s).max(1);
    let over = (content_h(list, s) - r.rows.h).max(0);
    let last = (list.rows() as i32 - 1).max(0) * rh;
    ((over + rh - 1) / rh * rh).min(last)
}

/// `y` as a scroll offset of a list: in range and on a row boundary (the nearest
/// one), so the top row always shows in full.
pub fn snap_scroll(r: &ListRects, list: &FacetList, y: i32, s: f32) -> i32 {
    let rh = px(ROW_H, s).max(1);
    let max = max_scroll(r, list, s);
    ((y.clamp(0, max) + rh / 2) / rh * rh).min(max)
}

/// The row under `y`, if any.
pub fn row_at(r: &ListRects, list: &FacetList, y: i32, s: f32) -> Option<usize> {
    if r.rows.h <= 0 || y < r.rows.y || y >= r.rows.bottom() {
        return None;
    }
    let i = ((y - r.rows.y + list.scroll) / px(ROW_H, s).max(1)) as usize;
    (i < list.rows()).then_some(i)
}

/// The scrollbar thumb of a list that overflows.
pub fn thumb(r: &ListRects, list: &FacetList, s: f32) -> Option<Rect> {
    if r.scrollbar.w <= 0 {
        return None;
    }
    // The whole-row maximum may scroll a little past the content.
    let content = content_h(list, s).max(max_scroll(r, list, s) + r.rows.h);
    listview::thumb_rect(
        r.scrollbar,
        content.max(0) as u64,
        r.rows.h,
        list.scroll as i64,
        true,
        s,
    )
}

/// Rows of a page of a list (at least one).
pub fn page_rows(r: &ListRects, s: f32) -> usize {
    (r.rows.h / px(ROW_H, s).max(1)).max(1) as usize
}

/// The name of a field (list header, header menu).
pub fn field_label(f: Field) -> &'static str {
    match f {
        Field::Genre => crate::t!("filter.field.genre"),
        Field::AlbumArtist => crate::t!("filter.field.album_artist"),
        Field::Artist => crate::t!("filter.field.artist"),
        Field::Composer => crate::t!("filter.field.composer"),
        Field::Album => crate::t!("filter.field.album"),
        Field::Year => crate::t!("filter.field.year"),
        Field::Codec => crate::t!("filter.field.codec"),
    }
}

/// The row of tracks without the field: "(no genre)".
pub fn none_label(f: Field) -> &'static str {
    match f {
        Field::Genre => crate::t!("filter.none.genre"),
        Field::AlbumArtist => crate::t!("filter.none.album_artist"),
        Field::Artist => crate::t!("filter.none.artist"),
        Field::Composer => crate::t!("filter.none.composer"),
        Field::Album => crate::t!("filter.none.album"),
        Field::Year => crate::t!("filter.none.year"),
        Field::Codec => crate::t!("filter.none.codec"),
    }
}

/// A value as shown (the none value localized).
pub fn value_label(f: Field, label: &str) -> &str {
    if label.is_empty() {
        none_label(f)
    } else {
        label
    }
}

/// "All (5 values)".
pub fn all_label(values: usize) -> String {
    crate::tn!("filter.all", values)
}

/// What a header shows right of the field name: the selected value, or how many.
pub fn selection_summary(list: &FacetList) -> String {
    match list.selected.len() {
        0 => String::new(),
        1 => {
            let key = list.selected.iter().next().cloned().unwrap_or_default();
            match list.values.iter().find(|v| v.key == key) {
                Some(v) => value_label(list.field, &v.label).to_string(),
                None => value_label(list.field, &key).to_string(),
            }
        }
        n => crate::tn!("filter.selected", n),
    }
}

/// What to draw.
pub struct FilterView<'a> {
    pub panel: &'a FilterPanel,
    /// The panel has the keyboard focus (its search box or its focused list,
    /// which then shows the active selection and the cursor).
    pub focused: bool,
    /// (list, row) under the mouse.
    pub hover: Option<(usize, usize)>,
    /// List whose scrollbar thumb is hovered / dragged.
    pub thumb_hover: Option<usize>,
    pub thumb_drag: Option<usize>,
}

pub fn draw(cx: &Ctx, area: Rect, v: &FilterView) {
    let t = cx.t;
    cx.c.fill(area, t.surface);
    let s = cx.s;
    draw_search(cx, search_box(area, s), v);
    let rects = layout(area, v.panel, s);
    let lists_active = v.focused && !v.panel.search_focused;
    for (i, (list, r)) in v.panel.lists.iter().zip(&rects).enumerate() {
        let active = lists_active && i == v.panel.focus;
        let above_open = i > 0 && rects.get(i - 1).is_some_and(|p| p.rows.h > 0);
        draw_header(cx, r.header, list, above_open);
        if r.rows.h > 0 {
            let hover = v.hover.filter(|(l, _)| *l == i).map(|(_, row)| row);
            draw_rows(cx, r.rows, list, active, hover);
        }
        if r.scrollbar.w > 0 {
            let st = if v.thumb_drag == Some(i) {
                ScrollState::Drag
            } else if v.thumb_hover == Some(i) {
                ScrollState::Hover
            } else {
                ScrollState::Normal
            };
            listview::draw_scrollbar(cx, r.scrollbar, thumb(r, list, s), st);
        }
    }
    let note = if !v.panel.loaded {
        None
    } else if v.panel.total == 0 {
        Some(crate::t!("filter.empty"))
    } else if !v.panel.search.trim().is_empty()
        && v.panel.lists.first().is_some_and(|l| l.tracks == 0)
    {
        Some(crate::t!("tree.no_matches"))
    } else {
        None
    };
    if let Some(note) = note {
        // Under the All row of the first open list with room for it.
        let row = px(ROW_H, s);
        if let Some(r) = rects.iter().find(|r| r.rows.h >= 2 * row) {
            let y = r.rows.y + row + px(6, s).min(r.rows.h - 2 * row);
            let line = Rect::new(
                r.rows.x + px(PAD, s),
                y,
                (r.rows.w - 2 * px(PAD, s)).max(0),
                row,
            );
            cx.text(note, line, t.text_secondary);
        }
    }
}

/// The search box: frame, icon and the text (the native EDIT covers it in the
/// window; snapshots show it) or the cue while it is empty.
fn draw_search(cx: &Ctx, b: SearchRects, v: &FilterView) {
    let t = cx.t;
    if b.frame.h <= 0 || b.frame.w <= 0 {
        return;
    }
    controls::draw_search_frame(cx, b.frame, v.focused && v.panel.search_focused);
    cx.icon(icons::SEARCH, b.icon, t.text_secondary);
    let line = controls::edit_line_rect(b.edit, cx.s);
    if v.panel.search.is_empty() {
        cx.c.text(search_cue(), line, &cx.style(t.text_secondary));
    } else {
        cx.c.text(&v.panel.search, line, &cx.style(t.text));
    }
}

/// The search box's cue ("Search the lists").
pub fn search_cue() -> &'static str {
    crate::t!("filter.search_cue")
}

fn draw_header(cx: &Ctx, r: Rect, list: &FacetList, line_above: bool) {
    let t = cx.t;
    if r.h <= 0 {
        return;
    }
    let pad = cx.px(PAD);
    if line_above {
        cx.c.hline(r.x, r.y, r.w, t.line);
    }
    let text_r = Rect::new(r.x + pad, r.y, (r.w - 2 * pad).max(0), r.h - 1);
    let name = field_label(list.field);
    cx.c.text(name, text_r, &cx.style_w(t.text_secondary, W_SEMIBOLD));
    let summary = selection_summary(list);
    if !summary.is_empty() {
        let name_w = cx.measure(name, W_SEMIBOLD);
        let x = text_r.x + name_w + cx.px(GAP);
        if x < text_r.right() {
            let sr = Rect::new(x, text_r.y, text_r.right() - x, text_r.h);
            cx.c.text(
                &summary,
                sr,
                &cx.style(t.text_secondary)
                    .align(crate::sys::d2d::Align::Right),
            );
        }
    }
    cx.c.hline(r.x, r.bottom() - 1, r.w, t.line);
}

fn draw_rows(cx: &Ctx, area: Rect, list: &FacetList, active: bool, hover: Option<usize>) {
    let t = cx.t;
    let row_h = cx.px(ROW_H);
    if row_h <= 0 {
        return;
    }
    cx.c.push_clip(area);
    let first = (list.scroll / row_h).max(0) as usize;
    let mut y = area.y + first as i32 * row_h - list.scroll;
    let mut row = first;
    let pad = cx.px(PAD);
    let gap = cx.px(GAP);
    while y < area.bottom() && row < list.rows() {
        let r = Rect::new(area.x, y, area.w, row_h);
        let selected = list.is_selected(row);
        let on = selected && active;
        let bg = if on {
            Some(t.selection)
        } else if selected {
            Some(t.selection_inactive)
        } else if hover == Some(row) {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            cx.c.fill(r, bg);
        }
        if active && row == list.cursor {
            let f = r.inset_all(1);
            if t.focus_dotted {
                let c = if selected {
                    t.focus_on_selection
                } else {
                    t.focus
                };
                cx.c.dotted_frame(f, c);
            } else {
                cx.c.frame(f, t.accent, 1);
            }
        }
        // As the tree: counts on the inactive selection use the text colour.
        let (text, secondary) = if on {
            (t.selection_text, t.selection_text)
        } else if selected {
            (t.text, t.text)
        } else {
            (t.text, t.text_secondary)
        };
        let (label, count, none) = match row.checked_sub(1).and_then(|i| list.values.get(i)) {
            None => (all_label(list.values.len()), list.tracks, false),
            Some(v) => (
                value_label(list.field, &v.label).to_string(),
                v.count,
                v.label.is_empty(),
            ),
        };
        let right = area.right() - pad;
        let count_text = format_thousands(u64::from(count));
        // Tabular figures may be a little wider than the measured ones.
        let cw = cx.measure(&count_text, W_REGULAR) + cx.px(2);
        let cx0 = (right - cw).max(area.x + pad);
        cx.c.text(
            &count_text,
            Rect::new(cx0, y, right - cx0, row_h),
            &cx.style(secondary)
                .tnum(true)
                .align(crate::sys::d2d::Align::Right),
        );
        let label_right = cx0 - gap;
        let lx = area.x + pad;
        if label_right > lx {
            let color = if none && !selected { secondary } else { text };
            let style = if row == 0 {
                cx.style_w(color, W_SEMIBOLD)
            } else {
                cx.style(color)
            };
            cx.c.text(&label, Rect::new(lx, y, label_right - lx, row_h), &style);
        }
        y += row_h;
        row += 1;
    }
    cx.c.pop_clip();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn panel(lists: usize, values: usize) -> FilterPanel {
        let mut p = FilterPanel::default();
        p.lists.truncate(lists);
        for l in &mut p.lists {
            l.values = (0..values)
                .map(|i| FacetValue {
                    key: format!("v{i}"),
                    label: format!("V{i}"),
                    count: 1,
                })
                .collect();
        }
        p
    }

    /// The search box takes 6 + 22 + 4 px at the top at 100 %.
    const BOX: i32 = 32;

    #[test]
    fn the_search_box_sits_as_the_library_panels() {
        let b = search_box(Rect::new(10, 50, 240, 300), 1.0);
        assert_eq!(b.frame, Rect::new(16, 56, 228, 22));
        assert_eq!(b.icon, Rect::new(19, 59, 16, 16));
        assert_eq!(b.edit, Rect::new(39, 57, 201, 20));
        assert_eq!(b.lists, Rect::new(10, 50 + BOX, 240, 300 - BOX));
        // At 150 %.
        let b = search_box(Rect::new(0, 0, 300, 200), 1.5);
        assert_eq!(b.frame, Rect::new(9, 9, 282, 33));
        assert_eq!(b.lists.y, 48);
        // A panel shorter than the box: nothing below, nothing outside.
        let b = search_box(Rect::new(0, 0, 100, 20), 1.0);
        assert!(b.frame.bottom() <= 20 && b.lists.h == 0);
    }

    #[test]
    fn lists_share_the_height_and_fold_when_short() {
        // 300 px, three lists: 100 each below the box; the long ones get a
        // scrollbar.
        let p = panel(3, 30);
        let r = layout(Rect::new(0, 50 - BOX, 240, 300 + BOX), &p, 1.0);
        assert_eq!(r.len(), 3);
        assert_eq!(r[0].header, Rect::new(0, 50, 240, 22));
        assert_eq!(r[0].rows, Rect::new(0, 72, 228, 78));
        assert_eq!(r[0].scrollbar, Rect::new(228, 72, 12, 78));
        assert_eq!(r[2].header.y, 250);
        assert_eq!(r[2].rows.bottom(), 350);
        // Short lists keep their width (no scrollbar).
        let p = panel(3, 1);
        let r = layout(Rect::new(0, 50 - BOX, 240, 300 + BOX), &p, 1.0);
        assert_eq!(r[1].rows.w, 240);
        assert_eq!(r[1].scrollbar.w, 0);
        // Too short for two rows each: the focused list stays open, the others
        // fold to their header.
        let mut p = panel(3, 30);
        p.focus = 1;
        let r = layout(Rect::new(0, 0, 180, BOX + 120), &p, 1.0);
        assert_eq!(r[0].header, Rect::new(0, BOX, 180, 22));
        assert_eq!(r[0].rows.h, 0);
        assert_eq!(r[1].header.y, BOX + 22);
        assert_eq!(r[1].rows.h, 120 - 3 * 22);
        assert_eq!(r[2].header, Rect::new(0, BOX + 98, 180, 22));
        assert_eq!(r[2].rows.h, 0);
        // 96 px, the panel's smallest: folding would leave no full row, so only
        // the focused list shows: its header and two whole rows.
        let r = layout(Rect::new(0, 0, 180, 96), &p, 1.0);
        assert_eq!(r[0].header.h + r[0].rows.h, 0);
        assert_eq!(r[1].header, Rect::new(0, BOX, 180, 22));
        assert_eq!(r[1].rows.h, 96 - BOX - 22);
        assert_eq!(page_rows(&r[1], 1.0), 2);
        assert_eq!(r[2].header.h + r[2].rows.h, 0);
        // The same at 150 %: 144 px.
        let r = layout(Rect::new(0, 0, 270, 144), &p, 1.5);
        assert_eq!(r[1].header.h, 33);
        assert_eq!(r[1].rows.h, 144 - 48 - 33);
        assert_eq!(page_rows(&r[1], 1.5), 2);
        assert!(r.iter().all(|l| l.header.bottom() <= 144));
        // Two lists in 96 px: the other folds, the focused one keeps a row.
        let mut p = panel(2, 30);
        p.focus = 1;
        let r = layout(Rect::new(0, 0, 180, 96), &p, 1.0);
        assert_eq!(r[0].header, Rect::new(0, BOX, 180, 22));
        assert_eq!(r[1].rows.h, 96 - BOX - 44);
        assert_eq!(page_rows(&r[1], 1.0), 1);
        // One list in 96 px: header and two rows.
        let p = panel(1, 30);
        let r = layout(Rect::new(0, 0, 180, 96), &p, 1.0);
        assert_eq!(r[0].rows.h, 42);
        assert_eq!(page_rows(&r[0], 1.0), 2);
    }

    #[test]
    fn rows_under_the_mouse_follow_the_scroll() {
        let mut p = panel(1, 30);
        let r = layout(Rect::new(0, 0, 200, 222 + BOX), &p, 1.0);
        let top = BOX + 22;
        assert_eq!(row_at(&r[0], &p.lists[0], top, 1.0), Some(0));
        assert_eq!(row_at(&r[0], &p.lists[0], top + 39, 1.0), Some(1));
        p.lists[0].scroll = 40;
        assert_eq!(row_at(&r[0], &p.lists[0], top, 1.0), Some(2));
        assert_eq!(row_at(&r[0], &p.lists[0], top - 12, 1.0), None);
        assert_eq!(max_scroll(&r[0], &p.lists[0], 1.0), 31 * 20 - 200);
        assert!(thumb(&r[0], &p.lists[0], 1.0).is_some());
    }

    #[test]
    fn lists_scroll_by_whole_rows() {
        // 42 px of rows (the smallest panel): 31 rows, the last one shows in
        // full at the largest offset, a whole number of rows.
        let p = panel(1, 30);
        let r = layout(Rect::new(0, 0, 180, 96), &p, 1.0);
        let l = &p.lists[0];
        assert_eq!(r[0].rows.h, 42);
        let max = max_scroll(&r[0], l, 1.0);
        assert_eq!(max % 20, 0);
        assert_eq!(max, 29 * 20);
        assert!(max + r[0].rows.h >= content_h(l, 1.0));
        // Offsets snap to the nearest row, within range.
        assert_eq!(snap_scroll(&r[0], l, 9, 1.0), 0);
        assert_eq!(snap_scroll(&r[0], l, 10, 1.0), 20);
        assert_eq!(snap_scroll(&r[0], l, 45, 1.0), 40);
        assert_eq!(snap_scroll(&r[0], l, -50, 1.0), 0);
        assert_eq!(snap_scroll(&r[0], l, 10_000, 1.0), max);
        // At 150 % rows are 30 px.
        let r = layout(Rect::new(0, 0, 270, 144), &p, 1.5);
        let max = max_scroll(&r[0], l, 1.5);
        assert_eq!(max % 30, 0);
        assert!(max + r[0].rows.h >= content_h(l, 1.5));
        assert_eq!(snap_scroll(&r[0], l, 44, 1.5), 30);
        // Rows that fit do not scroll; the thumb reaches the end of the track at
        // the largest offset.
        let short = panel(1, 1);
        let r = layout(Rect::new(0, 0, 180, 96), &short, 1.0);
        assert_eq!(max_scroll(&r[0], &short.lists[0], 1.0), 0);
        let mut p = panel(1, 30);
        let r = layout(Rect::new(0, 0, 180, 96), &p, 1.0);
        p.lists[0].scroll = max_scroll(&r[0], &p.lists[0], 1.0);
        let t = thumb(&r[0], &p.lists[0], 1.0).expect("thumb");
        assert_eq!(t.bottom(), r[0].scrollbar.bottom());
    }

    #[test]
    fn selections_follow_the_library_answer() {
        let mut l = FacetList::new(Field::Genre);
        assert!(l.is_selected(0));
        l.values = vec![
            FacetValue {
                key: "jazz".into(),
                label: "Jazz".into(),
                count: 2,
            },
            FacetValue {
                key: "rock".into(),
                label: "Rock".into(),
                count: 3,
            },
        ];
        l.selected = ["rock".to_string(), "metal".to_string()]
            .into_iter()
            .collect();
        l.cursor = 2;
        assert_eq!(l.keys(), vec!["rock", "metal"]);
        assert!(!l.is_selected(0) && l.is_selected(2) && !l.is_selected(1));
        l.apply(ListResult {
            field: Field::Genre,
            values: vec![
                FacetValue {
                    key: "pop".into(),
                    label: "Pop".into(),
                    count: 1,
                },
                FacetValue {
                    key: "rock".into(),
                    label: "Rock".into(),
                    count: 1,
                },
                FacetValue {
                    key: String::new(),
                    label: String::new(),
                    count: 4,
                },
            ],
            selected: vec!["rock".into()],
            tracks: 6,
        });
        assert_eq!(l.cursor, 2);
        assert_eq!(l.keys(), vec!["rock"]);
        assert_eq!(l.tracks, 6);
        assert_eq!(selection_summary(&l), "Rock");
    }
}
