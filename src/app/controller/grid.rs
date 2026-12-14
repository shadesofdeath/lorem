//! The album grid (Faz 35): the custom layout's Album grid panel and View ›
//! Album grid, the centre view in place of the playlist. Clicks, keys, wheel
//! and scrollbar, the context menu, the requests for the albums (the library's
//! reader thread answers them, or the track store in the demo) and the
//! "Library Selection" playlist the selected albums fill.
//!
//! As in the filter panel, a click that changes the selection fills "Library
//! Selection" at once, keys once they rest ([`GRID_FILL_MS`]); Enter and a
//! double click fill it and play. While the filter panel shows and narrows the
//! tracks (a selection or search text), the grid shows only the albums holding
//! a track it lets through. Nothing is asked for while no grid shows.

use super::tree::{library_order, library_selection_name, TreeAction, TreePending};
use super::*;
use crate::config::state::AlbumGridState;
use crate::library::albums::{Album, AlbumIndex, AlbumList, AlbumSource, Sort};
use crate::library::facets::{FacetIndex, Field, Level, Source};
use crate::library::track::TrackInfo;
use crate::sys::d2d::PixelImage;
use crate::ui::widgets::albumgrid::{self as gw, GridRects, Part, Place, TileSize};
use std::sync::Arc;

/// Timer: the keys rested, the moved selection fills "Library Selection".
pub const TIMER_GRID: usize = 12;
/// How long the keys must rest (the filter panel's pace).
pub const GRID_FILL_MS: u32 = 300;
/// `A`, for Ctrl+A.
const VK_A: u32 = 0x41;

/// A request for the library's albums: with `levels` / `search`, the filter
/// panel's lists and search box, which then narrow the shown albums.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridQuery {
    pub seq: u64,
    pub levels: Vec<Level>,
    pub search: String,
}

/// The filter panel's narrowing the grid follows: its levels and search text,
/// `None` when it is hidden or lets every track through.
pub type GridFilter = Option<(Vec<Level>, String)>;

/// A cover the grid wants: the album, and the file its cover is looked for by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverWant {
    pub key: u64,
    pub path: String,
    pub artist: String,
    pub album: String,
}

/// Shortcuts of the playlist's rows, which the centre view leaves alone (the
/// playlist is hidden under it): Del, Cut, Paste… do nothing there.
pub(super) fn on_hidden_rows(cmd: Cmd) -> bool {
    matches!(
        cmd,
        Cmd::Cut
            | Cmd::Copy
            | Cmd::Paste
            | Cmd::Remove
            | Cmd::SelectAll
            | Cmd::PlayFocused
            | Cmd::AddToQueue
            | Cmd::Properties
            | Cmd::Rate(_)
    )
}

/// The track store's albums (no library: the demo and the snapshots), with the
/// tracks in library order the index's ids point into.
pub fn store_albums(m: &Model) -> (AlbumIndex, Vec<&TrackInfo>) {
    let mut tracks: Vec<&TrackInfo> = m
        .store
        .iter()
        .map(|t| t.as_ref())
        .filter(|t| !t.is_stream())
        .collect();
    tracks.sort_by(|a, b| library_order(a, b));
    let ix = AlbumIndex::build(
        tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (i as i64, AlbumSource::of(t))),
    );
    (ix, tracks)
}

impl Controller {
    /// The grid at `place` while it shows.
    pub(super) fn grid_rects(&self, place: Place) -> Option<GridRects> {
        self.f
            .grid_area(place)
            .map(|a| gw::layout(a, self.u.grid.size, self.u.scale))
    }

    /// Some grid shows (the panel or the centre view).
    pub(super) fn grid_shown(&self) -> bool {
        Place::ALL.iter().any(|p| self.f.grid_area(*p).is_some())
    }

    pub(super) fn dirty_grid(&mut self) {
        for p in Place::ALL {
            if let Some(r) = self.f.grid_area(p) {
                self.dirty(r);
            }
        }
    }

    /// The part of the screen a hover over `part` changes.
    pub(super) fn grid_hit_rect(&self, place: Place, part: Part) -> Option<Rect> {
        let r = self.grid_rects(place)?;
        match part {
            Part::Tile(i) => {
                let tile = r.tile_rect(i, self.u.grid.scroll[place.index()], self.u.scale);
                Some(tile.intersect(&r.body)).filter(|t| !t.is_empty())
            }
            Part::Thumb | Part::Track => Some(r.scrollbar),
            Part::Header | Part::Empty => None,
        }
    }

    /// The filter panel's narrowing, as it is now.
    fn grid_filter_now(&self) -> GridFilter {
        if !self.u.shows(Panel::Filter) {
            return None;
        }
        let levels = self.u.filter.levels();
        let search = self.u.filter.search.trim().to_string();
        let narrows = !search.is_empty() || levels.iter().any(|l| !l.selected.is_empty());
        narrows.then_some((levels, search))
    }

    /// After a layout: the albums are asked for once a grid shows (again after
    /// a library change, or when the filter panel narrows otherwise); the
    /// scroll offsets stay in range.
    pub(super) fn grid_after_layout(&mut self, gfx: &Gfx) {
        if !self.grid_shown() {
            // Hidden: its covers are let go (they load again when it shows).
            self.u.grid.covers.clear();
            return;
        }
        if self.u.grid.stale || self.grid_filter_now() != self.grid_filter {
            self.grid_query(gfx);
        }
        self.clamp_grid_scrolls();
    }

    /// The library changed: the albums are asked for again (the selection is
    /// kept by album), now when a grid shows, else once one does.
    pub fn grid_library_changed(&mut self, gfx: &Gfx) {
        if self.grid_shown() {
            self.grid_query(gfx);
        } else {
            self.u.grid.stale = true;
        }
    }

    /// The filter panel's lists or search text changed.
    pub(super) fn grid_filter_changed(&mut self, gfx: &Gfx) {
        if self.grid_shown() {
            if self.grid_filter_now() != self.grid_filter {
                self.grid_query(gfx);
            }
        } else {
            self.u.grid.stale = true;
        }
    }

    fn grid_query(&mut self, gfx: &Gfx) {
        let _ = gfx;
        self.u.grid.stale = false;
        self.grid_seq += 1;
        let seq = self.grid_seq;
        self.grid_filter = self.grid_filter_now();
        let (levels, search) = self.grid_filter.clone().unwrap_or_default();
        if self.library_backed {
            self.fx.grid_query = Some(GridQuery {
                seq,
                levels,
                search,
            });
            return;
        }
        let (list, member) = self.store_grid(&levels, &search);
        self.grid_answer(seq, list, member);
    }

