//! Plugins on the controller side (Faz 30): player events for hooks and
//! plugin processes, custom commands in the menus, and the requests plugin
//! processes send. Pure like the rest of the controller: events and command
//! runs leave through [`Effects::plugins`]; the window layer (`gui::plugins`)
//! hands them to the runtime (`crate::plugins`), which starts the processes.
//!
//! Events are found by looking at the state after every input
//! ([`Controller::take_effects`]), not by hooks in each command: a new play
//! (`Model::starts`) is `track_started` once it plays — a track restored
//! paused at start-up is announced when it first plays, without `resumed` —
//! and the play it replaced is `track_finished` when the engine reached its
//! end ([`player::Outcome::finished`]) or `track_skipped` when the user moved
//! on; Stop is `stopped` alone. `state` follows every change of the play
//! state, every new play and every seek; `rating_changed` follows the
//! ratings stored (`Effects::rated`), `playlist_changed` a playlist's items
//! or name (autoplaylists follow the library: `library_updated`).
//!
//! [`Effects::plugins`]: super::Effects::plugins
//! [`player::Outcome::finished`]: crate::app::player::Outcome::finished

use super::tree::TreeAction;
use super::{Controller, MenuSource};
use crate::app::commands::CommandPlace;
use crate::app::loader::AddMode;
use crate::app::menus;
use crate::app::model::{NowPlaying, PlayStatus};
use crate::app::playback;
use crate::app::plugins::{plan_error_text, status_message, too_many_tracks_text};
use crate::config::settings::limits::VOLUME_DB;
use crate::library::track::TrackInfo;
use crate::library::tree::Pick;
use crate::playlist::model::Playlist;
use crate::plugins::protocol::{now_playing_data, state_data};
use crate::plugins::{
    CommandConfig, CommandMode, Event, EventKind, PlayState, Request, TrackFields,
};
use crate::sys::d2d::Gfx;
use crate::ui::menu::Menu;
use serde_json::Value;
use std::borrow::Borrow;
use std::path::PathBuf;

/// The most `rating_changed` events one rating sends (many rows rated at
/// once).
pub const MAX_RATING_EVENTS: usize = 100;
/// The most tracks a custom command is given (a mode `all` command line
/// holds far fewer paths; more is a status bar message).
pub const MAX_COMMAND_TRACKS: usize = 1000;
/// Index of the Playback menu in the menu bar (`menus::menubar`).
const PLAYBACK_MENU: usize = 3;

/// What the window layer hands to the plugin runtime after an input.
#[derive(Debug, Default)]
pub struct PluginEffects {
    /// Events for the hooks and the plugin processes, in order.
    pub events: Vec<Event>,
    /// Custom commands to start (planned already: they can run).
    pub runs: Vec<CommandRun>,
}

/// A custom command chosen in a menu, with the tracks it is for.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandRun {
    /// Index in `[[plugins.command]]`.
    pub index: usize,
    pub tracks: Vec<TrackFields>,
}

/// The controller's plugin state.
#[derive(Debug, Default)]
pub struct Plugins {
    /// `[[plugins.command]]`, for the menus.
    commands: Vec<CommandConfig>,
    /// Events are wanted: hooks or plugin processes are configured.
    events: bool,
    watch: Watch,
}

/// The state at the last look.
#[derive(Debug, Default)]
struct Watch {
    /// The play announced with `track_started`: `Model::starts` then, and
    /// its fields.
    play: Option<(u64, TrackFields)>,
    status: PlayStatus,
    /// The playing track's position (where a skipped track was left).
    position_ms: u64,
    /// The engine reached the end of the playing track since the last look.
    finished: bool,
    /// `Player::seeks`.
    seeks: u64,
    /// The playlists whose changes are events (not autoplaylists).
    playlists: Vec<Mark>,
}

/// A playlist as the watch remembers it.
#[derive(Clone, Debug, PartialEq)]
struct Mark {
    id: u32,
    rev: u64,
    name: String,
    items: usize,
}

fn marks(playlists: &[Playlist]) -> Vec<Mark> {
    watched(playlists)
        .map(|p| Mark {
            id: p.file_id,
            rev: p.rev(),
            name: p.name.clone(),
            items: p.len(),
        })
        .collect()
}

fn watched(playlists: &[Playlist]) -> impl Iterator<Item = &Playlist> {
    playlists.iter().filter(|p| !p.is_read_only())
}

