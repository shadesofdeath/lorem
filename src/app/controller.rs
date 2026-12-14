//! Input controller of the main window: mouse, keyboard, menus, drags and
//! commands. It does not touch Win32 windows: the window layer forwards events
//! and applies the returned [`Effects`]; tests and the snapshot renderer drive
//! the very same code paths.

use super::commands::{Chord, Cmd, KeyMap};
use super::loader::{AddMode, Loaded};
use super::menu_custom;
use super::menus::{self, MenuEnv};
use super::model::{Model, PlayStatus};
use super::playback::{self, Rng};
use super::player::{self, Player};
use super::playmodes::StopMode;
use crate::audio::dsp::gain;
use crate::geom::{px, Rect};
use crate::playlist::groups::RowAt;
use crate::sys::d2d::Gfx;
use crate::sys::window::{CursorKind, Mods, MouseButton};
use crate::t;
use crate::ui::draw::{font, W_REGULAR};
use crate::ui::frame::{self, Frame};
use crate::ui::hit::Hit;
use crate::ui::hittest::{hit_test, scroll_thumb};
use crate::ui::layout;
use crate::ui::layout_a;
use crate::ui::layout_b;
use crate::ui::layout_c::{self, Panel};
use crate::ui::menu::{self, Anchor, Menu, Outcome, Stack};
use crate::ui::state::{LayoutKind, Pane, UiState};
use crate::ui::theme::ThemeMode;
use crate::ui::tools::Tool;
use crate::ui::widgets::{listview, menubar, props};

mod artist_radio;
mod cd;
mod chapters;
mod edit;
mod external;
mod filter;
mod grid;
mod library;
mod lyrics;
mod modes;
mod persist;
mod plman;
mod plugins;
mod quick;
mod radio;
mod resume;
mod scrobble;
mod sleep;
mod tags;
mod transfer;
mod tree;
mod vis;
pub use artist_radio::APP_ARTIST_RADIO;
pub use chapters::APP_CHAPTERS;
pub use edit::{min_col_width, MIN_COL_W};
pub use external::{demo_external, with_external, Unwritable};
pub use filter::{FilterQuery, FILTER_FILL_MS, TIMER_FILTER};
pub use grid::{store_albums, CoverWant, GridQuery, GRID_FILL_MS, TIMER_GRID};
pub use library::{SendMode, SMART_PLAYLISTS};
pub use lyrics::{LyricsJob, PREFETCH_MS, TIMER_LYRICS};
pub use persist::{Persist, TIMER_AUTOSAVE, TIMER_STATE};
pub use plugins::{CommandRun, PluginEffects, MAX_COMMAND_TRACKS, MAX_RATING_EVENTS};
pub use sleep::{fade_gain_db, SLEEP_FADE_MS, SLEEP_FLOOR_DB, SLEEP_MINUTES};
pub use tags::{taggable, QUEUED};
pub use transfer::{ClipData, PasteData};
pub use tree::{library_order, TreeAction, LIBRARY_SELECTION};
pub use vis::{interval_ms as vis_interval_ms, TIMER_VIS};

pub const TIMER_MENU: usize = 1;
pub const TIMER_TOOLTIP: usize = 2;
pub const TIMER_REPEAT: usize = 3;
pub const TIMER_MESSAGE: usize = 4;
/// Seekbar / status bar refresh while playing: at most once per second (§5.3).
pub const TIMER_POSITION: usize = 5;
/// Auto-scroll while dragging rows above / below the list.
pub const TIMER_DRAG_SCROLL: usize = 6;
/// Sleep timer countdown and fade (Faz 24).
pub const TIMER_SLEEP: usize = 10;

/// Tooltip delay (§7.3).
pub const TOOLTIP_DELAY_MS: u32 = 500;
/// Type-to-find buffer lifetime (§15).
pub const FIND_TIMEOUT_MS: u64 = 1000;
/// Status bar message lifetime (§23.7).
pub const MESSAGE_MS: u64 = 5000;
const REPEAT_FIRST_MS: u32 = 300;
const REPEAT_NEXT_MS: u32 = 50;

const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_APPS: u32 = 0x5D;
const VK_F4: u32 = 0x73;
const VK_F10: u32 = 0x79;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MenuSource {
    MenuBar(usize),
    Combo,
    Row,
    Tab(Option<usize>),
    Header,
    Art,
    /// Library tree rows (layout B).
    Tree,
    /// The search box above the tree (layout B): the tree view menu.
    Search,
    /// The lyrics panel (layout B) or Lyrics window (layout A).
    Lyrics,
    /// The filter panel's rows (Faz 32b).
    Filter,
    /// The header of filter list N: its field, Add / Remove list.
    FilterHeader(usize),
    /// A visualization panel of the custom layout (Faz 32).
    Vis(crate::ui::vis::VisKind),
    /// The album grid (Faz 35).
    Grid,
    /// The playlist manager (Faz 40).
    Manager,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OpenMenu {
    pub source: MenuSource,
    pub stack: Stack,
}

/// Tooltip text and its top-left corner in client pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Tooltip {
    pub text: String,
    pub x: i32,
    pub y: i32,
}

/// What the window layer has to do after an event.
#[derive(Debug, Default)]
pub struct Effects {
    /// Regions to repaint (client pixels).
    pub dirty: Vec<Rect>,
    pub redraw_all: bool,
    /// The frame geometry changed.
    pub relayout: bool,
    /// The album art panel may show another image (or size).
    pub art: bool,
    pub title: bool,
    pub capture: Option<bool>,
    pub cursor: Option<CursorKind>,
    /// Popup menus opened, closed, moved or changed their hot item.
    pub menus: bool,
    /// Timers to start (`Some(ms)`) or stop (`None`).
    pub timers: Vec<(usize, Option<u32>)>,
    /// Commands the window layer carries out (dialogs, shell, clipboard, exit…).
    pub platform: Vec<Cmd>,
    /// Show (`Some(Some)`) or hide (`Some(None)`) the tooltip.
    pub tooltip: Option<Option<Tooltip>>,
    /// Critical error for a message box (§23.7: no audio device).
    pub alert: Option<String>,
    /// The output device failed: the platform layer moves to another device or
    /// shows the error (§8.1).
    pub device_error: Option<String>,
    /// A radio station was started by the user: Recently played and the
    /// radio-browser click counter (README §14.2).
    pub radio_played: Option<crate::radio::browser::Station>,
    /// A stream item started from a playlist (its URL): counted as a station start
    /// when it belongs to a known station.
    pub stream_started: Option<String>,
    /// Show or hide the native EDIT used to rename a tab.
    pub inline_edit: Option<InlineEdit>,
    /// Background loads for the window layer's loader (drops, paste).
    pub load: Vec<(Vec<std::path::PathBuf>, AddMode)>,
    /// Paths whose tags are re-read in the background (restored playlists).
    pub refresh: Vec<String>,
    /// "Remove dead items": (playlist id, [(track id, path)]) to check off-thread.
    pub dead_check: Option<(u32, Vec<(u32, String)>)>,
    /// New clipboard contents (Copy / Cut).
    pub clipboard: Option<ClipData>,
    /// Time to write `state.toml` (every 30 s, §8.1).
    pub save_state: bool,
    /// Resume points changed: `positions.tsv` is written (Faz 24).
    pub save_positions: bool,
    /// Plays to count in the library: (`path#subsong`, Unix time).
    pub played: Vec<(String, i64)>,
    /// Finished listens for the listening history (Faz 29).
    pub listened: Vec<crate::library::db::Listen>,
    /// A similar-artist radio to build from this track (Faz 29).
    pub artist_radio: Option<crate::library::track::TrackInfo>,
    /// "Now playing" / scrobble events for the scrobbler thread (§16).
    pub scrobble: Vec<crate::integrations::scrobble::ScrobbleEvent>,
    /// Ratings to store in the library: (keys, rating 0–5).
    pub rated: Vec<(Vec<String>, u8)>,
    /// Library › Tagging › Import ratings and play counts: (key, path) to read
    /// (Faz 24).
    pub import_tag_stats: Vec<(String, String)>,
    /// Tracks whose play statistics should be read from the library.
    pub stats_wanted: Vec<String>,
    /// Autoplaylists to (re)query: (file id, query, sort).
    pub auto_refresh: Vec<(u32, String, String)>,
    /// Give (`true`) or take back (`false`) the keyboard focus of the search box.
    pub search_focus: Option<bool>,
    /// The same for the filter panel's search box (Faz 32c).
    pub filter_search_focus: Option<bool>,
    /// The same for the playlist manager's search box (Faz 40).
    pub plman_search_focus: Option<bool>,
    /// Tree groups to read from the library.
    pub tree_wanted: Option<crate::library::tree::View>,
    /// Tracks of a tree node to read from the library: (sequence, node).
    pub tree_tracks: Option<(u64, crate::library::tree::Pick)>,
    /// The filter panel's lists (and tracks) to read from the library (Faz 32b).
    pub filter_query: Option<FilterQuery>,
    /// The album grid's albums to read from the library (Faz 35).
    pub grid_query: Option<GridQuery>,
    /// Tracks of the albums with these keys to read from the library:
    /// (sequence of the [`crate::app::library::LibEvent::TreeTracks`] answer, keys).
    pub grid_tracks: Option<(u64, Vec<u64>)>,
    /// Tag edits for the tag writer thread (§11).
    pub tag_writes: Vec<crate::app::tagger::Batch>,
    /// Quick tag presets for the tag writer to plan (it reads the files'
    /// current values first, Faz 45).
    pub quick_plans: Vec<(
        crate::app::quick_tags::QuickOp,
        Vec<String>,
        crate::app::tagger::Known,
    )>,
    /// External tags changed (Faz 47): (path, subsong, the whole overlay;
    /// empty: removed), for the library to keep.
    pub external: Vec<crate::library::external::Entry>,
    /// Tag edits of tracks that cannot be tagged, for the window to ask about
    /// (`[tagging] when_unwritable = "ask"`).
    pub ask_external: Vec<external::Unwritable>,
    /// Fresh information of files whose tags were written (library records).
    pub tagged: Vec<crate::library::track::TrackInfo>,
    /// Work for the lyrics thread.
    pub lyrics: Vec<LyricsJob>,
    /// Layout A's Lyrics window must repaint.
    pub lyrics_window: bool,
    /// Plain text for the clipboard (Copy lyrics).
    pub clipboard_text: Option<String>,
    /// Player events and custom commands for the plugin runtime (Faz 30).
    pub plugins: PluginEffects,
}

/// The tab rename box (§15: native EDIT over the tab).
#[derive(Clone, Debug, PartialEq)]
pub enum InlineEdit {
    Show { rect: Rect, text: String },
    Hide,
}

/// State the menus show that lives outside the model.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub always_on_top: bool,
    pub exclusive: bool,
    /// Headphone crossfeed on (`[dsp] crossfeed_enabled`, Faz 26).
    pub crossfeed: bool,
    pub lyrics_visible: bool,
    pub devices: Vec<String>,
    pub device: Option<usize>,
    /// Installed ASIO drivers and the chosen one (Faz 34).
    pub asio: Vec<String>,
    pub asio_device: Option<usize>,
    pub can_undo: bool,
    pub can_redo: bool,
}

#[derive(Copy, Clone, Debug, PartialEq)]
enum Drag {
    None,
    VSplit {
        grab: i32,
    },
    /// B: splitter between the playlist and the right pane.
    RightSplit {
        grab: i32,
    },
    HSplit {
        grab: i32,
    },
    /// Custom layout: splitter between the two panels of the right column.
    HSplitRight {
        grab: i32,
    },
    Thumb {
        grab: i32,
    },
    Track {
        dir: i32,
    },
    Seek,
    Volume,
    Button(usize),
    /// Left press on a row; `deferred`: the press hit a selected row, so the
    /// selection collapses to it on release (Explorer behaviour). Past the drag
    /// threshold the selection moves (`moving`, insertion line in `u.insert_mark`).
    Row {
        index: usize,
        deferred: bool,
        origin: (i32, i32),
        moving: bool,
    },
    /// Divider drag of column `col`: press x, its width and its right neighbour's
    /// width at the press (96-DPI units).
    ColumnResize {
        col: usize,
        x0: i32,
        w0: i32,
        next_w0: i32,
    },
    /// Press on a header cell: a click sorts, a drag moves the column.
    Header {
        col: usize,
        x0: i32,
        moving: bool,
    },
    /// Press on a tab: dragging reorders the tabs.
    Tab {
        index: usize,
        x0: i32,
        moving: bool,
    },
    /// Press that opened a menu (menu bar, combo): releasing on an item invokes it.
    MenuPress,
    /// Scrollbar thumb of filter list `list` (Faz 32b).
    FilterThumb {
        list: usize,
        grab: i32,
    },
    /// Scrollbar thumb of the album grid at `place` (Faz 35).
    GridThumb {
        place: crate::ui::widgets::albumgrid::Place,
        grab: i32,
    },
    /// Press on the playlist manager's row of playlist `pl` (Faz 40): in
    /// manual order, dragging moves the playlist (and its tab).
    ManagerRow {
        pl: usize,
        origin: (i32, i32),
        moving: bool,
    },
    /// Scrollbar thumb of the playlist manager.
    ManagerThumb {
        grab: i32,
    },
    /// Splitter after the docked playlist manager (layouts A and B).
    DockSplit {
        grab: i32,
    },
    /// Press on a library tree row: dragged onto a playlist manager row, the
    /// node's tracks go to that playlist.
    TreeRow {
        origin: (i32, i32),
        moving: bool,
    },
}

pub struct Controller {
    pub m: Model,
    pub u: UiState,
    pub f: Frame,
    pub keys: KeyMap,
    pub menu: Option<OpenMenu>,
    /// Area menus must stay inside (client coordinates); `None` = the client area.
    pub menu_bounds: Option<Rect>,
    pub env: Env,
    /// The converter window's choices (Faz 21, `state.toml` `[converter]`).
    pub converter: crate::transcode::convert::Settings,
    /// The file organizer window's choices (Faz 22, `state.toml` `[organizer]`).
    pub organizer: crate::app::dialogs::organize::Settings,
    /// The bulk tag editor's operations (Faz 28, `state.toml` `[bulk_tags]`).
    pub bulk_ops: Vec<crate::app::dialogs::bulk_tags::OpEntry>,
    /// Resume points of long tracks (Faz 24, `positions.tsv`).
    pub positions: crate::app::positions::Positions,
    /// The playing long track: (id, key, duration, last position).
    resume_left: Option<(u32, String, u64, u64)>,
    pub menu_delay_ms: u32,
    /// Wheel lines per notch (`u32::MAX` = page).
    pub wheel_lines: u32,
    pub fx: Effects,
    pub clock: fn() -> u64,
    drag: Drag,
    find: String,
    find_at: u64,
    alt_pending: bool,
    mouse: (i32, i32),
    wheel_rest: i32,
    context_tab: Option<usize>,
    rng: Rng,
    tooltip_on: bool,
    /// Whole text of the clipped Properties panel cell under the mouse: its
    /// tooltip (§18 "fixed-width fields: ellipsis + tooltip").
    props_tip: Option<String>,
    /// Audio engine bridge (no backend in snapshots and window-logic tests).
    pub player: Player,
    /// The position timer runs (playing).
    position_timer: bool,
    /// Playlist whose tab is being renamed.
    renaming: Option<usize>,
    /// An Explorer drag with usable files hovers the window.
    dropping: bool,
    /// Undo histories by playlist id (§15: 50 steps per playlist).
    histories: std::collections::HashMap<u32, crate::playlist::undo::History>,
    /// Saving (windowed app only).
    persist: Option<Persist>,
    /// Listening progress of the playing track (play counts).
    listen: library::Listen,
    /// The track changed by itself (end of the previous one): its listen ended
    /// as finished, not skipped (Faz 29).
    listen_finished: bool,
    /// Listening time of the playing track for Last.fm / ListenBrainz.
    scrobbling: crate::integrations::scrobble::PlayTracker,
    /// A library service answers tree requests (otherwise the track store does).
    pub library_backed: bool,
    tree_seq: u64,
    tree_pending: Option<tree::TreePending>,
    /// The search box had the keyboard when its menu opened.
    search_menu_refocus: bool,
    /// Filter panel requests made (the newest answer counts, Faz 32b).
    filter_seq: u64,
    /// Keys moved a filter selection (or the search box text changed):
    /// "Library Selection" fills when they rest.
    filter_fill_due: bool,
    /// The filter list whose header menu is being run.
    filter_menu_list: Option<usize>,
    /// Wheel pixels short of a whole filter row (lists scroll by rows, Faz 32c).
    filter_wheel_rest: i32,
    /// Album grid requests made (the newest answer counts, Faz 35).
    grid_seq: u64,
    /// The filter panel's narrowing the albums were last asked with.
    grid_filter: grid::GridFilter,
    /// Keys moved the grid's selection: "Library Selection" fills when they rest.
    grid_fill_due: bool,
    /// Wheel pixels short of a whole grid row.
    grid_wheel_rest: i32,
    /// Covers the grid keeps at least (those in view and a screen ahead).
    grid_cover_keep: usize,
    /// What the playlist manager's rows showed when last repainted (Faz 40).
    plman_sig: u64,
    /// Wheel pixels short of a whole playlist manager row.
    plman_wheel_rest: i32,
    /// The active playlist the manager last scrolled to.
    plman_active: Option<usize>,
    /// Tag writes waiting for their file to stop playing (§11).
    tag_deferred: crate::app::tagger::Batch,
    /// The quick tag presets (Faz 45).
    pub(crate) quick: quick::QuickTags,
    pub(crate) ext: external::ExternalState,
    /// Lyrics lookups are wanted (the window has a lyrics thread).
    pub lyrics_enabled: bool,
    /// `[lyrics] prefetch_next`.
    pub lyrics_prefetch_on: bool,
    /// Layout A's Lyrics window is open: its text area (its own client pixels).
    pub lyrics_window: Option<Rect>,
    lyr: lyrics::LyricsTrack,
    /// Favourite radio stations (README §14.3: the tree's Radio branch).
    pub radio_favs: Vec<crate::radio::browser::Station>,
    /// Custom commands and the watch that finds player events (Faz 30).
    plugins: plugins::Plugins,
    /// The visualization panels' refresh timer (Faz 32).
    vis_timer: vis::VisTimer,
    /// `[menus] hidden` (Faz 41): ids of the menu items left out.
    pub menu_hidden: Vec<String>,
    /// The volume before Mute (Faz 41), given back by the next Mute.
    pre_mute_db: Option<f32>,
}