    /// The albums from the track store, narrowed by the filter panel's
    /// `levels` and `search` when they narrow anything.
    fn store_grid(&self, levels: &[Level], search: &str) -> (Arc<AlbumList>, Option<Vec<u32>>) {
        let (ix, tracks) = store_albums(&self.m);
        let narrows = !search.is_empty() || levels.iter().any(|l| !l.selected.is_empty());
        if !narrows {
            return (ix.list.clone(), None);
        }
        let fields: Vec<Field> = levels.iter().map(|l| l.field).collect();
        let fx = FacetIndex::build(
            tracks
                .iter()
                .enumerate()
                .map(|(i, t)| (i as i64, Source::of(t))),
            &fields,
            !search.is_empty(),
        );
        let within = fx.search(search);
        let cascade = fx.cascade_within(levels, within.as_deref());
        let ids = fx.ids(&cascade.result);
        (ix.list.clone(), Some(ix.albums_of(&ids)))
    }

    /// The albums for request `seq` (an older answer is dropped).
    pub fn grid_answer(&mut self, seq: u64, list: Arc<AlbumList>, member: Option<Vec<u32>>) {
        if seq != self.grid_seq {
            return;
        }
        self.u.grid.set_albums(list, member);
        self.clamp_grid_scrolls();
        self.dirty_grid();
    }

    fn clamp_grid_scrolls(&mut self) {
        let n = self.u.grid.shown.len();
        for p in Place::ALL {
            if let Some(r) = self.grid_rects(p) {
                let i = p.index();
                self.u.grid.scroll[i] = r.snap_scroll(n, self.u.grid.scroll[i]);
            }
        }
    }

    fn set_grid_scroll(&mut self, place: Place, y: i32) {
        let Some(r) = self.grid_rects(place) else {
            return;
        };
        let i = place.index();
        let v = r.snap_scroll(self.u.grid.shown.len(), y);
        if v != self.u.grid.scroll[i] {
            self.u.grid.scroll[i] = v;
            self.dirty(r.area);
        }
    }

    /// Scrolls the cursor's row into view at `place`.
    fn grid_reveal(&mut self, place: Place) {
        let Some(r) = self.grid_rects(place) else {
            return;
        };
        let scroll = self.u.grid.scroll[place.index()];
        let row = (self.u.grid.cursor / r.cols.max(1)) as i32;
        let top = r.top + row * r.row_h;
        let target = if top - r.top < scroll {
            row * r.row_h
        } else if top + r.row_h > scroll + r.body.h {
            // Whole rows: the cursor's row shows in full at the bottom.
            (top + r.row_h - r.body.h + r.row_h - 1) / r.row_h * r.row_h
        } else {
            return;
        };
        self.set_grid_scroll(place, target);
    }

