//! Persistence (§15 "Saklama", §8.1 "Kaldığı yerden devam", §17.1): playlists are
//! written 2 s after a change and at exit (off the UI thread), the window / view
//! state every 30 s and at exit, the settings at exit.

use super::*;
use crate::app::reapply::Reapply;
use crate::app::saver::Saver;
use crate::config::settings::Settings;
use crate::config::state::{ConverterState, CustomLayoutState, ResumeState, ResumeStatus, State};
use crate::config::Paths;
use crate::library::track::TrackInfo;
use crate::playlist::model::{Kind, Playlist};
use crate::playlist::persist::{self as store, Columns, PlaylistMeta};
use crate::ui::widgets::listview::{Col, ColumnSpec};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const TIMER_AUTOSAVE: usize = 7;
pub const TIMER_STATE: usize = 8;
/// "Değişiklikten 2 sn sonra" (§15).
const AUTOSAVE_MS: u32 = 2000;
/// "30 sn'de bir" (§8.1).
const STATE_MS: u32 = 30_000;

/// Where and how the controller saves.
pub struct Persist {
    pub paths: Paths,
    saver: Saver,
    /// `playlists.toml` must be rewritten (names, order, active tab, sort, columns).
    meta_dirty: bool,
    /// The last background save failed: the next one rewrites every playlist.
    failed: Arc<AtomicBool>,
    /// Playlists whose m3u8 is on disk; the others are written on the next save
    /// even when unchanged.
    written: std::collections::HashSet<u32>,
}

impl Persist {
    pub fn new(paths: Paths) -> Persist {
        Persist {
            paths,
            saver: Saver::new(),
            meta_dirty: false,
            failed: Arc::new(AtomicBool::new(false)),
            written: std::collections::HashSet::new(),
        }
    }
}

/// Temporary playlists (library selection, radio) are not saved.
fn persistent(p: &Playlist) -> bool {
    matches!(p.kind, Kind::Normal | Kind::Auto { .. })
}

fn columns_out(cols: &[ColumnSpec]) -> Vec<(String, i32)> {
    cols.iter()
        .map(|c| (c.col.key().to_string(), c.width))
        .collect()
}

/// Saved columns; unknown keys and user-defined columns that are not in
/// `custom` are dropped, Title is always present.
fn columns_in(
    saved: &[(String, i32)],
    default: Vec<ColumnSpec>,
    custom: &crate::playlist::columns::CustomColumns,
) -> Vec<ColumnSpec> {
    let mut out: Vec<ColumnSpec> = Vec::new();
    for (k, w) in saved {
        if let Some(col) = Col::from_key(k) {
            let defined = match col {
                Col::Custom(id) => custom.get(id).is_some(),
                _ => true,
            };
            if defined && !out.iter().any(|c| c.col == col) {
                out.push(ColumnSpec {
                    col,
                    width: (*w).max(edit::min_col_width(col)),
                });
            }
        }
    }
    if !out.iter().any(|c| c.col == Col::Title) {
        return default;
    }
    out
}

impl Controller {
    /// Enables saving (the windowed app; tests and snapshots leave it off).
    pub fn set_persist(&mut self, p: Persist) {
        self.persist = Some(p);
        self.fx.timers.push((TIMER_STATE, Some(STATE_MS)));
    }

    /// Playlist names, order, the active tab, sort or columns changed: autosave.
    pub(super) fn schedule_save(&mut self) {
        if let Some(p) = self.persist.as_mut() {
            p.meta_dirty = true;
            self.fx.timers.push((TIMER_AUTOSAVE, Some(AUTOSAVE_MS)));
        }
    }

