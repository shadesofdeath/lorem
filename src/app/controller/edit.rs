//! Playlist editing (§15): tabs (rename, close, reorder, duplicate), moving rows
//! by drag and drop, column header interactions and the item edits behind the
//! Edit menu. Every item edit goes through [`Controller::reorder`],
//! [`Controller::remove_items`] or [`Controller::insert_items`] so the playing item,
//! the queue and the engine's follow-up keep pointing at the same tracks.

use super::*;
use crate::playlist::columns::{ColumnAlign, CustomColumnDef};
use crate::playlist::model::Playlist;
use crate::playlist::ops::{self, SortPreset, SortValue};
use crate::playlist::remap;
use crate::playlist::undo::{Edit, History};
use crate::ui::widgets::listview::{Col, ColumnSpec};

/// Pixels (96 DPI) the mouse travels before a press becomes a drag.
pub(super) const DRAG_START: i32 = 4;
/// Narrowest column (§15 "min 24").
pub const MIN_COL_W: i32 = 24;

/// Narrowest width of a column: 24 px, or less for columns that start narrower
/// (the mark column).
pub fn min_col_width(c: Col) -> i32 {
    MIN_COL_W.min(c.default_width())
}
/// Auto-scroll interval while dragging rows past the list edge.
const DRAG_SCROLL_MS: u32 = 50;

/// Now in Unix seconds: a new playlist's creation time (Faz 40).
pub(super) fn now_secs() -> u64 {
    crate::sys::time::unix_now().max(0) as u64
}

/// Moves the element at `from` to `to` in a vector.
fn move_elem<T>(v: &mut Vec<T>, from: usize, to: usize) {
    if from < v.len() && to < v.len() && from != to {
        let x = v.remove(from);
        v.insert(to, x);
    }
}

impl Controller {
    // ----- shared edit plumbing -------------------------------------------

    /// The active playlist accepts item edits (not an autoplaylist).
    pub(super) fn can_edit(&self, pl: usize) -> bool {
        self.m.playlists.get(pl).is_some_and(|p| !p.is_read_only())
    }

    /// The undo history of playlist `pl`.
    fn history(&mut self, pl: usize) -> Option<&mut History> {
        let id = self.m.playlists.get(pl)?.file_id;
        Some(self.histories.entry(id).or_default())
    }

    /// (can undo, can redo) in the active playlist.
    pub(super) fn undo_state(&self) -> (bool, bool) {
        let h = self
            .m
            .active_playlist()
            .filter(|p| !p.is_read_only())
            .and_then(|p| self.histories.get(&p.file_id));
        h.map(|h| (h.can_undo(), h.can_redo()))
            .unwrap_or((false, false))
    }

    /// Bookkeeping after the items of playlist `pl` changed.
    fn items_changed(&mut self, pl: usize) {
        if let Some(p) = self.m.playlists.get_mut(pl) {
            p.dirty = true;
        }
        self.schedule_save();
        self.player.refresh_next(&self.m, &mut self.rng);
        self.u.prepare(&self.m);
        self.clamp_scroll();
        self.redraw_all();
        self.fx.title = true;
    }

    /// Reorders playlist `pl` by `perm` (`perm[new] = old`): selection and focus
    /// follow their items.
    pub(super) fn reorder(&mut self, pl: usize, perm: &[usize]) -> bool {
        let Some(p) = self.m.playlists.get_mut(pl) else {
            return false;
        };
        if perm.len() != p.len() || perm.iter().enumerate().all(|(n, &o)| n == o) {
            return false;
        }
        let flags = p.selection_flags().to_vec();
        let focus = p.focus;
        let map = remap::permutation(perm);
        let items = remap::apply(&p.items, perm);
        let before = std::mem::take(&mut p.items);
        let after = items.clone();
        // A manual order is no longer sorted (sorts set the indicator afterwards).
        p.sort = None;
        p.set_items(items);
        p.set_selection_flags(remap::apply(&flags, perm));
        p.focus = focus.and_then(|f| map.get(f).copied().flatten());
        p.anchor = p.focus;
        if let Some(h) = self.history(pl) {
            h.record(Edit::Replace { before, after });
        }
        self.m.remap_items(pl, &map);
        self.player.remap_items(pl, &map);
        self.items_changed(pl);
        true
    }

    /// Reorders playlist `pl` to `new_items` (a permutation of its items).
    pub(super) fn apply_order(&mut self, pl: usize, new_items: &[u32]) -> bool {
        let Some(p) = self.m.playlists.get(pl) else {
            return false;
        };
        if new_items.len() != p.len() {
            return false;
        }
        let map = remap::by_ids(&p.items, new_items);
        let mut perm = vec![usize::MAX; new_items.len()];
        for (old, m) in map.iter().enumerate() {
            if let Some(slot) = m.and_then(|n| perm.get_mut(n)) {
                *slot = old;
            }
        }
        if perm.contains(&usize::MAX) {
            return false;
        }
        self.reorder(pl, &perm)
    }

    /// Removes the items at `idx` (any order) from playlist `pl`.
    pub(super) fn remove_items(&mut self, pl: usize, idx: &[usize]) -> bool {
        let Some(p) = self.m.playlists.get_mut(pl) else {
            return false;
        };
        let len = p.len();
        let mut idx: Vec<usize> = idx.iter().copied().filter(|&i| i < len).collect();
        idx.sort_unstable();
        idx.dedup();
        if idx.is_empty() {
            return false;
        }
        let map = remap::removal(len, &idx);
        let edit = Edit::remove(&p.items, &idx);
        p.remove_indices(&idx);
        // Keep deleting with the keyboard: the focused row becomes the selection.
        if let Some(f) = p.focus {
            if p.selected_count() == 0 {
                p.set_selected(f, true);
            }
        }
        if let Some(h) = self.history(pl) {
            h.record(edit);
        }
        self.m.remap_items(pl, &map);
        self.player.remap_items(pl, &map);
        self.items_changed(pl);
        true
    }

