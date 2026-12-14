//! The album grid (Faz 35): album covers in rows, as a custom layout panel and
//! as the centre view (View › Album grid) in place of the playlist.
//!
//! The tiles fill the width: as many columns of the chosen size as fit (one in
//! a 180 px column, the cover shrinking to the width when even one does not
//! fit), the space left over shared between them. The grid scrolls by whole
//! rows; under the cover go the album title and its album artist, ellipsized to
//! the cover's width. Covers come from the album art pipeline; until one comes
//! (or when the album has none) a calm placeholder shows a disc.

use super::listview::{self, ScrollState};
use crate::geom::{px, Rect};
use crate::library::albums::{Album, AlbumList, Sort};
use crate::sys::d2d::{Align, PixelImage, Shape};
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::icons;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Header strip over the tiles (the filter panel's list headers' height).
pub const HEADER_H: i32 = 22;
/// Space around the tiles inside the grid.
pub const PAD: i32 = 8;
/// The narrowest gap between two covers in a row.
pub const GAP: i32 = 12;
/// Cover to title.
pub const TEXT_GAP: i32 = 6;
/// One text line under the cover.
pub const LINE_H: i32 = 16;
/// Below the text of a row.
pub const ROW_GAP: i32 = 10;
/// The hover / selection background reaches this far around a tile.
pub const HALO: i32 = 4;
/// The now-playing mark on the cover (a disc with the play / pause glyph).
pub const MARK: i32 = 20;
/// Layout B's thin scrollbar.
pub const SCROLLBAR: i32 = crate::ui::layout_b::SCROLLBAR;
/// The smallest cover when the grid is narrower than one tile.
const COVER_MIN: i32 = 32;

/// Covers kept in memory at most (bytes): the visible tiles always stay, the
/// least recently used others go beyond this.
pub const COVER_BYTES: usize = 24 * 1024 * 1024;

/// Tile size (the context menu › Size).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Hash)]
pub enum TileSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl TileSize {
    pub const ALL: [TileSize; 3] = [TileSize::Small, TileSize::Medium, TileSize::Large];

    /// Cover side at 96 DPI.
    pub fn cover(self) -> i32 {
        match self {
            TileSize::Small => 96,
            TileSize::Medium => 128,
            TileSize::Large => 176,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            TileSize::Small => "small",
            TileSize::Medium => "medium",
            TileSize::Large => "large",
        }
    }

    pub fn parse(s: &str) -> Option<TileSize> {
        let s = s.trim();
        TileSize::ALL
            .into_iter()
            .find(|z| z.key().eq_ignore_ascii_case(s))
    }

    /// The pixel size covers are loaded at for `scale` (the cover side; a tile
    /// shrunk to a narrow column draws it smaller).
    pub fn cover_px(self, scale: f32) -> u32 {
        px(self.cover(), scale).max(1) as u32
    }
}

/// Where a grid shows.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum Place {
    /// The custom layout's Album grid panel.
    #[default]
    Panel,
    /// View › Album grid: in place of the playlist.
    Center,
}

impl Place {
    pub const ALL: [Place; 2] = [Place::Panel, Place::Center];

    pub fn index(self) -> usize {
        match self {
            Place::Panel => 0,
            Place::Center => 1,
        }
    }
}

/// Loaded covers by album key, for one pixel size; least recently used first
/// to go once they hold more than [`COVER_BYTES`].
#[derive(Clone, Debug, Default)]
pub struct Covers {
    map: HashMap<u64, (PixelImage, u64)>,
    clock: u64,
    bytes: usize,
    /// The cover side they were loaded at (0: none yet).
    pub px: u32,
}

impl Covers {
    pub fn get(&self, key: u64) -> Option<&PixelImage> {
        self.map.get(&key).map(|(i, _)| i)
    }

    /// Marks a cover as used; `false` when it is not loaded.
    pub fn touch(&mut self, key: u64) -> bool {
        self.clock += 1;
        match self.map.get_mut(&key) {
            Some(e) => {
                e.1 = self.clock;
                true
            }
            None => false,
        }
    }

