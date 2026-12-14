//! The playlist manager (Faz 40): every playlist in one list, as a custom
//! layout panel and as a pane docked beside the playlist in layouts A and B
//! (View › Playlist manager).
//!
//! A search box on top narrows the rows by name, as in the filter panel. Each
//! row has two lines: a glyph (the magnifier for an autoplaylist, a playlist
//! glyph for the others), the name and, for the playing playlist, the accent
//! play / pause mark the album grid uses; under them the track count and the
//! total length. The active playlist is the selection. The order is the tab
//! order ("Manual order", which a drag changes) or by name, by track count
//! (most first) or by date created (newest first). The rows scroll by whole
//! rows.

use super::controls;
use super::facets::{self, SearchRects};
use super::listview::{self, ScrollState};
use crate::app::model::{Model, PlayStatus};
use crate::geom::{px, Rect};
use crate::playlist::model::Kind;
use crate::sys::d2d::Align;
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::icons;
use crate::util::text::{fold, format_duration, natural_cmp};

/// Header strip over the rows (the filter panel's list headers' height).
pub const HEADER_H: i32 = 22;
/// One row: the name line over the count line.
pub const ROW_H: i32 = 36;
/// One text line of a row.
pub const LINE_H: i32 = 16;
/// Left and right padding of a row.
pub const PAD: i32 = 8;
/// The glyph before the name, and the gap after it.
pub const ICON: i32 = 16;
pub const ICON_GAP: i32 = 6;
/// The playing mark after the name.
pub const MARK: i32 = 14;
/// Layout B's thin scrollbar.
pub const SCROLLBAR: i32 = crate::ui::layout_b::SCROLLBAR;

/// The order of the rows (the context menu › Sort by).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Hash)]
pub enum Sort {
    /// The tab order; dragging a row changes it (and the tabs).
    #[default]
    Manual,
    Name,
    /// Most tracks first.
    Tracks,
    /// Newest first; playlists of unknown age last, in tab order.
    Created,
}

impl Sort {
    pub const ALL: [Sort; 4] = [Sort::Manual, Sort::Name, Sort::Tracks, Sort::Created];

    /// The `state.toml` value (`[playlist_manager] sort`).
    pub fn key(self) -> &'static str {
        match self {
            Sort::Manual => "manual",
            Sort::Name => "name",
            Sort::Tracks => "tracks",
            Sort::Created => "created",
        }
    }

    pub fn parse(s: &str) -> Option<Sort> {
        let s = s.trim();
        Sort::ALL
            .into_iter()
            .find(|o| o.key().eq_ignore_ascii_case(s))
    }

    pub fn label(self) -> &'static str {
        match self {
            Sort::Manual => crate::t!("plman.sort_manual"),
            Sort::Name => crate::t!("plman.sort_name"),
            Sort::Tracks => crate::t!("plman.sort_tracks"),
            Sort::Created => crate::t!("plman.sort_created"),
        }
    }
}

/// Track count and total length of one playlist, with what they were counted
/// for: (file id, revision, length, tracks in the store).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub tracks: usize,
    pub ms: u64,
    key: Option<(u32, u64, usize, usize)>,
}

/// The manager's state (`UiState::plman`).
#[derive(Clone, Debug, PartialEq)]
pub struct Manager {
    /// View › Playlist manager: docked beside the playlist in layouts A and B.
    pub docked: bool,
    /// The docked width (design units).
    pub width: i32,
    pub sort: Sort,
    /// The search box's text: the rows whose name holds it show.
    pub search: String,
    pub search_focused: bool,
    /// Scroll offset (pixels, on a row boundary).
    pub scroll: i32,
    /// Playlist indices in the order shown (sorted, narrowed), from
    /// [`Manager::update`].
    pub order: Vec<usize>,
    /// Per playlist (by index).
    pub stats: Vec<Stat>,
    /// Tracks dragged over this playlist's row (by index): the drop target.
    pub drop: Option<usize>,
    /// The playlist whose row is being renamed.
    pub renaming: Option<usize>,
    pub thumb_drag: bool,
}

