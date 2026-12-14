//! Self-drawn dialog windows (§7.7): Library search, New autoplaylist,
//! Preferences, Properties, Format from file name, Lyrics search, Lyrics
//! editor, Equalizer, Parametric EQ, Playback speed, Radio browser and About.
//! Each owns its window and render target; the application routes the window's
//! events to it and carries out the [`Action`]s it returns.

use super::controller::SendMode;
use crate::geom::{Color, Rect};
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Canvas, DrawOutcome, Gfx, HwndTarget};
use crate::sys::window::{self, WindowId, WindowKind, WindowSpec};
use crate::ui::draw::{font, Ctx};
use crate::ui::menu::{self, Anchor, Menu, Outcome, Stack};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook};

pub mod about;
pub mod analysis;
pub mod autoplaylist;
pub mod bulk_tags;
pub mod cd_release;
pub mod column;
pub mod convert;
pub mod dsp_manager;
pub mod equalizer;
pub mod format;
pub mod health;
pub mod layout;
pub mod location;
pub mod lyrics_editor;
pub mod lyrics_search;
pub mod organize;
pub mod peq;
pub mod prefs;
pub mod prefs_colors;
pub mod prefs_custom;
pub mod prefs_form;
pub mod prefs_integrations;
pub mod prefs_pages;
pub mod prefs_plugins;
pub mod prefs_shortcuts;
pub mod prefs_vst3;
pub mod properties;
pub mod radio;
pub mod restoration;
pub mod restore;
pub mod rip;
pub mod search;
pub mod speed;
pub mod stats;
pub mod vst3_params;