    /// Writes `playlists.toml` and the changed playlists; `wait` blocks until
    /// everything queued is on disk (exit).
    pub fn save_playlists(&mut self, wait: bool) {
        let Some(persist) = self.persist.as_mut() else {
            return;
        };
        if persist.failed.swap(false, Ordering::AcqRel) {
            persist.meta_dirty = true;
            persist.written.clear();
        }
        let written = &persist.written;
        let dirty_items = self
            .m
            .playlists
            .iter()
            .any(|p| persistent(p) && (p.dirty || !written.contains(&p.file_id)));
        if persist.meta_dirty || dirty_items {
            let mut metas = Vec::new();
            let mut dirty: Vec<(u32, Vec<Arc<TrackInfo>>)> = Vec::new();
            let mut active = 0;
            for (i, p) in self.m.playlists.iter_mut().enumerate() {
                if !persistent(p) {
                    continue;
                }
                if i == self.m.active {
                    active = metas.len();
                }
                metas.push(PlaylistMeta {
                    name: p.name.clone(),
                    file_id: p.file_id,
                    kind: p.kind.clone(),
                    sort: p.sort.clone(),
                    created: p.created,
                });
                if p.dirty || !persist.written.contains(&p.file_id) {
                    persist.written.insert(p.file_id);
                    let tracks = p
                        .items
                        .iter()
                        .filter_map(|id| self.m.store.get(*id).cloned())
                        .collect();
                    dirty.push((p.file_id, tracks));
                    p.dirty = false;
                }
            }
            let columns = Columns {
                a: Some(columns_out(&self.u.cols_a)),
                b: Some(columns_out(&self.u.cols_b)),
                c: Some(columns_out(&self.u.cols_c)),
                custom: self.u.custom.defs(),
            };
            persist.meta_dirty = false;
            let dir = persist.paths.playlists_dir();
            let failed = Arc::clone(&persist.failed);
            persist.saver.submit(move || {
                let entries: Vec<_> = dirty
                    .into_iter()
                    .map(|(id, ts)| (id, ts.iter().map(|t| store::entry_for(t)).collect()))
                    .collect();
                if let Err(e) = store::save(&dir, &metas, active, &columns, &entries) {
                    crate::log_error!("saving playlists: {e}");
                    failed.store(true, Ordering::Release);
                }
            });
        }
        if wait {
            persist.saver.finish();
        }
    }

    /// Restores the saved playlists (stub tracks from `#EXTINF`, tags re-read in
    /// the background) and columns; a status message on failure.
    pub fn restore_playlists(&mut self) -> Option<String> {
        let dir = self.persist.as_ref()?.paths.playlists_dir();
        match store::load(&dir) {
            Ok(None) => {
                // First run: the default playlist is saved right away (nothing is
                // on disk yet, so every playlist counts as unwritten).
                self.schedule_save();
                None
            }
            Ok(Some(saved)) => {
                let mut playlists = Vec::new();
                let mut refresh = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for (meta, entries) in saved.playlists {
                    let ids: Vec<u32> = entries
                        .iter()
                        .map(|e| {
                            let t = store::stub_track(e);
                            if seen.insert(t.path.to_lowercase()) && !t.is_stream() && !t.is_cdda()
                            {
                                refresh.push(t.path.clone());
                            }
                            match self.m.store.find(&t.path, t.subsong) {
                                Some(id) => id,
                                None => self.m.store.upsert(t),
                            }
                        })
                        .collect();
                    let mut p = Playlist::with_items(&meta.name, ids);
                    p.kind = meta.kind;
                    p.sort = meta.sort;
                    p.file_id = meta.file_id;
                    p.created = meta.created;
                    playlists.push(p);
                }
                if playlists.is_empty() {
                    playlists.push(Playlist::new(crate::t!("playlist.default")));
                }
                self.m.active = saved.active.min(playlists.len() - 1);
                self.m.playlists = playlists;
                self.ensure_playlist_ids();
                if let Some(persist) = self.persist.as_mut() {
                    persist.written = self.m.playlists.iter().map(|p| p.file_id).collect();
                }
                self.u.custom = crate::playlist::columns::CustomColumns::new(&saved.columns.custom);
                if let Some(a) = &saved.columns.a {
                    self.u.cols_a = columns_in(a, listview::columns_a(), &self.u.custom);
                }
                if let Some(b) = &saved.columns.b {
                    self.u.cols_b = columns_in(b, listview::columns_b(), &self.u.custom);
                }
                if let Some(c) = &saved.columns.c {
                    self.u.cols_c = columns_in(c, listview::columns_b(), &self.u.custom);
                }
                self.u.lists.clear();
                self.u.prepare(&self.m);
                self.fx.refresh = refresh;
                None
            }
            Err(reason) => {
                let file = dir.join("playlists.toml");
                let _ = std::fs::rename(&file, dir.join("playlists.toml.bak"));
                Some(crate::t!("playlist.file_invalid", reason = reason))
            }
        }
    }

