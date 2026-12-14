//! The custom layout's filter panel (Faz 32b): clicks, keys, wheel and scrollbar
//! of its lists, their menus, the requests for the lists (the library's reader
//! thread answers them, or the track store in the demo) and the "Library
//! Selection" playlist the lists fill.
//!
//! A click that changes a selection fills "Library Selection" at once; keys that
//! move the selection ask for the lists at once and fill the playlist once they
//! rest ([`FILTER_FILL_MS`]). Enter and a double click fill it and play.
//!
//! The search box (Faz 32c) narrows the tracks list 0 starts from. Typing asks
//! for the lists and fills "Library Selection" once it rests
//! ([`FILTER_SEARCH_MS`]); Esc, which clears it, and Enter do so at once.

use super::tree::{library_order, library_selection_name, TreeAction, TreePending};
use super::*;
use crate::library::facets::{Cascade, FacetIndex, Field, Level, ListResult, Source, MAX_LISTS};
use crate::library::track::TrackInfo;
use crate::ui::widgets::facets::{self as fw, FacetList, ListRects};

/// Timer: the keys rested, the moved selection fills "Library Selection".
pub const TIMER_FILTER: usize = 11;
/// How long the keys must rest.
pub const FILTER_FILL_MS: u32 = 300;
/// How long typing in the search box must rest before the lists are asked for
/// (the library search dialog's pace: each answer is a pass over the library).
pub const FILTER_SEARCH_MS: u32 = 200;
/// `A`, for Ctrl+A.
const VK_A: u32 = 0x41;

/// A request for the library: the lists' fields and selections, the search box
/// text and, with `tracks`, the number of the
/// [`crate::app::library::LibEvent::TreeTracks`] answer bringing the tracks they
/// let through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterQuery {
    pub seq: u64,
    pub levels: Vec<Level>,
    pub search: String,
    pub tracks: Option<u64>,
}

impl Controller {
    fn filter_rects(&self) -> Vec<ListRects> {
        self.f
            .filter()
            .map(|a| fw::layout(a, &self.u.filter, self.u.scale))
            .unwrap_or_default()
    }

    pub(super) fn dirty_filter(&mut self) {
        if let Some(r) = self.f.filter() {
            self.dirty(r);
        }
    }

    fn filter_shown(&self) -> bool {
        self.f.filter().is_some()
    }

    /// After a layout: the lists are asked for once the panel shows (and again
    /// after a library change while hidden); the scroll offsets stay in range.
    pub(super) fn filter_after_layout(&mut self, gfx: &Gfx) {
        if !self.filter_shown() {
            return;
        }
        if self.u.filter.stale {
            self.filter_query(gfx, None);
        }
        self.clamp_filter_scrolls();
    }

    /// The library changed: the lists are asked for again (selections are kept
    /// by value), now when the panel shows, else once it does.
    pub fn filter_library_changed(&mut self, gfx: &Gfx) {
        if self.filter_shown() {
            self.filter_query(gfx, None);
        } else {
            self.u.filter.stale = true;
        }
    }

    /// Asks for the lists; with `action`, also for the tracks they let through,
    /// which [`Controller::tree_tracks_ready`] then puts to use.
    fn filter_query(&mut self, gfx: &Gfx, action: Option<TreeAction>) {
        self.u.filter.stale = false;
        // The album grid shows the albums the lists let through (Faz 35).
        self.grid_filter_changed(gfx);
        self.filter_seq += 1;
        let seq = self.filter_seq;
        let levels = self.u.filter.levels();
        let search = self.u.filter.search.trim().to_string();
        let tracks = action.map(|action| {
            self.tree_seq += 1;
            let label = self.filter_label();
            self.tree_pending = Some(TreePending {
                seq: self.tree_seq,
                action,
                label,
            });
            self.tree_seq
        });
        if self.library_backed {
            // A fill asked for earlier in this event still stands.
            let tracks = tracks.or(self.fx.filter_query.as_ref().and_then(|q| q.tracks));
            self.fx.filter_query = Some(FilterQuery {
                seq,
                levels,
                search,
                tracks,
            });
            return;
        }
        let (cascade, total, rows) = self.store_facets(&levels, &search, tracks.is_some());
        self.filter_answer(seq, cascade.lists, total);
        if let Some(t) = tracks {
            self.tree_tracks_ready(gfx, t, rows);
        }
    }

    /// The lists from the track store (no library: the demo) over the tracks the
    /// search box text `search` lets through, with the tracks they let through
    /// when `rows`.
    fn store_facets(
        &self,
        levels: &[Level],
        search: &str,
        rows: bool,
    ) -> (Cascade, u32, Vec<TrackInfo>) {
        let mut tracks: Vec<&TrackInfo> = self
            .m
            .store
            .iter()
            .map(|t| t.as_ref())
            .filter(|t| !t.is_stream())
            .collect();
        tracks.sort_by(|a, b| library_order(a, b));
        let fields: Vec<Field> = levels.iter().map(|l| l.field).collect();
        let ix = FacetIndex::build(
            tracks
                .iter()
                .enumerate()
                .map(|(i, t)| (i as i64, Source::of(t))),
            &fields,
            !search.is_empty(),
        );
        let within = ix.search(search);
        let cascade = ix.cascade_within(levels, within.as_deref());
        let out = if rows {
            ix.ids(&cascade.result)
                .into_iter()
                .filter_map(|i| tracks.get(i as usize))
                .map(|t| (*t).clone())
                .collect()
        } else {
            Vec::new()
        };
        (cascade, ix.len() as u32, out)
    }

    /// The lists for request `seq` (an older answer is dropped): each list takes
    /// its values and the selected keys that are among them.
    pub fn filter_answer(&mut self, seq: u64, lists: Vec<ListResult>, total: u32) {
        if seq != self.filter_seq {
            return;
        }
        let p = &mut self.u.filter;
        p.loaded = true;
        p.total = total;
        for (l, r) in p.lists.iter_mut().zip(lists) {
            if l.field == r.field {
                l.apply(r);
            }
        }
        self.clamp_filter_scrolls();
        self.dirty_filter();
    }

    fn clamp_filter_scrolls(&mut self) {
        let s = self.u.scale;
        let rects = self.filter_rects();
        for (l, r) in self.u.filter.lists.iter_mut().zip(&rects) {
            l.scroll = fw::snap_scroll(r, l, l.scroll, s);
        }
    }

    /// Name of a new playlist made from the panel: the selected values of the
    /// lowest list with a selection, else "Library Selection".
    fn filter_label(&self) -> String {
        let Some(l) = self
            .u
            .filter
            .lists
            .iter()
            .rev()
            .find(|l| !l.selected.is_empty())
        else {
            return library_selection_name().to_string();
        };
        let labels: Vec<&str> = l
            .values
            .iter()
            .filter(|v| l.selected.contains(&v.key))
            .map(|v| fw::value_label(l.field, &v.label))
            .collect();
        match labels.len() {
            0 => library_selection_name().to_string(),
            1..=3 => labels.join(", "),
            _ => format!("{}, \u{2026}", labels[..3].join(", ")),
        }
    }

    /// A selection changed: the lists are asked for; `now`: "Library Selection"
    /// is filled at once (a click), else once the keys rest.
    fn filter_selection_changed(&mut self, gfx: &Gfx, now: bool) {
        self.dirty_filter();
        if now {
            self.filter_fill_due = false;
            self.fx.timers.push((TIMER_FILTER, None));
            self.filter_query(gfx, Some(TreeAction::Selection));
        } else {
            self.filter_fill_due = true;
            self.fx.timers.push((TIMER_FILTER, Some(FILTER_FILL_MS)));
            self.filter_query(gfx, None);
        }
    }

    /// [`TIMER_FILTER`]: the keys (or the typing in the search box) rested.
    pub(super) fn filter_timer(&mut self, gfx: &Gfx) {
        self.fx.timers.push((TIMER_FILTER, None));
        if std::mem::take(&mut self.filter_fill_due) {
            self.filter_query(gfx, Some(TreeAction::Selection));
        }
    }

    /// The search box text changed to `text` (the native EDIT's): the lists and
    /// "Library Selection" follow once the typing rests.
    pub fn filter_search_changed(&mut self, text: &str) {
        if self.u.filter.search == text {
            return;
        }
        let before = self.u.filter.search.trim().to_string();
        self.u.filter.search = text.to_string();
        self.fx.save_state = true;
        self.dirty_filter();
        if self.u.filter.search.trim() == before {
            // Spaces around the text change nothing.
            return;
        }
        if !self.filter_shown() {
            self.u.filter.stale = true;
            return;
        }
        self.filter_fill_due = true;
        self.fx.timers.push((TIMER_FILTER, Some(FILTER_SEARCH_MS)));
    }