/// What a dialog asks the application to do.
#[derive(Debug)]
pub enum Action {
    /// Destroy the dialog.
    Close,
    /// File › Restore… › Full restore or Ratings and statistics only (Faz 37).
    Restore(Box<crate::config::backup::Backup>, restore::RestoreMode),
    /// Run Library search number `seq`.
    Search {
        seq: u64,
        query: String,
    },
    /// Library search results to a playlist.
    Send(Vec<TrackInfo>, SendMode),
    /// Tracks to a new playlist with this name (health center, Faz 23).
    SendAs(Vec<TrackInfo>, String),
    /// Tracks into the "Library Selection" playlist, playing from this index
    /// (listening statistics, Faz 29).
    PlayTracks(Vec<TrackInfo>, usize),
    /// Show the file selected in Explorer.
    ShowInExplorer(std::path::PathBuf),
    /// Create an autoplaylist.
    CreateAuto {
        name: String,
        query: String,
        sort: String,
    },
    /// Edit query… (Faz 40): the autoplaylist with this id gets a new query
    /// and sort.
    EditAuto {
        id: u32,
        query: String,
        sort: String,
    },
    /// Customize Layout › OK: the custom layout with these panels (Faz 20).
    ApplyLayout(crate::ui::layout_c::Spec),
    /// Custom column window › OK: add (`id` `None`) or change a user-defined
    /// column (Faz 19).
    SaveCustomColumn {
        id: Option<u32>,
        name: String,
        template: String,
        align: crate::playlist::columns::ColumnAlign,
    },
    /// Convert › Browse…: show the folder picker and hand the folder to
    /// `ConvertDialog::set_folder` (Faz 21).
    ConvertBrowse,
    /// Convert › Convert: keep the window's choices (`state.toml` `[converter]`).
    ConvertSettings(crate::transcode::convert::Settings),
    /// Convert › Open folder: show the output folder in Explorer.
    OpenFolder(std::path::PathBuf),
    /// Rip audio CD › Browse… (Faz 39): the folder picker for
    /// `RipDialog::set_folder`.
    RipBrowse,
    /// Rip audio CD › Rip: keep the choices in `[cd]`, then
    /// `RipDialog::begin`.
    RipStart(Box<rip::RipChoices>),
    /// Rip audio CD › Other release…: the release chooser.
    CdReleases,
    /// Choose a release › Use release: release `index` names the disc in
    /// `letter` (read for `purpose`).
    CdRelease {
        purpose: crate::app::ripper::Purpose,
        letter: char,
        index: usize,
    },
    /// Organize files › Browse…: the folder picker for
    /// `OrganizeDialog::set_folder` (Faz 22).
    OrganizeBrowse,
    /// Organize files › Move files (Copy, Rename): pause the library watcher,
    /// keep the choices, then `OrganizeDialog::begin`.
    OrganizeStart(organize::Settings),
    /// Organize files › Undo: pause the library watcher, then
    /// `OrganizeDialog::begin_undo`.
    OrganizeUndo,
    /// Preferences › Library: show the folder picker and add the folder.
    PickFolder,
    RemoveFolder(String),
    Rescan,
    SetWatch(bool),
    /// Write tag edits (Properties OK / Apply, Format from file name, the
    /// analysis results).
    WriteTags(crate::app::tagger::Batch),
    /// Tag edits of tracks that cannot be tagged, for the library to keep
    /// (Properties, Faz 47): (path, subsong, edits).
    StoreExternal(Vec<crate::app::controller::Unwritable>),
    /// Analysis results › Stop: end the running analysis (Faz 44); the window
    /// keeps what is done (`AnalysisDialog::stopped`).
    AnalysisStop,
    /// ReplayGain results › "Use true peak for peak tags" toggled (Faz 46): kept
    /// as `playback.rg_true_peak_tags`.
    RgTruePeakTags(bool),
    /// Properties › Tools › Format from file name…: open the pattern dialog for
    /// the window's files.
    OpenFormat(Vec<String>),
    /// The pattern chosen in Format from file name for the Properties window.
    FormatPattern(String),
    /// Lyrics search: run LRCLIB search number `seq` (`/api/search?q=`) and
    /// hand the answer to `LyricsSearchDialog::set_results`.
    LyricsSearch {
        seq: u64,
        query: String,
    },
    /// Lyrics search › Use: the record picked for the track.
    LyricsUse(crate::lyrics::lrclib::LrclibRecord),
    /// Lyrics editor › Save: the edited text (LF line ends).
    LyricsSave(String),
    /// Equalizer: the settings changed (sent on every change, for a live
    /// preview). Apply them to the engine and keep them in `[dsp]`;
    /// `preset` is the name of the preset the gains match, empty when they
    /// match none (the window shows "Custom").
    EqChanged {
        enabled: bool,
        preamp_db: f32,
        bands_db: [f32; 10],
        preset: String,
    },
    /// Equalizer › Save preset…: write this user preset
    /// (`config::eq_presets::save`), then confirm with
    /// `EqualizerDialog::preset_saved`.
    EqSavePreset(crate::audio::dsp::eq::Preset),
    /// Parametric EQ window: the settings changed (sent on every change, for a
    /// live preview). Apply them to the engine and keep them in `[dsp]` (Faz 26).
    PeqChanged(peq::PeqState),
    /// Parametric EQ › Import…: show the open dialog, read the file (at most
    /// `peq::IMPORT_LIMIT` bytes) and hand it to `PeqDialog::imported` (or the
    /// failure to `PeqDialog::import_failed`).
    PeqImport,
    /// Parametric EQ › Export…: show the save dialog offering `name`, write
    /// `text` and confirm with `PeqDialog::exported` (or `export_failed`).
    PeqExport {
        text: String,
        name: String,
    },
    /// Playback speed window: play at this speed (hundredths, as `Cmd::Speed`).
    Speed(u16),
    /// File › Add location…: append this URL to the active playlist.
    AddLocation(String),
    /// Radio browser opened (`RadioBrowser::start`): send the country list,
    /// the tag suggestions and the favourite station uuids with
    /// `RadioBrowser::set_countries`, `set_tags` and `set_favorites`.
    RadioLists,
    /// Radio browser › Search (or Enter in a box): run station search number
    /// `seq` (offset 0, limit 100) and answer with `RadioBrowser::set_results`.
    RadioSearch {
        seq: u64,
        params: crate::radio::browser::SearchParams,
    },
    /// Radio browser › left list entry picked: load list number `seq` and
    /// answer with `RadioBrowser::set_results`.
    RadioList {
        seq: u64,
        list: RadioList,
    },
    /// Play the station (double click, Enter, menu › Play; never an HLS one).
    RadioPlay(crate::radio::browser::Station),
    /// Station menu › Add to current playlist.
    RadioAdd(crate::radio::browser::Station),
    /// The station's star was set (`true`) or cleared; the window shows it
    /// already, the application keeps it and confirms with `set_favorites`.
    RadioFavorite(crate::radio::browser::Station, bool),
    /// Station menu › Open homepage: the URL.
    RadioHomepage(String),
    /// Station menu › Copy stream URL: the URL for the clipboard.
    RadioCopyUrl(String),
    /// Preferences › Integrations: settings to keep or an account step (§16).
    Integrations(prefs_integrations::IntegrationAction),
    /// Preferences › OK / Apply: the edited values of every page except Library
    /// and Integrations (they have their own actions). The application keeps them
    /// (`config.toml`, `state.toml`) and applies what changed at once.
    PrefsSave(Box<PrefsValues>),
    /// Preferences: a button that acts at once (not kept with OK / Apply).
    Prefs(PrefsCmd),
    /// DSP Manager (Faz 33): the chain, the switches, the convolver or the chain
    /// presets changed; the application keeps them and applies them at once.
    DspChanged(Box<dsp_manager::DspState>),
    /// DSP Manager › Configure…: open the effect's own window.
    DspConfigure(crate::audio::dsp::chain::Effect),
    /// Vinyl restoration (Faz 48): click or hum removal settings changed; the
    /// application keeps them and applies them at once.
    RestorationChanged(restoration::RestorationState),
    /// DSP Manager › Browse…: pick an impulse response file (answered with
    /// `DspManager::file_chosen`).
    ConvolverBrowse,
    /// The generic parameter window of a VST3 plugin (Faz 38): a parameter's
    /// new normalized value.
    Vst3Param {
        id: crate::audio::vst3::Tuid,
        param: u32,
        value: f64,
    },
}