/// The playlists are as remembered (checked after every input: no copies).
fn unchanged(playlists: &[Playlist], marks: &[Mark]) -> bool {
    watched(playlists).count() == marks.len()
        && watched(playlists).zip(marks).all(|(p, m)| {
            p.file_id == m.id && p.rev() == m.rev && p.len() == m.items && p.name == m.name
        })
}

fn playlist_event(m: &Mark, closed: bool) -> Event {
    Event::new(EventKind::PlaylistChanged)
        .with("playlist", m.name.clone())
        .with("items", if closed { 0 } else { m.items })
        .with("closed", closed)
}

/// The fields of the playing track; a stream's title is its current one.
fn now_fields(n: &NowPlaying) -> TrackFields {
    let mut f = TrackFields::from_track(&n.info);
    if let Some(title) = n.stream_title.as_deref().filter(|t| !t.trim().is_empty()) {
        f.set("title", title.trim());
    }
    f
}

fn play_state(s: PlayStatus) -> PlayState {
    match s {
        PlayStatus::Playing => PlayState::Playing,
        PlayStatus::Paused => PlayState::Paused,
        PlayStatus::Stopped => PlayState::Stopped,
    }
}

/// `path#subsong` → (path, subsong).
fn split_key(key: &str) -> (&str, u32) {
    match key.rsplit_once('#') {
        Some((path, sub)) => match sub.parse() {
            Ok(sub) => (path, sub),
            Err(_) => (key, 0),
        },
        None => (key, 0),
    }
}

/// A stream address (rated streams have nothing to keep the rating in).
fn is_stream(path: &str) -> bool {
    let p = path.trim_start().to_ascii_lowercase();
    ["http://", "https://", "icy://"]
        .iter()
        .any(|s| p.starts_with(s))
}

impl Controller {
    /// The custom commands for the menus and whether player events are
    /// wanted (hooks or plugin processes are configured). The watch starts
    /// from the present state: nothing that happened before is announced.
    pub fn set_plugins(&mut self, commands: Vec<CommandConfig>, events: bool) {
        self.plugins.commands = commands;
        if events && !self.plugins.events {
            self.prime_plugin_watch();
        }
        self.plugins.events = events;
    }

    fn prime_plugin_watch(&mut self) {
        let m = &self.m;
        self.plugins.watch = Watch {
            play: m
                .now
                .as_ref()
                .filter(|_| m.status != PlayStatus::Stopped)
                .map(|n| (m.starts, now_fields(n))),
            status: m.status,
            position_ms: m.now.as_ref().map_or(0, |n| n.position_ms),
            finished: false,
            seeks: self.player.seeks(),
            playlists: marks(&m.playlists),
        };
    }

    /// The engine reached the end of the playing track (`audio_wake`).
    pub(super) fn note_track_finished(&mut self) {
        self.plugins.watch.finished = true;
    }

    /// The library's contents changed (a scan, the folder watcher, a folder
    /// removed): `library_updated`.
    pub fn library_updated(&mut self) {
        if self.plugins.events {
            self.fx
                .plugins
                .events
                .push(Event::new(EventKind::LibraryUpdated));
        }
    }

    /// Looks at the state since the last look and queues its events (from
    /// [`Controller::take_effects`]).
    pub(super) fn watch_plugins(&mut self) {
        if !self.plugins.events {
            return;
        }
        let mut out = Vec::new();
        self.rating_events(&mut out);
        self.playback_events(&mut out);
        self.playlist_events(&mut out);
        self.fx.plugins.events.extend(out);
    }

    fn rating_events(&self, out: &mut Vec<Event>) {
        for (keys, rating) in &self.fx.rated {
            for key in keys.iter().take(MAX_RATING_EVENTS) {
                let (path, sub) = split_key(key);
                let fields = self
                    .m
                    .store
                    .find(path, sub)
                    .and_then(|id| self.m.store.get(id))
                    .map(|t| TrackFields::from_track(t))
                    .unwrap_or_else(|| TrackFields::new().with("path", path));
                out.push(Event::track(EventKind::RatingChanged, fields).with("rating", *rating));
            }
        }
    }

