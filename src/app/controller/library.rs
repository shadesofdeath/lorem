//! Library side of the controller (§10.4, §10.5): autoplaylist contents, play
//! statistics, ratings, scan progress and the Library search actions.

use super::*;
use crate::library::db::{Listen as HistoryListen, Outcome, Stats};
use crate::library::stats::{self, Ending};
use crate::library::track::TrackInfo;
use crate::playlist::model::{Kind, Playlist};
use crate::playlist::remap;
use std::collections::HashMap;
use std::sync::Arc;

/// Library › Smart playlists (Faz 24): ready-made autoplaylists as (menu label
/// key, query, sort), in the query language of §10.3.
pub const SMART_PLAYLISTS: [(&str, &str, &str); 6] = [
    (
        "menu.smart.most_played",
        "playcount GREATER 0",
        "playcount desc",
    ),
    (
        "menu.smart.recently_added",
        "added DURING LAST 30 DAYS",
        "added desc",
    ),
    ("menu.smart.never_played", "playcount MISSING", "added desc"),
    ("menu.smart.top_rated", "rating GREATER 3", "rating desc"),
    (
        "menu.smart.recently_played",
        "\"last played\" DURING LAST 14 DAYS",
        "last played desc",
    ),
    (
        "menu.smart.forgotten",
        "playcount GREATER 4 NOT \"last played\" DURING LAST 90 DAYS",
        "playcount desc",
    ),
];

/// A play counts after half the track or 240 s, whichever comes first (§10.5).
const COUNT_AFTER_MS: u64 = 240_000;
/// Position steps larger than this are seeks, not listening.
const MAX_STEP_MS: u64 = 3_000;

/// Where Library search results go.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SendMode {
    /// Replace the active playlist's contents.
    Send,
    /// Append to the active playlist.
    Add,
    /// A new playlist.
    New,
}

/// Listening progress of the playing track, for the play count and the
/// listening history (Faz 29).
#[derive(Clone, Debug, Default)]
pub struct Listen {
    track: u32,
    serial: u64,
    last_pos: u64,
    listened: u64,
    counted: bool,
    /// A listen is under way (it goes to the history when it ends).
    active: bool,
    key: String,
    /// Unix seconds.
    started: i64,
    duration_ms: u64,
    stream: bool,
}