    /// Adds a cover; then the least recently used go while the covers hold
    /// more than `budget` bytes, as long as more than `keep` stay.
    pub fn put(&mut self, key: u64, img: PixelImage, budget: usize, keep: usize) {
        self.clock += 1;
        self.bytes += img.data.len();
        if let Some((old, _)) = self.map.insert(key, (img, self.clock)) {
            self.bytes -= old.data.len();
        }
        while self.bytes > budget && self.map.len() > keep.max(1) {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some((img, _)) = self.map.remove(&oldest) {
                self.bytes -= img.data.len();
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The image ids (their device bitmaps are worth keeping).
    pub fn image_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.map.values().map(|(i, _)| i.id)
    }
}

/// The grid's albums, selection, scroll offsets and covers (one state for both
/// places: they show the same albums and selection).
#[derive(Clone, Debug, Default)]
pub struct AlbumGrid {
    /// Every album of the library.
    pub list: Arc<AlbumList>,
    /// The albums the filter panel lets through (`None`: all).
    pub member: Option<Vec<u32>>,
    /// Album indices (into `list`) shown, in `sort` order.
    pub shown: Vec<u32>,
    pub sort: Sort,
    pub size: TileSize,
    /// Keys of the selected albums.
    pub selected: HashSet<u64>,
    /// Keyboard cursor and Shift anchor (indices into `shown`).
    pub cursor: usize,
    pub anchor: usize,
    /// Scroll offsets of the panel and the centre view (whole rows).
    pub scroll: [i32; 2],
    /// View › Album grid: the centre view is on.
    pub center: bool,
    /// The albums must be asked for (not yet, or the library changed meanwhile).
    pub stale: bool,
    /// The library answered at least once.
    pub loaded: bool,
    /// The place that has (or last had) the keyboard.
    pub place: Place,
    /// The scrollbar thumb being dragged.
    pub thumb_drag: Option<Place>,
    pub covers: Covers,
}

impl AlbumGrid {
    pub fn new() -> AlbumGrid {
        AlbumGrid {
            stale: true,
            ..AlbumGrid::default()
        }
    }

    /// Album `i` of the shown ones.
    pub fn album(&self, i: usize) -> Option<&Album> {
        self.shown.get(i).and_then(|&a| self.list.get(a))
    }

    pub fn is_selected(&self, i: usize) -> bool {
        self.album(i)
            .is_some_and(|a| self.selected.contains(&a.key))
    }

    /// The selected albums' keys in display order.
    pub fn selected_keys(&self) -> Vec<u64> {
        self.shown
            .iter()
            .filter_map(|&a| self.list.get(a))
            .map(|a| a.key)
            .filter(|k| self.selected.contains(k))
            .collect()
    }

    /// The selected albums in display order.
    pub fn selected_albums(&self) -> Vec<&Album> {
        self.shown
            .iter()
            .filter_map(|&a| self.list.get(a))
            .filter(|a| self.selected.contains(&a.key))
            .collect()
    }

    /// New albums (an answer of the library): the shown ones follow, the
    /// selection keeps the albums still shown, the cursor its album.
    pub fn set_albums(&mut self, list: Arc<AlbumList>, member: Option<Vec<u32>>) {
        let cursor_key = self.album(self.cursor).map(|a| a.key);
        let anchor_key = self.album(self.anchor).map(|a| a.key);
        self.list = list;
        self.member = member;
        self.loaded = true;
        self.reorder(cursor_key, anchor_key);
    }

    /// Another order (`sort`): the cursor stays on its album.
    pub fn set_sort(&mut self, sort: Sort) {
        let cursor_key = self.album(self.cursor).map(|a| a.key);
        let anchor_key = self.album(self.anchor).map(|a| a.key);
        self.sort = sort;
        self.reorder(cursor_key, anchor_key);
    }

    fn reorder(&mut self, cursor_key: Option<u64>, anchor_key: Option<u64>) {
        self.shown = self.list.shown(self.sort, self.member.as_deref());
        let keys: HashSet<u64> = self
            .shown
            .iter()
            .filter_map(|&a| self.list.get(a))
            .map(|a| a.key)
            .collect();
        self.selected.retain(|k| keys.contains(k));
        let find = |key: Option<u64>| {
            key.and_then(|k| {
                self.shown
                    .iter()
                    .position(|&a| self.list.get(a).is_some_and(|x| x.key == k))
            })
        };
        let last = self.shown.len().saturating_sub(1);
        self.cursor = find(cursor_key).unwrap_or(self.cursor.min(last));
        self.anchor = find(anchor_key).unwrap_or(self.cursor);
    }
}

/// The parts of a grid in `area` and its tile geometry.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct GridRects {
    pub area: Rect,
    pub header: Rect,
    /// The tiles' viewport (short of the scrollbar).
    pub body: Rect,
    pub scrollbar: Rect,
    pub cols: usize,
    /// Width of one column; the cover is centred in it.
    pub cell_w: i32,
    /// Height of one row of tiles.
    pub row_h: i32,
    /// Cover side.
    pub cover: i32,
    /// Left edge of the first column.
    pub x0: i32,
    /// Space above the first row.
    pub top: i32,
}

/// The grid in `area` with tiles of `size` at `scale`.
pub fn layout(area: Rect, size: TileSize, s: f32) -> GridRects {
    let header_h = px(HEADER_H, s).min(area.h.max(0));
    let header = Rect::new(area.x, area.y, area.w, header_h);
    let below = Rect::new(
        area.x,
        header.bottom(),
        area.w,
        (area.bottom() - header.bottom()).max(0),
    );
    let sbw = px(SCROLLBAR, s).min(below.w);
    let body = Rect::new(below.x, below.y, (below.w - sbw).max(0), below.h);
    let scrollbar = Rect::new(body.right(), below.y, sbw, below.h);
    let pad = px(PAD, s);
    let gap = px(GAP, s);
    let avail = (body.w - 2 * pad).max(1);
    let want = px(size.cover(), s);
    let cols = ((avail + gap) / (want + gap)).max(1);
    let cover = if cols == 1 {
        want.min(avail).max(px(COVER_MIN, s).min(avail))
    } else {
        want
    };
    let row_h = cover + px(TEXT_GAP, s) + 2 * px(LINE_H, s) + px(ROW_GAP, s);
    GridRects {
        area,
        header,
        body,
        scrollbar,
        cols: cols as usize,
        cell_w: avail / cols,
        row_h: row_h.max(1),
        cover,
        x0: body.x + pad,
        top: pad,
    }
}

impl GridRects {
    /// Rows of `n` tiles.
    pub fn rows(&self, n: usize) -> usize {
        n.div_ceil(self.cols.max(1))
    }

