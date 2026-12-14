//! `state.toml`: window placement, splitter positions, view toggles and the
//! resume point (README §8.1 "Kaldığı yerden devam"). Written by the app;
//! anything unreadable falls back to the defaults.

use super::file;
use super::settings::config_enum;
use crate::geom::Rect;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// DPI of a 100 % display; the default [`WindowState::dpi`].
pub const BASE_DPI: u32 = 96;

/// Everything in `state.toml`. Read with [`State::load`], write with
/// [`State::save`] (at exit and every 30 s, README §8.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub window: WindowState,
    pub layout: LayoutState,
    pub view: ViewState,
    pub resume: ResumeState,
    /// `[lyrics_window]`: layout A's Lyrics window (§7.7), restored rect.
    pub lyrics_window: WindowState,
    /// `[mini_player]`: the mini player window (Faz 24), restored rect.
    pub mini_player: WindowState,
    /// `[update]`: the update check (README §16).
    pub update: UpdateState,
    /// `[lastfm]`: the connected Last.fm account (§16); left out while empty.
    #[serde(skip_serializing_if = "LastFmState::is_empty")]
    pub lastfm: LastFmState,
    /// `[prefs]`: Preferences values the §17.1 `config.toml` schema has no key
    /// for (§17.2).
    pub prefs: PrefsState,
    /// `[custom_layout]`: the custom layout (Faz 20); left out while unset.
    #[serde(skip_serializing_if = "CustomLayoutState::is_empty")]
    pub custom_layout: CustomLayoutState,
    /// `[filter_panel]`: the custom layout's filter panel (Faz 32b); left out
    /// while unset.
    #[serde(skip_serializing_if = "FilterPanelState::is_empty")]
    pub filter_panel: FilterPanelState,
    /// `[visualization]`: the visualization panels' options (Faz 32); left out
    /// while unset.
    #[serde(skip_serializing_if = "VisualizationState::is_empty")]
    pub visualization: VisualizationState,
    /// `[album_grid]`: the album grid's order and tile size (Faz 35); left
    /// out while unset.
    #[serde(skip_serializing_if = "AlbumGridState::is_empty")]
    pub album_grid: AlbumGridState,
    /// `[playlist_manager]`: the playlist manager's order and docked width
    /// (Faz 40); left out while unset.
    #[serde(skip_serializing_if = "PlaylistManagerState::is_empty")]
    pub playlist_manager: PlaylistManagerState,
    /// `[converter]`: the converter window's choices (Faz 21); left out while unset.
    #[serde(skip_serializing_if = "ConverterState::is_empty")]
    pub converter: ConverterState,
    /// `[organizer]`: the file organizer window's choices (Faz 22); left out
    /// while unset.
    #[serde(skip_serializing_if = "OrganizerState::is_empty")]
    pub organizer: OrganizerState,
    /// `[bulk_tags]`: the bulk tag editor's operations (Faz 28); left out
    /// while there are none.
    #[serde(skip_serializing_if = "BulkTagsState::is_empty")]
    pub bulk_tags: BulkTagsState,
}

/// `[bulk_tags]`: the operations of the bulk tag editor in their order, one
/// `[[bulk_tags.ops]]` table each (Faz 28).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BulkTagsState {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ops: Vec<BulkOpState>,
}

impl BulkTagsState {
    fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// One bulk tag operation: its kind (`set`, `replace`, `case`, `number`,
/// `fill_down`, `from_file_name`, `tidy`, `copy`, `swap`, `remove`) and the
/// values that kind uses (the others are left out). `field` is a field name
/// (empty: every field), `field2` the second field of `copy` / `swap`, `text`
/// the value, the text to find or the pattern, `text2` the replacement; `case`
/// is `title`, `upper`, `lower` or `sentence`, `lang` `english`, `turkish` or
/// `auto`, `restart` `never`, `disc` or `album`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BulkOpState {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only_if_empty: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regex: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_case: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quotes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashes: Option<bool>,
}