/// What the Preferences window edits and keeps with OK / Apply (§17.2): the
/// settings (`config.toml`) and the two values that live in `state.toml`
/// because the §17.1 schema has no key for them.
#[derive(Clone, Debug, PartialEq)]
pub struct PrefsValues {
    pub settings: crate::config::Settings,
    /// Advanced › Log level.
    pub log_level: crate::util::log::Level,
    /// Playback › keep "Stop after current" on after it has stopped playback
    /// (and across restarts) instead of clearing it.
    pub keep_stop_after_current: bool,
    /// Tagging › the quick tag preset being edited (Faz 45): window state,
    /// never kept and never a change ([`UiIndex`] values are all equal).
    pub quick_sel: UiIndex,
}

/// An index the pages keep with the values (the preset being edited) that
/// never makes two [`PrefsValues`] differ: OK / Apply and the dirty check
/// see only what is kept.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiIndex(pub usize);

impl PartialEq for UiIndex {
    fn eq(&self, _: &UiIndex) -> bool {
        true
    }
}

/// Preferences buttons that act at once (§17.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrefsCmd {
    /// General › Register file types (HKCU, §16).
    RegisterFileTypes,
    /// General › Unregister file types.
    UnregisterFileTypes,
    /// DSP › Open equalizer…
    OpenEqualizer,
    /// Lyrics › global lyrics folder › Browse…; the folder comes back with
    /// `PrefsWindow::set_lyrics_folder`.
    PickLyricsFolder,
    /// Lyrics › Clear cache.
    ClearLyricsCache,
    /// Album Art › Clear cache.
    ClearArtCache,
    /// Radio › Clear recently played.
    ClearRadioRecent,
    /// Radio › Export favorites… (M3U8, save dialog).
    ExportRadioFavorites,
    /// Advanced › Open data folder.
    OpenDataFolder,
    /// Advanced › Back up… and Restore… (Faz 37; also `Cmd::Backup`,
    /// `Cmd::Restore`).
    Backup,
    Restore,
    /// Advanced › Reset all settings (the application asks first).
    ResetAllSettings,
    /// Output › ASIO › Control panel… of the chosen driver (Faz 34).
    AsioControlPanel,
    /// Display › Formatting › Reset: the format string back to its default
    /// (done by the window itself, Faz 36).
    ResetFormat(crate::ui::formats::FormatKind),
    /// Tagging › quick tags (Faz 45): a new preset, removing or moving the
    /// one being edited. The window does these itself (the list is kept with
    /// OK / Apply).
    QuickAdd,
    QuickRemove,
    QuickUp,
    QuickDown,
    /// DSP › VST3 (Faz 38): these act at once on `[dsp] vst3_*` and the plugin
    /// host. Add folder… (a folder picker), Remove the `n`th folder, the common
    /// folder's checkbox, Scan now, Re-enable a blacklist entry (by key).
    Vst3AddFolder,
    Vst3RemoveFolder(usize),
    Vst3SystemFolder(bool),
    Vst3Scan,
    Vst3Unblock(String),
    /// Display › Colors and Fonts (Faz 42): the edited appearance changed;
    /// every window shows it at once (`PrefsWindow::appearance`), Cancel
    /// takes the saved one back.
    PreviewAppearance,
    /// Colors and Fonts › Import… / Export… a colour scheme (`.toml`).
    ImportScheme,
    ExportScheme,
}