    /// Height of all the rows of `n` tiles with the space above them.
    pub fn content_h(&self, n: usize) -> i32 {
        self.top + self.rows(n) as i32 * self.row_h
    }

    /// The largest scroll offset: on a row boundary, the last row in full.
    pub fn max_scroll(&self, n: usize) -> i32 {
        let over = (self.content_h(n) - self.body.h).max(0);
        let last = (self.rows(n) as i32 - 1).max(0) * self.row_h;
        ((over + self.row_h - 1) / self.row_h * self.row_h).min(last)
    }

    /// `y` in range and on the nearest row boundary.
    pub fn snap_scroll(&self, n: usize, y: i32) -> i32 {
        let max = self.max_scroll(n);
        ((y.clamp(0, max) + self.row_h / 2) / self.row_h * self.row_h).min(max)
    }

    /// Whole rows that fit in the viewport (at least one).
    pub fn page_rows(&self) -> usize {
        ((self.body.h - self.top) / self.row_h).max(1) as usize
    }

    /// The cover of tile `i` at scroll offset `scroll`.
    pub fn cover_rect(&self, i: usize, scroll: i32) -> Rect {
        let cols = self.cols.max(1);
        let (row, col) = ((i / cols) as i32, (i % cols) as i32);
        let x = self.x0 + col * self.cell_w + (self.cell_w - self.cover) / 2;
        let y = self.body.y + self.top + row * self.row_h - scroll;
        Rect::new(x, y, self.cover, self.cover)
    }

    /// Tile `i`'s hover / selection area: the cover and its two text lines.
    pub fn tile_rect(&self, i: usize, scroll: i32, s: f32) -> Rect {
        let c = self.cover_rect(i, scroll);
        let halo = px(HALO, s);
        let h = c.h + px(TEXT_GAP, s) + 2 * px(LINE_H, s);
        Rect::new(c.x - halo, c.y - halo, c.w + 2 * halo, h + 2 * halo)
    }