    /// Settings the model and the view use (§17.1).
    pub fn apply_settings(&mut self, s: &Settings) {
        self.m.volume_db = s.playback.volume_db;
        if let Some(o) = crate::app::model::Order::parse(s.playback.order.as_str()) {
            self.m.order = o;
        }
        self.m.speed = s.playback.speed;
        let audio = crate::app::model::AudioPrefs::from_settings(&s.playback);
        if audio != self.m.audio {
            // New ReplayGain / crossfade settings apply to what plays now.
            self.m.audio = audio;
            self.player.refresh_audio(&self.m, &mut self.rng);
        }
        self.m.cursor_follows_playback = s.display.cursor_follows_playback;
        self.m.formats = crate::ui::formats::DisplayFormats::from_settings(&s.display);
        self.apply_playback_modes(s);
        if let Some(t) = ThemeMode::parse(s.general.theme.as_str()) {
            self.u.set_theme(t);
        }
        if let Some(l) = crate::ui::state::LayoutKind::parse(s.general.layout.as_str()) {
            self.u.layout = l;
        }
        if let Some(v) = crate::library::tree::View::parse(s.display.tree_view.as_str()) {
            if v != self.u.tree.view() {
                let radio = self.radio_pairs();
                self.u.tree.set_entries(v, &[], &radio);
            }
        }
        if self.u.group_format != s.display.group_format {
            self.u.group_format = s.display.group_format.clone();
            self.u.invalidate_lists();
            self.m.forget_durations();
        }
        use crate::config::settings::{LyricsAlign, LyricsFont};
        self.u.lyrics.font = match s.display.lyrics_font {
            LyricsFont::Small => crate::ui::lyrics::FontSize::Small,
            LyricsFont::Medium => crate::ui::lyrics::FontSize::Medium,
            LyricsFont::Large => crate::ui::lyrics::FontSize::Large,
        };
        self.u.lyrics.center = s.display.lyrics_align == LyricsAlign::Center;
        self.lyrics_prefetch_on = s.lyrics.prefetch_next;
        self.set_vis_refresh(s.display.vis_refresh_hz.hz());
        self.set_key_notation(s.display.key_notation);
        // Faz 41: the toolbar's items and the hidden menu items.
        self.u.toolbar = crate::ui::tools::ToolbarConfig::from_settings(&s.toolbar);
        self.menu_hidden = s.menus.hidden.clone();
    }

    /// Musical keys are shown (and written) in `n` from now on (Faz 44).
    pub fn set_key_notation(&mut self, n: crate::config::settings::KeyNotation) {
        if crate::library::musickey::notation() != n {
            crate::library::musickey::set_notation(n);
            self.u.invalidate_lists();
            self.dirty(self.f.rows);
            self.dirty_props();
        }
    }