    /// The grid at `place` takes the keyboard.
    pub(super) fn focus_grid(&mut self, place: Place) {
        if self.u.pane != Pane::Grid {
            // Type-to-find starts over in the grid.
            self.find.clear();
        }
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
            self.dirty_tree();
        }
        self.leave_filter_search();
        if self.u.grid.place != place {
            self.u.grid.place = place;
            self.dirty_grid();
        }
        if self.u.pane != Pane::Grid {
            self.set_pane(Pane::Grid);
        }
    }

    /// Selection change of a click on tile `i` (Ctrl toggles, Shift extends
    /// from the anchor); whether the selection changed.
    fn grid_click(&mut self, i: usize, mods: Mods) -> bool {
        let g = &mut self.u.grid;
        let n = g.shown.len();
        if n == 0 {
            return false;
        }
        let i = i.min(n - 1);
        let before = g.selected.clone();
        let key = |g: &gw::AlbumGrid, k: usize| g.album(k).map(|a| a.key);
        if mods.ctrl && !mods.shift {
            if let Some(k) = key(g, i) {
                if !g.selected.remove(&k) {
                    g.selected.insert(k);
                }
            }
        } else if mods.shift {
            let a = g.anchor.min(n - 1);
            let (lo, hi) = (a.min(i), a.max(i));
            if !mods.ctrl {
                g.selected.clear();
            }
            for k in lo..=hi {
                if let Some(k) = key(g, k) {
                    g.selected.insert(k);
                }
            }
        } else {
            g.selected.clear();
            if let Some(k) = key(g, i) {
                g.selected.insert(k);
            }
        }
        g.cursor = i;
        if !mods.shift {
            g.anchor = i;
        }
        g.selected != before
    }

    /// The selection changed: `now`, "Library Selection" fills at once (a
    /// click), else once the keys rest.
    fn grid_selection_changed(&mut self, gfx: &Gfx, now: bool) {
        self.dirty_grid();
        if now {
            self.grid_fill_due = false;
            self.fx.timers.push((TIMER_GRID, None));
            self.grid_fill(gfx, TreeAction::Selection);
        } else {
            self.grid_fill_due = true;
            self.fx.timers.push((TIMER_GRID, Some(GRID_FILL_MS)));
        }
    }

    /// [`TIMER_GRID`]: the keys rested.
    pub(super) fn grid_timer(&mut self, gfx: &Gfx) {
        self.fx.timers.push((TIMER_GRID, None));
        if std::mem::take(&mut self.grid_fill_due) {
            self.grid_fill(gfx, TreeAction::Selection);
        }
    }

    /// The selected albums' tracks (in library order) go to "Library
    /// Selection" (and play), the current playlist or a new one; with nothing
    /// selected, the album under the cursor's.
    pub(super) fn grid_fill(&mut self, gfx: &Gfx, action: TreeAction) {
        let mut keys = self.u.grid.selected_keys();
        if keys.is_empty() {
            keys.extend(self.u.grid.album(self.u.grid.cursor).map(|a| a.key));
        }
        if keys.is_empty() {
            return;
        }
        if action != TreeAction::Selection {
            self.grid_fill_due = false;
            self.fx.timers.push((TIMER_GRID, None));
        }
        self.tree_seq += 1;
        let seq = self.tree_seq;
        let label = self.grid_label();
        self.tree_pending = Some(TreePending { seq, action, label });
        if self.library_backed {
            self.fx.grid_tracks = Some((seq, keys));
            return;
        }
        let (ix, tracks) = store_albums(&self.m);
        let rows: Vec<TrackInfo> = ix
            .track_ids(&keys)
            .into_iter()
            .filter_map(|i| tracks.get(i as usize))
            .map(|t| (*t).clone())
            .collect();
        self.tree_tracks_ready(gfx, seq, rows);
    }

    /// Name of a new playlist made from the grid: the selected albums' titles.
    fn grid_label(&self) -> String {
        let g = &self.u.grid;
        let mut albums = g.selected_albums();
        if albums.is_empty() {
            albums.extend(g.album(g.cursor));
        }
        let titles: Vec<String> = albums
            .iter()
            .map(|a| gw::tile_lines(a, Sort::Album).0)
            .collect();
        match titles.len() {
            0 => library_selection_name().to_string(),
            1..=3 => titles.join(", "),
            _ => format!("{}, \u{2026}", titles[..3].join(", ")),
        }
    }

    /// Left press in a grid.
    pub(super) fn grid_down(
        &mut self,
        gfx: &Gfx,
        place: Place,
        part: Part,
        y: i32,
        mods: Mods,
        double: bool,
    ) {
        self.focus_grid(place);
        match part {
            Part::Tile(i) => {
                if double && !mods.any() {
                    self.grid_click(i, Mods::NONE);
                    self.dirty_grid();
                    self.grid_fill(gfx, TreeAction::Play);
                    return;
                }
                if self.grid_click(i, mods) {
                    self.grid_selection_changed(gfx, true);
                }
                self.dirty_grid();
            }
            Part::Thumb => {
                let Some(r) = self.grid_rects(place) else {
                    return;
                };
                let n = self.u.grid.shown.len();
                if let Some(t) = r.thumb(n, self.u.grid.scroll[place.index()], self.u.scale) {
                    self.drag = Drag::GridThumb {
                        place,
                        grab: y - t.y,
                    };
                    self.u.grid.thumb_drag = Some(place);
                    self.fx.capture = Some(true);
                    self.dirty(r.scrollbar);
                }
            }
            Part::Track => {
                let Some(r) = self.grid_rects(place) else {
                    return;
                };
                let scroll = self.u.grid.scroll[place.index()];
                let Some(t) = r.thumb(self.u.grid.shown.len(), scroll, self.u.scale) else {
                    return;
                };
                let step = r.page_rows() as i32 * r.row_h;
                let dir = if y < t.y { -1 } else { 1 };
                self.set_grid_scroll(place, scroll + dir * step);
            }
            Part::Header | Part::Empty => {}
        }
    }

    /// Right press: the tile under the mouse becomes the selection when it is
    /// not selected ("Library Selection" is not filled: the menu's Add goes to
    /// the playlist shown now).
    pub(super) fn grid_right_down(&mut self, place: Place, part: Part) {
        self.focus_grid(place);
        if let Part::Tile(i) = part {
            if !self.u.grid.is_selected(i) {
                self.grid_click(i, Mods::NONE);
            } else {
                self.u.grid.cursor = i;
            }
            self.dirty_grid();
        }
    }

    /// The grid's menu at (`x`, `y`): Play, Add, Send to a new playlist, Show
    /// in Explorer, Sort by, Size.
    pub(super) fn grid_context_menu(&mut self, gfx: &Gfx, x: i32, y: i32, keyboard: bool) {
        let g = &self.u.grid;
        let albums = !g.selected.is_empty() || (keyboard && g.album(g.cursor).is_some());
        let menu = menus::grid_context(albums, g.sort, g.size);
        self.open_menu(gfx, MenuSource::Grid, menu, Anchor::At(x, y), keyboard);
    }

    /// `Shift+F10` / Apps key in a grid: the menu at the cursor's tile.
    pub(super) fn grid_keyboard_menu(&mut self, gfx: &Gfx) {
        let place = self.u.grid.place;
        let Some(r) = self.grid_rects(place) else {
            return;
        };
        let scroll = self.u.grid.scroll[place.index()];
        let c = r.cover_rect(self.u.grid.cursor, scroll);
        let x = (c.x + c.w / 2).clamp(r.body.x, r.body.right());
        let y = (c.y + c.h / 2).clamp(r.body.y, r.body.bottom().max(r.body.y));
        self.grid_context_menu(gfx, x, y, true);
    }

    /// Wheel over a grid: a row per notch (a page with the "one screen"
    /// setting); what a fine wheel sends short of a row waits.
    pub(super) fn grid_wheel(&mut self, place: Place, delta: i32) {
        let Some(r) = self.grid_rects(place) else {
            return;
        };
        let rh = r.row_h.max(1);
        let step = if self.wheel_lines == u32::MAX {
            r.page_rows() as i32 * rh
        } else {
            rh
        };
        let want = delta * step / 120 + self.grid_wheel_rest;
        let rows = want / rh;
        self.grid_wheel_rest = want - rows * rh;
        let y = self.u.grid.scroll[place.index()] - rows * rh;
        self.set_grid_scroll(place, y);
    }

    /// Thumb drag at `place` to the mouse at `y`.
    pub(super) fn grid_thumb_move(&mut self, place: Place, grab: i32, y: i32) {
        let Some(r) = self.grid_rects(place) else {
            return;
        };
        let n = self.u.grid.shown.len();
        let Some(t) = r.thumb(n, self.u.grid.scroll[place.index()], self.u.scale) else {
            return;
        };
        let travel = (r.scrollbar.h - t.h).max(1) as f64;
        let frac = ((y - grab - r.scrollbar.y) as f64 / travel).clamp(0.0, 1.0);
        let target = (frac * r.max_scroll(n) as f64).round() as i32;
        self.set_grid_scroll(place, target);
    }

    pub(super) fn grid_thumb_end(&mut self) {
        if let Some(p) = self.u.grid.thumb_drag.take() {
            if let Some(r) = self.grid_rects(p) {
                self.dirty(r.scrollbar);
            }
        }
    }

    /// Keys while a grid has the keyboard; whether the key was used.
    pub(super) fn grid_key(&mut self, gfx: &Gfx, vk: u32, mods: Mods) -> bool {
        if mods.alt {
            return false;
        }
        let place = self.u.grid.place;
        let Some(r) = self.grid_rects(place) else {
            return false;
        };
        let n = self.u.grid.shown.len();
        if vk == VK_RETURN && !mods.any() {
            self.grid_fill(gfx, TreeAction::Play);
            return true;
        }
        if vk == VK_A && mods.ctrl && !mods.shift {
            let g = &mut self.u.grid;
            let all: std::collections::HashSet<u64> = g
                .shown
                .iter()
                .filter_map(|&a| g.list.get(a))
                .map(|a| a.key)
                .collect();
            if all != g.selected {
                g.selected = all;
                self.grid_selection_changed(gfx, true);
            }
            return true;
        }
        if n == 0 {
            return matches!(
                vk,
                VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
            ) && !(mods.ctrl && matches!(vk, VK_UP | VK_DOWN));
        }
        let cur = self.u.grid.cursor.min(n - 1);
        if vk == VK_SPACE && mods.ctrl {
            let ctrl = Mods {
                ctrl: true,
                shift: false,
                alt: false,
            };
            if self.grid_click(cur, ctrl) {
                self.grid_selection_changed(gfx, false);
            }
            self.dirty_grid();
            return true;
        }
        // Ctrl+Up / Ctrl+Down stay the volume shortcuts (§6.1), as in the playlist.
        if mods.ctrl && matches!(vk, VK_UP | VK_DOWN) {
            return false;
        }
        let cols = r.cols.max(1);
        let page = r.page_rows() * cols;
        let target = match vk {
            VK_LEFT => cur.saturating_sub(1),
            VK_RIGHT => (cur + 1).min(n - 1),
            // A row up / down keeps the column; the last row may be short.
            VK_UP => cur.checked_sub(cols).unwrap_or(cur),
            VK_DOWN if cur + cols < n => cur + cols,
            VK_DOWN if cur / cols < (n - 1) / cols => n - 1,
            VK_DOWN => cur,
            VK_PRIOR => cur.saturating_sub(page),
            VK_NEXT => (cur + page).min(n - 1),
            VK_HOME => 0,
            VK_END => n - 1,
            _ => return false,
        };
        let changed = if mods.ctrl && !mods.shift {
            self.u.grid.cursor = target;
            false
        } else {
            self.grid_click(target, mods)
        };
        self.grid_reveal(place);
        if changed {
            self.grid_selection_changed(gfx, false);
        }
        self.dirty_grid();
        true
    }

    /// Type-to-find (§15) by album title: the next album starting with the
    /// typed text becomes the selection.
    pub(super) fn grid_find(&mut self, gfx: &Gfx, c: char) {
        let now = (self.clock)();
        if now.saturating_sub(self.find_at) > FIND_TIMEOUT_MS {
            self.find.clear();
        }
        if c == ' ' && self.find.is_empty() {
            return;
        }
        self.find.push(c);
        self.find_at = now;
        let g = &self.u.grid;
        let n = g.shown.len();
        if n == 0 {
            return;
        }
        let needle = crate::util::text::fold(&self.find);
        // A first letter looks from the next album on (typing it again steps on).
        let start = g.cursor.min(n - 1);
        let first = if self.find.chars().count() == 1 {
            start + 1
        } else {
            start
        };
        let found = (0..n).map(|k| (first + k) % n).find(|&k| {
            g.album(k).is_some_and(|a| {
                let (title, _) = gw::tile_lines(a, Sort::Album);
                crate::util::text::fold(&title).starts_with(&needle)
            })
        });
        if let Some(k) = found {
            if self.grid_click(k, Mods::NONE) {
                self.grid_selection_changed(gfx, false);
            }
            self.grid_reveal(self.u.grid.place);
            self.dirty_grid();
        }
    }

    /// View › Album grid: the grid in place of the playlist, or back.
    pub(super) fn toggle_album_grid(&mut self, gfx: &Gfx) {
        let on = !self.u.grid.center;
        self.u.grid.center = on;
        if on {
            if matches!(self.u.pane, Pane::List) {
                self.u.grid.place = Place::Center;
                self.u.pane = Pane::Grid;
            }
        } else if self.u.pane == Pane::Grid && self.u.grid.place == Place::Center {
            self.u.pane = Pane::List;
        }
        self.u.hover = Hit::None;
        self.relayout(gfx);
        self.fx.art = true;
        self.fx.save_state = true;
        self.redraw_all();
    }

    /// Sort by `Sort::ALL[i]`: the cursor's album stays in view.
    pub(super) fn grid_set_sort(&mut self, i: u8) {
        let Some(&sort) = Sort::ALL.get(usize::from(i)) else {
            return;
        };
        if sort == self.u.grid.sort {
            return;
        }
        self.u.grid.set_sort(sort);
        for p in Place::ALL {
            self.grid_reveal(p);
        }
        self.fx.save_state = true;
        self.dirty_grid();
    }

    /// Tiles of `TileSize::ALL[i]`: the covers are loaded again at that size.
    pub(super) fn grid_set_size(&mut self, i: u8) {
        let Some(&size) = TileSize::ALL.get(usize::from(i)) else {
            return;
        };
        if size == self.u.grid.size {
            return;
        }
        self.u.grid.size = size;
        self.u.grid.covers.clear();
        self.u.hover = Hit::None;
        self.clamp_grid_scrolls();
        for p in Place::ALL {
            self.grid_reveal(p);
        }
        self.fx.save_state = true;
        self.dirty_grid();
    }

    /// Show in Explorer: the first selected album's first file.
    pub fn grid_file(&self) -> Option<std::path::PathBuf> {
        let g = &self.u.grid;
        let a = g
            .selected_albums()
            .first()
            .copied()
            .or_else(|| g.album(g.cursor))?;
        (!a.path.is_empty()).then(|| std::path::PathBuf::from(&a.path))
    }

    /// The pixel side the grid's covers are loaded at.
    pub fn grid_cover_px(&self) -> u32 {
        self.u.grid.size.cover_px(self.u.scale)
    }

    /// The covers worth loading, nearest first: the tiles in view, then a
    /// screen below and above them, short of those loaded (marked as used) and
    /// those `skip` names (on their way, or known to have none). Empty while no
    /// grid shows.
    pub fn grid_covers_wanted(&mut self, skip: &dyn Fn(u64) -> bool) -> Vec<CoverWant> {
        let shown: Vec<(Place, GridRects)> = Place::ALL
            .iter()
            .filter_map(|p| self.grid_rects(*p).map(|r| (*p, r)))
            .collect();
        let order = gw::cover_order(&self.u.grid, &shown);
        self.grid_cover_keep = order.len();
        let (mut out, mut loaded) = (Vec::new(), Vec::new());
        for i in order {
            let Some(a) = self.u.grid.album(i) else {
                continue;
            };
            if self.u.grid.covers.get(a.key).is_some() {
                loaded.push(a.key);
            } else if !skip(a.key) {
                out.push(CoverWant {
                    key: a.key,
                    path: a.path.clone(),
                    artist: a.artist.clone(),
                    album: a.title.clone(),
                });
            }
        }
        for k in loaded {
            self.u.grid.covers.touch(k);
        }
        out
    }

    /// A loaded cover (`px` the side it was asked at; another size's is
    /// dropped); the least recently used go past the memory budget.
    pub fn put_grid_cover(&mut self, key: u64, px: u32, img: PixelImage) {
        if px != self.grid_cover_px() {
            return;
        }
        let keep = self.grid_cover_keep.max(1);
        self.u.grid.covers.px = px;
        self.u.grid.covers.put(key, img, gw::COVER_BYTES, keep);
        self.dirty_grid_cover(key);
    }

    /// The tiles of album `key` that show.
    fn dirty_grid_cover(&mut self, key: u64) {
        let Some(i) = self
            .u
            .grid
            .shown
            .iter()
            .position(|&a| self.u.grid.list.get(a).is_some_and(|x| x.key == key))
        else {
            return;
        };
        for p in Place::ALL {
            if let Some(r) = self.grid_hit_rect(p, Part::Tile(i)) {
                self.dirty(r);
            }
        }
    }

    /// `[album_grid]` and `[view] album_grid` of `state.toml`.
    pub fn apply_grid_state(&mut self, st: &AlbumGridState, center: bool) {
        let g = &mut self.u.grid;
        g.sort = st.sort.as_deref().and_then(Sort::parse).unwrap_or_default();
        g.size = st
            .size
            .as_deref()
            .and_then(TileSize::parse)
            .unwrap_or_default();
        g.center = center;
        if center && self.u.pane == Pane::List {
            g.place = Place::Center;
            self.u.pane = Pane::Grid;
        }
    }

    /// `[album_grid]` for `state.toml` (the defaults are left out).
    pub fn grid_state_out(&self) -> AlbumGridState {
        let g = &self.u.grid;
        AlbumGridState {
            sort: (g.sort != Sort::default()).then(|| g.sort.key().to_string()),
            size: (g.size != TileSize::default()).then(|| g.size.key().to_string()),
        }
    }

    /// The album at tile `i` (tests, scripts).
    pub fn grid_album(&self, i: usize) -> Option<&Album> {
        self.u.grid.album(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::com::ComGuard;
    use crate::ui::layout_c::{Density, Spec};
    use crate::ui::theme::{SystemTheme, ThemeMode};

    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
    const VK_ENTER: u32 = 0x0D;

    fn controller(gfx: &Gfx) -> Controller {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(gfx, 1280, 769);
        c.take_effects();
        c
    }

    fn panel_spec(right: Option<Panel>) -> Spec {
        Spec {
            left: [Some(Panel::AlbumGrid), None],
            right: [right, None],
            density: Density::Detailed,
        }
    }

    fn with_panel(gfx: &Gfx) -> Controller {
        let mut c = controller(gfx);
        c.apply_custom_layout(gfx, panel_spec(None));
        c.take_effects();
        c
    }

    fn centre(gfx: &Gfx) -> Controller {
        let mut c = controller(gfx);
        c.exec(gfx, Cmd::AlbumGrid);
        c.take_effects();
        c
    }

    /// Centre of tile `i`'s cover at `place`.
    fn tile(c: &Controller, place: Place, i: usize) -> (i32, i32) {
        let r = c.grid_rects(place).expect("grid shows");
        let cr = r.cover_rect(i, c.u.grid.scroll[place.index()]);
        (cr.x + cr.w / 2, cr.y + cr.h / 2)
    }

    fn click(c: &mut Controller, gfx: &Gfx, (x, y): (i32, i32), mods: Mods) {
        c.mouse_move(gfx, x, y, mods);
        c.mouse_down(gfx, MouseButton::Left, x, y, mods, false);
        c.mouse_up(gfx, MouseButton::Left, x, y, mods);
    }

    fn titles(c: &Controller) -> Vec<String> {
        (0..c.u.grid.shown.len())
            .filter_map(|i| c.grid_album(i).map(|a| a.title.clone()))
            .collect()
    }

    fn selected_titles(c: &Controller) -> Vec<String> {
        c.u.grid
            .selected_albums()
            .iter()
            .map(|a| a.title.clone())
            .collect()
    }

    fn library_selection(c: &Controller) -> Option<Vec<TrackInfo>> {
        let p =
            c.m.playlists
                .iter()
                .find(|p| p.name == library_selection_name())?;
        Some(
            p.items
                .iter()
                .filter_map(|id| c.m.track(*id).map(|t| (**t).clone()))
                .collect(),
        )
    }

    fn menu_items(c: &Controller) -> Vec<(String, bool)> {
        c.menu
            .as_ref()
            .map(|om| {
                om.stack.levels[0]
                    .menu
                    .items
                    .iter()
                    .filter(|i| !i.is_separator())
                    .map(|i| (crate::app::menus::plain_label(&i.label), i.enabled))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn nothing_loads_while_no_grid_shows() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.library_backed = true;
        c.layout(&gfx, 1280, 769);
        c.grid_library_changed(&gfx);
        let fx = c.take_effects();
        assert!(fx.grid_query.is_none() && fx.grid_tracks.is_none());
        assert!(!c.u.grid.loaded && c.u.grid.stale);
        assert!(c.grid_covers_wanted(&|_| false).is_empty());
        assert!(c.f.grid.is_none() && c.f.album_grid().is_none());
        // Default off: the playlist is where it was.
        assert!(!c.u.grid.center);
        // Once it shows, the library is asked.
        c.exec(&gfx, Cmd::AlbumGrid);
        let fx = c.take_effects();
        let q = fx.grid_query.expect("asked for");
        assert!(q.levels.is_empty() && q.search.is_empty());
        assert!(fx.save_state);
        // Hidden again: a library change only marks it, the covers go.
        c.put_grid_cover(
            5,
            128,
            PixelImage {
                w: 1,
                h: 1,
                data: vec![0; 4],
                id: 3,
            },
        );
        assert_eq!(c.u.grid.covers.len(), 1);
        c.exec(&gfx, Cmd::AlbumGrid);
        c.take_effects();
        assert!(c.u.grid.covers.is_empty());
        c.grid_library_changed(&gfx);
        assert!(c.take_effects().grid_query.is_none());
    }

    #[test]
    fn the_panel_shows_the_albums() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let c = with_panel(&gfx);
        let area = c.f.album_grid().expect("panel");
        assert_eq!(area.w, 240);
        assert!(c.u.grid.loaded);
        // The demo's sixteen albums, by title; one cover per row at 240 px.
        let t = titles(&c);
        assert_eq!(t.len(), 16, "{t:?}");
        let mut sorted = t.clone();
        sorted.sort_by_key(|s| crate::util::text::fold(s));
        assert_eq!(t, sorted);
        assert_eq!(c.grid_rects(Place::Panel).map(|r| r.cols), Some(1));
        // The covers in view and a screen ahead are wanted at the tile size.
        let mut c = c;
        let wanted = c.grid_covers_wanted(&|_| false);
        assert!(!wanted.is_empty() && wanted.len() <= 16);
        assert_eq!(c.grid_cover_px(), 128);
    }

    #[test]
    fn clicks_select_and_fill_library_selection() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        assert!(c.f.grid.is_some());
        assert_eq!(c.u.pane, Pane::Grid);
        let r = c.grid_rects(Place::Center).expect("centre");
        assert!(r.cols >= 4, "{}", r.cols);
        let t = titles(&c);
        let at = tile(&c, Place::Center, 1);
        click(&mut c, &gfx, at, Mods::NONE);
        assert_eq!(selected_titles(&c), vec![t[1].clone()]);
        let tracks = library_selection(&c).expect("filled");
        assert!(!tracks.is_empty());
        assert!(tracks.iter().all(|x| x.album == t[1]), "{tracks:?}");
        // The playlist became the active one, its tracks in library order.
        let lib =
            c.m.playlists
                .iter()
                .position(|p| p.name == library_selection_name());
        assert_eq!(lib, Some(c.m.active));
        let mut ordered = tracks.clone();
        ordered.sort_by(library_order);
        assert_eq!(tracks, ordered);
        // Ctrl adds, Shift extends from the anchor.
        let at = tile(&c, Place::Center, 3);
        click(&mut c, &gfx, at, CTRL);
        assert_eq!(selected_titles(&c), vec![t[1].clone(), t[3].clone()]);
        let at = tile(&c, Place::Center, 5);
        click(&mut c, &gfx, at, SHIFT);
        assert_eq!(selected_titles(&c), t[3..=5].to_vec());
        let n: usize =
            c.u.grid
                .selected_albums()
                .iter()
                .map(|a| a.tracks as usize)
                .sum();
        assert_eq!(library_selection(&c).map(|v| v.len()), Some(n));
        // Ctrl on a selected one takes it out.
        let at = tile(&c, Place::Center, 4);
        click(&mut c, &gfx, at, CTRL);
        assert_eq!(selected_titles(&c), vec![t[3].clone(), t[5].clone()]);
    }

    #[test]
    fn double_click_and_enter_play() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        c.exec(&gfx, Cmd::Stop);
        c.take_effects();
        let (x, y) = tile(&c, Place::Center, 2);
        c.mouse_down(&gfx, MouseButton::Left, x, y, Mods::NONE, false);
        c.mouse_up(&gfx, MouseButton::Left, x, y, Mods::NONE);
        c.mouse_down(&gfx, MouseButton::Left, x, y, Mods::NONE, true);
        c.mouse_up(&gfx, MouseButton::Left, x, y, Mods::NONE);
        let title = titles(&c)[2].clone();
        assert_eq!(c.m.status, PlayStatus::Playing);
        assert_eq!(c.m.now.as_ref().map(|n| n.info.album.clone()), Some(title));
        // Enter plays the album under the cursor's selection.
        c.exec(&gfx, Cmd::Stop);
        c.key_down(&gfx, VK_RIGHT, Mods::NONE, false);
        c.key_down(&gfx, VK_ENTER, Mods::NONE, false);
        let next = titles(&c)[3].clone();
        assert_eq!(c.m.status, PlayStatus::Playing);
        assert_eq!(c.m.now.as_ref().map(|n| n.info.album.clone()), Some(next));
    }

    #[test]
    fn keys_move_by_tiles_rows_and_pages() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        let r = c.grid_rects(Place::Center).expect("centre");
        let cols = r.cols;
        let n = c.u.grid.shown.len();
        c.key_down(&gfx, VK_HOME, Mods::NONE, false);
        assert_eq!(c.u.grid.cursor, 0);
        c.key_down(&gfx, VK_RIGHT, Mods::NONE, false);
        assert_eq!(c.u.grid.cursor, 1);
        c.key_down(&gfx, VK_DOWN, Mods::NONE, false);
        assert_eq!(c.u.grid.cursor, 1 + cols);
        c.key_down(&gfx, VK_UP, Mods::NONE, false);
        assert_eq!(c.u.grid.cursor, 1);
        c.key_down(&gfx, VK_LEFT, Mods::NONE, false);
        c.key_down(&gfx, VK_LEFT, Mods::NONE, false);
        assert_eq!(c.u.grid.cursor, 0);
        c.key_down(&gfx, VK_END, Mods::NONE, false);
        assert_eq!(c.u.grid.cursor, n - 1);
        // The last row shows in full, on a row boundary.
        let scroll = c.u.grid.scroll[1];
        assert_eq!(scroll % r.row_h, 0);
        assert_eq!(scroll, r.max_scroll(n));
        c.key_down(&gfx, VK_PRIOR, Mods::NONE, false);
        assert_eq!(
            c.u.grid.cursor,
            (n - 1).saturating_sub(r.page_rows() * cols)
        );
        // Shift extends; the keys fill "Library Selection" once they rest.
        c.key_down(&gfx, VK_HOME, Mods::NONE, false);
        c.take_effects();
        c.key_down(&gfx, VK_RIGHT, SHIFT, false);
        c.key_down(&gfx, VK_RIGHT, SHIFT, false);
        assert_eq!(c.u.grid.selected.len(), 3);
        let fx = c.take_effects();
        assert!(fx.timers.contains(&(TIMER_GRID, Some(GRID_FILL_MS))));
        let before = library_selection(&c).map(|v| v.len());
        c.timer(&gfx, TIMER_GRID);
        let n3: usize =
            c.u.grid
                .selected_albums()
                .iter()
                .map(|a| a.tracks as usize)
                .sum();
        assert_ne!(before, Some(n3));
        assert_eq!(library_selection(&c).map(|v| v.len()), Some(n3));
        // Ctrl+A takes every album; Ctrl+Up stays the volume shortcut.
        c.key_down(&gfx, VK_A, CTRL, false);
        assert_eq!(c.u.grid.selected.len(), n);
        let vol = c.m.volume_db;
        c.key_down(&gfx, VK_DOWN, CTRL, false);
        assert!(c.m.volume_db < vol || vol <= -100.0);
        // Del removes nothing from the playlist under the grid.
        let items = c.m.active_playlist().map(|p| p.items.len());
        c.key_down(&gfx, 0x2E, Mods::NONE, false);
        c.key_down(&gfx, 0x58, CTRL, false);
        assert_eq!(c.m.active_playlist().map(|p| p.items.len()), items);
    }

    #[test]
    fn type_ahead_by_album_title() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        let t = titles(&c);
        let target = t.iter().position(|s| !s.is_empty()).expect("a title");
        let first: Vec<char> = t[target].chars().take(3).collect();
        c.key_down(&gfx, VK_END, Mods::NONE, false);
        for ch in &first {
            c.char(&gfx, *ch);
        }
        let found = c.u.grid.cursor;
        let prefix: String = first.iter().collect();
        assert!(
            crate::util::text::fold(&t[found]).starts_with(&crate::util::text::fold(&prefix)),
            "{} {prefix}",
            t[found]
        );
        assert_eq!(selected_titles(&c), vec![t[found].clone()]);
    }

    #[test]
    fn wheel_and_scrollbar_scroll_by_rows() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = with_panel(&gfx);
        let r = c.grid_rects(Place::Panel).expect("panel");
        let n = c.u.grid.shown.len();
        assert!(r.max_scroll(n) > 0);
        let (x, y) = tile(&c, Place::Panel, 0);
        c.wheel(&gfx, -120, x, y, Mods::NONE);
        assert_eq!(c.u.grid.scroll[0], r.row_h);
        // Half a notch waits, the other half scrolls a row.
        c.wheel(&gfx, -60, x, y, Mods::NONE);
        assert_eq!(c.u.grid.scroll[0], r.row_h);
        c.wheel(&gfx, -60, x, y, Mods::NONE);
        assert_eq!(c.u.grid.scroll[0], 2 * r.row_h);
        c.wheel(&gfx, 2400, x, y, Mods::NONE);
        assert_eq!(c.u.grid.scroll[0], 0);
        // The thumb dragged to the bottom: the last row.
        let th = r.thumb(n, 0, 1.0).expect("thumb");
        c.mouse_move(&gfx, th.x + 2, th.y + 2, Mods::NONE);
        c.mouse_down(
            &gfx,
            MouseButton::Left,
            th.x + 2,
            th.y + 2,
            Mods::NONE,
            false,
        );
        c.mouse_move(&gfx, th.x + 2, r.scrollbar.bottom() + 50, Mods::NONE);
        assert_eq!(c.u.grid.thumb_drag, Some(Place::Panel));
        c.mouse_up(
            &gfx,
            MouseButton::Left,
            th.x + 2,
            r.scrollbar.bottom() + 50,
            Mods::NONE,
        );
        assert_eq!(c.u.grid.scroll[0], r.max_scroll(n));
        assert_eq!(c.u.grid.thumb_drag, None);
        // A click on the track pages up.
        let before = c.u.grid.scroll[0];
        c.mouse_down(
            &gfx,
            MouseButton::Left,
            r.scrollbar.x + 2,
            r.scrollbar.y + 2,
            Mods::NONE,
            false,
        );
        c.mouse_up(
            &gfx,
            MouseButton::Left,
            r.scrollbar.x + 2,
            r.scrollbar.y + 2,
            Mods::NONE,
        );
        assert!(c.u.grid.scroll[0] < before);
        assert_eq!(c.u.grid.scroll[0] % r.row_h, 0);
    }

    #[test]
    fn the_menu_sorts_resizes_and_sends() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        let (x, y) = tile(&c, Place::Center, 0);
        c.mouse_down(&gfx, MouseButton::Right, x, y, Mods::NONE, false);
        c.mouse_up(&gfx, MouseButton::Right, x, y, Mods::NONE);
        assert_eq!(c.menu.as_ref().map(|m| m.source), Some(MenuSource::Grid));
        let items = menu_items(&c);
        let labels: Vec<&str> = items.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Play",
                "Add to current playlist",
                "Send to new playlist",
                "Show in Explorer",
                "Sort by",
                "Size"
            ]
        );
        assert!(items.iter().all(|(_, e)| *e));
        c.close_menu();
        // The right click selected the tile; Send to a new playlist names it.
        let title = titles(&c)[0].clone();
        let n = c.m.playlists.len();
        c.exec(&gfx, Cmd::GridSendNew);
        assert_eq!(c.m.playlists.len(), n + 1);
        assert_eq!(c.m.active_playlist().map(|p| p.name.clone()), Some(title));
        // Add to the current playlist appends.
        let before = c.m.active_playlist().map_or(0, |p| p.items.len());
        c.exec(&gfx, Cmd::GridAddCurrent);
        assert_eq!(
            c.m.active_playlist().map(|p| p.items.len()),
            Some(before * 2)
        );
        // Sort by year: the years rise, those without one last.
        c.exec(&gfx, Cmd::GridSort(2));
        assert_eq!(c.u.grid.sort, Sort::Year);
        let years: Vec<u32> = (0..c.u.grid.shown.len())
            .filter_map(|i| c.grid_album(i).map(|a| a.year))
            .filter(|y| *y > 0)
            .collect();
        assert!(years.windows(2).all(|w| w[0] <= w[1]), "{years:?}");
        // The selection follows its album.
        assert_eq!(
            selected_titles(&c),
            vec![titles(&c)[c.u.grid.cursor].clone()]
        );
        // Size: small tiles take more columns, the covers load again.
        let cols = c.grid_rects(Place::Center).map(|r| r.cols);
        c.u.grid.covers.put(
            7,
            PixelImage {
                w: 1,
                h: 1,
                data: vec![0; 4],
                id: 9,
            },
            1 << 20,
            1,
        );
        c.exec(&gfx, Cmd::GridSize(0));
        assert_eq!(c.u.grid.size, TileSize::Small);
        assert!(c.u.grid.covers.is_empty());
        assert!(c.grid_rects(Place::Center).map(|r| r.cols) > cols);
        assert_eq!(c.grid_cover_px(), 96);
        // Show in Explorer goes to the window with the album's file.
        c.exec(&gfx, Cmd::GridShowInExplorer);
        assert!(c.take_effects().platform.contains(&Cmd::GridShowInExplorer));
        assert!(c.grid_file().is_some());
    }

    #[test]
    fn the_filter_panel_narrows_the_grid() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.apply_custom_layout(
            &gfx,
            Spec {
                left: [Some(Panel::Filter), None],
                right: [Some(Panel::AlbumGrid), None],
                density: Density::Detailed,
            },
        );
        c.take_effects();
        let all = c.u.grid.shown.len();
        assert_eq!(all, 16);
        assert!(c.u.grid.member.is_none());
        // A genre picked in the filter panel: only its albums.
        let i = c.u.filter.lists[0]
            .values
            .iter()
            .position(|v| v.label == "Jazz")
            .expect("Jazz");
        let rects = crate::ui::widgets::facets::layout(
            c.f.filter().expect("filter"),
            &c.u.filter,
            c.u.scale,
        );
        let rh = px(crate::ui::widgets::facets::ROW_H, 1.0);
        let y = rects[0].rows.y + (i as i32 + 1) * rh + rh / 2;
        click(&mut c, &gfx, (rects[0].rows.x + 20, y), Mods::NONE);
        let jazz: std::collections::HashSet<String> =
            c.m.store
                .iter()
                .filter(|t| t.genre.split(';').any(|g| g.trim() == "Jazz"))
                .map(|t| t.album.clone())
                .collect();
        assert!(!jazz.is_empty());
        let shown: std::collections::HashSet<String> = titles(&c).into_iter().collect();
        assert_eq!(shown, jazz);
        assert!(c.u.grid.member.is_some());
        // The header tells how many of all.
        assert_eq!(
            gw::summary(&c.u.grid),
            t!("grid.count_of", n = jazz.len(), total = all)
        );
        // Without the filter panel, every album again.
        c.apply_custom_layout(&gfx, panel_spec(None));
        c.take_effects();
        assert_eq!(c.u.grid.shown.len(), all);
    }

    #[test]
    fn the_library_answers_requests() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.library_backed = true;
        c.apply_custom_layout(&gfx, panel_spec(None));
        let q = c.take_effects().grid_query.expect("asked for");
        // An older answer is dropped, the current one shown.
        let (ix, _) = store_albums(&c.m);
        c.grid_answer(q.seq - 1, ix.list.clone(), None);
        assert!(!c.u.grid.loaded);
        c.grid_answer(q.seq, ix.list.clone(), Some(vec![0, 1]));
        assert_eq!(c.u.grid.shown.len(), 2);
        // A click asks for the album's tracks, which then fill the playlist.
        let at = tile(&c, Place::Panel, 1);
        click(&mut c, &gfx, at, Mods::NONE);
        let (seq, keys) = c.take_effects().grid_tracks.expect("tracks asked for");
        assert_eq!(keys, vec![c.u.grid.album(1).map(|a| a.key).unwrap_or(1)]);
        let tracks: Vec<TrackInfo> = c.m.store.iter().take(2).map(|t| (**t).clone()).collect();
        c.tree_tracks_ready(&gfx, seq, tracks);
        assert_eq!(library_selection(&c).map(|v| v.len()), Some(2));
    }

    #[test]
    fn focus_and_tab_order() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = with_panel(&gfx);
        let at = tile(&c, Place::Panel, 0);
        click(&mut c, &gfx, at, Mods::NONE);
        assert_eq!((c.u.pane, c.u.grid.place), (Pane::Grid, Place::Panel));
        // Tab goes round: list, buttons, combo, grid.
        for _ in 0..20 {
            c.key_down(&gfx, VK_TAB, Mods::NONE, false);
            if c.u.pane == Pane::Grid && c.u.focused_button.is_none() && !c.u.combo_focused {
                break;
            }
        }
        assert_eq!(c.u.pane, Pane::Grid);
        // The panel taken out of the layout: the list has the keyboard.
        c.apply_custom_layout(&gfx, Spec::advanced());
        assert_eq!(c.u.pane, Pane::List);
        // In the centre view the list's stop is the grid.
        c.exec(&gfx, Cmd::AlbumGrid);
        assert_eq!((c.u.pane, c.u.grid.place), (Pane::Grid, Place::Center));
        c.exec(&gfx, Cmd::AlbumGrid);
        assert_eq!(c.u.pane, Pane::List);
    }

    #[test]
    fn sort_size_and_view_persist() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        c.exec(&gfx, Cmd::GridSort(3));
        c.exec(&gfx, Cmd::GridSize(2));
        let st = c.state_out(&crate::config::state::State::default());
        assert!(st.view.album_grid);
        assert_eq!(st.album_grid.sort.as_deref(), Some("added"));
        assert_eq!(st.album_grid.size.as_deref(), Some("large"));
        let mut d = controller(&gfx);
        d.apply_state(&st);
        d.layout(&gfx, 1280, 769);
        assert!(d.u.grid.center && d.f.grid.is_some());
        assert_eq!(
            (d.u.grid.sort, d.u.grid.size),
            (Sort::Added, TileSize::Large)
        );
        assert_eq!(d.u.pane, Pane::Grid);
        // The defaults are left out.
        let e = controller(&gfx);
        let st = e.state_out(&crate::config::state::State::default());
        assert!(!st.view.album_grid);
        assert_eq!(st.album_grid, AlbumGridState::default());
    }

    #[test]
    fn every_layout_has_the_centre_view() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for l in [
            LayoutKind::Classic,
            LayoutKind::Advanced,
            LayoutKind::Custom,
        ] {
            let mut c = controller(&gfx);
            c.set_layout(&gfx, l);
            c.exec(&gfx, Cmd::AlbumGrid);
            c.take_effects();
            let g = c.f.grid.expect("centre view");
            assert!(g.w > 300 && g.h > 300, "{l:?} {g:?}");
            // The grid covers the tabs and the list.
            assert!(g.contains(c.f.rows.x + 5, c.f.rows.y + 5), "{l:?}");
            let tab = c.f.tab_strip;
            let h = hit_test(&c.m, &c.u, &c.f, tab.x + 5, tab.y + tab.h / 2);
            assert!(
                matches!(h, Hit::Grid(Place::Center, _) | Hit::None),
                "{l:?} {h:?}"
            );
            let (x, y) = tile(&c, Place::Center, 0);
            let h = hit_test(&c.m, &c.u, &c.f, x, y);
            assert_eq!(h, Hit::Grid(Place::Center, Part::Tile(0)), "{l:?}");
        }
    }

    #[test]
    fn hover_marks_one_tile() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = centre(&gfx);
        c.take_effects();
        let (x, y) = tile(&c, Place::Center, 2);
        c.mouse_move(&gfx, x, y, Mods::NONE);
        assert_eq!(c.u.hover, Hit::Grid(Place::Center, Part::Tile(2)));
        let fx = c.take_effects();
        let r = c.grid_hit_rect(Place::Center, Part::Tile(2)).expect("tile");
        // Only that tile repaints.
        assert!(!fx.redraw_all);
        assert_eq!(fx.dirty, vec![r]);
    }

    #[test]
    fn texts_in_both_languages() {
        use crate::app::menus::{grid_context, in_lang, plain_label};
        use crate::i18n::Lang;
        let keys = [
            "grid.title",
            "grid.empty",
            "grid.no_match",
            "grid.count_of",
            "grid.menu_sort",
            "grid.menu_size",
            "grid.sort_album",
            "grid.sort_artist",
            "grid.sort_year",
            "grid.sort_added",
            "grid.size_small",
            "grid.size_medium",
            "grid.size_large",
            "menu.view.album_grid",
            "dialog.layout.album_grid",
        ];
        let en = |k| crate::i18n::text_in(Lang::En, k);
        let tr = |k| crate::i18n::text_in(Lang::Tr, k);
        for k in keys
            .into_iter()
            .chain(["grid.count.one", "grid.count.other"])
        {
            assert!(!en(k).is_empty() && en(k) != k, "{k}");
            assert!(!tr(k).is_empty() && tr(k) != k, "{k}");
            assert_ne!(en(k), tr(k), "{k}");
        }
        assert_eq!(tr("menu.view.album_grid"), "&Albüm ızgarası");
        assert_eq!(tr("grid.title"), "Albümler");
        let m = in_lang(Lang::Tr, || {
            grid_context(true, Sort::Album, TileSize::Medium)
        });
        let names: Vec<String> = m
            .items
            .iter()
            .filter(|i| !i.is_separator())
            .map(|i| plain_label(&i.label))
            .collect();
        assert_eq!(
            names,
            [
                "Çal",
                "Geçerli çalma listesine ekle",
                "Yeni çalma listesine gönder",
                "Dosya Gezgini'nde göster",
                "Sırala",
                "Boyut"
            ]
        );
        // Without albums only the order and the size are offered.
        let m = in_lang(Lang::En, || {
            grid_context(false, Sort::Album, TileSize::Medium)
        });
        let on: Vec<bool> = m
            .items
            .iter()
            .filter(|i| !i.is_separator())
            .map(|i| i.enabled)
            .collect();
        assert_eq!(on, [false, false, false, false, true, true]);
    }
}