    /// Replaces the contents of playlist `pl` with `ids` as one undo step
    /// (Library search › Send to playlist).
    pub(super) fn replace_items(&mut self, pl: usize, ids: &[u32]) -> bool {
        let Some(p) = self.m.playlists.get_mut(pl) else {
            return false;
        };
        if p.items == ids {
            return false;
        }
        let before = p.items.clone();
        let map = remap::by_ids(&before, ids);
        p.set_items(ids.to_vec());
        p.sort = None;
        if !ids.is_empty() {
            p.focus = Some(0);
            p.anchor = Some(0);
        }
        if let Some(h) = self.history(pl) {
            h.record(Edit::Replace {
                before,
                after: ids.to_vec(),
            });
        }
        self.m.remap_items(pl, &map);
        self.player.remap_items(pl, &map);
        self.items_changed(pl);
        true
    }

    /// Inserts `ids` into playlist `pl` at `at` (clamped); they become the selection.
    pub(super) fn insert_items(&mut self, pl: usize, at: usize, ids: &[u32]) -> Option<usize> {
        if ids.is_empty() {
            return None;
        }
        let p = self.m.playlists.get_mut(pl)?;
        let len = p.len();
        let at = at.min(len);
        let map = remap::insertion(len, at, ids.len());
        let at = p.insert(at, ids);
        p.focus = Some(at);
        p.anchor = Some(at);
        p.sort = None;
        if let Some(h) = self.history(pl) {
            h.record(Edit::Insert {
                at,
                ids: ids.to_vec(),
            });
        }
        self.m.remap_items(pl, &map);
        self.player.remap_items(pl, &map);
        self.items_changed(pl);
        Some(at)
    }

    // ----- playlists (tabs) -----------------------------------------------

    /// Gives every playlist a unique id (`file_id`, also its file name).
    pub(super) fn ensure_playlist_ids(&mut self) {
        let mut used: Vec<u32> = Vec::new();
        for i in 0..self.m.playlists.len() {
            let id = self.m.playlists[i].file_id;
            if id == 0 || used.contains(&id) {
                let fresh = crate::playlist::persist::next_file_id(&used);
                self.m.playlists[i].file_id = fresh;
                used.push(fresh);
            } else {
                used.push(id);
            }
        }
    }

    pub(super) fn new_playlist_id(&self) -> u32 {
        let used: Vec<u32> = self.m.playlists.iter().map(|p| p.file_id).collect();
        crate::playlist::persist::next_file_id(&used)
    }

    /// Index of the playlist with id `id`.
    pub fn playlist_by_id(&self, id: u32) -> Option<usize> {
        self.m.playlists.iter().position(|p| p.file_id == id)
    }

    /// Appends a new playlist tab (unique name) and activates it.
    pub fn new_playlist(&mut self, gfx: &Gfx, name: &str, ids: Vec<u32>) {
        let mut p = Playlist::with_items(&unique_name(&self.m, name), ids);
        p.file_id = self.new_playlist_id();
        p.created = now_secs();
        p.dirty = true;
        self.m.playlists.push(p);
        let i = self.m.playlists.len() - 1;
        self.u.prepare(&self.m);
        self.playlists_changed();
        self.set_active_tab(gfx, i);
    }

    /// Playlist that receives added files: the active one unless it is read-only,
    /// then the first editable one, else a new tab.
    pub(super) fn editable_target(&mut self, gfx: &Gfx) -> usize {
        if self.can_edit(self.m.active) {
            return self.m.active;
        }
        if let Some(i) = (0..self.m.playlists.len()).find(|&i| self.can_edit(i)) {
            return i;
        }
        self.new_playlist(gfx, crate::t!("playlist.default"), Vec::new());
        self.m.active
    }

    /// The ReplayGain scan's true peak and loudness range (Faz 46) for the tracks
    /// of the store at (path, subsong).
    pub fn apply_loudness(&mut self, items: &[(String, u32, crate::library::db::Loudness)]) {
        let playing = self.m.now.as_ref().map(|n| n.track);
        let mut changed = false;
        for (path, subsong, l) in items {
            let Some(id) = self.m.store.find(path, *subsong) else {
                continue;
            };
            let Some(old) = self.m.store.get(id) else {
                continue;
            };
            if crate::library::db::Loudness::of(old) == *l {
                continue;
            }
            let mut t = crate::library::track::TrackInfo::clone(old);
            l.apply(&mut t);
            self.m.store.upsert(t);
            if Some(id) == playing {
                if let (Some(n), Some(info)) = (self.m.now.as_mut(), self.m.store.get(id)) {
                    n.info = info.clone();
                }
            }
            changed = true;
        }
        if changed {
            self.u.invalidate_lists();
            self.dirty(self.f.rows);
            self.dirty_props();
        }
    }