fn split_key(key: &str) -> Option<(&str, u32)> {
    let (path, sub) = key.rsplit_once('#')?;
    Some((path, sub.parse().ok()?))
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Controller {
    /// Status bar progress text (`Scanning library… 12,345 / 150,000`); `None` hides it.
    pub fn set_progress(&mut self, text: Option<String>) {
        if self.u.progress != text {
            self.u.progress = text;
            self.dirty_status();
        }
    }

    /// Play statistics read from the library for tracks in the store.
    pub fn apply_stats(&mut self, stats: &HashMap<String, Stats>) {
        let mut changed = false;
        for (key, st) in stats {
            let Some((path, sub)) = split_key(key) else {
                continue;
            };
            let Some(id) = self.m.store.find(path, sub) else {
                continue;
            };
            let Some(t) = self.m.store.get(id) else {
                continue;
            };
            if t.rating == st.rating
                && t.play_count == st.play_count
                && t.last_played == st.last_played
                && t.skip_count == st.skip_count
            {
                continue;
            }
            let mut t = TrackInfo::clone(t);
            t.rating = st.rating;
            t.play_count = st.play_count;
            t.last_played = st.last_played;
            t.skip_count = st.skip_count;
            self.m.store.upsert(t);
            changed = true;
        }
        if changed {
            self.u.invalidate_lists();
            self.m.forget_durations();
            self.dirty(self.f.rows);
        }
    }

    /// Keys of tracks whose statistics should be read from the library.
    pub(super) fn want_stats(&mut self, keys: impl IntoIterator<Item = String>) {
        self.fx.stats_wanted.extend(keys);
    }

    /// Asks the library for the contents of every autoplaylist.
    pub fn refresh_autoplaylists(&mut self) {
        for p in &self.m.playlists {
            if let Kind::Auto { query, sort } = &p.kind {
                self.fx
                    .auto_refresh
                    .push((p.file_id, query.clone(), sort.clone()));
            }
        }
    }

    /// New contents of autoplaylist `file_id` (read-only; replaces the items,
    /// keeping the playing item and the selection on the same tracks).
    pub fn set_auto_contents(&mut self, file_id: u32, tracks: Vec<TrackInfo>) {
        let Some(pl) = self.playlist_by_id(file_id) else {
            return;
        };
        if !matches!(
            self.m.playlists.get(pl).map(|p| &p.kind),
            Some(Kind::Auto { .. })
        ) {
            return;
        }
        let ids: Vec<u32> = tracks.into_iter().map(|t| self.m.store.upsert(t)).collect();
        let Some(p) = self.m.playlists.get_mut(pl) else {
            return;
        };
        if p.items == ids {
            // Same tracks: only the metadata may have changed.
            self.u.invalidate_lists();
            self.m.forget_durations();
            self.dirty(self.f.rows);
            return;
        }
        let before = std::mem::take(&mut p.items);
        let selected: std::collections::HashSet<u32> = p
            .selection_flags()
            .iter()
            .zip(before.iter())
            .filter(|(s, _)| **s)
            .map(|(_, id)| *id)
            .collect();
        let focus_id = p.focus.and_then(|f| before.get(f).copied());
        let map = remap::by_ids(&before, &ids);
        p.set_items(ids.clone());
        let flags: Vec<bool> = ids.iter().map(|id| selected.contains(id)).collect();
        p.set_selection_flags(flags);
        p.focus = focus_id.and_then(|f| ids.iter().position(|&id| id == f));
        p.anchor = p.focus;
        p.dirty = true;
        self.histories.remove(&file_id);
        self.m.remap_items(pl, &map);
        self.player.remap_items(pl, &map);
        self.player.refresh_next(&self.m, &mut self.rng);
        self.schedule_save();
        self.u.prepare(&self.m);
        self.clamp_scroll();
        self.redraw_all();
        self.fx.title = true;
    }

    /// Library › Smart playlists (Faz 24): the preset as a new autoplaylist,
    /// named in the interface language.
    pub(super) fn create_smart_playlist(&mut self, gfx: &Gfx, i: usize) {
        let Some(&(key, query, sort)) = SMART_PLAYLISTS.get(i) else {
            return;
        };
        let name = crate::app::menus::plain_label(crate::i18n::text(key));
        self.create_autoplaylist(gfx, &name, query, sort);
    }

    /// "New autoplaylist…" (§10.4): a read-only playlist fed by `query`, sorted by
    /// `sort`; the tab label adds " (auto)" ([`Playlist::label`]), so a typed
    /// suffix of either language is dropped.
    pub fn create_autoplaylist(&mut self, gfx: &Gfx, name: &str, query: &str, sort: &str) {
        let base = name.trim();
        let base = if base.is_empty() { query.trim() } else { base };
        let name = crate::playlist::model::strip_auto_suffix(base);
        let mut p = Playlist::new(name);
        p.kind = Kind::Auto {
            query: query.to_string(),
            sort: sort.to_string(),
        };
        p.file_id = self.new_playlist_id();
        p.created = super::edit::now_secs();
        let id = p.file_id;
        let at = (self.m.active + 1).min(self.m.playlists.len());
        let order: Vec<usize> = (0..self.m.playlists.len()).collect();
        self.m.playlists.insert(at, p);
        // Indices after `at` moved one to the right.
        let map: Vec<Option<usize>> = order
            .iter()
            .map(|&k| Some(if k >= at { k + 1 } else { k }))
            .collect();
        self.m.remap_playlists(&map);
        self.player.remap_playlists(&map);
        self.u
            .lists
            .insert(at.min(self.u.lists.len()), Default::default());
        self.set_active_tab(gfx, at);
        self.playlists_changed();
        self.fx
            .auto_refresh
            .push((id, query.to_string(), sort.to_string()));
    }

    /// Edit query… → OK (Faz 40): autoplaylist `id` gets `query` and `sort`
    /// (its name stays) and is filled again.
    pub fn edit_autoplaylist(&mut self, id: u32, query: &str, sort: &str) {
        let Some(p) = self
            .playlist_by_id(id)
            .and_then(|i| self.m.playlists.get_mut(i))
        else {
            return;
        };
        let Kind::Auto { query: q, sort: o } = &mut p.kind else {
            return;
        };
        if q == query && o == sort {
            return;
        }
        *q = query.to_string();
        *o = sort.to_string();
        p.dirty = true;
        self.playlists_changed();
        self.fx
            .auto_refresh
            .push((id, query.to_string(), sort.to_string()));
    }

    /// Rating 1–5 (0 clears) for the selected rows, stored in the library only (§10.5).
    pub(super) fn rate_selection(&mut self, rating: u8) {
        let Some(p) = self.m.active_playlist() else {
            return;
        };
        let mut idx = p.selected();
        if idx.is_empty() {
            idx.extend(p.focus);
        }
        let ids: Vec<u32> = idx
            .iter()
            .filter_map(|&i| p.items.get(i).copied())
            .collect();
        let mut keys = Vec::new();
        for id in ids {
            let Some(t) = self.m.store.get(id) else {
                continue;
            };
            if t.is_stream() {
                continue;
            }
            keys.push(t.key());
            if t.rating != rating {
                let mut t = TrackInfo::clone(t);
                t.rating = rating.min(5);
                self.m.store.upsert(t);
            }
        }
        if keys.is_empty() {
            return;
        }
        keys.dedup();
        self.fx.rated.push((keys, rating.min(5)));
        self.u.invalidate_lists();
        self.m.forget_durations();
        self.dirty(self.f.rows);
        self.dirty_props();
    }

    /// The Properties panel (Layout A) shows rating and play count.
    pub(super) fn dirty_props(&mut self) {
        if let Some(r) = self.f.props() {
            self.dirty(r);
        }
    }

    /// Counts a play once half the track (at most 240 s) was actually listened to;
    /// seeks do not count (§10.5).
    pub(super) fn check_play(&mut self) {
        let finished = std::mem::take(&mut self.listen_finished);
        let Some(n) = self.m.now.as_ref() else {
            self.end_listen(Ending::Stopped);
            self.listen = Listen::default();
            return;
        };
        let serial = self.player.serial();
        if self.listen.track != n.track || self.listen.serial != serial {
            let next = Listen {
                track: n.track,
                serial,
                last_pos: n.position_ms,
                listened: 0,
                counted: false,
                active: true,
                key: n.info.key(),
                started: now_unix(),
                duration_ms: n.duration_ms,
                // Audio CD tracks are not library files: no history either.
                stream: n.info.is_stream() || n.info.is_cdda(),
            };
            self.end_listen(if finished {
                Ending::Finished
            } else {
                Ending::MovedOn
            });
            self.listen = next;
            return;
        }
        let pos = n.position_ms;
        let step = pos.saturating_sub(self.listen.last_pos);
        if self.m.status == PlayStatus::Playing && pos > self.listen.last_pos && step <= MAX_STEP_MS
        {
            self.listen.listened += step;
        }
        self.listen.last_pos = pos;
        if self.listen.counted || n.info.is_stream() || n.info.is_cdda() {
            return;
        }
        let need = if n.duration_ms > 0 {
            (n.duration_ms / 2).min(COUNT_AFTER_MS)
        } else {
            COUNT_AFTER_MS
        };
        if self.listen.listened < need {
            return;
        }
        self.listen.counted = true;
        let when = now_unix();
        let key = n.info.key();
        let track = n.track;
        if let Some(t) = self.m.store.get(track) {
            let mut t = TrackInfo::clone(t);
            t.play_count = t.play_count.saturating_add(1);
            t.last_played = when;
            self.m.store.upsert(t.clone());
            if let Some(now) = self.m.now.as_mut() {
                now.info = Arc::new(t);
            }
        }
        self.fx.played.push((key, when));
        self.u.invalidate_lists();
        self.m.forget_durations();
        self.dirty(self.f.rows);
    }

    /// The listen under way ends (Faz 29): it goes to the listening history as
    /// completed, partial or skipped ([`stats::classify`]); a skip also counts on
    /// the track at once. Streams and glances shorter than the grace time are not
    /// recorded.
    fn end_listen(&mut self, ending: Ending) {
        let l = std::mem::take(&mut self.listen);
        if !l.active || l.stream || l.key.is_empty() {
            return;
        }
        let Some(outcome) = stats::classify(l.listened, l.duration_ms, ending) else {
            return;
        };
        if outcome == Outcome::Skipped {
            if let Some(t) = self.m.store.get(l.track) {
                let mut t = TrackInfo::clone(t);
                t.skip_count = t.skip_count.saturating_add(1);
                self.m.store.upsert(t);
                self.u.invalidate_lists();
                self.dirty(self.f.rows);
            }
        }
        self.fx.listened.push(HistoryListen {
            key: l.key,
            started: l.started,
            listened_ms: l.listened,
            duration_ms: l.duration_ms,
            outcome,
        });
    }

    /// Closing: the listen under way ends as stopped; the listens to record.
    pub fn end_listen_at_exit(&mut self) -> Vec<HistoryListen> {
        self.end_listen(Ending::Stopped);
        std::mem::take(&mut self.fx.listened)
    }

    /// Library search actions (§7.7): Send to playlist replaces the active
    /// playlist, Add to playlist appends, New playlist opens a tab. Read-only
    /// targets fall back to the first editable playlist.
    pub fn send_tracks(&mut self, gfx: &Gfx, tracks: Vec<TrackInfo>, mode: SendMode) {
        self.send_tracks_as(gfx, tracks, mode, crate::t!("controller.library_search"));
    }

    /// [`Controller::send_tracks`] with the name a new playlist gets.
    pub fn send_tracks_as(
        &mut self,
        gfx: &Gfx,
        tracks: Vec<TrackInfo>,
        mode: SendMode,
        name: &str,
    ) {
        if tracks.is_empty() {
            return;
        }
        let keys: Vec<String> = tracks.iter().map(|t| t.key()).collect();
        self.want_stats(keys);
        let ids: Vec<u32> = tracks.into_iter().map(|t| self.m.store.upsert(t)).collect();
        match mode {
            SendMode::New => {
                self.new_playlist(gfx, name, ids);
            }
            SendMode::Add | SendMode::Send => {
                let pl = if self.can_edit(self.m.active) {
                    self.m.active
                } else {
                    self.editable_target(gfx)
                };
                if pl != self.m.active {
                    self.set_active_tab(gfx, pl);
                }
                if mode == SendMode::Send {
                    self.replace_items(pl, &ids);
                    if let Some(p) = self.m.playlists.get_mut(pl) {
                        p.scroll_y = 0;
                    }
                } else {
                    let at = self.m.playlists.get(pl).map_or(0, |p| p.len());
                    // The appended rows become the selection.
                    if let Some(first) = self.insert_items(pl, at, &ids) {
                        self.ensure_visible(first);
                    }
                }
            }
        }
        self.redraw_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_split_at_the_last_hash() {
        assert_eq!(split_key("C:\\a#b\\x.flac#2"), Some(("C:\\a#b\\x.flac", 2)));
        assert_eq!(split_key("nohash"), None);
    }
}
