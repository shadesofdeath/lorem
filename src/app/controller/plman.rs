//! The playlist manager (Faz 40): the custom layout's Playlist manager panel
//! and View › Playlist manager, the pane docked beside the playlist in layouts
//! A and B. Clicks, keys, type-to-find, wheel and scrollbar, the search box,
//! the context menu, renaming in the row, the drag that changes the tab order,
//! the tracks dropped onto a row, the dock's splitter and `state.toml`.
//!
//! The active playlist is the manager's selection: a click, the arrows, Home /
//! End and type-to-find activate a playlist as its tab does; Enter and a double
//! click play it from its first track. A right click activates the row too, so
//! the menu's commands all act on the active playlist.

use super::tree::TreeAction;
use super::*;
use crate::config::state::PlaylistManagerState;
use crate::ui::widgets::plman::{self as pm, Part, Sort};

const VK_DELETE: u32 = 0x2E;
const VK_F2: u32 = 0x71;

impl Controller {
    /// The manager's parts while it shows.
    pub(super) fn manager_rects(&self) -> Option<pm::Rects> {
        self.f
            .manager()
            .map(|a| pm::layout(a, self.u.plman.order.len(), self.u.scale))
    }

    pub(super) fn dirty_manager(&mut self) {
        if let Some(r) = self.f.manager() {
            self.dirty(r);
        }
    }

    /// The part of the screen a hover over `part` changes.
    pub(super) fn manager_hit_rect(&self, part: Part) -> Option<Rect> {
        let r = self.manager_rects()?;
        match part {
            Part::Row(pl) => {
                let k = self.u.plman.row_of(pl)?;
                let row = r.row_rect(k, self.u.plman.scroll).intersect(&r.body);
                Some(row).filter(|row| !row.is_empty())
            }
            Part::Thumb | Part::Track => Some(r.scrollbar),
            Part::Search | Part::Header | Part::Empty => None,
        }
    }

    /// The rows follow the playlists (counts, names, the order): repainted
    /// when what they show changed (called with the effects).
    pub(super) fn sync_manager(&mut self) {
        if !self.u.plman_shown() || self.f.manager().is_none() {
            self.plman_sig = 0;
            self.plman_active = None;
            return;
        }
        self.u.plman.update(&self.m);
        let sig = self.manager_signature();
        if sig != self.plman_sig {
            self.plman_sig = sig;
            self.clamp_manager_scroll();
            if self.plman_active != Some(self.m.active) {
                // Another playlist became active (a tab, a new playlist): its
                // row scrolls into view.
                self.plman_active = Some(self.m.active);
                self.manager_reveal_active();
            }
            self.dirty_manager();
        }
    }