impl Default for Manager {
    fn default() -> Manager {
        Manager {
            docked: false,
            width: crate::ui::layout::m::DOCK_DEFAULT,
            sort: Sort::Manual,
            search: String::new(),
            search_focused: false,
            scroll: 0,
            order: Vec::new(),
            stats: Vec::new(),
            drop: None,
            renaming: None,
            thumb_drag: false,
        }
    }
}

impl Manager {
    /// Counts the playlists that changed and orders the rows.
    pub fn update(&mut self, m: &Model) {
        let n = m.playlists.len();
        self.stats.resize(n, Stat::default());
        let in_store = m.store.len();
        for (p, st) in m.playlists.iter().zip(self.stats.iter_mut()) {
            let key = Some((p.file_id, p.rev(), p.items.len(), in_store));
            if st.key != key {
                *st = Stat {
                    tracks: p.items.len(),
                    ms: p
                        .items
                        .iter()
                        .filter_map(|id| m.store.get(*id))
                        .map(|t| t.duration_ms)
                        .sum(),
                    key,
                };
            }
        }
        self.order = order(m, &self.stats, self.sort, &self.search);
        self.renaming = self.renaming.filter(|&r| r < n);
        self.drop = self.drop.filter(|&d| d < n);
    }

    /// The row (display index) of playlist `pl`, when it shows.
    pub fn row_of(&self, pl: usize) -> Option<usize> {
        self.order.iter().position(|&p| p == pl)
    }

    /// Counted lengths are dropped (track lengths changed in place).
    pub fn forget(&mut self) {
        for s in &mut self.stats {
            s.key = None;
        }
    }
}

/// Playlist indices in the order `sort` gives, narrowed to the names holding
/// `search` (case and accents ignored).
pub fn order(m: &Model, stats: &[Stat], sort: Sort, search: &str) -> Vec<usize> {
    let needle = fold(search.trim());
    let mut out: Vec<usize> = (0..m.playlists.len())
        .filter(|&i| needle.is_empty() || fold(&m.playlists[i].name).contains(&needle))
        .collect();
    let tracks = |i: usize| stats.get(i).map_or(0, |s| s.tracks);
    match sort {
        Sort::Manual => {}
        Sort::Name => {
            let keys: Vec<String> = m.playlists.iter().map(|p| fold(&p.name)).collect();
            out.sort_by(|&a, &b| natural_cmp(&keys[a], &keys[b]).then(a.cmp(&b)));
        }
        Sort::Tracks => out.sort_by(|&a, &b| tracks(b).cmp(&tracks(a)).then(a.cmp(&b))),
        Sort::Created => out.sort_by(|&a, &b| {
            let (ca, cb) = (m.playlists[a].created, m.playlists[b].created);
            cb.cmp(&ca).then(a.cmp(&b))
        }),
    }
    out
}

/// The playlist playing (or paused) and whether it is paused.
pub fn playing(m: &Model) -> Option<(usize, bool)> {
    if m.status == PlayStatus::Stopped {
        return None;
    }
    let pl = m.now.as_ref()?.playlist?;
    Some((pl, m.status == PlayStatus::Paused))
}

/// The parts of the manager in `area`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Rects {
    pub area: Rect,
    pub search: SearchRects,
    pub header: Rect,
    /// The rows' viewport, short of the scrollbar.
    pub body: Rect,
    /// Zero width while the rows fit.
    pub scrollbar: Rect,
    pub row_h: i32,
    pub rows: usize,
}

/// Places the search box, the header and `rows` rows in `area`.
pub fn layout(area: Rect, rows: usize, s: f32) -> Rects {
    let search = facets::search_box(area, s);
    let below = search.lists;
    let hh = px(HEADER_H, s).min(below.h.max(0));
    let header = Rect::new(below.x, below.y, below.w, hh);
    let view = Rect::new(
        below.x,
        header.bottom(),
        below.w,
        (below.bottom() - header.bottom()).max(0),
    );
    let row_h = px(ROW_H, s).max(1);
    let fits = rows as i64 * row_h as i64 <= view.h as i64;
    let sb = if fits {
        0
    } else {
        px(SCROLLBAR, s).min(view.w)
    };
    Rects {
        area,
        search,
        header,
        body: Rect::new(view.x, view.y, view.w - sb, view.h),
        scrollbar: Rect::new(view.right() - sb, view.y, sb, view.h),
        row_h,
        rows,
    }
}