    fn playback_events(&mut self, out: &mut Vec<Event>) {
        let m = &self.m;
        let w = &mut self.plugins.watch;
        let status = m.status;
        let current = m.now.as_ref().map(|_| m.starts);
        let position = m.now.as_ref().map_or(0, |n| n.position_ms);
        let finished = std::mem::take(&mut w.finished);
        // The announced play ended: finished, skipped, or stopped (below).
        let ended = w.play.take_if(|(starts, _)| current != Some(*starts));
        if let Some((_, fields)) = &ended {
            if finished {
                out.push(Event::track(EventKind::TrackFinished, fields.clone()));
            } else if current.is_some() {
                out.push(
                    Event::track(EventKind::TrackSkipped, fields.clone())
                        .with("position_ms", w.position_ms),
                );
            }
        }
        // A play is announced once it plays.
        let mut started = false;
        if let (None, Some(n), PlayStatus::Playing) = (&w.play, m.now.as_ref(), status) {
            let fields = now_fields(n);
            out.push(
                Event::track(EventKind::TrackStarted, fields.clone())
                    .with("position_ms", n.position_ms),
            );
            w.play = Some((m.starts, fields));
            started = true;
        }
        let changed = status != w.status;
        if changed {
            let announced = w.play.as_ref().map(|(_, f)| f.clone());
            match status {
                PlayStatus::Paused => {
                    if let Some(f) = announced {
                        out.push(Event::track(EventKind::Paused, f).with("position_ms", position));
                    }
                }
                PlayStatus::Playing if !started && w.status == PlayStatus::Paused => {
                    if let Some(f) = announced {
                        out.push(Event::track(EventKind::Resumed, f).with("position_ms", position));
                    }
                }
                PlayStatus::Stopped => {
                    if let Some((_, f)) = ended {
                        out.push(
                            Event::track(EventKind::Stopped, f).with("position_ms", w.position_ms),
                        );
                    }
                }
                PlayStatus::Playing => {}
            }
        }
        let seeks = self.player.seeks();
        if changed || started || seeks != w.seeks {
            let mut e = Event::state(play_state(status), position);
            if let Some(n) = m.now.as_ref() {
                e.fields = now_fields(n);
            }
            out.push(e);
        }
        w.status = status;
        w.seeks = seeks;
        w.position_ms = position;
    }

    fn playlist_events(&mut self, out: &mut Vec<Event>) {
        let w = &mut self.plugins.watch;
        if unchanged(&self.m.playlists, &w.playlists) {
            return;
        }
        // Moved tabs change only the order: no event.
        let now = marks(&self.m.playlists);
        for p in &now {
            if w.playlists.iter().find(|o| o.id == p.id) != Some(p) {
                out.push(playlist_event(p, false));
            }
        }
        for o in &w.playlists {
            if !now.iter().any(|p| p.id == o.id) {
                out.push(playlist_event(o, true));
            }
        }
        w.playlists = now;
    }

    // ----- custom commands --------------------------------------------------

    /// `menu` with the custom commands of its place at its end: the row
    /// context menu, the library tree context menu, the Playback menu.
    pub(super) fn with_custom_commands(&self, mut menu: Menu, source: MenuSource) -> Menu {
        if self.plugins.commands.is_empty() {
            return menu;
        }
        let (place, tracks) = match source {
            MenuSource::Row => (
                CommandPlace::Row,
                self.m
                    .active_playlist()
                    .is_some_and(|p| p.selected_count() > 0),
            ),
            MenuSource::Tree => (
                CommandPlace::Tree,
                matches!(
                    self.u.tree.selected_pick(),
                    Some(Pick::All) | Some(Pick::Group(..))
                ),
            ),
            MenuSource::MenuBar(PLAYBACK_MENU) => (CommandPlace::Playback, self.m.now.is_some()),
            _ => return menu,
        };
        menus::add_custom_commands(&mut menu, &self.plugins.commands, place, tracks);
        menu
    }

    /// `Cmd::CustomCommand`: custom command `index` chosen in the menu of
    /// `place`, for the selected rows, the tree node's tracks (once the
    /// library sends them) or the playing track.
    pub(super) fn custom_command(&mut self, gfx: &Gfx, index: u16, place: CommandPlace) {
        let i = usize::from(index);
        let Some(c) = self.plugins.commands.get(i) else {
            return;
        };
        if c.mode == CommandMode::None {
            self.queue_command(i, Vec::new());
            return;
        }
        match place {
            CommandPlace::Row => {
                let tracks = self.command_selection();
                self.run_command_on(i, &tracks);
            }
            CommandPlace::Tree => self.tree_action(gfx, TreeAction::Command(index)),
            CommandPlace::Playback => {
                let fields: Vec<TrackFields> = self.m.now.iter().map(now_fields).collect();
                self.queue_command(i, fields);
            }
        }
    }