    /// Settings changed while running (Preferences OK / Apply, an edited
    /// `config.toml`, Reset all settings): the model and the view take the
    /// values of `s` that `what` names, through the paths the menus and the
    /// toolbar use (§17.2). The window layer does the rest of the list
    /// (engine DSP, output, tray, caches…). Afterwards [`settings_out`] gives
    /// `s` back for every key handled here.
    ///
    /// [`settings_out`]: Controller::settings_out
    pub fn reapply_settings(&mut self, gfx: &Gfx, s: &Settings, what: &[Reapply]) {
        use crate::config::settings::{LyricsAlign, LyricsFont};
        for w in what {
            match w {
                Reapply::Theme => {
                    let cmd = match ThemeMode::parse(s.general.theme.as_str()) {
                        Some(ThemeMode::Light) => Cmd::ThemeLight,
                        Some(ThemeMode::Dark) => Cmd::ThemeDark,
                        _ => Cmd::ThemeSystem,
                    };
                    self.exec(gfx, cmd);
                }
                Reapply::Layout => {
                    if let Some(l) = crate::ui::state::LayoutKind::parse(s.general.layout.as_str())
                    {
                        self.set_layout(gfx, l);
                    }
                }
                Reapply::Toolbar => {
                    self.u.toolbar = crate::ui::tools::ToolbarConfig::from_settings(&s.toolbar);
                    self.toolbar_changed(gfx);
                }
                Reapply::Menus => {
                    self.menu_hidden = s.menus.hidden.clone();
                    self.close_menu();
                }
                Reapply::GroupFormat => {
                    self.u.group_format = s.display.group_format.clone();
                    self.u.invalidate_lists();
                    self.m.forget_durations();
                    self.u.prepare(&self.m);
                    self.clamp_scroll();
                    self.fx.art = true;
                    self.redraw_all();
                }
                Reapply::CursorFollows => {
                    self.m.cursor_follows_playback = s.display.cursor_follows_playback;
                }
                Reapply::Formats => {
                    // The status bar measures its right part in the layout.
                    self.m.formats = crate::ui::formats::DisplayFormats::from_settings(&s.display);
                    self.relayout(gfx);
                    self.redraw_all();
                    self.fx.title = true;
                }
                Reapply::LyricsView => {
                    let size = match s.display.lyrics_font {
                        LyricsFont::Small => 0,
                        LyricsFont::Medium => 1,
                        LyricsFont::Large => 2,
                    };
                    self.exec(gfx, Cmd::LyricsFont(size));
                    let center = u8::from(s.display.lyrics_align == LyricsAlign::Center);
                    self.exec(gfx, Cmd::LyricsAlign(center));
                }
                Reapply::TreeView => {
                    if let Some(v) = crate::library::tree::View::parse(s.display.tree_view.as_str())
                    {
                        self.set_tree_view(v);
                    }
                }
                Reapply::Order => {
                    if let Some(o) = crate::app::model::Order::parse(s.playback.order.as_str()) {
                        self.exec(gfx, Cmd::SetOrder(o));
                    }
                }
                Reapply::Volume => {
                    if playback::set_volume_db(&mut self.m, s.playback.volume_db) {
                        self.player.set_volume(self.m.engine_volume_db());
                        self.dirty(self.f.toolbar.volume);
                        self.dirty_mute();
                    }
                }
                Reapply::Speed => {
                    self.m.speed = s.playback.speed;
                    self.dirty_status();
                }
                Reapply::Audio => {
                    let audio = crate::app::model::AudioPrefs::from_settings(&s.playback);
                    if audio != self.m.audio {
                        self.m.audio = audio;
                        self.player.refresh_audio(&self.m, &mut self.rng);
                    }
                }
                Reapply::Lyrics => self.lyrics_prefetch_on = s.lyrics.prefetch_next,
                Reapply::VisRefresh => self.set_vis_refresh(s.display.vis_refresh_hz.hz()),
                Reapply::PlaybackModes => {
                    self.apply_playback_modes(s);
                    self.dirty_status();
                }
                Reapply::KeyNotation => self.set_key_notation(s.display.key_notation),
                _ => {}
            }
        }
    }

    /// Stop on error and the intro scan length (Faz 43).
    fn apply_playback_modes(&mut self, s: &Settings) {
        self.m.extras.stop_on_error = s.playback.stop_on_error;
        self.m.extras.intro_scan_ms = u64::from(s.playback.intro_scan_s.secs()) * 1000;
    }

    /// The settings with the values the user changed in the window.
    pub fn settings_out(&self, base: &Settings) -> Settings {
        use crate::config::settings::{PlaybackOrder, Theme};
        let mut s = base.clone();
        s.playback.volume_db = self.m.volume_db;
        if let Some(o) = PlaybackOrder::parse(self.m.order.key()) {
            s.playback.order = o;
        }
        s.playback.speed = self.m.speed;
        s.display.cursor_follows_playback = self.m.cursor_follows_playback;
        s.playback.stop_on_error = self.m.extras.stop_on_error;
        if let Some(t) = Theme::parse(self.u.theme_mode.as_str()) {
            s.general.theme = t;
        }
        if let Some(l) = crate::config::settings::Layout::parse(self.u.layout.key()) {
            s.general.layout = l;
        }
        if let Some(v) = crate::config::settings::TreeView::parse(self.u.tree.view().key()) {
            s.display.tree_view = v;
        }
        use crate::config::settings::{LyricsAlign, LyricsFont};
        s.display.lyrics_font = match self.u.lyrics.font {
            crate::ui::lyrics::FontSize::Small => LyricsFont::Small,
            crate::ui::lyrics::FontSize::Medium => LyricsFont::Medium,
            crate::ui::lyrics::FontSize::Large => LyricsFont::Large,
        };
        s.display.lyrics_align = if self.u.lyrics.center {
            LyricsAlign::Center
        } else {
            LyricsAlign::Left
        };
        s
    }