fn default_clock() -> u64 {
    crate::sys::time::ticks_ms()
}

impl Controller {
    pub fn new(m: Model, u: UiState) -> Controller {
        let seed = crate::sys::time::unix_now() as u64 ^ 0x9E37_79B9_7F4A_7C15;
        let mut c = Controller {
            m,
            u,
            f: Frame::default(),
            keys: KeyMap::defaults(),
            menu: None,
            menu_bounds: None,
            env: Env::default(),
            converter: crate::transcode::convert::Settings::default(),
            organizer: crate::app::dialogs::organize::Settings::default(),
            bulk_ops: Vec::new(),
            positions: crate::app::positions::Positions::default(),
            resume_left: None,
            menu_delay_ms: 400,
            wheel_lines: 3,
            fx: Effects::default(),
            clock: default_clock,
            drag: Drag::None,
            find: String::new(),
            find_at: 0,
            alt_pending: false,
            mouse: (-1, -1),
            wheel_rest: 0,
            context_tab: None,
            rng: Rng::new(seed),
            tooltip_on: false,
            props_tip: None,
            player: Player::new(None),
            position_timer: false,
            renaming: None,
            dropping: false,
            histories: std::collections::HashMap::new(),
            persist: None,
            listen: library::Listen::default(),
            listen_finished: false,
            scrobbling: Default::default(),
            library_backed: false,
            tree_seq: 0,
            tree_pending: None,
            search_menu_refocus: false,
            filter_seq: 0,
            filter_fill_due: false,
            filter_menu_list: None,
            filter_wheel_rest: 0,
            grid_seq: 0,
            grid_filter: None,
            grid_fill_due: false,
            grid_wheel_rest: 0,
            grid_cover_keep: 0,
            plman_sig: 0,
            plman_wheel_rest: 0,
            plman_active: None,
            tag_deferred: Vec::new(),
            quick: quick::QuickTags::default(),
            ext: external::ExternalState::default(),
            lyrics_enabled: false,
            lyrics_prefetch_on: true,
            lyrics_window: None,
            lyr: lyrics::LyricsTrack::default(),
            radio_favs: Vec::new(),
            plugins: plugins::Plugins::default(),
            vis_timer: vis::VisTimer::default(),
            menu_hidden: Vec::new(),
            pre_mute_db: None,
        };
        c.ensure_playlist_ids();
        c
    }

    pub fn take_effects(&mut self) -> Effects {
        if self.lyrics_enabled {
            self.sync_lyrics();
        }
        self.watch_plugins();
        self.sync_vis();
        self.sync_manager();
        std::mem::take(&mut self.fx)
    }

    // ----- geometry -------------------------------------------------------

    pub fn layout(&mut self, gfx: &Gfx, w: i32, h: i32) {
        let s = self.u.scale;
        self.u.prepare(&self.m);
        let measure = |t: &str, wt: u16| gfx.measure(t, font(s, wt));
        self.f = frame::compute(&self.m, &self.u, w, h, &measure);
        self.clamp_scroll();
        self.clamp_tree_scroll();
        if let Some(v) = self.lyrics_view() {
            self.u.lyrics.resized(v.h, s);
        }
        self.filter_after_layout(gfx);
        self.grid_after_layout(gfx);
        self.manager_after_layout();
    }

    fn relayout(&mut self, gfx: &Gfx) {
        let (w, h) = (self.f.w, self.f.h);
        self.layout(gfx, w, h);
        self.fx.relayout = true;
    }

    fn bounds(&self) -> Rect {
        self.menu_bounds
            .unwrap_or_else(|| Rect::new(0, 0, self.f.w, self.f.h))
    }

    fn redraw_all(&mut self) {
        self.fx.redraw_all = true;
    }

    fn dirty(&mut self, r: Rect) {
        if !r.is_empty() {
            self.fx.dirty.push(r);
        }
    }

    fn dirty_hit(&mut self, h: Hit) {
        if let Some(r) = self.hit_rect(h) {
            self.dirty(r);
        }
    }

    fn dirty_side(&mut self) {
        for r in self.f.side_areas() {
            self.dirty(r);
        }
    }

    fn dirty_status(&mut self) {
        if let Some(r) = self.f.chrome.status {
            self.dirty(r);
        }
    }

    fn dirty_toolbar(&mut self) {
        self.dirty(self.f.chrome.toolbar);
    }

    /// The volume changed: a Mute button on the toolbar shows it (Faz 41).
    fn dirty_mute(&mut self) {
        let t = &self.f.toolbar;
        let rects: Vec<Rect> = t
            .buttons
            .iter()
            .zip(&t.tools)
            .filter(|(_, tool)| **tool == Tool::Mute)
            .map(|(r, _)| *r)
            .collect();
        for r in rects {
            self.dirty(r);
        }
    }

    fn dirty_menubar(&mut self) {
        self.dirty(self.f.chrome.menubar);
    }

    fn row_rect(&self, i: usize) -> Option<Rect> {
        let p = self.m.active_playlist()?;
        let cache = self.u.lists.get(self.m.active)?;
        let y = cache.groups.item_y(i)? as i64 - p.scroll_y.max(0);
        let rh = cache.groups.row_h as i64;
        let top = self.f.rows.y as i64 + y;
        if top + rh <= self.f.rows.y as i64 || top >= self.f.rows.bottom() as i64 {
            return None;
        }
        Some(Rect::new(self.f.rows.x, top as i32, self.f.rows.w, rh as i32).intersect(&self.f.rows))
    }

    fn hit_rect(&self, h: Hit) -> Option<Rect> {
        let tb = &self.f.toolbar;
        match h {
            Hit::MenuBar(i) => self.f.menu_items.get(i).copied(),
            Hit::Button(i) => tb.buttons.get(i).copied(),
            Hit::Combo => Some(tb.combo),
            Hit::Seek => Some(tb.seek),
            Hit::Volume => Some(tb.volume),
            Hit::Tab(_) | Hit::TabStrip => Some(self.f.tab_strip),
            Hit::HeaderCell(_) | Hit::HeaderDivider(_) => Some(self.f.header),
            Hit::Row(i) => self.row_rect(i),
            Hit::ScrollThumb | Hit::ScrollTrack => Some(self.f.scrollbar),
            Hit::Tree(_) | Hit::TreeArrow(_) => self.f.tree(),
            Hit::FilterHeader(_)
            | Hit::FilterRow(..)
            | Hit::FilterEmpty(_)
            | Hit::FilterThumb(_)
            | Hit::FilterTrack(_)
            | Hit::FilterSearch => self.f.filter(),
            Hit::Grid(place, part) => self.grid_hit_rect(place, part),
            Hit::Manager(part) => self.manager_hit_rect(part),
            Hit::UpdateNotice => self.f.status.as_ref().map(|s| s.notice),
            _ => None,
        }
    }

    // ----- scrolling ------------------------------------------------------

    fn content_height(&self) -> u64 {
        self.u
            .lists
            .get(self.m.active)
            .map(|c| c.groups.total_height())
            .unwrap_or(0)
    }

    pub fn max_scroll(&self) -> i64 {
        (self.content_height() as i64 - self.f.rows.h.max(0) as i64).max(0)
    }

    fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        if let Some(p) = self.m.active_playlist_mut() {
            p.scroll_y = p.scroll_y.clamp(0, max);
        }
    }

    fn set_scroll(&mut self, y: i64) -> bool {
        let max = self.max_scroll();
        let y = y.clamp(0, max);
        let changed = match self.m.active_playlist_mut() {
            Some(p) if p.scroll_y != y => {
                p.scroll_y = y;
                true
            }
            _ => false,
        };
        if changed {
            self.dirty(self.f.rows);
            self.dirty(self.f.scrollbar);
        }
        changed
    }

    fn scroll_by(&mut self, dy: i64) -> bool {
        let cur = self.m.active_playlist().map(|p| p.scroll_y).unwrap_or(0);
        self.set_scroll(cur + dy)
    }

    /// Scrolls so that item `i` (and its group header, for a group's first
    /// item) is fully visible.
    fn ensure_visible(&mut self, i: usize) {
        let Some(cache) = self.u.lists.get(self.m.active) else {
            return;
        };
        let g = &cache.groups;
        let Some(y) = g.item_y(i) else {
            return;
        };
        let first_of_group = g
            .group_of(i)
            .and_then(|k| g.spans.get(k))
            .is_some_and(|s| s.first as usize == i);
        let top = if first_of_group {
            y.saturating_sub(g.header_h as u64)
        } else {
            y
        } as i64;
        let bottom = (y + g.row_h as u64) as i64;
        let view = self.f.rows.h.max(0) as i64;
        let cur = self.m.active_playlist().map(|p| p.scroll_y).unwrap_or(0);
        if top < cur {
            self.set_scroll(top);
        } else if bottom > cur + view {
            self.set_scroll(bottom - view);
        }
    }

    fn page(&mut self, dir: i32) {
        let view = self.f.rows.h.max(0) as i64;
        let row = self
            .u
            .lists
            .get(self.m.active)
            .map(|c| c.groups.row_h as i64)
            .unwrap_or(19);
        self.scroll_by(dir as i64 * (view - row).max(row));
    }

    // ----- hover / tooltip ------------------------------------------------

    fn cursor_for(h: Hit) -> CursorKind {
        match h {
            Hit::VSplit | Hit::RightSplit | Hit::DockSplit | Hit::HeaderDivider(_) => {
                CursorKind::SizeWE
            }
            Hit::HSplit | Hit::HSplitRight => CursorKind::SizeNS,
            Hit::UpdateNotice => CursorKind::Hand,
            _ => CursorKind::Arrow,
        }
    }

    fn set_hover(&mut self, h: Hit) {
        if h == self.u.hover {
            return;
        }
        let old = self.u.hover;
        self.dirty_hit(old);
        self.dirty_hit(h);
        // The menu bar shows hover only without keyboard mode.
        self.u.hover = h;
        if self.drag == Drag::None {
            self.fx.cursor = Some(Self::cursor_for(h));
        }
        self.hide_tooltip();
        if self.tooltip_text(h).is_some() {
            self.fx.timers.push((TIMER_TOOLTIP, Some(TOOLTIP_DELAY_MS)));
        } else {
            self.fx.timers.push((TIMER_TOOLTIP, None));
        }
    }

    fn tooltip_text(&self, h: Hit) -> Option<String> {
        match h {
            Hit::Volume | Hit::VolumeIcon if self.m.dsd.as_ref().is_some_and(|d| d.dop) => {
                Some(t!("controller.volume_dop").to_string())
            }
            Hit::Volume | Hit::VolumeIcon => Some(volume_tooltip(self.m.volume_db)),
            Hit::Button(i) => self.button_tooltip(i),
            Hit::Props => self.props_tip.clone(),
            _ => None,
        }
    }

    /// The Properties panel rows of the selection (layout A, as painted).
    fn props_rows(&self) -> Vec<props::PropRow> {
        self.m
            .active_playlist()
            .map(|p| {
                let tracks: Vec<&crate::library::track::TrackInfo> = p
                    .selected()
                    .into_iter()
                    .filter_map(|i| p.items.get(i))
                    .filter_map(|id| self.m.track(*id).map(|t| t.as_ref()))
                    .collect();
                props::rows(&tracks)
            })
            .unwrap_or_default()
    }

    /// The whole text of the Properties panel cell at (`x`, `y`) when it is drawn
    /// clipped (with an ellipsis), else `None`.
    fn props_tip_at(&self, gfx: &Gfx, x: i32, y: i32) -> Option<String> {
        let props_r = self.f.props()?;
        if !props_r.contains(x, y) {
            return None;
        }
        let s = self.u.scale;
        let measure = |t: &str| gfx.measure(t, font(s, W_REGULAR)).ceil() as i32;
        props::clipped_text_at(
            props_r,
            &self.props_rows(),
            self.u.props_scroll,
            s,
            (x, y),
            &measure,
        )
    }

    /// Hover at (`x`, `y`). Inside the Properties panel the tooltip follows the
    /// cell: another clipped cell starts the delay over, an unclipped one hides it.
    fn hover_at(&mut self, gfx: &Gfx, x: i32, y: i32) {
        let h = hit_test(&self.m, &self.u, &self.f, x, y);
        let tip = if h == Hit::Props {
            self.props_tip_at(gfx, x, y)
        } else {
            None
        };
        if tip != self.props_tip {
            self.props_tip = tip;
            if h == Hit::Props && self.u.hover == Hit::Props {
                self.hide_tooltip();
                let delay = self.props_tip.as_ref().map(|_| TOOLTIP_DELAY_MS);
                self.fx.timers.push((TIMER_TOOLTIP, delay));
            }
        }
        self.set_hover(h);
    }

    fn show_tooltip(&mut self, h: Hit) {
        let Some(text) = self.tooltip_text(h) else {
            return;
        };
        let s = self.u.scale;
        let (x, y) = match h {
            // Below the slider, following the thumb.
            Hit::Volume => {
                let r = self.f.toolbar.volume;
                let frac = gain::db_to_slider(self.m.volume_db);
                let parts = layout::slider_parts(r, frac, s);
                (parts.thumb.x, r.bottom() + px(4, s))
            }
            _ => (self.mouse.0, self.mouse.1 + px(20, s)),
        };
        self.tooltip_on = true;
        self.fx.tooltip = Some(Some(Tooltip { text, x, y }));
    }

    fn hide_tooltip(&mut self) {
        if self.tooltip_on {
            self.tooltip_on = false;
            self.fx.tooltip = Some(None);
        }
    }

    // ----- selection helpers ------------------------------------------------

    fn selection_changed(&mut self) {
        self.dirty(self.f.rows);
        self.dirty_side();
        if self.m.status == PlayStatus::Stopped {
            self.fx.art = true;
        }
    }

    fn set_pane(&mut self, p: Pane) {
        if self.u.pane != p {
            if self.u.pane == Pane::Filter || p == Pane::Filter {
                self.dirty_filter();
            }
            if self.u.pane == Pane::Grid || p == Pane::Grid {
                self.dirty_grid();
            }
            if self.u.pane == Pane::Manager || p == Pane::Manager {
                self.dirty_manager();
            }
            if p != Pane::Manager {
                self.leave_manager_search();
            }
            self.u.pane = p;
            self.dirty(self.f.rows);
        }
    }

    fn clear_keyboard_focus(&mut self) {
        if self.u.focused_button.is_some() || self.u.combo_focused {
            self.u.focused_button = None;
            self.u.combo_focused = false;
            self.dirty_toolbar();
        }
    }

    fn seek_enabled(&self) -> bool {
        playback::can_seek(&self.m)
    }

    fn set_volume_frac(&mut self, frac: f32) {
        let db = gain::slider_to_db(frac);
        if playback::set_volume_db(&mut self.m, db) {
            self.player.set_volume(self.m.engine_volume_db());
            self.dirty(self.f.toolbar.volume);
            self.dirty_mute();
            if self.tooltip_on || self.drag == Drag::Volume {
                self.show_tooltip(Hit::Volume);
            }
        }
    }

    // ----- mouse ------------------------------------------------------------

    pub fn mouse_move(&mut self, gfx: &Gfx, x: i32, y: i32, _mods: Mods) {
        self.mouse = (x, y);
        self.u.prepare(&self.m);
        if self.menu.is_some() {
            self.menu_mouse_move(gfx, x, y);
            return;
        }
        let s = self.u.scale;
        match self.drag {
            Drag::VSplit { grab } => {
                let w = self.f.w;
                let changed = match self.u.layout {
                    LayoutKind::Advanced => {
                        let v = layout_b::lib_from_drag(w, x - grab, &self.u.b_state());
                        std::mem::replace(&mut self.u.b.lib_w, v) != v
                    }
                    LayoutKind::Custom => {
                        let v = layout_c::left_from_drag(w, x - grab, &self.u.c_state());
                        std::mem::replace(&mut self.u.c.left_w, v) != v
                    }
                    LayoutKind::Classic => {
                        let v = layout_a::side_from_drag(w, x - grab, &self.u.a_state());
                        std::mem::replace(&mut self.u.a.side_w, v) != v
                    }
                };
                if changed {
                    self.relayout(gfx);
                    self.fx.art = true;
                    self.redraw_all();
                }
                return;
            }
            Drag::RightSplit { grab } => {
                let w = self.f.w;
                let changed = if self.u.layout == LayoutKind::Custom {
                    let v = layout_c::right_from_drag(w, x - grab, &self.u.c_state());
                    std::mem::replace(&mut self.u.c.right_w, v) != v
                } else {
                    let v = layout_b::right_from_drag(w, x - grab, &self.u.b_state());
                    std::mem::replace(&mut self.u.b.right_w, v) != v
                };
                if changed {
                    self.relayout(gfx);
                    self.fx.art = true;
                    self.redraw_all();
                }
                return;
            }
            Drag::HSplit { grab } => {
                let h = self.f.h;
                let changed = match self.u.layout {
                    LayoutKind::Advanced => {
                        let v = layout_b::art_from_drag(h, y - grab, &self.u.b_state());
                        std::mem::replace(&mut self.u.b.art_h, v) != v
                    }
                    LayoutKind::Custom => {
                        let v = layout_c::top_from_drag(h, y - grab, &self.u.c_state());
                        std::mem::replace(&mut self.u.c.left_top_h, v) != v
                    }
                    LayoutKind::Classic => {
                        let v = layout_a::art_from_drag(h, y - grab, &self.u.a_state());
                        std::mem::replace(&mut self.u.a.art_h, v) != v
                    }
                };
                if changed {
                    self.relayout(gfx);
                    self.fx.art = true;
                    self.dirty_side();
                }
                return;
            }
            Drag::HSplitRight { grab } => {
                let h = self.f.h;
                let v = layout_c::top_from_drag(h, y - grab, &self.u.c_state());
                if std::mem::replace(&mut self.u.c.right_top_h, v) != v {
                    self.relayout(gfx);
                    self.fx.art = true;
                    self.dirty_side();
                }
                return;
            }
            Drag::Thumb { grab } => {
                if let Some(thumb) = scroll_thumb(&self.m, &self.u, &self.f) {
                    let sb = self.f.scrollbar;
                    let travel = (sb.h - thumb.h).max(1) as f64;
                    let top = (y - grab - sb.y) as f64;
                    let frac = (top / travel).clamp(0.0, 1.0);
                    let target = (frac * self.max_scroll() as f64).round() as i64;
                    self.set_scroll(target);
                }
                return;
            }
            Drag::Track { .. } => return,
            Drag::FilterThumb { list, grab } => {
                self.filter_thumb_move(list, grab, y);
                return;
            }
            Drag::GridThumb { place, grab } => {
                self.grid_thumb_move(place, grab, y);
                return;
            }
            Drag::ManagerThumb { grab } => {
                self.manager_thumb_move(grab, y);
                return;
            }
            Drag::ManagerRow { pl, origin, .. } => {
                self.manager_drag_move(gfx, pl, origin, y);
                return;
            }
            Drag::DockSplit { grab } => {
                self.dock_split_move(gfx, x - grab);
                return;
            }
            Drag::TreeRow { origin, .. } => {
                self.tree_drag_move(origin, x, y);
                return;
            }
            Drag::Seek => {
                let frac = layout::slider_frac_at(self.f.toolbar.seek, x, s);
                if self.u.seek_drag != Some(frac) {
                    self.u.seek_drag = Some(frac);
                    self.dirty(self.f.toolbar.seek);
                }
                return;
            }
            Drag::Volume => {
                let frac = layout::slider_frac_at(self.f.toolbar.volume, x, s);
                self.set_volume_frac(frac);
                return;
            }
            Drag::Button(i) => {
                let h = hit_test(&self.m, &self.u, &self.f, x, y);
                self.set_hover(if h == Hit::Button(i) { h } else { Hit::None });
                return;
            }
            Drag::Row { .. }
            | Drag::ColumnResize { .. }
            | Drag::Header { .. }
            | Drag::Tab { .. } => {
                self.edit_drag_move(gfx, x, y);
                return;
            }
            Drag::MenuPress => return,
            Drag::None => {}
        }
        self.hover_at(gfx, x, y);
    }

    pub fn mouse_leave(&mut self) {
        if self.drag == Drag::None && self.menu.is_none() {
            self.set_hover(Hit::None);
        }
        self.props_tip = None;
        self.hide_tooltip();
        self.fx.timers.push((TIMER_TOOLTIP, None));
    }

    pub fn mouse_down(
        &mut self,
        gfx: &Gfx,
        button: MouseButton,
        x: i32,
        y: i32,
        mods: Mods,
        double: bool,
    ) {
        self.mouse = (x, y);
        self.u.prepare(&self.m);
        self.hide_tooltip();
        self.fx.timers.push((TIMER_TOOLTIP, None));
        if self.menu.is_some() {
            self.menu_mouse_down(gfx, x, y);
            return;
        }
        self.exit_menu_keyboard();
        self.clear_keyboard_focus();
        let h = hit_test(&self.m, &self.u, &self.f, x, y);
        match button {
            MouseButton::Left => self.left_down(gfx, h, x, y, mods, double),
            MouseButton::Right => self.right_down(gfx, h),
            MouseButton::Middle => self.middle_down(gfx, h),
        }
    }

    fn pane_for(h: Hit) -> Option<Pane> {
        match h {
            Hit::Row(_)
            | Hit::GroupHeader(_)
            | Hit::ListEmpty
            | Hit::HeaderCell(_)
            | Hit::HeaderDivider(_)
            | Hit::ScrollThumb
            | Hit::ScrollTrack
            | Hit::Tab(_)
            | Hit::TabStrip => Some(Pane::List),
            Hit::Art | Hit::Props | Hit::Lyrics | Hit::LyricsLine(_) | Hit::Vis(_) => {
                Some(Pane::Side)
            }
            Hit::Tree(_) | Hit::TreeArrow(_) | Hit::TreeEmpty | Hit::Search => Some(Pane::Tree),
            Hit::FilterHeader(_)
            | Hit::FilterRow(..)
            | Hit::FilterEmpty(_)
            | Hit::FilterThumb(_)
            | Hit::FilterTrack(_)
            | Hit::FilterSearch => Some(Pane::Filter),
            Hit::Manager(_) => Some(Pane::Manager),
            _ => None,
        }
    }

    fn left_down(&mut self, gfx: &Gfx, h: Hit, x: i32, y: i32, mods: Mods, double: bool) {
        if let Some(p) = Self::pane_for(h) {
            self.set_pane(p);
        }
        let s = self.u.scale;
        match h {
            Hit::LyricsLine(i) => self.lyrics_click(i),
            Hit::MenuBar(i) => {
                self.open_menubar(gfx, i, false);
                self.drag = Drag::MenuPress;
            }
            Hit::Button(i) => {
                if self.button_cmd(i).is_some() {
                    self.u.pressed = Hit::Button(i);
                    self.u.hover = Hit::Button(i);
                    self.drag = Drag::Button(i);
                    self.fx.capture = Some(true);
                    self.dirty_hit(h);
                }
            }
            Hit::Combo => {
                self.open_combo(gfx, false);
                self.drag = Drag::MenuPress;
            }
            Hit::Seek => {
                if self.seek_enabled() {
                    let frac = layout::slider_frac_at(self.f.toolbar.seek, x, s);
                    self.u.seek_drag = Some(frac);
                    self.drag = Drag::Seek;
                    self.fx.capture = Some(true);
                    self.dirty(self.f.toolbar.seek);
                }
            }
            Hit::Volume => {
                self.drag = Drag::Volume;
                self.u.volume_drag = true;
                self.fx.capture = Some(true);
                let frac = layout::slider_frac_at(self.f.toolbar.volume, x, s);
                self.set_volume_frac(frac);
                self.dirty(self.f.toolbar.volume);
                self.show_tooltip(Hit::Volume);
            }
            Hit::VSplit => {
                let split = match (&self.f.a, &self.f.b, &self.f.c) {
                    (Some(a), _, _) => Some(a.vsplit.x),
                    (None, Some(b), _) => Some(b.vsplit_left.x),
                    (None, None, Some(c)) => Some(c.vsplit_left.x),
                    _ => None,
                };
                if let Some(sx) = split {
                    self.drag = Drag::VSplit { grab: x - sx };
                    self.fx.capture = Some(true);
                    self.fx.cursor = Some(CursorKind::SizeWE);
                }
            }
            Hit::RightSplit => {
                let split = self
                    .f
                    .b
                    .as_ref()
                    .map(|b| b.vsplit_right.x)
                    .or_else(|| self.f.c.as_ref().map(|c| c.vsplit_right.x));
                if let Some(sx) = split {
                    self.drag = Drag::RightSplit { grab: x - sx };
                    self.fx.capture = Some(true);
                    self.fx.cursor = Some(CursorKind::SizeWE);
                }
            }
            Hit::HSplit => {
                let split = match (&self.f.a, &self.f.b, &self.f.c) {
                    (Some(a), _, _) => Some(a.hsplit.y),
                    (None, Some(b), _) => Some(b.hsplit.y),
                    (None, None, Some(c)) => Some(c.hsplit_left.y),
                    _ => None,
                };
                if let Some(sy) = split {
                    self.drag = Drag::HSplit { grab: y - sy };
                    self.fx.capture = Some(true);
                    self.fx.cursor = Some(CursorKind::SizeNS);
                }
            }
            Hit::HSplitRight => {
                if let Some(c) = &self.f.c {
                    self.drag = Drag::HSplitRight {
                        grab: y - c.hsplit_right.y,
                    };
                    self.fx.capture = Some(true);
                    self.fx.cursor = Some(CursorKind::SizeNS);
                }
            }
            Hit::DockSplit => {
                if let Some(ds) = self.f.dock_split() {
                    self.drag = Drag::DockSplit { grab: x - ds.x };
                    self.fx.capture = Some(true);
                    self.fx.cursor = Some(CursorKind::SizeWE);
                }
            }
            Hit::Tree(_) | Hit::TreeArrow(_) | Hit::TreeEmpty | Hit::Search => {
                self.tree_down(gfx, h, double);
                if matches!(h, Hit::Tree(_)) && !double && self.f.manager().is_some() {
                    // Dragged onto a playlist manager row, the node's tracks
                    // go to that playlist (Faz 40).
                    self.drag = Drag::TreeRow {
                        origin: (x, y),
                        moving: false,
                    };
                    self.fx.capture = Some(true);
                }
            }
            Hit::Manager(part) => self.manager_down(gfx, part, (x, y), mods, double),
            Hit::FilterHeader(_)
            | Hit::FilterRow(..)
            | Hit::FilterEmpty(_)
            | Hit::FilterThumb(_)
            | Hit::FilterTrack(_)
            | Hit::FilterSearch => self.filter_down(gfx, h, y, mods, double),
            Hit::Grid(place, part) => self.grid_down(gfx, place, part, y, mods, double),
            Hit::ScrollThumb => {
                if let Some(t) = scroll_thumb(&self.m, &self.u, &self.f) {
                    self.drag = Drag::Thumb { grab: y - t.y };
                    self.u.scroll_drag = true;
                    self.fx.capture = Some(true);
                    self.dirty(self.f.scrollbar);
                }
            }
            Hit::ScrollTrack => {
                if let Some(t) = scroll_thumb(&self.m, &self.u, &self.f) {
                    let dir = if y < t.y { -1 } else { 1 };
                    self.page(dir);
                    self.drag = Drag::Track { dir };
                    self.fx.capture = Some(true);
                    self.fx.timers.push((TIMER_REPEAT, Some(REPEAT_FIRST_MS)));
                }
            }
            Hit::Tab(i) => {
                if i != self.m.active {
                    self.set_active_tab(gfx, i);
                }
                if double {
                    self.begin_rename(i);
                } else {
                    self.drag = Drag::Tab {
                        index: i,
                        x0: x,
                        moving: false,
                    };
                    self.fx.capture = Some(true);
                }
            }
            Hit::HeaderCell(i) => self.header_down(i, x),
            Hit::HeaderDivider(i) => self.divider_down(i, x),
            Hit::TabStrip => {
                if double {
                    self.exec(gfx, Cmd::NewPlaylist);
                }
            }
            Hit::Row(i) => self.row_down(gfx, i, mods, double),
            Hit::GroupHeader(g) => self.group_down(g, mods),
            Hit::ListEmpty if !mods.ctrl => {
                if let Some(p) = self.m.active_playlist_mut() {
                    p.clear_selection();
                }
                self.selection_changed();
            }
            Hit::UpdateNotice => self.fx.platform.push(Cmd::UpdatePage),
            _ => {}
        }
    }

    fn row_down(&mut self, gfx: &Gfx, i: usize, mods: Mods, double: bool) {
        if double && !mods.any() {
            self.play_row(gfx, i);
            return;
        }
        let Some(p) = self.m.active_playlist_mut() else {
            return;
        };
        let mut deferred = false;
        if mods.ctrl && !mods.shift {
            p.ctrl_click(i);
        } else if mods.shift {
            p.shift_click(i, mods.ctrl);
        } else if p.is_selected(i) {
            // Keep the selection until release (it may become a drag).
            p.focus = Some(i);
            p.anchor = Some(i);
            deferred = true;
        } else {
            p.click(i);
        }
        self.drag = Drag::Row {
            index: i,
            deferred,
            origin: self.mouse,
            moving: false,
        };
        self.fx.capture = Some(true);
        self.selection_changed();
    }

    fn group_down(&mut self, g: usize, mods: Mods) {
        let Some(span) = self
            .u
            .lists
            .get(self.m.active)
            .and_then(|c| c.groups.spans.get(g))
            .copied()
        else {
            return;
        };
        let Some(p) = self.m.active_playlist_mut() else {
            return;
        };
        if span.len == 0 {
            return;
        }
        let first = span.first as usize;
        let last = first + span.len as usize - 1;
        if !mods.ctrl {
            p.clear_selection();
        }
        p.select_range(first, last, true);
        p.focus = Some(first);
        p.anchor = Some(first);
        self.selection_changed();
    }

    fn right_down(&mut self, gfx: &Gfx, h: Hit) {
        if let Some(p) = Self::pane_for(h) {
            self.set_pane(p);
        }
        match h {
            Hit::Tree(_) | Hit::TreeArrow(_) | Hit::TreeEmpty => self.tree_right_down(h),
            Hit::FilterHeader(_) | Hit::FilterRow(..) | Hit::FilterEmpty(_) => {
                self.filter_right_down(gfx, h)
            }
            Hit::Grid(place, part) => self.grid_right_down(place, part),
            Hit::Manager(part) => self.manager_right_down(gfx, part),
            Hit::Row(i) => {
                if let Some(p) = self.m.active_playlist_mut() {
                    if p.is_selected(i) {
                        p.focus = Some(i);
                    } else {
                        p.click(i);
                    }
                }
                self.selection_changed();
            }
            Hit::ListEmpty => {
                if let Some(p) = self.m.active_playlist_mut() {
                    p.clear_selection();
                }
                self.selection_changed();
            }
            _ => {}
        }
    }

    pub fn mouse_up(&mut self, gfx: &Gfx, button: MouseButton, x: i32, y: i32, mods: Mods) {
        self.mouse = (x, y);
        self.u.prepare(&self.m);
        if self.menu.is_some() {
            self.menu_mouse_up(gfx, x, y);
            return;
        }
        match button {
            MouseButton::Left => self.left_up(gfx, x, y, mods),
            MouseButton::Right => {
                if self.drag == Drag::None {
                    let h = hit_test(&self.m, &self.u, &self.f, x, y);
                    self.context_menu(gfx, h, x, y, false);
                }
            }
            MouseButton::Middle => {}
        }
    }

    fn left_up(&mut self, gfx: &Gfx, x: i32, y: i32, mods: Mods) {
        let h = hit_test(&self.m, &self.u, &self.f, x, y);
        let drag = std::mem::replace(&mut self.drag, Drag::None);
        match drag {
            Drag::None => return,
            Drag::Button(i) => {
                self.u.pressed = Hit::None;
                self.dirty_hit(Hit::Button(i));
                if h == Hit::Button(i) {
                    if let Some(cmd) = self.button_cmd(i) {
                        self.exec(gfx, cmd);
                    }
                }
            }
            Drag::Seek => {
                if let Some(frac) = self.u.seek_drag.take() {
                    if playback::seek_frac(&mut self.m, frac) {
                        self.player.seek(&mut self.m, (self.clock)());
                        self.dirty_status();
                    }
                }
                self.dirty(self.f.toolbar.seek);
            }
            Drag::Volume => {
                self.u.volume_drag = false;
                self.dirty(self.f.toolbar.volume);
                self.hide_tooltip();
            }
            Drag::Thumb { .. } => {
                self.u.scroll_drag = false;
                self.dirty(self.f.scrollbar);
            }
            Drag::Track { .. } => {
                self.fx.timers.push((TIMER_REPEAT, None));
            }
            Drag::FilterThumb { .. } => self.filter_thumb_end(),
            Drag::GridThumb { .. } => self.grid_thumb_end(),
            Drag::ManagerThumb { .. } => self.manager_thumb_end(),
            Drag::ManagerRow { .. } => self.dirty_manager(),
            Drag::DockSplit { .. } => self.fx.save_state = true,
            Drag::TreeRow { moving, .. } => {
                if moving {
                    self.tree_drag_end(gfx);
                }
            }
            // Rows dropped onto a playlist manager row (Faz 40; Shift moves).
            Drag::Row { moving: true, .. } if self.u.plman.drop.is_some() => {
                self.manager_drop_rows(mods.shift)
            }
            Drag::Row { moving: true, .. }
            | Drag::ColumnResize { .. }
            | Drag::Header { .. }
            | Drag::Tab { .. } => self.edit_drag_end(gfx, drag, h),
            Drag::Row {
                index, deferred, ..
            } => {
                if deferred && h == Hit::Row(index) {
                    if let Some(p) = self.m.active_playlist_mut() {
                        p.click(index);
                    }
                    self.selection_changed();
                }
            }
            Drag::VSplit { .. }
            | Drag::RightSplit { .. }
            | Drag::HSplit { .. }
            | Drag::HSplitRight { .. }
            | Drag::MenuPress => {}
        }
        self.fx.capture = Some(false);
        self.u.hover = Hit::None;
        self.set_hover(h);
        self.fx.cursor = Some(Self::cursor_for(h));
    }

    pub fn wheel(&mut self, gfx: &Gfx, delta: i32, x: i32, y: i32, _mods: Mods) {
        if self.menu.is_some() {
            return;
        }
        self.u.prepare(&self.m);
        self.hide_tooltip();
        let h = hit_test(&self.m, &self.u, &self.f, x, y);
        match h {
            Hit::Row(_)
            | Hit::GroupHeader(_)
            | Hit::ListEmpty
            | Hit::ScrollThumb
            | Hit::ScrollTrack
            | Hit::HeaderCell(_)
            | Hit::HeaderDivider(_) => {
                if self.wheel_lines == u32::MAX {
                    self.page(if delta > 0 { -1 } else { 1 });
                } else {
                    let row = self
                        .u
                        .lists
                        .get(self.m.active)
                        .map(|c| c.groups.row_h as i32)
                        .unwrap_or(19);
                    let total = self.wheel_rest + delta * self.wheel_lines as i32 * row;
                    let step = total / 120;
                    self.wheel_rest = total % 120;
                    self.scroll_by(-(step as i64));
                }
            }
            Hit::Tree(_) | Hit::TreeArrow(_) | Hit::TreeEmpty => self.tree_wheel(delta),
            Hit::FilterHeader(_)
            | Hit::FilterRow(..)
            | Hit::FilterEmpty(_)
            | Hit::FilterThumb(_)
            | Hit::FilterTrack(_) => self.filter_wheel(h, delta),
            Hit::Grid(place, _) => self.grid_wheel(place, delta),
            Hit::Manager(_) => self.manager_wheel(delta),
            Hit::Lyrics | Hit::LyricsLine(_) => self.lyrics_wheel(delta),
            Hit::Props => {
                let max = self.props_max_scroll();
                let row = px(props::ROW_H, self.u.scale);
                let lines = if self.wheel_lines == u32::MAX {
                    3
                } else {
                    self.wheel_lines as i32
                };
                let v = (self.u.props_scroll - delta * lines * row / 120).clamp(0, max);
                if v != self.u.props_scroll {
                    self.u.props_scroll = v;
                    self.dirty_side();
                }
            }
            _ => {}
        }
        // Rows moved under the cursor.
        self.hover_at(gfx, x, y);
    }

    fn props_max_scroll(&self) -> i32 {
        let Some(props_r) = self.f.props() else {
            return 0;
        };
        let s = self.u.scale;
        let n = self.props_rows().len() as i32;
        let view = props_r.h - 2 - px(props::HEADER_H, s);
        (n * px(props::ROW_H, s) - view).max(0)
    }

    pub fn timer(&mut self, gfx: &Gfx, id: usize) {
        match id {
            TIMER_MENU => {
                self.fx.timers.push((TIMER_MENU, None));
                let s = self.u.scale;
                let measure = |t: &str, wt: u16| gfx.measure(t, font(s, wt));
                if let Some(om) = self.menu.as_mut() {
                    let out = om.stack.commit(&measure);
                    self.menu_outcome(gfx, out, false);
                }
            }
            TIMER_TOOLTIP => {
                self.fx.timers.push((TIMER_TOOLTIP, None));
                if self.menu.is_none() && self.drag == Drag::None {
                    let h = self.u.hover;
                    if h == Hit::Props {
                        // The selection or the scroll position may have changed.
                        let (x, y) = self.mouse;
                        self.props_tip = self.props_tip_at(gfx, x, y);
                    }
                    self.show_tooltip(h);
                }
            }
            TIMER_REPEAT => {
                if let Drag::Track { dir } = self.drag {
                    if let Some(t) = scroll_thumb(&self.m, &self.u, &self.f) {
                        let y = self.mouse.1;
                        if (dir < 0 && y < t.y) || (dir > 0 && y >= t.bottom()) {
                            self.page(dir);
                        }
                    }
                    self.fx.timers.push((TIMER_REPEAT, Some(REPEAT_NEXT_MS)));
                } else {
                    self.fx.timers.push((TIMER_REPEAT, None));
                }
            }
            TIMER_POSITION => {
                self.tick_position();
                self.intro_tick(gfx);
            }
            TIMER_SLEEP => self.sleep_tick(gfx),
            TIMER_FILTER => self.filter_timer(gfx),
            TIMER_GRID => self.grid_timer(gfx),
            TIMER_LYRICS => self.lyrics_timer_fired(),
            TIMER_VIS => self.vis_tick(),
            TIMER_DRAG_SCROLL => self.drag_scroll_tick(gfx),
            TIMER_AUTOSAVE => {
                self.fx.timers.push((TIMER_AUTOSAVE, None));
                self.save_playlists(false);
            }
            TIMER_STATE => self.fx.save_state = true,
            TIMER_MESSAGE => {
                let now = (self.clock)();
                if matches!(&self.u.message, Some((_, until)) if *until <= now) {
                    self.u.message = None;
                    self.dirty_status();
                    self.fx.timers.push((TIMER_MESSAGE, None));
                }
            }
            _ => {}
        }
    }

    /// Shows (`Some("Update available: v0.2.0")`) or removes the update notice
    /// at the start of the status bar's right part (§16).
    pub fn set_update_notice(&mut self, gfx: &Gfx, notice: Option<String>) {
        if self.u.update_notice == notice {
            return;
        }
        self.u.update_notice = notice;
        self.relayout(gfx);
        self.dirty_status();
        if self.u.hover == Hit::UpdateNotice && self.u.update_notice.is_none() {
            self.set_hover(Hit::None);
        }
    }

    /// Shows a transient status bar message (5 s).
    pub fn message(&mut self, text: impl Into<String>) {
        let until = (self.clock)() + MESSAGE_MS;
        self.u.message = Some((text.into(), until));
        self.dirty_status();
        self.fx
            .timers
            .push((TIMER_MESSAGE, Some(MESSAGE_MS as u32)));
    }

    pub fn focus_changed(&mut self, focused: bool) {
        if self.u.window_focused == focused {
            return;
        }
        self.u.window_focused = focused;
        self.dirty(self.f.rows);
        self.dirty_toolbar();
        self.dirty_filter();
        self.dirty_grid();
        self.dirty_manager();
        if !focused {
            self.close_menu();
            self.exit_menu_keyboard();
            self.alt_pending = false;
            self.cancel_drag();
        }
    }

    pub fn capture_lost(&mut self) {
        if self.menu.is_some() {
            self.close_menu();
        }
        self.cancel_drag();
    }

    fn cancel_drag(&mut self) {
        match std::mem::replace(&mut self.drag, Drag::None) {
            Drag::None => {}
            Drag::Button(i) => {
                self.u.pressed = Hit::None;
                self.dirty_hit(Hit::Button(i));
            }
            Drag::Seek => {
                self.u.seek_drag = None;
                self.dirty(self.f.toolbar.seek);
            }
            Drag::Volume => {
                self.u.volume_drag = false;
                self.dirty(self.f.toolbar.volume);
                self.hide_tooltip();
            }
            Drag::Thumb { .. } => {
                self.u.scroll_drag = false;
                self.dirty(self.f.scrollbar);
            }
            Drag::Track { .. } => self.fx.timers.push((TIMER_REPEAT, None)),
            Drag::FilterThumb { .. } => self.filter_thumb_end(),
            Drag::GridThumb { .. } => self.grid_thumb_end(),
            Drag::ManagerThumb { .. } => self.manager_thumb_end(),
            Drag::TreeRow { .. } => self.set_manager_drop(None),
            d @ (Drag::Row { .. } | Drag::Header { .. } | Drag::ColumnResize { .. }) => {
                self.edit_drag_cancel(d)
            }
            _ => {}
        }
    }

    // ----- menus --------------------------------------------------------------

    fn menu_env(&self) -> MenuEnv<'_> {
        MenuEnv {
            m: &self.m,
            u: &self.u,
            keys: &self.keys,
            always_on_top: self.env.always_on_top,
            exclusive: self.env.exclusive,
            crossfeed: self.env.crossfeed,
            devices: &self.env.devices,
            device: self.env.device,
            asio: &self.env.asio,
            asio_device: self.env.asio_device,
            can_undo: self.undo_state().0,
            can_redo: self.undo_state().1,
            sleep_left_ms: self.sleep_left_ms(),
            quick_tags: &self.quick.labels,
            lyrics_visible: if self.u.lyrics_in_window() {
                self.env.lyrics_visible
            } else if self.u.layout == LayoutKind::Custom {
                self.u.c.lyrics_visible
            } else {
                self.u.b.lyrics_visible
            },
        }
    }

    fn open_menu(
        &mut self,
        gfx: &Gfx,
        source: MenuSource,
        menu: Menu,
        anchor: Anchor,
        keyboard: bool,
    ) {
        self.close_menu();
        let s = self.u.scale;
        let measure = |t: &str, wt: u16| gfx.measure(t, font(s, wt));
        let mut st = Stack::open(menu, anchor, self.bounds(), s, &measure);
        if keyboard {
            st = st.with_keyboard();
        }
        match source {
            MenuSource::MenuBar(i) => {
                self.u.menu_open = Some(i);
                self.u.menu_kbd = None;
                self.u.mnemonics = keyboard;
                self.dirty_menubar();
            }
            MenuSource::Combo => {
                self.u.combo_open = true;
                self.dirty(self.f.toolbar.combo);
            }
            _ => {}
        }
        self.hide_tooltip();
        self.menu = Some(OpenMenu { source, stack: st });
        self.fx.menus = true;
        self.fx.capture = Some(true);
    }

    pub fn open_menubar(&mut self, gfx: &Gfx, i: usize, keyboard: bool) {
        let Some(anchor) = self.f.menu_items.get(i).copied() else {
            return;
        };
        let menu = menus::menubar(i, &self.menu_env());
        let menu = menu_custom::apply(menu, menu_custom::Which::Bar(i), &self.menu_hidden);
        let menu = self.with_custom_commands(menu, MenuSource::MenuBar(i));
        self.open_menu(
            gfx,
            MenuSource::MenuBar(i),
            menu,
            Anchor::Below(anchor),
            keyboard,
        );
    }

    pub fn open_combo(&mut self, gfx: &Gfx, keyboard: bool) {
        let anchor = self.f.toolbar.combo;
        let menu = menus::order_menu(self.m.order, &self.menu_env());
        self.open_menu(
            gfx,
            MenuSource::Combo,
            menu,
            Anchor::Below(anchor),
            keyboard,
        );
    }

    /// Opens the context menu of the element under (x, y).
    pub fn context_menu(&mut self, gfx: &Gfx, h: Hit, x: i32, y: i32, keyboard: bool) {
        let (source, menu) = match h {
            Hit::Row(_) | Hit::GroupHeader(_) | Hit::ListEmpty => {
                let menu = menus::row_context(&self.menu_env());
                let menu = menu_custom::apply(menu, menu_custom::Which::Row, &self.menu_hidden);
                (
                    MenuSource::Row,
                    self.with_custom_commands(menu, MenuSource::Row),
                )
            }
            Hit::Tab(i) => {
                self.context_tab = Some(i);
                (
                    MenuSource::Tab(Some(i)),
                    menus::tab_context(&self.menu_env(), true),
                )
            }
            Hit::TabStrip => {
                self.context_tab = None;
                (
                    MenuSource::Tab(None),
                    menus::tab_context(&self.menu_env(), false),
                )
            }
            Hit::HeaderCell(_) | Hit::HeaderDivider(_) => {
                let visible: Vec<listview::Col> = self.u.columns().iter().map(|c| c.col).collect();
                let target = match h {
                    Hit::HeaderCell(i) => match self.u.columns().get(i).map(|c| c.col) {
                        Some(listview::Col::Custom(id)) => Some(id),
                        _ => None,
                    },
                    _ => None,
                };
                (
                    MenuSource::Header,
                    menus::header_context(&visible, &self.u.custom, target),
                )
            }
            Hit::Tree(_) | Hit::TreeArrow(_) | Hit::TreeEmpty => {
                self.tree_context_menu(gfx, x, y, keyboard);
                return;
            }
            Hit::Search => {
                self.search_context_menu(gfx, x, y, keyboard);
                return;
            }
            Hit::FilterHeader(_)
            | Hit::FilterRow(..)
            | Hit::FilterEmpty(_)
            | Hit::FilterThumb(_)
            | Hit::FilterTrack(_) => {
                self.filter_context_menu(gfx, h, x, y, keyboard);
                return;
            }
            Hit::Grid(..) => {
                self.grid_context_menu(gfx, x, y, keyboard);
                return;
            }
            Hit::Manager(part) if part != crate::ui::widgets::plman::Part::Search => {
                self.manager_context_menu(gfx, x, y, keyboard);
                return;
            }
            Hit::Art => {
                let sel = self
                    .m
                    .active_playlist()
                    .is_some_and(|p| p.selected_count() > 0);
                (
                    MenuSource::Art,
                    menus::art_context(self.u.art.is_some(), sel),
                )
            }
            Hit::Lyrics | Hit::LyricsLine(_) => {
                (MenuSource::Lyrics, menus::lyrics_context(&self.menu_env()))
            }
            Hit::Vis(k) => (MenuSource::Vis(k), menus::vis_context(k, &self.u.vis.opts)),
            _ => return,
        };
        self.open_menu(gfx, source, menu, Anchor::At(x, y), keyboard);
    }

    /// `Shift+F10` / Apps key: the context menu of the focused row.
    fn keyboard_context_menu(&mut self, gfx: &Gfx) {
        if self.u.pane == Pane::Tree && self.f.tree().is_some() {
            self.tree_keyboard_menu(gfx);
            return;
        }
        if self.u.pane == Pane::Filter && self.f.filter().is_some() {
            self.filter_keyboard_menu(gfx);
            return;
        }
        if self.u.pane == Pane::Grid {
            self.grid_keyboard_menu(gfx);
            return;
        }
        if self.u.pane == Pane::Manager && self.f.manager().is_some() {
            self.manager_keyboard_menu(gfx);
            return;
        }
        if self.u.pane != Pane::List {
            return;
        }
        let focus = self.m.active_playlist().and_then(|p| p.focus);
        let (x, y) = match focus.and_then(|i| self.row_rect(i)) {
            Some(r) => (r.x + px(40, self.u.scale), r.bottom()),
            None => (self.f.rows.x + px(40, self.u.scale), self.f.rows.y),
        };
        let h = match focus {
            Some(i) => Hit::Row(i),
            None => Hit::ListEmpty,
        };
        self.context_menu(gfx, h, x, y, true);
    }

    pub fn close_menu(&mut self) {
        let Some(om) = self.menu.take() else {
            return;
        };
        match om.source {
            MenuSource::MenuBar(_) => {
                self.u.menu_open = None;
                self.dirty_menubar();
            }
            MenuSource::Combo => {
                self.u.combo_open = false;
                self.dirty(self.f.toolbar.combo);
            }
            _ => {}
        }
        if self.u.menu_kbd.is_none() && self.u.mnemonics {
            self.u.mnemonics = false;
            self.dirty_menubar();
        }
        if self.drag == Drag::MenuPress {
            self.drag = Drag::None;
        }
        self.fx.menus = true;
        self.fx.capture = Some(false);
        self.fx.timers.push((TIMER_MENU, None));
    }

    fn enter_menu_keyboard(&mut self, i: usize) {
        self.u.menu_kbd = Some(i);
        self.u.mnemonics = true;
        self.dirty_menubar();
    }

    fn exit_menu_keyboard(&mut self) {
        if self.u.menu_kbd.is_some() || self.u.mnemonics {
            self.u.menu_kbd = None;
            self.u.mnemonics = false;
            self.dirty_menubar();
        }
    }

    fn menu_outcome(&mut self, gfx: &Gfx, out: Outcome, from_esc: bool) {
        let Some(source) = self.menu.as_ref().map(|om| om.source) else {
            return;
        };
        let keyboard = self.menu.as_ref().is_some_and(|om| om.stack.keyboard);
        match out {
            Outcome::None => {}
            Outcome::Redraw => self.fx.menus = true,
            Outcome::Delay => {
                self.fx.menus = true;
                self.fx.timers.push((TIMER_MENU, Some(self.menu_delay_ms)));
            }
            Outcome::Invoke(cmd) => {
                self.close_menu();
                self.exit_menu_keyboard();
                self.exec_from(gfx, source, cmd);
                self.refocus_search(source);
            }
            Outcome::Close => {
                self.close_menu();
                match source {
                    MenuSource::MenuBar(i) if from_esc => self.enter_menu_keyboard(i),
                    _ => self.exit_menu_keyboard(),
                }
                if from_esc {
                    self.refocus_search(source);
                }
            }
            Outcome::Prev | Outcome::Next => {
                if let MenuSource::MenuBar(i) = source {
                    let n = menubar::MENUS.len();
                    let j = if out == Outcome::Prev {
                        (i + n - 1) % n
                    } else {
                        (i + 1) % n
                    };
                    self.open_menubar(gfx, j, keyboard);
                    self.u.mnemonics = true;
                }
            }
        }
    }

    fn menu_mouse_move(&mut self, gfx: &Gfx, x: i32, y: i32) {
        let Some(om) = self.menu.as_mut() else {
            return;
        };
        let inside = om.stack.contains(x, y);
        let source = om.source;
        let out = om.stack.mouse_move(x, y);
        if !inside {
            // Tracking across the menu bar switches menus.
            if let MenuSource::MenuBar(i) = source {
                if let Hit::MenuBar(j) = hit_test(&self.m, &self.u, &self.f, x, y) {
                    if j != i {
                        let keep_press = self.drag == Drag::MenuPress;
                        self.open_menubar(gfx, j, false);
                        if keep_press {
                            self.drag = Drag::MenuPress;
                        }
                        return;
                    }
                }
            }
        }
        self.menu_outcome(gfx, out, false);
    }

    fn menu_mouse_down(&mut self, gfx: &Gfx, x: i32, y: i32) {
        let s = self.u.scale;
        let measure = |t: &str, wt: u16| gfx.measure(t, font(s, wt));
        let Some(om) = self.menu.as_mut() else {
            return;
        };
        if om.stack.contains(x, y) {
            let out = om.stack.mouse_down(x, y, &measure);
            self.menu_outcome(gfx, out, false);
            return;
        }
        let source = om.source;
        let h = hit_test(&self.m, &self.u, &self.f, x, y);
        match (source, h) {
            (MenuSource::MenuBar(i), Hit::MenuBar(j)) if i != j => {
                self.open_menubar(gfx, j, false);
                self.drag = Drag::MenuPress;
            }
            _ => {
                // Clicking outside closes the menu; the click is consumed.
                self.close_menu();
                self.exit_menu_keyboard();
            }
        }
    }

    fn menu_mouse_up(&mut self, gfx: &Gfx, x: i32, y: i32) {
        let Some(om) = self.menu.as_mut() else {
            return;
        };
        if om.stack.contains(x, y) {
            let out = om.stack.mouse_up(x, y);
            self.menu_outcome(gfx, out, false);
        }
        if self.drag == Drag::MenuPress {
            self.drag = Drag::None;
        }
    }

    // ----- keyboard -------------------------------------------------------------

    pub fn key_down(&mut self, gfx: &Gfx, vk: u32, mods: Mods, repeat: bool) {
        self.u.prepare(&self.m);
        self.hide_tooltip();
        if vk == VK_MENU {
            if !repeat {
                if self.menu.is_some() {
                    // Alt closes an open menu and leaves menu mode.
                    self.close_menu();
                    self.exit_menu_keyboard();
                    self.alt_pending = false;
                } else {
                    self.alt_pending = true;
                    if !self.u.mnemonics {
                        self.u.mnemonics = true;
                        self.dirty_menubar();
                    }
                }
            }
            return;
        }
        if vk == VK_SHIFT || vk == VK_CONTROL {
            return;
        }
        self.alt_pending = false;
        if self.menu.is_some() {
            self.menu_key(gfx, vk, mods);
            return;
        }
        if let Some(i) = self.u.menu_kbd {
            self.menubar_key(gfx, i, vk);
            return;
        }
        if vk == VK_F10 && !mods.any() {
            self.enter_menu_keyboard(0);
            return;
        }
        if (vk == VK_F10 && mods.shift && !mods.ctrl && !mods.alt) || vk == VK_APPS {
            self.keyboard_context_menu(gfx);
            return;
        }
        if let Some(b) = self.u.focused_button {
            if self.button_key(gfx, b, vk, mods) {
                return;
            }
        }
        if self.u.combo_focused && self.combo_key(gfx, vk, mods) {
            return;
        }
        if vk == VK_TAB && !mods.ctrl && !mods.alt {
            if self.u.filter.search_focused && self.f.filter().is_some() {
                // The filter panel's search box sends its Tab here too.
                self.filter_search_tab(mods.shift);
                return;
            }
            if self.u.plman.search_focused && self.f.manager().is_some() {
                self.manager_search_tab(mods.shift);
                return;
            }
            let in_filter = self.u.pane == Pane::Filter
                && self.f.filter().is_some()
                && self.u.focused_button.is_none()
                && !self.u.combo_focused;
            if !(in_filter && self.filter_tab(mods.shift)) {
                self.cycle_focus(mods.shift);
            }
            return;
        }
        if vk == VK_ESCAPE {
            self.clear_keyboard_focus();
            return;
        }
        if vk == VK_SPACE && !mods.any() && self.find_active() {
            // The character handler appends the space to the search.
            return;
        }
        if self.u.pane == Pane::List && self.f.grid.is_some() {
            // The centre view stands in for the hidden playlist.
            self.focus_grid(crate::ui::widgets::albumgrid::Place::Center);
        }
        if self.u.pane == Pane::List
            && self.u.focused_button.is_none()
            && !self.u.combo_focused
            && self.list_key(vk, mods)
        {
            return;
        }
        if self.u.pane == Pane::Tree
            && self.f.tree().is_some()
            && self.u.focused_button.is_none()
            && !self.u.combo_focused
            && self.tree_key(gfx, vk, mods)
        {
            return;
        }
        if self.u.pane == Pane::Filter
            && self.f.filter().is_some()
            && self.u.focused_button.is_none()
            && !self.u.combo_focused
            && !self.u.filter.search_focused
            && self.filter_key(gfx, vk, mods)
        {
            return;
        }
        if self.u.pane == Pane::Grid
            && self.u.focused_button.is_none()
            && !self.u.combo_focused
            && self.grid_key(gfx, vk, mods)
        {
            return;
        }
        if self.u.pane == Pane::Manager
            && self.f.manager().is_some()
            && self.u.focused_button.is_none()
            && !self.u.combo_focused
            && !self.u.plman.search_focused
            && self.manager_key(gfx, vk, mods)
        {
            return;
        }
        let chord = Chord {
            vk: vk as u16,
            ctrl: mods.ctrl,
            shift: mods.shift,
            alt: mods.alt,
            win: false,
        };
        if let Some(cmd) = self.keys.lookup(chord) {
            if self.grid_center_keys() && grid::on_hidden_rows(cmd) {
                return;
            }
            self.exec(gfx, cmd);
        }
    }

    /// View › Album grid has the keyboard (the playlist is hidden under it).
    fn grid_center_keys(&self) -> bool {
        use crate::ui::widgets::albumgrid::Place;
        self.f.grid.is_some() && self.u.pane == Pane::Grid && self.u.grid.place == Place::Center
    }

    pub fn key_up(&mut self, gfx: &Gfx, vk: u32) {
        let _ = gfx;
        if vk != VK_MENU {
            return;
        }
        if self.alt_pending {
            self.alt_pending = false;
            if self.u.menu_kbd.is_some() {
                self.exit_menu_keyboard();
            } else {
                self.enter_menu_keyboard(0);
            }
        } else if self.u.menu_kbd.is_none() && self.menu.is_none() && self.u.mnemonics {
            self.u.mnemonics = false;
            self.dirty_menubar();
        }
    }

    fn menu_key(&mut self, gfx: &Gfx, vk: u32, mods: Mods) {
        if vk == VK_F10 && !mods.any() {
            self.close_menu();
            self.exit_menu_keyboard();
            return;
        }
        // Letters with Alt held arrive as WM_SYSCHAR (see `sys_char`).
        let s = self.u.scale;
        let measure = |t: &str, wt: u16| gfx.measure(t, font(s, wt));
        let Some(om) = self.menu.as_mut() else {
            return;
        };
        let out = om.stack.key(vk, &measure);
        self.menu_outcome(gfx, out, vk == VK_ESCAPE);
    }

    fn menubar_key(&mut self, gfx: &Gfx, i: usize, vk: u32) {
        let n = menubar::MENUS.len();
        match vk {
            VK_LEFT => {
                self.u.menu_kbd = Some((i + n - 1) % n);
                self.dirty_menubar();
            }
            VK_RIGHT => {
                self.u.menu_kbd = Some((i + 1) % n);
                self.dirty_menubar();
            }
            VK_RETURN | VK_DOWN | VK_UP | VK_SPACE => {
                self.open_menubar(gfx, i, true);
            }
            VK_ESCAPE | VK_F10 => self.exit_menu_keyboard(),
            _ => {}
        }
    }

    /// Characters (WM_CHAR): menu mnemonics and type-to-find.
    pub fn char(&mut self, gfx: &Gfx, c: char) {
        if self.menu.is_some() {
            self.menu_char(gfx, c);
            return;
        }
        if self.u.menu_kbd.is_some() {
            if let Some(i) = menubar_mnemonic(c) {
                self.open_menubar(gfx, i, true);
            }
            return;
        }
        if (c as u32) < 0x20 || c == '\u{7F}' {
            return;
        }
        if self.u.focused_button.is_some() || self.u.combo_focused {
            return;
        }
        if self.u.pane == Pane::List && self.f.grid.is_some() {
            self.focus_grid(crate::ui::widgets::albumgrid::Place::Center);
        }
        if self.u.pane == Pane::List {
            self.type_to_find(c);
        } else if self.u.pane == Pane::Filter
            && self.f.filter().is_some()
            && !self.u.filter.search_focused
        {
            self.filter_find(gfx, c);
        } else if self.u.pane == Pane::Grid {
            self.grid_find(gfx, c);
        } else if self.u.pane == Pane::Manager
            && self.f.manager().is_some()
            && !self.u.plman.search_focused
        {
            self.manager_find(gfx, c);
        }
    }

    /// Alt + character (WM_SYSCHAR): opens the menu with that mnemonic.
    pub fn sys_char(&mut self, gfx: &Gfx, c: char) {
        self.alt_pending = false;
        if self.menu.is_some() {
            self.menu_char(gfx, c);
            return;
        }
        if let Some(i) = menubar_mnemonic(c) {
            self.open_menubar(gfx, i, true);
        }
    }

    fn menu_char(&mut self, gfx: &Gfx, c: char) {
        let s = self.u.scale;
        let measure = |t: &str, wt: u16| gfx.measure(t, font(s, wt));
        let Some(om) = self.menu.as_mut() else {
            return;
        };
        let out = om.stack.char(c, &measure);
        self.menu_outcome(gfx, out, false);
    }

    fn button_key(&mut self, gfx: &Gfx, b: usize, vk: u32, mods: Mods) -> bool {
        if mods.ctrl || mods.alt {
            return false;
        }
        match vk {
            VK_SPACE | VK_RETURN => {
                if let Some(cmd) = self.button_cmd(b) {
                    self.exec(gfx, cmd);
                }
                true
            }
            VK_LEFT | VK_RIGHT => {
                let dir = if vk == VK_LEFT { -1 } else { 1 };
                if let Some(n) = self.next_enabled_button(b as i32, dir) {
                    self.u.focused_button = Some(n);
                    self.dirty_toolbar();
                }
                true
            }
            _ => false,
        }
    }

    fn next_enabled_button(&self, from: i32, dir: i32) -> Option<usize> {
        let n = self.f.toolbar.tools.len() as i32;
        let mut i = from + dir;
        while (0..n).contains(&i) {
            if self.button_cmd(i as usize).is_some() {
                return Some(i as usize);
            }
            i += dir;
        }
        None
    }

    /// The command toolbar button `i` runs now, if it can be used (Faz 41).
    fn button_cmd(&self, i: usize) -> Option<Cmd> {
        let tool = *self.f.toolbar.tools.get(i)?;
        if !tool.enabled(&self.m) {
            return None;
        }
        tool.cmd(&self.m)
    }

    /// A toolbar button's tooltip: its name and the shortcut of the command
    /// it runs, as the menus show it (`Pause (Space)`).
    fn button_tooltip(&self, i: usize) -> Option<String> {
        let tool = *self.f.toolbar.tools.get(i)?;
        let name = match tool {
            Tool::OrderCycle => t!("tools.order_cycle_tip", order = self.m.order.label()),
            _ => tool.label().to_string(),
        };
        let key = tool
            .cmd(&self.m)
            .map(|c| self.keys.label_for(c))
            .unwrap_or_default();
        Some(if key.is_empty() {
            name
        } else {
            format!("{name} ({key})")
        })
    }

    /// The toolbar's items, size or visibility changed (Faz 41): the layout
    /// follows and the keyboard focus leaves its buttons.
    pub fn toolbar_changed(&mut self, gfx: &Gfx) {
        self.u.focused_button = None;
        self.relayout(gfx);
        if self.f.toolbar.combo.w == 0 {
            self.u.combo_focused = false;
        }
        self.fx.art = true;
        self.redraw_all();
    }

    /// Mute: the volume to silence, or back to where it was (Faz 41).
    fn toggle_mute(&mut self) {
        let db = if self.m.volume_db == f32::NEG_INFINITY {
            self.pre_mute_db.take().unwrap_or(UNMUTE_DB)
        } else {
            self.pre_mute_db = Some(self.m.volume_db);
            f32::NEG_INFINITY
        };
        if playback::set_volume_db(&mut self.m, db) {
            self.player.set_volume(self.m.engine_volume_db());
            self.dirty(self.f.toolbar.volume);
            self.dirty(self.f.toolbar.volume_icon);
            self.dirty_mute();
        }
    }

    fn combo_key(&mut self, gfx: &Gfx, vk: u32, mods: Mods) -> bool {
        use super::model::Order;
        if (vk == VK_DOWN && mods.alt) || vk == VK_F4 || (vk == VK_SPACE && !mods.any()) {
            self.open_combo(gfx, true);
            return true;
        }
        if mods.any() {
            return false;
        }
        let idx = Order::ALL
            .iter()
            .position(|o| *o == self.m.order)
            .unwrap_or(0);
        let next = match vk {
            VK_UP | VK_LEFT => idx.checked_sub(1),
            VK_DOWN | VK_RIGHT => (idx + 1 < Order::ALL.len()).then_some(idx + 1),
            VK_HOME => Some(0),
            VK_END => Some(Order::ALL.len() - 1),
            _ => return false,
        };
        if let Some(o) = next.and_then(|i| Order::ALL.get(i)) {
            self.exec(gfx, Cmd::SetOrder(*o));
        }
        true
    }

    /// Tab order: list → enabled toolbar buttons → order combo → list; the
    /// library panel's search box and tree, and the filter panel's search box and
    /// lists, come after the combo when they show.
    fn cycle_focus(&mut self, back: bool) {
        // Above any toolbar button index (Faz 41: the buttons are configured).
        const COMBO: usize = 1 << 16;
        const SEARCH: usize = COMBO + 1;
        const TREE: usize = COMBO + 2;
        const FILTER: usize = COMBO + 3;
        const FILTER_SEARCH: usize = COMBO + 4;
        const GRID: usize = COMBO + 5;
        const PLMAN_SEARCH: usize = COMBO + 6;
        const PLMAN: usize = COMBO + 7;
        let buttons: Vec<usize> = (0..self.f.toolbar.tools.len())
            .filter(|&i| self.button_cmd(i).is_some())
            .collect();
        // Stops: None = list, Some(i) = button i, then the combo; in layout B the
        // search box and the tree follow (screen order, wrapping to the list).
        let mut stops: Vec<Option<usize>> = vec![None];
        stops.extend(buttons.into_iter().map(Some));
        if self.f.toolbar.combo.w > 0 {
            stops.push(Some(COMBO));
        }
        let b = self.f.tree().is_some();
        if b {
            stops.extend([Some(SEARCH), Some(TREE)]);
        }
        let filter = self.f.filter().is_some();
        if filter {
            stops.extend([Some(FILTER_SEARCH), Some(FILTER)]);
        }
        // The album grid panel (Faz 35); the centre view is the list's stop.
        use crate::ui::widgets::albumgrid::Place;
        let grid = self.f.album_grid().is_some();
        if grid {
            stops.push(Some(GRID));
        }
        // The playlist manager (Faz 40): its search box, then its rows.
        let plman = self.f.manager().is_some();
        if plman {
            stops.extend([Some(PLMAN_SEARCH), Some(PLMAN)]);
        }
        let cur = if self.u.combo_focused {
            Some(COMBO)
        } else if self.u.focused_button.is_some() {
            self.u.focused_button
        } else if b && self.u.pane == Pane::Tree {
            Some(TREE)
        } else if filter && self.u.filter.search_focused {
            Some(FILTER_SEARCH)
        } else if filter && self.u.pane == Pane::Filter {
            Some(FILTER)
        } else if grid && self.u.pane == Pane::Grid && self.u.grid.place == Place::Panel {
            Some(GRID)
        } else if plman && self.u.plman.search_focused {
            Some(PLMAN_SEARCH)
        } else if plman && self.u.pane == Pane::Manager {
            Some(PLMAN)
        } else {
            None
        };
        let pos = stops.iter().position(|s| *s == cur).unwrap_or(0);
        let n = stops.len();
        let next = if back {
            (pos + n - 1) % n
        } else {
            (pos + 1) % n
        };
        let target = stops.get(next).copied().flatten();
        self.u.focused_button = target.filter(|&i| i < COMBO);
        self.u.combo_focused = target == Some(COMBO);
        if target != Some(FILTER_SEARCH) {
            self.leave_filter_search();
        }
        if target != Some(PLMAN_SEARCH) {
            self.leave_manager_search();
        }
        match target {
            None if self.f.grid.is_some() => self.focus_grid(Place::Center),
            None => self.set_pane(Pane::List),
            Some(GRID) => self.focus_grid(Place::Panel),
            Some(PLMAN_SEARCH) => self.focus_manager_search(),
            Some(PLMAN) => self.focus_manager(),
            Some(SEARCH) => {
                self.set_pane(Pane::Tree);
                self.fx.search_focus = Some(true);
            }
            Some(TREE) => self.focus_tree(),
            Some(FILTER_SEARCH) => self.focus_filter_search(),
            Some(FILTER) => {
                // Into the panel at its first list, backwards at its last.
                let last = self.u.filter.lists.len().saturating_sub(1);
                self.focus_filter_list(if back { last } else { 0 });
            }
            _ => {}
        }
        self.dirty_toolbar();
        self.dirty(self.f.rows);
    }

    /// Shift+Tab in the search box: the order combo takes the focus.
    /// Without the combo on the toolbar (Faz 41) the last button takes it,
    /// without one the list.
    pub fn focus_combo(&mut self) {
        if self.f.toolbar.combo.w > 0 {
            self.u.focused_button = None;
            self.u.combo_focused = true;
        } else {
            let n = self.f.toolbar.tools.len() as i32;
            self.u.focused_button = self.next_enabled_button(n, -1);
        }
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
        }
        self.dirty_toolbar();
        self.dirty_tree();
    }

    /// A shortcut pressed in an EDIT (the search box): Ctrl / Alt combinations
    /// and F-keys run their bound command. Returns whether one ran.
    pub fn edit_shortcut(&mut self, gfx: &Gfx, vk: u32, mods: Mods) -> bool {
        let fkey = (0x70..=0x87).contains(&vk);
        if !(mods.ctrl || mods.alt || fkey) {
            return false;
        }
        let chord = Chord {
            vk: vk as u16,
            ctrl: mods.ctrl,
            shift: mods.shift,
            alt: mods.alt,
            win: false,
        };
        match self.keys.lookup(chord) {
            Some(cmd) => {
                self.u.prepare(&self.m);
                self.exec(gfx, cmd);
                true
            }
            None => false,
        }
    }

    /// Up/Down/PgUp/PgDn/Home/End (+Shift extends, +Ctrl moves only the focus),
    /// Ctrl+Space toggles the focused row.
    fn list_key(&mut self, vk: u32, mods: Mods) -> bool {
        if mods.alt {
            return false;
        }
        let Some(p) = self.m.active_playlist() else {
            return false;
        };
        let n = p.len();
        if vk == VK_SPACE && mods.ctrl {
            if let Some(f) = p.focus {
                if let Some(p) = self.m.active_playlist_mut() {
                    p.ctrl_click(f);
                }
                self.selection_changed();
            }
            return true;
        }
        let nav = matches!(vk, VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END);
        if !nav {
            return false;
        }
        // Ctrl+Up/Down are the volume shortcuts (§6.1).
        if mods.ctrl && matches!(vk, VK_UP | VK_DOWN) {
            return false;
        }
        if n == 0 {
            return true;
        }
        let focus = p.focus.unwrap_or(0).min(n - 1);
        let target = match vk {
            VK_UP => {
                if p.focus.is_none() {
                    0
                } else {
                    focus.saturating_sub(1)
                }
            }
            VK_DOWN => {
                if p.focus.is_none() {
                    0
                } else {
                    (focus + 1).min(n - 1)
                }
            }
            VK_HOME => 0,
            VK_END => n - 1,
            VK_PRIOR => self.page_target(focus, -1),
            _ => self.page_target(focus, 1),
        };
        let Some(p) = self.m.active_playlist_mut() else {
            return true;
        };
        if mods.shift {
            let anchor = p.anchor.unwrap_or(focus);
            if !mods.ctrl {
                p.clear_selection();
            }
            p.select_range(anchor, target, true);
            p.anchor = Some(anchor);
            p.focus = Some(target);
        } else if mods.ctrl {
            p.focus = Some(target);
        } else {
            p.click(target);
        }
        self.ensure_visible(target);
        self.selection_changed();
        true
    }

    /// Row one page above/below `focus` (pixel based, groups included).
    fn page_target(&self, focus: usize, dir: i32) -> usize {
        let Some(cache) = self.u.lists.get(self.m.active) else {
            return focus;
        };
        let g = &cache.groups;
        let n = g.total_items as usize;
        if n == 0 {
            return 0;
        }
        let Some(y) = g.item_y(focus) else {
            return focus;
        };
        let step = (self.f.rows.h as i64 - g.row_h as i64).max(g.row_h as i64);
        let ty = y as i64 + dir as i64 * step;
        if ty <= 0 {
            return 0;
        }
        if ty as u64 >= g.total_height() {
            return n - 1;
        }
        match g.at(ty as u64) {
            Some(RowAt::Item(i)) => i,
            Some(RowAt::Header(k)) => g.spans.get(k).map(|s| s.first as usize).unwrap_or(focus),
            None => focus,
        }
    }

    fn find_active(&self) -> bool {
        !self.find.is_empty() && (self.clock)().saturating_sub(self.find_at) <= FIND_TIMEOUT_MS
    }

    /// Type-to-find (§15): prefix match on the sorted column (else Title).
    fn type_to_find(&mut self, c: char) {
        let now = (self.clock)();
        if now.saturating_sub(self.find_at) > FIND_TIMEOUT_MS {
            self.find.clear();
        }
        if c == ' ' && self.find.is_empty() {
            return;
        }
        self.find.push(c);
        self.find_at = now;
        let Some(p) = self.m.active_playlist() else {
            return;
        };
        let n = p.len();
        if n == 0 {
            return;
        }
        let key = p
            .sort
            .as_ref()
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| "title".to_string());
        let needle = crate::util::text::fold(&self.find);
        let start = p.focus.unwrap_or(0);
        // A new search starts after the focused row; a longer one may stay on it.
        let first = if self.find.chars().count() == 1 {
            start + 1
        } else {
            start
        };
        let mut found = None;
        for k in 0..n {
            let i = (first + k) % n;
            let Some(t) = p.items.get(i).and_then(|id| self.m.track(*id)) else {
                continue;
            };
            let text = if key == "title" {
                t.display_title()
            } else {
                t.field(&key).unwrap_or_default()
            };
            if crate::util::text::fold(&text).starts_with(&needle) {
                found = Some(i);
                break;
            }
        }
        if let Some(i) = found {
            if let Some(p) = self.m.active_playlist_mut() {
                p.click(i);
            }
            self.ensure_visible(i);
            self.selection_changed();
        }
    }

    // ----- commands ---------------------------------------------------------------

    /// View › Layout: Classic (A) or Advanced (B).
    pub fn set_layout(&mut self, gfx: &Gfx, l: LayoutKind) {
        if self.u.layout == l {
            return;
        }
        self.u.layout = l;
        self.layout_changed(gfx);
    }

    /// View › Layout › Customize… → OK: the custom layout with `spec` (Faz 20).
    pub fn apply_custom_layout(&mut self, gfx: &Gfx, spec: layout_c::Spec) {
        let spec = spec.normalized();
        if spec.contains(Panel::Lyrics) && !self.u.c.spec.contains(Panel::Lyrics) {
            // A lyrics panel just placed is shown.
            self.u.c.lyrics_visible = true;
        }
        self.u.c.spec = spec;
        if self.u.layout == LayoutKind::Custom {
            self.layout_changed(gfx);
        } else {
            self.set_layout(gfx, LayoutKind::Custom);
        }
        self.fx.save_state = true;
    }

    /// After a layout switch or a new custom layout: focus, caches, geometry.
    fn layout_changed(&mut self, gfx: &Gfx) {
        if !self.u.shows(Panel::Library) && self.u.pane == Pane::Tree {
            self.u.pane = Pane::List;
        }
        if !self.u.shows(Panel::Filter) && self.u.pane == Pane::Filter {
            self.u.pane = Pane::List;
        }
        if !self.u.plman_shown() && self.u.pane == Pane::Manager {
            self.u.pane = Pane::List;
        }
        self.leave_manager_search();
        if self.u.plman.renaming.is_some() {
            self.end_rename(gfx, None);
        }
        {
            use crate::ui::widgets::albumgrid::Place;
            let panel = self.u.shows(Panel::AlbumGrid);
            if self.u.pane == Pane::Grid && self.u.grid.place == Place::Panel && !panel {
                self.u.pane = Pane::List;
            }
            if self.u.pane == Pane::List && self.u.grid.center {
                // The centre view stands in for the list.
                self.u.grid.place = Place::Center;
                self.u.pane = Pane::Grid;
            }
        }
        if self.u.search_focused {
            self.u.search_focused = false;
            self.fx.search_focus = Some(false);
        }
        self.leave_filter_search();
        self.u.hover = Hit::None;
        self.u.props_scroll = 0;
        self.u.prepare(&self.m);
        self.relayout(gfx);
        self.ensure_focus_visible();
        self.fx.art = true;
        self.redraw_all();
        self.lyrics_layout_changed();
    }

    /// Keeps the focused row of the active playlist on screen (row heights
    /// differ between the layouts).
    fn ensure_focus_visible(&mut self) {
        if let Some(i) = self.m.active_playlist().and_then(|p| p.focus) {
            self.ensure_visible(i);
        }
    }

    fn set_active_tab(&mut self, gfx: &Gfx, i: usize) {
        if i >= self.m.playlists.len() || i == self.m.active {
            return;
        }
        self.m.active = i;
        self.u.props_scroll = 0;
        self.schedule_save();
        self.relayout(gfx);
        self.fx.art = true;
        self.redraw_all();
    }

    fn play_row(&mut self, gfx: &Gfx, i: usize) {
        let pl = self.m.active;
        if playback::play_item(&mut self.m, pl, i) {
            self.engine_follow(true);
            self.after_playback(gfx);
        }
    }

    /// Brings the engine in line with the model after a transport command: a new
    /// track starts, playing ⇄ paused follows, or playback stops.
    fn engine_follow(&mut self, started: bool) {
        self.sleep_resume();
        if self.m.now.is_none() || self.m.status == PlayStatus::Stopped {
            self.player.stop();
        } else if started {
            self.resume_long_track();
            self.player.start(&self.m, &mut self.rng);
            self.note_stream_start();
        } else {
            self.player.pause(&self.m, &mut self.rng);
        }
    }

    /// Runs a transport command on the model and the engine.
    fn transport(&mut self, gfx: &Gfx, f: fn(&mut Model, &mut Rng) -> bool) {
        let starts = self.m.starts;
        if f(&mut self.m, &mut self.rng) {
            self.engine_follow(self.m.starts != starts);
            self.after_playback(gfx);
        }
    }

    /// Output settings changed or the device under them did (§8.1): the track goes on
    /// on the new device from its position; `resume` also restarts playback that a
    /// device loss paused.
    /// DSD playback (Faz 27); takes effect with the next [`Controller::set_output`]
    /// (which restarts a loaded track) or the next track.
    pub fn set_dsd_output(&mut self, mode: crate::config::settings::DsdMode) {
        self.player.set_dsd_output(dsd_output(mode));
    }

    pub fn set_output(&mut self, kind: crate::audio::output::OutputKind, resume: bool) {
        let now = (self.clock)();
        self.player.tick(&mut self.m, now);
        if resume && self.m.status == PlayStatus::Paused && self.m.now.is_some() {
            self.m.status = PlayStatus::Playing;
        }
        self.player.set_output(kind, &self.m, &mut self.rng);
        self.fx.title = true;
        self.tick_position();
        self.redraw_all();
    }

    /// The engine reported something (track change, error, end, device loss).
    pub fn audio_wake(&mut self, gfx: &Gfx) {
        let out = self.player.poll(&mut self.m, &mut self.rng);
        self.follow_outcome(gfx, out);
    }

    /// The view follows what the player did (engine events, intro scan).
    fn follow_outcome(&mut self, gfx: &Gfx, out: player::Outcome) {
        let dsd = self.player.dsd_path();
        if self.m.dsd != dsd {
            self.m.dsd = dsd;
            self.dirty_status();
            // A track restarted as DoP (Faz 43): the engine cannot loop its bits.
            let dop = self.m.ab_blocked() == Some(super::playmodes::AbBlocked::Dop);
            if dop && super::playmodes::clear_ab(&mut self.m) {
                self.dirty(self.f.toolbar.seek);
            }
        }
        for msg in out.messages {
            self.message(msg);
        }
        if let Some(reason) = out.device_error {
            self.fx.device_error = Some(reason);
        }
        if out.finished {
            self.note_track_finished();
        }
        if out.info_changed {
            self.u.invalidate_lists();
            self.m.forget_durations();
            self.dirty(self.f.rows);
        }
        if out.track_changed {
            self.listen_finished = true;
            // A gapless start of a long track continues at its resume point.
            if self.resume_long_track() {
                self.player.seek(&mut self.m, (self.clock)());
            }
            self.note_stream_start();
            self.after_playback(gfx);
        } else if out.status_changed {
            self.dirty(self.f.toolbar.seek);
            self.dirty_status();
            self.fx.title = true;
            self.flush_deferred_tags();
        }
        self.tick_position();
    }

    /// Applies the engine position and (re)arms the position timer for the next
    /// whole second while playing.
    fn tick_position(&mut self) {
        let now = (self.clock)();
        if self.player.tick(&mut self.m, now) {
            self.dirty(self.f.toolbar.seek);
            self.dirty_status();
            // A window title showing the elapsed time follows it (Faz 36);
            // the tray tooltip and the mini player compare their texts anyway.
            if self
                .m
                .formats
                .is_live(crate::ui::formats::FormatKind::WindowTitle)
            {
                self.fx.title = true;
            }
        }
        self.check_play();
        self.track_scrobble();
        self.watch_resume();
        let playing = self.player.has_backend() && self.m.status == PlayStatus::Playing;
        match (playing, self.m.now.as_ref()) {
            (true, Some(n)) => {
                let wait = 1000 - (n.position_ms % 1000) as u32 + 15;
                self.fx
                    .timers
                    .push((TIMER_POSITION, Some(wait.clamp(50, 1015))));
                self.position_timer = true;
            }
            _ if self.position_timer => {
                self.fx.timers.push((TIMER_POSITION, None));
                self.position_timer = false;
            }
            _ => {}
        }
    }

    /// Files loaded in the background: appended to the active playlist (Open plays
    /// the first one, Enqueue queues them, §16), inserted at a drop / paste
    /// position, opened as a new tab, or fresh tags for tracks already shown.
    pub fn add_loaded(&mut self, gfx: &Gfx, loaded: Loaded) {
        if loaded.mode == AddMode::Refresh {
            self.refresh_tracks(loaded.tracks);
            return;
        }
        if let Some((path, reason)) = loaded.errors.first() {
            self.message(player::cannot_play(path, reason));
        }
        if loaded.tracks.is_empty() && loaded.mode != AddMode::NewTab {
            return;
        }
        let keys: Vec<String> = loaded
            .tracks
            .iter()
            .filter(|t| !t.is_stream())
            .map(|t| t.key())
            .collect();
        self.want_stats(keys);
        let ids: Vec<u32> = loaded
            .tracks
            .into_iter()
            .map(|t| self.m.store.upsert(t))
            .collect();
        match loaded.mode {
            AddMode::Insert { playlist, at } => {
                if let Some(pl) = self.playlist_by_id(playlist) {
                    if self.can_edit(pl) {
                        self.insert_items(pl, at, &ids);
                    }
                }
            }
            AddMode::NewTab => {
                let name = loaded
                    .source
                    .as_deref()
                    .and_then(|p| p.file_stem())
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| t!("controller.playlist").to_string());
                self.new_playlist(gfx, &name, ids);
            }
            AddMode::Add | AddMode::Enqueue | AddMode::Open => {
                let pl = self.editable_target(gfx);
                let len = self.m.playlists.get(pl).map(|p| p.len()).unwrap_or(0);
                let Some(at) = self.insert_items(pl, len, &ids) else {
                    return;
                };
                match loaded.mode {
                    AddMode::Open => {
                        if let Some(p) = self.m.playlists.get_mut(pl) {
                            p.click(at);
                        }
                        if pl != self.m.active {
                            self.set_active_tab(gfx, pl);
                        }
                        self.play_row(gfx, at);
                    }
                    AddMode::Enqueue => {
                        for i in at..at + ids.len() {
                            if self.m.queue_position(pl, i).is_none() {
                                self.m.queue.push((pl, i));
                            }
                        }
                    }
                    _ => {}
                }
            }
            AddMode::Refresh => {}
        }
        self.player.refresh_next(&self.m, &mut self.rng);
        self.relayout(gfx);
        self.redraw_all();
    }

    fn after_playback(&mut self, gfx: &Gfx) {
        self.flush_deferred_tags();
        self.tick_position();
        self.fx.title = true;
        self.fx.art = true;
        // Cursor follows playback: keep the new row visible.
        if self.m.cursor_follows_playback {
            if let Some((Some(pl), Some(i))) = self.m.now.as_ref().map(|n| (n.playlist, n.item)) {
                if pl == self.m.active {
                    self.ensure_visible(i);
                }
            }
        }
        self.relayout(gfx);
        self.redraw_all();
    }

    fn exec_from(&mut self, gfx: &Gfx, source: MenuSource, cmd: Cmd) {
        if let MenuSource::Tab(t) = source {
            self.context_tab = t;
        }
        if let MenuSource::FilterHeader(i) = source {
            self.filter_menu_list = Some(i);
        }
        self.exec(gfx, cmd);
        self.context_tab = None;
        self.filter_menu_list = None;
    }

    /// Executes a command; platform commands are passed to the window layer.
    pub fn exec(&mut self, gfx: &Gfx, cmd: Cmd) {
        self.exec_cmd(gfx, cmd);
        // Buttons that show a state (Mute, A-B loop, …) or depend on the
        // playlists follow any command (Faz 41; not with the default toolbar).
        if self.f.toolbar.tools.iter().any(|t| !in_default_toolbar(*t)) {
            self.dirty_toolbar();
        }
    }

    fn exec_cmd(&mut self, gfx: &Gfx, cmd: Cmd) {
        match cmd {
            Cmd::Play => self.transport(gfx, |m, _| playback::play(m)),
            Cmd::Pause => self.transport(gfx, |m, _| playback::pause(m)),
            Cmd::PlayPause => self.transport(gfx, |m, _| playback::play_pause(m)),
            Cmd::Stop => self.transport(gfx, |m, _| playback::stop(m)),
            Cmd::Next => self.transport(gfx, playback::next),
            Cmd::Previous => self.transport(gfx, playback::previous),
            Cmd::Random => self.transport(gfx, playback::random),
            Cmd::CustomCommand(i, place) => self.custom_command(gfx, i, place),
            Cmd::PlayFocused => {
                let focus = self
                    .m
                    .active_playlist()
                    .and_then(|p| p.focus.or_else(|| p.first_selected()));
                if let Some(i) = focus {
                    self.play_row(gfx, i);
                }
            }
            Cmd::SeekBack | Cmd::SeekForward => {
                let d = if cmd == Cmd::SeekBack { -5000 } else { 5000 };
                if playback::seek_by(&mut self.m, d) {
                    self.player.seek(&mut self.m, (self.clock)());
                    self.dirty(self.f.toolbar.seek);
                    self.dirty_status();
                }
            }
            Cmd::VolumeUp | Cmd::VolumeDown => {
                let d = if cmd == Cmd::VolumeUp { 1.0 } else { -1.0 };
                if playback::volume_step(&mut self.m, d) {
                    self.player.set_volume(self.m.engine_volume_db());
                    self.dirty(self.f.toolbar.volume);
                }
            }
            Cmd::SetOrder(o) => {
                self.m.order = o;
                self.player.refresh_next(&self.m, &mut self.rng);
                self.dirty(self.f.toolbar.combo);
            }
            Cmd::StopAfterCurrent => self.toggle_stop_mode(StopMode::Track),
            Cmd::StopAfterAlbum => self.toggle_stop_mode(StopMode::Album),
            Cmd::StopAfterQueue => self.toggle_stop_mode(StopMode::Queue),
            Cmd::StopOnError => self.toggle_stop_on_error(),
            Cmd::AbSetA => self.ab_set_a(),
            Cmd::AbSetB => self.ab_set_b(),
            Cmd::AbClear => self.ab_clear(),
            Cmd::IntroScan => self.toggle_intro_scan(gfx),
            Cmd::Sleep(minutes) => self.set_sleep(minutes),
            Cmd::SmartPlaylist(i) => self.create_smart_playlist(gfx, usize::from(i)),
            Cmd::Chapter(i) => self.go_to_chapter(usize::from(i)),
            Cmd::NextChapter => self.next_chapter(),
            Cmd::ArtistRadio => self.start_artist_radio(false),
            Cmd::ArtistRadioSelection => self.start_artist_radio(true),
            Cmd::PreviousChapter => self.previous_chapter(),
            Cmd::SleepAfterTrack => self.sleep_after_track(),
            Cmd::CursorFollowsPlayback => {
                self.m.cursor_follows_playback = !self.m.cursor_follows_playback
            }
            Cmd::Speed(p) => {
                self.m.speed = p as f32 / 100.0;
                self.dirty_status();
                self.fx.platform.push(cmd);
            }
            Cmd::SelectAll | Cmd::InvertSelection => {
                if let Some(p) = self.m.active_playlist_mut() {
                    if cmd == Cmd::SelectAll {
                        p.select_all();
                    } else {
                        p.invert_selection();
                    }
                }
                self.selection_changed();
            }
            Cmd::AddToQueue => {
                let pl = self.m.active;
                let sel = self
                    .m
                    .active_playlist()
                    .map(|p| p.selected())
                    .unwrap_or_default();
                for i in sel {
                    if self.m.queue_position(pl, i).is_none() {
                        self.m.queue.push((pl, i));
                    }
                }
                self.player.refresh_next(&self.m, &mut self.rng);
                self.dirty(self.f.rows);
            }
            Cmd::ThemeSystem | Cmd::ThemeLight | Cmd::ThemeDark => {
                let mode = match cmd {
                    Cmd::ThemeLight => ThemeMode::Light,
                    Cmd::ThemeDark => ThemeMode::Dark,
                    _ => ThemeMode::System,
                };
                self.u.set_theme(mode);
                self.redraw_all();
                self.fx.art = true;
                self.fx.platform.push(cmd);
            }
            Cmd::MiniPlayer => {
                // The window layer opens / closes the window to match.
                self.u.mini_player = !self.u.mini_player;
                self.fx.save_state = true;
            }
            Cmd::WaveformSeekbar => {
                self.u.waveform_seekbar = !self.u.waveform_seekbar;
                // The window asks for the playing track's waveform (or drops it).
                self.fx.art = true;
                self.dirty(self.f.toolbar.seek);
            }
            Cmd::Mute => self.toggle_mute(),
            Cmd::ToolbarVisible => {
                self.u.toolbar_visible = !self.u.toolbar_visible;
                self.toolbar_changed(gfx);
                self.fx.save_state = true;
            }
            Cmd::StatusBar => {
                self.u.status_visible = !self.u.status_visible;
                self.u.a.status_visible = self.u.status_visible;
                self.u.b.status_visible = self.u.status_visible;
                self.u.c.status_visible = self.u.status_visible;
                self.relayout(gfx);
                self.fx.art = true;
                self.redraw_all();
            }
            Cmd::LayoutClassic | Cmd::LayoutAdvanced | Cmd::LayoutCustom => {
                let l = match cmd {
                    Cmd::LayoutAdvanced => LayoutKind::Advanced,
                    Cmd::LayoutCustom => LayoutKind::Custom,
                    _ => LayoutKind::Classic,
                };
                self.set_layout(gfx, l);
            }
            Cmd::TreeSendCurrent => self.tree_action(gfx, TreeAction::Send),
            Cmd::TreeAddCurrent => self.tree_action(gfx, TreeAction::Add),
            Cmd::TreeSendNew => self.tree_action(gfx, TreeAction::New),
            Cmd::TreePlay => self.tree_action(gfx, TreeAction::Play),
            Cmd::TreeQuickTag(i) => self.tree_action(gfx, TreeAction::QuickTag(i)),
            Cmd::QuickTag(i) => self.quick_tag(usize::from(i)),
            Cmd::ExportExternalTags => self.export_external(),
            Cmd::ClearExternalTags => self.clear_external(),
            Cmd::TreeView(i) => {
                if let Some(v) = crate::library::tree::View::ALL.get(i as usize) {
                    self.set_tree_view(*v);
                }
            }
            Cmd::FilterPlay => self.filter_action(gfx, TreeAction::Play),
            Cmd::FilterSendCurrent => self.filter_action(gfx, TreeAction::Send),
            Cmd::FilterAddCurrent => self.filter_action(gfx, TreeAction::Add),
            Cmd::FilterSendNew => self.filter_action(gfx, TreeAction::New),
            Cmd::FilterField(f) => self.filter_set_field(gfx, f),
            Cmd::FilterAddList => self.filter_add_list(gfx),
            Cmd::FilterRemoveList => self.filter_remove_list(gfx),
            Cmd::AlbumGrid => self.toggle_album_grid(gfx),
            Cmd::PlaylistManager => self.toggle_playlist_manager(gfx),
            Cmd::ManagerPlay => self.manager_play(gfx, self.m.active),
            Cmd::ManagerSort(i) => self.manager_set_sort(i),
            Cmd::GridPlay => self.grid_fill(gfx, TreeAction::Play),
            Cmd::GridAddCurrent => self.grid_fill(gfx, TreeAction::Add),
            Cmd::GridSendNew => self.grid_fill(gfx, TreeAction::New),
            Cmd::GridSort(i) => self.grid_set_sort(i),
            Cmd::GridSize(i) => self.grid_set_size(i),
            Cmd::AlwaysOnTop => {
                self.env.always_on_top = !self.env.always_on_top;
                self.fx.platform.push(cmd);
            }
            Cmd::NextTab | Cmd::PrevTab => {
                let n = self.m.playlists.len();
                if n > 1 {
                    let a = self.m.active;
                    let i = if cmd == Cmd::NextTab {
                        (a + 1) % n
                    } else {
                        (a + n - 1) % n
                    };
                    self.set_active_tab(gfx, i);
                }
            }
            Cmd::NewPlaylist => self.new_playlist(gfx, t!("controller.new_playlist"), Vec::new()),
            Cmd::Lyrics => {
                if !self.u.lyrics_in_window() {
                    if self.u.layout == LayoutKind::Custom {
                        self.u.c.lyrics_visible = !self.u.c.lyrics_visible;
                    } else {
                        self.u.b.lyrics_visible = !self.u.b.lyrics_visible;
                    }
                    self.relayout(gfx);
                    self.fx.art = true;
                    self.fx.save_state = true;
                    self.redraw_all();
                    self.lyrics_layout_changed();
                } else {
                    // The window opens / closes it (it follows this flag).
                    self.env.lyrics_visible = !self.env.lyrics_visible;
                    self.fx.save_state = true;
                }
            }
            Cmd::Vis(v) => self.exec_vis(v),
            _ => {
                if self.exec_lyrics(cmd) {
                    return;
                }
                if !self.exec_edit(gfx, cmd) {
                    self.fx.platform.push(cmd);
                }
            }
        }
    }

    /// The playlist a tab command applies to (right-clicked tab, else active).
    pub fn command_tab(&self) -> usize {
        self.context_tab.unwrap_or(self.m.active)
    }
}