    /// The selected rows' tracks (the focused row's without a selection),
    /// each file once, in playlist order.
    pub(super) fn command_selection(&self) -> Vec<std::sync::Arc<TrackInfo>> {
        let Some(p) = self.m.active_playlist() else {
            return Vec::new();
        };
        let mut rows = p.selected();
        if rows.is_empty() {
            rows.extend(p.focus);
        }
        let mut seen = std::collections::HashSet::new();
        rows.iter()
            .filter_map(|&i| p.items.get(i))
            .filter_map(|&id| self.m.store.get(id))
            .filter(|t| seen.insert(t.key().to_lowercase()))
            .cloned()
            .collect()
    }

    /// Custom command `index` for `tracks` (also the tree's answer).
    pub(super) fn run_command_on<T: Borrow<TrackInfo>>(&mut self, index: usize, tracks: &[T]) {
        let Some(c) = self.plugins.commands.get(index) else {
            return;
        };
        if tracks.len() > MAX_COMMAND_TRACKS {
            let text = too_many_tracks_text(
                crate::i18n::lang(),
                c.name.trim(),
                tracks.len(),
                MAX_COMMAND_TRACKS,
            );
            self.message(text);
            return;
        }
        let fields = tracks
            .iter()
            .map(|t| TrackFields::from_track(t.borrow()))
            .collect();
        self.queue_command(index, fields);
    }

    /// Plans the command (a problem is a status bar message) and hands it to
    /// the window layer, which starts it.
    fn queue_command(&mut self, index: usize, tracks: Vec<TrackFields>) {
        let Some(c) = self.plugins.commands.get(index) else {
            return;
        };
        match c.plan(&tracks) {
            Ok(_) => self.fx.plugins.runs.push(CommandRun { index, tracks }),
            Err(e) => {
                let text = plan_error_text(crate::i18n::lang(), c.name.trim(), &e);
                self.message(text);
            }
        }
    }

    // ----- requests ---------------------------------------------------------

    /// Carries out request `req` of plugin process `plugin` and gives what
    /// its result carries: `data` (`null` for the commands that only act) or
    /// an error. Errors are English like the rest of the protocol: programs
    /// read them.
    pub fn plugin_request(
        &mut self,
        gfx: &Gfx,
        plugin: &str,
        req: &Request,
    ) -> Result<Value, String> {
        use crate::app::commands::Cmd;
        match req {
            Request::Play => {
                if self.m.status != PlayStatus::Playing {
                    self.exec(gfx, Cmd::Play);
                }
                if self.m.status == PlayStatus::Playing {
                    Ok(Value::Null)
                } else {
                    Err("nothing to play".into())
                }
            }
            // Pause toggles in Lorem; a plugin's pause only pauses.
            Request::Pause => {
                if self.m.status == PlayStatus::Playing {
                    self.exec(gfx, Cmd::Pause);
                }
                Ok(Value::Null)
            }
            Request::PlayPause => self.act(gfx, Cmd::PlayPause),
            Request::Stop => self.act(gfx, Cmd::Stop),
            Request::Next => self.act(gfx, Cmd::Next),
            Request::Previous => self.act(gfx, Cmd::Previous),
            Request::Seek { position_ms } => {
                if self.m.now.is_none() || self.m.status == PlayStatus::Stopped {
                    return Err("nothing is playing".into());
                }
                if !playback::can_seek(&self.m) {
                    return Err("the playing track cannot seek".into());
                }
                self.seek_ms(*position_ms);
                Ok(Value::Null)
            }
            Request::SetVolume { db } => {
                if playback::set_volume_db(&mut self.m, *db) {
                    self.player.set_volume(self.m.engine_volume_db());
                    self.dirty(self.f.toolbar.volume);
                    self.dirty_mute();
                }
                Ok(Value::Null)
            }
            // As the `/enqueue` switch: loaded in the background.
            Request::Enqueue { paths } => {
                let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
                self.fx.load.push((paths, AddMode::Enqueue));
                Ok(Value::Null)
            }
            Request::Rate { path, rating } => self.rate_path(path, *rating),
            Request::Status { text } => {
                self.message(status_message(crate::i18n::lang(), plugin, text));
                Ok(Value::Null)
            }
            Request::GetNowPlaying => {
                self.fresh_position();
                let now = self.m.now.as_ref();
                let fields = now.map(now_fields);
                let position = now.map_or(0, |n| n.position_ms);
                Ok(now_playing_data(fields.as_ref(), position))
            }
            Request::GetState => {
                self.fresh_position();
                let position = self.m.now.as_ref().map_or(0, |n| n.position_ms);
                // Muted is −∞ dB, which JSON cannot carry: the bottom of
                // the range.
                let db = self.m.volume_db.max(VOLUME_DB.0);
                Ok(state_data(play_state(self.m.status), position, db))
            }
        }
    }