    /// Fresh tags replace the stub information of tracks already shown.
    pub(super) fn refresh_tracks(&mut self, tracks: Vec<crate::library::track::TrackInfo>) {
        if tracks.is_empty() {
            return;
        }
        let playing = self.m.now.as_ref().map(|n| n.track);
        let keys: Vec<String> = tracks
            .iter()
            .filter(|t| !t.is_stream())
            .map(|t| t.key())
            .collect();
        self.want_stats(keys);
        for mut t in tracks {
            if let Some(old) = self
                .m
                .store
                .find(&t.path, t.subsong)
                .and_then(|id| self.m.store.get(id))
            {
                t.added = old.added;
                t.rating = old.rating;
                t.play_count = old.play_count;
                t.last_played = old.last_played;
                // Faz 46: not in the tags; the scan's values stay (unless the
                // library's record brings them).
                use crate::library::db::Loudness;
                if Loudness::of(&t) == Loudness::default() {
                    Loudness::of(old).apply(&mut t);
                }
            }
            let id = self.m.store.upsert(t);
            if Some(id) == playing {
                if let (Some(n), Some(info)) = (self.m.now.as_mut(), self.m.store.get(id)) {
                    n.info = info.clone();
                    if n.duration_ms == 0 {
                        n.duration_ms = info.duration_ms;
                    }
                }
                self.fx.title = true;
                self.fx.art = true;
            }
        }
        self.u.invalidate_lists();
        self.m.forget_durations();
        self.u.prepare(&self.m);
        self.clamp_scroll();
        self.redraw_all();
    }

    /// Files the organizer moved or renamed (Faz 22), as (old path, new path):
    /// the tracks take their new paths and keep their ids, so playlists, the play
    /// queue and the playing track follow; the playlists holding them are saved
    /// again. Returns how many tracks changed.
    pub fn files_moved(&mut self, moved: &[(String, String)]) -> usize {
        let renames = crate::library::organize::Renames::new(moved);
        if renames.is_empty() {
            return 0;
        }
        self.external_moved(moved);
        let hits: Vec<u32> = self
            .m
            .store
            .iter()
            .filter(|t| !t.is_stream() && renames.get(&t.path).is_some())
            .map(|t| t.id)
            .collect();
        if hits.is_empty() {
            return 0;
        }
        let playing = self.m.now.as_ref().map(|n| n.track);
        // A destination already shown (an overwritten file) keeps its own id: the
        // moved track's playlist entries take that id.
        let mut merged: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
        for &id in &hits {
            let Some(old) = self.m.store.remove(id) else {
                continue;
            };
            let mut t = (*old).clone();
            if let Some(new) = renames.get(&t.path) {
                t.path = new.to_string();
            }
            let now_id = self.m.store.upsert(t);
            if now_id != id {
                merged.insert(id, now_id);
            }
            if Some(id) == playing {
                if let (Some(n), Some(info)) = (self.m.now.as_mut(), self.m.store.get(now_id)) {
                    n.track = now_id;
                    n.info = info.clone();
                }
                self.fx.title = true;
            }
        }
        let hit: std::collections::HashSet<u32> = hits.iter().copied().collect();
        for p in &mut self.m.playlists {
            if !p.items.iter().any(|i| hit.contains(i)) {
                continue;
            }
            if !merged.is_empty() {
                for i in &mut p.items {
                    if let Some(&to) = merged.get(i) {
                        *i = to;
                    }
                }
            }
            p.touch();
        }
        self.u.invalidate_lists();
        self.u.prepare(&self.m);
        self.redraw_all();
        hits.len()
    }

    /// Applies a new playlist order (`order[new] = old`, a subset when tabs closed)
    /// to the model, the view caches and every stored playlist index.
    fn permute_playlists(&mut self, order: &[usize]) {
        let n = self.m.playlists.len();
        let mut map = vec![None; n];
        for (new, &old) in order.iter().enumerate() {
            if let Some(m) = map.get_mut(old) {
                *m = Some(new);
            }
        }
        let f = |i: usize| map.get(i).copied().flatten();
        let mut old_pl: Vec<Option<Playlist>> = std::mem::take(&mut self.m.playlists)
            .into_iter()
            .map(Some)
            .collect();
        self.m.playlists = order
            .iter()
            .filter_map(|&o| old_pl.get_mut(o).and_then(Option::take))
            .collect();
        let mut old_lists: Vec<Option<_>> = std::mem::take(&mut self.u.lists)
            .into_iter()
            .map(Some)
            .collect();
        self.u.lists = order
            .iter()
            .map(|&o| {
                old_lists
                    .get_mut(o)
                    .and_then(Option::take)
                    .unwrap_or_default()
            })
            .collect();
        self.m.remap_playlists(&map);
        self.player.remap_playlists(&map);
        let len = self.m.playlists.len();
        self.m.active = f(self.m.active).unwrap_or(self.m.active.min(len.saturating_sub(1)));
        self.renaming = self.renaming.and_then(f);
        self.context_tab = self.context_tab.and_then(f);
        self.player.refresh_next(&self.m, &mut self.rng);
    }

    /// Moves tab `from` to position `to`.
    pub fn move_playlist(&mut self, gfx: &Gfx, from: usize, to: usize) {
        let n = self.m.playlists.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let mut order: Vec<usize> = (0..n).collect();
        move_elem(&mut order, from, to);
        self.permute_playlists(&order);
        self.playlists_changed();
        self.relayout(gfx);
        self.redraw_all();
    }