impl Rects {
    /// Largest scroll offset: on a row boundary, the last row in full view.
    pub fn max_scroll(&self) -> i32 {
        let rh = self.row_h;
        let over = (self.rows as i32 * rh - self.body.h).max(0);
        let last = (self.rows as i32 - 1).max(0) * rh;
        ((over + rh - 1) / rh * rh).min(last)
    }

    /// `y` in range and on the nearest row boundary.
    pub fn snap(&self, y: i32) -> i32 {
        let rh = self.row_h;
        let max = self.max_scroll();
        ((y.clamp(0, max) + rh / 2) / rh * rh).min(max)
    }

    /// Row `k` (display index) at `scroll`.
    pub fn row_rect(&self, k: usize, scroll: i32) -> Rect {
        Rect::new(
            self.body.x,
            self.body.y + k as i32 * self.row_h - scroll,
            self.body.w,
            self.row_h,
        )
    }

    /// Display rows in view at `scroll`.
    pub fn visible(&self, scroll: i32) -> std::ops::Range<usize> {
        if self.body.h <= 0 {
            return 0..0;
        }
        let first = (scroll / self.row_h).max(0) as usize;
        let last = ((scroll + self.body.h + self.row_h - 1) / self.row_h).max(0) as usize;
        first.min(self.rows)..last.min(self.rows)
    }

    /// The display row under `y`.
    pub fn row_at(&self, y: i32, scroll: i32) -> Option<usize> {
        if y < self.body.y || y >= self.body.bottom() {
            return None;
        }
        let k = ((y - self.body.y + scroll) / self.row_h) as usize;
        (k < self.rows).then_some(k)
    }

    /// Whole rows in view (at least one).
    pub fn page_rows(&self) -> usize {
        (self.body.h / self.row_h).max(1) as usize
    }

    /// The scrollbar thumb while the rows overflow.
    pub fn thumb(&self, scroll: i32, s: f32) -> Option<Rect> {
        if self.scrollbar.w <= 0 {
            return None;
        }
        let content = (self.rows as i32 * self.row_h).max(self.max_scroll() + self.body.h);
        listview::thumb_rect(
            self.scrollbar,
            content.max(0) as u64,
            self.body.h,
            scroll as i64,
            true,
            s,
        )
    }

    /// The name line of row `k`: where the rename box goes (from the glyph's
    /// right to the row's padding, inside the row's 1 px focus frame).
    pub fn name_rect(&self, k: usize, scroll: i32, s: f32) -> Rect {
        let r = self.row_rect(k, scroll);
        let x = r.x + px(PAD, s) + px(ICON, s) + px(ICON_GAP, s) - px(4, s);
        let top = r.y + px(1, s).max(1);
        let h = px(LINE_H, s) + px(4, s);
        Rect::new(x, top, (r.right() - px(PAD, s) - x).max(0), h)
    }
}

/// What the pointer is over in the manager.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// The search box (where its EDIT does not cover it).
    Search,
    Header,
    /// The row of playlist `.0` (index into the playlists).
    Row(usize),
    /// The viewport below the last row.
    Empty,
    Thumb,
    Track,
}

/// The part of the manager in `r` under (`x`, `y`).
pub fn part_at(r: &Rects, mgr: &Manager, x: i32, y: i32, s: f32) -> Option<Part> {
    if !r.area.contains(x, y) {
        return None;
    }
    if r.search.frame.contains(x, y) {
        return Some(Part::Search);
    }
    if y < r.header.y {
        return Some(Part::Header);
    }
    if r.header.contains(x, y) {
        return Some(Part::Header);
    }
    if r.scrollbar.w > 0 && r.scrollbar.contains(x, y) {
        let on_thumb = r.thumb(mgr.scroll, s).is_some_and(|t| t.contains(x, y));
        return Some(if on_thumb { Part::Thumb } else { Part::Track });
    }
    match r.row_at(y, mgr.scroll).and_then(|k| mgr.order.get(k)) {
        Some(&pl) => Some(Part::Row(pl)),
        None => Some(Part::Empty),
    }
}