/// `[organizer]`: what the file organizer does (`move`, `copy`, `rename`), the
/// folder, the pattern, what to do with existing files (`skip`, `overwrite`,
/// `keep_both`), whether side files and folder files go along and whether
/// emptied folders are removed (Faz 22).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrganizerState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_files: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_files: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_empty: Option<bool>,
}

impl OrganizerState {
    fn is_empty(&self) -> bool {
        *self == OrganizerState::default()
    }
}

/// `[converter]`: the output format (`flac`, `wav`, `alac`, `wavpack`, `ape`,
/// `opus`, `aac`, `he_aac`, `mp3`, `wma`), folder, file name template, what to
/// do with existing files (`skip`, `overwrite`, `keep_both`) and, in
/// `[converter.quality]`, the quality last chosen for each format (Faz 21).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConverterState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub quality: BTreeMap<String, u32>,
}

impl ConverterState {
    fn is_empty(&self) -> bool {
        *self == ConverterState::default()
    }
}

/// `[custom_layout]`: the panel of each place of the custom layout (`library`,
/// `art`, `properties`, `lyrics`, or empty for none), the playlist rows
/// (`compact` / `detailed`), the column widths and upper panel heights in
/// 96-DPI units, and whether its lyrics panel is shown (Faz 20).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomLayoutState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_bottom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_top: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_bottom: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub density: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_top_h: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_top_h: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lyrics: Option<bool>,
}

impl CustomLayoutState {
    fn is_empty(&self) -> bool {
        *self == CustomLayoutState::default()
    }
}

/// `[filter_panel]`: the search box text (Faz 32c) and the lists of the custom
/// layout's filter panel top to bottom, one `[[filter_panel.lists]]` table each
/// (Faz 32b).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterPanelState {
    /// As typed; left out when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub search: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<FilterListState>,
}

impl FilterPanelState {
    fn is_empty(&self) -> bool {
        self.lists.is_empty() && self.search.is_empty()
    }
}

/// One filter list: its field (`genre`, `album_artist`, `artist`, `composer`,
/// `album`, `year`, `codec`) and the selected values as shown (`""`: the tracks
/// without the field); none selected is All.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterListState {
    pub field: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
}

/// `[album_grid]`: the album grid's order (`album`, `album_artist`, `year`,
/// `added`) and tile size (`small`, `medium`, `large`), shared by the custom
/// layout's panel and View › Album grid (Faz 35). Other values fall back to
/// the defaults (album, medium).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlbumGridState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
}

impl AlbumGridState {
    fn is_empty(&self) -> bool {
        *self == AlbumGridState::default()
    }
}

/// `[playlist_manager]`: the playlist manager's order (`name`, `tracks`,
/// `created`; manual, the tab order, is left out) and the docked pane's width
/// in layouts A and B (design pixels; left out at its default), shared by the
/// custom layout's panel and View › Playlist manager (Faz 40). Other values
/// fall back to the defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistManagerState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
}

impl PlaylistManagerState {
    fn is_empty(&self) -> bool {
        *self == PlaylistManagerState::default()
    }
}

/// `[visualization]`: the options of the custom layout's visualization panels
/// (Faz 32, their context menus): spectrum bars (0 follows the width, else 16,
/// 32, 64 or 128), held peaks and ranges in dB of the spectrum, the peak meter and
/// the spectrogram, the oscilloscope's channels (`mono` / `stereo`) and time span
/// in milliseconds. Values the menus do not offer fall back to the defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisualizationState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectrum_bars: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectrum_peaks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectrum_range_db: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meter_peaks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meter_range_db: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spectrogram_range_db: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_channels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_ms: Option<u8>,
}

impl VisualizationState {
    fn is_empty(&self) -> bool {
        *self == VisualizationState::default()
    }
}