    fn act(&mut self, gfx: &Gfx, cmd: crate::app::commands::Cmd) -> Result<Value, String> {
        self.exec(gfx, cmd);
        Ok(Value::Null)
    }

    /// The engine's position into the model (requests read it between the
    /// once-a-second ticks).
    fn fresh_position(&mut self) {
        let now = (self.clock)();
        if self.player.tick(&mut self.m, now) {
            self.dirty(self.f.toolbar.seek);
            self.dirty_status();
        }
    }

    /// `rate`: the track at `path` gets `rating` (0 clears it) in the
    /// playlists and in the library, as a rating from the row menu.
    fn rate_path(&mut self, path: &str, rating: u8) -> Result<Value, String> {
        let path = path.trim();
        if is_stream(path) {
            return Err("streams cannot be rated".into());
        }
        let rating = rating.min(5);
        let key = match self
            .m
            .store
            .find(path, 0)
            .and_then(|id| self.m.store.get(id))
        {
            Some(t) => {
                let key = t.key();
                if t.rating != rating {
                    let mut t = TrackInfo::clone(t);
                    t.rating = rating;
                    self.m.store.upsert(t);
                    self.u.invalidate_lists();
                    self.m.forget_durations();
                    self.redraw_all();
                }
                key
            }
            // Not in a playlist: the library still takes it.
            None => format!("{path}#0"),
        };
        self.fx.rated.push((vec![key], rating));
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::commands::Cmd;
    use crate::app::model::Model;
    use crate::plugins::ShowIn;
    use crate::ui::menu::Action;
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};

    fn controller() -> (Controller, Gfx) {
        let gfx = Gfx::new().expect("gfx");
        let mut c = Controller::new(
            Model::demo(PlayStatus::Stopped),
            UiState::new(ThemeMode::Light, SystemTheme::default()),
        );
        c.layout(&gfx, 1280, 769);
        c.take_effects();
        (c, gfx)
    }

    /// The kinds of the events queued since the last call.
    fn kinds(c: &mut Controller) -> Vec<EventKind> {
        c.take_effects()
            .plugins
            .events
            .iter()
            .map(|e| e.kind)
            .collect()
    }

    fn command(name: &str, show_in: Vec<ShowIn>) -> CommandConfig {
        CommandConfig {
            name: name.into(),
            program: "x.exe".into(),
            show_in,
            ..CommandConfig::default()
        }
    }

    #[test]
    fn nothing_is_watched_without_hooks_or_processes() {
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        c.exec(&gfx, Cmd::Play);
        c.library_updated();
        assert!(c.take_effects().plugins.events.is_empty());
    }