/// The panel's title ("Playlists").
pub fn title() -> &'static str {
    crate::t!("plman.title")
}

/// The search box's cue ("Search playlists").
pub fn search_cue() -> &'static str {
    crate::t!("plman.search_cue")
}

/// The header's right side: the count, or "n of total" while the search box
/// narrows the rows.
pub fn summary(mgr: &Manager, total: usize) -> String {
    let n = mgr.order.len();
    if mgr.search.trim().is_empty() {
        crate::tn!("plman.count", n)
    } else {
        crate::t!("plman.count_of", n = n, total = total)
    }
}

/// [`summary`] in figures only ("5", "1/5"), for a header too narrow for the
/// words (Faz 50).
pub fn summary_short(mgr: &Manager, total: usize) -> String {
    let n = mgr.order.len();
    if mgr.search.trim().is_empty() {
        n.to_string()
    } else {
        format!("{n}/{total}")
    }
}

/// A row's second line: "12 tracks · 54:12" (the length left out while it is 0).
pub fn details(st: &Stat) -> String {
    let count = crate::tn!("common.tracks", st.tracks);
    if st.ms == 0 {
        count
    } else {
        format!("{count} \u{00B7} {}", format_duration(st.ms))
    }
}

/// What the manager draws besides its own state.
pub struct View<'a> {
    pub mgr: &'a Manager,
    pub m: &'a Model,
    /// The window and the manager have the keyboard.
    pub focused: bool,
    pub hover: Option<Part>,
}

pub fn draw(cx: &Ctx, area: Rect, v: &View) {
    let t = cx.t;
    let s = cx.s;
    let mgr = v.mgr;
    cx.c.fill(area, t.surface);
    let r = layout(area, mgr.order.len(), s);
    draw_search(cx, &r, v);
    draw_header(cx, &r, v);
    cx.c.push_clip(r.body);
    let playing = playing(v.m);
    for k in r.visible(mgr.scroll) {
        let row = r.row_rect(k, mgr.scroll);
        if !cx.c.painting(row) {
            continue;
        }
        if let Some(&pl) = mgr.order.get(k) {
            draw_row(cx, &r, v, k, pl, playing);
        }
    }
    cx.c.pop_clip();
    if mgr.order.is_empty() && r.body.h > 0 {
        let pad = px(PAD, s) + px(2, s);
        let line = Rect::new(
            r.body.x + pad,
            r.body.y + px(PAD, s),
            (r.body.w - 2 * pad).max(0),
            px(LINE_H, s),
        );
        cx.text(crate::t!("plman.no_match"), line, t.text_secondary);
    }
    if r.scrollbar.w > 0 {
        let st = if mgr.thumb_drag {
            ScrollState::Drag
        } else if v.hover == Some(Part::Thumb) {
            ScrollState::Hover
        } else {
            ScrollState::Normal
        };
        listview::draw_scrollbar(cx, r.scrollbar, r.thumb(mgr.scroll, s), st);
    }
}

fn draw_search(cx: &Ctx, r: &Rects, v: &View) {
    let t = cx.t;
    let b = r.search;
    if b.frame.h <= 0 || b.frame.w <= 0 {
        return;
    }
    controls::draw_search_frame(cx, b.frame, v.focused && v.mgr.search_focused);
    cx.icon(icons::SEARCH, b.icon, t.text_secondary);
    let line = controls::edit_line_rect(b.edit, cx.s);
    if v.mgr.search.is_empty() {
        cx.c.text(search_cue(), line, &cx.style(t.text_secondary));
    } else {
        cx.c.text(&v.mgr.search, line, &cx.style(t.text));
    }
}