config_enum! {
    /// `prefs.log_level`: Preferences › Advanced › Log level.
    pub enum LogLevel {
        Error = "error",
        Warn = "warn",
        #[default]
        Info = "info",
        Debug = "debug",
    }
}

impl From<LogLevel> for crate::util::log::Level {
    fn from(l: LogLevel) -> crate::util::log::Level {
        use crate::util::log::Level;
        match l {
            LogLevel::Error => Level::Error,
            LogLevel::Warn => Level::Warn,
            LogLevel::Info => Level::Info,
            LogLevel::Debug => Level::Debug,
        }
    }
}

impl From<crate::util::log::Level> for LogLevel {
    fn from(l: crate::util::log::Level) -> LogLevel {
        use crate::util::log::Level;
        match l {
            Level::Error => LogLevel::Error,
            Level::Warn => LogLevel::Warn,
            Level::Info => LogLevel::Info,
            Level::Debug => LogLevel::Debug,
        }
    }
}

/// `[prefs]`: Advanced › Log level and Playback › "Stop after current" kept on
/// (README §17.2), with the toggle itself while it is kept.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrefsState {
    pub log_level: LogLevel,
    /// "Stop after current" stays on after it has stopped playback, and across
    /// restarts, instead of switching itself off.
    pub keep_stop_after_current: bool,
    /// "Stop after current" was on when the state was saved; restored only
    /// with `keep_stop_after_current`.
    pub stop_after_current: bool,
}

impl State {
    /// The log level `state.toml` asks for (`Info` when it is missing or
    /// unreadable). Read before the logger starts, so it logs nothing itself.
    pub fn log_level(path: &Path) -> crate::util::log::Level {
        State::load(path).prefs.log_level.into()
    }
}

/// `[update]`: when GitHub was last asked for the latest release, and the
/// newest release seen that was newer than the build that saw it (shown again
/// at start-up until this build is at least that new).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateState {
    /// Unix time (s) of the last successful check; 0 = never.
    pub last_check: i64,
    /// `tag_name` of that release (`v0.2.0`); empty when none is known.
    pub tag: String,
    /// Its release page.
    pub url: String,
}

/// `[lastfm]`: the name of the connected Last.fm account, shown in Preferences
/// as "Connected as <user>" (the session key is in `config.toml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastFmState {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
}

impl LastFmState {
    fn is_empty(&self) -> bool {
        self.user.is_empty()
    }
}

/// `[window]`: the restored (not maximized) window rect in physical pixels,
/// as saved at `dpi`. Unset values are left out of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<i32>,
    pub maximized: bool,
    /// DPI the rect was saved at; scale the rect when the window opens on a
    /// monitor with another DPI. Never 0 after [`State::load`].
    pub dpi: u32,
}

impl Default for WindowState {
    fn default() -> WindowState {
        WindowState {
            x: None,
            y: None,
            w: None,
            h: None,
            maximized: false,
            dpi: BASE_DPI,
        }
    }
}

impl WindowState {
    /// The saved rect when all four values are set and the size is positive.
    pub fn rect(&self) -> Option<Rect> {
        match (self.x, self.y, self.w, self.h) {
            (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => Some(Rect::new(x, y, w, h)),
            _ => None,
        }
    }

    /// Stores the restored window rect (physical pixels) and the DPI it was
    /// measured at.
    pub fn set_rect(&mut self, rect: Rect, dpi: u32) {
        self.x = Some(rect.x);
        self.y = Some(rect.y);
        self.w = Some(rect.w);
        self.h = Some(rect.h);
        self.dpi = dpi;
    }
}

/// `[layout]`: splitter positions in 96-DPI units; `None` = the layout's
/// default. Unset values are left out of the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutState {
    /// Layout A: side panel width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_w: Option<i32>,
    /// Layout A: album art height.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_h: Option<i32>,
    /// Layout B: library tree width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lib_w: Option<i32>,
    /// Layout B: right panel width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_w: Option<i32>,
    /// Layout B: album art height in the right panel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_b_h: Option<i32>,
}