/// The Radio browser's left list (§14.2).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RadioList {
    Favorites,
    TopClicks,
    TopVotes,
    /// Recently played.
    Recent,
}

/// What dialogs need from the application while handling an event.
pub struct Env<'a> {
    pub gfx: &'a Gfx,
    pub t: &'a Tokens,
    pub software: bool,
}

/// Window, render target and size of a dialog.
pub struct DialogWin {
    pub win: WindowId,
    target: Option<HwndTarget>,
    pub scale: f32,
    pub w: i32,
    pub h: i32,
}

impl DialogWin {
    /// Creates the (hidden) dialog window; `client` and `min` are 96-DPI sizes.
    pub fn create(
        owner: WindowId,
        title: &str,
        client: (i32, i32),
        min: (i32, i32),
        resizable: bool,
        t: &Tokens,
    ) -> Option<DialogWin> {
        Self::create_kind(
            owner,
            title,
            client,
            min,
            WindowKind::Dialog { resizable },
            t,
        )
    }

    /// [`DialogWin::create`] with another window kind (the Lyrics tool window).
    pub fn create_kind(
        owner: WindowId,
        title: &str,
        client: (i32, i32),
        min: (i32, i32),
        kind: WindowKind,
        t: &Tokens,
    ) -> Option<DialogWin> {
        let win = window::create(&WindowSpec {
            kind,
            title,
            owner: Some(owner),
            client_size: client,
            min_client: min,
            popup_rect: None,
        })
        .map_err(|e| crate::log_error!("dialog window: {e}"))
        .ok()?;
        win.set_titlebar_theme(t.dark, Some(t.caption));
        let (w, h) = win.client_size();
        Some(DialogWin {
            win,
            target: None,
            scale: win.scale(),
            w,
            h,
        })
    }

    pub fn draw(&mut self, gfx: &Gfx, software: bool, f: impl FnOnce(&Canvas)) {
        if self.target.is_none() {
            self.target = gfx.hwnd_target(self.win, software).ok();
        }
        let Some(t) = &self.target else {
            return;
        };
        if t.draw(gfx, f) == DrawOutcome::Recreate {
            self.target = None;
            self.win.invalidate();
        }
    }

