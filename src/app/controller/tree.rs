//! Layout B library pane (§7.5 "Ağaç (B)"): tree clicks, keys and wheel, the
//! search filter, the tree and search box context menus, the tree view, and the
//! node actions (Library Selection, send/add to the current playlist, new
//! playlist, play).

use super::library::SendMode;
use super::*;
use crate::library::track::TrackInfo;
use crate::library::tree::{Entry, Nav, Pick, View};
use crate::ui::widgets::tree as tree_widget;

/// Name of the playlist the tree fills on Enter / double click, in English. A
/// new one is named in the interface language ([`library_selection_name`]).
pub const LIBRARY_SELECTION: &str = "Library Selection";

/// Name of a new "Library Selection" playlist, in the interface language (§18).
pub fn library_selection_name() -> &'static str {
    crate::t!("playlist.library_selection")
}

/// True for the "Library Selection" playlist's name in any interface language:
/// it may have been made before a language change.
fn is_library_selection(name: &str) -> bool {
    name == LIBRARY_SELECTION
        || [crate::i18n::Lang::En, crate::i18n::Lang::Tr]
            .iter()
            .any(|&l| crate::i18n::text_in(l, "playlist.library_selection") == name)
}

/// What to do with a node's tracks once they are known.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TreeAction {
    /// Enter / double click on a leaf: the "Library Selection" playlist, made active.
    Selection,
    Send,
    Add,
    New,
    Play,
    /// Custom command N (Faz 30) for the node's tracks.
    Command(u16),
    /// Quick tag preset N (Faz 45) for the node's tracks.
    QuickTag(u8),
    /// Dropped onto the playlist manager's row of the playlist with this id
    /// (Faz 40): added at its end.
    AddTo(u32),
}

/// A node action waiting for the library's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct TreePending {
    pub seq: u64,
    pub action: TreeAction,
    /// Name for a new playlist (the node's label).
    pub label: String,
}

/// Library order: album artist, album, disc, track, path, subsong.
pub fn library_order(a: &TrackInfo, b: &TrackInfo) -> std::cmp::Ordering {
    use crate::util::text::natural_cmp;
    let artist = |t: &TrackInfo| {
        if t.album_artist.trim().is_empty() {
            t.artist.to_lowercase()
        } else {
            t.album_artist.to_lowercase()
        }
    };
    natural_cmp(&artist(a), &artist(b))
        .then_with(|| natural_cmp(&a.album.to_lowercase(), &b.album.to_lowercase()))
        .then(a.disc_no.cmp(&b.disc_no))
        .then(a.track_no.cmp(&b.track_no))
        .then_with(|| natural_cmp(&a.path.to_lowercase(), &b.path.to_lowercase()))
        .then(a.subsong.cmp(&b.subsong))
}

impl Controller {
    fn tree_area(&self) -> Option<Rect> {
        self.f.tree()
    }

    pub(super) fn dirty_tree(&mut self) {
        if let Some(r) = self.tree_area() {
            self.dirty(r);
        }
    }

    fn dirty_search(&mut self) {
        if let Some(r) = self.f.search() {
            self.dirty(r);
        }
    }

    fn tree_max_scroll(&self) -> i32 {
        let Some(r) = self.tree_area() else {
            return 0;
        };
        (tree_widget::content_height(&self.u.tree, self.u.scale) - r.h).max(0)
    }

    pub(super) fn set_tree_scroll(&mut self, y: i32) {
        let v = y.clamp(0, self.tree_max_scroll());
        if v != self.u.tree_scroll {
            self.u.tree_scroll = v;
            self.dirty_tree();
        }
    }

    /// Keeps the tree scroll inside its range (after a relayout or new rows).
    pub(super) fn clamp_tree_scroll(&mut self) {
        let y = self.u.tree_scroll;
        self.set_tree_scroll(y);
    }