    /// What the rows show, hashed.
    fn manager_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let g = &self.u.plman;
        g.order.hash(&mut h);
        for (p, st) in self.m.playlists.iter().zip(&g.stats) {
            p.name.hash(&mut h);
            matches!(p.kind, crate::playlist::model::Kind::Auto { .. }).hash(&mut h);
            (st.tracks, st.ms).hash(&mut h);
        }
        (self.m.active, pm::playing(&self.m)).hash(&mut h);
        h.finish() | 1
    }

    /// After a layout: the scroll offset stays in range.
    pub(super) fn manager_after_layout(&mut self) {
        if self.f.manager().is_some() {
            self.u.plman.update(&self.m);
            self.clamp_manager_scroll();
        }
    }

    fn clamp_manager_scroll(&mut self) {
        if let Some(r) = self.manager_rects() {
            self.u.plman.scroll = r.snap(self.u.plman.scroll);
        }
    }

    fn set_manager_scroll(&mut self, y: i32) {
        let Some(r) = self.manager_rects() else {
            return;
        };
        let v = r.snap(y);
        if v != self.u.plman.scroll {
            self.u.plman.scroll = v;
            self.dirty(r.area);
        }
    }

    /// Scrolls display row `k` into view.
    fn manager_reveal(&mut self, k: usize) {
        let Some(r) = self.manager_rects() else {
            return;
        };
        let scroll = self.u.plman.scroll;
        let top = k as i32 * r.row_h;
        let target = if top < scroll {
            top
        } else if top + r.row_h > scroll + r.body.h {
            // Whole rows: the row shows in full at the bottom.
            (top + r.row_h - r.body.h + r.row_h - 1) / r.row_h * r.row_h
        } else {
            return;
        };
        self.set_manager_scroll(target);
    }

    /// The active playlist's row scrolls into view (when it shows).
    pub(super) fn manager_reveal_active(&mut self) {
        self.u.plman.update(&self.m);
        if let Some(k) = self.u.plman.row_of(self.m.active) {
            self.manager_reveal(k);
        }
    }

    /// The manager takes the keyboard.
    pub(super) fn focus_manager(&mut self) {
        if self.u.pane != Pane::Manager {
            // Type-to-find starts over in the manager.
            self.find.clear();
        }
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
            self.dirty_tree();
        }
        self.leave_filter_search();
        self.leave_manager_search();
        if self.u.pane != Pane::Manager {
            self.set_pane(Pane::Manager);
        }
    }

    /// Playlist `pl` becomes the active one (its row the selection).
    fn manager_select(&mut self, gfx: &Gfx, pl: usize) {
        if pl != self.m.active {
            self.set_active_tab(gfx, pl);
        }
        self.u.plman.update(&self.m);
        if let Some(k) = self.u.plman.row_of(pl) {
            self.manager_reveal(k);
        }
        self.dirty_manager();
    }

    /// Enter, a double click, the menu's Play: playlist `pl` plays from its
    /// first track.
    pub(super) fn manager_play(&mut self, gfx: &Gfx, pl: usize) {
        self.manager_select(gfx, pl);
        if self.m.playlists.get(pl).is_some_and(|p| !p.is_empty()) {
            self.play_row(gfx, 0);
        }
    }

    pub(super) fn manager_down(
        &mut self,
        gfx: &Gfx,
        part: Part,
        (x, y): (i32, i32),
        mods: Mods,
        double: bool,
    ) {
        if part == Part::Search {
            self.focus_manager_search();
            return;
        }
        self.focus_manager();
        match part {
            Part::Row(pl) => {
                if double && !mods.any() {
                    self.manager_play(gfx, pl);
                    return;
                }
                self.manager_select(gfx, pl);
                self.drag = Drag::ManagerRow {
                    pl,
                    origin: (x, y),
                    moving: false,
                };
                self.fx.capture = Some(true);
            }
            Part::Empty if double => self.exec(gfx, Cmd::NewPlaylist),
            Part::Thumb => {
                let Some(r) = self.manager_rects() else {
                    return;
                };
                if let Some(t) = r.thumb(self.u.plman.scroll, self.u.scale) {
                    self.drag = Drag::ManagerThumb { grab: y - t.y };
                    self.u.plman.thumb_drag = true;
                    self.fx.capture = Some(true);
                    self.dirty(r.scrollbar);
                }
            }
            Part::Track => {
                let Some(r) = self.manager_rects() else {
                    return;
                };
                let scroll = self.u.plman.scroll;
                let Some(t) = r.thumb(scroll, self.u.scale) else {
                    return;
                };
                let step = r.page_rows() as i32 * r.row_h;
                let dir = if y < t.y { -1 } else { 1 };
                self.set_manager_scroll(scroll + dir * step);
            }
            _ => self.dirty_manager(),
        }
    }

    /// Right press: the row's playlist becomes the active one (the menu acts
    /// on it).
    pub(super) fn manager_right_down(&mut self, gfx: &Gfx, part: Part) {
        if part == Part::Search {
            return;
        }
        self.focus_manager();
        if let Part::Row(pl) = part {
            self.manager_select(gfx, pl);
        }
        self.dirty_manager();
    }

    /// The manager's menu at (`x`, `y`).
    pub(super) fn manager_context_menu(&mut self, gfx: &Gfx, x: i32, y: i32, keyboard: bool) {
        let menu = menus::manager_context(&self.menu_env(), self.u.plman.sort);
        self.open_menu(gfx, MenuSource::Manager, menu, Anchor::At(x, y), keyboard);
    }

    /// `Shift+F10` / Apps key in the manager: the menu at the active row.
    pub(super) fn manager_keyboard_menu(&mut self, gfx: &Gfx) {
        let Some(r) = self.manager_rects() else {
            return;
        };
        let s = self.u.scale;
        let (x, y) = match self.u.plman.row_of(self.m.active) {
            Some(k) => {
                let row = r.row_rect(k, self.u.plman.scroll);
                (
                    row.x + px(40, s),
                    row.bottom().clamp(r.body.y, r.body.bottom()),
                )
            }
            None => (r.body.x + px(40, s), r.body.y),
        };
        self.manager_context_menu(gfx, x, y, true);
    }

    /// Wheel over the manager: a row per notch (a page with the "one screen"
    /// setting); what a fine wheel sends short of a row waits.
    pub(super) fn manager_wheel(&mut self, delta: i32) {
        if self.u.plman.renaming.is_some() {
            // The rename box stays over its row.
            return;
        }
        let Some(r) = self.manager_rects() else {
            return;
        };
        let rh = r.row_h.max(1);
        let step = if self.wheel_lines == u32::MAX {
            r.page_rows() as i32 * rh
        } else {
            rh
        };
        let want = delta * step / 120 + self.plman_wheel_rest;
        let rows = want / rh;
        self.plman_wheel_rest = want - rows * rh;
        let y = self.u.plman.scroll - rows * rh;
        self.set_manager_scroll(y);
    }

    /// Thumb drag to the mouse at `y`.
    pub(super) fn manager_thumb_move(&mut self, grab: i32, y: i32) {
        let Some(r) = self.manager_rects() else {
            return;
        };
        let Some(t) = r.thumb(self.u.plman.scroll, self.u.scale) else {
            return;
        };
        let travel = (r.scrollbar.h - t.h).max(1) as f64;
        let frac = ((y - grab - r.scrollbar.y) as f64 / travel).clamp(0.0, 1.0);
        let target = (frac * r.max_scroll() as f64).round() as i32;
        self.set_manager_scroll(target);
    }

    pub(super) fn manager_thumb_end(&mut self) {
        if std::mem::take(&mut self.u.plman.thumb_drag) {
            if let Some(r) = self.manager_rects() {
                self.dirty(r.scrollbar);
            }
        }
    }

    /// A row dragged in manual order: past the next row's top (or the
    /// previous row's bottom) the playlist moves there, in the tabs too.
    pub(super) fn manager_drag_move(&mut self, gfx: &Gfx, pl: usize, origin: (i32, i32), y: i32) {
        let t = px(edit::DRAG_START, self.u.scale);
        let moving = matches!(self.drag, Drag::ManagerRow { moving: true, .. });
        if !moving && (y - origin.1).abs() < t {
            return;
        }
        if self.u.plman.sort != Sort::Manual {
            // Another order: the rows are not the tabs, nothing moves.
            return;
        }
        self.drag = Drag::ManagerRow {
            pl,
            origin,
            moving: true,
        };
        let Some(r) = self.manager_rects() else {
            return;
        };
        if r.rows == 0 || r.body.h <= 0 {
            return;
        }
        let yy = y.clamp(r.body.y, r.body.bottom() - 1);
        let Some(k) = r.row_at(yy, self.u.plman.scroll) else {
            return;
        };
        let Some(&target) = self.u.plman.order.get(k) else {
            return;
        };
        if target != pl {
            self.move_playlist(gfx, pl, target);
            self.drag = Drag::ManagerRow {
                pl: target,
                origin,
                moving: true,
            };
            self.u.plman.update(&self.m);
            self.manager_reveal(k);
            self.dirty_manager();
        }
    }

    /// The playlist row under (`x`, `y`) that dragged tracks would go to: an
    /// editable playlist other than the active one (the drag's source).
    pub(super) fn manager_drop_target(&self, x: i32, y: i32) -> Option<usize> {
        let r = self.manager_rects()?;
        if !r.body.contains(x, y) {
            return None;
        }
        let pl = *self.u.plman.order.get(r.row_at(y, self.u.plman.scroll)?)?;
        (pl != self.m.active && self.can_edit(pl)).then_some(pl)
    }

    /// The drop target's highlight.
    pub(super) fn set_manager_drop(&mut self, pl: Option<usize>) {
        if self.u.plman.drop != pl {
            self.u.plman.drop = pl;
            self.dirty_manager();
        }
    }

    /// Selected rows dropped onto a manager row: copied to the end of that
    /// playlist; with Shift moved (taken out of an editable source).
    pub(super) fn manager_drop_rows(&mut self, shift: bool) {
        self.fx.timers.push((TIMER_DRAG_SCROLL, None));
        self.set_insert_mark(None);
        let Some(target) = self.u.plman.drop.take() else {
            return;
        };
        self.dirty_manager();
        let src = self.m.active;
        let Some(p) = self.m.playlists.get(src) else {
            return;
        };
        let sel = p.selected();
        let ids: Vec<u32> = sel
            .iter()
            .filter_map(|&i| p.items.get(i).copied())
            .collect();
        if ids.is_empty() || target == src || !self.can_edit(target) {
            return;
        }
        let at = self.m.playlists.get(target).map_or(0, |p| p.len());
        self.insert_items(target, at, &ids);
        let moved = shift && self.can_edit(src);
        if moved {
            self.remove_items(src, &sel);
            if let Some(p) = self.m.playlists.get_mut(src) {
                p.clear_selection();
            }
        }
        let name = self
            .m
            .playlists
            .get(target)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let text = if moved {
            crate::tn!("plman.moved", ids.len(), name = name)
        } else {
            crate::tn!("plman.added", ids.len(), name = name)
        };
        self.message(text);
        self.redraw_all();
    }

    /// A library tree row pressed: past the threshold it is dragged.
    pub(super) fn tree_drag_move(&mut self, origin: (i32, i32), x: i32, y: i32) {
        let t = px(edit::DRAG_START, self.u.scale);
        let moving = matches!(self.drag, Drag::TreeRow { moving: true, .. });
        if !moving && (x - origin.0).abs() < t && (y - origin.1).abs() < t {
            return;
        }
        self.drag = Drag::TreeRow {
            origin,
            moving: true,
        };
        let target = self.manager_drop_target_any(x, y);
        self.set_manager_drop(target);
    }

    /// A tree drag's target: any editable playlist's row.
    fn manager_drop_target_any(&self, x: i32, y: i32) -> Option<usize> {
        let r = self.manager_rects()?;
        if !r.body.contains(x, y) {
            return None;
        }
        let pl = *self.u.plman.order.get(r.row_at(y, self.u.plman.scroll)?)?;
        self.can_edit(pl).then_some(pl)
    }

    /// A tree row released over a manager row: the node's tracks are added
    /// to that playlist.
    pub(super) fn tree_drag_end(&mut self, gfx: &Gfx) {
        let Some(pl) = self.u.plman.drop.take() else {
            return;
        };
        self.dirty_manager();
        if let Some(id) = self.m.playlists.get(pl).map(|p| p.file_id) {
            self.tree_action(gfx, TreeAction::AddTo(id));
        }
    }

    /// The tracks of a node dropped onto playlist `id` arrived.
    pub(super) fn add_tracks_to(&mut self, id: u32, tracks: Vec<crate::library::track::TrackInfo>) {
        let Some(pl) = self.playlist_by_id(id).filter(|&pl| self.can_edit(pl)) else {
            return;
        };
        let keys: Vec<String> = tracks.iter().map(|t| t.key()).collect();
        self.want_stats(keys);
        let ids: Vec<u32> = tracks.into_iter().map(|t| self.m.store.upsert(t)).collect();
        let at = self.m.playlists.get(pl).map_or(0, |p| p.len());
        if self.insert_items(pl, at, &ids).is_none() {
            return;
        }
        let name = self
            .m
            .playlists
            .get(pl)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        self.message(crate::tn!("plman.added", ids.len(), name = name));
        self.redraw_all();
    }

    /// Keys while the manager has the keyboard; whether the key was used.
    pub(super) fn manager_key(&mut self, gfx: &Gfx, vk: u32, mods: Mods) -> bool {
        if mods.alt {
            return false;
        }
        let Some(r) = self.manager_rects() else {
            return false;
        };
        let active = self.m.active;
        match vk {
            VK_RETURN if !mods.any() => {
                self.manager_play(gfx, active);
                return true;
            }
            VK_DELETE if !mods.any() => {
                self.close_playlist(gfx, active);
                self.manager_reveal_active();
                return true;
            }
            VK_F2 if !mods.any() => {
                self.manager_begin_rename(active);
                return true;
            }
            _ => {}
        }
        // Ctrl+Up / Ctrl+Down stay the volume shortcuts (§6.1).
        if mods.ctrl || mods.shift {
            return false;
        }
        let n = self.u.plman.order.len();
        if n == 0 {
            return matches!(vk, VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END);
        }
        let cur = self.u.plman.row_of(active);
        let page = r.page_rows();
        let target = match (vk, cur) {
            (VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME, None) => 0,
            (VK_END, _) => n - 1,
            (VK_HOME, _) => 0,
            (VK_UP, Some(c)) => c.saturating_sub(1),
            (VK_DOWN, Some(c)) => (c + 1).min(n - 1),
            (VK_PRIOR, Some(c)) => c.saturating_sub(page),
            (VK_NEXT, Some(c)) => (c + page).min(n - 1),
            _ => return false,
        };
        if let Some(&pl) = self.u.plman.order.get(target) {
            self.manager_select(gfx, pl);
        }
        true
    }

    /// Type-to-find (§15) by name: the next playlist whose name starts with
    /// the typed text becomes the active one.
    pub(super) fn manager_find(&mut self, gfx: &Gfx, c: char) {
        let now = (self.clock)();
        if now.saturating_sub(self.find_at) > FIND_TIMEOUT_MS {
            self.find.clear();
        }
        if c == ' ' && self.find.is_empty() {
            return;
        }
        self.find.push(c);
        self.find_at = now;
        let order = self.u.plman.order.clone();
        let n = order.len();
        if n == 0 {
            return;
        }
        let needle = crate::util::text::fold(&self.find);
        let start = self.u.plman.row_of(self.m.active).unwrap_or(0);
        // A first letter looks from the next row on (typing it again steps on).
        let first = if self.find.chars().count() == 1 {
            start + 1
        } else {
            start
        };
        let found = (0..n).map(|k| order[(first + k) % n]).find(|&pl| {
            self.m
                .playlists
                .get(pl)
                .is_some_and(|p| crate::util::text::fold(&p.name).starts_with(&needle))
        });
        if let Some(pl) = found {
            self.manager_select(gfx, pl);
        }
    }

    /// F2, the menu's Rename: the native EDIT over the row's name.
    pub(super) fn manager_begin_rename(&mut self, pl: usize) {
        let Some(name) = self.m.playlists.get(pl).map(|p| p.name.clone()) else {
            return;
        };
        self.u.plman.update(&self.m);
        let Some(k) = self.u.plman.row_of(pl) else {
            return;
        };
        self.manager_reveal(k);
        let Some(r) = self.manager_rects() else {
            return;
        };
        let s = self.u.scale;
        let rect = r.name_rect(k, self.u.plman.scroll, s);
        if rect.intersect(&r.body) != rect || rect.w <= px(24, s) {
            return;
        }
        self.renaming = Some(pl);
        self.u.plman.renaming = Some(pl);
        self.dirty_manager();
        self.fx.inline_edit = Some(InlineEdit::Show {
            rect: pm::edit_rect(rect, s),
            text: name,
        });
    }

    /// The rename EDIT went away: the row shows its name again.
    pub(super) fn manager_end_rename(&mut self) {
        if self.u.plman.renaming.take().is_some() {
            self.dirty_manager();
        }
    }

    /// View › Playlist manager: the docked pane in layouts A and B, or away.
    pub(super) fn toggle_playlist_manager(&mut self, gfx: &Gfx) {
        if self.u.layout == LayoutKind::Custom {
            // The custom layout places its panel with Customize….
            return;
        }
        let on = !self.u.plman.docked;
        self.u.plman.docked = on;
        if !on {
            self.leave_manager_search();
            if self.u.pane == Pane::Manager {
                self.u.pane = Pane::List;
                self.after_list_focus();
            }
            if self.u.plman.renaming.is_some() {
                self.end_rename(gfx, None);
            }
        }
        self.u.hover = Hit::None;
        self.relayout(gfx);
        if on {
            self.manager_reveal_active();
        }
        self.fx.art = true;
        self.fx.save_state = true;
        self.redraw_all();
    }

    /// The list takes the focus back: the album grid's centre view stands in
    /// for it.
    fn after_list_focus(&mut self) {
        use crate::ui::widgets::albumgrid::Place;
        if self.u.grid.center {
            self.u.grid.place = Place::Center;
            self.u.pane = Pane::Grid;
        }
    }

    /// Sort by (the menu): the rows' order.
    pub(super) fn manager_set_sort(&mut self, i: u8) {
        let Some(&sort) = Sort::ALL.get(usize::from(i)) else {
            return;
        };
        if self.u.plman.sort == sort {
            return;
        }
        self.u.plman.sort = sort;
        self.fx.save_state = true;
        self.manager_reveal_active();
        self.dirty_manager();
    }

    /// The docked pane's splitter dragged to `x` (its left edge).
    pub(super) fn dock_split_move(&mut self, gfx: &Gfx, x: i32) {
        let w = self.f.w;
        let v = match self.u.layout {
            LayoutKind::Classic => layout_a::dock_from_drag(w, x, &self.u.a_state()),
            LayoutKind::Advanced => layout_b::dock_from_drag(w, x, &self.u.b_state()),
            LayoutKind::Custom => return,
        };
        if std::mem::replace(&mut self.u.plman.width, v) != v {
            self.relayout(gfx);
            self.fx.art = true;
            self.redraw_all();
        }
    }

    // ----- the search box ---------------------------------------------------

    /// Typing in the search box narrows the rows.
    pub fn manager_search_changed(&mut self, text: &str) {
        if self.u.plman.search == text {
            return;
        }
        self.u.plman.search = text.to_string();
        self.u.plman.scroll = 0;
        self.u.plman.update(&self.m);
        self.dirty_manager();
    }

    /// Esc in the search box: an empty box gives the focus to the rows
    /// (`false`), else the text goes (`true`; the window empties the EDIT).
    pub fn manager_search_clear(&mut self) -> bool {
        if self.u.plman.search.is_empty() {
            self.focus_manager();
            return false;
        }
        self.manager_search_changed("");
        self.manager_reveal_active();
        true
    }

    /// Enter / Down in the search box: the rows take the keyboard, the first
    /// row shown becomes the active playlist unless the active one shows.
    pub fn manager_search_commit(&mut self, gfx: &Gfx) {
        self.focus_manager();
        self.u.plman.update(&self.m);
        if self.u.plman.row_of(self.m.active).is_none() {
            if let Some(&pl) = self.u.plman.order.first() {
                self.manager_select(gfx, pl);
            }
        }
    }

    /// The search box takes the keyboard (a click on its frame, Tab).
    pub(super) fn focus_manager_search(&mut self) {
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
            self.dirty_tree();
        }
        self.leave_filter_search();
        self.set_pane(Pane::Manager);
        self.u.plman.search_focused = true;
        self.fx.plman_search_focus = Some(true);
        self.dirty_manager();
    }

    /// The search box EDIT got or lost the keyboard focus (the window says so).
    pub fn manager_search_focus_changed(&mut self, focused: bool) {
        if focused {
            if self.u.search_focused {
                self.u.search_focused = false;
                self.dirty_tree();
            }
            self.set_pane(Pane::Manager);
        }
        if self.u.plman.search_focused != focused {
            self.u.plman.search_focused = focused;
            self.dirty_manager();
        }
    }

    /// The search box gives up the keyboard focus.
    pub(super) fn leave_manager_search(&mut self) {
        if self.u.plman.search_focused {
            self.u.plman.search_focused = false;
            self.fx.plman_search_focus = Some(false);
            self.dirty_manager();
        }
    }

    /// Tab in the search box: the rows take the keyboard; Shift+Tab: the focus
    /// goes back past the manager.
    pub fn manager_search_tab(&mut self, back: bool) {
        if back {
            self.cycle_focus(true);
        } else {
            self.focus_manager();
        }
    }

    // ----- state.toml -------------------------------------------------------

    /// `[playlist_manager]` and `[view] playlist_manager` of `state.toml`.
    pub fn apply_manager_state(&mut self, st: &PlaylistManagerState, docked: bool) {
        let g = &mut self.u.plman;
        g.sort = st.sort.as_deref().and_then(Sort::parse).unwrap_or_default();
        g.width = st.width.map_or(layout::m::DOCK_DEFAULT, |w| {
            w.clamp(layout::m::DOCK_MIN, layout::m::DOCK_MAX)
        });
        g.docked = docked;
    }

    /// `[playlist_manager]` for `state.toml` (the defaults are left out).
    pub fn manager_state_out(&self) -> PlaylistManagerState {
        let g = &self.u.plman;
        PlaylistManagerState {
            sort: (g.sort != Sort::default()).then(|| g.sort.key().to_string()),
            width: (g.width != layout::m::DOCK_DEFAULT).then_some(g.width),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::state::State;
    use crate::sys::com::ComGuard;
    use crate::ui::layout_c::{Density, Spec};
    use crate::ui::theme::{SystemTheme, ThemeMode};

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

    /// The demo (Default 46 tracks playing, Late Night 17, Jazz 8, New
    /// Playlist empty) in `layout`, the manager docked unless custom.
    fn controller(gfx: &Gfx, layout: LayoutKind) -> Controller {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.u.layout = layout;
        c.layout(gfx, 1280, 769);
        if layout != LayoutKind::Custom {
            c.exec(gfx, Cmd::PlaylistManager);
        }
        c.take_effects();
        c
    }

    fn names(c: &Controller) -> Vec<String> {
        c.m.playlists.iter().map(|p| p.name.clone()).collect()
    }

    /// The middle of playlist `pl`'s row.
    fn row(c: &Controller, pl: usize) -> (i32, i32) {
        let r = c.manager_rects().expect("shows");
        let k = c.u.plman.row_of(pl).expect("row");
        let rr = r.row_rect(k, c.u.plman.scroll);
        (rr.x + rr.w / 2, rr.y + rr.h / 2)
    }

    fn click(c: &mut Controller, gfx: &Gfx, (x, y): (i32, i32), mods: Mods, double: bool) {
        c.mouse_move(gfx, x, y, mods);
        c.mouse_down(gfx, MouseButton::Left, x, y, mods, double);
        c.mouse_up(gfx, MouseButton::Left, x, y, mods);
    }

    fn drag(c: &mut Controller, gfx: &Gfx, from: (i32, i32), to: (i32, i32), mods: Mods) {
        c.mouse_move(gfx, from.0, from.1, Mods::NONE);
        c.mouse_down(gfx, MouseButton::Left, from.0, from.1, Mods::NONE, false);
        c.mouse_move(gfx, from.0 + 10, from.1 + 10, mods);
        c.mouse_move(gfx, to.0, to.1, mods);
        c.mouse_up(gfx, MouseButton::Left, to.0, to.1, mods);
    }

    fn key(c: &mut Controller, gfx: &Gfx, vk: u32, mods: Mods) {
        c.key_down(gfx, vk, mods, false);
    }

    fn menu_items(c: &Controller) -> Vec<(Cmd, bool)> {
        c.menu
            .as_ref()
            .map(|om| {
                om.stack.levels[0]
                    .menu
                    .items
                    .iter()
                    .filter_map(|i| match i.action {
                        menu::Action::Cmd(cmd) => Some((cmd, i.enabled)),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn hidden_by_default_and_the_view_toggle_docks_it() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for layout in [LayoutKind::Classic, LayoutKind::Advanced] {
            let m = Model::demo(PlayStatus::Playing);
            let u = UiState::new(ThemeMode::Light, SystemTheme::default());
            let mut c = Controller::new(m, u);
            c.u.layout = layout;
            c.layout(&gfx, 1280, 769);
            // Off: no pane, the playlist where it always was.
            assert!(c.f.manager().is_none() && c.f.dock_split().is_none());
            let rows = c.f.rows;
            c.exec(&gfx, Cmd::PlaylistManager);
            let fx = c.take_effects();
            assert!(fx.save_state && fx.relayout);
            let area = c.f.manager().expect("docked");
            let want = if layout == LayoutKind::Classic {
                218
            } else {
                220
            };
            assert_eq!(area.w, want, "{layout:?}");
            assert!(c.f.rows.w < rows.w && c.f.rows.x > rows.x);
            let menu = menus::menubar(2, &c.menu_env());
            let item = menu
                .items
                .iter()
                .find(|i| i.action == menu::Action::Cmd(Cmd::PlaylistManager))
                .expect("View › Playlist manager");
            assert!(item.enabled && item.check == menu::Check::Checked);
            assert_eq!(item.shortcut, "Ctrl+M");
            // Ctrl+M takes it away again.
            key(&mut c, &gfx, 0x4D, CTRL);
            assert!(c.f.manager().is_none());
            assert_eq!(c.f.rows, rows);
        }
        // The custom layout: greyed out, checked while its panel shows.
        let mut c = controller(&gfx, LayoutKind::Custom);
        c.exec(&gfx, Cmd::PlaylistManager);
        assert!(!c.u.plman.docked && c.f.manager().is_none());
        let find = |c: &Controller| {
            menus::menubar(2, &c.menu_env())
                .items
                .into_iter()
                .find(|i| i.action == menu::Action::Cmd(Cmd::PlaylistManager))
                .map(|i| (i.enabled, i.check == menu::Check::Checked))
        };
        assert_eq!(find(&c), Some((false, false)));
        c.apply_custom_layout(
            &gfx,
            Spec {
                left: [Some(Panel::PlaylistManager), Some(Panel::Library)],
                right: [Some(Panel::Art), None],
                density: Density::Detailed,
            },
        );
        assert!(c.f.manager().is_some());
        assert_eq!(find(&c), Some((false, true)));
    }

    #[test]
    fn rows_show_every_playlist_with_counts_and_marks() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let c = controller(&gfx, LayoutKind::Advanced);
        let g = &c.u.plman;
        assert_eq!(g.order, [0, 1, 2, 3]);
        let tracks: Vec<usize> = g.stats.iter().map(|s| s.tracks).collect();
        let want: Vec<usize> = c.m.playlists.iter().map(|p| p.len()).collect();
        assert_eq!(tracks, want);
        let ms: u64 = c.m.playlists[1]
            .items
            .iter()
            .filter_map(|id| c.m.track(*id))
            .map(|t| t.duration_ms)
            .sum();
        assert!(ms > 0);
        assert_eq!(g.stats[1].ms, ms);
        assert_eq!(pm::playing(&c.m), Some((0, false)));
        // A new autoplaylist shows with the others.
        let mut c = c;
        c.create_autoplaylist(&gfx, "", "rating GREATER 3", "");
        c.take_effects();
        assert_eq!(c.u.plman.order.len(), 5);
        assert!(c.m.playlists[c.m.active].is_read_only());
    }

    #[test]
    fn clicks_activate_and_double_click_plays() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Classic);
        let at = row(&c, 2);
        click(&mut c, &gfx, at, Mods::NONE, false);
        assert_eq!((c.m.active, c.u.pane), (2, Pane::Manager));
        c.exec(&gfx, Cmd::Stop);
        let at = row(&c, 1);
        c.mouse_down(&gfx, MouseButton::Left, at.0, at.1, Mods::NONE, false);
        c.mouse_up(&gfx, MouseButton::Left, at.0, at.1, Mods::NONE);
        c.mouse_down(&gfx, MouseButton::Left, at.0, at.1, Mods::NONE, true);
        c.mouse_up(&gfx, MouseButton::Left, at.0, at.1, Mods::NONE);
        assert_eq!(c.m.status, PlayStatus::Playing);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.playlist), Some(1));
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(0));
        assert_eq!(pm::playing(&c.m), Some((1, false)));
        // A double click below the rows makes a new playlist.
        let r = c.manager_rects().expect("shows");
        let (x, y) = (r.body.x + 20, r.body.bottom() - 4);
        click(&mut c, &gfx, (x, y), Mods::NONE, true);
        assert_eq!(c.m.playlists.len(), 5);
        assert_eq!(c.m.active, 4);
    }

    #[test]
    fn keys_move_find_rename_and_delete() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        let at = row(&c, 0);
        click(&mut c, &gfx, at, Mods::NONE, false);
        key(&mut c, &gfx, VK_DOWN, Mods::NONE);
        assert_eq!(c.m.active, 1);
        key(&mut c, &gfx, VK_END, Mods::NONE);
        assert_eq!(c.m.active, 3);
        key(&mut c, &gfx, VK_UP, Mods::NONE);
        assert_eq!(c.m.active, 2);
        key(&mut c, &gfx, VK_HOME, Mods::NONE);
        assert_eq!(c.m.active, 0);
        key(&mut c, &gfx, VK_NEXT, Mods::NONE);
        assert_eq!(c.m.active, 3);
        // Type-to-find by name.
        c.char(&gfx, 'j');
        assert_eq!(c.m.playlists[c.m.active].name, "Jazz");
        // Enter plays it.
        key(&mut c, &gfx, VK_RETURN, Mods::NONE);
        assert_eq!(c.m.now.as_ref().and_then(|n| n.playlist), Some(c.m.active));
        // F2: the box over the row's name, the name chosen on Enter.
        key(&mut c, &gfx, VK_F2, Mods::NONE);
        let fx = c.take_effects();
        let Some(InlineEdit::Show { rect, text }) = fx.inline_edit else {
            panic!("no rename box");
        };
        assert_eq!(text, "Jazz");
        let area = c.f.manager().expect("shows");
        assert!(area.contains(rect.x, rect.y) && rect.right() <= area.right());
        assert_eq!(c.u.plman.renaming, Some(c.m.active));
        assert!(c.u.rename_rect.is_none(), "the tab strip is left alone");
        c.end_rename(&gfx, Some(" Bebop ".into()));
        assert_eq!(c.m.playlists[c.m.active].name, "Bebop");
        assert_eq!(c.u.plman.renaming, None);
        // The context menu's Rename does the same; Esc cancels.
        c.exec_from(&gfx, MenuSource::Manager, Cmd::RenamePlaylist);
        assert_eq!(c.u.plman.renaming, Some(c.m.active));
        c.end_rename(&gfx, None);
        assert_eq!(c.m.playlists[c.m.active].name, "Bebop");
        // Delete closes it (as the tab's Close: no question asked).
        let n = c.m.playlists.len();
        key(&mut c, &gfx, 0x2E, Mods::NONE);
        assert_eq!(c.m.playlists.len(), n - 1);
        assert!(!names(&c).contains(&"Bebop".to_string()));
        // Ctrl+N: a new playlist.
        key(&mut c, &gfx, 0x4E, CTRL);
        assert_eq!(c.m.playlists.len(), n);
        assert_eq!(c.m.active, n - 1);
        assert_eq!(c.u.pane, Pane::Manager);
    }

    #[test]
    fn the_menu_follows_the_row() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        // An empty playlist: no Play, no Edit query….
        let (x, y) = row(&c, 3);
        c.mouse_down(&gfx, MouseButton::Right, x, y, Mods::NONE, false);
        c.mouse_up(&gfx, MouseButton::Right, x, y, Mods::NONE);
        assert_eq!(c.m.active, 3);
        assert_eq!(c.menu.as_ref().map(|m| m.source), Some(MenuSource::Manager));
        let items = menu_items(&c);
        let state = |cmd: Cmd| items.iter().find(|(c, _)| *c == cmd).map(|(_, e)| *e);
        assert_eq!(state(Cmd::ManagerPlay), Some(false));
        assert_eq!(state(Cmd::EditAutoplaylist), Some(false));
        for cmd in [
            Cmd::NewPlaylist,
            Cmd::NewAutoplaylist,
            Cmd::RenamePlaylist,
            Cmd::DuplicatePlaylist,
            Cmd::ClosePlaylist,
            Cmd::LoadPlaylist,
            Cmd::SavePlaylistAs,
        ] {
            assert_eq!(state(cmd), Some(true), "{cmd:?}");
        }
        c.close_menu();
        // An autoplaylist: Edit query… opens the window on it.
        c.create_autoplaylist(&gfx, "", "rating GREATER 3", "title");
        c.take_effects();
        let auto = c.m.active;
        let (x, y) = row(&c, auto);
        c.mouse_down(&gfx, MouseButton::Right, x, y, Mods::NONE, false);
        c.mouse_up(&gfx, MouseButton::Right, x, y, Mods::NONE);
        let items = menu_items(&c);
        assert!(items.contains(&(Cmd::EditAutoplaylist, true)));
        c.close_menu();
        c.exec_from(&gfx, MenuSource::Manager, Cmd::EditAutoplaylist);
        assert!(c.take_effects().platform.contains(&Cmd::EditAutoplaylist));
        let id = c.m.playlists[auto].file_id;
        c.edit_autoplaylist(id, "genre IS jazz", "");
        let fx = c.take_effects();
        assert_eq!(
            fx.auto_refresh,
            [(id, "genre IS jazz".into(), String::new())]
        );
        assert!(matches!(
            &c.m.playlists[auto].kind,
            crate::playlist::model::Kind::Auto { query, .. } if query == "genre IS jazz"
        ));
        // Duplicate: the copy next to it, then Sort by name.
        c.exec_from(&gfx, MenuSource::Manager, Cmd::DuplicatePlaylist);
        assert_eq!(c.m.playlists.len(), 6);
        c.exec_from(&gfx, MenuSource::Manager, Cmd::ManagerSort(1));
        c.take_effects();
        assert_eq!(c.u.plman.sort, Sort::Name);
        let shown: Vec<String> =
            c.u.plman
                .order
                .iter()
                .map(|&i| crate::util::text::fold(&c.m.playlists[i].name))
                .collect();
        let mut sorted = shown.clone();
        sorted.sort_by(|a, b| crate::util::text::natural_cmp(a, b));
        assert_eq!(shown, sorted);
        // The tabs keep their order.
        assert_eq!(c.m.playlists[0].name, "Default");
    }

    #[test]
    fn dragging_a_row_moves_the_tab() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        let before = names(&c);
        let (from, to) = (row(&c, 0), row(&c, 2));
        drag(&mut c, &gfx, from, to, Mods::NONE);
        assert_eq!(
            names(&c),
            [&before[1], &before[2], &before[0], &before[3]].map(|s| s.to_string())
        );
        assert_eq!(c.m.active, 2, "the dragged playlist stays active");
        // The tabs moved too: the strip is the playlists' order.
        assert_eq!(c.f.tabs.len(), 4);
        // And back up.
        let (from, to) = (row(&c, 2), row(&c, 0));
        drag(&mut c, &gfx, from, to, Mods::NONE);
        assert_eq!(names(&c), before);
        // Another order: a drag moves nothing.
        c.exec(&gfx, Cmd::ManagerSort(2));
        let (from, to) = (row(&c, 3), row(&c, 0));
        drag(&mut c, &gfx, from, to, Mods::NONE);
        assert_eq!(names(&c), before);
        // Tab order changed by its strip shows in manual order.
        c.exec(&gfx, Cmd::ManagerSort(0));
        c.move_playlist(&gfx, 3, 0);
        c.take_effects();
        assert_eq!(c.u.plman.order, [0, 1, 2, 3]);
        assert_eq!(c.m.playlists[0].name, before[3]);
    }

    #[test]
    fn tracks_dropped_onto_a_row() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Classic);
        c.m.active = 0;
        c.layout(&gfx, 1280, 769);
        let jazz = 2;
        let len = |c: &Controller, pl: usize| c.m.playlists[pl].len();
        let (n0, nj) = (len(&c, 0), len(&c, jazz));
        // Three rows selected in Default, dragged onto Jazz's row.
        let first = c.row_rect(0).expect("row 0");
        let pick = |c: &mut Controller, i: usize, mods: Mods| {
            let r = c.row_rect(i).expect("row");
            c.mouse_down(&gfx, MouseButton::Left, r.x + 300, r.y + 5, mods, false);
            c.mouse_up(&gfx, MouseButton::Left, r.x + 300, r.y + 5, mods);
        };
        pick(&mut c, 0, Mods::NONE);
        pick(&mut c, 2, SHIFT);
        let ids: Vec<u32> = c.m.playlists[0].items[..3].to_vec();
        let target = row(&c, jazz);
        let from = (first.x + 300, first.y + 5);
        c.mouse_down(&gfx, MouseButton::Left, from.0, from.1, Mods::NONE, false);
        c.mouse_move(&gfx, from.0 + 10, from.1 + 10, Mods::NONE);
        c.mouse_move(&gfx, target.0, target.1, Mods::NONE);
        // The row is the drop target; the list shows no insertion line.
        assert_eq!(c.u.plman.drop, Some(jazz));
        assert_eq!(c.u.insert_mark, None);
        c.mouse_up(&gfx, MouseButton::Left, target.0, target.1, Mods::NONE);
        assert_eq!(c.u.plman.drop, None);
        assert_eq!(len(&c, jazz), nj + 3);
        assert_eq!(c.m.playlists[jazz].items[nj..], ids[..]);
        assert_eq!(len(&c, 0), n0, "copied");
        assert_eq!(c.m.active, 0, "the source stays active");
        // Shift moves them.
        c.mouse_down(&gfx, MouseButton::Left, from.0, from.1, Mods::NONE, false);
        c.mouse_move(&gfx, from.0 + 10, from.1 + 10, SHIFT);
        c.mouse_move(&gfx, target.0, target.1, SHIFT);
        c.mouse_up(&gfx, MouseButton::Left, target.0, target.1, SHIFT);
        assert_eq!(len(&c, jazz), nj + 6);
        assert_eq!(len(&c, 0), n0 - 3, "moved");
        // Not onto its own row, nor onto an autoplaylist.
        let own = row(&c, 0);
        assert_eq!(c.manager_drop_target(own.0, own.1), None);
        c.create_autoplaylist(&gfx, "", "rating GREATER 3", "");
        c.m.active = 0;
        c.layout(&gfx, 1280, 769);
        c.take_effects();
        let auto =
            c.m.playlists
                .iter()
                .position(|p| p.is_read_only())
                .expect("auto");
        let at = row(&c, auto);
        assert_eq!(c.manager_drop_target(at.0, at.1), None);
        assert_eq!(c.manager_drop_target(target.0, target.1), Some(jazz));
    }

    #[test]
    fn library_tree_rows_dropped_onto_a_row() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        let tree = c.f.tree().expect("tree");
        let x = tree.x + 60;
        let y = (tree.y..tree.bottom())
            .find(|&y| matches!(hit_test(&c.m, &c.u, &c.f, x, y), Hit::Tree(_)))
            .expect("a tree row");
        let target = row(&c, 3);
        assert_eq!(c.m.playlists[3].len(), 0);
        drag(&mut c, &gfx, (x, y), target, Mods::NONE);
        assert!(!c.m.playlists[3].is_empty());
        assert_eq!(c.u.plman.drop, None);
        assert!(c.u.message.is_some());
        // A plain click still only selects in the tree.
        let n = c.m.playlists[3].len();
        click(&mut c, &gfx, (x, y), Mods::NONE, false);
        assert_eq!(c.m.playlists[3].len(), n);
        assert_eq!(c.u.pane, Pane::Tree);
    }

    #[test]
    fn the_search_box_narrows_the_rows() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        let r = c.manager_rects().expect("shows");
        let (sx, sy) = (r.search.frame.x + 30, r.search.frame.y + 5);
        click(&mut c, &gfx, (sx, sy), Mods::NONE, false);
        assert!(c.u.plman.search_focused);
        assert_eq!(c.take_effects().plman_search_focus, Some(true));
        c.manager_search_changed("NIGHT");
        assert_eq!(c.u.plman.order, [1]);
        // Enter: the rows take the keyboard, the row shown becomes active.
        c.manager_search_commit(&gfx);
        assert_eq!((c.m.active, c.u.pane), (1, Pane::Manager));
        assert!(!c.u.plman.search_focused);
        // Esc in the box clears it, then gives the focus to the rows.
        c.manager_search_focus_changed(true);
        assert!(c.manager_search_clear());
        assert_eq!(c.u.plman.order, [0, 1, 2, 3]);
        assert!(!c.manager_search_clear());
        assert!(!c.u.plman.search_focused);
        // Nothing matches: no rows, keys do nothing.
        c.manager_search_changed("zzz");
        assert!(c.u.plman.order.is_empty());
        key(&mut c, &gfx, VK_DOWN, Mods::NONE);
        assert_eq!(c.m.active, 1);
    }

    #[test]
    fn focus_and_tab_order() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        // Tab goes round to the search box, then the rows.
        let mut seen = Vec::new();
        for _ in 0..20 {
            key(&mut c, &gfx, VK_TAB, Mods::NONE);
            if c.u.plman.search_focused {
                seen.push("search");
            } else if c.u.pane == Pane::Manager {
                seen.push("rows");
                break;
            }
        }
        assert_eq!(seen, ["search", "rows"]);
        // Shift+Tab back into the search box.
        key(&mut c, &gfx, VK_TAB, SHIFT);
        assert!(c.u.plman.search_focused);
        // Hidden: the list has the keyboard.
        let at = row(&c, 1);
        click(&mut c, &gfx, at, Mods::NONE, false);
        assert_eq!(c.u.pane, Pane::Manager);
        c.exec(&gfx, Cmd::PlaylistManager);
        assert_eq!(c.u.pane, Pane::List);
        // Switching to the custom layout without the panel: the same.
        c.exec(&gfx, Cmd::PlaylistManager);
        let at = row(&c, 1);
        click(&mut c, &gfx, at, Mods::NONE, false);
        c.exec(&gfx, Cmd::LayoutCustom);
        assert!(c.f.manager().is_none());
        assert_eq!(c.u.pane, Pane::List);
        // Back in B it is docked again.
        c.exec(&gfx, Cmd::LayoutAdvanced);
        assert!(c.f.manager().is_some());
    }

    #[test]
    fn the_dock_splitter_drags() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        for layout in [LayoutKind::Classic, LayoutKind::Advanced] {
            let mut c = controller(&gfx, layout);
            let ds = c.f.dock_split().expect("splitter");
            let (x, y) = (ds.x + 1, ds.y + 100);
            assert_eq!(hit_test(&c.m, &c.u, &c.f, x, y), Hit::DockSplit);
            c.mouse_move(&gfx, x, y, Mods::NONE);
            assert_eq!(c.take_effects().cursor, Some(CursorKind::SizeWE));
            c.mouse_down(&gfx, MouseButton::Left, x, y, Mods::NONE, false);
            c.mouse_move(&gfx, x + 60, y, Mods::NONE);
            c.mouse_up(&gfx, MouseButton::Left, x + 60, y, Mods::NONE);
            assert_eq!(c.u.plman.width, 280, "{layout:?}");
            assert!(c.take_effects().save_state);
            // Not past its largest width.
            c.mouse_down(&gfx, MouseButton::Left, x + 60, y, Mods::NONE, false);
            c.mouse_move(&gfx, x + 900, y, Mods::NONE);
            c.mouse_up(&gfx, MouseButton::Left, x + 900, y, Mods::NONE);
            // A: its largest width; B: what the library, the right pane and
            // the playlist's least width leave (1280 − 12 − 240 − 300 − 400).
            let most = if layout == LayoutKind::Classic {
                layout::m::DOCK_MAX
            } else {
                328
            };
            assert_eq!(c.u.plman.width, most, "{layout:?}");
        }
    }

    #[test]
    fn wheel_and_scrollbar_scroll_whole_rows() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        for i in 0..20 {
            c.new_playlist(&gfx, &format!("List {i}"), Vec::new());
        }
        c.take_effects();
        let r = c.manager_rects().expect("shows");
        assert!(r.scrollbar.w > 0);
        // The new active playlist (the last) was scrolled into view.
        assert_eq!(c.u.plman.scroll, r.max_scroll());
        let (x, y) = (r.body.x + 20, r.body.y + 20);
        c.wheel(&gfx, 120, x, y, Mods::NONE);
        assert_eq!(c.u.plman.scroll, r.max_scroll() - r.row_h);
        c.wheel(&gfx, 40, x, y, Mods::NONE);
        assert_eq!(
            c.u.plman.scroll,
            r.max_scroll() - r.row_h,
            "a third of a notch waits"
        );
        // Keys keep the active row in view.
        for _ in 0..30 {
            c.wheel(&gfx, 120, x, y, Mods::NONE);
        }
        assert_eq!(c.u.plman.scroll, 0);
        let at = row(&c, 0);
        click(&mut c, &gfx, at, Mods::NONE, false);
        assert_eq!(c.m.active, 0);
        key(&mut c, &gfx, VK_END, Mods::NONE);
        assert_eq!(c.u.plman.scroll, r.max_scroll());
        key(&mut c, &gfx, VK_HOME, Mods::NONE);
        assert_eq!(c.u.plman.scroll, 0);
        // Thumb drag to the bottom.
        let t = r.thumb(0, c.u.scale).expect("thumb");
        c.mouse_down(&gfx, MouseButton::Left, t.x + 1, t.y + 2, Mods::NONE, false);
        assert!(c.u.plman.thumb_drag);
        c.mouse_move(&gfx, t.x + 1, r.scrollbar.bottom() + 50, Mods::NONE);
        c.mouse_up(
            &gfx,
            MouseButton::Left,
            t.x + 1,
            r.scrollbar.bottom() + 50,
            Mods::NONE,
        );
        assert_eq!(c.u.plman.scroll, r.max_scroll());
        assert!(!c.u.plman.thumb_drag);
    }

    #[test]
    fn sort_width_and_view_persist() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        // The defaults are left out.
        let c = Controller::new(
            Model::demo(PlayStatus::Playing),
            UiState::new(ThemeMode::Light, SystemTheme::default()),
        );
        let st = c.state_out(&State::default());
        assert!(!st.view.playlist_manager);
        assert_eq!(st.playlist_manager, PlaylistManagerState::default());
        let mut c = controller(&gfx, LayoutKind::Classic);
        c.exec(&gfx, Cmd::ManagerSort(3));
        c.u.plman.width = 300;
        let st = c.state_out(&State::default());
        assert!(st.view.playlist_manager);
        assert_eq!(st.playlist_manager.sort.as_deref(), Some("created"));
        assert_eq!(st.playlist_manager.width, Some(300));
        let mut d = Controller::new(
            Model::demo(PlayStatus::Playing),
            UiState::new(ThemeMode::Light, SystemTheme::default()),
        );
        d.apply_state(&st);
        d.layout(&gfx, 1280, 769);
        assert!(d.u.plman.docked && d.f.manager().is_some());
        assert_eq!((d.u.plman.sort, d.u.plman.width), (Sort::Created, 300));
        // Out of range widths are brought in.
        let mut e = d;
        e.apply_manager_state(
            &PlaylistManagerState {
                sort: Some("bogus".into()),
                width: Some(5),
            },
            false,
        );
        assert_eq!(
            (e.u.plman.sort, e.u.plman.width),
            (Sort::Manual, layout::m::DOCK_MIN)
        );
        assert!(!e.u.plman.docked);
    }

    #[test]
    fn hover_marks_one_row() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx, LayoutKind::Advanced);
        let (x, y) = row(&c, 2);
        c.mouse_move(&gfx, x, y, Mods::NONE);
        assert_eq!(c.u.hover, Hit::Manager(Part::Row(2)));
        let fx = c.take_effects();
        let row_r = c.manager_hit_rect(Part::Row(2)).expect("row");
        assert!(fx.dirty.iter().any(|d| d.contains(row_r.x, row_r.y)));
    }
}