    pub fn resized(&mut self, w: i32, h: i32) {
        self.w = w;
        self.h = h;
        if let Some(t) = &self.target {
            t.resize(w, h);
        }
        self.win.invalidate();
    }

    /// The theme changed: title bar colours and a repaint.
    pub fn retheme(&self, t: &Tokens) {
        self.win.set_titlebar_theme(t.dark, Some(t.caption));
        self.win.invalidate();
    }

    pub fn px(&self, v: i32) -> i32 {
        crate::geom::px(v, self.scale)
    }
}

/// A row of push buttons with hover / press / keyboard focus state.
#[derive(Default)]
pub struct Buttons {
    pub labels: Vec<&'static str>,
    pub rects: Vec<Rect>,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    /// Index of the default button (Enter), drawn with an `accent` border.
    pub default: Option<usize>,
    pub disabled: Vec<bool>,
}

impl Buttons {
    pub fn new(labels: &[&'static str], default: Option<usize>) -> Buttons {
        Buttons {
            labels: labels.to_vec(),
            default,
            disabled: vec![false; labels.len()],
            ..Default::default()
        }
    }

    /// Right-aligned in `row`.
    pub fn layout(&mut self, gfx: &Gfx, row: Rect, scale: f32) {
        self.rects = controls::button_row(gfx, &self.labels, row, scale);
    }

    pub fn at(&self, x: i32, y: i32) -> Option<usize> {
        self.rects
            .iter()
            .position(|r| r.contains(x, y))
            .filter(|&i| !self.disabled.get(i).copied().unwrap_or(false))
    }

    pub fn draw(&self, cx: &Ctx, focused: Option<usize>) {
        for (i, (r, label)) in self.rects.iter().zip(self.labels.iter()).enumerate() {
            let look = ButtonLook {
                hover: self.hover == Some(i),
                pressed: self.pressed == Some(i) && self.hover == Some(i),
                focused: focused == Some(i),
                default: self.default == Some(i),
                disabled: self.disabled.get(i).copied().unwrap_or(false),
            };
            controls::draw_button(cx, *r, label, look);
        }
    }

    /// Mouse moved: returns true when the hover changed.
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        let h = self.at(x, y);
        std::mem::replace(&mut self.hover, h) != h
    }

    /// Mouse released: the clicked button, if the press started on it.
    pub fn release(&mut self, x: i32, y: i32) -> Option<usize> {
        let p = self.pressed.take()?;
        (self.at(x, y) == Some(p)).then_some(p)
    }
}

/// Native EDIT colours (on `bg`), font and dark mode for a dialog's text box.
pub fn style_edit(
    edit: &mut crate::sys::edit::Edit,
    owner: WindowId,
    t: &Tokens,
    scale: f32,
    bg: Color,
) {
    owner.set_child_edit_colors(t.text, bg);
    edit.set_font_px((crate::ui::draw::BASE_PX * scale).round() as i32);
    edit.set_dark(t.dark);
}

/// A popup menu of a dialog (Properties › Tools): the dialog captures the mouse
/// and feeds the menu its input in client coordinates; the menu draws itself in
/// a borderless popup window.
pub struct DialogMenu {
    pub stack: Stack,
    win: WindowId,
    owner: WindowId,
    target: Option<HwndTarget>,
}

impl DialogMenu {
    /// Opens `menu` below `anchor` (client rectangle of `owner`), or above it
    /// when the work area ends first.
    pub fn open(
        owner: WindowId,
        menu: Menu,
        anchor: Rect,
        keyboard: bool,
        env: &Env,
        scale: f32,
    ) -> Option<DialogMenu> {
        Self::open_anchored(owner, menu, Anchor::Below(anchor), keyboard, env, scale)
    }