    /// The tiles that show (fully or in part) at `scroll`, as an index range.
    pub fn visible(&self, n: usize, scroll: i32) -> std::ops::Range<usize> {
        if n == 0 || self.body.h <= 0 {
            return 0..0;
        }
        let first_row = ((scroll - self.top).max(0) / self.row_h) as usize;
        let last_row = ((scroll + self.body.h - self.top).max(0) / self.row_h) as usize;
        let cols = self.cols.max(1);
        let from = (first_row * cols).min(n);
        let to = ((last_row + 1) * cols).min(n);
        from..to
    }

    /// The tile under (`x`, `y`) at `scroll`, if any.
    pub fn tile_at(&self, n: usize, scroll: i32, x: i32, y: i32, s: f32) -> Option<usize> {
        if !self.body.contains(x, y) {
            return None;
        }
        let cy = y - self.body.y - self.top + scroll;
        if cy < 0 || x < self.x0 {
            return None;
        }
        let row = (cy / self.row_h) as usize;
        let col = ((x - self.x0) / self.cell_w.max(1)) as usize;
        if col >= self.cols {
            return None;
        }
        let i = row * self.cols + col;
        (i < n && self.tile_rect(i, scroll, s).contains(x, y)).then_some(i)
    }

    /// The scrollbar thumb when the tiles overflow.
    pub fn thumb(&self, n: usize, scroll: i32, s: f32) -> Option<Rect> {
        if self.scrollbar.w <= 0 {
            return None;
        }
        // The whole-row maximum may scroll a little past the content.
        let content = self.content_h(n).max(self.max_scroll(n) + self.body.h);
        listview::thumb_rect(
            self.scrollbar,
            content.max(0) as u64,
            self.body.h,
            scroll as i64,
            true,
            s,
        )
    }
}

/// The tiles whose covers are worth having, nearest first, one per album:
/// those in view in each of `shown` (a place and its rects), then a screen
/// below, then a screen above them. The no-album tile has no cover.
pub fn cover_order(g: &AlbumGrid, shown: &[(Place, GridRects)]) -> Vec<usize> {
    let n = g.shown.len();
    let mut bands: [Vec<usize>; 3] = Default::default();
    for (p, r) in shown {
        let seen = r.visible(n, g.scroll[p.index()]);
        let ahead = (r.page_rows() + 1) * r.cols.max(1);
        let below = seen.end..(seen.end + ahead).min(n);
        let above = seen.start.saturating_sub(ahead)..seen.start;
        bands[0].extend(seen);
        bands[1].extend(below);
        bands[2].extend(above.rev());
    }
    let mut keys = HashSet::new();
    bands
        .into_iter()
        .flatten()
        .filter(|&i| {
            g.album(i)
                .is_some_and(|a| !a.is_none() && keys.insert(a.key))
        })
        .collect()
}

/// What the pointer is over in a grid.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Header,
    Tile(usize),
    /// The viewport away from any tile.
    Empty,
    Thumb,
    Track,
}

/// The part of the grid in `r` under (`x`, `y`).
pub fn part_at(r: &GridRects, g: &AlbumGrid, place: Place, x: i32, y: i32, s: f32) -> Option<Part> {
    if !r.area.contains(x, y) {
        return None;
    }
    if r.header.contains(x, y) {
        return Some(Part::Header);
    }
    let n = g.shown.len();
    let scroll = g.scroll[place.index()];
    if r.scrollbar.contains(x, y) {
        return Some(match r.thumb(n, scroll, s) {
            Some(t) if y >= t.y && y < t.bottom() => Part::Thumb,
            _ => Part::Track,
        });
    }
    Some(match r.tile_at(n, scroll, x, y, s) {
        Some(i) => Part::Tile(i),
        None => Part::Empty,
    })
}

/// What a paint of one grid needs besides its state.
pub struct GridView<'a> {
    pub grid: &'a AlbumGrid,
    pub place: Place,
    /// The keyboard is in this grid (and the window active).
    pub focused: bool,
    pub hover: Option<usize>,
    pub thumb_hover: bool,
    /// The playing album's key and whether it is paused.
    pub playing: Option<(u64, bool)>,
}

/// The header's left text: "Albums".
pub fn title() -> &'static str {
    crate::t!("grid.title")
}

/// The header's right text: how many albums show (of how many, when the filter
/// panel narrows them).
pub fn summary(g: &AlbumGrid) -> String {
    // An empty library says so under the header.
    if !g.loaded || g.list.is_empty() {
        return String::new();
    }
    match &g.member {
        Some(_) => crate::t!("grid.count_of", n = g.shown.len(), total = g.list.len()),
        None => crate::tn!("grid.count", g.shown.len()),
    }
}