    /// View state from `state.toml`: splitters, status bar, always on top.
    pub fn apply_state(&mut self, st: &State) {
        use crate::ui::layout_a::{ART_MAX, ART_MIN, SIDE_MAX, SIDE_MIN};
        use crate::ui::layout_b as b;
        if let Some(w) = st.layout.side_w {
            self.u.a.side_w = w.clamp(SIDE_MIN, SIDE_MAX);
        }
        if let Some(h) = st.layout.art_h {
            self.u.a.art_h = h.clamp(ART_MIN, ART_MAX);
        }
        if let Some(w) = st.layout.lib_w {
            self.u.b.lib_w = w.clamp(b::LIB_MIN, b::LIB_MAX);
        }
        if let Some(w) = st.layout.right_w {
            self.u.b.right_w = w.clamp(b::RIGHT_MIN, b::RIGHT_MAX);
        }
        if let Some(h) = st.layout.art_b_h {
            self.u.b.art_h = h.clamp(b::ART_MIN, b::ART_MAX);
        }
        self.apply_custom_layout_state(&st.custom_layout);
        self.apply_filter_state(&st.filter_panel);
        self.apply_vis_state(&st.visualization);
        self.apply_grid_state(&st.album_grid, st.view.album_grid);
        self.apply_manager_state(&st.playlist_manager, st.view.playlist_manager);
        self.converter = converter_from_state(&st.converter);
        self.organizer = organizer_from_state(&st.organizer);
        self.bulk_ops = crate::app::dialogs::bulk_tags::from_state(&st.bulk_tags);
        self.u.status_visible = st.view.status_bar;
        self.u.toolbar_visible = st.view.toolbar;
        self.u.waveform_seekbar = st.view.waveform_seekbar;
        self.u.mini_player = st.view.mini_player;
        self.u.a.status_visible = st.view.status_bar;
        self.u.b.status_visible = st.view.status_bar;
        self.u.c.status_visible = st.view.status_bar;
        self.env.always_on_top = st.view.always_on_top;
        self.env.lyrics_visible = st.view.lyrics_visible;
        self.u.b.lyrics_visible = st.view.lyrics_panel;
        // "Stop after current" kept on (Preferences › Playback) survives a restart.
        self.m.keep_stop_after_current = st.prefs.keep_stop_after_current;
        if st.prefs.keep_stop_after_current {
            self.m.stop_after_current = st.prefs.stop_after_current;
        }
    }

    /// `[custom_layout]` of `state.toml` (Faz 20): unset values keep the
    /// defaults, an unknown panel name leaves its place empty.
    fn apply_custom_layout_state(&mut self, cl: &CustomLayoutState) {
        use crate::ui::layout_c::{Density, Panel, Slot, COL_MAX, COL_MIN, PANEL_MIN};
        let c = &mut self.u.c;
        let mut spec = c.spec;
        let places = [
            (Slot::LeftTop, &cl.left_top),
            (Slot::LeftBottom, &cl.left_bottom),
            (Slot::RightTop, &cl.right_top),
            (Slot::RightBottom, &cl.right_bottom),
        ];
        for (slot, v) in places {
            if let Some(v) = v {
                spec.set_slot(slot, Panel::parse(v));
            }
        }
        if let Some(d) = cl.density.as_deref().and_then(Density::parse) {
            spec.density = d;
        }
        c.spec = spec.normalized();
        if let Some(w) = cl.left_w {
            c.left_w = w.clamp(COL_MIN, COL_MAX);
        }
        if let Some(w) = cl.right_w {
            c.right_w = w.clamp(COL_MIN, COL_MAX);
        }
        if let Some(h) = cl.left_top_h {
            c.left_top_h = h.clamp(PANEL_MIN, 10_000);
        }
        if let Some(h) = cl.right_top_h {
            c.right_top_h = h.clamp(PANEL_MIN, 10_000);
        }
        if let Some(on) = cl.lyrics {
            c.lyrics_visible = on;
        }
    }