    #[test]
    fn playback_changes_become_events() {
        use EventKind::*;
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        c.set_plugins(Vec::new(), true);
        assert!(kinds(&mut c).is_empty(), "the present state is not news");
        c.exec(&gfx, Cmd::Play);
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(
            ev.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [TrackStarted, State]
        );
        let title = c.m.now.as_ref().map(|n| n.info.display_title());
        assert_eq!(ev[0].fields.get("title").map(str::to_string), title);
        assert_eq!(ev[1].extra.get("state"), Some(&Value::from("playing")));
        c.exec(&gfx, Cmd::Pause);
        assert_eq!(kinds(&mut c), [Paused, State]);
        c.exec(&gfx, Cmd::Pause);
        assert_eq!(kinds(&mut c), [Resumed, State]);
        // The user moves on: the track was skipped.
        c.exec(&gfx, Cmd::Next);
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(
            ev.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [TrackSkipped, TrackStarted, State]
        );
        assert_eq!(ev[0].fields.get("title").map(str::to_string), title);
        assert!(ev[0].extra.contains_key("position_ms"));
        // The engine reaches the end and goes on: finished.
        c.note_track_finished();
        c.exec(&gfx, Cmd::Next);
        assert_eq!(kinds(&mut c), [TrackFinished, TrackStarted, State]);
        // A seek: the new position.
        c.seek_ms(30_000);
        let fx = c.take_effects();
        assert_eq!(fx.plugins.events.len(), 1);
        assert_eq!(fx.plugins.events[0].kind, State);
        assert_eq!(
            fx.plugins.events[0].extra.get("position_ms"),
            Some(&Value::from(30_000u64))
        );
        // Stop: stopped alone (not skipped).
        c.exec(&gfx, Cmd::Stop);
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(
            ev.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [Stopped, State]
        );
        assert!(!ev[0].fields.is_empty(), "the stopped track");
        assert_eq!(ev[1].extra.get("state"), Some(&Value::from("stopped")));
        // Nothing changed: nothing to say.
        assert!(kinds(&mut c).is_empty());
    }

    /// A track restored paused at start-up is announced when it first plays.
    #[test]
    fn a_resumed_track_is_announced_when_it_plays() {
        use EventKind::*;
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        c.set_plugins(Vec::new(), true);
        assert!(playback::resume_at(&mut c.m, 0, 2, 5000));
        assert_eq!(kinds(&mut c), [State], "paused, not started");
        c.exec(&gfx, Cmd::Play);
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(
            ev.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [TrackStarted, State]
        );
        assert_eq!(ev[0].extra.get("position_ms"), Some(&Value::from(5000u64)));
    }