    /// Closes playlist `i` (the last one is replaced by an empty "Default").
    pub fn close_playlist(&mut self, gfx: &Gfx, i: usize) {
        let n = self.m.playlists.len();
        if i >= n {
            return;
        }
        if self.renaming == Some(i) {
            self.renaming = None;
            self.fx.inline_edit = Some(InlineEdit::Hide);
            self.manager_end_rename();
        }
        let active = self.m.active;
        if let Some(id) = self.m.playlists.get(i).map(|p| p.file_id) {
            self.histories.remove(&id);
        }
        let order: Vec<usize> = (0..n).filter(|&k| k != i).collect();
        self.permute_playlists(&order);
        if self.m.playlists.is_empty() {
            let mut p = Playlist::new(crate::t!("playlist.default"));
            p.file_id = self.new_playlist_id();
            p.dirty = true;
            self.m.playlists.push(p);
        }
        let len = self.m.playlists.len();
        // Closing the active tab shows its right neighbour (or the new last tab).
        self.m.active = if active == i {
            i.min(len - 1)
        } else if active > i {
            active - 1
        } else {
            active
        };
        self.u.props_scroll = 0;
        self.u.prepare(&self.m);
        self.playlists_changed();
        self.relayout(gfx);
        self.fx.art = true;
        self.fx.title = true;
        self.redraw_all();
    }

    /// Copies playlist `i` into a new tab right after it.
    pub fn duplicate_playlist(&mut self, gfx: &Gfx, i: usize) {
        let Some(src) = self.m.playlists.get(i) else {
            return;
        };
        let mut p = Playlist::with_items(&unique_name(&self.m, &src.name), src.items.clone());
        p.file_id = self.new_playlist_id();
        p.kind = match &src.kind {
            crate::playlist::model::Kind::Auto { .. } => crate::playlist::model::Kind::Normal,
            k => k.clone(),
        };
        p.sort = src.sort.clone();
        p.created = now_secs();
        p.dirty = true;
        let at = i + 1;
        self.m.playlists.insert(at, p);
        self.u
            .lists
            .insert(at.min(self.u.lists.len()), Default::default());
        let map: Vec<Option<usize>> = (0..self.m.playlists.len() - 1)
            .map(|k| Some(if k < at { k } else { k + 1 }))
            .collect();
        self.m.remap_playlists(&map);
        self.player.remap_playlists(&map);
        if self.m.active >= at {
            self.m.active += 1;
        }
        self.u.prepare(&self.m);
        self.playlists_changed();
        self.m.active = at;
        self.relayout(gfx);
        self.fx.art = true;
        self.redraw_all();
    }

    /// Playlist names, order or the active tab changed (persistence hook).
    pub(super) fn playlists_changed(&mut self) {
        self.schedule_save();
    }

    /// Starts renaming tab `i` in a native EDIT over the tab.
    pub fn begin_rename(&mut self, i: usize) {
        let (Some(tab), Some(name)) = (
            self.f.tabs.get(i).copied(),
            self.m.playlists.get(i).map(|p| p.name.clone()),
        ) else {
            return;
        };
        let s = self.u.scale;
        let strip = self.f.tab_strip;
        let w = tab.w.max(px(140, s)).min(strip.w);
        let x = tab.x.min(strip.right() - w).max(strip.x);
        let rect = Rect::new(x + 1, tab.y + 1, w - 2, tab.h - 2);
        self.renaming = Some(i);
        self.u.rename_rect = Some(rect);
        self.dirty(strip);
        self.fx.inline_edit = Some(InlineEdit::Show { rect, text: name });
    }

