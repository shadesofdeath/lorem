//! The windowed application: owns the render targets and the popup windows,
//! forwards window events to the [`Controller`] and applies its effects.

use super::args::{Args, Command};
use super::artwork::{ArtEvent, ArtLoader, Reach, APP_ART};
use super::bpmscan::{BpmEvent, BpmFile, BpmScan, APP_BPMSCAN};
use super::bulk_mb::APP_BULK_TAGS;
use super::commands::Cmd;
use super::config_watch::APP_CONFIG;
use super::controller::{Controller, Effects, InlineEdit, Persist, Tooltip};
use super::converter::APP_CONVERT;
use super::dialogs::about::AboutDialog;
use super::dialogs::analysis::{AnalysisDialog, Kind as AnalysisKind, Outcome};
use super::dialogs::autoplaylist::AutoplaylistDialog;
use super::dialogs::bulk_tags::BulkTagsDialog;
use super::dialogs::column::CustomColumnDialog;
use super::dialogs::convert::ConvertDialog;
use super::dialogs::dsp_manager::{DspManager, IrInfo};
use super::dialogs::equalizer::{EqState, EqualizerDialog};
use super::dialogs::format::{self as format_dlg, FormatDialog};
use super::dialogs::health::HealthDialog;
use super::dialogs::layout::LayoutDialog;
use super::dialogs::location::LocationDialog;
use super::dialogs::lyrics_editor::LyricsEditorDialog;
use super::dialogs::lyrics_search::{LyricsSearchDialog, SearchInit};
use super::dialogs::organize::{self as organize_dlg, OrganizeDialog};
use super::dialogs::peq::{PeqDialog, PeqState};
use super::dialogs::prefs::PrefsWindow;
use super::dialogs::properties::{self as props_dlg, PropertiesWindow};
use super::dialogs::radio::RadioBrowser;
use super::dialogs::restoration::{RestorationDialog, RestorationState, Section};
use super::dialogs::restore::RestoreDialog;
use super::dialogs::search::SearchWindow;
use super::dialogs::speed::SpeedDialog;
use super::dialogs::stats::StatsDialog;
use super::dialogs::{self as dlg, Action};
use super::health::{APP_HEALTH, HEALTH_SEQ};
use super::library::{LibEvent, Library, APP_LIBRARY};
use super::loader::{AddMode, Loader};
use super::lyricist::{LyricsEvent, LyricsLoader, APP_LYRICS};
use super::lyrics_window::LyricsWindow;
use super::mini_player::{self, Click, MiniPlayer, Part};
use super::model::{Model, PlayStatus};
use super::organizer::{APP_ORGANIZE, ORGANIZE_SEQ};
use super::player::Player;
use super::presence::Presence;
use super::radio::{RadioEvent, RadioService, APP_RADIO};
use super::rgscan::{RgEvent, RgScan, ScanFile, APP_RGSCAN};
use super::ripper::APP_CD;
use super::scrobbler::APP_SCROBBLE;
use super::shell_media::{ShellMedia, APP_SMTC};
use super::tagger::{TagEvent, Tagger, APP_TAGS};
use super::updater::{Updater, APP_UPDATE};
use crate::art::cache::Cache;
use crate::art::lookup::{self as art_lookup, ArtOptions, ArtRequest, RateLimiter};
use crate::audio::dsp::chain::Effect;
use crate::audio::dsp::convolver::{ImpulseResponse, IrError};
use crate::audio::engine::{Engine, Notifier};
use crate::audio::output::OutputKind;
use crate::audio::waveform::{WaveformCache, WaveformService, APP_WAVEFORM};
use crate::config::settings::{OutputSettings, WhenUnwritable};
use crate::config::{Paths, Settings, State};
use crate::geom::{px, Rect};
use crate::log_error;
use crate::sys::d2d::{DrawOutcome, Gfx, HwndTarget};
use crate::sys::dragdrop::{self, DropTarget};
use crate::sys::edit::Edit;
use crate::sys::mmdevice::{self, DeviceEvent, DeviceInfo, DeviceWatcher};
use crate::sys::window::{self, Event, Show, WindowId, WindowKind, WindowSpec};
use crate::sys::{clipboard, dialogs, shell};
use crate::t;
use crate::ui::draw::{font, Ctx, W_REGULAR};
use crate::ui::menu;
use crate::ui::state::UiState;
use crate::ui::theme::{SystemTheme, ThemeMode};
use crate::util::text::format_thousands;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

mod backup;
mod cd;
mod desktop;
mod language;
mod plugins;
mod prefs_glue;
mod scrobble;
mod shortcuts;
mod vst3;

/// `WM_APP` messages from background threads.
/// The main window's client size on the first start, in DIPs (Faz 49: the
/// §7.1 window of 1280×800 filled most of a laptop screen at 150–175 %).
const DEFAULT_CLIENT: (i32, i32) = (1000, 600);
/// Most of the work area the first window takes, per side.
const FIRST_MAX: f32 = 0.85;

/// Whether a saved outer rect fits the work area of its monitor.
fn fits_work_area(r: Rect, work: Rect) -> bool {
    r.w <= work.w && r.h <= work.h
}

/// The window of a first start: `win`'s size, at most [`FIRST_MAX`] of
/// `work` per side, centred in it.
fn first_rect(win: Rect, work: Rect) -> Rect {
    let w = win.w.min((work.w as f32 * FIRST_MAX) as i32);
    let h = win.h.min((work.h as f32 * FIRST_MAX) as i32);
    Rect::new(work.x + (work.w - w) / 2, work.y + (work.h - h) / 2, w, h)
}

pub const APP_AUDIO: u32 = 1;
/// Output device notifications (§8.1).
pub const APP_DEVICE: u32 = 9;
pub const APP_LOADED: u32 = 2;
/// A modal dialog run from a deferred task finished.
pub const APP_DIALOG: u32 = 3;

/// What a file dialog returned.
/// Chapters read by the chapters thread: (request number, track id, marks).
type ChaptersRead = (u64, u32, Vec<crate::tags::chapters::Chapter>);

enum DialogResult {
    /// Files / a folder to load.
    Load(Vec<PathBuf>, AddMode),
    /// Playlist files, each opened in a new tab.
    Playlists(Vec<PathBuf>),
    /// Export playlist `id` to a file (filter index: 0 M3U8, 1 M3U, 2 PLS).
    Export {
        id: u32,
        path: PathBuf,
        filter: usize,
    },
    /// Preferences › Library › Add…: a folder for the library.
    LibraryFolder(PathBuf),
    /// Convert › Browse…: the output folder.
    ConvertFolder(PathBuf),
    /// Rip audio CD › Browse… (Faz 39): the destination folder.
    RipFolder(PathBuf),
    /// Organize files › Browse…: the destination folder.
    OrganizeFolder(PathBuf),
    /// Parametric EQ › Import…: the file's name and its bytes, or why it could
    /// not be read (Faz 26).
    PeqImported {
        name: String,
        bytes: Result<Vec<u8>, String>,
    },
    /// Parametric EQ › Export…: where the file went, or why it could not be
    /// written.
    PeqExported {
        path: PathBuf,
        result: Result<(), String>,
    },
    /// Save cover as…: the picture's bytes to `path`.
    SaveCover { path: PathBuf, data: Vec<u8> },
    /// A deferred shell action failed: the status bar message.
    Failed(String),
    /// The answer to "keep these tag edits in the library?" (Faz 47).
    External {
        items: Vec<crate::app::controller::Unwritable>,
        store: bool,
    },
    /// A deferred Preferences action (§17.2) finished.
    Prefs(prefs_glue::PrefsDone),
    /// A step of File › Backup… or Restore… (Faz 37).
    Backup(backup::BackupDone),
    /// The VST3 plugin host's news (Faz 38).
    Vst3(crate::audio::vst3::HostEvent),
    /// DSP Manager › Browse…: the convolver's impulse response file (Faz 33).
    ConvolverFile(PathBuf),
    /// Impulse response read number `seq` (of `path`) finished.
    IrLoaded {
        seq: u64,
        path: String,
        result: Result<Arc<ImpulseResponse>, IrError>,
    },
}