fn draw_header(cx: &Ctx, r: &Rects, v: &View) {
    let t = cx.t;
    let h = r.header;
    if h.h <= 0 {
        return;
    }
    let pad = px(PAD, cx.s) + px(2, cx.s);
    let text_r = Rect::new(h.x + pad, h.y, (h.w - 2 * pad).max(0), h.h - 1);
    let name = title();
    cx.c.text(name, text_r, &cx.style_w(t.text_secondary, W_SEMIBOLD));
    let mut summary = summary(v.mgr, v.m.playlists.len());
    let x = text_r.x + cx.measure(name, W_SEMIBOLD) + px(8, cx.s);
    if cx.measure(&summary, W_REGULAR) > text_r.right() - x {
        summary = summary_short(v.mgr, v.m.playlists.len());
    }
    if x < text_r.right() {
        let sr = Rect::new(x, text_r.y, text_r.right() - x, text_r.h);
        cx.c.text(
            &summary,
            sr,
            &cx.style(t.text_secondary).align(Align::Right).tnum(true),
        );
    }
    cx.c.hline(h.x, h.bottom() - 1, h.w, t.line);
}

fn draw_row(cx: &Ctx, r: &Rects, v: &View, k: usize, pl: usize, playing: Option<(usize, bool)>) {
    let t = cx.t;
    let s = cx.s;
    let mgr = v.mgr;
    let Some(p) = v.m.playlists.get(pl) else {
        return;
    };
    let row = r.row_rect(k, mgr.scroll);
    let selected = pl == v.m.active;
    let on = selected && v.focused && !mgr.search_focused;
    let target = mgr.drop == Some(pl);
    let bg = if on {
        Some(t.selection)
    } else if selected {
        Some(t.selection_inactive)
    } else if target || v.hover == Some(Part::Row(pl)) {
        Some(t.hover_row)
    } else {
        None
    };
    if let Some(bg) = bg {
        cx.c.fill(row, bg);
    }
    let renaming = mgr.renaming == Some(pl);
    if target {
        // A drop target: the accent frame of the playlist's insertion mark.
        let w = px(2, s).max(1);
        cx.c.frame(row.inset_all(1), t.accent, w);
    } else if on && !renaming {
        let f = row.inset_all(1);
        if t.focus_dotted {
            cx.c.dotted_frame(f, t.focus_on_selection);
        } else {
            cx.c.frame(f, t.accent, 1);
        }
    }
    let (text, secondary) = if on {
        (t.selection_text, t.selection_text)
    } else {
        (t.text, t.text_secondary)
    };
    let pad = px(PAD, s);
    let line = px(LINE_H, s);
    let top = row.y + (row.h - 2 * line) / 2;
    let l1 = Rect::new(row.x + pad, top, (row.w - 2 * pad).max(0), line);
    let l2 = Rect::new(l1.x, top + line, l1.w, line);
    let icon = px(ICON, s);
    let glyph = if matches!(p.kind, Kind::Auto { .. }) {
        icons::SEARCH
    } else {
        icons::PLAYLIST
    };
    cx.icon(
        glyph,
        Rect::new(l1.x, l1.y + (line - icon) / 2, icon, icon),
        secondary,
    );
    let name_x = l1.x + icon + px(ICON_GAP, s);
    let mut name_right = l1.right();
    if let Some((_, paused)) = playing.filter(|(i, _)| *i == pl) {
        let d = px(MARK, s);
        let mr = Rect::new(l1.right() - d, l1.y + (line - d) / 2, d, d);
        cx.disc(
            mr.x as f32 + d as f32 / 2.0,
            mr.y as f32 + d as f32 / 2.0,
            d as f32,
            t.accent,
        );
        let glyph = if paused {
            icons::MARK_PAUSED
        } else {
            icons::MARK_PLAYING
        };
        cx.icon(glyph, mr, t.surface);
        name_right = mr.x - px(6, s);
    }
    if renaming {
        draw_rename(cx, r.name_rect(k, mgr.scroll, s), &p.name);
    } else if name_right > name_x {
        let weight = if selected { W_SEMIBOLD } else { W_REGULAR };
        cx.c.text(
            &p.name,
            Rect::new(name_x, l1.y, name_right - name_x, line),
            &cx.style_w(text, weight),
        );
    }
    if let Some(st) = mgr.stats.get(pl) {
        let x = name_x;
        if l2.right() > x {
            cx.c.text(
                &details(st),
                Rect::new(x, l2.y, l2.right() - x, line),
                &cx.style(secondary).tnum(true),
            );
        }
    }
}