/// The text lines of a tile: the album title and the album artist (the year
/// first when the grid is sorted by year); the tracks without an album show
/// "(no album)" and their number.
pub fn tile_lines(a: &Album, sort: Sort) -> (String, String) {
    if a.is_none() {
        return (
            crate::t!("filter.none.album").to_string(),
            crate::tn!("common.tracks", a.tracks),
        );
    }
    let artist = if a.artist.is_empty() {
        crate::t!("filter.none.artist").to_string()
    } else {
        a.artist.clone()
    };
    let second = if sort == Sort::Year && a.year > 0 {
        format!("{} \u{00B7} {artist}", a.year)
    } else {
        artist
    };
    (a.title.clone(), second)
}

pub fn draw(cx: &Ctx, area: Rect, v: &GridView) {
    let t = cx.t;
    let s = cx.s;
    let g = v.grid;
    cx.c.fill(area, t.surface);
    let r = layout(area, g.size, s);
    draw_header(cx, &r, g);
    let n = g.shown.len();
    let scroll = g.scroll[v.place.index()];
    cx.c.push_clip(r.body);
    for i in r.visible(n, scroll) {
        let tile = r.tile_rect(i, scroll, s);
        if !cx.c.painting(tile) {
            continue;
        }
        if let Some(a) = g.album(i) {
            draw_tile(cx, &r, v, i, a, scroll);
        }
    }
    cx.c.pop_clip();
    if g.loaded && n == 0 && r.body.h > 0 {
        let note = if g.list.is_empty() {
            crate::t!("grid.empty")
        } else {
            crate::t!("grid.no_match")
        };
        let pad = px(PAD, s) + px(HALO, s);
        let line = Rect::new(
            r.body.x + pad,
            r.body.y + pad,
            (r.body.w - 2 * pad).max(0),
            px(LINE_H, s),
        );
        cx.text(note, line, t.text_secondary);
    }
    let st = if g.thumb_drag == Some(v.place) {
        ScrollState::Drag
    } else if v.thumb_hover {
        ScrollState::Hover
    } else {
        ScrollState::Normal
    };
    listview::draw_scrollbar(cx, r.scrollbar, r.thumb(n, scroll, s), st);
}

fn draw_header(cx: &Ctx, r: &GridRects, g: &AlbumGrid) {
    let t = cx.t;
    let h = r.header;
    if h.h <= 0 {
        return;
    }
    let pad = px(PAD, cx.s) + px(2, cx.s);
    let text_r = Rect::new(h.x + pad, h.y, (h.w - 2 * pad).max(0), h.h - 1);
    let name = title();
    cx.c.text(name, text_r, &cx.style_w(t.text_secondary, W_SEMIBOLD));
    let summary = summary(g);
    if !summary.is_empty() {
        let x = text_r.x + cx.measure(name, W_SEMIBOLD) + px(GAP, cx.s);
        if x < text_r.right() {
            let sr = Rect::new(x, text_r.y, text_r.right() - x, text_r.h);
            cx.c.text(
                &summary,
                sr,
                &cx.style(t.text_secondary).align(Align::Right).tnum(true),
            );
        }
    }
    cx.c.hline(h.x, h.bottom() - 1, h.w, t.line_soft);
}