    /// Esc in the search box: an empty box gives the focus to the lists (`false`),
    /// else the text goes and the lists follow at once (`true`; the window then
    /// empties the EDIT, whose change notice finds nothing left to do).
    pub fn filter_search_clear(&mut self, gfx: &Gfx) -> bool {
        if self.u.filter.search.is_empty() {
            let i = self.u.filter.focus;
            self.focus_filter_list(i);
            return false;
        }
        let had = !self.u.filter.search.trim().is_empty();
        self.u.filter.search.clear();
        self.fx.save_state = true;
        self.dirty_filter();
        if had {
            self.filter_selection_changed(gfx, true);
        }
        true
    }

    /// Enter / Down in the search box: what the typing asked for happens now and
    /// the focused list takes the keyboard.
    pub fn filter_search_commit(&mut self, gfx: &Gfx) {
        if std::mem::take(&mut self.filter_fill_due) {
            self.fx.timers.push((TIMER_FILTER, None));
            self.filter_query(gfx, Some(TreeAction::Selection));
        }
        let i = self.u.filter.focus;
        self.focus_filter_list(i);
    }

    /// The search box takes the keyboard (a click on its frame, Tab).
    pub(super) fn focus_filter_search(&mut self) {
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
            self.dirty_tree();
        }
        self.set_pane(Pane::Filter);
        self.u.filter.search_focused = true;
        self.fx.filter_search_focus = Some(true);
        self.dirty_filter();
    }

    /// The search box EDIT got or lost the keyboard focus (the window says so).
    pub fn filter_search_focus_changed(&mut self, focused: bool) {
        if focused {
            if self.u.search_focused {
                self.u.search_focused = false;
                self.dirty_tree();
            }
            self.set_pane(Pane::Filter);
        }
        if self.u.filter.search_focused != focused {
            self.u.filter.search_focused = focused;
            self.dirty_filter();
        }
    }

    /// The search box gives up the keyboard focus (another part of the window
    /// takes it).
    pub(super) fn leave_filter_search(&mut self) {
        if self.u.filter.search_focused {
            self.u.filter.search_focused = false;
            self.fx.filter_search_focus = Some(false);
            self.dirty_filter();
        }
    }

    /// Tab in the search box: the first list takes the keyboard (the typing's
    /// request still waits for it to rest); Shift+Tab: the focus goes back past
    /// the panel.
    pub fn filter_search_tab(&mut self, back: bool) {
        if back {
            self.cycle_focus(true);
        } else {
            self.focus_filter_list(0);
            self.filter_reveal(0);
        }
    }

    /// The row menu's commands, Enter and double click: the tracks the lists let
    /// through go to "Library Selection" (and play), the current playlist or a
    /// new one.
    pub(super) fn filter_action(&mut self, gfx: &Gfx, action: TreeAction) {
        if self.u.filter.loaded && self.u.filter.total == 0 {
            return;
        }
        self.filter_fill_due = false;
        self.fx.timers.push((TIMER_FILTER, None));
        self.filter_query(gfx, Some(action));
    }

    /// The panel takes the keyboard, list `i` the focus (it opens when the
    /// others are folded).
    pub(super) fn focus_filter_list(&mut self, i: usize) {
        if self.u.pane != Pane::Filter {
            // Type-to-find starts over in the panel.
            self.find.clear();
        }
        self.set_pane(Pane::Filter);
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
            self.dirty_tree();
        }
        self.leave_filter_search();
        let n = self.u.filter.lists.len();
        if n > 0 {
            self.u.filter.focus = i.min(n - 1);
        }
        self.clamp_filter_scrolls();
        self.dirty_filter();
    }

    /// Tab / Shift+Tab in the panel: the next / previous list; `false` past the
    /// last / first one (the focus then leaves the panel).
    pub(super) fn filter_tab(&mut self, back: bool) -> bool {
        let p = &self.u.filter;
        let next = if back {
            p.focus.checked_sub(1)
        } else {
            (p.focus + 1 < p.lists.len()).then_some(p.focus + 1)
        };
        match next {
            Some(i) => {
                self.focus_filter_list(i);
                self.filter_reveal(i);
                true
            }
            None => false,
        }
    }

    /// Selection change of a click on row `row` of list `i` (Ctrl toggles, Shift
    /// extends from the anchor, All clears); whether the selection changed.
    fn filter_click(&mut self, i: usize, row: usize, mods: Mods) -> bool {
        let Some(l) = self.u.filter.lists.get_mut(i) else {
            return false;
        };
        let before = l.selected.clone();
        let key = |l: &FacetList, r: usize| {
            r.checked_sub(1)
                .and_then(|k| l.values.get(k))
                .map(|v| v.key.clone())
        };
        if row == 0 {
            l.selected.clear();
        } else if mods.ctrl && !mods.shift {
            if let Some(k) = key(l, row) {
                if !l.selected.remove(&k) {
                    l.selected.insert(k);
                }
            }
        } else if mods.shift {
            let (a, b) = (l.anchor.min(row), l.anchor.max(row));
            if !mods.ctrl {
                l.selected.clear();
            }
            for r in a.max(1)..=b {
                if let Some(k) = key(l, r) {
                    l.selected.insert(k);
                }
            }
        } else {
            l.selected.clear();
            if let Some(k) = key(l, row) {
                l.selected.insert(k);
            }
        }
        l.cursor = row.min(l.rows() - 1);
        if !mods.shift {
            l.anchor = l.cursor;
        }
        l.selected != before
    }

    /// Left press in the panel.
    pub(super) fn filter_down(&mut self, gfx: &Gfx, h: Hit, y: i32, mods: Mods, double: bool) {
        match h {
            Hit::FilterSearch => self.focus_filter_search(),
            Hit::FilterHeader(i) | Hit::FilterEmpty(i) => self.focus_filter_list(i),
            Hit::FilterRow(i, row) => {
                self.focus_filter_list(i);
                if double && !mods.any() {
                    self.filter_click(i, row, Mods::NONE);
                    self.dirty_filter();
                    self.filter_action(gfx, TreeAction::Play);
                    return;
                }
                if self.filter_click(i, row, mods) {
                    self.filter_selection_changed(gfx, true);
                }
                self.dirty_filter();
            }
            Hit::FilterThumb(i) => {
                self.focus_filter_list(i);
                let rects = self.filter_rects();
                let thumb = match (rects.get(i), self.u.filter.lists.get(i)) {
                    (Some(r), Some(l)) => fw::thumb(r, l, self.u.scale),
                    _ => None,
                };
                if let Some(t) = thumb {
                    self.drag = Drag::FilterThumb {
                        list: i,
                        grab: y - t.y,
                    };
                    self.u.filter.thumb_drag = Some(i);
                    self.fx.capture = Some(true);
                    self.dirty_filter();
                }
            }
            Hit::FilterTrack(i) => {
                self.focus_filter_list(i);
                let rects = self.filter_rects();
                let s = self.u.scale;
                let (Some(r), Some(l)) = (rects.get(i), self.u.filter.lists.get(i)) else {
                    return;
                };
                let Some(t) = fw::thumb(r, l, s) else {
                    return;
                };
                let rh = px(fw::ROW_H, s).max(1);
                let step = ((r.rows.h / rh - 1).max(1)) * rh;
                let dir = if y < t.y { -1 } else { 1 };
                let target = l.scroll + dir * step;
                self.set_filter_scroll(i, target);
            }
            _ => {}
        }
    }

    /// Right press: the row under the mouse becomes the selection when it is not
    /// selected. The lists follow, but "Library Selection" is not filled (the
    /// menu's Send / Add go to the playlist shown now).
    pub(super) fn filter_right_down(&mut self, gfx: &Gfx, h: Hit) {
        match h {
            Hit::FilterRow(i, row) => {
                self.focus_filter_list(i);
                let selected = self
                    .u
                    .filter
                    .lists
                    .get(i)
                    .is_some_and(|l| l.is_selected(row));
                if !selected && self.filter_click(i, row, Mods::NONE) {
                    self.filter_query(gfx, None);
                }
                self.dirty_filter();
            }
            Hit::FilterHeader(i) | Hit::FilterEmpty(i) => self.focus_filter_list(i),
            _ => {}
        }
    }

    /// The menus: the header's (the list's field, Add / Remove list) or the
    /// rows' (Play, Send / Add to the current playlist, Send to a new one).
    pub(super) fn filter_context_menu(
        &mut self,
        gfx: &Gfx,
        h: Hit,
        x: i32,
        y: i32,
        keyboard: bool,
    ) {
        let p = &self.u.filter;
        let (source, menu) = match h {
            Hit::FilterHeader(i) => {
                let Some(l) = p.lists.get(i) else {
                    return;
                };
                let others: Vec<Field> = p
                    .lists
                    .iter()
                    .enumerate()
                    .filter(|(k, _)| *k != i)
                    .map(|(_, o)| o.field)
                    .collect();
                (
                    MenuSource::FilterHeader(i),
                    menus::filter_header_context(l.field, &others, p.lists.len()),
                )
            }
            _ => {
                let tracks = !(p.loaded && p.total == 0);
                (MenuSource::Filter, menus::filter_context(tracks))
            }
        };
        self.open_menu(gfx, source, menu, Anchor::At(x, y), keyboard);
    }

    /// `Shift+F10` / Apps key in the panel: the row menu at the cursor.
    pub(super) fn filter_keyboard_menu(&mut self, gfx: &Gfx) {
        let i = self.u.filter.focus;
        let rects = self.filter_rects();
        let (Some(r), Some(l)) = (rects.get(i), self.u.filter.lists.get(i)) else {
            return;
        };
        let rh = px(fw::ROW_H, self.u.scale);
        let y = r.rows.y + (l.cursor as i32 + 1) * rh - l.scroll;
        let x = r.rows.x + px(40, self.u.scale);
        let h = Hit::FilterRow(i, l.cursor);
        self.filter_context_menu(
            gfx,
            h,
            x,
            y.clamp(r.rows.y, r.rows.bottom().max(r.header.bottom())),
            true,
        );
    }

    fn set_filter_scroll(&mut self, i: usize, y: i32) {
        let rects = self.filter_rects();
        let s = self.u.scale;
        let (Some(r), Some(l)) = (rects.get(i), self.u.filter.lists.get_mut(i)) else {
            return;
        };
        let v = fw::snap_scroll(r, l, y, s);
        if v != l.scroll {
            l.scroll = v;
            self.dirty_filter();
        }
    }

    /// Scrolls list `i`'s cursor row into view.
    fn filter_reveal(&mut self, i: usize) {
        let rects = self.filter_rects();
        let s = self.u.scale;
        let (Some(r), Some(l)) = (rects.get(i), self.u.filter.lists.get(i)) else {
            return;
        };
        let rh = px(fw::ROW_H, s).max(1);
        let top = l.cursor as i32 * rh;
        let target = if top < l.scroll {
            top
        } else if top + rh > l.scroll + r.rows.h {
            // Whole rows: the cursor row shows in full at the bottom.
            (top + rh - r.rows.h + rh - 1) / rh * rh
        } else {
            return;
        };
        self.set_filter_scroll(i, target);
    }

    pub(super) fn filter_wheel(&mut self, h: Hit, delta: i32) {
        let i = match h {
            Hit::FilterRow(i, _)
            | Hit::FilterHeader(i)
            | Hit::FilterEmpty(i)
            | Hit::FilterThumb(i)
            | Hit::FilterTrack(i) => i,
            _ => return,
        };
        let rects = self.filter_rects();
        let s = self.u.scale;
        let (Some(r), Some(l)) = (rects.get(i), self.u.filter.lists.get(i)) else {
            return;
        };
        let rh = px(fw::ROW_H, s).max(1);
        let step = if self.wheel_lines == u32::MAX {
            (r.rows.h / rh - 1).max(1) * rh
        } else {
            self.wheel_lines as i32 * rh
        };
        // Whole rows; what a fine wheel or a touchpad sends short of a row waits.
        let want = delta * step / 120 + self.filter_wheel_rest;
        let rows = want / rh;
        self.filter_wheel_rest = want - rows * rh;
        let y = l.scroll - rows * rh;
        self.set_filter_scroll(i, y);
    }

    /// Thumb drag of list `list` to the mouse at `y`.
    pub(super) fn filter_thumb_move(&mut self, list: usize, grab: i32, y: i32) {
        let rects = self.filter_rects();
        let s = self.u.scale;
        let (Some(r), Some(l)) = (rects.get(list), self.u.filter.lists.get(list)) else {
            return;
        };
        let Some(t) = fw::thumb(r, l, s) else {
            return;
        };
        let travel = (r.scrollbar.h - t.h).max(1) as f64;
        let frac = ((y - grab - r.scrollbar.y) as f64 / travel).clamp(0.0, 1.0);
        let target = (frac * fw::max_scroll(r, l, s) as f64).round() as i32;
        self.set_filter_scroll(list, target);
    }

    pub(super) fn filter_thumb_end(&mut self) {
        if self.u.filter.thumb_drag.take().is_some() {
            self.dirty_filter();
        }
    }

    /// Keys while the panel has the focus; whether the key was used.
    pub(super) fn filter_key(&mut self, gfx: &Gfx, vk: u32, mods: Mods) -> bool {
        if mods.alt {
            return false;
        }
        let i = self.u.filter.focus;
        let rects = self.filter_rects();
        let page = rects.get(i).map_or(1, |r| fw::page_rows(r, self.u.scale));
        let Some((n, cur)) = self.u.filter.lists.get(i).map(|l| (l.rows(), l.cursor)) else {
            return false;
        };
        if vk == VK_RETURN && !mods.any() {
            self.filter_action(gfx, TreeAction::Play);
            return true;
        }
        if vk == VK_A && mods.ctrl && !mods.shift {
            let changed = match self.u.filter.lists.get_mut(i) {
                Some(l) => {
                    let before = std::mem::take(&mut l.selected);
                    l.selected = l.values.iter().map(|v| v.key.clone()).collect();
                    l.selected != before
                }
                None => false,
            };
            if changed {
                self.filter_selection_changed(gfx, true);
            }
            return true;
        }
        let ctrl = Mods {
            ctrl: true,
            shift: false,
            alt: false,
        };
        if vk == VK_SPACE && mods.ctrl {
            if self.filter_click(i, cur, ctrl) {
                self.filter_selection_changed(gfx, false);
            }
            self.dirty_filter();
            return true;
        }
        if !matches!(vk, VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END) {
            return false;
        }
        // Ctrl+Up / Ctrl+Down stay the volume shortcuts (§6.1), as in the playlist.
        if mods.ctrl && matches!(vk, VK_UP | VK_DOWN) {
            return false;
        }
        let cur = cur.min(n - 1);
        let target = match vk {
            VK_UP => cur.saturating_sub(1),
            VK_DOWN => (cur + 1).min(n - 1),
            VK_PRIOR => cur.saturating_sub(page),
            VK_NEXT => (cur + page).min(n - 1),
            VK_HOME => 0,
            _ => n - 1,
        };
        let changed = if mods.ctrl && !mods.shift {
            if let Some(l) = self.u.filter.lists.get_mut(i) {
                l.cursor = target;
            }
            false
        } else {
            self.filter_click(i, target, mods)
        };
        self.filter_reveal(i);
        if changed {
            self.filter_selection_changed(gfx, false);
        }
        self.dirty_filter();
        true
    }

    /// Type-to-find (§15) in the focused list: the next value starting with
    /// the typed text becomes the selection.
    pub(super) fn filter_find(&mut self, gfx: &Gfx, c: char) {
        let now = (self.clock)();
        if now.saturating_sub(self.find_at) > FIND_TIMEOUT_MS {
            self.find.clear();
        }
        if c == ' ' && self.find.is_empty() {
            return;
        }
        self.find.push(c);
        self.find_at = now;
        let i = self.u.filter.focus;
        let Some(l) = self.u.filter.lists.get(i) else {
            return;
        };
        let n = l.values.len();
        if n == 0 {
            return;
        }
        let needle = crate::util::text::fold(&self.find);
        // Value index of the cursor (the All row counts as before the first).
        let start = l.cursor.saturating_sub(1);
        let first = if self.find.chars().count() == 1 && l.cursor > 0 {
            start + 1
        } else {
            start
        };
        let found = (0..n).map(|k| (first + k) % n).find(|&k| {
            l.values.get(k).is_some_and(|v| {
                crate::util::text::fold(fw::value_label(l.field, &v.label)).starts_with(&needle)
            })
        });
        if let Some(k) = found {
            if self.filter_click(i, k + 1, Mods::NONE) {
                self.filter_selection_changed(gfx, false);
            }
            self.filter_reveal(i);
            self.dirty_filter();
        }
    }

    /// The list a header menu command applies to (right-clicked header, else
    /// the focused list).
    fn filter_menu_target(&self) -> usize {
        self.filter_menu_list.unwrap_or(self.u.filter.focus)
    }

    /// Header menu › a field: the list shows it from now on (its selection
    /// goes; a field another list shows is not taken).
    pub(super) fn filter_set_field(&mut self, gfx: &Gfx, field: u8) {
        let Some(&f) = Field::ALL.get(usize::from(field)) else {
            return;
        };
        let i = self.filter_menu_target();
        let p = &mut self.u.filter;
        if p.lists
            .iter()
            .enumerate()
            .any(|(k, l)| k != i && l.field == f)
        {
            return;
        }
        let Some(l) = p.lists.get_mut(i) else {
            return;
        };
        if l.field == f {
            return;
        }
        let had = !l.selected.is_empty();
        *l = FacetList::new(f);
        self.fx.save_state = true;
        self.focus_filter_list(i);
        self.filter_lists_changed(gfx, had);
    }

    /// Header menu › Add list: a list with the first field no list shows, below
    /// the right-clicked one (at most [`MAX_LISTS`]).
    pub(super) fn filter_add_list(&mut self, gfx: &Gfx) {
        let i = self.filter_menu_target();
        let p = &mut self.u.filter;
        if p.lists.len() >= MAX_LISTS {
            return;
        }
        let Some(f) = Field::ALL
            .into_iter()
            .find(|f| !p.lists.iter().any(|l| l.field == *f))
        else {
            return;
        };
        let at = (i + 1).min(p.lists.len());
        p.lists.insert(at, FacetList::new(f));
        self.fx.save_state = true;
        self.focus_filter_list(at);
        self.filter_lists_changed(gfx, false);
    }

    /// Header menu › Remove list (one list always stays).
    pub(super) fn filter_remove_list(&mut self, gfx: &Gfx) {
        let i = self.filter_menu_target();
        let p = &mut self.u.filter;
        if p.lists.len() <= 1 || i >= p.lists.len() {
            return;
        }
        let had = !p.lists.remove(i).selected.is_empty();
        p.focus = p.focus.min(p.lists.len() - 1);
        self.fx.save_state = true;
        self.filter_lists_changed(gfx, had);
    }

    /// The lists themselves changed: asked for again; "Library Selection" is
    /// filled when a selection went with them (the tracks changed).
    fn filter_lists_changed(&mut self, gfx: &Gfx, selection_gone: bool) {
        self.dirty_filter();
        if selection_gone {
            self.filter_selection_changed(gfx, true);
        } else {
            self.filter_query(gfx, None);
        }
    }

    /// `state.toml` `[filter_panel]`: the search box text and each list's field
    /// and selected values (as shown; the none value as "").
    pub fn filter_state(&self) -> crate::config::state::FilterPanelState {
        use crate::config::state::{FilterListState, FilterPanelState};
        FilterPanelState {
            search: self.u.filter.search.clone(),
            lists: self
                .u
                .filter
                .lists
                .iter()
                .map(|l| FilterListState {
                    field: l.field.key().to_string(),
                    selected: l
                        .keys()
                        .into_iter()
                        .map(|k| {
                            l.values
                                .iter()
                                .find(|v| v.key == k)
                                .map_or(k, |v| v.label.clone())
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// The panel from `state.toml` (unknown fields are skipped; nothing usable
    /// keeps the default lists). The lists are asked for once the panel shows.
    pub fn apply_filter_state(&mut self, st: &crate::config::state::FilterPanelState) {
        // As the EDIT's limit; one line.
        let search: String = st
            .search
            .chars()
            .filter(|c| !c.is_control())
            .take(200)
            .collect();
        let lists: Vec<(Field, Vec<String>)> = st
            .lists
            .iter()
            .filter_map(|l| Some((Field::parse(&l.field)?, l.selected.clone())))
            .collect();
        if lists.is_empty() {
            self.u.filter.search = search;
            return;
        }
        let fields: Vec<Field> = lists.iter().map(|(f, _)| *f).collect();
        let mut panel = fw::FilterPanel::with_fields(&fields);
        for l in &mut panel.lists {
            if let Some((_, sel)) = lists.iter().find(|(f, _)| *f == l.field) {
                l.selected = sel
                    .iter()
                    .map(|v| crate::library::query::fold(v.trim()))
                    .collect();
            }
        }
        panel.search = search;
        self.u.filter = panel;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use crate::sys::com::ComGuard;
    use crate::ui::layout_c::{Density, Panel, Spec};
    use crate::ui::menu::{Action, Check};
    use crate::ui::theme::SystemTheme;

    const VK_HOME: u32 = 0x24;
    const VK_END: u32 = 0x23;
    const VK_DOWN: u32 = 0x28;
    const VK_NEXT: u32 = 0x22;
    const VK_TAB: u32 = 0x09;
    const VK_RETURN: u32 = 0x0D;
    const VK_APPS: u32 = 0x5D;
    const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };

    /// The filter panel over the properties on the left.
    fn spec() -> Spec {
        Spec {
            left: [Some(Panel::Filter), Some(Panel::Properties)],
            right: [None, None],
            density: Density::Detailed,
        }
    }

    fn track(path: &str, artist: &str, album: &str, genre: &str) -> TrackInfo {
        TrackInfo {
            path: format!("C:\\Music\\{path}.flac"),
            title: path.to_string(),
            artist: artist.to_string(),
            album_artist: artist.to_string(),
            album: album.to_string(),
            date: "2024".into(),
            genre: genre.to_string(),
            duration_ms: 60_000,
            codec: "FLAC".into(),
            ..TrackInfo::default()
        }
    }

    /// The demo library (five albums with a genre, eleven without) plus a track
    /// with two genres, in a controller not yet showing the panel.
    fn controller(gfx: &Gfx) -> Controller {
        let mut m = Model::demo(PlayStatus::Stopped);
        m.store.upsert(track(
            "Crossings",
            "Halvard Trio",
            "Crossings",
            "Jazz; Electronic",
        ));
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(gfx, 1280, 769);
        c.take_effects();
        c
    }

    fn shown(gfx: &Gfx) -> Controller {
        let mut c = controller(gfx);
        c.apply_custom_layout(gfx, spec());
        c.take_effects();
        c
    }

    /// Centre of row `row` of list `list`, scrolled into view (by whole rows).
    fn at(c: &mut Controller, list: usize, row: usize) -> (i32, i32) {
        let r = c.filter_rects()[list];
        let rh = px(fw::ROW_H, c.u.scale);
        let top = row as i32 * rh;
        let l = &mut c.u.filter.lists[list];
        if top < l.scroll {
            l.scroll = top;
        } else if top + rh > l.scroll + r.rows.h {
            l.scroll = (top + rh - r.rows.h + rh - 1) / rh * rh;
        }
        let y = r.rows.y + top + rh / 2 - l.scroll;
        (r.rows.x + r.rows.w / 2, y)
    }

    /// [`at`] the value shown as `label`.
    fn at_label(c: &mut Controller, list: usize, label: &str) -> (i32, i32) {
        let row = row_of(c, list, label);
        at(c, list, row)
    }

    fn header(c: &Controller, list: usize) -> (i32, i32) {
        let r = c.filter_rects()[list].header;
        (r.x + 20, r.y + r.h / 2)
    }

    fn click(c: &mut Controller, gfx: &Gfx, (x, y): (i32, i32), mods: Mods) {
        c.mouse_move(gfx, x, y, mods);
        c.mouse_down(gfx, MouseButton::Left, x, y, mods, false);
        c.mouse_up(gfx, MouseButton::Left, x, y, mods);
    }

    fn right_click(c: &mut Controller, gfx: &Gfx, (x, y): (i32, i32)) {
        c.mouse_down(gfx, MouseButton::Right, x, y, Mods::NONE, false);
        c.mouse_up(gfx, MouseButton::Right, x, y, Mods::NONE);
    }

    fn labels(c: &Controller, list: usize) -> Vec<String> {
        let l = &c.u.filter.lists[list];
        (1..l.rows()).map(|r| l.label(r)).collect()
    }

    /// Row of the value shown as `label` in list `list`.
    fn row_of(c: &Controller, list: usize, label: &str) -> usize {
        let l = &c.u.filter.lists[list];
        (0..l.rows())
            .find(|&r| l.label(r) == label)
            .unwrap_or_else(|| panic!("{label} not in list {list}: {:?}", labels(c, list)))
    }

    fn selected(c: &Controller, list: usize) -> Vec<String> {
        let l = &c.u.filter.lists[list];
        (1..l.rows())
            .filter(|&r| l.is_selected(r))
            .map(|r| l.label(r))
            .collect()
    }

    /// The tracks of the active playlist when it is "Library Selection".
    fn library_selection(c: &Controller) -> Option<Vec<TrackInfo>> {
        let p = c.m.playlists.get(c.m.active)?;
        (p.name == library_selection_name()).then(|| {
            p.items
                .iter()
                .filter_map(|id| c.m.store.get(*id))
                .map(|t| (**t).clone())
                .collect()
        })
    }

    /// Library tracks for which `f` holds (brute force).
    fn having(c: &Controller, f: fn(&TrackInfo) -> bool) -> usize {
        c.m.store
            .iter()
            .filter(|t| !t.is_stream())
            .filter(|t| f(t))
            .count()
    }

    fn genres(t: &TrackInfo) -> Vec<&str> {
        crate::library::db::split_values(&t.genre)
    }

    fn jazz(t: &TrackInfo) -> bool {
        genres(t).contains(&"Jazz")
    }

    /// (label without access key, enabled, checked) of the open menu's items.
    fn menu_items(c: &Controller) -> Vec<(String, bool, bool)> {
        let om = c.menu.as_ref().expect("a menu is open");
        om.stack.levels[0]
            .menu
            .items
            .iter()
            .map(|it| match &it.action {
                Action::Separator => ("-".to_string(), false, false),
                _ => (
                    crate::app::menus::plain_label(&it.label),
                    it.enabled,
                    it.check == Check::Checked,
                ),
            })
            .collect()
    }

    fn menu_source(c: &Controller) -> Option<MenuSource> {
        c.menu.as_ref().map(|m| m.source)
    }

    /// The lists load once the panel shows: values in the tree's order with
    /// their track counts (a track with two genres counts under both), the
    /// tracks without a genre last as "(no genre)", All first.
    #[test]
    fn the_lists_load_when_the_panel_shows() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        assert!(c.u.filter.stale && !c.u.filter.loaded);
        c.filter_library_changed(&gfx);
        assert!(c.u.filter.stale, "hidden: asked for once shown");
        c.apply_custom_layout(&gfx, spec());
        let p = &c.u.filter;
        assert!(p.loaded && !p.stale);
        let fields: Vec<Field> = p.lists.iter().map(|l| l.field).collect();
        assert_eq!(fields, Field::DEFAULT);
        assert_eq!(
            labels(&c, 0),
            [
                "Dream Pop",
                "Electronic",
                "Indie Rock",
                "Jazz",
                "Post-Rock",
                "(no genre)"
            ]
        );
        let total = having(&c, |_| true);
        assert_eq!(p.total as usize, total);
        let g = &p.lists[0];
        assert_eq!(g.label(0), "All (6 values)");
        assert_eq!(g.tracks as usize, total);
        let count = |label: &str| g.values[row_of(&c, 0, label) - 1].count as usize;
        assert_eq!(count("Jazz"), having(&c, jazz));
        assert_eq!(
            count("Electronic"),
            having(&c, |t| genres(t).contains(&"Electronic"))
        );
        assert_eq!(count("(no genre)"), having(&c, |t| t.genre.is_empty()));
        // Nothing selected: All, and no playlist was filled.
        assert!(g.is_selected(0));
        assert!(library_selection(&c).is_none());
        assert!(labels(&c, 1).contains(&"Halvard Trio".to_string()));
    }

    /// Clicks narrow the lists below and fill "Library Selection" without
    /// playing; lower selections stay where their value still shows.
    #[test]
    fn clicks_cascade_and_fill_library_selection() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        let p = at_label(&mut c, 0, "Jazz");
        click(&mut c, &gfx, p, Mods::NONE);
        assert_eq!(c.u.pane, Pane::Filter);
        assert_eq!(selected(&c, 0), ["Jazz"]);
        assert_eq!(labels(&c, 1), ["Halvard Trio"]);
        assert_eq!(labels(&c, 2), ["Crossings", "Winter Sessions"]);
        let sel = library_selection(&c).expect("Library Selection is shown");
        assert_eq!(sel.len(), having(&c, jazz));
        assert!(sel.iter().all(jazz));
        assert_eq!(c.m.status, PlayStatus::Stopped, "shown, not played");
        // The library's order: album artist, album, disc, track.
        assert_eq!(sel[0].album, "Crossings");
        assert_eq!(sel[1].album, "Winter Sessions");
        // Ctrl adds a value.
        let p = at_label(&mut c, 0, "Electronic");
        click(&mut c, &gfx, p, CTRL);
        assert_eq!(selected(&c, 0), ["Electronic", "Jazz"]);
        assert_eq!(fw::selection_summary(&c.u.filter.lists[0]), "2 selected");
        assert_eq!(labels(&c, 1), ["Halvard Trio", "Ilse Corva"]);
        // A lower selection...
        let p = at_label(&mut c, 1, "Halvard Trio");
        click(&mut c, &gfx, p, Mods::NONE);
        assert_eq!(labels(&c, 2), ["Crossings", "Winter Sessions"]);
        // ... stays while its value shows ...
        let p = at_label(&mut c, 0, "Electronic");
        click(&mut c, &gfx, p, Mods::NONE);
        assert_eq!(selected(&c, 1), ["Halvard Trio"]);
        assert_eq!(labels(&c, 2), ["Crossings"]);
        let sel = library_selection(&c).expect("filled");
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].title, "Crossings");
        // ... and goes with it.
        let p = at_label(&mut c, 0, "Indie Rock");
        click(&mut c, &gfx, p, Mods::NONE);
        assert!(selected(&c, 1).is_empty());
        assert_eq!(labels(&c, 2), ["Low Tide Radio"]);
        // Shift extends from the anchor; All clears.
        let p = at_label(&mut c, 0, "Jazz");
        click(&mut c, &gfx, p, SHIFT);
        assert_eq!(selected(&c, 0), ["Indie Rock", "Jazz"]);
        let p = at(&mut c, 0, 0);
        click(&mut c, &gfx, p, Mods::NONE);
        assert!(selected(&c, 0).is_empty());
        assert_eq!(
            library_selection(&c).expect("filled").len(),
            having(&c, |_| true)
        );
        // One playlist of that name, reused.
        let n =
            c.m.playlists
                .iter()
                .filter(|p| p.name == library_selection_name())
                .count();
        assert_eq!(n, 1);
        // A double click plays.
        let (x, y) = at_label(&mut c, 0, "Dream Pop");
        c.mouse_down(&gfx, MouseButton::Left, x, y, Mods::NONE, true);
        c.mouse_up(&gfx, MouseButton::Left, x, y, Mods::NONE);
        assert_eq!(c.m.status, PlayStatus::Playing);
        let sel = library_selection(&c).expect("filled");
        assert!(sel.iter().all(|t| t.genre == "Dream Pop"));
    }

    /// The library changes: the lists follow, selections kept by value.
    #[test]
    fn a_library_change_refreshes_the_lists() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        let p = at_label(&mut c, 0, "Jazz");
        click(&mut c, &gfx, p, Mods::NONE);
        c.m.store
            .upsert(track("Drift", "Nadia Sol", "Drift", "Ambient"));
        c.filter_library_changed(&gfx);
        assert!(labels(&c, 0).contains(&"Ambient".to_string()));
        assert_eq!(selected(&c, 0), ["Jazz"]);
        assert_eq!(labels(&c, 1), ["Halvard Trio"]);
        // Hidden: asked for again once shown.
        c.apply_custom_layout(&gfx, Spec::advanced());
        c.m.store
            .upsert(track("Rain", "Nadia Sol", "Rain", "Ambient"));
        c.filter_library_changed(&gfx);
        assert!(c.u.filter.stale);
        c.apply_custom_layout(&gfx, spec());
        assert!(!c.u.filter.stale);
        let ambient = row_of(&c, 0, "Ambient") - 1;
        assert_eq!(c.u.filter.lists[0].values[ambient].count, 2);
    }

    /// Keys: Up/Down/Home/End/PageDown move the selection; the lists follow at
    /// once, "Library Selection" once the keys rest; Ctrl+A, Tab between lists,
    /// type-to-find and Enter (plays).
    #[test]
    fn keys_move_the_selection_and_fill_when_they_rest() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        let p = header(&c, 0);
        click(&mut c, &gfx, p, Mods::NONE);
        assert_eq!((c.u.pane, c.u.filter.focus), (Pane::Filter, 0));
        c.take_effects();
        c.key_down(&gfx, VK_DOWN, Mods::NONE, false);
        assert_eq!(selected(&c, 0), ["Dream Pop"]);
        assert_eq!(labels(&c, 1), ["Mara Velden"]);
        assert!(library_selection(&c).is_none(), "not while the keys move");
        let fx = c.take_effects();
        assert!(fx.timers.contains(&(TIMER_FILTER, Some(FILTER_FILL_MS))));
        c.key_down(&gfx, VK_DOWN, Mods::NONE, false);
        assert_eq!(selected(&c, 0), ["Electronic"]);
        c.timer(&gfx, TIMER_FILTER);
        let sel = library_selection(&c).expect("filled once the keys rest");
        assert!(sel.iter().all(|t| genres(t).contains(&"Electronic")));
        assert_eq!(c.m.status, PlayStatus::Stopped);
        c.key_down(&gfx, VK_END, Mods::NONE, false);
        assert_eq!(selected(&c, 0), ["(no genre)"]);
        c.key_down(&gfx, VK_HOME, Mods::NONE, false);
        assert!(selected(&c, 0).is_empty());
        assert_eq!(c.u.filter.lists[0].cursor, 0);
        c.key_down(&gfx, VK_DOWN, SHIFT, false);
        c.key_down(&gfx, VK_DOWN, SHIFT, false);
        assert_eq!(selected(&c, 0), ["Dream Pop", "Electronic"]);
        c.key_down(&gfx, VK_NEXT, Mods::NONE, false);
        let page = fw::page_rows(&c.filter_rects()[0], c.u.scale);
        assert_eq!(c.u.filter.lists[0].cursor, (2 + page).min(6));
        // Ctrl+A: every value.
        c.key_down(&gfx, VK_A, CTRL, false);
        assert_eq!(selected(&c, 0).len(), 6);
        // Tab: the next list, Shift+Tab back; past the last, out of the panel.
        c.key_down(&gfx, VK_TAB, Mods::NONE, false);
        assert_eq!((c.u.pane, c.u.filter.focus), (Pane::Filter, 1));
        c.key_down(&gfx, VK_TAB, SHIFT, false);
        assert_eq!(c.u.filter.focus, 0);
        c.key_down(&gfx, VK_HOME, Mods::NONE, false);
        for _ in 0..2 {
            c.key_down(&gfx, VK_TAB, Mods::NONE, false);
        }
        assert_eq!(c.u.filter.focus, 2);
        c.key_down(&gfx, VK_TAB, Mods::NONE, false);
        assert_ne!(c.u.pane, Pane::Filter);
        // Tabbing round comes back in at the search box, then the first list.
        let mut n = 0;
        while c.u.pane != Pane::Filter && n < 20 {
            c.key_down(&gfx, VK_TAB, Mods::NONE, false);
            n += 1;
        }
        assert_eq!(c.u.pane, Pane::Filter);
        assert!(c.u.filter.search_focused);
        assert_eq!(c.take_effects().filter_search_focus, Some(true));
        c.key_down(&gfx, VK_TAB, Mods::NONE, false);
        assert!(!c.u.filter.search_focused);
        assert_eq!((c.u.pane, c.u.filter.focus), (Pane::Filter, 0));
        assert_eq!(c.take_effects().filter_search_focus, Some(false));
        // Shift+Tab from the first list goes back to the search box.
        c.key_down(&gfx, VK_TAB, SHIFT, false);
        assert!(c.u.filter.search_focused);
        c.key_down(&gfx, VK_TAB, Mods::NONE, false);
        assert_eq!((c.u.filter.search_focused, c.u.filter.focus), (false, 0));
        // Type-to-find.
        c.char(&gfx, 'j');
        assert_eq!(selected(&c, 0), ["Jazz"]);
        c.find.clear();
        c.char(&gfx, 'P');
        c.char(&gfx, 'o');
        assert_eq!(selected(&c, 0), ["Post-Rock"]);
        // Enter plays the selection.
        c.key_down(&gfx, VK_RETURN, Mods::NONE, false);
        assert_eq!(c.m.status, PlayStatus::Playing);
        let sel = library_selection(&c).expect("filled");
        assert!(sel.iter().all(|t| t.genre == "Post-Rock"));
    }

    /// The row menu (Play, Send / Add to the current playlist, Send to a new
    /// one) and the header menu (fields, Add list, Remove list).
    #[test]
    fn menus_of_rows_and_headers() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        let p = at_label(&mut c, 0, "Jazz");
        click(&mut c, &gfx, p, Mods::NONE);
        let playlists = c.m.playlists.len();
        let p = at(&mut c, 1, 0);
        right_click(&mut c, &gfx, p);
        assert_eq!(menu_source(&c), Some(MenuSource::Filter));
        let items: Vec<String> = menu_items(&c).into_iter().map(|i| i.0).collect();
        assert_eq!(
            items,
            [
                "Play",
                "-",
                "Send to current playlist",
                "Add to current playlist",
                "Send to new playlist"
            ]
        );
        c.close_menu();
        // A right click on an unselected row selects it (nothing is filled).
        let selection = library_selection(&c).map(|t| t.len());
        let p = at_label(&mut c, 1, "Halvard Trio");
        right_click(&mut c, &gfx, p);
        assert_eq!(selected(&c, 1), ["Halvard Trio"]);
        assert_eq!(library_selection(&c).map(|t| t.len()), selection);
        c.close_menu();
        c.exec_from(&gfx, MenuSource::Filter, Cmd::FilterSendNew);
        assert_eq!(c.m.playlists.len(), playlists + 1);
        let p = &c.m.playlists[c.m.active];
        assert_eq!(p.name, "Halvard Trio");
        assert_eq!(p.items.len(), having(&c, jazz));
        c.exec_from(&gfx, MenuSource::Filter, Cmd::FilterAddCurrent);
        let p = &c.m.playlists[c.m.active];
        assert_eq!(p.items.len(), 2 * having(&c, jazz));
        c.exec_from(&gfx, MenuSource::Filter, Cmd::FilterSendCurrent);
        let p = &c.m.playlists[c.m.active];
        assert_eq!(p.items.len(), having(&c, jazz));
        c.exec_from(&gfx, MenuSource::Filter, Cmd::FilterPlay);
        assert_eq!(c.m.status, PlayStatus::Playing);
        assert!(library_selection(&c).is_some());
        // Header menu of the middle list.
        let p = header(&c, 1);
        right_click(&mut c, &gfx, p);
        assert_eq!(menu_source(&c), Some(MenuSource::FilterHeader(1)));
        let items = menu_items(&c);
        let entry = |l: &str| items.iter().find(|i| i.0 == l).cloned().expect(l);
        assert_eq!(items.len(), Field::ALL.len() + 3);
        assert_eq!(entry("Album artist"), ("Album artist".into(), true, true));
        assert_eq!(entry("Genre"), ("Genre".into(), false, false));
        assert_eq!(entry("Artist"), ("Artist".into(), true, false));
        assert_eq!(entry("Composer"), ("Composer".into(), true, false));
        assert!(entry("Add list").1 && entry("Remove list").1);
        c.close_menu();
        // Another field: its selection goes.
        let artist = Field::ALL
            .iter()
            .position(|f| *f == Field::Artist)
            .expect("artist");
        c.exec_from(
            &gfx,
            MenuSource::FilterHeader(1),
            Cmd::FilterField(artist as u8),
        );
        assert_eq!(c.u.filter.lists[1].field, Field::Artist);
        assert!(selected(&c, 1).is_empty());
        assert!(c.take_effects().save_state);
        // A field another list shows is not taken.
        c.exec_from(&gfx, MenuSource::FilterHeader(1), Cmd::FilterField(0));
        assert_eq!(c.u.filter.lists[1].field, Field::Artist);
        // Add list: below the list, up to four.
        c.exec_from(&gfx, MenuSource::FilterHeader(0), Cmd::FilterAddList);
        let fields: Vec<Field> = c.u.filter.lists.iter().map(|l| l.field).collect();
        assert_eq!(
            fields,
            [
                Field::Genre,
                Field::AlbumArtist,
                Field::Artist,
                Field::Album
            ]
        );
        assert_eq!(labels(&c, 1), ["Halvard Trio"], "under Jazz");
        c.exec_from(&gfx, MenuSource::FilterHeader(0), Cmd::FilterAddList);
        assert_eq!(c.u.filter.lists.len(), MAX_LISTS);
        let p = header(&c, 3);
        right_click(&mut c, &gfx, p);
        assert!(!menu_items(&c).iter().any(|i| i.0 == "Add list" && i.1));
        c.close_menu();
        // Remove list: down to one.
        for _ in 0..5 {
            c.exec_from(&gfx, MenuSource::FilterHeader(0), Cmd::FilterRemoveList);
        }
        assert_eq!(c.u.filter.lists.len(), 1);
        assert_eq!(c.u.filter.lists[0].field, Field::Album);
        let p = header(&c, 0);
        right_click(&mut c, &gfx, p);
        assert!(!menu_items(&c).iter().any(|i| i.0 == "Remove list" && i.1));
        c.close_menu();
        // The menu key opens the row menu at the cursor.
        c.key_down(&gfx, VK_APPS, Mods::NONE, false);
        assert_eq!(menu_source(&c), Some(MenuSource::Filter));
    }

    /// `[filter_panel]` in state.toml: fields and selections (as shown) come
    /// back; the lists load with them and nothing is filled on the way.
    #[test]
    fn fields_and_selections_persist() {
        use crate::config::state::{FilterListState, FilterPanelState, State};
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        let p = at_label(&mut c, 0, "Jazz");
        click(&mut c, &gfx, p, Mods::NONE);
        let p = at_label(&mut c, 1, "Halvard Trio");
        click(&mut c, &gfx, p, Mods::NONE);
        let p = at_label(&mut c, 2, "Crossings");
        click(&mut c, &gfx, p, Mods::NONE);
        let st = c.filter_state();
        let got: Vec<(&str, Vec<&str>)> = st
            .lists
            .iter()
            .map(|l| {
                (
                    l.field.as_str(),
                    l.selected.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("genre", vec!["Jazz"]),
                ("album_artist", vec!["Halvard Trio"]),
                ("album", vec!["Crossings"])
            ]
        );
        // Through state.toml.
        let state = State {
            filter_panel: st.clone(),
            ..State::default()
        };
        let text = toml::to_string(&state).expect("toml");
        assert!(text.contains("[[filter_panel.lists]]"), "{text}");
        let back: State = toml::from_str(&text).expect("parse");
        assert_eq!(back.filter_panel, st);
        let mut d = controller(&gfx);
        d.apply_filter_state(&back.filter_panel);
        let before = d.m.playlists.len();
        d.apply_custom_layout(&gfx, spec());
        assert_eq!(selected(&d, 0), ["Jazz"]);
        assert_eq!(selected(&d, 1), ["Halvard Trio"]);
        assert_eq!(selected(&d, 2), ["Crossings"]);
        assert_eq!(d.m.playlists.len(), before, "nothing filled");
        // The none value; unknown fields are skipped.
        let st = FilterPanelState {
            search: String::new(),
            lists: vec![
                FilterListState {
                    field: "mood".into(),
                    selected: vec!["Calm".into()],
                },
                FilterListState {
                    field: "Genre".into(),
                    selected: vec![String::new()],
                },
            ],
        };
        let mut d = controller(&gfx);
        d.apply_filter_state(&st);
        d.apply_custom_layout(&gfx, spec());
        assert_eq!(d.u.filter.lists.len(), 1);
        assert_eq!(selected(&d, 0), ["(no genre)"]);
        assert_eq!(d.filter_state().lists[0].selected, vec![String::new()]);
        // Nothing usable keeps the default lists.
        let mut d = controller(&gfx);
        d.apply_filter_state(&FilterPanelState::default());
        assert_eq!(d.u.filter.lists.len(), 3);
    }

    /// With the library: requests go to the reader thread, answers to older
    /// requests are dropped, the tracks fill "Library Selection".
    #[test]
    fn the_library_answers_requests() {
        use crate::library::facets::FacetValue;
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.library_backed = true;
        c.apply_custom_layout(&gfx, spec());
        let q = c.take_effects().filter_query.expect("lists asked for");
        assert_eq!(q.tracks, None);
        assert_eq!(q.levels.len(), 3);
        assert!(q.levels.iter().all(|l| l.selected.is_empty()));
        assert!(!c.u.filter.loaded);
        let value = |key: &str, label: &str, count: u32| FacetValue {
            key: key.into(),
            label: label.into(),
            count,
        };
        let answer = |genre: Vec<FacetValue>, sel: Vec<String>| {
            vec![
                ListResult {
                    field: Field::Genre,
                    values: genre,
                    selected: sel,
                    tracks: 3,
                },
                ListResult {
                    field: Field::AlbumArtist,
                    values: vec![value("x", "X", 3)],
                    selected: Vec::new(),
                    tracks: 3,
                },
                ListResult {
                    field: Field::Album,
                    values: vec![value("y", "Y", 3)],
                    selected: Vec::new(),
                    tracks: 3,
                },
            ]
        };
        c.filter_answer(
            q.seq,
            answer(vec![value("jazz", "Jazz", 2), value("", "", 1)], Vec::new()),
            3,
        );
        assert!(c.u.filter.loaded);
        assert_eq!(labels(&c, 0), ["Jazz", "(no genre)"]);
        let p = at(&mut c, 0, 1);
        click(&mut c, &gfx, p, Mods::NONE);
        let q2 = c.take_effects().filter_query.expect("asked again");
        assert_eq!(q2.levels[0].selected, ["jazz"]);
        let seq = q2.tracks.expect("with the tracks");
        assert_eq!(
            c.tree_pending.as_ref().map(|p| (p.seq, p.action)),
            Some((seq, TreeAction::Selection))
        );
        // A late answer to the first request changes nothing.
        c.filter_answer(q.seq, answer(vec![value("rock", "Rock", 3)], Vec::new()), 3);
        assert_eq!(labels(&c, 0), ["Jazz", "(no genre)"]);
        c.filter_answer(
            q2.seq,
            answer(
                vec![value("jazz", "Jazz", 2), value("", "", 1)],
                vec!["jazz".into()],
            ),
            3,
        );
        assert_eq!(selected(&c, 0), ["Jazz"]);
        let tracks = vec![track("a", "X", "Y", "Jazz"), track("b", "X", "Y", "Jazz")];
        c.tree_tracks_ready(&gfx, seq, tracks);
        assert_eq!(library_selection(&c).map(|t| t.len()), Some(2));
        // A library change asks for the lists again.
        c.filter_library_changed(&gfx);
        let q3 = c.take_effects().filter_query.expect("refresh");
        assert!(q3.seq > q2.seq && q3.tracks.is_none());
        // Keys ask for the lists at once, for the tracks once they rest.
        let p = header(&c, 0);
        click(&mut c, &gfx, p, Mods::NONE);
        c.take_effects();
        c.key_down(&gfx, VK_DOWN, Mods::NONE, false);
        let fx = c.take_effects();
        assert_eq!(fx.filter_query.map(|q| q.tracks), Some(None));
        c.timer(&gfx, TIMER_FILTER);
        let fx = c.take_effects();
        assert!(fx.filter_query.and_then(|q| q.tracks).is_some());
    }

    /// At the panel's smallest height (96 px, 144 px at 150 %) the focused list
    /// stays open; a click on a folded header opens that one.
    #[test]
    fn the_panel_works_at_its_smallest() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for scale in [1.0_f32, 1.5] {
            let mut c = controller(&gfx);
            c.u.set_scale(scale);
            c.u.c.left_top_h = 1;
            let (w, h) = (
                (800.0 * scale).round() as i32,
                (469.0 * scale).round() as i32,
            );
            c.apply_custom_layout(&gfx, spec());
            c.layout(&gfx, w, h);
            let area = c.f.filter().expect("shown");
            assert_eq!(area.h, px(crate::ui::layout_c::PANEL_MIN, scale));
            // The search box, then only the focused list: its header and two
            // whole rows (the others have no room left).
            let rh = px(fw::ROW_H, scale);
            let rects = c.filter_rects();
            assert!(rects.iter().all(|r| r.header.bottom() <= area.bottom()));
            assert!(rects[0].rows.h >= 2 * rh);
            assert!(rects[0].header.y >= fw::search_box(area, scale).frame.bottom());
            assert_eq!(rects[1].header.h + rects[2].header.h, 0);
            // Tab moves to the next lists, which then show.
            let p = header(&c, 0);
            click(&mut c, &gfx, p, Mods::NONE);
            c.key_down(&gfx, VK_TAB, Mods::NONE, false);
            c.key_down(&gfx, VK_TAB, Mods::NONE, false);
            assert_eq!(c.u.filter.focus, 2);
            let rects = c.filter_rects();
            assert_eq!(rects[0].header.h + rects[0].rows.h, 0);
            assert!(rects[2].rows.h >= 2 * rh);
            let p = at(&mut c, 2, 1);
            click(&mut c, &gfx, p, Mods::NONE);
            assert_eq!(selected(&c, 2).len(), 1);
            // The wheel scrolls the open list by whole rows: no row is cut at
            // the top.
            let (x, y) = at(&mut c, 2, 1);
            c.wheel(&gfx, -120, x, y, Mods::NONE);
            let scroll = c.u.filter.lists[2].scroll;
            assert!(scroll > 0 && scroll % rh == 0, "{scroll}");
            // Keys too: the cursor row shows in full at the bottom.
            c.key_down(&gfx, VK_END, Mods::NONE, false);
            let l = &c.u.filter.lists[2];
            let r = c.filter_rects()[2];
            assert_eq!(l.scroll % rh, 0);
            let bottom = r.rows.y + (l.cursor as i32 + 1) * rh - l.scroll;
            assert!(bottom <= r.rows.bottom(), "{bottom} > {}", r.rows.bottom());
            // A fine wheel's small steps add up to whole rows.
            let before = c.u.filter.lists[2].scroll;
            c.wheel(&gfx, 30, x, y, Mods::NONE);
            assert_eq!(c.u.filter.lists[2].scroll, before);
            for _ in 0..3 {
                c.wheel(&gfx, 30, x, y, Mods::NONE);
            }
            let after = c.u.filter.lists[2].scroll;
            assert!(after < before && after % rh == 0, "{before} -> {after}");
        }
    }

    /// The panel's texts in English and Turkish.
    #[test]
    fn texts_in_both_languages() {
        use crate::app::menus::{filter_context, filter_header_context, in_lang, plain_label};
        let en = |k| crate::i18n::text_in(Lang::En, k);
        let tr = |k| crate::i18n::text_in(Lang::Tr, k);
        for k in [
            "filter.field.genre",
            "filter.field.album_artist",
            "filter.field.artist",
            "filter.field.composer",
            "filter.field.album",
            "filter.field.year",
            "filter.field.codec",
            "filter.search_cue",
            "filter.none.genre",
            "filter.none.album_artist",
            "filter.none.artist",
            "filter.none.composer",
            "filter.none.album",
            "filter.none.year",
            "filter.none.codec",
            "filter.all.one",
            "filter.all.other",
            "filter.selected.one",
            "filter.selected.other",
            "filter.add_list",
            "filter.remove_list",
            "filter.empty",
            "dialog.layout.filter",
        ] {
            assert!(!en(k).is_empty() && en(k) != k, "{k}");
            assert!(!tr(k).is_empty() && tr(k) != k, "{k}");
        }
        assert_eq!(tr("filter.field.genre"), "Tür");
        assert_eq!(tr("filter.none.genre"), "(tür yok)");
        assert_eq!(en("filter.none.genre"), "(no genre)");
        let header = in_lang(Lang::Tr, || {
            filter_header_context(Field::Genre, &[Field::Album], 2)
        });
        let names: Vec<String> = header.items.iter().map(|i| plain_label(&i.label)).collect();
        assert_eq!(&names[..2], ["Tür", "Albüm sanatçısı"]);
        assert!(names.contains(&"Besteci".to_string()));
        assert!(names.contains(&"Liste ekle".to_string()));
        assert!(names.contains(&"Listeyi kaldır".to_string()));
        let rows = in_lang(Lang::Tr, || filter_context(true));
        assert_eq!(plain_label(&rows.items[0].label), "Çal");
        let rows = in_lang(Lang::En, || filter_context(false));
        assert!(rows
            .items
            .iter()
            .all(|i| !i.enabled || matches!(i.action, Action::Separator)));
    }

    /// Whether the search box text `q` lets `t` through (brute force: the
    /// trimmed, folded text in the title or a single value of the main fields).
    fn found(t: &TrackInfo, q: &str) -> bool {
        let q = crate::library::query::fold(q.trim());
        let has = |s: &str| crate::library::query::fold(s).contains(&q);
        has(&t.title)
            || has(t.album.trim())
            || [&t.artist, &t.album_artist, &t.genre, &t.composer]
                .iter()
                .any(|f| crate::library::db::split_values(f).into_iter().any(has))
    }

    fn found_count(c: &Controller, q: &str) -> usize {
        c.m.store
            .iter()
            .filter(|t| !t.is_stream() && found(t, q))
            .count()
    }

    /// The search box (Faz 32c): a click on its frame focuses it; typing asks
    /// for the lists and fills "Library Selection" once it rests; list 0 starts
    /// from the tracks it lets through (brute force); Enter commits and gives the
    /// keyboard to the lists; Esc clears; the text is kept with the panel state.
    #[test]
    fn the_search_box_narrows_the_lists() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        let all = having(&c, |_| true);
        let area = c.f.filter().expect("shown");
        let b = fw::search_box(area, c.u.scale);
        click(&mut c, &gfx, (b.icon.x + 2, b.icon.y + 2), Mods::NONE);
        assert!(c.u.filter.search_focused);
        assert_eq!(c.u.pane, Pane::Filter);
        assert_eq!(c.take_effects().filter_search_focus, Some(true));
        // Typing: nothing is asked for until it rests.
        c.filter_search_changed("w");
        c.filter_search_changed("wi");
        c.filter_search_changed("window");
        let fx = c.take_effects();
        assert!(fx.timers.contains(&(TIMER_FILTER, Some(FILTER_SEARCH_MS))));
        assert!(fx.save_state);
        assert_eq!(c.u.filter.lists[0].tracks as usize, all);
        assert!(library_selection(&c).is_none());
        // Keys that reach the window meanwhile leave the lists alone.
        c.char(&gfx, 'j');
        c.key_down(&gfx, VK_DOWN, Mods::NONE, false);
        assert!(selected(&c, 0).is_empty());
        c.timer(&gfx, TIMER_FILTER);
        let n = found_count(&c, "window");
        assert_eq!(n, 2, "Launch Window, Kitchen Window");
        assert_eq!(c.u.filter.lists[0].tracks as usize, n);
        assert_eq!(labels(&c, 0), ["Electronic", "Jazz"]);
        assert_eq!(labels(&c, 1), ["Halvard Trio", "Ilse Corva"]);
        let sel = library_selection(&c).expect("filled once the typing rests");
        assert_eq!(sel.len(), n);
        assert!(sel.iter().all(|t| found(t, "window")));
        assert_eq!(c.m.status, PlayStatus::Stopped);
        // Folded and trimmed; artists and albums match too; spaces around the
        // text change nothing.
        for q in ["  QUIET ", "halvard", "ıce", "orchard", "post-rock"] {
            c.filter_search_changed(q);
            c.timer(&gfx, TIMER_FILTER);
            let n = found_count(&c, q);
            assert!(n > 0, "{q}");
            assert_eq!(c.u.filter.lists[0].tracks as usize, n, "{q}");
            let sel = library_selection(&c).expect("filled");
            assert_eq!(sel.len(), n, "{q}");
            assert!(sel.iter().all(|t| found(t, q)), "{q}");
        }
        c.take_effects();
        c.filter_search_changed("post-rock  ");
        assert!(!c
            .take_effects()
            .timers
            .contains(&(TIMER_FILTER, Some(FILTER_SEARCH_MS))));
        // A selection under a search: both narrow.
        c.filter_search_changed("window");
        c.timer(&gfx, TIMER_FILTER);
        let p = at_label(&mut c, 0, "Jazz");
        click(&mut c, &gfx, p, Mods::NONE);
        assert!(!c.u.filter.search_focused, "the lists took the keyboard");
        let sel = library_selection(&c).expect("filled");
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].title, "Kitchen Window");
        // Enter: what the typing asked for happens now, the list takes the keys.
        c.focus_filter_search();
        c.filter_search_changed("launch");
        c.take_effects();
        c.filter_search_commit(&gfx);
        assert!(!c.u.filter.search_focused);
        assert_eq!((c.u.pane, c.u.filter.focus), (Pane::Filter, 0));
        let fx = c.take_effects();
        assert_eq!(fx.filter_search_focus, Some(false));
        assert!(fx.timers.contains(&(TIMER_FILTER, None)));
        // The Jazz selection went with its value: Launch Window is Electronic.
        assert!(selected(&c, 0).is_empty());
        let sel = library_selection(&c).expect("filled");
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].title, "Launch Window");
        // No match: empty lists, a note, and "Library Selection" keeps its tracks.
        c.filter_search_changed("no such words");
        c.timer(&gfx, TIMER_FILTER);
        assert_eq!(c.u.filter.lists[0].tracks, 0);
        assert!(c.u.filter.lists.iter().all(|l| l.values.is_empty()));
        assert_eq!(library_selection(&c).map(|s| s.len()), Some(1));
        // Kept with the panel state, as typed.
        assert_eq!(c.filter_state().search, "no such words");
        let mut d = shown(&gfx);
        d.apply_filter_state(&c.filter_state());
        assert_eq!(d.u.filter.search, "no such words");
        // Esc clears at once (the lists and "Library Selection" follow); Esc
        // in an empty box gives the keyboard to the lists.
        c.focus_filter_search();
        assert!(c.filter_search_clear(&gfx));
        assert!(c.u.filter.search.is_empty());
        assert_eq!(c.u.filter.lists[0].tracks as usize, all);
        assert_eq!(library_selection(&c).map(|s| s.len()), Some(all));
        assert!(c.u.filter.search_focused);
        assert!(!c.filter_search_clear(&gfx));
        assert!(!c.u.filter.search_focused);
        assert_eq!(c.u.pane, Pane::Filter);
        // The library answers with the search too.
        c.library_backed = true;
        c.filter_search_changed("blue");
        c.timer(&gfx, TIMER_FILTER);
        let q = c.take_effects().filter_query.expect("asked");
        assert_eq!(q.search, "blue");
        assert!(q.tracks.is_some());
    }

    /// Hiding the panel takes the keyboard from its search box; a layout
    /// without the panel keeps the text for later.
    #[test]
    fn the_search_box_follows_the_panel() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = shown(&gfx);
        c.focus_filter_search();
        c.filter_search_changed("jazz");
        c.take_effects();
        c.apply_custom_layout(&gfx, Spec::advanced());
        assert!(!c.u.filter.search_focused);
        assert_eq!(c.take_effects().filter_search_focus, Some(false));
        assert!(c.f.filter().is_none());
        // Typing cannot happen while hidden, but a text set meanwhile waits.
        c.filter_search_changed("blue");
        assert!(c.u.filter.stale);
        c.apply_custom_layout(&gfx, spec());
        assert_eq!(c.u.filter.search, "blue");
        assert_eq!(c.u.filter.lists[0].tracks as usize, found_count(&c, "blue"));
    }

    /// Composer (Faz 32c) is a field of the header menu, multi-value.
    #[test]
    fn composer_lists_each_composer() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        let mut a = track("Canon", "Ensemble", "Baroque", "Classical");
        a.composer = "Pachelbel".into();
        let mut b = track("Duet", "Ensemble", "Baroque", "Classical");
        b.composer = "Bach; Händel".into();
        let mut d = track("Air", "Ensemble", "Baroque", "Classical");
        d.composer = "bach".into();
        for t in [a, b, d] {
            c.m.store.upsert(t);
        }
        c.apply_custom_layout(&gfx, spec());
        let p = header(&c, 2);
        right_click(&mut c, &gfx, p);
        let items = menu_items(&c);
        assert!(items.iter().any(|i| i.0 == "Composer" && i.1 && !i.2));
        c.close_menu();
        let composer = Field::ALL
            .iter()
            .position(|f| *f == Field::Composer)
            .expect("composer");
        c.exec_from(
            &gfx,
            MenuSource::FilterHeader(2),
            Cmd::FilterField(composer as u8),
        );
        assert_eq!(c.u.filter.lists[2].field, Field::Composer);
        assert_eq!(c.filter_state().lists[2].field, "composer");
        let mut want = vec!["Bach", "Händel", "Pachelbel", "(no composer)"];
        assert_eq!(labels(&c, 2), want);
        let p = at_label(&mut c, 2, "Bach");
        click(&mut c, &gfx, p, Mods::NONE);
        let sel = library_selection(&c).expect("filled");
        let mut titles: Vec<&str> = sel.iter().map(|t| t.title.as_str()).collect();
        titles.sort_unstable();
        assert_eq!(titles, ["Air", "Duet"]);
        // The search looks in composers too.
        c.filter_search_changed("händ");
        c.timer(&gfx, TIMER_FILTER);
        want.retain(|l| *l != "Pachelbel" && *l != "(no composer)");
        assert_eq!(labels(&c, 2), want);
    }
}