    /// `state.toml` contents the controller knows (the window layer adds the
    /// window placement).
    pub fn state_out(&self, base: &State) -> State {
        let mut st = base.clone();
        st.layout.side_w = Some(self.u.a.side_w);
        st.layout.art_h = Some(self.u.a.art_h);
        st.layout.lib_w = Some(self.u.b.lib_w);
        st.layout.right_w = Some(self.u.b.right_w);
        st.layout.art_b_h = Some(self.u.b.art_h);
        st.custom_layout = {
            use crate::ui::layout_c::{Panel, Slot};
            let c = &self.u.c;
            let place = |s: Slot| Some(c.spec.panel_at(s).map_or("", Panel::key).to_string());
            CustomLayoutState {
                left_top: place(Slot::LeftTop),
                left_bottom: place(Slot::LeftBottom),
                right_top: place(Slot::RightTop),
                right_bottom: place(Slot::RightBottom),
                density: Some(c.spec.density.key().to_string()),
                left_w: Some(c.left_w),
                right_w: Some(c.right_w),
                left_top_h: Some(c.left_top_h),
                right_top_h: Some(c.right_top_h),
                lyrics: Some(c.lyrics_visible),
            }
        };
        st.filter_panel = self.filter_state();
        st.visualization = self.vis_state_out();
        st.album_grid = self.grid_state_out();
        st.view.album_grid = self.u.grid.center;
        st.playlist_manager = self.manager_state_out();
        st.view.playlist_manager = self.u.plman.docked;
        st.converter = converter_to_state(&self.converter);
        st.organizer = organizer_to_state(&self.organizer);
        st.bulk_tags = crate::app::dialogs::bulk_tags::to_state(&self.bulk_ops);
        st.view.status_bar = self.u.status_visible;
        st.view.toolbar = self.u.toolbar_visible;
        st.view.waveform_seekbar = self.u.waveform_seekbar;
        st.view.mini_player = self.u.mini_player;
        st.view.always_on_top = self.env.always_on_top;
        st.view.lyrics_visible = self.env.lyrics_visible;
        st.view.lyrics_panel = self.u.b.lyrics_visible;
        st.prefs.keep_stop_after_current = self.m.keep_stop_after_current;
        st.prefs.stop_after_current = self.m.keep_stop_after_current && self.m.stop_after_current;
        st.resume = match &self.m.now {
            Some(n) if self.m.status != PlayStatus::Stopped && !n.info.is_stream() => ResumeState {
                playlist: n.playlist.unwrap_or(self.m.active),
                item: n.item,
                path: n.info.path.clone(),
                subsong: n.info.subsong,
                position_ms: n.position_ms,
                status: if self.m.status == PlayStatus::Paused {
                    ResumeStatus::Paused
                } else {
                    ResumeStatus::Playing
                },
            },
            _ => ResumeState::default(),
        };
        st
    }

    /// Opens the saved track at the saved position, paused (§8.1). The saved
    /// item index is checked against the path; otherwise the path is looked up
    /// in that playlist, then in the others.
    pub fn resume(&mut self, r: &ResumeState) -> bool {
        let store = &self.m.store;
        let matches = |p: &Playlist, i: usize| {
            p.items
                .get(i)
                .and_then(|id| store.get(*id))
                .is_some_and(|t| t.subsong == r.subsong && t.path.eq_ignore_ascii_case(&r.path))
        };
        let find = |pl: usize| -> Option<usize> {
            let p = self.m.playlists.get(pl)?;
            r.item
                .filter(|&i| pl == r.playlist && matches(p, i))
                .or_else(|| (0..p.len()).find(|&i| matches(p, i)))
        };
        let order = std::iter::once(r.playlist)
            .chain((0..self.m.playlists.len()).filter(|&k| k != r.playlist));
        let Some((pl, i)) = order.filter_map(|pl| find(pl).map(|i| (pl, i))).next() else {
            return false;
        };
        if !playback::resume_at(&mut self.m, pl, i, r.position_ms) {
            return false;
        }
        self.player.start(&self.m, &mut self.rng);
        if self.m.active == pl {
            self.ensure_visible(i);
        }
        self.fx.title = true;
        self.fx.art = true;
        self.redraw_all();
        true
    }
}