    /// Ends the tab rename: `Some(text)` commits (Enter, focus loss), `None` cancels.
    pub fn end_rename(&mut self, gfx: &Gfx, text: Option<String>) {
        let Some(i) = self.renaming.take() else {
            return;
        };
        self.u.rename_rect = None;
        self.dirty(self.f.tab_strip);
        self.manager_end_rename();
        self.fx.inline_edit = Some(InlineEdit::Hide);
        let Some(t) = text else {
            return;
        };
        let t = t.trim();
        if t.is_empty() {
            return;
        }
        if let Some(p) = self.m.playlists.get_mut(i) {
            if p.name != t {
                p.name = t.to_string();
                self.playlists_changed();
                self.relayout(gfx);
                self.redraw_all();
            }
        }
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub(super) fn middle_down(&mut self, gfx: &Gfx, h: Hit) {
        if let Hit::Tab(i) = h {
            self.close_playlist(gfx, i);
        }
    }

    // ----- column header --------------------------------------------------

    pub(super) fn header_down(&mut self, i: usize, x: i32) {
        self.drag = Drag::Header {
            col: i,
            x0: x,
            moving: false,
        };
        self.u.pressed = Hit::HeaderCell(i);
        self.fx.capture = Some(true);
        self.dirty(self.f.header);
    }

    pub(super) fn divider_down(&mut self, i: usize, x: i32) {
        let cols = self.u.columns();
        let Some(c) = cols.get(i) else {
            return;
        };
        // The flexible Title column trades width with its right neighbour.
        let w0 = c.width;
        let next_w0 = cols.get(i + 1).map(|n| n.width).unwrap_or(0);
        self.drag = Drag::ColumnResize {
            col: i,
            x0: x,
            w0,
            next_w0,
        };
        self.fx.capture = Some(true);
        self.fx.cursor = Some(CursorKind::SizeWE);
    }

    /// Insertion gap (column index) under x while dragging a header.
    fn header_gap_at(&self, x: i32) -> usize {
        let cols = listview::layout_columns(self.f.header, self.u.columns(), self.u.scale);
        cols.iter()
            .position(|(_, r)| x < r.x + r.w / 2)
            .unwrap_or(cols.len())
    }

    /// Toggles optional column `k` (index into [`Col::OPTIONAL`]).
    fn toggle_column(&mut self, k: usize) {
        let Some(&col) = Col::OPTIONAL.get(k) else {
            return;
        };
        let cols = self.u.columns_mut();
        if let Some(i) = cols.iter().position(|c| c.col == col) {
            cols.remove(i);
        } else {
            cols.push(ColumnSpec {
                col,
                width: col.default_width(),
            });
        }
        self.columns_changed();
    }

    /// Shows or hides user-defined column `id` in the current layout (at the end).
    fn toggle_custom_column(&mut self, id: u32) {
        if self.u.custom.get(id).is_none() {
            return;
        }
        let col = Col::Custom(id);
        let cols = self.u.columns_mut();
        if let Some(i) = cols.iter().position(|c| c.col == col) {
            cols.remove(i);
        } else {
            cols.push(ColumnSpec {
                col,
                width: col.default_width(),
            });
        }
        self.columns_changed();
    }

    /// Custom column window › OK: changes user-defined column `id`, or with
    /// `None` adds a new one and shows it at the end of the current layout.
    /// `false` (nothing changes) when the name or template is empty or no
    /// further column fits.
    pub fn save_custom_column(
        &mut self,
        id: Option<u32>,
        name: &str,
        template: &str,
        align: ColumnAlign,
    ) -> bool {
        let id = match id {
            Some(id) if self.u.custom.get(id).is_some() => Some(id),
            Some(_) => return false,
            None => None,
        };
        let new_id = id.unwrap_or_else(|| self.u.custom.next_id());
        let def = CustomColumnDef {
            id: new_id,
            name: name.to_string(),
            template: template.to_string(),
            align,
        };
        if !self.u.custom.upsert(def) {
            return false;
        }
        if id.is_none() {
            let col = Col::Custom(new_id);
            self.u.columns_mut().push(ColumnSpec {
                col,
                width: col.default_width(),
            });
        }
        self.columns_changed();
        true
    }

    /// Deletes user-defined column `id` from every layout; a playlist sorted by
    /// it no longer shows a sort mark.
    fn delete_custom_column(&mut self, id: u32) {
        if !self.u.custom.remove(id) {
            return;
        }
        let col = Col::Custom(id);
        self.u.cols_a.retain(|c| c.col != col);
        self.u.cols_b.retain(|c| c.col != col);
        self.u.cols_c.retain(|c| c.col != col);
        let key = col.key();
        for p in &mut self.m.playlists {
            if p.sort.as_ref().is_some_and(|(k, _)| *k == key) {
                p.sort = None;
            }
        }
        self.columns_changed();
    }

    /// The track the custom column window previews: the focused row's, else the
    /// playing one, else the first of the active playlist, else an example.
    pub fn sample_track(&self) -> crate::library::track::TrackInfo {
        let p = self.m.active_playlist();
        let focused = p.and_then(|p| {
            p.focus
                .or_else(|| p.first_selected())
                .and_then(|i| p.items.get(i).copied())
        });
        let first = p.and_then(|p| p.items.first().copied());
        let from_store = |id: Option<u32>| id.and_then(|id| self.m.track(id).cloned());
        from_store(focused)
            .or_else(|| self.m.now.as_ref().map(|n| std::sync::Arc::clone(&n.info)))
            .or_else(|| from_store(first))
            .map(|t| crate::library::track::TrackInfo::clone(&t))
            .unwrap_or_else(crate::app::dialogs::prefs_pages::sample_track)
    }

    fn reset_columns(&mut self) {
        let cols = match self.u.layout {
            crate::ui::state::LayoutKind::Classic => listview::columns_a(),
            crate::ui::state::LayoutKind::Advanced | crate::ui::state::LayoutKind::Custom => {
                listview::columns_b()
            }
        };
        *self.u.columns_mut() = cols;
        self.columns_changed();
    }

    fn columns_changed(&mut self) {
        self.playlists_changed();
        self.dirty(self.f.header);
        self.dirty(self.f.rows);
    }

    // ----- drags ------------------------------------------------------------

    /// Insertion gap (item index, `0..=len`) under client y in the active list.
    pub(super) fn gap_at(&self, y: i32) -> usize {
        let Some(p) = self.m.active_playlist() else {
            return 0;
        };
        let Some(cache) = self.u.lists.get(self.m.active) else {
            return p.len();
        };
        let g = &cache.groups;
        let cy = ((y - self.f.rows.y) as i64 + p.scroll_y.max(0)).max(0) as u64;
        match g.at(cy) {
            Some(RowAt::Item(i)) => {
                let top = g.item_y(i).unwrap_or(cy);
                if cy - top.min(cy) < g.row_h as u64 / 2 {
                    i
                } else {
                    i + 1
                }
            }
            Some(RowAt::Header(k)) => g.spans.get(k).map(|s| s.first as usize).unwrap_or(0),
            None => p.len(),
        }
    }

    /// Shows the insertion line at the gap under y (`None` hides it).
    pub(super) fn set_insert_mark(&mut self, mark: Option<usize>) {
        if self.u.insert_mark != mark {
            self.u.insert_mark = mark;
            self.dirty(self.f.rows);
        }
    }

    /// Starts or stops the auto-scroll timer for a drag at client y.
    pub(super) fn drag_autoscroll(&mut self, y: i32) {
        let rows = self.f.rows;
        if y < rows.y || y >= rows.bottom() {
            self.fx
                .timers
                .push((TIMER_DRAG_SCROLL, Some(DRAG_SCROLL_MS)));
        } else {
            self.fx.timers.push((TIMER_DRAG_SCROLL, None));
        }
    }

    pub(super) fn drag_scroll_tick(&mut self, _gfx: &Gfx) {
        let active = matches!(self.drag, Drag::Row { moving: true, .. }) || self.drop_active();
        let y = self.mouse.1;
        let rows = self.f.rows;
        let rh = self
            .u
            .lists
            .get(self.m.active)
            .map(|c| c.groups.row_h as i64)
            .unwrap_or(19)
            .max(1);
        let d = if y < rows.y {
            -(1 + (rows.y - y) as i64 / rh)
        } else if y >= rows.bottom() {
            1 + (y - rows.bottom()) as i64 / rh
        } else {
            0
        };
        if !active || d == 0 {
            self.fx.timers.push((TIMER_DRAG_SCROLL, None));
            return;
        }
        if self.scroll_by(d * rh) {
            let gap = self.gap_at(y);
            self.set_insert_mark(Some(gap));
        }
        self.fx
            .timers
            .push((TIMER_DRAG_SCROLL, Some(DRAG_SCROLL_MS)));
    }

    /// An Explorer drag hovers the window (see the drop handlers).
    pub(super) fn drop_active(&self) -> bool {
        self.dropping
    }

    pub(super) fn edit_drag_move(&mut self, gfx: &Gfx, x: i32, y: i32) {
        let s = self.u.scale;
        let t = px(DRAG_START, s);
        match self.drag {
            Drag::Row {
                index,
                origin,
                moving,
                ..
            } => {
                if !moving {
                    if (x - origin.0).abs() < t && (y - origin.1).abs() < t {
                        return;
                    }
                    // A read-only playlist's rows can still go to another
                    // playlist's row in the playlist manager (Faz 40).
                    if !self.can_edit(self.m.active) && self.manager_drop_target(x, y).is_none() {
                        return;
                    }
                    self.drag = Drag::Row {
                        index,
                        deferred: false,
                        origin,
                        moving: true,
                    };
                }
                let target = self.manager_drop_target(x, y);
                self.set_manager_drop(target);
                if target.is_some() || !self.can_edit(self.m.active) {
                    self.set_insert_mark(None);
                    self.fx.timers.push((TIMER_DRAG_SCROLL, None));
                    return;
                }
                let gap = self.gap_at(y);
                self.set_insert_mark(Some(gap));
                self.drag_autoscroll(y);
            }
            Drag::ColumnResize {
                col,
                x0,
                w0,
                next_w0,
            } => {
                let d = ((x - x0) as f32 / s).round() as i32;
                let cols = self.u.columns_mut();
                let title = cols.get(col).is_some_and(|c| c.col == Col::Title);
                let changed = if title {
                    match cols.get_mut(col + 1) {
                        Some(n) => {
                            let w = (next_w0 - d).max(min_col_width(n.col));
                            std::mem::replace(&mut n.width, w) != w
                        }
                        None => false,
                    }
                } else {
                    match cols.get_mut(col) {
                        Some(c) => {
                            let w = (w0 + d).max(min_col_width(c.col));
                            std::mem::replace(&mut c.width, w) != w
                        }
                        None => false,
                    }
                };
                if changed {
                    self.dirty(self.f.header);
                    self.dirty(self.f.rows);
                }
            }
            Drag::Header { col, x0, moving } => {
                if !moving && (x - x0).abs() < t {
                    return;
                }
                self.drag = Drag::Header {
                    col,
                    x0,
                    moving: true,
                };
                self.u.pressed = Hit::None;
                let gap = self.header_gap_at(x);
                let mark = (gap != col && gap != col + 1).then_some(gap);
                if self.u.header_insert != mark || !moving {
                    self.u.header_insert = mark;
                    self.dirty(self.f.header);
                }
            }
            Drag::Tab { index, x0, moving } => {
                if !moving && (x - x0).abs() < t {
                    return;
                }
                self.drag = Drag::Tab {
                    index,
                    x0,
                    moving: true,
                };
                // Swap with a neighbour once the pointer passes its middle.
                let target = self.f.tabs.iter().enumerate().find_map(|(k, r)| {
                    let mid = r.x + r.w / 2;
                    let past = (k > index && x > mid) || (k < index && x < mid);
                    (past && x >= r.x && x < r.right()).then_some(k)
                });
                let target = target.or_else(|| {
                    let last = self.f.tabs.len().checked_sub(1)?;
                    let r = self.f.tabs.get(last)?;
                    (x >= r.right() && index != last).then_some(last)
                });
                if let Some(k) = target {
                    self.move_playlist(gfx, index, k);
                    self.drag = Drag::Tab {
                        index: k,
                        x0,
                        moving: true,
                    };
                }
            }
            _ => {}
        }
    }

    pub(super) fn edit_drag_end(&mut self, gfx: &Gfx, drag: Drag, h: Hit) {
        match drag {
            Drag::Row { moving: true, .. } => {
                self.fx.timers.push((TIMER_DRAG_SCROLL, None));
                if let Some(to) = self.u.insert_mark.take() {
                    self.dirty(self.f.rows);
                    self.move_selected(to);
                }
            }
            Drag::Header { col, moving, .. } => {
                self.u.pressed = Hit::None;
                self.dirty(self.f.header);
                if moving {
                    if let Some(gap) = self.u.header_insert.take() {
                        let cols = self.u.columns_mut();
                        if col < cols.len() {
                            let c = cols.remove(col);
                            let to = if gap > col { gap - 1 } else { gap };
                            cols.insert(to.min(cols.len()), c);
                            self.columns_changed();
                        }
                    }
                } else if h == Hit::HeaderCell(col) {
                    self.sort_by_column(gfx, col);
                }
            }
            Drag::ColumnResize { .. } => self.columns_changed(),
            _ => {}
        }
    }

    pub(super) fn edit_drag_cancel(&mut self, drag: Drag) {
        match drag {
            Drag::Row { .. } => {
                self.fx.timers.push((TIMER_DRAG_SCROLL, None));
                self.set_insert_mark(None);
                self.set_manager_drop(None);
            }
            Drag::Header { .. } => {
                self.u.pressed = Hit::None;
                self.u.header_insert = None;
                self.dirty(self.f.header);
            }
            Drag::ColumnResize { .. } => self.columns_changed(),
            _ => {}
        }
    }

    /// Moves the selected rows of the active playlist into gap `to`.
    pub fn move_selected(&mut self, to: usize) -> bool {
        let pl = self.m.active;
        if !self.can_edit(pl) {
            return false;
        }
        let Some(p) = self.m.playlists.get(pl) else {
            return false;
        };
        let sel = p.selected();
        if sel.is_empty() {
            return false;
        }
        let perm = remap::move_perm(p.len(), &sel, to);
        self.reorder(pl, &perm)
    }

    /// Header click: sorts the playlist by the column (ascending, then descending);
    /// the playlist is physically reordered (undoable, §15 "Sıralama").
    fn sort_by_column(&mut self, _gfx: &Gfx, i: usize) {
        let Some(col) = self.u.columns().get(i).map(|c| c.col) else {
            return;
        };
        let pl = self.m.active;
        if col == Col::Mark || !self.can_edit(pl) {
            return;
        }
        let key = col.key();
        let Some(p) = self.m.playlists.get(pl) else {
            return;
        };
        let desc = matches!(&p.sort, Some((k, d)) if *k == key && !*d);
        let store = &self.m.store;
        let sorted = match col {
            // A user-defined column sorts by its text, compared naturally.
            Col::Custom(id) => {
                let Some(c) = self.u.custom.get(id) else {
                    return;
                };
                ops::sort_by_cached(&p.items, desc, |item| {
                    store.get(item).map_or(SortValue::Empty, |t| {
                        SortValue::text(&c.text(&crate::ui::fmt::TrackFields(t)))
                    })
                })
            }
            _ => ops::sort(&p.items, &key, desc, |id| store.get(id).cloned()),
        };
        self.apply_order(pl, &sorted);
        if let Some(p) = self.m.playlists.get_mut(pl) {
            p.sort = Some((key.to_string(), desc));
        }
        self.schedule_save();
        self.dirty(self.f.header);
    }

    /// Edit › Sort presets.
    fn sort_preset(&mut self, preset: SortPreset) {
        let pl = self.m.active;
        if !self.can_edit(pl) {
            return;
        }
        let seed = self.rng.next_u64();
        let Some(p) = self.m.playlists.get(pl) else {
            return;
        };
        let store = &self.m.store;
        let sorted = ops::sort_preset(&p.items, preset, |id| store.get(id).cloned(), seed);
        self.apply_order(pl, &sorted);
        let key = match preset {
            SortPreset::Artist => Some("artist"),
            SortPreset::Album => Some("album"),
            SortPreset::Title => Some("title"),
            SortPreset::TrackNumber => Some("tracknumber"),
            SortPreset::FilePath => Some("path"),
            SortPreset::Randomize | SortPreset::Reverse => None,
        };
        if let Some(p) = self.m.playlists.get_mut(pl) {
            p.sort = key.map(|k| (k.to_string(), false));
        }
        self.schedule_save();
        self.dirty(self.f.header);
    }

    /// Undo (`redo` false) or redo in the active playlist.
    fn undo_redo(&mut self, redo: bool) {
        let pl = self.m.active;
        if !self.can_edit(pl) {
            return;
        }
        let Some(id) = self.m.playlists.get(pl).map(|p| p.file_id) else {
            return;
        };
        let (Some(h), Some(p)) = (self.histories.get_mut(&id), self.m.playlists.get_mut(pl)) else {
            return;
        };
        let before = p.items.clone();
        let done = if redo { h.redo(p) } else { h.undo(p) };
        if !done {
            return;
        }
        p.sort = None;
        let focus = p.focus;
        let map = remap::by_ids(&before, &p.items);
        self.m.remap_items(pl, &map);
        self.player.remap_items(pl, &map);
        self.items_changed(pl);
        if let Some(f) = focus {
            self.ensure_visible(f);
        }
    }

    fn remove_duplicates(&mut self) {
        let pl = self.m.active;
        if !self.can_edit(pl) {
            return;
        }
        let Some(p) = self.m.playlists.get(pl) else {
            return;
        };
        let store = &self.m.store;
        let idx = ops::duplicates(&p.items, |id| store.get(id).map(|t| t.key()));
        self.remove_items(pl, &idx);
    }

    /// Path of the focused (else first selected) row, for Show in Explorer.
    pub fn focused_file(&self) -> Option<std::path::PathBuf> {
        let p = self.m.active_playlist()?;
        let i = p
            .focus
            .filter(|&f| p.is_selected(f))
            .or_else(|| p.first_selected())?;
        let t = self.m.store.get(*p.items.get(i)?)?;
        (!t.is_stream() && !t.is_cdda()).then(|| std::path::PathBuf::from(&t.path))
    }

    /// Exports playlist `id` (File › Save playlist…, tab › Save as…): M3U8 or M3U
    /// with paths relative to the file where possible, or PLS (`filter` 0, 1, 2;
    /// the extension wins when it names a format).
    pub fn export_playlist(
        &mut self,
        id: u32,
        path: &std::path::Path,
        filter: usize,
    ) -> Result<(), String> {
        use crate::playlist::format;
        let closed = || crate::t!("playlist_io.playlist_closed").to_string();
        let pl = self.playlist_by_id(id).ok_or_else(closed)?;
        let p = self.m.playlists.get(pl).ok_or_else(closed)?;
        let entries: Vec<_> = p
            .items
            .iter()
            .filter_map(|id| self.m.store.get(*id))
            .map(|t| crate::playlist::persist::entry_for(t))
            .collect();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase());
        let pls = match ext.as_deref() {
            Some("pls") => true,
            Some("m3u" | "m3u8") => false,
            _ => filter == 2,
        };
        let text = if pls {
            format::write_pls(&entries)
        } else {
            format::write_m3u8(&entries, path.parent(), true)
        };
        std::fs::write(path, text).map_err(|e| e.to_string())
    }