/// Parametric EQ › Import…: the file's bytes, refused above
/// `peq::IMPORT_LIMIT` (an Equalizer APO text is a few kilobytes).
fn read_peq_file(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > crate::app::dialogs::peq::IMPORT_LIMIT {
        return Err(t!("dialog.peq.too_large").to_string());
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

/// "Audio files" / "Playlists" / "All files" filters of the open dialogs.
fn open_filters() -> (String, Vec<(&'static str, String)>) {
    let audio: Vec<String> = crate::tags::read::AUDIO_EXTENSIONS
        .iter()
        .map(|e| format!("*.{e}"))
        .collect();
    let playlists = "*.m3u8;*.m3u;*.pls".to_string();
    let all = format!("{};{playlists}", audio.join(";"));
    (
        all.clone(),
        vec![
            (t!("main.filter_audio_playlists"), all),
            (t!("main.filter_audio"), audio.join(";")),
            (t!("main.filter_playlists"), playlists),
            (t!("main.filter_all"), "*.*".to_string()),
        ],
    )
}

/// Save playlist: the formats, in `DialogResult::Export` filter order.
fn playlist_filters() -> [(&'static str, &'static str); 3] {
    [
        (t!("main.filter_m3u8"), "*.m3u8"),
        (t!("main.filter_m3u"), "*.m3u"),
        (t!("main.filter_pls"), "*.pls"),
    ]
}

/// A file name for `name` (characters Windows forbids replaced).
fn safe_file_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() {
        t!("main.playlist_file").to_string()
    } else {
        s
    }
}

/// Control id of the tab rename EDIT.
const ID_RENAME: u16 = 100;
/// Control id of the layout B library search box.
const ID_SEARCH: u16 = 101;
/// Control id of the filter panel's search box (Faz 32c).
const ID_FILTER_SEARCH: u16 = 102;
/// Control id of the playlist manager's search box (Faz 40).
const ID_PLMAN_SEARCH: u16 = 103;
const EN_SETFOCUS: u16 = 0x0100;
const EN_KILLFOCUS: u16 = 0x0200;
const EN_CHANGE: u16 = 0x0300;
const VK_DOWN: u32 = 0x28;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_TAB: u32 = 0x09;
const VK_MENU: u32 = 0x12;
const VK_F10: u32 = 0x79;

/// A borderless popup window (menu level or tooltip).
struct Popup {
    win: WindowId,
    target: Option<HwndTarget>,
    /// Screen rectangle.
    rect: Rect,
    visible: bool,
}

impl Popup {
    fn create(owner: WindowId) -> Option<Popup> {
        let win = window::create(&WindowSpec {
            kind: WindowKind::Popup { transparent: false },
            title: "",
            owner: Some(owner),
            client_size: (1, 1),
            min_client: (0, 0),
            popup_rect: Some(Rect::new(0, 0, 1, 1)),
        })
        .map_err(|e| log_error!("popup creation failed: {e}"))
        .ok()?;
        Some(Popup {
            win,
            target: None,
            rect: Rect::default(),
            visible: false,
        })
    }

    fn place(&mut self, r: Rect) {
        if self.rect != r || !self.visible {
            self.win.set_popup_rect(r, true);
            if let Some(t) = &self.target {
                t.resize(r.w, r.h);
            }
            self.rect = r;
            self.visible = true;
        }
        self.win.invalidate();
    }

    fn hide(&mut self) {
        if self.visible {
            self.win.show(Show::Hide);
            self.visible = false;
        }
    }
}

pub struct Gui {
    pub gfx: Gfx,
    pub main: WindowId,
    target: Option<HwndTarget>,
    software: bool,
    pub ctl: Controller,
    popups: Vec<Popup>,
    tip: Option<Popup>,
    tip_text: Option<Tooltip>,
    /// Set while an `APP_AUDIO` message is queued (coalesces engine wake-ups).
    audio_posted: Arc<AtomicBool>,
    loader: Loader,
    /// Native EDIT for renaming tabs (created on first use, then shown / hidden).
    rename_edit: Option<Edit>,
    /// Native EDIT of the layout B search box, and what it was last synced to
    /// (rect, dark theme, font size) or `None` while hidden.
    search_edit: Option<Edit>,
    search_sync: Option<(Rect, bool, i32)>,
    /// The same for the filter panel's search box (Faz 32c); the sync key also
    /// holds the cue, which follows the language.
    filter_edit: Option<Edit>,
    filter_sync: Option<(Rect, bool, i32, &'static str)>,
    /// The same for the playlist manager's search box (Faz 40).
    plman_edit: Option<Edit>,
    plman_sync: Option<(Rect, bool, i32, &'static str)>,
    /// OLE drop target of the main window (revoked on destroy).
    drop_target: Option<DropTarget>,
    /// Tray icon, second-instance commands and global hotkeys (§16).
    desktop: desktop::Desktop,
    dialog_tx: Sender<DialogResult>,
    dialog_rx: Receiver<DialogResult>,
    /// Settings / state as last loaded or saved; `None` paths = nothing is saved
    /// (demo fixture).
    paths: Option<Paths>,
    settings: Settings,
    state: State,
    /// The media library (windowed app only).
    library: Option<Library>,
    search: Option<SearchWindow>,
    auto_dlg: Option<AutoplaylistDialog>,
    column_dlg: Option<CustomColumnDialog>,
    layout_dlg: Option<LayoutDialog>,
    /// The Convert window (Faz 21).
    convert_dlg: Option<ConvertDialog>,
    /// The health center (Faz 23) and its library request number.
    health_dlg: Option<HealthDialog>,
    health_seq: u64,
    /// The Organize files window (Faz 22) and the request number of Library ›
    /// Organize library files….
    organize_dlg: Option<OrganizeDialog>,
    organize_seq: u64,
    /// The listening statistics window (Faz 29).
    stats_dlg: Option<StatsDialog>,
    /// The bulk tag editor (Faz 28; its tag read request is a `tag_seq`).
    bulk_dlg: Option<BulkTagsDialog>,
    /// The library folders (for the organizer: never removed, and whether a
    /// destination is in the library).
    lib_folders: Vec<String>,
    prefs: Option<PrefsWindow>,
    props: Option<PropertiesWindow>,
    format: Option<FormatDialog>,
    /// Tag writer thread (§11; not in the demo fixture).
    tagger: Option<Tagger>,
    /// Last tag read request (Properties).
    tag_seq: u64,
    /// Album art loader thread (§12; not in the demo fixture, whose covers are drawn).
    art: Option<ArtLoader>,
    /// Measures the playing track's waveform for the seekbar (Faz 25), what it
    /// was asked for (track id, path, region) and the request number.
    waveform: Option<WaveformService>,
    wave_want: Option<(u32, String, u64, Option<u64>)>,
    wave_key: u64,
    /// The playing track's chapters (Faz 24): what was asked for (track id,
    /// path), the request number and where the reading thread leaves them.
    chap_want: Option<(u32, String)>,
    chap_seq: u64,
    chap_slot: Arc<Mutex<Option<ChaptersRead>>>,
    /// The similar-artist radio built by its worker (Faz 29).
    radio_slot: Arc<Mutex<Option<crate::app::artist_radio::Radio>>>,
    /// Disk cache of downloaded covers (originals for Save cover as / Copy).
    art_cache: Option<Arc<Cache>>,
    /// Last art panel request and what it asked for (the same is not asked again).
    art_seq: u64,
    art_want: Option<(ArtRequest, Reach)>,
    /// Group thumbnails asked for and not answered yet (album key, pixels) / albums
    /// known to have no cover.
    thumbs_pending: HashSet<(u64, u32)>,
    thumbs_missing: HashSet<u64>,
    /// The album grid's covers asked for at `grid_px` and not answered yet
    /// (Faz 35; the albums without one are in `thumbs_missing`).
    grid_pending: HashSet<u64>,
    grid_px: u32,
    /// Shared HTTP client (album art, lyrics; later radio, scrobbling).
    http: Option<Arc<dyn crate::net::http::Http>>,
    /// Lyrics thread (§13; the demo fixture answers from Ek B instead).
    lyrics: Option<LyricsLoader>,
    /// radio-browser.info, favourites and recently played (README §14.2).
    radio_svc: Option<RadioService>,
    /// Layout A's Lyrics window (View › Lyrics).
    lyrics_win: Option<LyricsWindow>,
    /// Its last rect, kept for `state.toml` (also after it is gone).
    lyrics_rect: Option<crate::config::state::WindowState>,
    /// The mini player (View › Mini player, Faz 24) and its last rect.
    mini: Option<MiniPlayer>,
    mini_rect: Option<crate::config::state::WindowState>,
    /// Search lyrics… and Edit lyrics… dialogs, and the track they act on
    /// (the lyrics panel's when they opened).
    lyrics_search: Option<LyricsSearchDialog>,
    lyrics_editor: Option<LyricsEditorDialog>,
    equalizer: Option<EqualizerDialog>,
    /// Playback › Parametric EQ… (Faz 26).
    peq_dlg: Option<PeqDialog>,
    /// Playback › DSP Manager… (Faz 33).
    dsp_dlg: Option<DspManager>,
    /// Vinyl restoration (Faz 48): DSP Manager › Configure… on click or hum
    /// removal.
    vinyl_dlg: Option<RestorationDialog>,
    /// The convolver's impulse response: the file it was read from and what
    /// came of it. Read on a worker thread; `ir_loading` is the file being read
    /// by read number `ir_seq`.
    ir: Option<(String, Result<Arc<ImpulseResponse>, IrError>)>,
    ir_loading: Option<String>,
    ir_seq: u64,
    speed_dlg: Option<SpeedDialog>,
    location_dlg: Option<LocationDialog>,
    /// File › Restore…'s confirmation (Faz 37).
    restore_dlg: Option<RestoreDialog>,
    /// A backup or restore step runs on its thread.
    backup_busy: bool,
    /// Help › About Lorem and its Third-party licenses window (§7.7).
    about: Option<AboutDialog>,
    /// Library › Radio browser… (§14.2).
    radio: Option<RadioBrowser>,
    /// `settings` were changed here (not through the controller): saved even though
    /// [`Controller::settings_out`] reports nothing new.
    settings_dirty: bool,
    search_target: Option<crate::lyrics::resolve::Query>,
    editor_target: Option<crate::lyrics::resolve::Query>,
    lyrics_seq: u64,
    /// Running ReplayGain scan (§8.1) and its results window (Faz 46).
    rgscan: Option<RgScan>,
    rg_dlg: Option<AnalysisDialog>,
    /// The analysis results window (Faz 44) and its BPM and key job.
    analysis_dlg: Option<AnalysisDialog>,
    bpmscan: Option<BpmScan>,
    /// Output devices (Playback › Output device), their notifications and the
    /// default device they last named (§8.1).
    devices: Vec<DeviceInfo>,
    /// Installed ASIO drivers, by name (Faz 34; with the engine only).
    asio: Vec<String>,
    device_watch: Option<DeviceWatcher>,
    device_rx: Option<mpsc::Receiver<DeviceEvent>>,
    default_device: Option<String>,
    /// When a device error was last answered by moving to another device.
    device_recovered: Option<std::time::Instant>,
    /// SMTC session and taskbar button (§16; not in the demo fixture).
    shell: ShellMedia,
    /// The main window is closing: owned windows are not opened again.
    closing: bool,
    /// Discord Rich Presence and the update check (§16; not in the demo fixture).
    presence: Option<Presence>,
    /// Keep the display on while playing (Faz 43; not in the demo fixture).
    display: crate::app::playmodes::KeepAwake<Box<dyn crate::app::playmodes::DisplayRequest>>,
    updater: Option<Updater>,
    /// Last.fm / ListenBrainz: the scrobbler thread and what Preferences shows.
    integrations: scrobble::Integrations,
    /// Preferences OK / Apply and the `config.toml` watch (§17).
    prefs_glue: prefs_glue::PrefsGlue,
    /// Audio CDs: drives, disc reads, the Rip window (Faz 39).
    cd: cd::CdGlue,
    /// Custom commands, hooks and plugin processes (Faz 30).
    plugins: plugins::Plugins,
    /// The VST3 plugin host (Faz 38; normal runs only) and the generic
    /// parameter window of a plugin without an editor.
    vst3: Option<crate::audio::vst3::Host>,
    vst3_params: Option<dlg::vst3_params::Vst3Params>,
}

/// Which dialog window an event belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DialogKind {
    Search,
    Auto,
    /// The custom column window (Faz 19).
    Column,
    /// The Customize Layout window (Faz 20).
    Layout,
    /// The Convert window (Faz 21).
    Convert,
    /// The health center (Faz 23).
    Health,
    /// The analysis results window (Faz 44).
    Analysis,
    /// The ReplayGain results window (Faz 46).
    RgResults,
    /// The Organize files window (Faz 22).
    Organize,
    /// The listening statistics window (Faz 29).
    Stats,
    /// The bulk tag editor (Faz 28) and its lists.
    BulkTags,
    BulkTagsPopup,
    Prefs,
    /// The Preferences window's combo lists.
    PrefsPopup,
    Props,
    /// The Properties window's Tools menu popup.
    PropsPopup,
    Format,
    /// Layout A's Lyrics window.
    Lyrics,
    /// The mini player (Faz 24).
    MiniPlayer,
    LyricsSearch,
    LyricsEditor,
    Eq,
    /// The equalizer's preset list popup.
    EqPopup,
    /// The Parametric EQ window (Faz 26).
    Peq,
    /// Its combo lists (filter type, crossfeed preset).
    PeqPopup,
    /// The DSP Manager (Faz 33) and its preset list.
    DspManager,
    DspPopup,
    /// Vinyl restoration (Faz 48) and its mains list.
    Vinyl,
    VinylPopup,
    Speed,
    Location,
    /// File › Restore…'s confirmation (Faz 37).
    Restore,
    Radio,
    /// The radio browser's combo lists, tag suggestions or station menu.
    RadioPopup,
    About,
    /// About's Third-party licenses window.
    AboutLicenses,
    /// A VST3 plugin's generic parameter window (Faz 38).
    Vst3Params,
    /// Rip audio CD (Faz 39) and its release chooser.
    Rip,
    CdRelease,
}

impl Gui {
    /// Brings the art panel and layout B's group thumbnails up to date: the demo
    /// fixture draws its covers, otherwise the art loader is asked for what changed.
    fn refresh_art(&mut self) {
        if self.art.is_none() {
            self.ctl.u.art = crate::ui::snapshot::art_image(&self.gfx, &self.ctl.m, &self.ctl.f);
            crate::ui::snapshot::fill_thumbs(&self.gfx, &self.ctl.m, &mut self.ctl.u);
            self.request_grid_covers();
            self.release_images();
            return;
        }
        self.request_panel_art();
        self.request_thumbs();
        self.request_grid_covers();
    }

    /// The seekbar's waveform (Faz 25): asked for when the playing track
    /// changes (from the disk cache when measured before); none for streams,
    /// while stopped or with View › Waveform seekbar off.
    fn refresh_waveform(&mut self) {
        let Some(svc) = &self.waveform else {
            return;
        };
        let m = &self.ctl.m;
        let want = m
            .now
            .as_ref()
            .filter(|_| self.ctl.u.waveform_seekbar && m.status != PlayStatus::Stopped)
            .filter(|n| !n.info.is_stream() && !n.info.is_cdda() && !n.info.path.is_empty())
            .map(|n| (n.track, n.info.path.clone(), n.info.start_ms, n.info.end_ms));
        if want == self.wave_want {
            return;
        }
        self.wave_key += 1;
        match &want {
            Some((_, path, start, end)) => svc.request(
                self.wave_key,
                std::path::Path::new(path),
                Some((*start, *end)),
            ),
            None => svc.cancel(),
        }
        self.wave_want = want;
        if self.ctl.u.waveform.take().is_some() {
            self.main.invalidate_rect(self.ctl.f.toolbar.seek);
        }
    }

    /// The playing track's chapter marks (Faz 24), read on a short-lived
    /// thread when the track changes (headers only; a few reads). Streams and
    /// CUE regions have none.
    fn refresh_chapters(&mut self) {
        let m = &self.ctl.m;
        let want = m
            .now
            .as_ref()
            .filter(|_| m.status != PlayStatus::Stopped)
            .filter(|n| crate::app::controller::taggable(&n.info))
            .map(|n| (n.track, n.info.path.clone()));
        if want == self.chap_want {
            return;
        }
        self.chap_seq += 1;
        self.chap_want = want.clone();
        self.ctl.set_chapters(0, Vec::new());
        let Some((track, path)) = want else {
            return;
        };
        let (seq, slot, poster) = (
            self.chap_seq,
            Arc::clone(&self.chap_slot),
            self.main.poster(),
        );
        let spawned = std::thread::Builder::new()
            .name("chapters".into())
            .spawn(move || {
                let list = crate::tags::chapters::read(std::path::Path::new(&path));
                if let Ok(mut s) = slot.lock() {
                    *s = Some((seq, track, list));
                }
                poster.post(crate::app::controller::APP_CHAPTERS, seq as usize, 0);
            });
        if let Err(e) = spawned {
            log_error!("chapters: {e}");
        }
    }

    /// Builds a similar-artist radio of `seed` on a worker thread (Faz 29):
    /// the library's tracks, and Last.fm's similar artists when Last.fm is on.
    fn build_artist_radio(&self, seed: crate::library::track::TrackInfo) {
        let Some(db) = self.paths.as_ref().map(|p| p.library_db()) else {
            return;
        };
        let lastfm = &self.settings.lastfm;
        let key = if lastfm.enabled {
            crate::integrations::similar::api_key(&lastfm.api_key)
        } else {
            None
        };
        let http = self.http.clone();
        let (slot, poster) = (Arc::clone(&self.radio_slot), self.main.poster());
        let spawned = std::thread::Builder::new()
            .name("artist radio".into())
            .spawn(move || {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                let lastfm = match (&http, &key) {
                    (Some(h), Some(k)) => Some((h.as_ref(), k.as_str())),
                    _ => None,
                };
                let radio = crate::app::artist_radio::run(
                    &db,
                    lastfm,
                    &seed,
                    now.as_secs() as i64,
                    now.subsec_nanos() as u64 ^ now.as_secs(),
                );
                if let Ok(mut s) = slot.lock() {
                    *s = Some(radio);
                }
                poster.post(crate::app::controller::APP_ARTIST_RADIO, 0, 0);
            });
        if let Err(e) = spawned {
            log_error!("artist radio: {e}");
        }
    }

    /// The cover the art panel should show (§7.4: the playing track, else the
    /// focused / selected one) and what its lookup may use.
    fn panel_want(&self) -> Option<(ArtRequest, Reach)> {
        let m = &self.ctl.m;
        let id = crate::ui::snapshot::art_track(m)?;
        let t = m.track(id)?;
        if t.is_stream() {
            return None;
        }
        let (_, image) = self.ctl.f.art()?;
        let px = image.w.max(image.h);
        if px <= 0 {
            return None;
        }
        let playing =
            m.status != PlayStatus::Stopped && m.now.as_ref().is_some_and(|n| n.track == id);
        Some((
            art_request(t, px as u32),
            Reach {
                online: self.settings.art.online,
                fetch: playing && self.http.is_some(),
            },
        ))
    }

    fn request_panel_art(&mut self) {
        let want = self.panel_want();
        if want == self.art_want {
            return;
        }
        self.art_want = want.clone();
        self.art_seq += 1;
        match (want, &self.art) {
            (Some((req, reach)), Some(loader)) => loader.panel(self.art_seq, req, reach),
            _ => {
                if self.ctl.u.art.take().is_some() {
                    self.invalidate_art();
                    self.release_images();
                }
            }
        }
    }

    /// Asks for the thumbnails of the cover group headers in view that are not
    /// loaded (§7.5; at most 64 kept, the newest first).
    fn request_thumbs(&mut self) {
        if !self.ctl.u.detailed_rows() {
            return;
        }
        let Some(loader) = self.art.as_ref() else {
            return;
        };
        let px = px(32, self.ctl.u.scale).max(1) as u32;
        let online = self.settings.art.online;
        let wanted =
            crate::ui::snapshot::visible_group_covers(&self.ctl.m, &self.ctl.u, &self.ctl.f);
        for (key, id) in wanted {
            if self.thumbs_pending.len() >= 32 {
                break;
            }
            if self.ctl.u.touch_thumb(key)
                || self.thumbs_pending.contains(&(key, px))
                || self.thumbs_missing.contains(&key)
            {
                continue;
            }
            let Some(t) = self.ctl.m.track(id) else {
                continue;
            };
            self.thumbs_pending.insert((key, px));
            loader.thumb(key, art_request(t, px), online);
        }
    }

    /// Asks for the album grid's covers in view and a screen ahead that are not
    /// loaded (Faz 35): at most [`GRID_IN_FLIGHT`] at a time, the nearest first
    /// (the demo draws the fixture's covers at once).
    fn request_grid_covers(&mut self) {
        let px = self.ctl.grid_cover_px();
        if px != self.grid_px {
            // Another size or scale: what is on its way is dropped on arrival.
            self.grid_pending.clear();
            self.grid_px = px;
        }
        let (pending, missing) = (&self.grid_pending, &self.thumbs_missing);
        let wanted = self
            .ctl
            .grid_covers_wanted(&|k| pending.contains(&k) || missing.contains(&k));
        if wanted.is_empty() {
            return;
        }
        let Some(loader) = self.art.as_ref() else {
            for w in &wanted {
                let img = crate::app::fixture::cover_for(w.key).and_then(|spec| {
                    crate::ui::art::render_cover(&self.gfx, &spec, px, w.key ^ ((px as u64) << 40))
                });
                match img {
                    Some(img) => self.ctl.put_grid_cover(w.key, px, img),
                    None => {
                        self.thumbs_missing.insert(w.key);
                    }
                }
            }
            for r in std::mem::take(&mut self.ctl.fx.dirty) {
                self.main.invalidate_rect(r);
            }
            return;
        };
        let online = self.settings.art.online;
        let room = GRID_IN_FLIGHT.saturating_sub(self.grid_pending.len());
        let batch: Vec<_> = wanted.into_iter().take(room).collect();
        // The loader serves the newest request first: the nearest go last.
        for w in batch.into_iter().rev() {
            self.grid_pending.insert(w.key);
            let req = ArtRequest {
                path: PathBuf::from(&w.path),
                artist: w.artist.clone(),
                album_artist: w.artist,
                album: w.album,
                px,
            };
            loader.thumb(w.key, req, online);
        }
    }

    fn art_events(&mut self) {
        let events = match &self.art {
            Some(l) => l.take(),
            None => return,
        };
        let thumb_px = px(32, self.ctl.u.scale).max(1) as u32;
        let (mut panel, mut thumbs, mut grid) = (false, false, false);
        for e in events {
            match e {
                ArtEvent::Panel { seq, image, source } => {
                    if seq != self.art_seq {
                        continue;
                    }
                    // A downloaded cover is the album's thumbnail too.
                    if source == Some(crate::art::Source::Online) {
                        if let Some((req, _)) = &self.art_want {
                            self.thumbs_missing.remove(&req.key());
                        }
                    }
                    self.ctl.u.art = image;
                    panel = true;
                }
                ArtEvent::Thumb { key, px, image } => {
                    self.thumbs_pending.remove(&(key, px));
                    if px != thumb_px {
                        // The album grid's covers (Faz 35); another size's
                        // (before a size or DPI change) are dropped.
                        if px == self.grid_px && self.grid_pending.remove(&key) {
                            match image {
                                Some(img) => self.ctl.put_grid_cover(key, px, img),
                                None => {
                                    self.thumbs_missing.insert(key);
                                }
                            }
                            grid = true;
                        }
                        continue;
                    }
                    match image {
                        Some(img) => self.ctl.u.put_thumb(key, img),
                        None => {
                            self.thumbs_missing.insert(key);
                        }
                    }
                    thumbs = true;
                }
            }
        }
        if panel {
            self.invalidate_art();
        }
        if thumbs {
            if let Some(r) = self.ctl.f.playlist_pane() {
                self.main.invalidate_rect(r);
            }
        }
        if panel || thumbs || grid {
            self.release_images();
            self.request_thumbs();
        }
        if grid {
            // The tiles whose covers came repaint; more covers are asked for.
            self.apply();
        }
    }

    /// Tags written to `paths` may carry a new cover: their albums are loaded again.
    fn art_files_changed(&mut self, paths: &[String]) {
        if self.art.is_none() || paths.is_empty() {
            return;
        }
        for p in paths {
            let key = self
                .ctl
                .m
                .store
                .find(p, 0)
                .and_then(|id| self.ctl.m.track(id))
                .map(|t| t.art_key);
            if let Some(k) = key {
                self.thumbs_missing.remove(&k);
                self.ctl.u.thumbs.retain(|(tk, _)| *tk != k);
            }
        }
        let shown = self.art_want.as_ref().map(|(r, _)| r.path.clone());
        if shown.is_some_and(|s| paths.iter().any(|p| s.as_os_str() == p.as_str())) {
            self.art_want = None;
        }
        self.refresh_art();
    }

    fn invalidate_art(&self) {
        if let Some((r, _)) = self.ctl.f.art() {
            self.main.invalidate_rect(r);
        }
    }

    /// Releases the device bitmaps of covers no longer shown (§12: only the visible
    /// ones stay in memory).
    fn release_images(&self) {
        let Some(t) = &self.target else {
            return;
        };
        let mut live: HashSet<u64> = self.ctl.u.thumbs.iter().map(|(_, i)| i.id).collect();
        live.extend(self.ctl.u.grid.covers.image_ids());
        if let Some(a) = &self.ctl.u.art {
            live.insert(a.id);
        }
        t.retain_images(|id| live.contains(&id));
    }

    /// The shown cover at its original size: embedded picture, folder file or the
    /// downloaded original (the demo fixture's drawn cover as a PNG).
    fn original_cover(&self) -> Option<Vec<u8>> {
        self.ctl.u.art.as_ref()?;
        let Some(cache) = &self.art_cache else {
            let id = crate::ui::snapshot::art_track(&self.ctl.m)?;
            let key = self.ctl.m.track(id)?.art_key;
            let spec = crate::app::fixture::cover_for(key)?;
            let img = crate::ui::art::render_cover(&self.gfx, &spec, 500, key)?;
            return crate::art::cache::to_png(&self.gfx, &img).ok();
        };
        let (req, reach) = self.panel_want()?;
        let opts = ArtOptions {
            online: reach.online,
            webp: crate::sys::wic::has_webp(&self.gfx),
            ..ArtOptions::default()
        };
        art_lookup::original(&ArtRequest { px: 0, ..req }, &opts, cache).map(|(b, _)| b)
    }

    fn save_cover(&mut self) {
        let Some(data) = self.original_cover() else {
            return;
        };
        let (ext, kind) = match crate::art::musicbrainz::sniff_image(&data) {
            Some("image/png") => ("png", t!("main.filter_png")),
            Some("image/gif") => ("gif", t!("main.filter_gif")),
            Some("image/webp") => ("webp", t!("main.filter_webp")),
            Some("image/bmp") => ("bmp", t!("main.filter_bmp")),
            _ => ("jpg", t!("main.filter_jpeg")),
        };
        let (title, all) = (t!("main.save_cover_title"), t!("main.filter_all"));
        self.run_dialog(move |owner| {
            let spec = format!("*.{ext}");
            let filters = [(kind, spec.as_str()), (all, "*.*")];
            let name = format!("cover.{ext}");
            match dialogs::save_file(Some(owner), title, &filters, &name, ext) {
                Ok(Some((path, _))) => Some(DialogResult::SaveCover { path, data }),
                Ok(None) => None,
                Err(e) => {
                    log_error!("save cover dialog: {e}");
                    None
                }
            }
        });
    }

    fn copy_cover(&mut self) {
        let Some(data) = self.original_cover() else {
            return;
        };
        let copied = crate::sys::wic::decode_bytes(&self.gfx, &data, 0, 0)
            .map_err(|e| e.to_string())
            .and_then(|img| {
                clipboard::set_image(self.main, img.w, img.h, &img.data).map_err(|e| e.to_string())
            });
        if let Err(e) = copied {
            self.ctl.message(t!("main.copy_cover_failed", error = e));
        }
    }

    /// Embed into selected files (§12): the shown cover goes to the tag writer as the
    /// front cover of every taggable selected track.
    fn embed_cover(&mut self) {
        let Some(data) = self.original_cover() else {
            return;
        };
        let batch: crate::app::tagger::Batch = self
            .ctl
            .tag_selection()
            .iter()
            .filter(|t| crate::app::controller::taggable(t))
            .map(|t| {
                (
                    t.path.clone(),
                    vec![crate::tags::write::Edit::Cover { data: data.clone() }],
                )
            })
            .collect();
        if batch.is_empty() {
            self.ctl.message(t!("main.embed_cover_none"));
            return;
        }
        self.ctl.write_tags(batch);
    }

    /// Shows the search box EDIT over the library panel's search frame (layout B,
    /// custom layout; created on first use) or hides it without one. The filter
    /// panel's search box follows along.
    fn sync_search(&mut self) {
        self.sync_filter_search();
        self.sync_manager_search();
        let Some(b) = self.ctl.f.library() else {
            if self.search_sync.take().is_some() {
                if let Some(e) = &self.search_edit {
                    let had_focus = e.has_focus();
                    e.show(false);
                    if had_focus {
                        self.main.focus();
                    }
                }
            }
            return;
        };
        let s = self.ctl.u.scale;
        let rect = crate::ui::widgets::controls::edit_line_rect(b.search_edit, s);
        let t = &self.ctl.u.t;
        let font_px = (crate::ui::draw::BASE_PX * s).round() as i32;
        let want = (rect, t.dark, font_px);
        if self.search_edit.is_none() {
            match Edit::create(self.main, ID_SEARCH, rect, false, font_px) {
                Ok(e) => {
                    e.set_limit(200);
                    e.set_margins(0, 0);
                    self.search_edit = Some(e);
                }
                Err(e) => {
                    log_error!("search box: {e}");
                    return;
                }
            }
        }
        if let Some(e) = &self.search_edit {
            self.main
                .set_child_edit_colors_for(e.id(), t.text, t.search_bg);
        }
        if self.search_sync == Some(want) {
            return;
        }
        if let Some(e) = self.search_edit.as_mut() {
            e.set_font_px(font_px);
            e.set_dark(t.dark);
            e.set_rect(rect);
            e.show(true);
        }
        self.search_sync = Some(want);
    }

    /// The search box EDIT has the keyboard focus.
    fn search_has_focus(&self) -> bool {
        self.search_edit.as_ref().is_some_and(|e| e.has_focus())
    }

    /// Shows the filter panel's search box EDIT over its frame (the custom layout
    /// with the filter panel; created on first use, with the panel's text) or
    /// hides it without the panel.
    fn sync_filter_search(&mut self) {
        let Some(area) = self.ctl.f.filter() else {
            if self.filter_sync.take().is_some() {
                if let Some(e) = &self.filter_edit {
                    let had_focus = e.has_focus();
                    e.show(false);
                    if had_focus {
                        self.main.focus();
                    }
                }
            }
            return;
        };
        let s = self.ctl.u.scale;
        let b = crate::ui::widgets::facets::search_box(area, s);
        let rect = crate::ui::widgets::controls::edit_line_rect(b.edit, s);
        let t = &self.ctl.u.t;
        let font_px = (crate::ui::draw::BASE_PX * s).round() as i32;
        let cue = crate::ui::widgets::facets::search_cue();
        let want = (rect, t.dark, font_px, cue);
        if self.filter_edit.is_none() {
            match Edit::create(self.main, ID_FILTER_SEARCH, rect, false, font_px) {
                Ok(e) => {
                    e.set_limit(200);
                    e.set_margins(0, 0);
                    // Its change notice finds the panel's text already there.
                    e.set_text(&self.ctl.u.filter.search);
                    self.filter_edit = Some(e);
                }
                Err(e) => {
                    log_error!("filter search box: {e}");
                    return;
                }
            }
        }
        if let Some(e) = &self.filter_edit {
            self.main
                .set_child_edit_colors_for(e.id(), t.text, t.search_bg);
            // The panel's text may have changed while the box was hidden.
            if e.text() != self.ctl.u.filter.search {
                e.set_text(&self.ctl.u.filter.search);
            }
        }
        if self.filter_sync == Some(want) {
            return;
        }
        if let Some(e) = self.filter_edit.as_mut() {
            e.set_font_px(font_px);
            e.set_dark(t.dark);
            e.set_cue(cue);
            e.set_rect(rect);
            e.show(true);
        }
        self.filter_sync = Some(want);
    }

    /// The filter panel's search box EDIT has the keyboard focus.
    fn filter_search_has_focus(&self) -> bool {
        self.filter_edit.as_ref().is_some_and(|e| e.has_focus())
    }

    /// Shows the playlist manager's search box EDIT over its frame while the
    /// manager shows (created on first use, with the manager's text), or hides
    /// it (Faz 40).
    fn sync_manager_search(&mut self) {
        let Some(area) = self.ctl.f.manager() else {
            if self.plman_sync.take().is_some() {
                if let Some(e) = &self.plman_edit {
                    let had_focus = e.has_focus();
                    e.show(false);
                    if had_focus {
                        self.main.focus();
                    }
                }
            }
            return;
        };
        let s = self.ctl.u.scale;
        let b = crate::ui::widgets::facets::search_box(area, s);
        let rect = crate::ui::widgets::controls::edit_line_rect(b.edit, s);
        let t = &self.ctl.u.t;
        let font_px = (crate::ui::draw::BASE_PX * s).round() as i32;
        let cue = crate::ui::widgets::plman::search_cue();
        let want = (rect, t.dark, font_px, cue);
        if self.plman_edit.is_none() {
            match Edit::create(self.main, ID_PLMAN_SEARCH, rect, false, font_px) {
                Ok(e) => {
                    e.set_limit(200);
                    e.set_margins(0, 0);
                    e.set_text(&self.ctl.u.plman.search);
                    self.plman_edit = Some(e);
                }
                Err(e) => {
                    log_error!("playlist manager search box: {e}");
                    return;
                }
            }
        }
        if let Some(e) = &self.plman_edit {
            self.main
                .set_child_edit_colors_for(e.id(), t.text, t.search_bg);
            if e.text() != self.ctl.u.plman.search {
                e.set_text(&self.ctl.u.plman.search);
            }
        }
        if self.plman_sync == Some(want) {
            return;
        }
        if let Some(e) = self.plman_edit.as_mut() {
            e.set_font_px(font_px);
            e.set_dark(t.dark);
            e.set_cue(cue);
            e.set_rect(rect);
            e.show(true);
        }
        self.plman_sync = Some(want);
    }

    /// The playlist manager's search box EDIT has the keyboard focus.
    fn manager_search_has_focus(&self) -> bool {
        self.plman_edit.as_ref().is_some_and(|e| e.has_focus())
    }

    /// The window or one of its search boxes has the keyboard focus.
    fn window_has_focus(&self) -> bool {
        self.main.has_focus()
            || self.search_has_focus()
            || self.filter_search_has_focus()
            || self.manager_search_has_focus()
    }

    /// Client origin in screen pixels.
    fn origin(&self) -> (i32, i32) {
        self.main.client_to_screen(0, 0)
    }

    /// Menus stay inside the work area of the window's monitor.
    fn update_menu_bounds(&mut self) {
        let wr = self.main.window_rect();
        let work = window::work_area_at(wr.x + wr.w / 2, wr.y + wr.h / 2);
        let (ox, oy) = self.origin();
        self.ctl.menu_bounds = Some(work.offset(-ox, -oy));
    }

    fn relayout(&mut self, w: i32, h: i32) {
        self.ctl.layout(&self.gfx, w, h);
        self.refresh_art();
        self.update_grip();
        self.sync_search();
        self.main.invalidate();
    }

    fn update_grip(&self) {
        let grip = match (&self.ctl.f.status, self.ctl.u.maximized) {
            (Some(sl), false) => sl.grip,
            _ => Rect::default(),
        };
        self.main.set_grip_rect(grip);
    }

    fn apply_theme(&mut self) {
        self.ctl.u.system = SystemTheme::read();
        let mode = self.ctl.u.theme_mode;
        self.ctl.u.set_theme(mode);
        self.apply_titlebar();
        self.refresh_art();
        self.sync_search();
        self.retheme_dialogs();
        self.main.invalidate();
        for p in &self.popups {
            p.win.invalidate();
        }
    }

    // ----- output devices (§8.1) ---------------------------------------------

    /// Lists the output devices and follows their changes (not in the demo fixture,
    /// which has no engine).
    fn watch_devices(&mut self) {
        self.sync_output_env();
        if !self.ctl.player.has_backend() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let poster = self.main.poster();
        let watcher = DeviceWatcher::new(Box::new(move |ev| {
            // MMDevAPI thread: hand over and return at once.
            let _ = tx.send(ev);
            poster.post(APP_DEVICE, 0, 0);
        }));
        match watcher {
            Ok(w) => {
                self.device_watch = Some(w);
                self.device_rx = Some(rx);
            }
            Err(e) => log_error!("device notifications: {e}"),
        }
        self.default_device = mmdevice::default_render_id().ok().flatten();
        self.refresh_devices();
    }

    fn refresh_devices(&mut self) {
        match mmdevice::render_devices() {
            Ok(list) => self.devices = list,
            Err(e) => log_error!("output devices: {e}"),
        }
        // The driver names only (HKLM\SOFTWARE\ASIO): nothing is loaded.
        self.asio = crate::audio::asio::installed();
        self.sync_output_env();
        if let Some(w) = &mut self.prefs {
            w.set_devices(self.devices.clone());
            w.set_asio(self.asio.clone());
        }
    }

    /// Device list, chosen device and exclusive mode for the menus.
    fn sync_output_env(&mut self) {
        let chosen = self.settings.output.device_id();
        self.ctl.env.devices = self.devices.iter().map(|d| d.name.clone()).collect();
        self.ctl.env.device = chosen.and_then(|id| {
            self.devices
                .iter()
                .position(|d| d.id.eq_ignore_ascii_case(id))
        });
        self.ctl.env.asio = self.asio.clone();
        self.ctl.env.asio_device = self
            .settings
            .output
            .asio_driver()
            .and_then(|name| self.asio.iter().position(|a| a.eq_ignore_ascii_case(name)));
        self.ctl.env.exclusive = self.settings.output.exclusive;
    }

    /// Playback › Output device: `None` follows the Windows default device.
    fn choose_output(&mut self, id: Option<String>) {
        self.settings.output.device =
            id.unwrap_or_else(|| OutputSettings::DEFAULT_DEVICE.to_owned());
        self.output_changed();
    }

    /// Output settings changed here: saved, and playback moves to the new output.
    fn output_changed(&mut self) {
        self.save_settings_now();
        self.sync_output_env();
        self.ctl.set_dsd_output(self.settings.output.dsd_output);
        self.ctl
            .set_output(OutputKind::configured(&self.settings.output), false);
        self.apply();
    }

    /// Device notifications: the default device changed while Lorem follows it →
    /// playback goes on there from the same position; the chosen device was removed
    /// → the default device (paused when there is none); the menu lists what is
    /// there now. Events repeat and include capture devices: only real changes count.
    fn device_events(&mut self) {
        let Some(rx) = &self.device_rx else {
            return;
        };
        let events: Vec<DeviceEvent> = rx.try_iter().collect();
        if events.is_empty() {
            return;
        }
        let chosen = self.settings.output.device_id().map(str::to_owned);
        let mut reopen = false;
        for e in &events {
            if let DeviceEvent::DefaultChanged(id) = e {
                if *id != self.default_device {
                    self.default_device = id.clone();
                    reopen |= chosen.is_none() && id.is_some();
                }
            }
        }
        self.refresh_devices();
        if let Some(c) = &chosen {
            let removed = events
                .iter()
                .any(|e| matches!(e, DeviceEvent::Removed(id) if id.eq_ignore_ascii_case(c)));
            if removed && !self.devices.iter().any(|d| d.id.eq_ignore_ascii_case(c)) {
                self.settings.output.device = OutputSettings::DEFAULT_DEVICE.to_owned();
                self.save_settings_now();
                self.sync_output_env();
                self.ctl.message(t!("main.device_removed"));
                reopen = true;
            }
        }
        if reopen && self.ctl.player.has_backend() {
            let resume = self.ctl.player.lost_while_playing();
            self.ctl
                .set_output(OutputKind::configured(&self.settings.output), resume);
            self.apply();
        }
    }

    /// The output device failed: when there is a device to go to, playback goes on
    /// there from the same position (once in a while, so a device that keeps
    /// failing ends up reported); otherwise it stays paused and a message box names
    /// the error (§23.7: no audio device).
    fn device_failed(&mut self, reason: String) {
        let recent = self
            .device_recovered
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(3));
        let default = mmdevice::default_render_id().ok().flatten();
        // An ASIO driver that asked for a reset is opened again (Faz 34).
        let asio = self.settings.output.asio_driver().map(str::to_owned);
        let reason = super::player::output_failure_text(&reason);
        if !recent && (default.is_some() || asio.is_some()) && self.ctl.player.has_backend() {
            self.device_recovered = Some(std::time::Instant::now());
            self.default_device = default;
            if let Some(c) = self.settings.output.device_id().map(str::to_owned) {
                self.refresh_devices();
                let there = match &asio {
                    Some(name) => self.asio.iter().any(|a| a.eq_ignore_ascii_case(name)),
                    None => self.devices.iter().any(|d| d.id.eq_ignore_ascii_case(&c)),
                };
                if !there {
                    self.settings.output.device = OutputSettings::DEFAULT_DEVICE.to_owned();
                    self.save_settings_now();
                    self.sync_output_env();
                }
            }
            self.ctl.message(t!("main.device_error", reason = reason));
            let resume = self.ctl.player.lost_while_playing();
            self.ctl
                .set_output(OutputKind::configured(&self.settings.output), resume);
            self.apply();
            return;
        }
        let owner = self.main;
        let text = t!("main.device_error", reason = reason);
        window::defer(Box::new(move || {
            window::message_box(
                Some(owner),
                t!("app.name"),
                &text,
                window::MessageKind::Error,
            );
            None
        }));
    }

    /// Saves the settings as they are now (changes made here, outside the
    /// controller).
    fn save_settings_now(&mut self) {
        self.settings_dirty = true;
        self.save_settings();
    }

    /// Library › ReplayGain › Scan as tracks / as albums for the selection (§8.1).
    fn start_rg_scan(&mut self, albums: bool) {
        if self.rgscan.as_ref().is_some_and(|s| !s.finished()) {
            self.ctl.message(t!("main.rg_running"));
            if let Some(w) = &self.rg_dlg {
                w.activate();
            }
            self.apply();
            return;
        }
        let tracks: Vec<Arc<crate::library::track::TrackInfo>> = self
            .ctl
            .tag_selection()
            .into_iter()
            .filter(|t| crate::app::controller::taggable(t))
            .collect();
        if tracks.is_empty() {
            return;
        }
        let groups = if albums {
            let refs: Vec<&crate::library::track::TrackInfo> =
                tracks.iter().map(|t| t.as_ref()).collect();
            super::rgscan::album_groups(&refs)
        } else {
            vec![None; tracks.len()]
        };
        let files = tracks
            .iter()
            .zip(groups)
            .map(|(t, group)| ScanFile {
                path: t.path.clone(),
                start_ms: 0,
                end_ms: None,
                group,
            })
            .collect();
        // Faz 46: the results window opens; tags are written from there.
        if let Some(w) = self.rg_dlg.take() {
            w.win().destroy();
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let kind = AnalysisKind::Loudness { albums };
        let true_peak = self.settings.playback.rg_true_peak_tags;
        self.rg_dlg = AnalysisDialog::open(self.main, &env, kind, tracks, true_peak);
        if self.rg_dlg.is_some() {
            let poster = (!self.closing).then(|| self.main.poster());
            self.rgscan = Some(RgScan::start(files, poster));
        }
    }

    /// Library › Tagging › Analyze BPM and key… for the selection (Faz 44): the
    /// results window opens and fills in; tags are written only from there.
    fn start_bpm_scan(&mut self) {
        if let Some(w) = self.analysis_dlg.as_ref().filter(|w| w.running()) {
            self.ctl.message(t!("dialog.analysis.already_running"));
            w.activate();
            self.apply();
            return;
        }
        let tracks: Vec<Arc<crate::library::track::TrackInfo>> = self
            .ctl
            .tag_selection()
            .into_iter()
            .filter(|t| crate::app::controller::taggable(t))
            .collect();
        if tracks.is_empty() {
            return;
        }
        if let Some(w) = self.analysis_dlg.take() {
            w.win().destroy();
        }
        let files = tracks
            .iter()
            .map(|t| BpmFile {
                path: t.path.clone(),
                start_ms: 0,
                end_ms: None,
            })
            .collect();
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        self.analysis_dlg =
            AnalysisDialog::open(self.main, &env, AnalysisKind::BpmKey, tracks, false);
        if self.analysis_dlg.is_some() {
            let poster = (!self.closing).then(|| self.main.poster());
            self.bpmscan = Some(BpmScan::start(files, poster));
        }
    }

    /// Progress and results of the BPM and key analysis.
    fn bpm_events(&mut self) {
        let events = match &self.bpmscan {
            Some(s) => s.take(),
            None => return,
        };
        for e in events {
            match e {
                BpmEvent::Progress { done, total, last } => {
                    let text = (done < total)
                        .then(|| t!("dialog.analysis.status", done = done, total = total));
                    self.ctl.set_progress(text);
                    if let Some(w) = self.analysis_dlg.as_mut() {
                        w.progress(done, last.map(|(i, r)| (i, r.map(Outcome::Bpm))));
                    }
                }
                BpmEvent::Done { results } => {
                    self.ctl.set_progress(None);
                    self.bpmscan = None;
                    if let Some(w) = self.analysis_dlg.as_mut() {
                        w.finish(results.into_iter().map(|r| r.map(Outcome::Bpm)).collect());
                    }
                }
            }
        }
        self.apply();
    }

    /// Progress and results of the ReplayGain scan.
    fn rg_events(&mut self) {
        let events = match &self.rgscan {
            Some(s) => s.take(),
            None => return,
        };
        for e in events {
            match e {
                RgEvent::Progress { done, total, last } => {
                    let text = (done < total).then(|| format!("ReplayGain: {done} / {total}"));
                    self.ctl.set_progress(text);
                    if let Some(w) = self.rg_dlg.as_mut() {
                        let last = last.map(|(i, r)| {
                            (i, r.map(|track| Outcome::Loudness { track, album: None }))
                        });
                        w.progress(done, last);
                    }
                }
                RgEvent::Done { results } => {
                    self.ctl.set_progress(None);
                    self.store_loudness(&results);
                    if let Some(w) = self.rg_dlg.as_mut() {
                        let outcomes = results
                            .into_iter()
                            .map(|r| {
                                let album = r.album;
                                r.track.map(|track| Outcome::Loudness { track, album })
                            })
                            .collect();
                        w.finish(outcomes);
                    }
                }
            }
        }
        self.apply();
    }

    /// Faz 46: the measured true peak and loudness range go to the library and the
    /// store at once (they are measurements, not tags); a track scan keeps the
    /// album values of an earlier album scan.
    fn store_loudness(&mut self, results: &[super::rgscan::RgResult]) {
        use crate::library::db::Loudness;
        let Some(w) = &self.rg_dlg else {
            return;
        };
        let db = |v: f64| Some(v as f32);
        let items: Vec<(String, u32, Loudness)> = w
            .tracks()
            .iter()
            .zip(results)
            .filter_map(|(t, r)| {
                let track = r.track.as_ref().ok()?;
                let old = Loudness::of(t);
                let l = Loudness {
                    true_peak: db(track.true_peak_db()),
                    lra: db(track.lra),
                    album_true_peak: r
                        .album
                        .map_or(old.album_true_peak, |a| db(a.true_peak_db())),
                    album_lra: r.album.map_or(old.album_lra, |a| db(a.lra)),
                };
                Some((t.path.clone(), t.subsong, l))
            })
            .collect();
        self.ctl.apply_loudness(&items);
        if let Some(lib) = &self.library {
            lib.set_loudness(items);
        }
    }

    /// Answers of the radio service (README §14.2).
    fn radio_events(&mut self) {
        let events = match &self.radio_svc {
            Some(s) => s.take(),
            None => return,
        };
        for e in events {
            match e {
                RadioEvent::Favorites(favs) => {
                    if let Some(w) = self.radio.as_mut() {
                        w.set_favorites(favs.iter().map(|s| s.uuid.clone()).collect());
                    }
                    self.ctl.set_radio_favorites(favs);
                }
                RadioEvent::Stations { seq, result } => {
                    if let Some(w) = self.radio.as_mut() {
                        w.set_results(seq, result);
                    }
                }
                RadioEvent::Countries(c) => {
                    if let Some(w) = self.radio.as_mut() {
                        w.set_countries(c);
                    }
                }
                RadioEvent::Tags(t) => {
                    if let Some(w) = self.radio.as_mut() {
                        w.set_tags(t);
                    }
                }
                RadioEvent::Failed(text) => self.ctl.message(text),
            }
        }
        self.apply();
    }

    /// Click and hum removal, equalizers, crossfeed, the convolver, the chain's
    /// order, speed and fade settings → engine (§8.1). A new impulse response file is read first (on a
    /// worker thread: the convolver passes the audio through until it is in).
    fn push_dsp(&mut self) {
        self.load_ir();
        let d = &self.settings.dsp;
        let dsp = crate::audio::engine::Dsp {
            eq_enabled: d.eq_enabled,
            eq_preamp_db: d.eq_preamp_db,
            eq_bands_db: d.eq_bands_db,
            peq: d.peq(),
            crossfeed: d.crossfeed(),
            convolver: d.convolver(self.loaded_ir()),
            declick: d.declick(),
            dehum: d.dehum(),
            chain: d.effects(),
            plugins: self.plugin_refs(),
            speed: self.ctl.m.speed,
            fade_ms: self.settings.playback.fade_ms,
        };
        self.ctl.player.set_dsp(dsp);
        self.ctl.env.crossfeed = d.is_on(Effect::Crossfeed);
    }

    /// The DSP settings change the sound (Preferences › Output, bit-perfect line):
    /// the convolver only with an impulse response it can use (Faz 33), a VST3
    /// plugin when it can run (Faz 38).
    fn dsp_shapes_sound(&self) -> bool {
        let mut d = self.settings.dsp.clone();
        for id in self.idle_plugins() {
            d.set_enabled(Effect::Vst3(id), false);
        }
        if !d.shapes_sound() {
            return false;
        }
        let mut others = d.clone();
        others.convolver_enabled = false;
        others.shapes_sound() || self.loaded_ir().is_some()
    }

    /// The impulse response of `dsp.convolver_file`, if it was read.
    fn loaded_ir(&self) -> Option<Arc<ImpulseResponse>> {
        match &self.ir {
            Some((path, Ok(ir))) if *path == self.settings.dsp.convolver_file.trim() => {
                Some(Arc::clone(ir))
            }
            _ => None,
        }
    }

    /// What the DSP Manager shows about the impulse response file.
    fn ir_info(&self) -> IrInfo {
        let file = self.settings.dsp.convolver_file.trim();
        match &self.ir {
            _ if file.is_empty() => IrInfo::None,
            Some((path, result)) if path == file => IrInfo::of(result),
            _ => IrInfo::Loading,
        }
    }

    /// Starts reading `dsp.convolver_file` when no read of it is done or under
    /// way ([`DialogResult::IrLoaded`] brings the result).
    fn load_ir(&mut self) {
        let file = self.settings.dsp.convolver_file.trim().to_string();
        if file.is_empty() {
            self.ir = None;
            self.ir_loading = None;
            return;
        }
        let known = self.ir.as_ref().is_some_and(|(p, _)| *p == file);
        if known || self.ir_loading.as_deref() == Some(file.as_str()) {
            return;
        }
        self.ir_seq += 1;
        self.ir_loading = Some(file.clone());
        let (seq, tx, poster) = (self.ir_seq, self.dialog_tx.clone(), self.main.poster());
        let spawned = std::thread::Builder::new()
            .name("lorem-ir".into())
            .spawn(move || {
                let _com = crate::sys::com::ComGuard::mta();
                let result = ImpulseResponse::load(std::path::Path::new(&file)).map(Arc::new);
                let path = file;
                if tx
                    .send(DialogResult::IrLoaded { seq, path, result })
                    .is_ok()
                {
                    poster.post(APP_DIALOG, 0, 0);
                }
            });
        if let Err(e) = spawned {
            log_error!("impulse response thread: {e}");
            self.ir_loading = None;
        }
    }

    /// An impulse response read finished: the engine gets it, the DSP Manager
    /// shows it; a file the convolver cannot use is reported on the status bar
    /// while the window is closed.
    fn ir_loaded(&mut self, seq: u64, path: String, result: Result<Arc<ImpulseResponse>, IrError>) {
        if seq != self.ir_seq {
            return;
        }
        if let Err(e) = &result {
            log_error!("impulse response {path}: {e}");
            if self.dsp_dlg.is_none() && self.settings.dsp.is_on(Effect::Convolver) {
                let reason = dlg::dsp_manager::error_text(e);
                self.ctl
                    .message(t!("dsp_manager.status_error", reason = reason));
            }
        }
        self.ir_loading = None;
        self.ir = Some((path, result));
        self.push_dsp();
        let info = self.ir_info();
        if let Some(w) = self.dsp_dlg.as_mut() {
            w.set_ir(info);
        }
    }

    /// The DSP settings changed somewhere (a window, the Playback menu, a
    /// reloaded `config.toml`): the open Equalizer, Parametric EQ, DSP Manager and
    /// Vinyl restoration windows show them (except `from`, which made the change).
    fn sync_dsp_windows(&mut self, from: Option<WindowId>) {
        let d = &self.settings.dsp;
        let not_from = |w: WindowId| Some(w) != from;
        if let Some(w) = self.equalizer.as_mut().filter(|w| not_from(w.win())) {
            w.set_state(EqState::from(d));
        }
        if let Some(w) = self.peq_dlg.as_mut().filter(|w| not_from(w.win())) {
            w.set_state(PeqState::from(d));
        }
        if let Some(w) = self.vinyl_dlg.as_mut().filter(|w| not_from(w.win())) {
            w.set_state(RestorationState::from_settings(d));
        }
        let info = self.ir_info();
        let state = self.dsp_state();
        if let Some(w) = self.dsp_dlg.as_mut() {
            if not_from(w.win()) {
                w.set_state(state);
            }
            w.set_ir(info);
        }
    }

    /// Open dialogs follow the theme (title bar, EDIT colours, repaint).
    fn retheme_dialogs(&mut self) {
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        if let Some(w) = self.search.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.auto_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.column_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.layout_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.convert_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.cd.rip.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.cd.chooser.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.health_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.analysis_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.rg_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.organize_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.stats_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.bulk_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.prefs.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.props.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.format.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.lyrics_search.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.lyrics_editor.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.equalizer.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.peq_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.dsp_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.vinyl_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.speed_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.location_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.restore_dlg.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.radio.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.about.as_mut() {
            w.retheme(&env);
        }
        if let Some(w) = self.vst3_params.as_mut() {
            w.retheme(&env);
        }
        self.retheme_vst3();
        if let Some(w) = &self.lyrics_win {
            w.retheme(&self.ctl.u.t);
        }
        if let Some(w) = &self.mini {
            w.retheme(&self.ctl.u.t);
        }
    }

    fn apply_titlebar(&self) {
        let t = &self.ctl.u.t;
        self.main.set_titlebar_theme(t.dark, Some(t.caption));
        // Native menus (the tray menu) follow the effective theme too; this
        // runs at start-up, on View › Theme and when Windows' mode changes.
        crate::sys::darkmode::set_native_menus_dark(t.dark);
        // Rounded popups (Windows 11) get DWM's border in the menu border colour.
        window::set_popup_border(t.menu_border);
    }

    fn set_scale(&mut self, scale: f32) {
        if (scale - self.ctl.u.scale).abs() > f32::EPSILON {
            self.ctl.close_menu();
            self.gfx.clear_fonts();
            self.ctl.u.set_scale(scale);
            self.ctl.u.invalidate_lists();
            self.ctl.m.forget_durations();
        }
    }

    fn paint(&mut self) {
        if self.main.is_minimized() {
            return;
        }
        if self.target.is_none() {
            self.target = self.gfx.hwnd_target(self.main, self.software).ok();
        }
        let Some(target) = &self.target else {
            return;
        };
        let clip = window::paint_rect().filter(|r| !r.is_empty());
        // The visualization panels paint every pixel of their rectangles.
        target.set_opaque(&self.ctl.vis_rects());
        let (m, u, f) = (&self.ctl.m, &self.ctl.u, &self.ctl.f);
        let outcome = target.draw(&self.gfx, |c| {
            if let Some(r) = clip {
                c.push_clip(r);
            }
            crate::ui::paint::paint_main(c, m, u, f);
            if clip.is_some() {
                c.pop_clip();
            }
        });
        if outcome == DrawOutcome::Recreate {
            self.target = None;
            self.main.invalidate();
        }
    }

    fn paint_popup(&mut self, idx: usize) {
        let Gui {
            gfx,
            ctl,
            popups,
            software,
            ..
        } = self;
        let Some(om) = &ctl.menu else {
            return;
        };
        let Some(level) = om.stack.levels.get(idx) else {
            return;
        };
        let Some(p) = popups.get_mut(idx) else {
            return;
        };
        if p.target.is_none() {
            p.target = gfx.hwnd_target(p.win, *software).ok();
        }
        let Some(t) = &p.target else {
            return;
        };
        let r = level.layout.rect;
        let local = level.layout.translated(-r.x, -r.y);
        let underline = om.stack.keyboard || ctl.u.mnemonics;
        let (tokens, scale) = (&ctl.u.t, ctl.u.scale);
        if t.draw(gfx, |c| {
            let cx = Ctx::new(c, tokens, scale);
            menu::draw(&cx, &level.menu, &local, level.hot, underline);
        }) == DrawOutcome::Recreate
        {
            p.target = None;
            p.win.invalidate();
        }
    }

    fn paint_tip(&mut self) {
        let Gui {
            gfx,
            ctl,
            tip,
            tip_text,
            software,
            ..
        } = self;
        let (Some(p), Some(tt)) = (tip.as_mut(), tip_text.as_ref()) else {
            return;
        };
        if p.target.is_none() {
            p.target = gfx.hwnd_target(p.win, *software).ok();
        }
        let Some(t) = &p.target else {
            return;
        };
        let s = ctl.u.scale;
        let tokens = &ctl.u.t;
        let r = Rect::new(0, 0, p.rect.w, p.rect.h);
        if t.draw(gfx, |c| {
            let cx = Ctx::new(c, tokens, s);
            c.fill(r, tokens.menu_bg);
            c.frame(r, tokens.menu_border, 1);
            let inner = r.inset(1, px(6, s) + 1, 1, px(6, s) + 1);
            cx.text(&tt.text, inner, tokens.text);
        }) == DrawOutcome::Recreate
        {
            p.target = None;
            p.win.invalidate();
        }
    }

    fn sync_popups(&mut self) {
        let (ox, oy) = self.origin();
        let rects: Vec<Rect> = self
            .ctl
            .menu
            .as_ref()
            .map(|om| {
                om.stack
                    .levels
                    .iter()
                    .map(|l| l.layout.rect.offset(ox, oy))
                    .collect()
            })
            .unwrap_or_default();
        for (i, r) in rects.iter().enumerate() {
            if self.popups.len() <= i {
                match Popup::create(self.main) {
                    Some(p) => self.popups.push(p),
                    None => break,
                }
            }
            if let Some(p) = self.popups.get_mut(i) {
                p.place(*r);
            }
        }
        for p in self.popups.iter_mut().skip(rects.len()) {
            p.hide();
        }
    }

    fn set_tooltip(&mut self, t: Option<Tooltip>) {
        let Some(t) = t else {
            if let Some(p) = self.tip.as_mut() {
                p.hide();
            }
            self.tip_text = None;
            return;
        };
        if self.tip.is_none() {
            self.tip = Popup::create(self.main);
        }
        let s = self.ctl.u.scale;
        let tw = self.gfx.measure(&t.text, font(s, W_REGULAR)).ceil() as i32;
        let w = tw + 2 * px(6, s) + 2;
        let h = px(16, s) + 2 * px(4, s) + 2;
        let (ox, oy) = self.origin();
        let mut r = Rect::new(t.x + ox, t.y + oy, w, h);
        let work = window::work_area_at(r.x, r.y);
        if r.right() > work.right() {
            r.x = (work.right() - w).max(work.x);
        }
        if r.bottom() > work.bottom() {
            r.y = (r.y - h - px(24, s)).max(work.y);
        }
        self.tip_text = Some(t);
        if let Some(p) = self.tip.as_mut() {
            p.place(r);
        }
    }

    fn update_title(&self) {
        self.main
            .set_title(&crate::ui::fmt::window_title(&self.ctl.m));
    }

    fn platform(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Exit => self.main.destroy(),
            Cmd::AlwaysOnTop => self.main.set_topmost(self.ctl.env.always_on_top),
            Cmd::ThemeSystem | Cmd::ThemeLight | Cmd::ThemeDark => {
                self.apply_titlebar();
                self.sync_search();
                self.retheme_dialogs();
                for p in &self.popups {
                    p.win.invalidate();
                }
            }
            Cmd::Open | Cmd::AddFiles => {
                let mode = if cmd == Cmd::Open {
                    AddMode::Open
                } else {
                    AddMode::Add
                };
                let title = if cmd == Cmd::Open {
                    t!("main.open_title")
                } else {
                    t!("main.add_files_title")
                };
                self.run_dialog(move |owner| {
                    let (_, filters) = open_filters();
                    let f: Vec<(&str, &str)> =
                        filters.iter().map(|(n, s)| (*n, s.as_str())).collect();
                    match dialogs::open_files(Some(owner), title, &f, true) {
                        Ok(paths) if !paths.is_empty() => Some(DialogResult::Load(paths, mode)),
                        Ok(_) => None,
                        Err(e) => {
                            log_error!("open dialog: {e}");
                            None
                        }
                    }
                });
            }
            Cmd::AddFolder => {
                let title = t!("main.add_folder_title");
                self.run_dialog(
                    move |owner| match dialogs::pick_folder(Some(owner), title) {
                        Ok(Some(dir)) => Some(DialogResult::Load(vec![dir], AddMode::Add)),
                        Ok(None) => None,
                        Err(e) => {
                            log_error!("folder dialog: {e}");
                            None
                        }
                    },
                )
            }
            Cmd::LoadPlaylist => self.run_dialog(|owner| {
                let f = [
                    (t!("main.filter_playlists"), "*.m3u8;*.m3u;*.pls"),
                    (t!("main.filter_all"), "*.*"),
                ];
                match dialogs::open_files(Some(owner), t!("main.load_playlist_title"), &f, true) {
                    Ok(paths) if !paths.is_empty() => Some(DialogResult::Playlists(paths)),
                    Ok(_) => None,
                    Err(e) => {
                        log_error!("load playlist dialog: {e}");
                        None
                    }
                }
            }),
            Cmd::SavePlaylist | Cmd::SavePlaylistAs => {
                let pl = if cmd == Cmd::SavePlaylistAs {
                    self.ctl.command_tab()
                } else {
                    self.ctl.m.active
                };
                let Some(p) = self.ctl.m.playlists.get(pl) else {
                    return;
                };
                let id = p.file_id;
                let name = safe_file_name(&p.name);
                let (title, filters) = (t!("main.save_playlist_title"), playlist_filters());
                self.run_dialog(move |owner| {
                    match dialogs::save_file(Some(owner), title, &filters, &name, "m3u8") {
                        Ok(Some((path, filter))) => Some(DialogResult::Export { id, path, filter }),
                        Ok(None) => None,
                        Err(e) => {
                            log_error!("save dialog: {e}");
                            None
                        }
                    }
                });
            }
            Cmd::ShowInExplorer | Cmd::GridShowInExplorer => {
                let path = if cmd == Cmd::GridShowInExplorer {
                    self.ctl.grid_file()
                } else {
                    self.ctl.focused_file()
                };
                if let Some(path) = path {
                    window::defer(Box::new(move || {
                        if let Err(e) = shell::show_in_explorer(&path) {
                            log_error!("show in explorer: {e}");
                        }
                        None
                    }));
                }
            }
            Cmd::LibrarySearch => {
                if let Some(w) = &self.search {
                    w.activate();
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.search = SearchWindow::open(
                        self.main,
                        &env,
                        self.ctl.u.columns(),
                        &self.ctl.u.custom,
                        &self.ctl.u.group_format,
                    );
                }
            }
            Cmd::NewCustomColumn | Cmd::EditCustomColumn(_) => {
                let id = match cmd {
                    Cmd::EditCustomColumn(id) => Some(id),
                    _ => None,
                };
                if let Some(w) = &self.column_dlg {
                    if w.column_id() == id {
                        w.activate();
                        return;
                    }
                    w.win().destroy();
                    self.column_dlg = None;
                }
                let existing = id.and_then(|id| self.ctl.u.custom.get(id).map(|c| c.def.clone()));
                if id.is_some() && existing.is_none() {
                    return;
                }
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                let sample = self.ctl.sample_track();
                self.column_dlg =
                    CustomColumnDialog::open(self.main, &env, existing.as_ref(), sample);
            }
            Cmd::CustomizeLayout => {
                if let Some(w) = &self.layout_dlg {
                    w.activate();
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.layout_dlg = LayoutDialog::open(self.main, &env, self.ctl.u.c.spec);
                }
            }
            Cmd::NewAutoplaylist => {
                if let Some(w) = &self.auto_dlg {
                    w.activate();
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.auto_dlg = AutoplaylistDialog::open(self.main, &env);
                }
            }
            Cmd::EditAutoplaylist => {
                // The playlist manager's Edit query… (Faz 40): the active
                // autoplaylist's query and sort in the same window.
                let auto = self.ctl.m.active_playlist().and_then(|p| match &p.kind {
                    crate::playlist::model::Kind::Auto { query, sort } => {
                        Some((p.file_id, query.clone(), sort.clone()))
                    }
                    _ => None,
                });
                if let Some(w) = &self.auto_dlg {
                    w.activate();
                } else if let Some((id, query, sort)) = auto {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.auto_dlg =
                        AutoplaylistDialog::open_edit(self.main, &env, id, &query, &sort);
                }
            }
            Cmd::ConfigureFolders
            | Cmd::Preferences
            | Cmd::EditQuickTags
            | Cmd::CustomizeToolbar => {
                let page = match cmd {
                    Cmd::ConfigureFolders => Some(dlg::prefs::LIBRARY),
                    Cmd::EditQuickTags => Some(dlg::prefs::TAGGING),
                    Cmd::CustomizeToolbar => Some(dlg::prefs::TOOLBAR),
                    _ => None,
                };
                if let Some(w) = &mut self.prefs {
                    w.activate();
                    if let Some(page) = page {
                        w.set_page(page);
                    }
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.prefs = PrefsWindow::open(self.main, &env);
                    let values = self.prefs_values();
                    let bit_perfect = self.ctl.m.bit_perfect_text(self.dsp_shapes_sound());
                    if let Some(w) = &mut self.prefs {
                        w.set_values(values);
                        w.set_devices(self.devices.clone());
                        w.set_asio(self.asio.clone());
                        w.set_asio_status(crate::audio::asio::status());
                        w.set_bit_perfect(bit_perfect);
                        w.set_file_types(crate::app::filetypes::file_types_registered());
                        w.set_format_sample(&self.ctl.m);
                        if let Some(page) = page {
                            w.set_page(page);
                        }
                    }
                    self.init_prefs_integrations();
                    self.init_prefs_shortcuts();
                    self.refresh_plugin_page();
                    self.refresh_vst3_page();
                    if let Some(lib) = &self.library {
                        lib.request_folders();
                        lib.request_counts();
                    }
                }
            }
            Cmd::Rescan => {
                if let Some(lib) = &self.library {
                    lib.rescan();
                }
            }
            Cmd::Properties => self.open_properties(),
            Cmd::Convert => self.open_convert(),
            Cmd::PlayCd(i) => self.play_cd(i),
            Cmd::RipCd(i) => self.rip_cd(i),
            Cmd::HealthCenter => self.open_health(),
            Cmd::AnalyzeBpmKey => self.start_bpm_scan(),
            Cmd::ListeningStats => self.open_stats(),
            Cmd::Organize => {
                let tracks = self
                    .ctl
                    .tag_selection()
                    .iter()
                    .filter(|t| !t.is_stream())
                    .map(|t| (**t).clone())
                    .collect();
                self.open_organize(tracks);
            }
            Cmd::OrganizeLibrary => match &self.library {
                Some(lib) => {
                    self.organize_seq += 1;
                    lib.tree_tracks(self.organize_seq, crate::library::tree::Pick::All);
                }
                None => {
                    let tracks = self
                        .ctl
                        .m
                        .store
                        .iter()
                        .filter(|t| !t.is_stream())
                        .map(|t| (**t).clone())
                        .collect();
                    self.open_organize(tracks);
                }
            },
            Cmd::SaveCover => self.save_cover(),
            Cmd::CopyCover => self.copy_cover(),
            Cmd::EmbedCover => self.embed_cover(),
            Cmd::LyricsSaveLrc => self.save_lrc(),
            Cmd::LyricsEmbed => self.embed_lyrics(),
            Cmd::LyricsSearch => self.open_lyrics_search(),
            Cmd::LyricsEdit => self.open_lyrics_editor(),
            Cmd::Speed(_) => self.push_dsp(),
            Cmd::Equalizer => self.open_equalizer(),
            Cmd::ParametricEq => self.open_parametric_eq(),
            Cmd::Crossfeed => self.toggle_crossfeed(),
            Cmd::DspManager => self.open_dsp_manager(),
            Cmd::AddLocation => {
                if let Some(w) = &self.location_dlg {
                    w.activate();
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.location_dlg = LocationDialog::open(self.main, &env);
                }
            }
            Cmd::RadioBrowser => self.open_radio(),
            Cmd::Backup => self.backup(),
            Cmd::Restore => self.restore(),
            Cmd::SpeedCustom => {
                if let Some(w) = &self.speed_dlg {
                    w.activate();
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.speed_dlg = SpeedDialog::open(self.main, &env, self.ctl.m.speed);
                }
            }
            Cmd::OutputDefault => self.choose_output(None),
            Cmd::OutputDevice(i) => {
                if let Some(d) = self.devices.get(usize::from(i)) {
                    let id = d.id.clone();
                    self.choose_output(Some(id));
                }
            }
            Cmd::OutputAsio(i) => {
                if let Some(name) = self.asio.get(usize::from(i)) {
                    let id = OutputSettings::asio_device(name);
                    self.choose_output(Some(id));
                }
            }
            Cmd::Exclusive => {
                self.settings.output.exclusive = !self.settings.output.exclusive;
                self.output_changed();
            }
            Cmd::RgScanTracks | Cmd::RgScanAlbums => self.start_rg_scan(cmd == Cmd::RgScanAlbums),
            Cmd::RgRemove => {
                let batch: Vec<(String, Vec<crate::tags::write::Edit>)> = self
                    .ctl
                    .tag_selection()
                    .iter()
                    .filter(|t| crate::app::controller::taggable(t))
                    .map(|t| {
                        (
                            t.path.clone(),
                            vec![crate::tags::write::Edit::RemoveReplayGain],
                        )
                    })
                    .collect();
                self.ctl.write_tags(batch);
                self.apply();
            }
            Cmd::FormatFromFileName => {
                let paths: Vec<String> = self
                    .ctl
                    .tag_selection()
                    .iter()
                    .filter(|t| crate::app::controller::taggable(t))
                    .map(|t| t.path.clone())
                    .collect();
                if paths.is_empty() {
                    return;
                }
                if let Some(w) = self.format.take() {
                    w.win().destroy();
                }
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                self.format = FormatDialog::open(self.main, &env, paths, format_dlg::Target::Write);
            }
            Cmd::BulkTagEditor => self.open_bulk_tags(),
            Cmd::Paste => match clipboard::get(self.main) {
                Ok(c) => {
                    let data = crate::app::controller::PasteData {
                        files: c.files,
                        text: c.text,
                        private: c.private,
                    };
                    self.ctl.paste(&self.gfx, data);
                }
                Err(e) => log_error!("clipboard: {e}"),
            },
            Cmd::CheckUpdates => {
                if let Some(u) = &mut self.updater {
                    u.check_now();
                    self.ctl.message(t!("main.checking_updates"));
                    self.apply();
                }
            }
            Cmd::UpdatePage => {
                if let Some(url) = self.updater.as_ref().map(Updater::page) {
                    window::defer(Box::new(move || {
                        super::updater::open_page(&url);
                        None
                    }));
                }
            }
            Cmd::About => {
                if let Some(w) = &self.about {
                    w.activate();
                } else {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    self.about = AboutDialog::open(self.main, &env);
                }
            }
            // Later phases: preferences, tagging, lyrics …
            _ => {}
        }
    }

    /// Properties (Alt+Enter) for the selection. An open window with unapplied
    /// edits comes to the front instead of being replaced.
    /// Library › Health center… (Faz 23): the window reads every library track
    /// (the demo's tracks without a library) and checks them.
    fn open_health(&mut self) {
        if let Some(w) = &self.health_dlg {
            w.activate();
            return;
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let poster = (!self.closing).then(|| self.main.poster());
        let cache = self.paths.as_ref().map(Paths::health_cache_file);
        self.health_dlg = HealthDialog::open(self.main, &env, cache, poster);
        match &self.library {
            Some(lib) => {
                self.health_seq += 1;
                lib.tree_tracks(self.health_seq, crate::library::tree::Pick::All);
            }
            None => {
                let tracks = self.ctl.m.store.iter().map(|t| (**t).clone()).collect();
                if let Some(w) = self.health_dlg.as_mut() {
                    w.set_tracks(tracks);
                }
            }
        }
    }

    /// Library › Listening statistics… (Faz 29): the window reads the library
    /// database's listening history on its own thread (no library, no history).
    fn open_stats(&mut self) {
        if let Some(w) = &self.stats_dlg {
            w.activate();
            return;
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let db = self
            .library
            .as_ref()
            .and(self.paths.as_ref())
            .map(Paths::library_db);
        self.stats_dlg = StatsDialog::open(self.main, &env, db);
    }

    /// Organize files… (Faz 22): the window for `tracks`. A window that is
    /// moving files comes to the front; another one is replaced (its result
    /// kept).
    fn open_organize(&mut self, tracks: Vec<crate::library::track::TrackInfo>) {
        if let Some(w) = &self.organize_dlg {
            if w.busy() {
                w.activate();
                return;
            }
        }
        if tracks.is_empty() {
            return;
        }
        if let Some(w) = self.organize_dlg.take() {
            self.organize_closed(&w);
            w.win().destroy();
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let poster = (!self.closing).then(|| self.main.poster());
        let journal_dir = self
            .paths
            .as_ref()
            .map(Paths::organize_dir)
            .unwrap_or_else(|| std::env::temp_dir().join("lorem-organize"));
        self.organize_dlg = OrganizeDialog::open(
            self.main,
            &env,
            tracks,
            self.ctl.organizer.clone(),
            journal_dir,
            &self.lib_folders,
            poster,
        );
    }

    /// The Organize files window goes: the result of its run is kept
    /// (`organize::settle`, after the library applied the run's renames).
    fn organize_closed(&self, w: &OrganizeDialog) {
        let Some(journal) = w.journal() else {
            return;
        };
        match &self.library {
            Some(lib) => lib.settle(journal),
            None => {
                let _ = std::thread::Builder::new()
                    .name("organize-settle".into())
                    .spawn(move || {
                        if let Err(e) = crate::library::organize::settle(&journal) {
                            log_error!("organize settle: {e:?}");
                        }
                    });
            }
        }
    }

    /// `path` is a library folder or inside one.
    fn in_library_folder(&self, path: &std::path::Path) -> bool {
        use crate::library::organize::fs_key;
        let key = fs_key(&path.to_string_lossy());
        self.lib_folders.iter().any(|f| {
            let folder = fs_key(f.trim_end_matches(['\\', '/']));
            key == folder
                || key
                    .strip_prefix(folder.as_str())
                    .is_some_and(|rest| rest.starts_with(['\\', '/']))
        })
    }

    /// A run or an undo of the Organize files window ended: playlists and the
    /// queue take the new paths, the library its renames (and watches again).
    fn organize_finished(&mut self, f: organize_dlg::Finished) {
        use crate::library::organize::Mode;
        match f {
            organize_dlg::Finished::Ran {
                mode,
                root,
                steps,
                moved,
                journal,
            } => {
                if mode != Mode::Copy {
                    self.ctl.files_moved(&moved);
                }
                let inside = self.in_library_folder(&root);
                match &self.library {
                    Some(lib) => {
                        // Library tracks moved out of the library: their new folder
                        // joins it (the writer adds it only when rows moved there).
                        let add_root = (mode == Mode::Move && !inside && !moved.is_empty())
                            .then(|| root.to_string_lossy().into_owned());
                        let rescan = mode == Mode::Copy && inside && !moved.is_empty();
                        lib.organized(steps, journal, add_root, rescan);
                    }
                    None => {
                        if let Some(j) = journal {
                            if let Err(e) = crate::library::organize::library_updated(&j) {
                                log_error!("organize journal: {e:?}");
                            }
                        }
                    }
                }
            }
            organize_dlg::Finished::Undone { steps, moved } => {
                self.ctl.files_moved(&moved);
                if let Some(lib) = &self.library {
                    lib.organized(steps, None, None, false);
                }
            }
            organize_dlg::Finished::Nothing => {
                if let Some(lib) = &self.library {
                    lib.resume_watch();
                }
            }
        }
        self.apply();
    }

    /// Playlist context menu › Convert… (Faz 21): the selected local files. A
    /// window that is converting comes to the front; another one is replaced.
    fn open_convert(&mut self) {
        use super::dialogs::convert::Stage;
        if let Some(w) = &self.convert_dlg {
            if w.stage() == Stage::Running {
                w.activate();
                return;
            }
        }
        let tracks: Vec<crate::library::track::TrackInfo> = self
            .ctl
            .tag_selection()
            .iter()
            .filter(|t| !t.is_stream() && !t.is_cdda())
            .map(|t| (**t).clone())
            .collect();
        if tracks.is_empty() {
            return;
        }
        if let Some(w) = self.convert_dlg.take() {
            w.win().destroy();
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let poster = (!self.closing).then(|| self.main.poster());
        self.convert_dlg =
            ConvertDialog::open(self.main, &env, tracks, self.ctl.converter.clone(), poster);
    }

    /// Bulk tag editor… (Faz 28): the window for the selected files whose tags
    /// can be written; an open one is replaced (its operations kept).
    fn open_bulk_tags(&mut self) {
        let tracks: Vec<crate::library::track::TrackInfo> = self
            .ctl
            .tag_selection()
            .iter()
            .filter(|t| crate::app::controller::taggable(t))
            .map(|t| crate::library::track::TrackInfo::clone(t))
            .collect();
        if tracks.is_empty() {
            return;
        }
        if let Some(w) = self.bulk_dlg.take() {
            self.ctl.bulk_ops = w.ops().to_vec();
            w.win().destroy();
        }
        self.tag_seq += 1;
        let seq = self.tag_seq;
        let mut seen = HashSet::new();
        let paths: Vec<String> = tracks
            .iter()
            .filter(|t| seen.insert(t.path.as_str()))
            .map(|t| t.path.clone())
            .collect();
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let poster = (!self.closing).then(|| self.main.poster());
        self.bulk_dlg = BulkTagsDialog::open(
            self.main,
            &env,
            tracks,
            self.ctl.bulk_ops.clone(),
            seq,
            self.http.clone(),
            poster,
        );
        match &self.tagger {
            Some(t) => t.read(seq, paths),
            // Demo fixture: the library information.
            None => {
                if let Some(w) = self.bulk_dlg.as_mut() {
                    w.set_fields(&env, seq, Vec::new());
                }
            }
        }
    }

    fn open_properties(&mut self) {
        let tracks = self.ctl.tag_selection();
        if tracks.is_empty() {
            return;
        }
        if let Some(w) = &self.props {
            if w.is_dirty() {
                w.activate();
                return;
            }
        }
        if let Some(w) = self.props.take() {
            w.win().destroy();
        }
        self.tag_seq += 1;
        let seq = self.tag_seq;
        let paths = props_dlg::paths_to_read(&tracks);
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        self.props = PropertiesWindow::open(self.main, &env, tracks, seq);
        match &self.tagger {
            Some(t) if !paths.is_empty() => t.read(seq, paths),
            // Nothing to read (CUE regions, demo fixture): library information.
            _ => {
                if let Some(w) = self.props.as_mut() {
                    w.set_fields(
                        &env,
                        seq,
                        Vec::new(),
                        self.ctl.m.store.external(),
                        self.ctl.ext.mode,
                    );
                }
            }
        }
    }

    /// Results from the tag writer thread.
    fn tag_events(&mut self) {
        let events = match &self.tagger {
            Some(t) => t.take(),
            None => return,
        };
        for e in events {
            match e {
                TagEvent::Fields { seq, files } => {
                    let env = dlg::Env {
                        gfx: &self.gfx,
                        t: &self.ctl.u.t,
                        software: self.software,
                    };
                    let ext = self.ctl.m.store.external();
                    let mode = self.ctl.ext.mode;
                    if self.bulk_dlg.as_ref().is_some_and(|w| w.wants(seq)) {
                        if let Some(w) = self.bulk_dlg.as_mut() {
                            w.set_fields(
                                &env,
                                seq,
                                crate::app::controller::with_external(ext, files),
                            );
                        }
                    } else if let Some(w) = self.props.as_mut() {
                        w.set_fields(&env, seq, files, ext, mode);
                    }
                }
                TagEvent::Written {
                    results,
                    unwritable,
                } => {
                    let written: Vec<String> = results
                        .iter()
                        .filter(|(_, r)| r.is_ok())
                        .map(|(p, _)| p.clone())
                        .collect();
                    if let Some(w) = self.bulk_dlg.as_mut() {
                        let env = dlg::Env {
                            gfx: &self.gfx,
                            t: &self.ctl.u.t,
                            software: self.software,
                        };
                        w.written(&env, &results);
                    }
                    if let Some(w) = self.bulk_dlg.as_mut() {
                        let env = dlg::Env {
                            gfx: &self.gfx,
                            t: &self.ctl.u.t,
                            software: self.software,
                        };
                        if self.ctl.ext.mode == WhenUnwritable::Library {
                            w.stored(&env, unwritable.len());
                        }
                    }
                    self.ctl.tags_written(results, unwritable);
                    self.art_files_changed(&written);
                }
                TagEvent::Planned { batch, errors } => self.ctl.quick_planned(batch, &errors),
            }
        }
        self.apply();
    }

    /// Runs a modal dialog from a deferred task (outside the event dispatch, so the
    /// window keeps painting) and hands its result back through `APP_DIALOG`.
    fn run_dialog(&self, f: impl FnOnce(WindowId) -> Option<DialogResult> + 'static) {
        let owner = self.main;
        let tx = self.dialog_tx.clone();
        window::defer(Box::new(move || {
            let r = f(owner)?;
            tx.send(r).ok()?;
            Some((
                owner,
                Event::App {
                    msg: APP_DIALOG,
                    wparam: 0,
                    lparam: 0,
                },
            ))
        }));
    }

    /// `[tagging] when_unwritable = "ask"` (Faz 47): whether the tag edits of
    /// files that cannot be tagged are kept in the library instead.
    fn ask_external(&self, items: Vec<crate::app::controller::Unwritable>) {
        let n = items.len();
        let name = items
            .first()
            .map(|(p, _, _)| p.rsplit(['\\', '/']).next().unwrap_or(p).to_string())
            .unwrap_or_default();
        let text = if n == 1 {
            t!("external.ask_one", name = name)
        } else {
            t!("external.ask_many", count = n)
        };
        self.run_dialog(move |owner| {
            let store = dialogs::ask(Some(owner), t!("app.name"), &text);
            Some(DialogResult::External { items, store })
        });
    }

    fn dialog_done(&mut self) {
        while let Ok(r) = self.dialog_rx.try_recv() {
            match r {
                DialogResult::External { items, store } => {
                    if store {
                        self.ctl.store_external(items);
                    } else {
                        self.ctl.external_declined(&items);
                    }
                }
                DialogResult::Load(paths, mode) => self.loader.load(paths, mode),
                DialogResult::Playlists(paths) => {
                    for p in paths {
                        self.loader.load(vec![p], AddMode::NewTab);
                    }
                }
                DialogResult::Export { id, path, filter } => {
                    if let Err(e) = self.ctl.export_playlist(id, &path, filter) {
                        self.ctl.message(t!("main.save_playlist_failed", error = e));
                    }
                }
                DialogResult::LibraryFolder(dir) => {
                    if let Some(lib) = &self.library {
                        lib.add_folder(&dir);
                    }
                }
                DialogResult::ConvertFolder(dir) => {
                    if let Some(w) = self.convert_dlg.as_mut() {
                        w.set_folder(&dir);
                    }
                }
                DialogResult::RipFolder(dir) => self.rip_folder(&dir),
                DialogResult::OrganizeFolder(dir) => {
                    if let Some(w) = self.organize_dlg.as_mut() {
                        w.set_folder(&dir);
                    }
                }
                DialogResult::ConvolverFile(path) => {
                    // The convolver joins the chain switched on; the file is
                    // read again even when it is the same one.
                    let d = &mut self.settings.dsp;
                    d.convolver_file = path.to_string_lossy().into_owned();
                    d.switch(Effect::Convolver, true);
                    self.ir = None;
                    self.ir_loading = None;
                    self.settings_dirty = true;
                    self.push_dsp();
                    self.sync_dsp_windows(None);
                }
                DialogResult::IrLoaded { seq, path, result } => self.ir_loaded(seq, path, result),
                DialogResult::PeqImported { name, bytes } => {
                    let mut out = Vec::new();
                    let from = self.peq_dlg.as_mut().map(|w| {
                        match &bytes {
                            Ok(b) => w.imported(&name, b, &mut out),
                            Err(e) => w.import_failed(&name, e),
                        }
                        w.win()
                    });
                    if let Some(from) = from {
                        for a in out {
                            self.dialog_action(from, a);
                        }
                    }
                }
                DialogResult::PeqExported { path, result } => {
                    if let Some(w) = self.peq_dlg.as_mut() {
                        match result {
                            Ok(()) => w.exported(&path),
                            Err(e) => w.export_failed(&path, &e),
                        }
                    }
                }
                DialogResult::SaveCover { path, data } => {
                    if let Err(e) = std::fs::write(&path, &data) {
                        self.ctl.message(t!("main.save_cover_failed", error = e));
                    }
                }
                DialogResult::Failed(text) => self.ctl.message(text),
                DialogResult::Prefs(r) => self.prefs_done(r),
                DialogResult::Backup(d) => self.backup_done(d),
                DialogResult::Vst3(e) => self.vst3_event(e),
            }
        }
    }

    fn apply(&mut self) {
        self.sync_lyrics_window();
        self.sync_mini_player();
        // Vinyl restoration: the mains frequency auto detection found.
        if let Some(w) = &mut self.vinyl_dlg {
            w.poll();
        }
        // Preferences › Output: the ASIO driver's buffer and latency as it runs.
        if let Some(w) = &mut self.prefs {
            w.set_asio_status(crate::audio::asio::status());
        }
        if let Some(p) = &mut self.presence {
            p.update(&self.ctl.m);
        }
        self.sync_display_awake();
        // The visualization timer runs only while the window is on screen.
        self.ctl
            .set_window_shown(self.main.is_visible() && !self.main.is_minimized());
        let fx: Effects = self.ctl.take_effects();
        if fx.relayout {
            self.update_grip();
            self.sync_search();
        }
        self.refresh_waveform();
        self.refresh_chapters();
        if fx.art {
            self.refresh_art();
            if let Some((r, _)) = self.ctl.f.art() {
                self.main.invalidate_rect(r);
            }
            if self.ctl.f.a.is_none() {
                if let Some(r) = self.ctl.f.playlist_pane() {
                    self.main.invalidate_rect(r);
                }
            }
        }
        // The playlist manager's and the filter panel's boxes first: giving one
        // up must not take the focus back from another box taking it in the
        // same event.
        match fx.plman_search_focus {
            Some(true) => {
                self.sync_search();
                if let Some(e) = &self.plman_edit {
                    e.focus();
                }
            }
            Some(false) if self.manager_search_has_focus() => self.main.focus(),
            _ => {}
        }
        match fx.filter_search_focus {
            Some(true) => {
                self.sync_search();
                if let Some(e) = &self.filter_edit {
                    e.focus();
                }
            }
            Some(false) if self.filter_search_has_focus() => self.main.focus(),
            _ => {}
        }
        match fx.search_focus {
            Some(true) => {
                self.sync_search();
                if let Some(e) = &self.search_edit {
                    e.focus();
                }
            }
            Some(false) if self.search_has_focus() => self.main.focus(),
            _ => {}
        }
        if fx.title {
            self.update_title();
        }
        self.sync_tray_tip();
        if fx.redraw_all {
            self.main.invalidate();
        } else {
            for r in &fx.dirty {
                self.main.invalidate_rect(*r);
            }
        }
        match fx.capture {
            Some(true) if !self.main.has_capture() => self.main.set_capture(),
            Some(false) if self.main.has_capture() => WindowId::release_capture(),
            _ => {}
        }
        if let Some(c) = fx.cursor {
            self.main.set_cursor(c);
        }
        for (id, t) in &fx.timers {
            match t {
                Some(ms) => self.main.set_timer(*id, *ms),
                None => self.main.kill_timer(*id),
            }
        }
        if fx.menus {
            self.sync_popups();
        }
        if let Some(t) = fx.tooltip {
            self.set_tooltip(t);
        }
        for cmd in fx.platform {
            self.platform(cmd);
        }
        for (paths, mode) in fx.load {
            self.loader.load(paths, mode);
        }
        if !fx.refresh.is_empty() {
            self.loader.refresh(fx.refresh);
        }
        if let Some((playlist, tracks)) = fx.dead_check {
            self.loader.check_dead(playlist, tracks);
        }
        if fx.save_state {
            self.save_state();
            self.save_settings();
        }
        if fx.save_positions {
            self.save_positions();
        }
        if let Some(t) = &self.tagger {
            for batch in fx.tag_writes {
                t.write(batch);
            }
            for (op, paths, known) in fx.quick_plans {
                t.plan_quick(op, paths, known);
            }
        }
        if !fx.ask_external.is_empty() {
            self.ask_external(fx.ask_external);
        }
        if let Some(lib) = &self.library {
            // Before the fresh tags: their rows are stored with these applied.
            lib.set_external(fx.external);
            lib.tags_written(fx.tagged);
            for (key, when) in fx.played {
                lib.record_play(key, when);
            }
            for listen in fx.listened {
                lib.record_listen(listen);
            }
            for (keys, rating) in fx.rated {
                lib.set_rating(keys, rating);
            }
            lib.import_tag_stats(fx.import_tag_stats);
            if let Some(seed) = fx.artist_radio {
                self.build_artist_radio(seed);
            }
            if !fx.stats_wanted.is_empty() {
                lib.request_stats(fx.stats_wanted);
            }
            for (id, query, sort) in fx.auto_refresh {
                lib.autoplaylist(id, &query, &sort);
            }
            if let Some(view) = fx.tree_wanted {
                lib.tree(view);
            }
            if let Some((seq, pick)) = fx.tree_tracks {
                lib.tree_tracks(seq, pick);
            }
            if let Some(q) = fx.filter_query {
                lib.facets(q.seq, q.levels, q.search, q.tracks);
            }
            if let Some(q) = fx.grid_query {
                lib.albums(q.seq, q.levels, q.search);
            }
            if let Some((seq, keys)) = fx.grid_tracks {
                lib.album_tracks(seq, keys);
            }
        }
        self.forward_scrobbles(fx.scrobble);
        // Before any nested `apply` below: the events keep their order.
        let plugin_message = self.deliver_plugins(fx.plugins);
        if let Some(c) = fx.clipboard {
            if let Err(e) = clipboard::set(self.main, &c.files, &c.text, Some(&c.private)) {
                log_error!("clipboard: {e}");
            }
        }
        if let Some(text) = fx.clipboard_text {
            if let Err(e) = clipboard::set(self.main, &[], &text, None) {
                log_error!("clipboard: {e}");
            }
        }
        if fx.lyrics_window {
            if let Some(w) = &self.lyrics_win {
                w.win().invalidate();
            }
        }
        let demo = self.lyrics_jobs(fx.lyrics);
        match fx.inline_edit {
            Some(InlineEdit::Show { rect, text }) => self.show_rename(rect, &text),
            Some(InlineEdit::Hide) => {
                if let Some(e) = &self.rename_edit {
                    let had_focus = e.has_focus();
                    e.show(false);
                    if had_focus {
                        self.main.focus();
                    }
                }
            }
            None => {}
        }
        if let Some(reason) = fx.device_error {
            self.device_failed(reason);
        }
        if let Some(svc) = &self.radio_svc {
            let now = crate::sys::time::unix_now();
            // A station from the Radio browser or the tree carries its uuid; any
            // other stream start is looked up by URL (never both: one click).
            match (fx.radio_played, fx.stream_started) {
                (Some(s), _) => svc.played(s, now),
                (None, Some(url)) => svc.played_url(url, now),
                (None, None) => {}
            }
        }
        if let Some(text) = fx.alert {
            let owner = self.main;
            window::defer(Box::new(move || {
                window::message_box(
                    Some(owner),
                    t!("app.name"),
                    &text,
                    window::MessageKind::Error,
                );
                None
            }));
        }
        // Group headers scrolled into view need their thumbnails, the album
        // grid's tiles their covers.
        self.request_thumbs();
        self.request_grid_covers();
        // The media flyout / media keys and the taskbar button follow playback.
        let want = self.art_want.as_ref().map(|(r, _)| r.path.as_path());
        self.shell.sync(&self.gfx, &self.ctl, want);
        // The mini player follows playback and the cover.
        if let Some(w) = &mut self.mini {
            w.update(&self.ctl.m, self.ctl.u.art.as_ref());
        }
        // Display › Formatting previews the playing (or selected) track.
        if let Some(w) = &mut self.prefs {
            w.set_format_sample(&self.ctl.m);
        }
        if !demo.is_empty() {
            for (seq, key, res) in demo {
                self.ctl.lyrics_shown(seq, &key, &res, 0);
            }
            self.apply();
        }
        if plugin_message {
            self.apply();
        }
    }

    // ----- lyrics (§13) -------------------------------------------------------

    /// Hands lyrics work to the lyrics thread. Without one (demo fixture) the
    /// lookups are answered at once from Ek B; those answers are returned.
    fn lyrics_jobs(
        &mut self,
        jobs: Vec<crate::app::controller::LyricsJob>,
    ) -> Vec<(u64, String, crate::lyrics::resolve::Resolution)> {
        use crate::app::controller::LyricsJob;
        use crate::lyrics::resolve::Options;
        let mut demo = Vec::new();
        let now = crate::sys::time::unix_now();
        for job in jobs {
            let Some(l) = &self.lyrics else {
                if let LyricsJob::Show { seq, query, .. } = job {
                    demo.push((seq, query.key(), self.demo_lyrics(&query)));
                }
                continue;
            };
            let mut opts = Options::from_settings(&self.settings.lyrics, now);
            match job {
                LyricsJob::Show {
                    seq,
                    query,
                    online,
                    refresh,
                } => {
                    opts.online &= online && self.http.is_some();
                    opts.refresh = refresh;
                    l.show(seq, query, opts);
                }
                LyricsJob::Prefetch { query } => {
                    opts.online &= self.http.is_some();
                    l.prefetch(query, opts);
                }
                LyricsJob::Offset { key, offset_ms } => l.set_offset(key, offset_ms),
            }
        }
        demo
    }

    /// The demo fixture's lyrics (Ek B) for a lookup.
    fn demo_lyrics(&self, q: &crate::lyrics::resolve::Query) -> crate::lyrics::resolve::Resolution {
        use crate::lyrics::resolve::{Found, Outcome, Resolution, Source};
        let text = self
            .ctl
            .m
            .store
            .iter()
            .find(|t| t.title == q.title && t.artist == q.artist)
            .and_then(|t| crate::app::fixture::demo_lyrics(t));
        let outcome = match text {
            Some(text) => {
                let lyrics = crate::lyrics::lrc::parse(text);
                Outcome::Found(Found {
                    source: Source::LrcFile,
                    synced: lyrics.synced,
                    lyrics,
                    text: text.to_string(),
                    path: None,
                })
            }
            None => Outcome::NotFound,
        };
        Resolution {
            outcome,
            retry_after_s: None,
            error: None,
        }
    }

    fn lyrics_events(&mut self) {
        let events = match &self.lyrics {
            Some(l) => l.take(),
            None => return,
        };
        for e in events {
            match e {
                LyricsEvent::Shown {
                    seq,
                    key,
                    resolution,
                    offset_ms,
                } => self.ctl.lyrics_shown(seq, &key, &resolution, offset_ms),
                LyricsEvent::Searched { seq, result } => self.lyrics_searched(seq, result),
                LyricsEvent::Remembered { key, outcome, .. } => match outcome {
                    Ok(o) => self.ctl.lyrics_remembered(&key, &o),
                    Err(e) => self.ctl.message(t!("main.store_lyrics_failed", error = e)),
                },
            }
        }
        self.apply();
    }

    /// LRCLIB results of the search dialog's query `seq`.
    fn lyrics_searched(
        &mut self,
        seq: u64,
        result: Result<Vec<crate::lyrics::lrclib::LrclibRecord>, String>,
    ) {
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        if let Some(w) = self.lyrics_search.as_mut() {
            w.set_results(&env, seq, result);
        }
    }

    /// Library › Lyrics › Search lyrics… for the lyrics panel's track.
    fn open_lyrics_search(&mut self) {
        let Some(q) = self.ctl.lyrics_query().cloned() else {
            return;
        };
        if let Some(w) = self.lyrics_search.take() {
            if self.search_target.as_ref() == Some(&q) {
                w.activate();
                self.lyrics_search = Some(w);
                return;
            }
            w.win().destroy();
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let init = SearchInit {
            artist: q.artist.clone(),
            title: q.title.clone(),
            album: q.album.clone(),
            duration_ms: q.duration_ms,
        };
        self.lyrics_search = LyricsSearchDialog::open(self.main, &env, init);
        self.search_target = Some(q);
    }

    /// Playback › Equalizer… (Ctrl+E): the window with the user presets from `eq\`;
    /// an open one comes to the front.
    fn open_equalizer(&mut self) {
        if let Some(w) = &self.equalizer {
            w.activate();
            return;
        }
        let presets = match &self.paths {
            Some(p) => {
                let loaded = crate::config::eq_presets::load(&p.eq_dir());
                for problem in &loaded.problems {
                    log_error!("equalizer preset: {problem}");
                }
                if let Some(problem) = loaded.problems.first() {
                    self.ctl
                        .message(t!("main.eq_preset_skipped", problem = problem));
                }
                loaded.presets
            }
            None => Vec::new(),
        };
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let state = EqState::from(&self.settings.dsp);
        self.equalizer = EqualizerDialog::open(self.main, &env, state, presets);
        self.apply();
    }

    /// Playback › Parametric EQ… (Faz 26): opens the window, or brings it to the
    /// front. AutoEQ downloads use the shared HTTP client; the index is cached in
    /// the cache folder.
    fn open_parametric_eq(&mut self) {
        if let Some(w) = &self.peq_dlg {
            w.activate();
            return;
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let state = PeqState::from(&self.settings.dsp);
        let cache = self.paths.as_ref().map(|p| p.autoeq_cache_dir());
        self.peq_dlg = PeqDialog::open(self.main, &env, state, self.http.clone(), cache);
        self.apply();
    }

    /// Playback › Headphone crossfeed: on / off, at once and kept (Faz 26). On
    /// puts it back into the DSP chain when it was removed (Faz 33).
    fn toggle_crossfeed(&mut self) {
        let d = &mut self.settings.dsp;
        let on = d.is_on(Effect::Crossfeed);
        d.switch(Effect::Crossfeed, !on);
        self.push_dsp();
        self.save_settings_now();
        self.sync_dsp_windows(None);
    }

    /// Playback › DSP Manager… (Faz 33): opens the window, or brings it to the
    /// front.
    fn open_dsp_manager(&mut self) {
        if let Some(w) = &self.dsp_dlg {
            w.activate();
            return;
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let state = self.dsp_state();
        let info = self.ir_info();
        self.dsp_dlg = DspManager::open(self.main, &env, state, info);
        self.apply();
    }

    /// DSP Manager › Configure… on click or hum removal (Faz 48): opens the Vinyl
    /// restoration window at `section`, or brings it to the front there.
    fn open_restoration(&mut self, section: Section) {
        if let Some(w) = &mut self.vinyl_dlg {
            w.show_section(section);
            w.activate();
            return;
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let state = RestorationState::from_settings(&self.settings.dsp);
        self.vinyl_dlg = RestorationDialog::open(self.main, &env, state, section);
        self.apply();
    }

    /// Library › Radio browser… (Ctrl+R): opens the window, or brings it to the
    /// front.
    fn open_radio(&mut self) {
        if let Some(w) = &self.radio {
            w.activate();
            return;
        }
        if self.closing {
            return;
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        self.radio = RadioBrowser::open(self.main, &env);
        let mut out = Vec::new();
        let Some(from) = self.radio.as_mut().map(|w| {
            w.start(&mut out);
            w.win()
        }) else {
            return;
        };
        for a in out {
            self.dialog_action(from, a);
        }
        self.apply();
    }

    /// Radio browser requests (README §14.2): searches, lists and favourites go to
    /// the radio service (answers in [`Gui::radio_events`]); stations go to the
    /// playlists.
    fn radio_action(&mut self, a: Action) {
        use super::dialogs::RadioList;
        use super::radio::ListKind;
        match a {
            Action::RadioLists => {
                if let Some(svc) = &self.radio_svc {
                    svc.lists();
                }
                let favs = self.ctl.radio_favs.iter().map(|s| s.uuid.clone()).collect();
                if let Some(w) = self.radio.as_mut() {
                    w.set_favorites(favs);
                }
            }
            Action::RadioSearch { seq, params } => match &self.radio_svc {
                Some(svc) => svc.search(seq, params),
                None => self.radio_failed(seq),
            },
            Action::RadioList { seq, list } => {
                let kind = match list {
                    RadioList::Favorites => ListKind::Favorites,
                    RadioList::TopClicks => ListKind::TopClicks,
                    RadioList::TopVotes => ListKind::TopVotes,
                    RadioList::Recent => ListKind::Recent,
                };
                match &self.radio_svc {
                    Some(svc) => svc.list(seq, kind),
                    None => self.radio_failed(seq),
                }
            }
            Action::RadioPlay(s) => {
                self.ctl.play_station(&self.gfx, &s);
            }
            Action::RadioAdd(s) => self.ctl.add_station(&self.gfx, &s),
            Action::RadioFavorite(s, on) => {
                if let Some(svc) = &self.radio_svc {
                    svc.set_favorite(s, on, crate::sys::time::unix_now());
                }
            }
            Action::RadioHomepage(url) => {
                // From the message loop, not inside this handler (ShellExecute
                // may pump messages and start a browser).
                self.run_dialog(move |_| {
                    let url = url.trim();
                    let e = crate::sys::shell::open_url(url).err()?;
                    log_error!("open homepage {url}: {e}");
                    Some(DialogResult::Failed(t!("main.homepage_failed").into()))
                });
            }
            Action::RadioCopyUrl(url) => {
                if let Err(e) = clipboard::set(self.main, &[], &url, None) {
                    log_error!("clipboard: {e}");
                    self.ctl.message(t!("main.clipboard_failed"));
                }
            }
            _ => {}
        }
    }

    /// No radio service (it failed to start): the window shows why.
    fn radio_failed(&mut self, seq: u64) {
        if let Some(w) = self.radio.as_mut() {
            w.set_results(seq, Err(t!("radio.no_connection").to_string()));
        }
    }

    /// Equalizer › Save preset…: written to `eq\<name>.toml`; the window then lists
    /// and selects it.
    fn save_eq_preset(&mut self, p: crate::audio::dsp::eq::Preset) {
        let Some(paths) = &self.paths else {
            return;
        };
        match crate::config::eq_presets::save(&paths.eq_dir(), &p) {
            Ok(_) => {
                let mut out = Vec::new();
                let from = self.equalizer.as_mut().map(|w| {
                    w.preset_saved(p, &mut out);
                    w.win()
                });
                if let Some(from) = from {
                    for a in out {
                        self.dialog_action(from, a);
                    }
                }
            }
            Err(reason) => self
                .ctl
                .message(t!("main.save_preset_failed", reason = reason)),
        }
    }

    /// Library › Lyrics › Edit lyrics…: the panel's lyrics (LRC when synced).
    fn open_lyrics_editor(&mut self) {
        let Some(q) = self.ctl.lyrics_query().cloned() else {
            return;
        };
        if let Some(w) = self.lyrics_editor.take() {
            if self.editor_target.as_ref() == Some(&q) {
                w.activate();
                self.lyrics_editor = Some(w);
                return;
            }
            w.win().destroy();
        }
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        let text = match self.ctl.u.lyrics.content {
            crate::ui::lyrics::Content::Text => self.ctl.u.lyrics.text.clone(),
            _ => String::new(),
        };
        self.lyrics_editor = LyricsEditorDialog::open(self.main, &env, &text);
        self.editor_target = Some(q);
    }

    /// Edit lyrics › Save: lyrics read from the tags are written back into them,
    /// lyrics read from a file rewrite that file, and anything else becomes the
    /// `.lrc` next to the audio file (else in the global lyrics folder). The
    /// panel shows the new text at once.
    fn save_edited_lyrics(&mut self, text: String) {
        use crate::lyrics::resolve::Source;
        let Some(q) = self.editor_target.clone() else {
            return;
        };
        let key = q.key();
        let (source, file) = if self.ctl.u.lyrics.key == key {
            (
                self.ctl.u.lyrics.source,
                self.ctl.u.lyrics.source_path.clone(),
            )
        } else {
            (None, None)
        };
        if let (Some(Source::Embedded), Some(path)) = (source, &q.path) {
            let path = path.to_string_lossy().into_owned();
            let batch = vec![(
                path,
                vec![crate::tags::write::Edit::Lyrics { text: text.clone() }],
            )];
            self.ctl.write_tags(batch);
            self.ctl
                .lyrics_edited(&key, &text, Source::Embedded, q.path.clone());
            return;
        }
        let saved = match (source, file) {
            (Some(s @ (Source::LrcFile | Source::TxtFile | Source::GlobalFolder)), Some(f)) => {
                crate::lyrics::local::save_text(&f, &text).map(|()| (s, f))
            }
            _ => {
                let folder = self.settings.lyrics.global_folder.trim().to_string();
                let global = (!folder.is_empty()).then(|| std::path::PathBuf::from(folder));
                crate::lyrics::local::save_lrc(
                    q.path.as_deref(),
                    &q.artist,
                    &q.title,
                    &text,
                    global.as_deref(),
                )
                .map(|f| {
                    let beside = q
                        .path
                        .as_ref()
                        .is_some_and(|a| a.with_extension("lrc") == f);
                    (
                        if beside {
                            Source::LrcFile
                        } else {
                            Source::GlobalFolder
                        },
                        f,
                    )
                })
            }
        };
        match saved {
            Ok((source, path)) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.ctl.lyrics_edited(&key, &text, source, Some(path));
                self.ctl.message(t!("main.lyrics_saved", name = name));
            }
            Err(e) => self.ctl.message(t!("main.save_lyrics_failed", error = e)),
        }
    }

    /// Opens / closes the Lyrics window (layout A, a custom layout without a
    /// lyrics panel) to match View › Lyrics.
    fn sync_lyrics_window(&mut self) {
        if self.closing {
            return;
        }
        let want = self.ctl.u.lyrics_in_window() && self.ctl.env.lyrics_visible;
        match (want, self.lyrics_win.is_some()) {
            (true, false) => match LyricsWindow::open(
                self.main,
                &self.ctl.u.t,
                self.lyrics_rect
                    .as_ref()
                    .unwrap_or(&self.state.lyrics_window),
            ) {
                Some(w) => {
                    let view = w.view();
                    self.lyrics_win = Some(w);
                    self.ctl.set_lyrics_window(Some(view));
                }
                None => self.ctl.env.lyrics_visible = false,
            },
            (false, true) => {
                if let Some(p) = self.lyrics_win.as_ref().and_then(|w| w.placement()) {
                    self.lyrics_rect = Some(p);
                }
                if let Some(w) = self.lyrics_win.take() {
                    w.close();
                }
                self.ctl.set_lyrics_window(None);
            }
            _ => {}
        }
    }

    /// Events of the Lyrics window: drawing, size, wheel, clicks, its menu.
    fn lyrics_window_event(&mut self, ev: Event) -> Option<isize> {
        let w = self.lyrics_win.as_mut()?;
        match ev {
            Event::Paint => {
                let scale = self.ctl.u.scale;
                w.paint(
                    &self.gfx,
                    self.software,
                    &self.ctl.u.t,
                    scale,
                    &self.ctl.u.lyrics,
                );
                Some(0)
            }
            Event::Size {
                w: cw,
                h: ch,
                minimized,
                ..
            } => {
                if !minimized {
                    w.resized(cw, ch);
                    let view = w.view();
                    self.lyrics_rect = w.placement().or(self.lyrics_rect);
                    self.ctl.set_lyrics_window(Some(view));
                }
                None
            }
            Event::Moved => {
                self.lyrics_rect = w.placement().or(self.lyrics_rect);
                None
            }
            Event::DpiChanged { .. } => {
                w.dpi_changed();
                let view = w.view();
                self.ctl.set_lyrics_window(Some(view));
                None
            }
            Event::Wheel { delta, .. } => {
                self.ctl.lyrics_wheel(delta);
                Some(0)
            }
            Event::MouseDown {
                button: window::MouseButton::Left,
                y,
                ..
            } => {
                let view = w.view();
                if let Some(i) = self.ctl.u.lyrics.line_at(y - view.y, self.ctl.u.scale) {
                    self.ctl.lyrics_click(i);
                }
                Some(0)
            }
            Event::MouseUp {
                button: window::MouseButton::Right,
                x,
                y,
                ..
            } => {
                let (sx, sy) = w.win().client_to_screen(x, y);
                let (mx, my) = self.main.screen_to_client(sx, sy);
                self.ctl.open_lyrics_menu(&self.gfx, mx, my);
                Some(0)
            }
            Event::Close => {
                // Closing the window turns View › Lyrics off.
                self.ctl.env.lyrics_visible = false;
                self.save_state();
                Some(0)
            }
            Event::Destroy => {
                self.lyrics_win = None;
                self.ctl.set_lyrics_window(None);
                None
            }
            _ => None,
        }
    }

    /// Keep the display on while playing (Faz 43): the request follows the
    /// setting and the playback status; closing gives it back.
    fn sync_display_awake(&mut self) {
        let on = self.settings.playback.keep_display_awake;
        let want = !self.closing && crate::app::playmodes::wants_display(on, &self.ctl.m);
        self.display.sync(want);
    }

    /// Opens or closes the mini player to match View › Mini player.
    fn sync_mini_player(&mut self) {
        if self.closing {
            return;
        }
        match (self.ctl.u.mini_player, self.mini.is_some()) {
            (true, false) => {
                let saved = self.mini_rect.unwrap_or(self.state.mini_player);
                match MiniPlayer::open(&self.ctl.u.t, &saved, self.main.window_rect()) {
                    Some(w) => self.mini = Some(w),
                    None => self.ctl.u.mini_player = false,
                }
            }
            (false, true) => {
                if let Some(w) = self.mini.take() {
                    self.mini_rect = w.placement().or(self.mini_rect);
                    w.close();
                }
            }
            _ => {}
        }
    }

    /// Events of the mini player: drawing, size, its buttons and seek bar,
    /// playback shortcuts.
    fn mini_player_event(&mut self, ev: Event) -> Option<isize> {
        let w = self.mini.as_mut()?;
        match ev {
            Event::Paint => {
                w.paint(
                    &self.gfx,
                    self.software,
                    &self.ctl.u.t,
                    self.ctl.u.art.as_ref(),
                );
                Some(0)
            }
            Event::Size {
                w: cw,
                h: ch,
                minimized,
                ..
            } => {
                if !minimized {
                    w.resized(cw, ch);
                    self.mini_rect = w.placement().or(self.mini_rect);
                }
                None
            }
            Event::Moved => {
                self.mini_rect = w.placement().or(self.mini_rect);
                None
            }
            Event::DpiChanged { .. } => {
                w.dpi_changed();
                None
            }
            Event::MouseMove { x, y, .. } => {
                w.mouse_move(x, y);
                Some(0)
            }
            Event::MouseLeave => {
                w.mouse_leave();
                Some(0)
            }
            Event::MouseDown {
                button: window::MouseButton::Left,
                x,
                y,
                double,
                ..
            } => {
                // A double click on the cover brings the main window back
                // (restored, in front), as the tray icon does.
                if w.mouse_down(x, y) == Some(Part::Cover) && double {
                    self.show_from_tray();
                }
                Some(0)
            }
            Event::MouseUp {
                button: window::MouseButton::Left,
                x,
                y,
                ..
            } => {
                match w.mouse_up(x, y) {
                    Some(Click::Command(cmd)) => self.ctl.exec(&self.gfx, cmd),
                    Some(Click::Seek(ms)) => {
                        crate::app::shell_media::seek_to(&mut self.ctl, ms);
                    }
                    None => {}
                }
                Some(0)
            }
            Event::CaptureLost => {
                w.capture_lost();
                None
            }
            Event::KeyDown { vk, mods, .. } => {
                let cmd = mini_player::key_command(&self.ctl.keys, vk, mods)?;
                self.ctl.exec(&self.gfx, cmd);
                Some(0)
            }
            Event::Close => {
                // Closing the window turns View › Mini player off.
                self.ctl.u.mini_player = false;
                self.save_state();
                Some(0)
            }
            Event::Destroy => {
                self.mini = None;
                None
            }
            _ => None,
        }
    }

    /// Update check results (§16): the status bar notice, and the answer to
    /// Help › Check for updates….
    fn update_events(&mut self) {
        let Some(u) = &mut self.updater else {
            return;
        };
        for done in u.take(crate::sys::time::unix_now()) {
            self.ctl.set_update_notice(&self.gfx, done.notice);
            if let Some(report) = done.report {
                let owner = self.main;
                window::defer(Box::new(move || {
                    report.show(owner);
                    None
                }));
            }
        }
        self.save_state();
    }

    /// Library › Lyrics › Save as .lrc (§13.4): next to the audio file, else in
    /// the global lyrics folder.
    fn save_lrc(&mut self) {
        let Some(text) = self.ctl.lyrics_export() else {
            return;
        };
        let Some(q) = self.ctl.lyrics_query().cloned() else {
            return;
        };
        let folder = self.settings.lyrics.global_folder.trim().to_string();
        let global = (!folder.is_empty()).then(|| std::path::PathBuf::from(folder));
        match crate::lyrics::local::save_lrc(
            q.path.as_deref(),
            &q.artist,
            &q.title,
            &text,
            global.as_deref(),
        ) {
            Ok(path) => {
                self.ctl.lyrics_offset_saved();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.ctl.message(t!("main.lyrics_saved", name = name));
            }
            Err(e) => self.ctl.message(t!("main.save_lyrics_failed", error = e)),
        }
    }

    /// Library › Lyrics › Embed in tags (§13.4) through the tag writer (held
    /// back while the file plays).
    fn embed_lyrics(&mut self) {
        let Some(text) = self.ctl.lyrics_export() else {
            return;
        };
        let Some(path) = self.ctl.lyrics_query().and_then(|q| q.path.clone()) else {
            return;
        };
        let path = path.to_string_lossy().into_owned();
        let batch = vec![(path, vec![crate::tags::write::Edit::Lyrics { text }])];
        self.ctl.lyrics_offset_saved();
        self.ctl.write_tags(batch);
    }

    /// Writes `state.toml` (window placement + view + resume point) if it changed.
    fn save_state(&mut self) {
        let Some(paths) = &self.paths else {
            return;
        };
        let mut st = self.ctl.state_out(&self.state);
        let pl = self.main.placement();
        if pl.rect.w > 0 && pl.rect.h > 0 {
            st.window.set_rect(pl.rect, self.main.dpi());
        }
        st.window.maximized = pl.maximized;
        if let Some(p) = self.lyrics_win.as_ref().and_then(|w| w.placement()) {
            self.lyrics_rect = Some(p);
        }
        if let Some(p) = self.lyrics_rect {
            st.lyrics_window = p;
        }
        if let Some(p) = self.mini.as_ref().and_then(|w| w.placement()) {
            self.mini_rect = Some(p);
        }
        if let Some(p) = self.mini_rect {
            st.mini_player = p;
        }
        if let Some(u) = &self.updater {
            st.update = u.state().clone();
        }
        if st != self.state {
            match st.save(&paths.state_file()) {
                Ok(()) => self.state = st,
                Err(e) => log_error!("saving state: {e}"),
            }
        }
    }

    /// Writes `config.toml` if a setting changed in the window.
    fn save_settings(&mut self) {
        let Some(paths) = &self.paths else {
            return;
        };
        let s = self.ctl.settings_out(&self.settings);
        if s != self.settings || self.settings_dirty {
            match s.save(&paths.config_file()) {
                Ok(()) => {
                    self.config_written(&s);
                    self.settings = s;
                    self.settings_dirty = false;
                }
                Err(e) => log_error!("saving settings: {e}"),
            }
        }
        if let Some(p) = &mut self.presence {
            p.apply(&self.settings.discord);
        }
    }

    /// Exit: playlists (waiting for the writer), state and settings.
    fn save_all(&mut self) {
        let listens = self.ctl.end_listen_at_exit();
        if let Some(lib) = &self.library {
            for listen in listens {
                lib.record_listen(listen);
            }
        }
        self.ctl.save_playlists(true);
        self.save_state();
        self.save_settings();
        self.ctl.commit_resume();
        self.save_positions();
    }

    /// Writes the resume points of long tracks if they changed (Faz 24).
    fn save_positions(&mut self) {
        if let Some(paths) = &self.paths {
            if let Err(e) = self.ctl.positions.save(&paths.positions_file()) {
                log_error!("saving resume points: {e}");
            }
        }
    }

    fn show_rename(&mut self, rect: Rect, text: &str) {
        let t = &self.ctl.u.t;
        let font_px = (crate::ui::draw::BASE_PX * self.ctl.u.scale).round() as i32;
        // A single-line EDIT draws its text at the top: size it to one line and
        // centre it on the tab so the text stays where the label was.
        let line_h = ((font_px as f32 * 1.4).round() as i32 + 2).min(rect.h);
        let rect = Rect::new(rect.x, rect.y + (rect.h - line_h) / 2, rect.w, line_h);
        self.main.set_child_edit_colors(t.text, t.control_bg);
        if self.rename_edit.is_none() {
            match Edit::create(self.main, ID_RENAME, rect, false, font_px) {
                Ok(e) => {
                    e.set_limit(255);
                    self.rename_edit = Some(e);
                }
                Err(e) => {
                    log_error!("rename box: {e}");
                    return;
                }
            }
        }
        let dark = t.dark;
        if let Some(e) = self.rename_edit.as_mut() {
            e.set_font_px(font_px);
            e.set_dark(dark);
            e.set_rect(rect);
            e.set_text(text);
            e.select_all();
            e.show(true);
            e.focus();
        }
    }

    fn rename_text(&self) -> Option<String> {
        self.rename_edit.as_ref().map(|e| e.text())
    }

    /// Command-line commands (§16): files are loaded in the background.
    fn run_commands(&mut self, commands: &[Command]) {
        let paths = |f: &[String]| f.iter().map(PathBuf::from).collect::<Vec<_>>();
        for c in commands {
            match c {
                Command::Open(f) => self.loader.load(paths(f), AddMode::Open),
                Command::Add(f) => self.loader.load(paths(f), AddMode::Add),
                Command::Enqueue(f) => self.loader.load(paths(f), AddMode::Enqueue),
                Command::Play => self.ctl.exec(&self.gfx, Cmd::Play),
                Command::Pause => self.ctl.exec(&self.gfx, Cmd::Pause),
                Command::PlayPause => self.ctl.exec(&self.gfx, Cmd::PlayPause),
                Command::Stop => self.ctl.exec(&self.gfx, Cmd::Stop),
                Command::Next => self.ctl.exec(&self.gfx, Cmd::Next),
                Command::Prev => self.ctl.exec(&self.gfx, Cmd::Previous),
                Command::OpenDialog => self.ctl.exec(&self.gfx, Cmd::Open),
            }
        }
        self.apply();
    }

    fn dialog_kind(&self, id: WindowId) -> Option<DialogKind> {
        if self.search.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Search)
        } else if self.auto_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Auto)
        } else if self.column_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Column)
        } else if self.layout_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Layout)
        } else if self.convert_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Convert)
        } else if self.cd.rip.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Rip)
        } else if self.cd.chooser.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::CdRelease)
        } else if self.health_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Health)
        } else if self.analysis_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Analysis)
        } else if self.rg_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::RgResults)
        } else if self.organize_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Organize)
        } else if self.stats_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Stats)
        } else if self.bulk_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::BulkTags)
        } else if self
            .bulk_dlg
            .as_ref()
            .is_some_and(|w| w.popup() == Some(id))
        {
            Some(DialogKind::BulkTagsPopup)
        } else if self.prefs.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Prefs)
        } else if self.prefs.as_ref().is_some_and(|w| w.popup() == Some(id)) {
            Some(DialogKind::PrefsPopup)
        } else if self.props.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Props)
        } else if self.props.as_ref().is_some_and(|w| w.popup() == Some(id)) {
            Some(DialogKind::PropsPopup)
        } else if self.format.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Format)
        } else if self.lyrics_win.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Lyrics)
        } else if self.mini.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::MiniPlayer)
        } else if self.lyrics_search.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::LyricsSearch)
        } else if self.lyrics_editor.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::LyricsEditor)
        } else if self.equalizer.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Eq)
        } else if self
            .equalizer
            .as_ref()
            .is_some_and(|w| w.popup() == Some(id))
        {
            Some(DialogKind::EqPopup)
        } else if self.peq_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Peq)
        } else if self.peq_dlg.as_ref().is_some_and(|w| w.popup() == Some(id)) {
            Some(DialogKind::PeqPopup)
        } else if self.dsp_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::DspManager)
        } else if self.dsp_dlg.as_ref().is_some_and(|w| w.popup() == Some(id)) {
            Some(DialogKind::DspPopup)
        } else if self.vinyl_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Vinyl)
        } else if self
            .vinyl_dlg
            .as_ref()
            .is_some_and(|w| w.popup() == Some(id))
        {
            Some(DialogKind::VinylPopup)
        } else if self.speed_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Speed)
        } else if self.vst3_params.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Vst3Params)
        } else if self.location_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Location)
        } else if self.restore_dlg.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Restore)
        } else if self.radio.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::Radio)
        } else if self.radio.as_ref().is_some_and(|w| w.popup() == Some(id)) {
            Some(DialogKind::RadioPopup)
        } else if self.about.as_ref().is_some_and(|w| w.win() == id) {
            Some(DialogKind::About)
        } else if self
            .about
            .as_ref()
            .is_some_and(|w| w.licenses_win() == Some(id))
        {
            Some(DialogKind::AboutLicenses)
        } else {
            None
        }
    }

    /// Events of dialog windows and popups.
    fn other_event(&mut self, id: WindowId, ev: Event) -> Option<isize> {
        let Some(which) = self.dialog_kind(id) else {
            if let Event::Paint = ev {
                if let Some(i) = self.popups.iter().position(|p| p.win == id) {
                    self.paint_popup(i);
                } else if self.tip.as_ref().is_some_and(|p| p.win == id) {
                    self.paint_tip();
                }
                return Some(0);
            }
            return None;
        };
        let env = dlg::Env {
            gfx: &self.gfx,
            t: &self.ctl.u.t,
            software: self.software,
        };
        if which == DialogKind::PropsPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.props.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::EqPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.equalizer.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::PeqPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.peq_dlg.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::DspPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.dsp_dlg.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::VinylPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.vinyl_dlg.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::PrefsPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.prefs.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::BulkTagsPopup {
            if let (Event::Paint, Some(w)) = (&ev, self.bulk_dlg.as_mut()) {
                w.paint_popup(&env);
                return Some(0);
            }
            return None;
        }
        if which == DialogKind::RadioPopup {
            return self.radio.as_mut().and_then(|w| w.popup_event(&env, ev));
        }
        if which == DialogKind::Lyrics {
            let r = self.lyrics_window_event(ev);
            self.apply();
            return r;
        }
        if which == DialogKind::MiniPlayer {
            let r = self.mini_player_event(ev);
            self.apply();
            return r;
        }
        if let Event::Destroy = ev {
            match which {
                DialogKind::Search => self.search = None,
                DialogKind::Auto => self.auto_dlg = None,
                DialogKind::Column => self.column_dlg = None,
                DialogKind::Layout => self.layout_dlg = None,
                // Dropping the window stops a running conversion.
                DialogKind::Convert => self.convert_dlg = None,
                // Dropping the window stops a running rip.
                DialogKind::Rip => self.cd.rip = None,
                DialogKind::CdRelease => self.cd.chooser = None,
                // Dropping the window stops a running file check.
                DialogKind::Health => self.health_dlg = None,
                // Closing the results discards them and stops the analysis.
                DialogKind::Analysis => {
                    self.analysis_dlg = None;
                    if self.bpmscan.take().is_some() {
                        self.ctl.set_progress(None);
                    }
                }
                // Closing the results stops a running scan.
                DialogKind::RgResults => {
                    self.rg_dlg = None;
                    if self.rgscan.take().is_some_and(|s| !s.finished()) {
                        self.ctl.set_progress(None);
                    }
                }
                // Dropping the window stops its worker thread.
                DialogKind::Stats => self.stats_dlg = None,
                // Dropping the window stops a run (its journal keeps the result
                // for the next start); a finished run's result is kept.
                DialogKind::Organize => {
                    if let Some(w) = self.organize_dlg.take() {
                        self.organize_closed(&w);
                    }
                }
                // The operations are kept for the next time (state.toml).
                DialogKind::BulkTags => {
                    if let Some(w) = self.bulk_dlg.take() {
                        self.ctl.bulk_ops = w.ops().to_vec();
                        self.save_state();
                    }
                }
                DialogKind::Prefs => {
                    self.prefs = None;
                    // Cancel: the appearance previewed goes (Faz 42).
                    self.restore_appearance();
                }
                DialogKind::Props => self.props = None,
                DialogKind::Format => self.format = None,
                DialogKind::LyricsSearch => self.lyrics_search = None,
                DialogKind::LyricsEditor => self.lyrics_editor = None,
                DialogKind::Eq => {
                    self.equalizer = None;
                    // Drag steps only touched the settings in memory.
                    self.save_settings();
                }
                // Dropping the window ends its AutoEQ thread; its changes only
                // touched the settings in memory.
                DialogKind::Peq => {
                    self.peq_dlg = None;
                    self.save_settings();
                }
                // Its changes only touched the settings in memory.
                DialogKind::DspManager => {
                    self.dsp_dlg = None;
                    self.save_settings();
                }
                // Its changes only touched the settings in memory.
                DialogKind::Vinyl => {
                    self.vinyl_dlg = None;
                    self.save_settings();
                }
                DialogKind::Speed => self.speed_dlg = None,
                DialogKind::Vst3Params => self.vst3_params_closed(),
                DialogKind::Location => self.location_dlg = None,
                DialogKind::Restore => self.restore_dlg = None,
                DialogKind::Radio => self.radio = None,
                DialogKind::About => self.about = None,
                DialogKind::AboutLicenses => {
                    if let Some(w) = &mut self.about {
                        w.licenses_closed();
                    }
                }
                DialogKind::PropsPopup
                | DialogKind::PrefsPopup
                | DialogKind::BulkTagsPopup
                | DialogKind::Lyrics
                | DialogKind::MiniPlayer
                | DialogKind::EqPopup
                | DialogKind::PeqPopup
                | DialogKind::DspPopup
                | DialogKind::VinylPopup
                | DialogKind::RadioPopup => {}
            }
            return None;
        }
        let mut out = Vec::new();
        let r = match which {
            DialogKind::Search => self
                .search
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Auto => self
                .auto_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Column => self
                .column_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Layout => self
                .layout_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Convert => self
                .convert_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Rip => self
                .cd
                .rip
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::CdRelease => self
                .cd
                .chooser
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Health => self
                .health_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Analysis => self
                .analysis_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::RgResults => self
                .rg_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Organize => self
                .organize_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Stats => self
                .stats_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::BulkTags => self
                .bulk_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Prefs => self
                .prefs
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Props => self
                .props
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Format => self
                .format
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::LyricsSearch => self
                .lyrics_search
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::LyricsEditor => self
                .lyrics_editor
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Eq => self
                .equalizer
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Peq => self
                .peq_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::DspManager => self
                .dsp_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Vinyl => self
                .vinyl_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Speed => self
                .speed_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Vst3Params => self
                .vst3_params
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Location => self
                .location_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Restore => self
                .restore_dlg
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::Radio => self
                .radio
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::About => self
                .about
                .as_mut()
                .and_then(|w| w.on_event(&env, ev, &mut out)),
            DialogKind::AboutLicenses => self
                .about
                .as_mut()
                .and_then(|w| w.licenses_event(&env, ev, &mut out)),
            DialogKind::PropsPopup
            | DialogKind::PrefsPopup
            | DialogKind::BulkTagsPopup
            | DialogKind::Lyrics
            | DialogKind::MiniPlayer
            | DialogKind::EqPopup
            | DialogKind::PeqPopup
            | DialogKind::DspPopup
            | DialogKind::VinylPopup
            | DialogKind::RadioPopup => None,
        };
        if !out.is_empty() {
            for a in out {
                self.dialog_action(id, a);
            }
            self.apply();
        }
        r
    }

    /// Carries out what a dialog asked for.
    fn dialog_action(&mut self, from: WindowId, a: Action) {
        match a {
            // Destroying an owned window activates its owner again.
            Action::Close => from.destroy(),
            Action::Restore(b, mode) => self.restore_chosen(*b, mode),
            Action::Search { seq, query } => {
                if let Some(lib) = &self.library {
                    lib.search(seq, &query, None);
                }
            }
            Action::Send(tracks, mode) => self.ctl.send_tracks(&self.gfx, tracks, mode),
            Action::SendAs(tracks, name) => {
                self.ctl.send_tracks_as(
                    &self.gfx,
                    tracks,
                    crate::app::controller::SendMode::New,
                    &name,
                );
            }
            Action::PlayTracks(tracks, start) => self.ctl.play_tracks(&self.gfx, tracks, start),
            Action::ShowInExplorer(path) => {
                window::defer(Box::new(move || {
                    if let Err(e) = shell::show_in_explorer(&path) {
                        log_error!("show in explorer: {e}");
                    }
                    None
                }));
            }
            Action::CreateAuto { name, query, sort } => {
                self.ctl
                    .create_autoplaylist(&self.gfx, &name, &query, &sort);
            }
            Action::EditAuto { id, query, sort } => {
                self.ctl.edit_autoplaylist(id, &query, &sort);
            }
            Action::SaveCustomColumn {
                id,
                name,
                template,
                align,
            } => {
                self.ctl.save_custom_column(id, &name, &template, align);
            }
            Action::ApplyLayout(spec) => self.ctl.apply_custom_layout(&self.gfx, spec),
            Action::ConvertBrowse => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("dialog.convert.browse_title");
                window::defer(Box::new(move || {
                    let dir = dialogs::pick_folder(Some(from), title).ok().flatten()?;
                    tx.send(DialogResult::ConvertFolder(dir)).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            a @ (Action::RipBrowse
            | Action::RipStart(_)
            | Action::CdReleases
            | Action::CdRelease { .. }) => self.cd_action(from, a),
            Action::ConvertSettings(settings) => {
                self.ctl.converter = settings;
                self.save_state();
            }
            Action::OrganizeBrowse => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("dialog.organize.browse_title");
                window::defer(Box::new(move || {
                    let dir = dialogs::pick_folder(Some(from), title).ok().flatten()?;
                    tx.send(DialogResult::OrganizeFolder(dir)).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            Action::OrganizeStart(settings) => {
                self.ctl.organizer = settings;
                self.save_state();
                let wait = self.library.as_ref().and_then(|l| l.pause_watch());
                let paused = wait.is_some();
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                let started = self
                    .organize_dlg
                    .as_mut()
                    .is_some_and(|w| w.begin(&env, wait));
                if paused && !started {
                    if let Some(lib) = &self.library {
                        lib.resume_watch();
                    }
                }
            }
            Action::OrganizeUndo => {
                let wait = self.library.as_ref().and_then(|l| l.pause_watch());
                let paused = wait.is_some();
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                let started = self
                    .organize_dlg
                    .as_mut()
                    .is_some_and(|w| w.begin_undo(&env, wait));
                if paused && !started {
                    if let Some(lib) = &self.library {
                        lib.resume_watch();
                    }
                }
            }
            Action::OpenFolder(path) => {
                // From the message loop: Explorer may take a moment to start.
                window::defer(Box::new(move || {
                    if let Err(e) = shell::open_folder(&path) {
                        log_error!("open folder: {e}");
                    }
                    None
                }));
            }
            Action::PickFolder => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("main.library_folder_title");
                window::defer(Box::new(move || {
                    let dir = dialogs::pick_folder(Some(from), title).ok().flatten()?;
                    tx.send(DialogResult::LibraryFolder(dir)).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            Action::RemoveFolder(p) => {
                if let Some(lib) = &self.library {
                    lib.remove_folder(&p);
                }
            }
            Action::Rescan => {
                if let Some(lib) = &self.library {
                    lib.rescan();
                }
            }
            Action::SetWatch(on) => {
                if let Some(lib) = &self.library {
                    lib.set_watch(on);
                }
            }
            Action::WriteTags(batch) => self.ctl.write_tags(batch),
            Action::StoreExternal(items) => self.ctl.unwritable(items),
            Action::AnalysisStop => {
                if self.rg_dlg.as_ref().is_some_and(|w| w.win() == from) {
                    if self.rgscan.take().is_some() {
                        self.ctl.set_progress(None);
                    }
                    if let Some(w) = self.rg_dlg.as_mut() {
                        w.stopped();
                    }
                } else {
                    if self.bpmscan.take().is_some() {
                        self.ctl.set_progress(None);
                    }
                    if let Some(w) = self.analysis_dlg.as_mut() {
                        w.stopped();
                    }
                }
            }
            Action::RgTruePeakTags(on) => {
                self.settings.playback.rg_true_peak_tags = on;
                self.settings_dirty = true;
                self.save_settings();
            }
            Action::OpenFormat(paths) => {
                if let Some(w) = self.format.take() {
                    w.win().destroy();
                }
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                self.format = FormatDialog::open(from, &env, paths, format_dlg::Target::Properties);
            }
            Action::FormatPattern(p) => {
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                if let Some(w) = self.props.as_mut() {
                    w.apply_pattern(&env, &p);
                }
            }
            Action::LyricsSearch { seq, query } => match &self.lyrics {
                Some(l) => l.search(seq, query),
                None => self.lyrics_searched(seq, Err(t!("main.lrclib_offline").to_string())),
            },
            Action::LyricsUse(record) => {
                if let (Some(l), Some(q)) = (&self.lyrics, self.search_target.clone()) {
                    self.lyrics_seq += 1;
                    l.remember(self.lyrics_seq, q, record, crate::sys::time::unix_now());
                }
            }
            Action::LyricsSave(text) => self.save_edited_lyrics(text),
            // The Equalizer window is not opened yet (wired with the engine).
            Action::EqChanged {
                enabled,
                preamp_db,
                bands_db,
                preset,
            } => {
                // Every drag step is heard at once; the file is written when the
                // window closes (or at exit). Enabled puts the equalizer back
                // into the DSP chain when it was removed (Faz 33).
                let d = &mut self.settings.dsp;
                let was_on = d.is_on(Effect::Equalizer);
                d.eq_enabled = enabled;
                d.eq_preamp_db = preamp_db;
                d.eq_bands_db = bands_db;
                d.eq_preset = preset;
                if enabled && !was_on {
                    d.switch(Effect::Equalizer, true);
                }
                self.settings_dirty = true;
                self.push_dsp();
                if enabled != was_on {
                    self.sync_dsp_windows(Some(from));
                }
            }
            Action::EqSavePreset(p) => self.save_eq_preset(p),
            Action::PeqChanged(state) => {
                // Heard at once; the file is written when the window closes (or
                // at exit), as with the equalizer.
                let d = &mut self.settings.dsp;
                let was = (d.is_on(Effect::ParametricEq), d.is_on(Effect::Crossfeed));
                d.set_peq(&state.peq);
                d.peq_profile = state.profile;
                d.set_crossfeed(&state.crossfeed);
                // Switching on puts the effect back into the DSP chain (Faz 33).
                if state.peq.enabled && !was.0 {
                    d.switch(Effect::ParametricEq, true);
                }
                if state.crossfeed.enabled && !was.1 {
                    d.switch(Effect::Crossfeed, true);
                }
                let now = (d.is_on(Effect::ParametricEq), d.is_on(Effect::Crossfeed));
                self.settings_dirty = true;
                self.push_dsp();
                if now != was {
                    self.sync_dsp_windows(Some(from));
                }
            }
            Action::DspChanged(state) => {
                // Heard at once; written when the window closes (or at exit).
                state.apply_to(&mut self.settings.dsp);
                self.settings_dirty = true;
                self.push_dsp();
                self.sync_dsp_windows(Some(from));
            }
            Action::RestorationChanged(state) => {
                // Heard at once; written when the window closes (or at exit).
                // Switching an effect on puts it back into the chain.
                let d = &mut self.settings.dsp;
                let was = (d.is_on(Effect::DeClick), d.is_on(Effect::DeHum));
                d.set_declick(&state.declick);
                d.set_dehum(&state.dehum);
                if state.declick.enabled && !was.0 {
                    d.switch(Effect::DeClick, true);
                }
                if state.dehum.enabled && !was.1 {
                    d.switch(Effect::DeHum, true);
                }
                self.settings_dirty = true;
                self.push_dsp();
                self.sync_dsp_windows(Some(from));
            }
            Action::DspConfigure(effect) => match effect {
                Effect::DeClick => self.open_restoration(Section::Clicks),
                Effect::DeHum => self.open_restoration(Section::Hum),
                Effect::Equalizer => self.open_equalizer(),
                // The crossfeed is set in the Parametric EQ window.
                Effect::ParametricEq | Effect::Crossfeed => self.open_parametric_eq(),
                // Its settings are in the DSP Manager itself.
                Effect::Convolver => {}
                // The plugin's editor, or the generic parameter window (Faz 38).
                Effect::Vst3(id) => self.configure_plugin(id),
            },
            Action::Vst3Param { id, param, value } => self.set_plugin_param(id, param, value),
            Action::ConvolverBrowse => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("dsp_manager.browse_title");
                let kind = t!("dsp_manager.browse_filter");
                let all = t!("main.filter_all");
                window::defer(Box::new(move || {
                    let filters = [(kind, "*.wav;*.flac;*.aif;*.aiff"), (all, "*.*")];
                    let path = match dialogs::open_files(Some(from), title, &filters, false) {
                        Ok(paths) => paths.into_iter().next()?,
                        Err(e) => {
                            log_error!("impulse response dialog: {e}");
                            return None;
                        }
                    };
                    tx.send(DialogResult::ConvolverFile(path)).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            Action::PeqImport => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("dialog.peq.import_title");
                let kind = t!("dialog.peq.filter_txt");
                let all = t!("main.filter_all");
                window::defer(Box::new(move || {
                    let filters = [(kind, "*.txt"), (all, "*.*")];
                    let path = match dialogs::open_files(Some(from), title, &filters, false) {
                        Ok(paths) => paths.into_iter().next()?,
                        Err(e) => {
                            log_error!("import dialog: {e}");
                            return None;
                        }
                    };
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let bytes = read_peq_file(&path);
                    tx.send(DialogResult::PeqImported { name, bytes }).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            Action::PeqExport { text, name } => {
                let tx = self.dialog_tx.clone();
                let main = self.main;
                let title = t!("dialog.peq.export_title");
                let kind = t!("dialog.peq.filter_txt");
                let all = t!("main.filter_all");
                window::defer(Box::new(move || {
                    let filters = [(kind, "*.txt"), (all, "*.*")];
                    let path = match dialogs::save_file(Some(from), title, &filters, &name, "txt") {
                        Ok(Some((path, _))) => path,
                        Ok(None) => return None,
                        Err(e) => {
                            log_error!("export dialog: {e}");
                            return None;
                        }
                    };
                    let result = std::fs::write(&path, text.as_bytes()).map_err(|e| e.to_string());
                    tx.send(DialogResult::PeqExported { path, result }).ok()?;
                    Some((
                        main,
                        Event::App {
                            msg: APP_DIALOG,
                            wparam: 0,
                            lparam: 0,
                        },
                    ))
                }));
            }
            Action::Speed(p) => self.ctl.exec(&self.gfx, Cmd::Speed(p)),
            Action::AddLocation(url) => self
                .loader
                .load(vec![std::path::PathBuf::from(url)], AddMode::Add),
            Action::RadioLists
            | Action::RadioSearch { .. }
            | Action::RadioList { .. }
            | Action::RadioPlay(_)
            | Action::RadioAdd(_)
            | Action::RadioFavorite(..)
            | Action::RadioHomepage(_)
            | Action::RadioCopyUrl(_) => self.radio_action(a),
            Action::Integrations(a) => self.integrations_action(a),
            Action::PrefsSave(v) => self.prefs_save(*v),
            Action::Prefs(c) => self.prefs_command(c),
        }
    }

    /// Results from the library threads.
    fn library_events(&mut self) {
        let events = match &self.library {
            Some(lib) => lib.take(),
            None => return,
        };
        for e in events {
            match e {
                LibEvent::Progress(p) => {
                    let text = (p.done < p.total).then(|| {
                        t!(
                            "main.scanning",
                            done = format_thousands(p.done as u64),
                            total = format_thousands(p.total as u64)
                        )
                    });
                    self.ctl.set_progress(text);
                }
                LibEvent::Scanned(_) => self.ctl.set_progress(None),
                LibEvent::Changed => {
                    self.ctl.refresh_autoplaylists();
                    self.ctl.library_updated();
                    self.ctl.filter_library_changed(&self.gfx);
                    self.ctl.grid_library_changed(&self.gfx);
                    if let Some(lib) = &self.library {
                        lib.tree(self.ctl.u.tree.view());
                    }
                    if let (Some(lib), true) = (&self.library, self.prefs.is_some()) {
                        lib.request_counts();
                        lib.request_folders();
                    }
                }
                LibEvent::Folders(f) => {
                    self.lib_folders = f.iter().map(|x| x.path.clone()).collect();
                    // config.toml shows the library's folders (README §17.1);
                    // the database keeps them (§10).
                    if let Some((folders, watch)) =
                        crate::app::library::listed_folders(&self.settings.library, &f)
                    {
                        self.settings.library.folders = folders;
                        self.settings.library.watch = watch;
                        self.save_settings_now();
                    }
                    if let Some(w) = self.prefs.as_mut() {
                        w.set_folders(f);
                    }
                }
                LibEvent::Counts(t, a) => {
                    if let Some(w) = self.prefs.as_mut() {
                        w.set_counts(t, a);
                    }
                }
                LibEvent::Search { seq, result } => {
                    if let Some(w) = self.search.as_mut() {
                        match result {
                            Ok(tracks) => w.set_results(seq, tracks),
                            Err(e) => w.set_error(seq, e),
                        }
                    }
                }
                LibEvent::Auto { playlist, result } => match result {
                    Ok(tracks) => self.ctl.set_auto_contents(playlist, tracks),
                    Err(e) => self.ctl.message(t!("main.autoplaylist_failed", error = e)),
                },
                LibEvent::Stats(m) => self.ctl.apply_stats(&m),
                LibEvent::Tree { view, entries } => {
                    if view == self.ctl.u.tree.view() {
                        self.ctl.set_tree_entries(view, &entries);
                    }
                }
                LibEvent::TreeTracks { seq, tracks } if seq >= HEALTH_SEQ => {
                    if seq == self.health_seq {
                        if let Some(w) = self.health_dlg.as_mut() {
                            w.set_tracks(tracks);
                        }
                    }
                }
                LibEvent::TreeTracks { seq, tracks } if seq >= ORGANIZE_SEQ => {
                    if seq == self.organize_seq {
                        let tracks = tracks.into_iter().filter(|t| !t.is_stream()).collect();
                        self.open_organize(tracks);
                    }
                }
                LibEvent::TreeTracks { seq, tracks } => {
                    self.ctl.tree_tracks_ready(&self.gfx, seq, tracks);
                }
                LibEvent::Facets { seq, lists, total } => {
                    self.ctl.filter_answer(seq, lists, total);
                }
                LibEvent::Albums { seq, list, member } => {
                    self.ctl.grid_answer(seq, list, member);
                }
                LibEvent::TagStats { keys, report } => {
                    self.ctl.tag_stats_imported(&report);
                    if let Some(lib) = &self.library {
                        lib.request_stats(keys);
                    }
                }
                LibEvent::Merged(r) => self.merged(r),
                LibEvent::External(list) => self.ctl.external_loaded(list),
                LibEvent::Error(e) => self.ctl.message(e),
            }
        }
        self.apply();
    }

    fn on_event(&mut self, id: WindowId, ev: Event) -> Option<isize> {
        if id != self.main {
            return self.other_event(id, ev);
        }
        if let Some(r) = self.desktop_event(&ev) {
            self.apply();
            return r;
        }
        if let Some(r) = self.plugin_event(&ev) {
            self.apply();
            return r;
        }
        let r = match ev {
            Event::Paint => {
                self.paint();
                Some(0)
            }
            Event::Size {
                w,
                h,
                minimized,
                maximized,
            } => {
                self.ctl.close_menu();
                if !minimized {
                    self.ctl.u.maximized = maximized;
                    if let Some(t) = &self.target {
                        t.resize(w, h);
                    }
                    self.update_menu_bounds();
                    self.relayout(w, h);
                }
                None
            }
            Event::Moved => {
                self.update_menu_bounds();
                None
            }
            Event::DpiChanged { dpi } => {
                self.set_scale(dpi as f32 / 96.0);
                self.shell.dpi_changed(&self.gfx, dpi);
                None
            }
            Event::MouseMove { x, y, mods } => {
                self.ctl.mouse_move(&self.gfx, x, y, mods);
                Some(0)
            }
            Event::MouseLeave => {
                self.ctl.mouse_leave();
                Some(0)
            }
            Event::MouseDown {
                button,
                x,
                y,
                mods,
                double,
            } => {
                self.main.focus();
                self.ctl.mouse_down(&self.gfx, button, x, y, mods, double);
                Some(0)
            }
            Event::MouseUp { button, x, y, mods } => {
                self.ctl.mouse_up(&self.gfx, button, x, y, mods);
                Some(0)
            }
            Event::Wheel { delta, x, y, mods } => {
                self.ctl.wheel(&self.gfx, delta, x, y, mods);
                Some(0)
            }
            Event::KeyDown {
                vk, mods, repeat, ..
            } => {
                self.ctl.key_down(&self.gfx, vk, mods, repeat);
                // DefWindowProc still sees system keys (Alt+F4, Alt+Space).
                None
            }
            Event::KeyUp { vk, .. } => {
                self.ctl.key_up(&self.gfx, vk);
                None
            }
            Event::Char(c) => {
                self.ctl.char(&self.gfx, c);
                Some(0)
            }
            Event::SysChar(c) => {
                self.ctl.sys_char(&self.gfx, c);
                Some(0)
            }
            // Focus and activation messages sent while a handler runs are queued
            // and arrive after it (e.g. a click that focuses the window and opens a
            // menu): act on the focus the window has now, not on the stale message.
            Event::SetFocus | Event::KillFocus => {
                let focused = self.window_has_focus();
                self.ctl.focus_changed(focused);
                None
            }
            Event::Activate(false) | Event::ActivateApp(false) => {
                if !self.main.has_focus() {
                    self.ctl.close_menu();
                }
                None
            }
            Event::CancelMode => {
                self.ctl.close_menu();
                None
            }
            Event::CaptureLost => {
                self.ctl.capture_lost();
                None
            }
            Event::Timer(t) => {
                self.ctl.timer(&self.gfx, t);
                Some(0)
            }
            Event::App { msg: APP_AUDIO, .. } => {
                self.audio_posted.store(false, Ordering::Release);
                self.ctl.audio_wake(&self.gfx);
                Some(0)
            }
            Event::App {
                msg: APP_LOADED, ..
            } => {
                for l in self.loader.take() {
                    self.ctl.add_loaded(&self.gfx, l);
                }
                for d in self.loader.take_dead() {
                    self.ctl.remove_dead(&self.gfx, d);
                }
                Some(0)
            }
            Event::DragEnter { paths, x, y } => Some(if self.ctl.drop_enter(&paths, x, y) {
                1
            } else {
                0
            }),
            Event::DragOver { x, y } => Some(if self.ctl.drop_over(x, y) { 1 } else { 0 }),
            Event::DragLeave => {
                self.ctl.drop_leave();
                Some(0)
            }
            Event::Drop { paths, x, y } => {
                self.ctl.drop_files(&self.gfx, paths, x, y);
                Some(0)
            }
            Event::App {
                msg: APP_DIALOG, ..
            } => {
                self.dialog_done();
                Some(0)
            }
            Event::App {
                msg: APP_LIBRARY, ..
            } => {
                self.library_events();
                Some(0)
            }
            Event::App { msg: APP_TAGS, .. } => {
                self.tag_events();
                Some(0)
            }
            Event::App { msg: APP_ART, .. } => {
                self.art_events();
                Some(0)
            }
            Event::App {
                msg: APP_LYRICS, ..
            } => {
                self.lyrics_events();
                Some(0)
            }
            Event::App {
                msg: crate::app::controller::APP_ARTIST_RADIO,
                ..
            } => {
                let got = self.radio_slot.lock().ok().and_then(|mut s| s.take());
                if let Some(radio) = got {
                    self.ctl.artist_radio_ready(&self.gfx, radio);
                    self.apply();
                }
                Some(0)
            }
            Event::App {
                msg: crate::app::controller::APP_CHAPTERS,
                ..
            } => {
                let got = self.chap_slot.lock().ok().and_then(|mut s| s.take());
                if let Some((seq, track, list)) = got {
                    if seq == self.chap_seq {
                        self.ctl.set_chapters(track, list);
                        self.apply();
                    }
                }
                Some(0)
            }
            Event::App {
                msg: APP_WAVEFORM, ..
            } => {
                if let Some(r) = self.waveform.as_ref().and_then(WaveformService::take) {
                    if r.key == self.wave_key {
                        self.ctl.u.waveform = r.waveform.ok().map(Arc::new);
                        self.main.invalidate_rect(self.ctl.f.toolbar.seek);
                    }
                }
                Some(0)
            }
            Event::App {
                msg: APP_ORGANIZE, ..
            } => {
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                if let Some(f) = self.organize_dlg.as_mut().and_then(|w| w.poll(&env)) {
                    self.organize_finished(f);
                }
                if self.organize_dlg.as_ref().is_some_and(|w| w.wants_close()) {
                    if let Some(w) = &self.organize_dlg {
                        w.win().destroy();
                    }
                }
                Some(0)
            }
            Event::App {
                msg: APP_BULK_TAGS, ..
            } => {
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                if let Some(w) = self.bulk_dlg.as_mut() {
                    w.poll(&env);
                }
                Some(0)
            }
            Event::App {
                msg: APP_HEALTH, ..
            } => {
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                if let Some(w) = self.health_dlg.as_mut() {
                    w.poll(&env);
                }
                Some(0)
            }
            Event::App { msg: APP_CD, .. } => {
                self.cd_events();
                Some(0)
            }
            Event::App {
                msg: APP_CONVERT, ..
            } => {
                let env = dlg::Env {
                    gfx: &self.gfx,
                    t: &self.ctl.u.t,
                    software: self.software,
                };
                if let Some(w) = self.convert_dlg.as_mut() {
                    w.poll(&env);
                }
                Some(0)
            }
            Event::App {
                msg: APP_RGSCAN, ..
            } => {
                self.rg_events();
                Some(0)
            }
            Event::App {
                msg: APP_BPMSCAN, ..
            } => {
                self.bpm_events();
                Some(0)
            }
            Event::App {
                msg: APP_DEVICE, ..
            } => {
                self.device_events();
                Some(0)
            }
            Event::App { msg: APP_RADIO, .. } => {
                self.radio_events();
                Some(0)
            }
            Event::App { msg: APP_SMTC, .. } => {
                self.shell.requests(&self.gfx, &mut self.ctl);
                Some(0)
            }
            Event::TaskbarButtonCreated => {
                self.shell.button_created(&self.gfx, &self.ctl.m);
                None
            }
            Event::ThumbButton(id) => {
                self.shell.thumb_clicked(&self.gfx, &mut self.ctl, id);
                Some(0)
            }
            Event::App {
                msg: APP_UPDATE, ..
            } => {
                self.update_events();
                Some(0)
            }
            Event::App {
                msg: APP_SCROBBLE, ..
            } => {
                self.scrobbler_events();
                Some(0)
            }
            Event::App {
                msg: APP_CONFIG, ..
            } => {
                self.config_changed();
                Some(0)
            }
            Event::EditKey { ctl, vk, .. }
                if self.rename_edit.as_ref().is_some_and(|e| e.id() == ctl) =>
            {
                match vk {
                    VK_RETURN => {
                        let text = self.rename_text();
                        self.ctl.end_rename(&self.gfx, text);
                        Some(0)
                    }
                    VK_ESCAPE => {
                        self.ctl.end_rename(&self.gfx, None);
                        Some(0)
                    }
                    _ => None,
                }
            }
            Event::Command {
                id: ID_SEARCH,
                code,
                ..
            } => {
                match code {
                    EN_CHANGE => {
                        let text = self
                            .search_edit
                            .as_ref()
                            .map(|e| e.text())
                            .unwrap_or_default();
                        self.ctl.tree_filter(&text);
                    }
                    EN_SETFOCUS | EN_KILLFOCUS => {
                        let has = self.search_has_focus();
                        self.ctl.search_focus_changed(has);
                        let focused = self.window_has_focus();
                        self.ctl.focus_changed(focused);
                    }
                    _ => {}
                }
                self.apply();
                None
            }
            Event::Command {
                id: ID_FILTER_SEARCH,
                code,
                ..
            } => {
                match code {
                    EN_CHANGE => {
                        let text = self
                            .filter_edit
                            .as_ref()
                            .map(|e| e.text())
                            .unwrap_or_default();
                        self.ctl.filter_search_changed(&text);
                    }
                    EN_SETFOCUS | EN_KILLFOCUS => {
                        let has = self.filter_search_has_focus();
                        self.ctl.filter_search_focus_changed(has);
                        let focused = self.window_has_focus();
                        self.ctl.focus_changed(focused);
                    }
                    _ => {}
                }
                self.apply();
                None
            }
            Event::Command {
                id: ID_PLMAN_SEARCH,
                code,
                ..
            } => {
                match code {
                    EN_CHANGE => {
                        let text = self
                            .plman_edit
                            .as_ref()
                            .map(|e| e.text())
                            .unwrap_or_default();
                        self.ctl.manager_search_changed(&text);
                    }
                    EN_SETFOCUS | EN_KILLFOCUS => {
                        let has = self.manager_search_has_focus();
                        self.ctl.manager_search_focus_changed(has);
                        let focused = self.window_has_focus();
                        self.ctl.focus_changed(focused);
                    }
                    _ => {}
                }
                self.apply();
                None
            }
            Event::EditKey { ctl, vk, mods }
                if self.plman_edit.as_ref().is_some_and(|e| e.id() == ctl) =>
            {
                match vk {
                    // Clears the box, or gives an empty one's focus to the rows.
                    VK_ESCAPE if !mods.any() => {
                        if self.ctl.manager_search_clear() {
                            if let Some(e) = &self.plman_edit {
                                e.set_text("");
                            }
                        }
                        self.apply();
                        Some(0)
                    }
                    VK_RETURN | VK_DOWN if !mods.any() => {
                        self.ctl.manager_search_commit(&self.gfx);
                        self.apply();
                        Some(0)
                    }
                    VK_TAB if !mods.ctrl && !mods.alt => {
                        self.ctl.manager_search_tab(mods.shift);
                        self.apply();
                        Some(0)
                    }
                    VK_MENU | VK_F10 => {
                        self.main.focus();
                        self.ctl.key_down(&self.gfx, vk, mods, false);
                        self.apply();
                        Some(0)
                    }
                    _ if self.ctl.edit_shortcut(&self.gfx, vk, mods) => {
                        self.apply();
                        Some(0)
                    }
                    _ => None,
                }
            }
            Event::EditKey { ctl, vk, mods }
                if self.filter_edit.as_ref().is_some_and(|e| e.id() == ctl) =>
            {
                match vk {
                    // Clears the box (the lists follow at once), or gives an empty
                    // one's focus to the lists.
                    VK_ESCAPE if !mods.any() => {
                        if self.ctl.filter_search_clear(&self.gfx) {
                            if let Some(e) = &self.filter_edit {
                                e.set_text("");
                            }
                        }
                        self.apply();
                        Some(0)
                    }
                    VK_RETURN | VK_DOWN if !mods.any() => {
                        self.ctl.filter_search_commit(&self.gfx);
                        self.apply();
                        Some(0)
                    }
                    VK_TAB if !mods.ctrl && !mods.alt => {
                        self.ctl.filter_search_tab(mods.shift);
                        self.apply();
                        Some(0)
                    }
                    // Alt / F10: the menu bar takes the keyboard (as from the window).
                    VK_MENU | VK_F10 => {
                        self.main.focus();
                        self.ctl.key_down(&self.gfx, vk, mods, false);
                        self.apply();
                        Some(0)
                    }
                    // Application shortcuts work while typing (Ctrl+P, F2, Alt+Enter…).
                    _ if self.ctl.edit_shortcut(&self.gfx, vk, mods) => {
                        self.apply();
                        Some(0)
                    }
                    _ => None,
                }
            }
            Event::EditKey { ctl, vk, mods }
                if self.search_edit.as_ref().is_some_and(|e| e.id() == ctl) =>
            {
                match vk {
                    VK_ESCAPE if !mods.any() => {
                        let empty = self
                            .search_edit
                            .as_ref()
                            .is_none_or(|e| e.text().is_empty());
                        if empty {
                            self.ctl.focus_tree();
                        } else if let Some(e) = &self.search_edit {
                            e.set_text("");
                        }
                        self.apply();
                        Some(0)
                    }
                    VK_RETURN | VK_DOWN if !mods.any() => {
                        self.ctl.focus_tree();
                        self.apply();
                        Some(0)
                    }
                    VK_TAB if !mods.ctrl && !mods.alt => {
                        if mods.shift {
                            self.ctl.focus_combo();
                        } else {
                            self.ctl.focus_tree();
                        }
                        self.apply();
                        Some(0)
                    }
                    // Alt / F10: the menu bar takes the keyboard (as from the window).
                    VK_MENU | VK_F10 => {
                        self.main.focus();
                        self.ctl.key_down(&self.gfx, vk, mods, false);
                        self.apply();
                        Some(0)
                    }
                    // Application shortcuts work while typing (Ctrl+P, F2, Alt+Enter…).
                    _ if self.ctl.edit_shortcut(&self.gfx, vk, mods) => {
                        self.apply();
                        Some(0)
                    }
                    _ => None,
                }
            }
            Event::EditContextMenu {
                ctl,
                keyboard,
                x,
                y,
            } if self.search_edit.as_ref().is_some_and(|e| e.id() == ctl) => {
                // Popup menus read the keyboard through the main window.
                self.main.focus();
                self.update_menu_bounds();
                self.ctl.search_context_menu(&self.gfx, x, y, keyboard);
                self.apply();
                Some(0)
            }
            Event::Command {
                id: ID_RENAME,
                code: EN_KILLFOCUS,
                ..
            } => {
                if self.ctl.is_renaming() {
                    let text = self.rename_text();
                    self.ctl.end_rename(&self.gfx, text);
                }
                None
            }
            Event::VolumeChange(change) => {
                self.cd_volume_change(change);
                None
            }
            Event::SettingChange(s) => {
                if s == "ImmersiveColorSet" || s.is_empty() {
                    self.apply_theme();
                    self.shell.theme_changed(&self.gfx);
                }
                self.ctl.menu_delay_ms = window::menu_show_delay_ms();
                self.ctl.wheel_lines = window::wheel_scroll_lines();
                None
            }
            Event::ThemeChanged => {
                self.apply_theme();
                None
            }
            Event::Close => {
                // DefWindowProc destroys the window; its owned windows (the
                // Lyrics window) go first and must not be opened again.
                self.closing = true;
                if let Some(p) = self.lyrics_win.as_ref().and_then(|w| w.placement()) {
                    self.lyrics_rect = Some(p);
                }
                None
            }
            Event::Destroy => {
                self.closing = true;
                self.sync_display_awake();
                if let Some(w) = &self.bulk_dlg {
                    self.ctl.bulk_ops = w.ops().to_vec();
                }
                self.save_all();
                // Plugin editors are owned by the main window across threads:
                // the host thread closes them first.
                self.close_vst3_editors();
                let dialogs = [
                    self.search.as_ref().map(|w| w.win()),
                    self.auto_dlg.as_ref().map(|w| w.win()),
                    self.column_dlg.as_ref().map(|w| w.win()),
                    self.layout_dlg.as_ref().map(|w| w.win()),
                    self.convert_dlg.as_ref().map(|w| w.win()),
                    self.cd.windows()[1],
                    self.cd.windows()[0],
                    self.peq_dlg.as_ref().map(|w| w.win()),
                    self.dsp_dlg.as_ref().map(|w| w.win()),
                    self.vinyl_dlg.as_ref().map(|w| w.win()),
                    self.health_dlg.as_ref().map(|w| w.win()),
                    self.analysis_dlg.as_ref().map(|w| w.win()),
                    self.rg_dlg.as_ref().map(|w| w.win()),
                    self.organize_dlg.as_ref().map(|w| w.win()),
                    self.stats_dlg.as_ref().map(|w| w.win()),
                    self.bulk_dlg.as_ref().map(|w| w.win()),
                    self.prefs.as_ref().map(|w| w.win()),
                    self.format.as_ref().map(|w| w.win()),
                    self.props.as_ref().map(|w| w.win()),
                    self.lyrics_win.take().map(|w| w.win()),
                    // Not owned by the main window: closed here (still open
                    // in `state.toml` when it was).
                    self.mini.take().map(|w| w.win()),
                    self.lyrics_search.as_ref().map(|w| w.win()),
                    self.lyrics_editor.as_ref().map(|w| w.win()),
                    self.radio.as_ref().map(|w| w.win()),
                    self.vst3_params.as_ref().map(|w| w.win()),
                ];
                for w in dialogs.into_iter().flatten() {
                    w.destroy();
                }
                // Tag writes still waiting for their file: playback stops first,
                // then the writer finishes its queue before the thread ends.
                let deferred = self.ctl.take_deferred_tags();
                if !deferred.is_empty() {
                    self.ctl.player = Player::new(None);
                    if let Some(t) = &self.tagger {
                        t.write(deferred);
                    }
                }
                self.tagger = None;
                // The art and lyrics threads end after their current lookup, unwaited.
                self.art = None;
                self.lyrics = None;
                // Clears the Discord presence; the update thread ends unwaited.
                self.presence = None;
                self.updater = None;
                self.end_integrations();
                // Plugin processes are asked to stop (up to 2 s, then killed).
                self.end_plugins();
                // The engine gives its VST3 instances back, then the host saves
                // the plugins' states and unloads them (Faz 38).
                self.end_vst3();
                // Stops the library threads (and the folder watcher).
                self.library = None;
                self.drop_target = None;
                // The media session closes (leaves the flyout) while COM still runs.
                self.shell.shutdown();
                window::quit(0);
                None
            }
            _ => None,
        };
        self.apply();
        r
    }
}

pub fn run(args: &Args, paths: &Paths) -> i32 {
    let _ole = crate::sys::com::OleGuard::init();
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(e) => {
            log_error!("graphics init failed: {e}");
            return 1;
        }
    };
    let main = match window::create(&WindowSpec {
        kind: WindowKind::Main,
        title: t!("app.name"),
        owner: None,
        client_size: DEFAULT_CLIENT,
        min_client: (800, 469),
        popup_rect: None,
    }) {
        Ok(w) => w,
        Err(e) => {
            log_error!("window creation failed: {e}");
            return 1;
        }
    };
    // Settings and state (§17.1, §8.1); the demo fixture neither reads nor writes them.
    let saving = !args.fixture_demo;
    let (settings, warnings) = if saving {
        let r = Settings::load(&paths.config_file());
        if r.needs_write {
            if let Err(e) = r.settings.save(&paths.config_file()) {
                log_error!("saving settings: {e}");
            }
        }
        (r.settings, r.warnings)
    } else {
        (Settings::default(), Vec::new())
    };
    // Interface language (§18); the demo fixture stays English (scripts, golden images).
    crate::i18n::set_lang(if saving {
        crate::i18n::Lang::resolve(settings.general.language)
    } else {
        crate::i18n::Lang::En
    });
    // The jump list's titles are in that language.
    super::jumplist::start(args.fixture_demo, paths.portable);
    let state = if saving {
        State::load(&paths.state_file())
    } else {
        State::default()
    };
    // A saved size that no longer fits its screen (0.2.0's default window was
    // taller than the work area of a 1440p screen at 175 %) gives way to the
    // first start's window: the default size, centred (Faz 49).
    let saved = state
        .window
        .rect()
        .filter(|r| fits_work_area(*r, window::work_area_at(r.x + r.w / 2, r.y + r.h / 2)));
    match saved {
        Some(rect) => main.set_placement(window::Placement {
            rect,
            maximized: state.window.maximized,
        }),
        None => {
            let r = main.window_rect();
            let work = window::work_area_at(r.x + r.w / 2, r.y + r.h / 2);
            main.set_rect(first_rect(r, work));
        }
    }
    let m = if args.fixture_demo {
        Model::demo(PlayStatus::Playing)
    } else {
        Model::new()
    };
    let mut u = UiState::new(ThemeMode::System, SystemTheme::read());
    u.set_scale(main.scale());
    // `auto` renders in software: measured against README §19, the hardware
    // targets keep a fixed driver allocation (~17 MB here) that alone breaks T0's
    // 15 MB, while software stays near 7 MB with the same pixels (DECISIONS, Faz 17).
    let software = match args.render.as_deref() {
        Some(r) => r != "hardware",
        None => settings.general.render != crate::config::settings::Render::Hardware,
    };
    let mut ctl = Controller::new(m, u);
    if saving {
        // Faz 42: the colour scheme and fonts, before the tokens are built.
        crate::ui::appearance::install(&settings.appearance);
        ctl.apply_settings(&settings);
        let mode = ctl.u.theme_mode;
        ctl.u.set_theme(mode);
        ctl.apply_state(&state);
        ctl.set_persist(Persist::new(paths.clone()));
        if let Some(msg) = ctl.restore_playlists() {
            ctl.message(msg);
        }
        if let Some(w) = warnings.first() {
            ctl.message(w.clone());
        }
        // A full restore was finished at this start (Faz 37).
        if let Some(a) = crate::config::backup::take_outcome() {
            ctl.message(a.message());
        }
    }
    ctl.menu_delay_ms = window::menu_show_delay_ms();
    ctl.wheel_lines = window::wheel_scroll_lines();
    // Audio engine: WASAPI, or the silent null output with LOREM_NULL_OUTPUT=1.
    let audio_posted = Arc::new(AtomicBool::new(false));
    let poster = main.poster();
    let notify: Notifier = {
        let flag = Arc::clone(&audio_posted);
        Arc::new(move || {
            if !flag.swap(true, Ordering::AcqRel) {
                poster.post(APP_AUDIO, 0, 0);
            }
        })
    };
    // Audio CD drives (Faz 39): opened only when a disc is played or ripped.
    let cd_access = Arc::new(cd::access());
    cd_access.set_offsets(settings.cd.offsets());
    if !args.fixture_demo {
        // ASIO drivers parent their dialogs to the main window (Faz 34).
        crate::audio::asio::set_owner(main.raw());
        match Engine::new(OutputKind::configured(&settings.output), notify) {
            Ok(mut e) => {
                use crate::audio::engine::Backend;
                e.set_dsd_output(super::controller::dsd_output(settings.output.dsd_output));
                e.set_cd_access(Arc::clone(&cd_access));
                ctl.player = Player::new(Some(Box::new(e)));
            }
            Err(e) => log_error!("audio engine: {e}"),
        }
    }
    let resume =
        (saving && settings.playback.resume && state.has_resume()).then(|| state.resume.clone());
    let maximized = state.window.maximized;
    let topmost = ctl.env.always_on_top;
    let (dialog_tx, dialog_rx) = mpsc::channel();
    let mut gui = Gui {
        gfx,
        main,
        target: None,
        software,
        ctl,
        popups: Vec::new(),
        tip: None,
        tip_text: None,
        audio_posted,
        loader: Loader::new(Some((poster, APP_LOADED))),
        rename_edit: None,
        search_edit: None,
        search_sync: None,
        filter_edit: None,
        filter_sync: None,
        plman_edit: None,
        plman_sync: None,
        drop_target: None,
        desktop: desktop::Desktop::new(main),
        dialog_tx,
        dialog_rx,
        paths: saving.then(|| paths.clone()),
        settings,
        state,
        library: None,
        search: None,
        auto_dlg: None,
        column_dlg: None,
        layout_dlg: None,
        convert_dlg: None,
        health_dlg: None,
        health_seq: HEALTH_SEQ,
        organize_dlg: None,
        organize_seq: ORGANIZE_SEQ,
        stats_dlg: None,
        bulk_dlg: None,
        lib_folders: Vec::new(),
        prefs: None,
        props: None,
        format: None,
        tagger: (!args.fixture_demo).then(|| Tagger::start(Some(main.poster()))),
        tag_seq: 0,
        art: None,
        waveform: None,
        wave_want: None,
        wave_key: 0,
        chap_want: None,
        chap_seq: 0,
        chap_slot: Arc::new(Mutex::new(None)),
        radio_slot: Arc::new(Mutex::new(None)),
        art_cache: None,
        art_seq: 0,
        art_want: None,
        thumbs_pending: HashSet::new(),
        thumbs_missing: HashSet::new(),
        grid_pending: HashSet::new(),
        grid_px: 0,
        http: None,
        lyrics: None,
        radio_svc: None,
        lyrics_win: None,
        lyrics_rect: None,
        mini: None,
        mini_rect: None,
        lyrics_search: None,
        lyrics_editor: None,
        equalizer: None,
        peq_dlg: None,
        dsp_dlg: None,
        vinyl_dlg: None,
        ir: None,
        ir_loading: None,
        ir_seq: 0,
        speed_dlg: None,
        location_dlg: None,
        restore_dlg: None,
        backup_busy: false,
        about: None,
        radio: None,
        settings_dirty: false,
        search_target: None,
        editor_target: None,
        lyrics_seq: 0,
        rgscan: None,
        rg_dlg: None,
        analysis_dlg: None,
        bpmscan: None,
        devices: Vec::new(),
        asio: Vec::new(),
        device_watch: None,
        device_rx: None,
        default_device: None,
        device_recovered: None,
        // SMTC and the taskbar button (§16); the silent demo fixture claims neither.
        shell: if args.fixture_demo {
            ShellMedia::default()
        } else {
            ShellMedia::start(main)
        },
        closing: false,
        presence: None,
        display: crate::app::playmodes::KeepAwake::new(if args.fixture_demo {
            Box::new(crate::app::playmodes::NoDisplay)
        } else {
            Box::new(crate::app::playmodes::SystemDisplay)
        }),
        updater: None,
        integrations: Default::default(),
        prefs_glue: Default::default(),
        plugins: Default::default(),
        vst3: None,
        vst3_params: None,
        cd: cd::CdGlue::new(cd_access, Some(main.poster())),
    };
    gui.ctl.lyrics_enabled = true;
    gui.refresh_cd_drives();
    // VST3 plugins (Faz 38): normal runs only; nothing is loaded at start-up.
    if saving {
        gui.start_vst3(paths.data.join("vst3"));
    }
    gui.push_dsp();
    gui.watch_devices();
    if saving {
        gui.ctl.positions = crate::app::positions::Positions::load(&paths.positions_file());
        gui.http = match crate::sys::winhttp::WinHttp::new() {
            Ok(h) => Some(Arc::new(h)),
            Err(e) => {
                log_error!("http client: {e}");
                None
            }
        };
        let limit = u64::from(gui.settings.art.cache_mb) * 1024 * 1024;
        let cache = Arc::new(Cache::new(paths.art_cache_dir(), limit));
        gui.art = Some(ArtLoader::start(
            Some(main.poster()),
            Arc::clone(&cache),
            gui.http.clone(),
            Arc::new(RateLimiter::musicbrainz()),
        ));
        gui.art_cache = Some(cache);
        gui.waveform = Some(WaveformService::start(
            Some(WaveformCache::for_paths(paths)),
            Some(main.poster()),
        ));
        gui.lyrics = Some(LyricsLoader::start(
            Some(main.poster()),
            Some(paths.library_db()),
            gui.http.clone(),
            Arc::new(crate::net::limit::RateLimiter::new(
                std::time::Duration::from_secs(1),
            )),
        ));
        gui.radio_svc = Some(RadioService::start(
            Some(main.poster()),
            Some(paths.library_db()),
            gui.http.clone(),
            Some(paths.radio_cache_dir()),
        ));
        gui.presence = Some(Presence::new(&gui.settings.discord));
        let mut updater = Updater::new(
            gui.http.clone(),
            Some(main.poster()),
            gui.state.update.clone(),
        );
        updater.startup(
            gui.settings.general.check_updates,
            crate::sys::time::unix_now(),
        );
        gui.ctl.u.update_notice = updater.notice();
        gui.updater = Some(updater);
        gui.start_config_watch();
    }
    gui.init_integrations(saving.then(|| paths.library_db()));
    // Quick tag presets (Faz 45) for the menus and the shortcuts.
    gui.ctl.set_quick_tags(&gui.settings.tagging.quick);
    gui.ctl
        .set_when_unwritable(gui.settings.tagging.when_unwritable);
    // Plugins (Faz 30): normal runs only; the demo fixture starts no program.
    if saving {
        gui.start_plugins();
    }
    if saving {
        // Organizer runs a crash interrupted (Faz 22): their results are kept and
        // the library gets the renames it still owes before it starts.
        let owed = crate::app::organizer::settle_all(&paths.organize_dir());
        if !owed.steps.is_empty() {
            match crate::library::db::Db::open(&paths.library_db()) {
                Ok(mut db) => {
                    if let Err(e) = db.rename_files(&owed.steps) {
                        log_error!("organizer database update: {e}");
                    }
                }
                Err(e) => log_error!("organizer database update: {e}"),
            }
        }
        if !owed.moved.is_empty() {
            gui.ctl.files_moved(&owed.moved);
        }
        // Folders listed in config.toml that the database lacks are added first.
        gui.library = Some(Library::start_with_folders(
            &paths.library_db(),
            Some(main.poster()),
            gui.settings.library.folders.clone(),
            gui.settings.library.watch,
        ));
        gui.ctl.library_backed = true;
        if let Some(lib) = &gui.library {
            lib.tree(gui.ctl.u.tree.view());
        }
    } else if args.fixture_demo {
        let view = gui.ctl.u.tree.view();
        gui.ctl.u.tree = crate::app::fixture::demo_tree(&gui.ctl.m.store, view);
    }
    match dragdrop::register(main) {
        Ok(t) => gui.drop_target = Some(t),
        Err(e) => log_error!("drag and drop: {e}"),
    }
    gui.apply_theme();
    let (w, h) = main.client_size();
    gui.update_menu_bounds();
    gui.relayout(w, h);
    // Resume (§8.1): the same track at the same position, paused.
    if let Some(r) = resume {
        gui.ctl.resume(&r);
    }
    gui.update_title();
    gui.desktop_start();
    gui.run_commands(&args.commands);
    if topmost {
        main.set_topmost(true);
    }
    window::set_dispatcher(Box::new(move |id, ev| gui.on_event(id, ev)));
    desktop::advertise(main, !args.fixture_demo);
    main.show(if maximized {
        Show::Maximized
    } else {
        Show::Normal
    });
    let code = window::run_message_loop();
    window::clear_dispatcher();
    // The ASIO host thread stops and releases its driver (Faz 34).
    crate::audio::asio::shutdown();
    code
}

/// Album art request for a track's album, `px` pixels.
/// Album grid covers asked for at a time (with the group thumbnails' 32 within
/// the loader's 128).
const GRID_IN_FLIGHT: usize = 24;

fn art_request(t: &crate::library::track::TrackInfo, px: u32) -> ArtRequest {
    ArtRequest {
        path: PathBuf::from(&t.path),
        artist: t.artist.clone(),
        album_artist: t.album_artist.clone(),
        album: t.album.clone(),
        px,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_window_is_centred_and_fits() {
        // 1000×600 DIP at 175 % on a 2560×1440 screen (taskbar 84 px).
        let work = Rect::new(0, 0, 2560, 1356);
        let r = first_rect(Rect::new(26, 26, 1764, 1112), work);
        assert_eq!(r, Rect::new(398, 122, 1764, 1112));
        // A small screen: at most 85 % per side.
        let small = Rect::new(0, 0, 1366, 728);
        let r = first_rect(Rect::new(0, 0, 1016, 639), small);
        assert_eq!((r.w, r.h), (1016, 618));
        assert_eq!((r.x, r.y), (175, 55));
    }

    #[test]
    fn saved_rects_must_fit_their_screen() {
        let work = Rect::new(0, 0, 2560, 1356);
        // 0.2.0's default window at 175 % (1280×800 DIP and the frame).
        assert!(!fits_work_area(Rect::new(-8, 20, 2254, 1407), work));
        assert!(fits_work_area(Rect::new(100, 80, 1764, 1112), work));
        assert!(fits_work_area(work, work));
    }
}