/// `[view]`: View menu toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    pub status_bar: bool,
    pub always_on_top: bool,
    /// Layout A: the Lyrics window is open.
    pub lyrics_visible: bool,
    /// Layout B: the lyrics panel under the album art is shown.
    pub lyrics_panel: bool,
    /// The seekbar shows the playing track's waveform (Faz 25).
    pub waveform_seekbar: bool,
    /// The mini player window is open (Faz 24).
    pub mini_player: bool,
    /// View › Album grid: the album grid in place of the playlist (Faz 35).
    pub album_grid: bool,
    /// View › Playlist manager: docked beside the playlist in layouts A and B
    /// (Faz 40); written only when on.
    #[serde(skip_serializing_if = "is_false")]
    pub playlist_manager: bool,
    /// View › Toolbar (Faz 41): written only while the toolbar is hidden.
    #[serde(skip_serializing_if = "is_true")]
    pub toolbar: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(v: &bool) -> bool {
    *v
}

impl Default for ViewState {
    fn default() -> ViewState {
        ViewState {
            status_bar: true,
            always_on_top: false,
            lyrics_visible: false,
            lyrics_panel: true,
            waveform_seekbar: true,
            mini_player: false,
            album_grid: false,
            playlist_manager: false,
            toolbar: true,
        }
    }
}

config_enum! {
    /// `resume.status`: what the player was doing when the state was saved.
    pub enum ResumeStatus {
        Playing = "playing",
        Paused = "paused",
        #[default]
        Stopped = "stopped",
    }
}

/// `[resume]`: the track to reopen, paused, on startup (README §8.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeState {
    /// Index of the playlist that was playing.
    pub playlist: usize,
    /// Item index in that playlist; may be stale, so check it against `path`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<usize>,
    /// Path (or URL) of the track; empty = nothing to resume.
    pub path: String,
    /// Subsong (CUE track) number; 0 for a whole file.
    pub subsong: u32,
    pub position_ms: u64,
    pub status: ResumeStatus,
}

/// First line of a saved `state.toml`.
const HEADER: &str = "# Lorem window and playback state, written automatically.\n\n";

impl State {
    /// Reads `state.toml`; never fails. A missing or corrupt file gives the
    /// defaults; a value of the wrong type or range takes its default alone.
    pub fn load(path: &Path) -> State {
        let Some(mut doc) = file::read(path)
            .ok()
            .flatten()
            .and_then(|b| file::parse(&b))
        else {
            return State::default();
        };
        file::drop_invalid::<State>(&mut doc, |_, _, _| {});
        let mut state = State::deserialize(toml::Value::Table(doc)).unwrap_or_default();
        if state.window.dpi == 0 {
            state.window.dpi = BASE_DPI;
        }
        state
    }