fn draw_tile(cx: &Ctx, r: &GridRects, v: &GridView, i: usize, a: &Album, scroll: i32) {
    let t = cx.t;
    let s = cx.s;
    let g = v.grid;
    let tile = r.tile_rect(i, scroll, s);
    let cover = r.cover_rect(i, scroll);
    let selected = g.selected.contains(&a.key);
    if selected {
        let bg = if v.focused {
            t.selection
        } else {
            t.selection_inactive
        };
        cx.fill_round(tile, cx.radius(), bg);
    } else if v.hover == Some(i) {
        cx.fill_round(tile, cx.radius(), t.hover_row);
    }
    match g.covers.get(a.key).filter(|_| !a.is_none()) {
        Some(img) => {
            let fit = crate::ui::art::fit_square(img, cover);
            if fit != cover {
                cx.c.fill(cover, t.chrome_bg);
            }
            cx.c.image(img, fit);
        }
        None => draw_placeholder(cx, cover),
    }
    if selected {
        let w = px(2, s).max(1);
        cx.c.frame(
            Rect::new(cover.x - w, cover.y - w, cover.w + 2 * w, cover.h + 2 * w),
            t.accent,
            w,
        );
    }
    if let Some((_, paused)) = v.playing.filter(|(k, _)| *k == a.key) {
        draw_playing_mark(cx, cover, paused);
    }
    let (first, second) = tile_lines(a, g.sort);
    let text = if selected { t.selection_text } else { t.text };
    let line = px(LINE_H, s);
    let l1 = Rect::new(cover.x, cover.bottom() + px(TEXT_GAP, s), cover.w, line);
    let l2 = Rect::new(cover.x, l1.bottom(), cover.w, line);
    cx.c.text(&first, l1, &cx.style_w(text, W_SEMIBOLD));
    cx.c.text(&second, l2, &cx.style(t.text_secondary).tnum(true));
    if v.focused && i == g.cursor {
        cx.round_frame(tile, cx.radius(), t.focus);
    }
}

/// A cover still loading, or an album without one: a calm square with a disc.
pub fn draw_placeholder(cx: &Ctx, r: Rect) {
    let t = cx.t;
    cx.c.fill(r, t.chrome_bg);
    cx.c.frame(r, t.line_soft, 1);
    let cx_ = r.x as f32 + r.w as f32 / 2.0;
    let cy = r.y as f32 + r.h as f32 / 2.0;
    let d = r.w.min(r.h) as f32;
    let stroke = (cx.s * 1.5).max(1.0);
    let disc = [
        Shape::Circle {
            cx: cx_,
            cy,
            r: d * 0.28,
            stroke,
        },
        Shape::Circle {
            cx: cx_,
            cy,
            r: (d * 0.07).max(1.5),
            stroke: 0.0,
        },
    ];
    cx.c.shapes(&disc, 0.0, 0.0, 1.0, t.line);
}