    /// "Remove dead items" finished its background check.
    pub fn remove_dead(&mut self, _gfx: &Gfx, dead: crate::app::loader::Dead) {
        let Some(pl) = self.playlist_by_id(dead.playlist) else {
            return;
        };
        if dead.ids.is_empty() || !self.can_edit(pl) {
            return;
        }
        let idx: Vec<usize> = self
            .m
            .playlists
            .get(pl)
            .map(|p| {
                (0..p.len())
                    .filter(|&i| p.items.get(i).is_some_and(|id| dead.ids.contains(id)))
                    .collect()
            })
            .unwrap_or_default();
        self.remove_items(pl, &idx);
    }

    /// Starts the background existence check of the active playlist.
    fn check_dead(&mut self) {
        let pl = self.m.active;
        if !self.can_edit(pl) {
            return;
        }
        let Some(p) = self.m.playlists.get(pl) else {
            return;
        };
        let mut tracks: Vec<(u32, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for &id in &p.items {
            if seen.insert(id) {
                if let Some(t) = self.m.store.get(id) {
                    tracks.push((id, t.path.clone()));
                }
            }
        }
        if !tracks.is_empty() {
            self.fx.dead_check = Some((p.file_id, tracks));
        }
    }

    // ----- commands -------------------------------------------------------

    /// Edit and playlist commands; false = not handled here.
    pub(super) fn exec_edit(&mut self, gfx: &Gfx, cmd: Cmd) -> bool {
        match cmd {
            Cmd::RenamePlaylist => {
                let i = self.command_tab();
                if self.context_tab.is_none()
                    && self.u.pane == Pane::Manager
                    && self.f.manager().is_some()
                {
                    // In the playlist manager: the box over its row (Faz 40).
                    self.manager_begin_rename(i);
                } else {
                    self.begin_rename(i);
                }
            }
            Cmd::ClosePlaylist => {
                let i = self.command_tab();
                self.close_playlist(gfx, i);
            }
            Cmd::DuplicatePlaylist => {
                let i = self.command_tab();
                self.duplicate_playlist(gfx, i);
            }
            Cmd::Copy => {
                self.copy_selection();
            }
            Cmd::Cut => self.cut_selection(),
            Cmd::Paste => self.fx.platform.push(Cmd::Paste),
            Cmd::RemoveDead => self.check_dead(),
            Cmd::RemoveDuplicates => self.remove_duplicates(),
            Cmd::Rate(r) => self.rate_selection(r),
            Cmd::AutoTrackNumber => self.auto_track_number(),
            Cmd::ImportTagStats => self.import_tag_stats(),
            Cmd::ExportTagStats => self.export_tag_stats(),
            Cmd::Undo => self.undo_redo(false),
            Cmd::Redo => self.undo_redo(true),
            Cmd::SortArtist => self.sort_preset(SortPreset::Artist),
            Cmd::SortAlbum => self.sort_preset(SortPreset::Album),
            Cmd::SortTitle => self.sort_preset(SortPreset::Title),
            Cmd::SortTrackNumber => self.sort_preset(SortPreset::TrackNumber),
            Cmd::SortPath => self.sort_preset(SortPreset::FilePath),
            Cmd::SortRandomize => self.sort_preset(SortPreset::Randomize),
            Cmd::SortReverse => self.sort_preset(SortPreset::Reverse),
            Cmd::ToggleColumn(k) => self.toggle_column(k as usize),
            Cmd::ResetColumns => self.reset_columns(),
            Cmd::ToggleCustomColumn(id) => self.toggle_custom_column(id),
            Cmd::DeleteCustomColumn(id) => self.delete_custom_column(id),
            Cmd::Remove => {
                let pl = self.m.active;
                if self.can_edit(pl) {
                    let sel = self
                        .m
                        .active_playlist()
                        .map(|p| p.selected())
                        .unwrap_or_default();
                    self.remove_items(pl, &sel);
                }
            }
            Cmd::Crop => {
                let pl = self.m.active;
                if self.can_edit(pl) {
                    let keep: Vec<usize> = self
                        .m
                        .active_playlist()
                        .map(|p| (0..p.len()).filter(|&i| !p.is_selected(i)).collect())
                        .unwrap_or_default();
                    let any_selected = self
                        .m
                        .active_playlist()
                        .is_some_and(|p| p.selected_count() > 0);
                    if any_selected {
                        self.remove_items(pl, &keep);
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