/// Volume after Mute when the volume before it is not known (Faz 41).
const UNMUTE_DB: f32 = -20.0;

/// Items of the default toolbar: their state follows playback, which
/// repaints the toolbar already (the others may change with any command).
fn in_default_toolbar(t: Tool) -> bool {
    matches!(
        t,
        Tool::Stop
            | Tool::Play
            | Tool::Pause
            | Tool::Previous
            | Tool::Next
            | Tool::Random
            | Tool::Order
            | Tool::Seekbar
            | Tool::Volume
            | Tool::Separator
            | Tool::Spacer
    )
}

/// Menu bar item whose mnemonic is `c`.
pub fn menubar_mnemonic(c: char) -> Option<usize> {
    let c = c.to_lowercase().next()?;
    menubar::MENUS.iter().position(|(label, mn)| {
        label
            .chars()
            .nth(*mn as usize)
            .and_then(|m| m.to_lowercase().next())
            == Some(c)
    })
}

/// Tooltip of the volume slider (§7.3) in the interface language: `Volume:
/// -2.9 dB` (one decimal, never `-0.0`, like `gain::format_volume_tooltip`) or
/// `Volume: muted`.
/// The engine's DSD mode for the setting.
pub fn dsd_output(mode: crate::config::settings::DsdMode) -> crate::audio::dop::DsdOutput {
    use crate::audio::dop::DsdOutput;
    use crate::config::settings::DsdMode;
    match mode {
        DsdMode::Pcm => DsdOutput::Pcm,
        DsdMode::Dop => DsdOutput::Dop,
    }
}