/// The rename box over a row's name line: the EDIT's background and an accent
/// frame; the name under the native EDIT, all selected as it opens (what the
/// snapshots show).
fn draw_rename(cx: &Ctx, r: Rect, name: &str) {
    let t = cx.t;
    cx.c.fill(r, t.control_bg);
    cx.c.frame(r, t.accent, 1);
    let inner = edit_rect(r, cx.s);
    let w = (cx.measure(name, W_REGULAR) + 1).min(inner.w);
    let line = Rect::new(inner.x, r.y + 2, w, (r.h - 4).max(0));
    cx.c.fill(line, t.selection);
    cx.c.text(name, inner, &cx.style(t.selection_text));
}

/// The native rename EDIT inside the rename box `r` (its frame and a little
/// padding left out).
pub fn edit_rect(r: Rect, s: f32) -> Rect {
    let x = px(3, s);
    r.inset(1, x, 1, x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::track::TrackInfo;
    use crate::playlist::model::Playlist;

    /// Four playlists: "beta" (2 tracks, 3 s), "Alpha" (auto, 1 track), "gamma
    /// 10" (empty), "gamma 9" (3 tracks).
    fn model() -> Model {
        let mut m = Model::new();
        let mut id = |path: &str, ms: u64| {
            m.store.upsert(TrackInfo {
                path: path.into(),
                duration_ms: ms,
                ..TrackInfo::default()
            })
        };
        let (a, b, c) = (
            id(r"C:\m\a.flac", 1_000),
            id(r"C:\m\b.flac", 2_000),
            id(r"C:\m\c.flac", 60_000),
        );
        let mut beta = Playlist::with_items("beta", vec![a, b]);
        beta.created = 300;
        let mut alpha = Playlist::with_items("Alpha", vec![c]);
        alpha.kind = Kind::Auto {
            query: "rating >= 4".into(),
            sort: String::new(),
        };
        alpha.created = 100;
        let g10 = Playlist::new("gamma 10");
        let mut g9 = Playlist::with_items("gamma 9", vec![a, b, c]);
        g9.created = 200;
        m.playlists = vec![beta, alpha, g10, g9];
        for (i, p) in m.playlists.iter_mut().enumerate() {
            p.file_id = i as u32 + 1;
        }
        m
    }

    fn names(m: &Model, order: &[usize]) -> Vec<String> {
        order.iter().map(|&i| m.playlists[i].name.clone()).collect()
    }

    #[test]
    fn counts_and_lengths() {
        let m = model();
        let mut g = Manager::default();
        g.update(&m);
        let got: Vec<(usize, u64)> = g.stats.iter().map(|s| (s.tracks, s.ms)).collect();
        assert_eq!(got, [(2, 3_000), (1, 60_000), (0, 0), (3, 63_000)]);
        // (The interface language is the process's: compare with its texts.)
        let tracks = |n: usize| crate::tn!("common.tracks", n);
        assert_eq!(details(&g.stats[0]), format!("{} \u{00B7} 0:03", tracks(2)));
        assert_eq!(details(&g.stats[2]), tracks(0));
        assert_eq!(details(&g.stats[1]), format!("{} \u{00B7} 1:00", tracks(1)));
    }

    #[test]
    fn counts_follow_the_playlists() {
        let mut m = model();
        let mut g = Manager::default();
        g.update(&m);
        let extra = m.playlists[0].items[0];
        m.playlists[2].items.push(extra);
        m.playlists[2].touch();
        g.update(&m);
        assert_eq!((g.stats[2].tracks, g.stats[2].ms), (1, 1_000));
        // A playlist removed: one entry less.
        m.playlists.pop();
        g.update(&m);
        assert_eq!(g.stats.len(), 3);
        assert_eq!(g.order, [0, 1, 2]);
    }

    #[test]
    fn sort_modes() {
        let m = model();
        let mut g = Manager::default();
        g.update(&m);
        assert_eq!(
            names(&m, &g.order),
            ["beta", "Alpha", "gamma 10", "gamma 9"]
        );
        g.sort = Sort::Name;
        g.update(&m);
        // Case ignored, numbers in order.
        assert_eq!(
            names(&m, &g.order),
            ["Alpha", "beta", "gamma 9", "gamma 10"]
        );
        g.sort = Sort::Tracks;
        g.update(&m);
        assert_eq!(
            names(&m, &g.order),
            ["gamma 9", "beta", "Alpha", "gamma 10"]
        );
        g.sort = Sort::Created;
        g.update(&m);
        // Newest first; unknown (0) last.
        assert_eq!(
            names(&m, &g.order),
            ["beta", "gamma 9", "Alpha", "gamma 10"]
        );
        for o in Sort::ALL {
            assert_eq!(Sort::parse(o.key()), Some(o));
        }
        assert_eq!(Sort::parse(" NAME "), Some(Sort::Name));
        assert_eq!(Sort::parse("size"), None);
    }

    #[test]
    fn the_search_narrows_by_name() {
        let m = model();
        let mut g = Manager {
            search: " GAM ".into(),
            ..Manager::default()
        };
        g.update(&m);
        assert_eq!(g.order, [2, 3]);
        assert_eq!(g.row_of(3), Some(1));
        assert_eq!(g.row_of(0), None);
        assert_eq!(
            summary(&g, 4),
            crate::t!("plman.count_of", n = 2, total = 4)
        );
        assert_eq!(summary_short(&g, 4), "2/4");
        g.search.clear();
        g.update(&m);
        assert_eq!(summary(&g, 4), crate::tn!("plman.count", 4));
        assert_eq!(summary_short(&g, 4), "4");
    }

    #[test]
    fn the_playing_playlist() {
        let mut m = model();
        assert_eq!(playing(&m), None);
        assert!(crate::app::playback::play_item(&mut m, 3, 0));
        assert_eq!(playing(&m), Some((3, false)));
        m.status = PlayStatus::Paused;
        assert_eq!(playing(&m), Some((3, true)));
        m.status = PlayStatus::Stopped;
        assert_eq!(playing(&m), None);
    }

    #[test]
    fn rows_scroll_whole() {
        let s = 1.0;
        let area = Rect::new(0, 50, 220, 300);
        let r = layout(area, 20, s);
        // Search box (6 + 22 + 4), header 22, then the rows.
        assert_eq!(r.header, Rect::new(0, 82, 220, 22));
        assert_eq!(r.body, Rect::new(0, 104, 220 - SCROLLBAR, 246));
        assert_eq!(r.page_rows(), 6);
        assert_eq!(r.max_scroll(), (20 * 36 - 246 + 35) / 36 * 36);
        assert_eq!(r.snap(40), 36);
        assert_eq!(r.row_at(104, 0), Some(0));
        assert_eq!(r.row_at(104 + 36, 72), Some(3));
        assert_eq!(r.row_at(103, 0), None);
        assert!(r.thumb(0, s).is_some());
        // Few rows: no scrollbar.
        let few = layout(area, 3, s);
        assert_eq!(few.scrollbar.w, 0);
        assert_eq!(few.body.w, 220);
        assert_eq!(few.max_scroll(), 0);
        let g = Manager {
            order: vec![2, 0, 1],
            ..Manager::default()
        };
        assert_eq!(part_at(&few, &g, 50, 104 + 40, s), Some(Part::Row(0)));
        assert_eq!(
            part_at(&few, &g, 50, 104 + 3 * 36 + 1, s),
            Some(Part::Empty)
        );
        assert_eq!(part_at(&few, &g, 50, 90, s), Some(Part::Header));
        assert_eq!(part_at(&few, &g, 50, 60, s), Some(Part::Search));
        assert_eq!(part_at(&few, &g, 500, 60, s), None);
        // The rename box sits on the name line, right of the glyph.
        let nr = few.name_rect(1, 0, s);
        assert!(nr.x > few.body.x + PAD + ICON && nr.right() <= few.body.right());
        assert!(nr.y >= few.row_rect(1, 0).y && nr.bottom() <= few.row_rect(1, 0).y + 22);
    }
}