/// The converter settings of `[converter]` (Faz 21): unknown or missing values
/// take their defaults.
pub(crate) fn converter_from_state(cs: &ConverterState) -> crate::transcode::convert::Settings {
    use crate::transcode::convert::{Codec, Existing, Settings};
    let mut s = Settings::default();
    if let Some(c) = cs.format.as_deref().and_then(Codec::parse) {
        s.codec = c;
    }
    if let Some(f) = &cs.folder {
        s.folder = f.trim().to_string();
    }
    if let Some(t) = &cs.template {
        s.template = t.clone();
    }
    if let Some(e) = cs.existing.as_deref().and_then(Existing::parse) {
        s.existing = e;
    }
    for (key, q) in &cs.quality {
        if let Some(c) = Codec::parse(key) {
            if let Some(slot) = s.quality.get_mut(c.index()) {
                *slot = *q;
            }
        }
    }
    s.sanitized()
}

/// The organizer settings of `[organizer]` (Faz 22): unknown or missing values
/// take their defaults.
pub(crate) fn organizer_from_state(
    os: &crate::config::state::OrganizerState,
) -> crate::app::dialogs::organize::Settings {
    use crate::app::dialogs::organize::{parse_existing, parse_mode, Settings};
    let d = Settings::default();
    Settings {
        mode: os.mode.as_deref().and_then(parse_mode).unwrap_or(d.mode),
        folder: os
            .folder
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        template: os
            .template
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or(d.template),
        existing: os
            .existing
            .as_deref()
            .and_then(parse_existing)
            .unwrap_or(d.existing),
        side_files: os.side_files.unwrap_or(d.side_files),
        folder_files: os.folder_files.unwrap_or(d.folder_files),
        remove_empty: os.remove_empty.unwrap_or(d.remove_empty),
    }
}

/// `[organizer]` for the organizer settings (every value written).
pub(crate) fn organizer_to_state(
    s: &crate::app::dialogs::organize::Settings,
) -> crate::config::state::OrganizerState {
    use crate::app::dialogs::organize::{existing_key, mode_key};
    crate::config::state::OrganizerState {
        mode: Some(mode_key(s.mode).to_string()),
        folder: Some(s.folder.clone()),
        template: Some(s.template.clone()),
        existing: Some(existing_key(s.existing).to_string()),
        side_files: Some(s.side_files),
        folder_files: Some(s.folder_files),
        remove_empty: Some(s.remove_empty),
    }
}

/// `[converter]` for the converter settings (every value written).
pub(crate) fn converter_to_state(s: &crate::transcode::convert::Settings) -> ConverterState {
    use crate::transcode::convert::Codec;
    ConverterState {
        format: Some(s.codec.key().to_string()),
        folder: Some(s.folder.clone()),
        template: Some(s.template.clone()),
        existing: Some(s.existing.key().to_string()),
        quality: Codec::ALL
            .iter()
            .map(|c| {
                let q = s.quality.get(c.index()).copied().unwrap_or(0);
                (c.key().to_string(), c.valid_quality(q))
            })
            .collect(),
    }
}

#[cfg(test)]
mod organizer_state_tests {
    use super::{organizer_from_state, organizer_to_state};
    use crate::app::dialogs::organize::Settings;
    use crate::config::state::OrganizerState;
    use crate::library::organize::{Existing, Mode};

    #[test]
    fn organizer_settings_survive_state_toml() {
        let s = Settings {
            mode: Mode::Rename,
            folder: r"D:\Music".into(),
            template: r"%artist% - %title%".into(),
            existing: Existing::KeepBoth,
            side_files: false,
            folder_files: true,
            remove_empty: false,
        };
        assert_eq!(organizer_from_state(&organizer_to_state(&s)), s);
        // Unknown or missing values take the defaults; a blank pattern too.
        let odd = OrganizerState {
            mode: Some("teleport".into()),
            template: Some("  ".into()),
            existing: Some("maybe".into()),
            ..OrganizerState::default()
        };
        assert_eq!(organizer_from_state(&odd), Settings::default());
    }
}