    #[test]
    fn ratings_playlists_and_the_library_become_events() {
        use EventKind::*;
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        c.set_plugins(Vec::new(), true);
        if let Some(p) = c.m.active_playlist_mut() {
            p.click(1);
        }
        c.exec(&gfx, Cmd::Rate(4));
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, RatingChanged);
        assert_eq!(ev[0].extra.get("rating"), Some(&Value::from(4u8)));
        assert_eq!(ev[0].fields.get("rating"), Some("4"));
        // A new playlist, then the active one loses a row.
        c.exec(&gfx, Cmd::NewPlaylist);
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(
            ev.iter().map(|e| e.kind).collect::<Vec<_>>(),
            [PlaylistChanged]
        );
        assert_eq!(ev[0].extra.get("items"), Some(&Value::from(0)));
        assert_eq!(ev[0].extra.get("closed"), Some(&Value::from(false)));
        let name =
            c.m.active_playlist()
                .map(|p| p.name.clone())
                .unwrap_or_default();
        c.exec(&gfx, Cmd::ClosePlaylist);
        let fx = c.take_effects();
        let ev = &fx.plugins.events;
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].extra.get("playlist"), Some(&Value::from(name)));
        assert_eq!(ev[0].extra.get("closed"), Some(&Value::from(true)));
        c.library_updated();
        assert_eq!(kinds(&mut c), [LibraryUpdated]);
    }

    #[test]
    fn requests_map_onto_commands() {
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        // Nothing playing: nothing to seek in or report.
        assert_eq!(
            c.plugin_request(&gfx, "p", &Request::GetNowPlaying),
            Ok(Value::Null)
        );
        assert!(c
            .plugin_request(&gfx, "p", &Request::Seek { position_ms: 1 })
            .is_err());
        assert_eq!(c.plugin_request(&gfx, "p", &Request::Play), Ok(Value::Null));
        assert_eq!(c.m.status, PlayStatus::Playing);
        // `play` while playing does not restart; `pause` only pauses.
        let starts = c.m.starts;
        assert_eq!(c.plugin_request(&gfx, "p", &Request::Play), Ok(Value::Null));
        assert_eq!(c.m.starts, starts);
        c.plugin_request(&gfx, "p", &Request::Pause).expect("pause");
        assert_eq!(c.m.status, PlayStatus::Paused);
        c.plugin_request(&gfx, "p", &Request::Pause).expect("pause");
        assert_eq!(c.m.status, PlayStatus::Paused, "pause does not toggle");
        c.plugin_request(&gfx, "p", &Request::PlayPause)
            .expect("playpause");
        assert_eq!(c.m.status, PlayStatus::Playing);
        let item = c.m.now.as_ref().and_then(|n| n.item);
        c.plugin_request(&gfx, "p", &Request::Next).expect("next");
        assert_ne!(c.m.now.as_ref().and_then(|n| n.item), item);
        c.plugin_request(&gfx, "p", &Request::Previous)
            .expect("previous");
        assert_eq!(c.m.now.as_ref().and_then(|n| n.item), item);
        c.plugin_request(
            &gfx,
            "p",
            &Request::Seek {
                position_ms: 61_000,
            },
        )
        .expect("seek");
        assert_eq!(c.m.now.as_ref().map(|n| n.position_ms), Some(61_000));
        c.plugin_request(&gfx, "p", &Request::SetVolume { db: -12.0 })
            .expect("volume");
        assert_eq!(c.m.volume_db, -12.0);
        let state = c
            .plugin_request(&gfx, "p", &Request::GetState)
            .expect("state");
        assert_eq!(state["state"], "playing");
        assert_eq!(state["position_ms"], 61_000);
        assert_eq!(state["volume_db"], -12.0);
        let now = c
            .plugin_request(&gfx, "p", &Request::GetNowPlaying)
            .expect("now playing");
        let title = c.m.now.as_ref().map(|n| n.info.display_title());
        assert_eq!(now["track"]["title"].as_str().map(str::to_string), title);
        // Status text: the status bar, with the plugin's name.
        c.plugin_request(
            &gfx,
            "scrobbler",
            &Request::Status {
                text: "3 plays sent".into(),
            },
        )
        .expect("status");
        assert_eq!(
            c.u.message.as_ref().map(|(t, _)| t.as_str()),
            Some("scrobbler: 3 plays sent")
        );
        // Enqueue: a background load, as the `/enqueue` switch.
        c.take_effects();
        c.plugin_request(
            &gfx,
            "p",
            &Request::Enqueue {
                paths: vec![r"C:\Music\a.flac".into()],
            },
        )
        .expect("enqueue");
        let fx = c.take_effects();
        assert_eq!(
            fx.load,
            [(vec![PathBuf::from(r"C:\Music\a.flac")], AddMode::Enqueue)]
        );
        // Rate: the store and the library.
        let path =
            c.m.now
                .as_ref()
                .map(|n| n.info.path.clone())
                .unwrap_or_default();
        c.plugin_request(
            &gfx,
            "p",
            &Request::Rate {
                path: path.clone(),
                rating: 5,
            },
        )
        .expect("rate");
        let fx = c.take_effects();
        assert_eq!(fx.rated, [(vec![format!("{path}#0")], 5)]);
        let id = c.m.store.find(&path, 0).expect("in the store");
        assert_eq!(c.m.store.get(id).map(|t| t.rating), Some(5));
        assert!(c
            .plugin_request(
                &gfx,
                "p",
                &Request::Rate {
                    path: "https://radio.example/stream".into(),
                    rating: 3,
                },
            )
            .is_err());
        c.plugin_request(&gfx, "p", &Request::Stop).expect("stop");
        assert_eq!(c.m.status, PlayStatus::Stopped);
        let state = c
            .plugin_request(&gfx, "p", &Request::GetState)
            .expect("state");
        assert_eq!(state["state"], "stopped");
    }

    #[test]
    fn custom_commands_are_in_their_menus_and_run_with_their_tracks() {
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        c.set_plugins(
            vec![
                command("Tag editor", vec![ShowIn::Row, ShowIn::Playback]),
                CommandConfig {
                    mode: CommandMode::All,
                    track_args: vec!["%path%".into()],
                    ..command("All at once", vec![ShowIn::Row])
                },
            ],
            false,
        );
        if let Some(p) = c.m.active_playlist_mut() {
            p.click(1);
            p.shift_click(3, false);
        }
        let menu = c.with_custom_commands(Menu::new(Vec::new()), MenuSource::Row);
        let actions: Vec<&Action> = menu.items.iter().map(|i| &i.action).collect();
        assert_eq!(
            actions,
            [
                &Action::Separator,
                &Action::Cmd(Cmd::CustomCommand(0, CommandPlace::Row)),
                &Action::Cmd(Cmd::CustomCommand(1, CommandPlace::Row)),
            ]
        );
        // Not in the tree menu; in the Playback menu only the first.
        let tree = c.with_custom_commands(Menu::new(Vec::new()), MenuSource::Tree);
        assert!(tree.items.is_empty());
        let playback =
            c.with_custom_commands(Menu::new(Vec::new()), MenuSource::MenuBar(PLAYBACK_MENU));
        assert_eq!(playback.items.len(), 2);
        assert!(!playback.items[1].enabled, "nothing plays");
        // Row: the three selected tracks.
        c.exec(&gfx, Cmd::CustomCommand(1, CommandPlace::Row));
        let fx = c.take_effects();
        assert_eq!(fx.plugins.runs.len(), 1);
        assert_eq!(fx.plugins.runs[0].index, 1);
        assert_eq!(fx.plugins.runs[0].tracks.len(), 3);
        // Playback with nothing playing: a status bar message.
        c.exec(&gfx, Cmd::CustomCommand(0, CommandPlace::Playback));
        let fx = c.take_effects();
        assert!(fx.plugins.runs.is_empty());
        assert_eq!(
            c.u.message.as_ref().map(|(t, _)| t.as_str()),
            Some("Tag editor: no tracks")
        );
        c.exec(&gfx, Cmd::Play);
        c.exec(&gfx, Cmd::CustomCommand(0, CommandPlace::Playback));
        let fx = c.take_effects();
        assert_eq!(fx.plugins.runs.len(), 1);
        let title = c.m.now.as_ref().map(|n| n.info.display_title());
        assert_eq!(
            fx.plugins.runs[0].tracks[0]
                .get("title")
                .map(str::to_string),
            title
        );
        // An index the configuration no longer has: nothing.
        c.exec(&gfx, Cmd::CustomCommand(9, CommandPlace::Row));
        assert!(c.take_effects().plugins.runs.is_empty());
    }

    /// The tree's node: its tracks (from the store without a library).
    #[test]
    fn a_tree_command_gets_the_nodes_tracks() {
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, gfx) = controller();
        c.u.tree = crate::app::fixture::demo_tree(&c.m.store, c.u.tree.view());
        c.set_plugins(vec![command("Edit tags", vec![ShowIn::Tree])], false);
        assert!(c.u.tree.select_row(1), "an artist");
        let artist = c.u.tree.selected_label().map(str::to_string);
        let menu = c.with_custom_commands(Menu::new(Vec::new()), MenuSource::Tree);
        assert_eq!(menu.items.len(), 2);
        assert!(menu.items[1].enabled);
        c.exec(&gfx, Cmd::CustomCommand(0, CommandPlace::Tree));
        let fx = c.take_effects();
        assert_eq!(fx.plugins.runs.len(), 1);
        let tracks = &fx.plugins.runs[0].tracks;
        assert!(!tracks.is_empty());
        for t in tracks {
            assert_eq!(t.get("artist").map(str::to_string), artist);
        }
    }

    #[test]
    fn moved_tabs_are_not_playlist_changes() {
        let _com = crate::sys::com::ComGuard::mta();
        let (mut c, _gfx) = controller();
        c.set_plugins(Vec::new(), true);
        c.m.playlists.swap(0, 1);
        assert!(kinds(&mut c).is_empty());
        if let Some(p) = c.m.playlists.get_mut(1) {
            p.name = "Renamed".into();
        }
        assert_eq!(kinds(&mut c), [EventKind::PlaylistChanged]);
    }

    #[test]
    fn the_playback_menu_index_is_the_playback_menu() {
        let _com = crate::sys::com::ComGuard::mta();
        let (c, _gfx) = controller();
        let menu = menus::menubar(PLAYBACK_MENU, &c.menu_env());
        assert!(
            menu.items
                .iter()
                .any(|i| i.action == Action::Cmd(Cmd::PlayPause)
                    || i.action == Action::Cmd(Cmd::Stop))
        );
    }

    #[test]
    fn keys_split_into_path_and_subsong() {
        assert_eq!(split_key(r"C:\a.flac#0"), (r"C:\a.flac", 0));
        assert_eq!(split_key(r"C:\a.cue#3"), (r"C:\a.cue", 3));
        assert_eq!(split_key(r"C:\odd#name.flac"), (r"C:\odd#name.flac", 0));
        assert!(is_stream(" HTTPS://x"));
        assert!(!is_stream(r"C:\http\a.flac"));
    }
}