    /// Opens `menu` with its top-left corner at `at` (client point of `owner`:
    /// a context menu), flipped left / up when the work area ends first.
    pub fn open_at(
        owner: WindowId,
        menu: Menu,
        at: (i32, i32),
        keyboard: bool,
        env: &Env,
        scale: f32,
    ) -> Option<DialogMenu> {
        Self::open_anchored(owner, menu, Anchor::At(at.0, at.1), keyboard, env, scale)
    }

    fn open_anchored(
        owner: WindowId,
        menu: Menu,
        anchor: Anchor,
        keyboard: bool,
        env: &Env,
        scale: f32,
    ) -> Option<DialogMenu> {
        let (ox, oy) = owner.client_to_screen(0, 0);
        let wr = owner.window_rect();
        let work = window::work_area_at(wr.x + wr.w / 2, wr.y + wr.h / 2).offset(-ox, -oy);
        let measure = |t: &str, wt: u16| env.gfx.measure(t, font(scale, wt));
        let mut stack = Stack::open(menu, anchor, work, scale, &measure);
        if keyboard {
            stack = stack.with_keyboard();
        }
        let r = stack.levels.first()?.layout.rect.offset(ox, oy);
        let win = window::create(&WindowSpec {
            kind: WindowKind::Popup { transparent: false },
            title: "",
            owner: Some(owner),
            client_size: (1, 1),
            min_client: (0, 0),
            popup_rect: Some(r),
        })
        .map_err(|e| crate::log_error!("menu popup: {e}"))
        .ok()?;
        win.set_popup_rect(r, true);
        owner.set_capture();
        Some(DialogMenu {
            stack,
            win,
            owner,
            target: None,
        })
    }

    /// The popup window.
    pub fn win(&self) -> WindowId {
        self.win
    }

    pub fn paint(&mut self, env: &Env) {
        let Some(level) = self.stack.levels.first() else {
            return;
        };
        if self.target.is_none() {
            self.target = env.gfx.hwnd_target(self.win, env.software).ok();
        }
        let Some(t) = &self.target else {
            return;
        };
        let r = level.layout.rect;
        let local = level.layout.translated(-r.x, -r.y);
        let (tokens, scale, keyboard) = (env.t, self.stack.scale, self.stack.keyboard);
        if t.draw(env.gfx, |c| {
            let cx = Ctx::new(c, tokens, scale);
            menu::draw(&cx, &level.menu, &local, level.hot, keyboard);
        }) == DrawOutcome::Recreate
        {
            self.target = None;
            self.win.invalidate();
        }
    }

    /// Feeds an event of the owner window: `None` when the menu does not use
    /// it, else what happened (redraws are done here).
    pub fn on_event(&mut self, env: &Env, ev: &window::Event) -> Option<Outcome> {
        use window::{Event, MouseButton};
        let scale = self.stack.scale;
        let measure = |t: &str, wt: u16| env.gfx.measure(t, font(scale, wt));
        let out = match *ev {
            Event::MouseMove { x, y, .. } => self.stack.mouse_move(x, y),
            Event::MouseDown {
                button: MouseButton::Left | MouseButton::Right,
                x,
                y,
                ..
            } => self.stack.mouse_down(x, y, &measure),
            Event::MouseUp {
                button: MouseButton::Left | MouseButton::Right,
                x,
                y,
                ..
            } => self.stack.mouse_up(x, y),
            Event::KeyDown { vk, .. } => match self.stack.key(vk, &measure) {
                Outcome::Prev | Outcome::Next => Outcome::None,
                o => o,
            },
            Event::Char(c) => self.stack.char(c, &measure),
            Event::CaptureLost | Event::KillFocus | Event::Activate(false) => Outcome::Close,
            _ => return None,
        };
        if out == Outcome::Redraw {
            self.win.invalidate();
        }
        Some(out)
    }

    /// Destroys the popup and gives the mouse back.
    pub fn close(self) {
        self.win.destroy();
        if self.owner.has_capture() {
            WindowId::release_capture();
        }
    }
}