    /// Writes the state atomically (`state.toml.tmp` then a rename); creates
    /// the folder when missing.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let body = toml::to_string(self).map_err(io::Error::other)?;
        file::write_atomic(path, &format!("{HEADER}{body}"))
    }

    /// There is a track to reopen: a path, and it was playing or paused.
    pub fn has_resume(&self) -> bool {
        !self.resume.path.is_empty() && self.resume.status != ResumeStatus::Stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::file::TempDir;

    fn sample() -> State {
        let mut s = State::default();
        s.window.set_rect(Rect::new(-8, 20, 1280, 800), 168);
        s.window.maximized = true;
        s.layout = LayoutState {
            side_w: Some(240),
            art_h: Some(200),
            lib_w: None,
            right_w: Some(300),
            art_b_h: Some(320),
        };
        s.view = ViewState {
            status_bar: false,
            always_on_top: true,
            lyrics_visible: true,
            lyrics_panel: false,
            waveform_seekbar: false,
            mini_player: true,
            album_grid: true,
            playlist_manager: true,
            toolbar: false,
        };
        s.mini_player.set_rect(Rect::new(1500, 900, 570, 176), 144);
        s.resume = ResumeState {
            playlist: 2,
            item: Some(17),
            path: r"C:\Müzik\Harbour Lights.flac".to_owned(),
            subsong: 3,
            position_ms: 83_000,
            status: ResumeStatus::Paused,
        };
        s.update = UpdateState {
            last_check: 1_765_000_000,
            tag: "v0.2.0".to_owned(),
            url: "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0".to_owned(),
        };
        s.lastfm.user = "test-user".to_owned();
        s.prefs = PrefsState {
            log_level: LogLevel::Debug,
            keep_stop_after_current: true,
            stop_after_current: true,
        };
        s
    }

    #[test]
    fn round_trip() {
        let dir = TempDir::new("state-round-trip");
        let path = dir.path("state.toml");
        let s = sample();
        s.save(&path).expect("save");
        assert!(!dir.path("state.toml.tmp").exists());
        assert_eq!(State::load(&path), s);

        // Unset values are left out and read back as unset.
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: toml::Table = toml::from_str(&text).expect("TOML");
        assert!(doc["window"].get("x").is_none());
        assert!(doc["layout"].as_table().is_some_and(|t| t.is_empty()));
        assert!(doc["resume"].get("item").is_none());
        assert_eq!(doc["resume"]["status"].as_str(), Some("stopped"));
        assert_eq!(doc["view"]["status_bar"].as_bool(), Some(true));
        assert_eq!(doc["update"]["last_check"].as_integer(), Some(0));
        assert!(doc.get("lastfm").is_none());
        assert_eq!(doc["prefs"]["log_level"].as_str(), Some("info"));
        assert_eq!(
            doc["prefs"]["keep_stop_after_current"].as_bool(),
            Some(false)
        );
        assert_eq!(State::load(&path), State::default());
    }

    #[test]
    fn prefs_section_round_trips_and_falls_back_alone() {
        let dir = TempDir::new("state-prefs");
        let path = dir.path("state.toml");
        let s = State {
            prefs: PrefsState {
                log_level: LogLevel::Warn,
                keep_stop_after_current: true,
                stop_after_current: false,
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        assert_eq!(State::log_level(&path), crate::util::log::Level::Warn);

        // Files written before the section existed: Info, nothing kept.
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        assert_eq!(State::load(&path).prefs, PrefsState::default());
        assert_eq!(State::log_level(&path), crate::util::log::Level::Info);
        // A bad value falls back on its own; the spelling is case-insensitive.
        std::fs::write(
            &path,
            "[prefs]\nlog_level = \"verbose\"\nkeep_stop_after_current = true\n",
        )
        .expect("write");
        let p = State::load(&path).prefs;
        assert_eq!(p.log_level, LogLevel::Info);
        assert!(p.keep_stop_after_current);
        std::fs::write(&path, "[prefs]\nlog_level = \"DEBUG\"\n").expect("write");
        assert_eq!(State::log_level(&path), crate::util::log::Level::Debug);
        // A missing file: Info.
        assert_eq!(
            State::log_level(&dir.path("missing.toml")),
            crate::util::log::Level::Info
        );
    }

    #[test]
    fn custom_layout_section_round_trips() {
        let dir = TempDir::new("state-custom-layout");
        let path = dir.path("state.toml");
        // Unset: no section at all.
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("custom_layout"), "{text}");
        let s = State {
            custom_layout: CustomLayoutState {
                left_top: Some("lyrics".into()),
                left_bottom: Some(String::new()),
                right_top: Some("library".into()),
                right_bottom: Some("art".into()),
                density: Some("compact".into()),
                left_w: Some(320),
                right_w: Some(260),
                left_top_h: Some(200),
                right_top_h: Some(250),
                lyrics: Some(false),
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[custom_layout]"), "{text}");
        // Files written before the section existed read as unset.
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        assert!(State::load(&path).custom_layout.is_empty());
    }

    #[test]
    fn filter_panel_section_round_trips() {
        let dir = TempDir::new("state-filter-panel");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("filter_panel"), "{text}");
        let s = State {
            filter_panel: FilterPanelState {
                search: "  Barış \"live\" ".into(),
                lists: vec![
                    FilterListState {
                        field: "genre".into(),
                        selected: vec!["Jazz".into(), String::new()],
                    },
                    FilterListState {
                        field: "album_artist".into(),
                        selected: Vec::new(),
                    },
                    FilterListState {
                        field: "year".into(),
                        selected: vec!["1999".into()],
                    },
                ],
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[[filter_panel.lists]]"), "{text}");
        // The search alone is kept too.
        let only_search = State {
            filter_panel: FilterPanelState {
                search: "jazz".into(),
                lists: Vec::new(),
            },
            ..State::default()
        };
        only_search.save(&path).expect("save");
        assert_eq!(State::load(&path), only_search);
        // Files written before the section existed read as unset.
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        assert!(State::load(&path).filter_panel.is_empty());
    }

    #[test]
    fn visualization_section_round_trips() {
        let dir = TempDir::new("state-visualization");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("visualization"), "{text}");
        let s = State {
            visualization: VisualizationState {
                spectrum_bars: Some(64),
                spectrum_peaks: Some(false),
                spectrum_range_db: Some(120),
                meter_peaks: Some(true),
                meter_range_db: Some(40),
                spectrogram_range_db: Some(60),
                scope_channels: Some("stereo".into()),
                scope_ms: Some(40),
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[visualization]"), "{text}");
        // A value of the wrong type is dropped, the others stay.
        std::fs::write(
            &path,
            "[visualization]\nspectrum_bars = \"many\"\nscope_ms = 10\n",
        )
        .expect("write");
        let v = State::load(&path).visualization;
        assert_eq!((v.spectrum_bars, v.scope_ms), (None, Some(10)));
    }

    #[test]
    fn album_grid_section_round_trips() {
        let dir = TempDir::new("state-album-grid");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("[album_grid]"), "{text}");
        assert!(text.contains("album_grid = false"), "{text}");
        let mut s = State {
            album_grid: AlbumGridState {
                sort: Some("year".into()),
                size: Some("large".into()),
            },
            ..State::default()
        };
        s.view.album_grid = true;
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[album_grid]"), "{text}");
        // A value of the wrong type is dropped, the others stay.
        std::fs::write(
            &path,
            "[view]\nalbum_grid = \"yes\"\n[album_grid]\nsort = 3\nsize = \"small\"\n",
        )
        .expect("write");
        let s = State::load(&path);
        assert!(!s.view.album_grid);
        assert_eq!(
            s.album_grid,
            AlbumGridState {
                sort: None,
                size: Some("small".into()),
            }
        );
    }

    #[test]
    fn playlist_manager_state_is_written_only_when_set() {
        // Faz 40: the defaults leave state.toml as before.
        let dir = TempDir::new("state-playlist-manager");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("playlist_manager"), "{text}");
        let mut s = State {
            playlist_manager: PlaylistManagerState {
                sort: Some("created".into()),
                width: Some(300),
            },
            ..State::default()
        };
        s.view.playlist_manager = true;
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[playlist_manager]"), "{text}");
        assert!(text.contains("playlist_manager = true"), "{text}");
        // A value of the wrong type is dropped, the others stay.
        std::fs::write(
            &path,
            "[view]\nplaylist_manager = 1\n[playlist_manager]\nsort = 2\nwidth = 250\n",
        )
        .expect("write");
        let s = State::load(&path);
        assert!(!s.view.playlist_manager);
        assert_eq!(
            s.playlist_manager,
            PlaylistManagerState {
                sort: None,
                width: Some(250),
            }
        );
    }

    #[test]
    fn converter_section_round_trips() {
        let dir = TempDir::new("state-converter");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("converter"), "{text}");
        let s = State {
            converter: ConverterState {
                format: Some("opus".into()),
                folder: Some(r"D:\Converted".into()),
                template: Some(r"%artist%\%title%".into()),
                existing: Some("keep_both".into()),
                quality: [("opus".to_string(), 128), ("flac".to_string(), 8)]
                    .into_iter()
                    .collect(),
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[converter]"), "{text}");
        assert!(text.contains("[converter.quality]"), "{text}");
    }

    #[test]
    fn organizer_section_round_trips() {
        let dir = TempDir::new("state-organizer");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("organizer"), "{text}");
        let s = State {
            organizer: OrganizerState {
                mode: Some("copy".into()),
                folder: Some(r"D:\Music".into()),
                template: Some(r"%album artist%\%album%\%title%".into()),
                existing: Some("keep_both".into()),
                side_files: Some(false),
                folder_files: Some(true),
                remove_empty: Some(false),
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[organizer]"), "{text}");
    }

    #[test]
    fn mini_player_section_round_trips() {
        let dir = TempDir::new("state-mini-player");
        let path = dir.path("state.toml");
        // Never opened: closed, no rect.
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: toml::Table = toml::from_str(&text).expect("TOML");
        assert_eq!(doc["view"]["mini_player"].as_bool(), Some(false));
        assert!(doc["mini_player"].get("x").is_none());
        let mut s = State::default();
        s.view.mini_player = true;
        s.mini_player.set_rect(Rect::new(-300, 40, 456, 141), 120);
        s.save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[mini_player]"), "{text}");
        let back = State::load(&path);
        assert_eq!(back, s);
        assert!(back.view.mini_player);
        assert_eq!(back.mini_player.rect(), Some(Rect::new(-300, 40, 456, 141)));
        assert_eq!(back.mini_player.dpi, 120);
        // Files written before Faz 24: closed, placed by the window.
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        let old = State::load(&path);
        assert!(!old.view.mini_player);
        assert_eq!(old.mini_player, WindowState::default());
        // A bad value falls back on its own.
        std::fs::write(
            &path,
            "[view]\nmini_player = \"yes\"\n[mini_player]\nx = 10\ny = \"top\"\n",
        )
        .expect("write");
        let bad = State::load(&path);
        assert!(!bad.view.mini_player);
        assert_eq!((bad.mini_player.x, bad.mini_player.y), (Some(10), None));
    }

    #[test]
    fn bulk_tags_section_round_trips() {
        let dir = TempDir::new("state-bulk-tags");
        let path = dir.path("state.toml");
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("bulk_tags"), "{text}");
        let s = State {
            bulk_tags: BulkTagsState {
                ops: vec![
                    BulkOpState {
                        kind: "replace".into(),
                        field: Some(String::new()),
                        text: Some(" feat\\. ".into()),
                        text2: Some(" ft. ".into()),
                        regex: Some(true),
                        match_case: Some(false),
                        all: Some(true),
                        ..BulkOpState::default()
                    },
                    BulkOpState {
                        kind: "number".into(),
                        total: Some(true),
                        restart: Some("disc".into()),
                        ..BulkOpState::default()
                    },
                ],
            },
            ..State::default()
        };
        s.save(&path).expect("save");
        assert_eq!(State::load(&path), s);
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("[[bulk_tags.ops]]"), "{text}");
        // A file without the section reads as no operations.
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        assert!(State::load(&path).bulk_tags.is_empty());
    }

    #[test]
    fn log_levels_convert_both_ways() {
        use crate::util::log::Level;
        for (l, level) in [
            (LogLevel::Error, Level::Error),
            (LogLevel::Warn, Level::Warn),
            (LogLevel::Info, Level::Info),
            (LogLevel::Debug, Level::Debug),
        ] {
            assert_eq!(Level::from(l), level);
            assert_eq!(LogLevel::from(level), l);
        }
        assert_eq!(LogLevel::KEYS, ["error", "warn", "info", "debug"]);
    }

    #[test]
    fn update_section_falls_back_alone() {
        let dir = TempDir::new("state-update");
        let path = dir.path("state.toml");
        std::fs::write(
            &path,
            "[update]\nlast_check = \"yesterday\"\ntag = \"v0.3.0\"\nurl = 5\n",
        )
        .expect("write");
        let s = State::load(&path);
        assert_eq!(
            s.update,
            UpdateState {
                last_check: 0,
                tag: "v0.3.0".to_owned(),
                url: String::new(),
            }
        );
        // Files written before the section existed read as "never checked".
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        assert_eq!(State::load(&path).update, UpdateState::default());
    }

    #[test]
    fn missing_or_corrupt_gives_defaults() {
        let dir = TempDir::new("state-corrupt");
        let path = dir.path("state.toml");
        assert_eq!(State::load(&path), State::default());
        std::fs::write(&path, "[window\nx = ").expect("write");
        assert_eq!(State::load(&path), State::default());
        std::fs::write(&path, b"\xFF\xFE\x00").expect("write");
        assert_eq!(State::load(&path), State::default());
        assert!(
            path.exists(),
            "a corrupt state file is simply overwritten later"
        );
    }

    #[test]
    fn invalid_values_fall_back_one_by_one() {
        let dir = TempDir::new("state-invalid");
        let path = dir.path("state.toml");
        std::fs::write(
            &path,
            "window = 3\n[layout]\nside_w = 250\nart_h = \"tall\"\n\
             [view]\nstatus_bar = false\nlyrics_visible = 1\n\
             [resume]\nplaylist = 1\nitem = -1\npath = 'C:\\a.flac'\nposition_ms = -5\n\
             status = \"Playing\"\nextra = true\n",
        )
        .expect("write");
        let s = State::load(&path);
        assert_eq!(s.window, WindowState::default());
        assert_eq!((s.layout.side_w, s.layout.art_h), (Some(250), None));
        assert_eq!(
            s.view,
            ViewState {
                status_bar: false,
                ..ViewState::default()
            }
        );
        assert_eq!(
            s.resume,
            ResumeState {
                playlist: 1,
                item: None,
                path: r"C:\a.flac".to_owned(),
                subsong: 0,
                position_ms: 0,
                status: ResumeStatus::Playing,
            }
        );

        std::fs::write(&path, "[window]\nx = 1\ny = 2\nw = 3\nh = 4\ndpi = 0\n").expect("write");
        let s = State::load(&path);
        assert_eq!(s.window.dpi, BASE_DPI);
        assert_eq!(s.window.rect(), Some(Rect::new(1, 2, 3, 4)));
    }

    #[test]
    fn rect_needs_all_values() {
        let mut w = WindowState::default();
        assert_eq!(w.rect(), None);
        w.x = Some(0);
        w.y = Some(0);
        w.w = Some(800);
        assert_eq!(w.rect(), None);
        w.h = Some(0);
        assert_eq!(w.rect(), None);
        w.h = Some(469);
        assert_eq!(w.rect(), Some(Rect::new(0, 0, 800, 469)));
    }

    #[test]
    fn has_resume_needs_a_path_and_a_running_status() {
        let mut s = sample();
        assert!(s.has_resume());
        s.resume.status = ResumeStatus::Playing;
        assert!(s.has_resume());
        s.resume.status = ResumeStatus::Stopped;
        assert!(!s.has_resume());
        s.resume.status = ResumeStatus::Paused;
        s.resume.path.clear();
        assert!(!s.has_resume());
        assert!(!State::default().has_resume());
        assert_eq!(ResumeStatus::parse("paused"), Some(ResumeStatus::Paused));
        assert_eq!(ResumeStatus::default().as_str(), "stopped");
    }
}