fn volume_tooltip(db: f32) -> String {
    if db.is_nan() || db == f32::NEG_INFINITY {
        return t!("controller.volume_muted").to_string();
    }
    let rounded = (db * 10.0).round() / 10.0;
    let shown = if rounded == 0.0 { 0.0 } else { rounded };
    t!("controller.volume", db = format!("{shown:.1}"))
}

/// "New Playlist", "New Playlist (2)", …
fn unique_name(m: &Model, base: &str) -> String {
    let taken = |n: &str| m.playlists.iter().any(|p| p.name == n);
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|k| format!("{base} ({k})"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| base.to_string())
}

/// Draws the open menus of a controller into a canvas (snapshot mode: the
/// menus live in client coordinates).
pub fn paint_menus(c: &crate::sys::d2d::Canvas, ctl: &Controller) {
    let Some(om) = &ctl.menu else {
        return;
    };
    let cx = crate::ui::draw::Ctx::new(c, &ctl.u.t, ctl.u.scale);
    for l in &om.stack.levels {
        menu::draw(
            &cx,
            &l.menu,
            &l.layout,
            l.hot,
            om.stack.keyboard || ctl.u.mnemonics,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{self, Lang};
    use crate::sys::com::ComGuard;
    use crate::ui::theme::SystemTheme;

    fn controller(gfx: &Gfx) -> Controller {
        let m = Model::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(gfx, 1280, 769);
        c.take_effects();
        c
    }

    static SLEEP_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1_000);

    fn sleep_clock() -> u64 {
        SLEEP_NOW.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Playback › Sleep timer (Faz 24): the countdown fades the engine volume
    /// over its last half minute, pauses at the end and gives the volume back
    /// when playback resumes; End of current track and Off replace it.
    #[test]
    fn sleep_timer_fades_pauses_and_wakes() {
        use std::sync::atomic::Ordering::SeqCst;
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.clock = sleep_clock;
        SLEEP_NOW.store(1_000, SeqCst);
        let vol = c.m.volume_db;
        let message = |c: &Controller| c.u.message.as_ref().map(|m| m.0.clone());
        c.exec(&gfx, Cmd::Sleep(15));
        assert_eq!(c.m.sleep.minutes, 15);
        assert_eq!(c.sleep_left_ms(), Some(15 * 60_000));
        assert_eq!(
            message(&c).as_deref(),
            Some("Sleep timer: playback pauses in 15 minutes")
        );
        // The countdown waits at most a minute at a time.
        assert!(c
            .take_effects()
            .timers
            .contains(&(TIMER_SLEEP, Some(60_000))));
        SLEEP_NOW.store(1_000 + 5 * 60_000, SeqCst);
        c.timer(&gfx, TIMER_SLEEP);
        assert_eq!(c.m.sleep.gain_db, 0.0);
        // Half way through the fade: a quarter of the floor.
        SLEEP_NOW.store(1_000 + 15 * 60_000 - SLEEP_FADE_MS / 2, SeqCst);
        c.timer(&gfx, TIMER_SLEEP);
        assert!((c.m.sleep.gain_db - SLEEP_FLOOR_DB / 4.0).abs() < 0.01);
        assert!(c.m.engine_volume_db() < vol);
        assert_eq!(c.m.volume_db, vol, "the volume setting stays");
        assert_eq!(c.m.status, PlayStatus::Playing);
        // The end: paused, the gain kept down through the pause.
        SLEEP_NOW.store(1_000 + 15 * 60_000, SeqCst);
        c.timer(&gfx, TIMER_SLEEP);
        assert_eq!(c.m.status, PlayStatus::Paused);
        assert_eq!(c.m.sleep.minutes, 0);
        assert_eq!(c.m.sleep.gain_db, SLEEP_FLOOR_DB);
        assert_eq!(message(&c).as_deref(), Some("Sleep timer: playback paused"));
        // Resuming brings the volume back.
        c.exec(&gfx, Cmd::Pause);
        assert_eq!(c.m.status, PlayStatus::Playing);
        assert_eq!(c.m.sleep.gain_db, 0.0);
        assert_eq!(c.m.engine_volume_db(), vol);
        // End of current track replaces a countdown; Off ends both.
        c.exec(&gfx, Cmd::Sleep(30));
        c.exec(&gfx, Cmd::SleepAfterTrack);
        assert!(c.m.sleep.after_track);
        assert_eq!((c.m.sleep.minutes, c.sleep_left_ms()), (0, None));
        c.exec(&gfx, Cmd::Sleep(0));
        assert!(!c.m.sleep.after_track);
        assert_eq!(message(&c).as_deref(), Some("Sleep timer off"));
    }

    /// Library › Tagging › Write ratings and play counts (Faz 24): only what
    /// the library has goes to the tags; Import hands (key, path) to the window.
    #[test]
    fn tag_statistics_export_and_import_requests() {
        use crate::tags::write::Edit;
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        let playing = c.m.now.as_ref().and_then(|n| n.item);
        let rows: Vec<usize> = (0..40).filter(|i| Some(*i) != playing).take(2).collect();
        let pl = c.m.active;
        let ids: Vec<u32> = rows.iter().map(|&i| c.m.playlists[pl].items[i]).collect();
        for (id, (rating, plays)) in ids.iter().zip([(4u8, 0u32), (0, 0)]) {
            let mut t = crate::library::track::TrackInfo::clone(c.m.store.get(*id).expect("track"));
            t.rating = rating;
            t.play_count = plays;
            c.m.store.upsert(t);
        }
        let p = &mut c.m.playlists[pl];
        p.clear_selection();
        for &i in &rows {
            p.set_selected(i, true);
        }
        let _ = c.take_effects();
        c.exec(&gfx, Cmd::ExportTagStats);
        let fx = c.take_effects();
        let rated = c.m.store.get(ids[0]).expect("track").path.clone();
        assert_eq!(fx.tag_writes.len(), 1);
        assert_eq!(fx.tag_writes[0].len(), 1);
        assert_eq!(fx.tag_writes[0][0].0, rated);
        assert!(matches!(
            fx.tag_writes[0][0].1.as_slice(),
            [Edit::Stats {
                rating: Some(4),
                play_count: None
            }]
        ));
        c.exec(&gfx, Cmd::ImportTagStats);
        let fx = c.take_effects();
        assert_eq!(fx.import_tag_stats.len(), 2);
        assert_eq!(fx.import_tag_stats[0].1, rated);
        // Nothing to write: a status message instead.
        let id = ids[0];
        let mut t = crate::library::track::TrackInfo::clone(c.m.store.get(id).expect("track"));
        t.rating = 0;
        c.m.store.upsert(t);
        c.exec(&gfx, Cmd::ExportTagStats);
        assert!(c.take_effects().tag_writes.is_empty());
        assert_eq!(
            c.u.message.as_ref().map(|m| m.0.as_str()),
            Some("The selected tracks have no rating or play count to write")
        );
    }

    /// Chapters (Faz 24): the playing chapter follows the position (status
    /// bar too); Next / Previous chapter seek to chapter starts, Previous
    /// restarting the chapter after its first seconds; another track's
    /// chapters are not used.
    #[test]
    fn chapters_follow_the_position_and_seek() {
        use crate::tags::chapters::Chapter;
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        let track = c.m.now.as_ref().expect("playing").track;
        let ch = |ms: u64, t: &str| Chapter {
            start_ms: ms,
            title: t.into(),
        };
        let pos = |c: &Controller| c.m.now.as_ref().map(|n| n.position_ms);
        let set_pos = |c: &mut Controller, ms: u64| {
            if let Some(n) = c.m.now.as_mut() {
                n.position_ms = ms;
            }
        };
        assert_eq!(c.m.chapter_at(), None);
        c.set_chapters(track, vec![ch(0, "A"), ch(60_000, "B"), ch(120_000, "C")]);
        set_pos(&mut c, 83_000);
        assert_eq!(c.m.chapter_at(), Some(1));
        assert!(crate::ui::fmt::status_left(&c.m).ends_with("| Chapter 2/3"));
        c.exec(&gfx, Cmd::NextChapter);
        assert_eq!(pos(&c), Some(120_000));
        c.exec(&gfx, Cmd::NextChapter);
        assert_eq!(pos(&c), Some(120_000), "nothing after the last");
        c.exec(&gfx, Cmd::PreviousChapter);
        assert_eq!(pos(&c), Some(60_000), "near a start: the one before");
        set_pos(&mut c, 70_000);
        c.exec(&gfx, Cmd::PreviousChapter);
        assert_eq!(pos(&c), Some(60_000), "later: this chapter again");
        c.exec(&gfx, Cmd::Chapter(0));
        assert_eq!(pos(&c), Some(0));
        c.exec(&gfx, Cmd::PreviousChapter);
        assert_eq!(pos(&c), Some(0));
        c.set_chapters(track + 1, vec![ch(0, "X"), ch(1_000, "Y")]);
        assert!(c.m.chapters().is_empty());
        assert_eq!(c.m.chapter_at(), None);
    }

    /// Resume points (Faz 24): a long track left in the middle continues
    /// there when it is started again; restarting it while it plays, short
    /// tracks and a finished track start from the beginning.
    #[test]
    fn long_tracks_continue_where_they_were_left() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        let pl = c.m.active;
        let playing = c.m.now.as_ref().and_then(|n| n.item);
        let rows: Vec<usize> = (0..40).filter(|i| Some(*i) != playing).take(2).collect();
        let (long, short) = (rows[0], rows[1]);
        let long_id = c.m.playlists[pl].items[long];
        let mut t = crate::library::track::TrackInfo::clone(c.m.store.get(long_id).expect("track"));
        t.duration_ms = 60 * 60_000;
        c.m.store.upsert(t);
        let play = |c: &mut Controller, row: usize| {
            c.m.playlists[pl].focus = Some(row);
            c.exec(&gfx, Cmd::PlayFocused);
        };
        let pos = |c: &Controller| c.m.now.as_ref().map(|n| n.position_ms).unwrap_or(0);
        play(&mut c, long);
        assert_eq!(pos(&c), 0);
        if let Some(n) = c.m.now.as_mut() {
            n.position_ms = 25 * 60_000;
        }
        c.timer(&gfx, TIMER_POSITION);
        let _ = c.take_effects();
        // Another track: the long one's place is kept (and written).
        play(&mut c, short);
        assert!(c.take_effects().save_positions);
        let key = c.m.store.get(long_id).expect("track").key();
        assert_eq!(c.positions.get(&key), Some(25 * 60_000));
        // Started again from the beginning: it continues there.
        play(&mut c, long);
        assert_eq!(pos(&c), 25 * 60_000);
        assert_eq!(
            c.u.message.as_ref().map(|m| m.0.as_str()),
            Some("Resuming at 25:00")
        );
        // Restarted while it plays: from the beginning.
        play(&mut c, long);
        assert_eq!(pos(&c), 0);
        // Left near its end: forgotten.
        if let Some(n) = c.m.now.as_mut() {
            n.position_ms = 60 * 60_000 - 5_000;
        }
        c.timer(&gfx, TIMER_POSITION);
        play(&mut c, short);
        assert_eq!(c.positions.get(&key), None);
        play(&mut c, long);
        assert_eq!(pos(&c), 0);
    }

    fn shown_tooltip(fx: &Effects) -> Option<&str> {
        match &fx.tooltip {
            Some(Some(t)) => Some(t.text.as_str()),
            _ => None,
        }
    }

    #[test]
    fn clipped_property_cells_get_a_tooltip() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        // One selected track whose title is wider than the value column.
        let long = "A title far too long for the value column of the Properties panel";
        let pl = c.m.active;
        let id = {
            let p = &mut c.m.playlists[pl];
            p.clear_selection();
            p.set_selected(0, true);
            p.items[0]
        };
        let mut t = (**c.m.track(id).expect("track")).clone();
        t.title = long.to_string();
        c.m.store.upsert(t);
        let r = c.f.a.as_ref().expect("layout A").props;
        let i = c
            .props_rows()
            .iter()
            .position(|row| matches!(row, props::PropRow::Field(_, v) if v == long))
            .expect("title row") as i32;
        let y = r.y + 1 + props::HEADER_H + i * props::ROW_H + props::ROW_H / 2;
        let value_x = r.x + 1 + props::NAME_COL + 10;

        // On the clipped value: the tooltip shows the whole text after the delay.
        c.mouse_move(&gfx, value_x, y, Mods::NONE);
        assert_eq!(c.u.hover, Hit::Props);
        let fx = c.take_effects();
        assert!(fx.timers.contains(&(TIMER_TOOLTIP, Some(TOOLTIP_DELAY_MS))));
        c.timer(&gfx, TIMER_TOOLTIP);
        assert_eq!(shown_tooltip(&c.take_effects()), Some(long));
        // Moving inside the same cell keeps it.
        c.mouse_move(&gfx, value_x + 4, y, Mods::NONE);
        assert_eq!(c.take_effects().tooltip, None);

        // The name of the row fits: the tooltip hides and its timer stops.
        c.mouse_move(&gfx, r.x + 8, y, Mods::NONE);
        let fx = c.take_effects();
        assert_eq!(fx.tooltip, Some(None));
        assert!(fx.timers.contains(&(TIMER_TOOLTIP, None)));
        assert!(!fx.timers.contains(&(TIMER_TOOLTIP, Some(TOOLTIP_DELAY_MS))));

        // Back on the value: the delay starts over.
        c.mouse_move(&gfx, value_x, y, Mods::NONE);
        let fx = c.take_effects();
        assert!(fx.timers.contains(&(TIMER_TOOLTIP, Some(TOOLTIP_DELAY_MS))));
        c.timer(&gfx, TIMER_TOOLTIP);
        assert_eq!(shown_tooltip(&c.take_effects()), Some(long));

        // Leaving the window hides it.
        c.mouse_leave();
        assert_eq!(c.take_effects().tooltip, Some(None));
        assert_eq!(c.props_tip, None);
    }

    #[test]
    fn volume_tooltip_keeps_the_english_format() {
        for db in [
            f32::NEG_INFINITY,
            f32::NAN,
            -60.0,
            -12.5,
            -2.94,
            -2.95,
            -0.04,
            -0.0,
            0.0,
        ] {
            assert_eq!(volume_tooltip(db), gain::format_volume_tooltip(db), "{db}");
        }
    }

    #[test]
    fn texts_in_turkish() {
        let tr = |key: &'static str| i18n::text_in(Lang::Tr, key);
        assert_eq!(
            i18n::format(tr("controller.volume"), &[("db", &"-2.9")]),
            "Ses düzeyi: -2.9 dB"
        );
        assert_eq!(tr("controller.volume_muted"), "Ses düzeyi: sessiz");
        assert_eq!(tr("controller.library_search"), "Kitaplık araması");
        assert_eq!(tr("controller.new_playlist"), "Yeni çalma listesi");
        assert_eq!(
            i18n::format(
                tr("player.cannot_play"),
                &[("name", &"a.flac"), ("reason", &tr("player.corrupt_data"))]
            ),
            "Çalınamıyor: a.flac (bozuk veri)"
        );
        assert_eq!(
            i18n::format(
                tr("player.bit_perfect_no"),
                &[("reason", &tr("player.shared_mode"))]
            ),
            "Bit-perfect: hayır (paylaşılan mod)"
        );
    }

    #[test]
    fn moved_files_keep_their_ids_in_playlists_and_playback() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        let id = c.m.now.as_ref().expect("playing").track;
        let old = c.m.track(id).expect("track").path.clone();
        let new = r"E:\Sorted\Northern Static\Harbour Lights.flac".to_string();
        let holding: Vec<usize> = (0..c.m.playlists.len())
            .filter(|&i| c.m.playlists[i].items.contains(&id))
            .collect();
        assert!(!holding.is_empty());
        for &i in &holding {
            c.m.playlists[i].dirty = false;
        }
        // Windows compares paths without case: the organizer's old path may differ.
        assert_eq!(c.files_moved(&[(old.to_uppercase(), new.clone())]), 1);
        assert_eq!(c.m.track(id).expect("track").path, new);
        assert_eq!(c.m.store.find(&new, 0), Some(id));
        assert_eq!(c.m.store.find(&old, 0), None);
        for &i in &holding {
            assert!(c.m.playlists[i].items.contains(&id));
            assert!(c.m.playlists[i].dirty, "saved again");
        }
        let now = c.m.now.as_ref().expect("playing");
        assert_eq!((now.track, now.info.path.as_str()), (id, new.as_str()));
        // Paths nobody shows change nothing.
        assert_eq!(
            c.files_moved(&[(r"Z:\gone.flac".into(), r"Z:\new.flac".into())]),
            0
        );
    }
}