/// The playing album's mark: an accent disc with the play (or pause) glyph in
/// the cover's lower right corner.
fn draw_playing_mark(cx: &Ctx, cover: Rect, paused: bool) {
    let t = cx.t;
    let d = px(MARK, cx.s).min(cover.w / 2);
    if d < px(10, cx.s) {
        return;
    }
    let inset = px(6, cx.s).min(cover.w / 8);
    let r = Rect::new(cover.right() - inset - d, cover.bottom() - inset - d, d, d);
    cx.disc(
        r.x as f32 + d as f32 / 2.0,
        r.y as f32 + d as f32 / 2.0,
        d as f32,
        t.accent,
    );
    let glyph = if paused {
        icons::MARK_PAUSED
    } else {
        icons::MARK_PLAYING
    };
    cx.icon(glyph, r, t.surface);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::albums::{AlbumIndex, AlbumSource};

    fn grid(n: usize) -> AlbumGrid {
        let rows: Vec<(i64, String, String)> = (0..n)
            .map(|i| {
                (
                    i as i64,
                    format!("Album {i:03}"),
                    format!("Artist {}", i % 4),
                )
            })
            .collect();
        let ix = AlbumIndex::build(rows.iter().map(|(id, album, artist)| {
            (
                *id,
                AlbumSource {
                    artist,
                    album,
                    added: *id,
                    ..AlbumSource::default()
                },
            )
        }));
        let mut g = AlbumGrid::new();
        g.set_albums(ix.list.clone(), None);
        g
    }

    #[test]
    fn tiles_fill_the_width() {
        // A 180 px column (the custom layout's narrowest): one tile per row at
        // every size and both scales, the cover inside the column.
        for s in [1.0, 1.5] {
            let col = Rect::new(0, 50, px(180, s), px(400, s));
            for size in TileSize::ALL {
                let r = layout(col, size, s);
                assert_eq!(r.cols, 1, "{size:?} at {s}");
                let c = r.cover_rect(0, 0);
                assert!(
                    c.x >= col.x && c.right() <= r.body.right(),
                    "{size:?} {c:?}"
                );
                assert!(r.tile_rect(0, 0, s).right() <= r.body.right());
                assert!(c.w <= px(size.cover(), s));
                assert_eq!(r.scrollbar.right(), col.right());
            }
            // Large shrinks to the column, the others keep their size.
            let large = layout(col, TileSize::Large, s);
            assert!(large.cover < px(176, s));
            assert_eq!(layout(col, TileSize::Small, s).cover, px(96, s));
        }
        // Wider areas take more columns; the leftover is shared.
        let wide = Rect::new(100, 0, 880, 600);
        let counts: Vec<usize> = TileSize::ALL
            .iter()
            .map(|z| layout(wide, *z, 1.0).cols)
            .collect();
        assert_eq!(counts, vec![8, 6, 4]);
        let r = layout(wide, TileSize::Medium, 1.0);
        // 880 − 12 scrollbar − 2 × 8 padding = 852: six columns of 142.
        assert_eq!((r.cell_w, r.cover, r.x0), (142, 128, 108));
        let last = r.cover_rect(5, 0);
        assert!(last.right() <= r.body.right() - px(PAD, 1.0));
        assert_eq!(r.row_h, 128 + 6 + 32 + 10);
        // At 1.5 the same physical width fits fewer, larger tiles.
        let r15 = layout(wide, TileSize::Medium, 1.5);
        assert_eq!((r15.cols, r15.cover), (4, 192));
        // Too narrow for any tile: the cover takes what there is.
        let tiny = layout(Rect::new(0, 0, 60, 300), TileSize::Medium, 1.0);
        assert_eq!(tiny.cols, 1);
        assert_eq!(tiny.cover, 60 - 12 - 16);
    }

    #[test]
    fn scrolling_by_whole_rows() {
        let r = layout(Rect::new(0, 0, 452, 422), TileSize::Medium, 1.0);
        // 452 − 12 − 16 = 424: three columns; rows of 176 in a 400 px body.
        assert_eq!((r.cols, r.row_h, r.body.h), (3, 176, 400));
        assert_eq!(r.rows(10), 4);
        assert_eq!(r.content_h(10), 8 + 4 * 176);
        assert_eq!(r.max_scroll(10), 2 * 176);
        assert_eq!(r.max_scroll(3), 0);
        assert_eq!(r.snap_scroll(10, 100), 176);
        assert_eq!(r.snap_scroll(10, 80), 0);
        assert_eq!(r.snap_scroll(10, 9999), 352);
        assert_eq!(r.page_rows(), 2);
        assert_eq!(r.visible(10, 0), 0..9);
        // Row 0 still shows its gap below the text.
        assert_eq!(r.visible(10, 176), 0..10);
        assert_eq!(r.visible(10, 352), 3..10);
        assert!(r.thumb(10, 0, 1.0).is_some());
        assert!(r.thumb(3, 0, 1.0).is_none());
    }

    #[test]
    fn hit_testing() {
        let g = grid(10);
        let area = Rect::new(0, 0, 452, 422);
        let r = layout(area, TileSize::Medium, 1.0);
        let at = |x: i32, y: i32| part_at(&r, &g, Place::Panel, x, y, 1.0);
        assert_eq!(at(10, 5), Some(Part::Header));
        let c0 = r.cover_rect(0, 0);
        assert_eq!(at(c0.x + 5, c0.y + 5), Some(Part::Tile(0)));
        let c4 = r.cover_rect(4, 0);
        assert_eq!(
            at(c4.x + 5, c4.bottom() + 20),
            Some(Part::Tile(4)),
            "the title"
        );
        // Between two tiles, below the last one, outside the grid.
        let gap_x = (r.cover_rect(0, 0).right() + r.cover_rect(1, 0).x) / 2;
        assert_eq!(at(gap_x, c0.y + 5), Some(Part::Empty));
        assert_eq!(
            at(r.scrollbar.x + 2, r.scrollbar.bottom() - 2),
            Some(Part::Track)
        );
        let th = r.thumb(10, 0, 1.0).expect("thumb");
        assert_eq!(at(th.x + 1, th.y + 1), Some(Part::Thumb));
        assert_eq!(at(500, 10), None);
        // Scrolled one row: the second row's first tile is at the top.
        let mut g2 = grid(10);
        g2.scroll[0] = r.row_h;
        let p = part_at(&r, &g2, Place::Panel, c0.x + 5, c0.y + 5, 1.0);
        assert_eq!(p, Some(Part::Tile(3)));
        // The centre view keeps its own offset.
        let p = part_at(&r, &g2, Place::Center, c0.x + 5, c0.y + 5, 1.0);
        assert_eq!(p, Some(Part::Tile(0)));
    }

    #[test]
    fn albums_selection_and_order() {
        let mut g = grid(6);
        assert_eq!(g.shown.len(), 6);
        assert_eq!(g.album(0).map(|a| a.title.as_str()), Some("Album 000"));
        let k3 = g.album(3).map(|a| a.key).unwrap_or_default();
        let k5 = g.album(5).map(|a| a.key).unwrap_or_default();
        g.selected.extend([k3, k5]);
        g.cursor = 3;
        // Date added, newest first: the cursor follows its album.
        g.set_sort(Sort::Added);
        assert_eq!(g.album(0).map(|a| a.title.as_str()), Some("Album 005"));
        assert_eq!(g.cursor, 2);
        assert_eq!(g.selected_keys(), vec![k5, k3]);
        // The filter narrows to two albums: the selection keeps what is shown.
        let list = g.list.clone();
        g.set_albums(list, Some(vec![3, 1]));
        assert_eq!(g.shown.len(), 2);
        assert_eq!(g.selected_keys(), vec![k3]);
        assert_eq!(g.album(g.cursor).map(|a| a.key), Some(k3));
        assert_eq!(summary(&g), crate::t!("grid.count_of", n = 2, total = 6));
        g.set_albums(g.list.clone(), None);
        assert_eq!(summary(&g), crate::tn!("grid.count", 6));
    }

    #[test]
    fn covers_load_in_view_first() {
        let mut g = grid(40);
        let r = layout(Rect::new(0, 0, 452, 422), TileSize::Medium, 1.0);
        // Rows of three, two in view: in view, then a screen (three rows) below.
        g.scroll[0] = 3 * r.row_h;
        let order = cover_order(&g, &[(Place::Panel, r)]);
        let seen = r.visible(40, g.scroll[0]);
        assert_eq!(
            &order[..seen.len()],
            seen.clone().collect::<Vec<_>>().as_slice()
        );
        let ahead = (r.page_rows() + 1) * 3;
        assert_eq!(order[seen.len()], seen.end);
        assert_eq!(order.len(), seen.len() + ahead + seen.start.min(ahead));
        // Hidden: nothing.
        assert!(cover_order(&g, &[]).is_empty());
    }

    #[test]
    fn covers_stay_within_their_budget() {
        let img = |id: u64| PixelImage {
            w: 10,
            h: 10,
            data: vec![0; 400],
            id,
        };
        let mut c = Covers::default();
        for k in 0..10 {
            c.put(k, img(k), 2000, 2);
        }
        // Five fit in 2000 bytes; the oldest went.
        assert_eq!((c.len(), c.bytes()), (5, 2000));
        assert!(c.get(0).is_none() && c.get(9).is_some());
        // A touched cover stays, the next oldest goes.
        assert!(c.touch(5));
        c.put(10, img(10), 2000, 2);
        assert!(c.get(5).is_some() && c.get(6).is_none());
        // `keep` wins over the budget (the visible tiles).
        c.put(11, img(11), 0, 3);
        assert_eq!(c.len(), 3);
        assert!(!c.touch(99));
        assert_eq!(c.image_ids().count(), 3);
        c.clear();
        assert!(c.is_empty() && c.bytes() == 0);
    }

    #[test]
    fn tile_texts() {
        let a = Album {
            key: 7,
            title: "Low Tide Radio".into(),
            artist: "Northern Static".into(),
            year: 2019,
            tracks: 9,
            ..Album::default()
        };
        assert_eq!(
            tile_lines(&a, Sort::Album),
            ("Low Tide Radio".to_string(), "Northern Static".to_string())
        );
        assert_eq!(
            tile_lines(&a, Sort::Year).1,
            "2019 \u{00B7} Northern Static"
        );
        let none = Album {
            key: crate::library::albums::NO_ALBUM,
            tracks: 3,
            ..Album::default()
        };
        let (t1, t2) = tile_lines(&none, Sort::Album);
        assert_eq!(t1, crate::t!("filter.none.album"));
        assert_eq!(t2, crate::tn!("common.tracks", 3));
        for z in TileSize::ALL {
            assert_eq!(TileSize::parse(z.key()), Some(z));
        }
        assert_eq!(TileSize::parse("huge"), None);
        assert_eq!(TileSize::Large.cover_px(1.5), 264);
    }
}