    /// Scrolls the selected row into view.
    fn tree_reveal_selection(&mut self) {
        let (Some(r), Some(i)) = (self.tree_area(), self.u.tree.selected_row()) else {
            return;
        };
        let rh = px(tree_widget::ROW_H, self.u.scale);
        let top = i as i32 * rh;
        let cur = self.u.tree_scroll;
        if top < cur {
            self.set_tree_scroll(top);
        } else if top + rh > cur + r.h {
            self.set_tree_scroll(top + rh - r.h);
        }
    }

    /// The tree takes the keyboard focus (from the search box or another pane).
    pub fn focus_tree(&mut self) {
        self.set_pane(Pane::Tree);
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
            self.dirty_search();
        }
        if self.u.tree.selected_row().is_none() && self.u.tree.row_count() > 0 {
            self.u.tree.select_row(0);
        }
        self.dirty_tree();
    }

    /// The search box EDIT gained or lost the keyboard focus.
    pub fn search_focus_changed(&mut self, focused: bool) {
        if self.u.search_focused != focused {
            self.u.search_focused = focused;
            if focused {
                self.set_pane(Pane::Tree);
            }
            self.dirty_search();
            self.dirty_tree();
        }
    }

    /// Left press in the library pane.
    pub(super) fn tree_down(&mut self, gfx: &Gfx, h: Hit, double: bool) {
        match h {
            Hit::Search => {
                self.set_pane(Pane::Tree);
                self.fx.search_focus = Some(true);
                self.u.search_focused = true;
                self.dirty_search();
                self.dirty_tree();
            }
            Hit::TreeArrow(i) => {
                self.focus_tree();
                if self.u.tree.toggle_row(i) {
                    self.clamp_tree_scroll();
                    self.dirty_tree();
                }
            }
            Hit::Tree(i) => {
                self.focus_tree();
                if self.u.tree.select_row(i) {
                    self.dirty_tree();
                }
                if double {
                    if self.u.tree.row_is_leaf(i) {
                        self.tree_activate(gfx);
                    } else if self.u.tree.toggle_row(i) {
                        self.clamp_tree_scroll();
                        self.dirty_tree();
                    }
                }
            }
            Hit::TreeEmpty => self.focus_tree(),
            _ => {}
        }
    }

    /// Right press: the row under the mouse becomes the selection.
    pub(super) fn tree_right_down(&mut self, h: Hit) {
        match h {
            Hit::Tree(i) | Hit::TreeArrow(i) => {
                self.focus_tree();
                if self.u.tree.select_row(i) {
                    self.dirty_tree();
                }
            }
            Hit::TreeEmpty => self.focus_tree(),
            _ => {}
        }
    }

    pub(super) fn tree_wheel(&mut self, delta: i32) {
        let rh = px(tree_widget::ROW_H, self.u.scale);
        let step = if self.wheel_lines == u32::MAX {
            self.tree_area().map_or(rh, |r| (r.h - rh).max(rh))
        } else {
            self.wheel_lines as i32 * rh
        };
        let y = self.u.tree_scroll - delta * step / 120;
        self.set_tree_scroll(y);
    }

    /// Keys while the tree has the focus; returns whether the key was used.
    pub(super) fn tree_key(&mut self, gfx: &Gfx, vk: u32, mods: Mods) -> bool {
        if mods.ctrl || mods.alt {
            return false;
        }
        let page = self
            .tree_area()
            .map(|r| (r.h / px(tree_widget::ROW_H, self.u.scale).max(1)).max(1) as usize)
            .unwrap_or(1);
        let nav = match vk {
            VK_UP => Nav::Up,
            VK_DOWN => Nav::Down,
            VK_PRIOR => Nav::PageUp,
            VK_NEXT => Nav::PageDown,
            VK_HOME => Nav::Home,
            VK_END => Nav::End,
            VK_LEFT => Nav::Left,
            VK_RIGHT => Nav::Right,
            VK_RETURN => {
                self.tree_activate(gfx);
                return true;
            }
            _ => return false,
        };
        self.u.tree.key_nav(nav, page);
        self.clamp_tree_scroll();
        self.tree_reveal_selection();
        self.dirty_tree();
        true
    }

    /// Enter / double click: leaves of the library fill "Library Selection";
    /// the radio branch opens the Radio browser (Browse…).
    fn tree_activate(&mut self, gfx: &Gfx) {
        match self.u.tree.selected_pick() {
            Some(Pick::Browse) => self.exec(gfx, Cmd::RadioBrowser),
            Some(Pick::Station(uuid)) => {
                let fav = self.radio_favs.iter().find(|s| s.uuid == uuid).cloned();
                if let Some(s) = fav {
                    self.play_station(gfx, &s);
                }
            }
            Some(Pick::Radio) | None => {}
            Some(_) => self.tree_action(gfx, TreeAction::Selection),
        }
    }

    /// The tree context menu (§7.5).
    pub(super) fn tree_context_menu(&mut self, gfx: &Gfx, x: i32, y: i32, keyboard: bool) {
        let library = matches!(
            self.u.tree.selected_pick(),
            Some(Pick::All) | Some(Pick::Group(..))
        );
        let menu = self.with_custom_commands(
            menus::tree_context(library, &self.quick.labels),
            MenuSource::Tree,
        );
        self.open_menu(gfx, MenuSource::Tree, menu, Anchor::At(x, y), keyboard);
    }

    /// The search box context menu: the tree view.
    /// Right click / Shift+F10 in the search box: the tree view menu. The
    /// keyboard goes to the menu; Esc or a choice gives it back to the box.
    pub fn search_context_menu(&mut self, gfx: &Gfx, x: i32, y: i32, keyboard: bool) {
        self.search_menu_refocus = self.u.search_focused;
        let menu = menus::tree_view_menu(self.u.tree.view());
        self.open_menu(gfx, MenuSource::Search, menu, Anchor::At(x, y), keyboard);
    }

    /// After the search box menu: the box gets the keyboard back.
    pub(super) fn refocus_search(&mut self, source: MenuSource) {
        if source == MenuSource::Search
            && std::mem::take(&mut self.search_menu_refocus)
            && self.f.library().is_some()
        {
            self.fx.search_focus = Some(true);
        }
    }

    /// `Shift+F10` / Apps key in the tree: the menu of the selected row.
    pub(super) fn tree_keyboard_menu(&mut self, gfx: &Gfx) {
        let Some(area) = self.tree_area() else {
            return;
        };
        let rh = px(tree_widget::ROW_H, self.u.scale);
        let y = match self.u.tree.selected_row() {
            Some(i) => area.y + (i as i32 + 1) * rh - self.u.tree_scroll,
            None => area.y,
        };
        let x = area.x + px(40, self.u.scale);
        self.tree_context_menu(gfx, x, y.clamp(area.y, area.bottom()), true);
    }

    /// Typing in the search box filters the tree.
    pub fn tree_filter(&mut self, text: &str) {
        if self.u.tree_search == text {
            return;
        }
        self.u.tree_search = text.to_string();
        self.u.tree.set_filter(text);
        self.u.tree_scroll = 0;
        self.dirty_tree();
    }

    /// New tree contents from the library.
    pub fn set_tree_entries(&mut self, view: View, entries: &[Entry]) {
        let radio = self.radio_pairs();
        self.u.tree.set_entries(view, entries, &radio);
        self.clamp_tree_scroll();
        self.dirty_tree();
    }

    /// Switches the tree view (search box menu, Preferences) and asks the library
    /// for its groups.
    pub fn set_tree_view(&mut self, view: View) {
        if self.u.tree.view() == view {
            return;
        }
        let radio = self.radio_pairs();
        if self.library_backed {
            self.u.tree.set_entries(view, &[], &radio);
            self.fx.tree_wanted = Some(view);
        } else {
            let tracks: Vec<&TrackInfo> = self.m.store.iter().map(|t| t.as_ref()).collect();
            let roots = vec![crate::app::fixture::MUSIC_ROOT.to_string()];
            let entries = crate::library::tree::entries_from(view, &tracks, &roots);
            self.u.tree.set_entries(view, &entries, &radio);
        }
        self.u.tree_scroll = 0;
        self.dirty_tree();
    }

    /// Runs `action` on the selected node: with a library the tracks come back
    /// through [`Controller::tree_tracks_ready`]; otherwise (demo fixture) they
    /// are taken from the track store.
    pub(super) fn tree_action(&mut self, gfx: &Gfx, action: TreeAction) {
        let Some(pick) = self.u.tree.selected_pick() else {
            return;
        };
        if !matches!(pick, Pick::All | Pick::Group(..)) {
            return;
        }
        let label = self
            .u
            .tree
            .selected_label()
            .unwrap_or(library_selection_name())
            .to_string();
        self.tree_seq += 1;
        let seq = self.tree_seq;
        self.tree_pending = Some(TreePending { seq, action, label });
        if self.library_backed {
            self.fx.tree_tracks = Some((seq, pick));
        } else {
            let mut tracks: Vec<TrackInfo> = self
                .m
                .store
                .iter()
                .filter(|t| pick.matches(t))
                .map(|t| (**t).clone())
                .collect();
            tracks.sort_by(library_order);
            self.tree_tracks_ready(gfx, seq, tracks);
        }
    }

    /// The tracks of a node action arrived (stale answers are dropped).
    pub fn tree_tracks_ready(&mut self, gfx: &Gfx, seq: u64, tracks: Vec<TrackInfo>) {
        let Some(p) = self.tree_pending.take_if(|p| p.seq == seq) else {
            return;
        };
        if tracks.is_empty() {
            return;
        }
        match p.action {
            TreeAction::Send => self.send_tracks_as(gfx, tracks, SendMode::Send, &p.label),
            TreeAction::Add => self.send_tracks_as(gfx, tracks, SendMode::Add, &p.label),
            TreeAction::New => self.send_tracks_as(gfx, tracks, SendMode::New, &p.label),
            TreeAction::Command(i) => self.run_command_on(usize::from(i), &tracks),
            TreeAction::QuickTag(i) => self.quick_tag_on(usize::from(i), &tracks),
            TreeAction::AddTo(id) => self.add_tracks_to(id, tracks),
            TreeAction::Selection | TreeAction::Play => {
                self.library_selection(gfx, tracks);
                if p.action == TreeAction::Play {
                    self.play_row(gfx, 0);
                }
            }
        }
    }

    /// The listening statistics window's Play (Faz 29): `tracks` fill the
    /// "Library Selection" playlist, as the tree's Play does, and row `start`
    /// plays.
    pub fn play_tracks(&mut self, gfx: &Gfx, tracks: Vec<TrackInfo>, start: usize) {
        let Some(last) = tracks.len().checked_sub(1) else {
            return;
        };
        self.library_selection(gfx, tracks);
        self.play_row(gfx, start.min(last));
    }

    /// Fills the "Library Selection" playlist (made if missing) and activates it.
    fn library_selection(&mut self, gfx: &Gfx, tracks: Vec<TrackInfo>) {
        let keys: Vec<String> = tracks.iter().map(|t| t.key()).collect();
        self.want_stats(keys);
        let ids: Vec<u32> = tracks.into_iter().map(|t| self.m.store.upsert(t)).collect();
        let existing = self.m.playlists.iter().position(|p| {
            is_library_selection(&p.name) && p.kind == crate::playlist::model::Kind::Normal
        });
        match existing {
            Some(i) => {
                self.set_active_tab(gfx, i);
                self.replace_items(i, &ids);
                if let Some(p) = self.m.playlists.get_mut(i) {
                    p.scroll_y = 0;
                }
                self.redraw_all();
            }
            None => self.new_playlist(gfx, library_selection_name(), ids),
        }
    }
}
