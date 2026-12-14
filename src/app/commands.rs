//! Command identities shared by menus, keyboard shortcuts, the toolbar,
//! remote commands and the shortcut editor (§6.1, §17.1 `[shortcuts]`).

use super::model::Order;
use crate::config::settings::Shortcuts;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Cmd {
    // File
    Open,
    AddFiles,
    AddFolder,
    AddLocation,
    NewPlaylist,
    LoadPlaylist,
    SavePlaylist,
    /// File › Backup… and Restore… (Faz 37).
    Backup,
    Restore,
    Preferences,
    Exit,
    // Edit
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    InvertSelection,
    Remove,
    Crop,
    RemoveDead,
    RemoveDuplicates,
    SortArtist,
    SortAlbum,
    SortTitle,
    SortTrackNumber,
    SortPath,
    SortRandomize,
    SortReverse,
    // View
    LayoutClassic,
    LayoutAdvanced,
    /// Faz 20: the custom layout ([`crate::ui::layout_c`]).
    LayoutCustom,
    /// View › Layout › Customize…: the panel picker.
    CustomizeLayout,
    ThemeSystem,
    ThemeLight,
    ThemeDark,
    Lyrics,
    /// View › Mini player (Faz 24): the mini player window.
    MiniPlayer,
    /// View › Toolbar (Faz 41): shows or hides the toolbar.
    ToolbarVisible,
    StatusBar,
    /// View › Waveform seekbar (Faz 25).
    WaveformSeekbar,
    /// View › Album grid (Faz 35): the album grid in place of the playlist.
    AlbumGrid,
    /// View › Playlist manager (Faz 40): docked beside the playlist in
    /// layouts A and B.
    PlaylistManager,
    AlwaysOnTop,
    /// View › Customize toolbar… (Faz 41): Preferences › Display › Toolbar.
    CustomizeToolbar,
    // Playback
    Play,
    Pause,
    PlayPause,
    Stop,
    Previous,
    Next,
    Random,
    SetOrder(Order),
    StopAfterCurrent,
    /// Playback › Stop after › Current album (Faz 43).
    StopAfterAlbum,
    /// Playback › Stop after › End of queue (Faz 43).
    StopAfterQueue,
    /// Playback › Stop after › Stop on error (Faz 43).
    StopOnError,
    /// Playback › A-B loop › Set A / Set B and loop / Clear A-B loop (Faz 43).
    AbSetA,
    AbSetB,
    AbClear,
    /// Playback › Seek › Intro scan (Faz 43).
    IntroScan,
    /// Playback › Sleep timer: pause after n minutes (0 = off; Faz 24).
    Sleep(u16),
    /// Playback › Sleep timer › End of current track.
    SleepAfterTrack,
    /// Library › Smart playlists: preset n of `SMART_PLAYLISTS` (Faz 24).
    SmartPlaylist(u8),
    /// Library › Tagging › Import ratings and play counts from tags (Faz 24).
    ImportTagStats,
    /// Library › Tagging › Write ratings and play counts to tags (Faz 24).
    ExportTagStats,
    /// Library › Tagging › Write external tags to files (Faz 47).
    ExportExternalTags,
    /// Library › Tagging › Clear external tags (Faz 47).
    ClearExternalTags,
    /// Playback › Chapters › chapter n of the playing track (Faz 24).
    Chapter(u16),
    /// Playback › Chapters › Next chapter.
    NextChapter,
    /// Faz 29: similar-artist radio of the playing track / the selection.
    ArtistRadio,
    ArtistRadioSelection,
    /// Playback › Chapters › Previous chapter.
    PreviousChapter,
    CursorFollowsPlayback,
    /// Playback speed in percent (75, 100, 125, 150).
    Speed(u16),
    SpeedCustom,
    Equalizer,
    /// Playback › Parametric EQ… (Faz 26).
    ParametricEq,
    /// Playback › Headphone crossfeed: on / off (Faz 26).
    Crossfeed,
    /// Playback › DSP Manager… (Faz 33).
    DspManager,
    OutputDefault,
    /// Output device by index in the enumerated list.
    OutputDevice(u16),
    /// ASIO driver by index in the installed list (Faz 34).
    OutputAsio(u16),
    Exclusive,
    SeekBack,
    SeekForward,
    // Library
    LibrarySearch,
    RadioBrowser,
    Rescan,
    ConfigureFolders,
    /// Library › Health center… (Faz 23).
    HealthCenter,
    /// Library › Organize library files… (Faz 22).
    OrganizeLibrary,
    /// Library › Listening statistics… (Faz 29).
    ListeningStats,
    /// Playback › Play audio CD (Faz 39): the disc in drive n of the CD drive
    /// list.
    PlayCd(u8),
    /// Library › Rip audio CD… (Faz 39): the disc in drive n.
    RipCd(u8),
    RgScanTracks,
    RgScanAlbums,
    RgRemove,
    AutoTrackNumber,
    FormatFromFileName,
    /// Library › Tagging › Bulk tag editor… (Faz 28).
    BulkTagEditor,
    /// Quick tag preset N (0-based, `[[tagging.quick]]`, Faz 45) for the
    /// selected rows (Edit › Quick tags, the row menu, `tags.quick.N+1`).
    QuickTag(u8),
    /// Quick tag preset N for the tracks of the library tree's node (not
    /// bindable).
    TreeQuickTag(u8),
    /// Edit › Quick tags › Edit quick tags…: Preferences › Tagging.
    EditQuickTags,
    /// Library › Tagging › Analyze BPM and key… (Faz 44).
    AnalyzeBpmKey,
    /// Properties › Tools › Capitalize (not bindable: it acts on the window's fields).
    Capitalize,
    /// Equalizer window › preset list: preset N of the window's list (not bindable).
    EqPreset(u16),
    /// Parametric EQ window › an open combo list (filter type, crossfeed
    /// preset): entry N of that list (not bindable).
    PeqChoice(u16),
    /// DSP Manager › chain preset list: preset N (not bindable).
    DspChoice(u16),
    /// Radio browser › station menu entry N (not bindable): 0 Play, 1 Add to
    /// current playlist, 2 favourite on / off, 3 Open homepage, 4 Copy stream URL.
    RadioMenu(u8),
    /// Preferences › an open combo list: entry N of that list (not bindable).
    PrefsChoice(u16),
    /// Bulk tag editor › an open combo list: entry N of that list (not bindable).
    BulkChoice(u16),
    LyricsSearch,
    LyricsSaveLrc,
    LyricsEmbed,
    LyricsEdit,
    /// Lyrics panel menu (§13.4): offset +0.5 s / −0.5 s / back to 0.
    LyricsOffsetUp,
    LyricsOffsetDown,
    LyricsOffsetReset,
    /// The lyrics lines as text, without times.
    LyricsCopy,
    /// Lyrics text size: 0 Small, 1 Medium, 2 Large.
    LyricsFont(u8),
    /// Lyrics alignment: 0 Left, 1 Center.
    LyricsAlign(u8),
    /// Looks the lyrics up again (LRCLIB is asked even when the cache answers).
    LyricsReload,
    /// A visualization panel's context menu (Faz 32; not bindable).
    Vis(crate::ui::vis::VisCmd),
    // Help
    CheckUpdates,
    About,
    /// Opens the release page of the update in the status bar (§16; not bindable).
    UpdatePage,
    // Playlist rows / context menu
    PlayFocused,
    AddToQueue,
    ShowInExplorer,
    SendToNew,
    /// Send the selection to playlist N.
    SendTo(u16),
    /// Rating 1–5, 0 = clear.
    Rate(u8),
    Properties,
    /// Convert the selection to another format (Faz 21).
    Convert,
    /// Move, copy or rename the selection's files by their tags (Faz 22).
    Organize,
    // Tabs
    RenamePlaylist,
    ClosePlaylist,
    NextTab,
    PrevTab,
    NewAutoplaylist,
    DuplicatePlaylist,
    SavePlaylistAs,
    // Volume
    VolumeUp,
    VolumeDown,
    /// Mutes, or brings the volume back to where it was (Faz 41: the toolbar's
    /// Mute button).
    Mute,
    // Columns
    ToggleColumn(u8),
    ResetColumns,
    /// Shows or hides user-defined column `id` (Faz 19).
    ToggleCustomColumn(u32),
    /// Opens the custom column window for a new column.
    NewCustomColumn,
    /// Opens the custom column window for user-defined column `id`.
    EditCustomColumn(u32),
    /// Deletes user-defined column `id` (from every layout).
    DeleteCustomColumn(u32),
    // Art panel
    SaveCover,
    CopyCover,
    EmbedCover,
    // Library tree (B)
    /// Replace the active playlist with the selected node's tracks.
    TreeSendCurrent,
    /// Append the selected node's tracks to the active playlist.
    TreeAddCurrent,
    /// A new playlist named after the selected node.
    TreeSendNew,
    /// Fill "Library Selection" and play it.
    TreePlay,
    /// Tree view by index in `library::tree::View::ALL`.
    TreeView(u8),
    // Filter panel (Faz 32b)
    /// Fill "Library Selection" with the tracks the filter lists let through
    /// and play it.
    FilterPlay,
    /// Replace the active playlist with those tracks.
    FilterSendCurrent,
    /// Append them to the active playlist.
    FilterAddCurrent,
    /// A new playlist named after the lowest selection.
    FilterSendNew,
    /// The field (index in `library::facets::Field::ALL`) of the list whose
    /// header menu is open.
    FilterField(u8),
    FilterAddList,
    FilterRemoveList,
    // Album grid (Faz 35; its context menu, not bindable)
    /// Fill "Library Selection" with the selected albums' tracks and play it.
    GridPlay,
    /// Append those tracks to the active playlist.
    GridAddCurrent,
    /// A new playlist named after the selected albums.
    GridSendNew,
    /// Show the first selected album's first file in Explorer.
    GridShowInExplorer,
    /// Sort the grid by `library::albums::Sort::ALL[n]`.
    GridSort(u8),
    /// Tiles of `widgets::albumgrid::TileSize::ALL[n]`.
    GridSize(u8),
    // Playlist manager (Faz 40; its context menu, not bindable)
    /// Play the active playlist from its first track.
    ManagerPlay,
    /// Order the rows by `widgets::plman::Sort::ALL[n]`.
    ManagerSort(u8),
    /// Edit query…: the autoplaylist window for the active autoplaylist.
    EditAutoplaylist,
    // Tray
    ShowWindow,
    // Plugins (Faz 30)
    /// Runs custom command N of `[[plugins.command]]`, chosen in the menu of
    /// `CommandPlace` (not bindable: the list is the user's own).
    CustomCommand(u16, CommandPlace),
}

/// Where a custom command was chosen; it decides the tracks the command gets.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CommandPlace {
    /// The playlist row context menu: the selected rows.
    Row,
    /// The library tree context menu: the tracks under the node.
    Tree,
    /// The Playback menu: the playing track.
    Playback,
}

/// Commands that can be bound to shortcuts, with their config ids (§17.1).
pub const BINDABLE: &[(Cmd, &str)] = &[
    (Cmd::Open, "file.open"),
    (Cmd::AddFiles, "file.add_files"),
    (Cmd::AddFolder, "file.add_folder"),
    (Cmd::AddLocation, "file.add_location"),
    (Cmd::NewPlaylist, "file.new_playlist"),
    (Cmd::LoadPlaylist, "file.load_playlist"),
    (Cmd::SavePlaylist, "file.save_playlist"),
    (Cmd::Backup, "file.backup"),
    (Cmd::Restore, "file.restore"),
    (Cmd::Preferences, "file.preferences"),
    (Cmd::Exit, "file.exit"),
    (Cmd::Undo, "edit.undo"),
    (Cmd::Redo, "edit.redo"),
    (Cmd::Cut, "edit.cut"),
    (Cmd::Copy, "edit.copy"),
    (Cmd::Paste, "edit.paste"),
    (Cmd::SelectAll, "edit.select_all"),
    (Cmd::InvertSelection, "edit.invert_selection"),
    (Cmd::Remove, "edit.remove"),
    (Cmd::Crop, "edit.crop"),
    (Cmd::RemoveDead, "edit.remove_dead"),
    (Cmd::RemoveDuplicates, "edit.remove_duplicates"),
    (Cmd::SortArtist, "edit.sort_artist"),
    (Cmd::SortAlbum, "edit.sort_album"),
    (Cmd::SortTitle, "edit.sort_title"),
    (Cmd::SortTrackNumber, "edit.sort_tracknumber"),
    (Cmd::SortPath, "edit.sort_path"),
    (Cmd::SortRandomize, "edit.sort_randomize"),
    (Cmd::SortReverse, "edit.sort_reverse"),
    (Cmd::LayoutClassic, "view.layout_classic"),
    (Cmd::LayoutAdvanced, "view.layout_advanced"),
    (Cmd::LayoutCustom, "view.layout_custom"),
    (Cmd::CustomizeLayout, "view.customize_layout"),
    (Cmd::ThemeSystem, "view.theme_system"),
    (Cmd::ThemeLight, "view.theme_light"),
    (Cmd::ThemeDark, "view.theme_dark"),
    (Cmd::Lyrics, "view.lyrics"),
    (Cmd::MiniPlayer, "view.mini_player"),
    (Cmd::ToolbarVisible, "view.toolbar"),
    (Cmd::StatusBar, "view.status_bar"),
    (Cmd::WaveformSeekbar, "view.waveform_seekbar"),
    (Cmd::AlbumGrid, "view.album_grid"),
    (Cmd::PlaylistManager, "view.playlist_manager"),
    (Cmd::AlwaysOnTop, "view.always_on_top"),
    (Cmd::CustomizeToolbar, "view.customize_toolbar"),
    (Cmd::Play, "playback.play"),
    (Cmd::Pause, "playback.pause"),
    (Cmd::PlayPause, "playback.playpause"),
    (Cmd::Stop, "playback.stop"),
    (Cmd::Previous, "playback.previous"),
    (Cmd::Next, "playback.next"),
    (Cmd::Random, "playback.random"),
    (Cmd::PlayCd(0), "playback.play_cd"),
    (Cmd::SetOrder(Order::Default), "playback.order_default"),
    (
        Cmd::SetOrder(Order::RepeatPlaylist),
        "playback.order_repeat_playlist",
    ),
    (
        Cmd::SetOrder(Order::RepeatTrack),
        "playback.order_repeat_track",
    ),
    (Cmd::SetOrder(Order::Shuffle), "playback.order_shuffle"),
    (Cmd::ArtistRadio, "playback.artist_radio"),
    (Cmd::ArtistRadioSelection, "list.artist_radio"),
    (
        Cmd::SetOrder(Order::SmartShuffle),
        "playback.order_smart_shuffle",
    ),
    (Cmd::StopAfterCurrent, "playback.stop_after_current"),
    (Cmd::StopAfterAlbum, "playback.stop_after_album"),
    (Cmd::StopAfterQueue, "playback.stop_after_queue"),
    (Cmd::StopOnError, "playback.stop_on_error"),
    (Cmd::AbSetA, "playback.ab_set_a"),
    (Cmd::AbSetB, "playback.ab_set_b"),
    (Cmd::AbClear, "playback.ab_clear"),
    (Cmd::IntroScan, "playback.intro_scan"),
    (Cmd::Sleep(0), "playback.sleep_off"),
    (Cmd::Sleep(15), "playback.sleep_15"),
    (Cmd::Sleep(30), "playback.sleep_30"),
    (Cmd::Sleep(45), "playback.sleep_45"),
    (Cmd::Sleep(60), "playback.sleep_60"),
    (Cmd::Sleep(90), "playback.sleep_90"),
    (Cmd::SleepAfterTrack, "playback.sleep_after_track"),
    (Cmd::NextChapter, "playback.next_chapter"),
    (Cmd::PreviousChapter, "playback.previous_chapter"),
    (Cmd::SmartPlaylist(0), "library.smart_most_played"),
    (Cmd::SmartPlaylist(1), "library.smart_recently_added"),
    (Cmd::SmartPlaylist(2), "library.smart_never_played"),
    (Cmd::SmartPlaylist(3), "library.smart_top_rated"),
    (Cmd::SmartPlaylist(4), "library.smart_recently_played"),
    (Cmd::SmartPlaylist(5), "library.smart_forgotten"),
    (Cmd::ImportTagStats, "library.import_tag_stats"),
    (Cmd::ExportTagStats, "library.export_tag_stats"),
    (Cmd::ExportExternalTags, "library.export_external_tags"),
    (Cmd::ClearExternalTags, "library.clear_external_tags"),
    (Cmd::CursorFollowsPlayback, "playback.cursor_follows"),
    (Cmd::Speed(75), "playback.speed_075"),
    (Cmd::Speed(100), "playback.speed_100"),
    (Cmd::Speed(125), "playback.speed_125"),
    (Cmd::Speed(150), "playback.speed_150"),
    (Cmd::Equalizer, "playback.equalizer"),
    (Cmd::ParametricEq, "playback.parametric_eq"),
    (Cmd::Crossfeed, "playback.crossfeed"),
    (Cmd::DspManager, "playback.dsp_manager"),
    (Cmd::Exclusive, "playback.exclusive"),
    (Cmd::SeekBack, "playback.seek_back"),
    (Cmd::SeekForward, "playback.seek_forward"),
    (Cmd::VolumeUp, "playback.volume_up"),
    (Cmd::VolumeDown, "playback.volume_down"),
    (Cmd::Mute, "playback.mute"),
    (Cmd::LibrarySearch, "library.search"),
    (Cmd::RadioBrowser, "library.radio"),
    (Cmd::Rescan, "library.rescan"),
    (Cmd::ConfigureFolders, "library.configure"),
    (Cmd::HealthCenter, "library.health_center"),
    (Cmd::OrganizeLibrary, "library.organize"),
    (Cmd::ListeningStats, "library.statistics"),
    (Cmd::RipCd(0), "library.rip_cd"),
    (Cmd::RgScanTracks, "library.rg_scan_tracks"),
    (Cmd::RgScanAlbums, "library.rg_scan_albums"),
    (Cmd::RgRemove, "library.rg_remove"),
    (Cmd::AutoTrackNumber, "library.auto_track_number"),
    (Cmd::FormatFromFileName, "library.format_from_file_name"),
    (Cmd::BulkTagEditor, "library.bulk_tag_editor"),
    (Cmd::AnalyzeBpmKey, "library.analyze_bpm_key"),
    (Cmd::LyricsSearch, "library.lyrics_search"),
    (Cmd::LyricsSaveLrc, "library.lyrics_save"),
    (Cmd::LyricsEmbed, "library.lyrics_embed"),
    (Cmd::LyricsEdit, "library.lyrics_edit"),
    (Cmd::CheckUpdates, "help.check_updates"),
    (Cmd::About, "help.about"),
    (Cmd::PlayFocused, "list.play_focused"),
    (Cmd::AddToQueue, "list.add_to_queue"),
    (Cmd::Properties, "list.properties"),
    (Cmd::ShowInExplorer, "list.show_in_explorer"),
    (Cmd::Convert, "list.convert"),
    (Cmd::Organize, "list.organize"),
    (Cmd::RenamePlaylist, "playlist.rename"),
    (Cmd::ClosePlaylist, "playlist.close"),
    (Cmd::NextTab, "playlist.next_tab"),
    (Cmd::PrevTab, "playlist.prev_tab"),
    (Cmd::Rate(1), "list.rate_1"),
    (Cmd::Rate(2), "list.rate_2"),
    (Cmd::Rate(3), "list.rate_3"),
    (Cmd::Rate(4), "list.rate_4"),
    (Cmd::Rate(5), "list.rate_5"),
    (Cmd::Rate(0), "list.rate_clear"),
    // Faz 45: the quick tag presets, by position.
    (Cmd::QuickTag(0), "tags.quick.1"),
    (Cmd::QuickTag(1), "tags.quick.2"),
    (Cmd::QuickTag(2), "tags.quick.3"),
    (Cmd::QuickTag(3), "tags.quick.4"),
    (Cmd::QuickTag(4), "tags.quick.5"),
    (Cmd::QuickTag(5), "tags.quick.6"),
    (Cmd::QuickTag(6), "tags.quick.7"),
    (Cmd::QuickTag(7), "tags.quick.8"),
    (Cmd::QuickTag(8), "tags.quick.9"),
    (Cmd::QuickTag(9), "tags.quick.10"),
    (Cmd::QuickTag(10), "tags.quick.11"),
    (Cmd::QuickTag(11), "tags.quick.12"),
    (Cmd::QuickTag(12), "tags.quick.13"),
    (Cmd::QuickTag(13), "tags.quick.14"),
    (Cmd::QuickTag(14), "tags.quick.15"),
    (Cmd::QuickTag(15), "tags.quick.16"),
    (Cmd::QuickTag(16), "tags.quick.17"),
    (Cmd::QuickTag(17), "tags.quick.18"),
    (Cmd::QuickTag(18), "tags.quick.19"),
    (Cmd::QuickTag(19), "tags.quick.20"),
    (Cmd::EditQuickTags, "tags.edit_quick"),
];

/// Default key bindings (§6.1). Global shortcuts default to none.
pub const DEFAULT_SHORTCUTS: &[(&str, Cmd)] = &[
    ("Ctrl+O", Cmd::Open),
    ("Ctrl+U", Cmd::AddLocation),
    ("Ctrl+N", Cmd::NewPlaylist),
    ("Ctrl+S", Cmd::SavePlaylist),
    ("Ctrl+P", Cmd::Preferences),
    ("Ctrl+Z", Cmd::Undo),
    ("Ctrl+Y", Cmd::Redo),
    ("Ctrl+X", Cmd::Cut),
    ("Ctrl+C", Cmd::Copy),
    ("Ctrl+V", Cmd::Paste),
    ("Ctrl+A", Cmd::SelectAll),
    ("Del", Cmd::Remove),
    ("Ctrl+L", Cmd::Lyrics),
    ("Ctrl+G", Cmd::AlbumGrid),
    ("Ctrl+M", Cmd::PlaylistManager),
    ("Space", Cmd::Pause),
    ("Ctrl+Left", Cmd::Previous),
    ("Ctrl+Right", Cmd::Next),
    ("Ctrl+E", Cmd::Equalizer),
    ("Alt+Left", Cmd::SeekBack),
    ("Alt+Right", Cmd::SeekForward),
    ("Ctrl+F", Cmd::LibrarySearch),
    ("Ctrl+R", Cmd::RadioBrowser),
    ("Enter", Cmd::PlayFocused),
    ("Ctrl+Q", Cmd::AddToQueue),
    ("Alt+Enter", Cmd::Properties),
    ("F2", Cmd::RenamePlaylist),
    ("Ctrl+W", Cmd::ClosePlaylist),
    ("Ctrl+Tab", Cmd::NextTab),
    ("Ctrl+Shift+Tab", Cmd::PrevTab),
    ("Ctrl+Up", Cmd::VolumeUp),
    ("Ctrl+Down", Cmd::VolumeDown),
    ("Ctrl+1", Cmd::Rate(1)),
    ("Ctrl+2", Cmd::Rate(2)),
    ("Ctrl+3", Cmd::Rate(3)),
    ("Ctrl+4", Cmd::Rate(4)),
    ("Ctrl+5", Cmd::Rate(5)),
    ("Ctrl+0", Cmd::Rate(0)),
];

impl Cmd {
    pub fn id(self) -> Option<&'static str> {
        BINDABLE.iter().find(|(c, _)| *c == self).map(|(_, id)| *id)
    }

    pub fn from_id(id: &str) -> Option<Cmd> {
        BINDABLE.iter().find(|(_, i)| *i == id).map(|(c, _)| *c)
    }
}

/// A key chord: virtual key + modifiers. `win` (the Windows key) is only
/// seen by global hotkeys: window key messages carry no Windows-key state.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Chord {
    pub vk: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

/// Key names of chords (`Chord::label`); letters, digits and F1–F24 are named
/// by themselves. Only keys that mean the same on every keyboard layout are
/// named (`VK_OEM_PLUS`, `_MINUS`, `_COMMA` and `_PERIOD` are; the other OEM
/// keys are not), so a chord reads the same everywhere.
const NAMED_KEYS: &[(&str, u16)] = &[
    ("Space", 0x20),
    ("Enter", 0x0D),
    ("Tab", 0x09),
    ("Esc", 0x1B),
    ("Backspace", 0x08),
    ("Del", 0x2E),
    ("Ins", 0x2D),
    ("Home", 0x24),
    ("End", 0x23),
    ("PgUp", 0x21),
    ("PgDn", 0x22),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Plus", 0xBB),
    ("Minus", 0xBD),
    ("Comma", 0xBC),
    ("Period", 0xBE),
    ("Pause", 0x13),
    ("Num0", 0x60),
    ("Num1", 0x61),
    ("Num2", 0x62),
    ("Num3", 0x63),
    ("Num4", 0x64),
    ("Num5", 0x65),
    ("Num6", 0x66),
    ("Num7", 0x67),
    ("Num8", 0x68),
    ("Num9", 0x69),
    ("NumMultiply", 0x6A),
    ("NumAdd", 0x6B),
    ("NumSubtract", 0x6D),
    ("NumDecimal", 0x6E),
    ("NumDivide", 0x6F),
    ("MediaPlayPause", 0xB3),
    ("MediaNext", 0xB0),
    ("MediaPrev", 0xB1),
    ("MediaStop", 0xB2),
];

/// Other spellings `Chord::parse` accepts (hand-written config files).
const KEY_ALIASES: &[(&str, u16)] = &[
    ("Delete", 0x2E),
    ("Insert", 0x2D),
    ("Escape", 0x1B),
    ("Return", 0x0D),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
];

impl Chord {
    /// `"Ctrl+Shift+Tab"`, `"Win+Alt+P"`: modifiers in any order, then a key.
    pub fn parse(s: &str) -> Option<Chord> {
        let mut c = Chord::default();
        for part in s.split('+').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => c.ctrl = true,
                "shift" => c.shift = true,
                "alt" => c.alt = true,
                "win" | "windows" => c.win = true,
                "" => return None,
                _ => {
                    c.vk = key_from_name(part)?;
                }
            }
        }
        if c.vk == 0 {
            None
        } else {
            Some(c)
        }
    }

    /// The chord as menus, the shortcut editor and `config.toml` write it:
    /// `Win+`, `Ctrl+`, `Shift+`, `Alt+`, then the key.
    pub fn label(&self) -> String {
        let mut s = String::new();
        if self.win {
            s.push_str("Win+");
        }
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        s.push_str(&key_name(self.vk));
        s
    }

    /// The key has a name, so the chord can be written and read back.
    pub fn is_named(&self) -> bool {
        Chord::parse(&self.label()) == Some(*self)
    }
}

fn key_from_name(name: &str) -> Option<u16> {
    if let Some((_, vk)) = NAMED_KEYS
        .iter()
        .chain(KEY_ALIASES)
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
    {
        return Some(*vk);
    }
    let up = name.to_ascii_uppercase();
    let b = up.as_bytes();
    if b.len() == 1 && (b[0].is_ascii_uppercase() || b[0].is_ascii_digit()) {
        return Some(b[0] as u16);
    }
    if let Some(n) = up.strip_prefix('F').and_then(|d| d.parse::<u16>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x70 + n - 1);
        }
    }
    None
}

pub fn key_name(vk: u16) -> String {
    if let Some((n, _)) = NAMED_KEYS.iter().find(|(_, v)| *v == vk) {
        return n.to_string();
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk as u8).to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        _ => format!("#{vk}"),
    }
}

/// Active key map: chord → command.
#[derive(Clone, Debug, Default)]
pub struct KeyMap {
    pub bindings: Vec<(Chord, Cmd)>,
    /// Global (system-wide) bindings registered with `RegisterHotKey`.
    pub global: Vec<(Chord, Cmd)>,
}

/// A `[shortcuts]` table entry: its chord and command (`None`: the entry
/// removes the chord's binding), or why it is skipped.
pub fn parse_entry(chord: &str, command: &str) -> Result<(Chord, Option<Cmd>), String> {
    let Some(c) = Chord::parse(chord) else {
        return Err(format!("\"{chord}\" is not a key combination"));
    };
    let command = command.trim();
    if command.is_empty() {
        return Ok((c, None));
    }
    match Cmd::from_id(command) {
        Some(cmd) => Ok((c, Some(cmd))),
        None => Err(format!("\"{command}\" is not a command")),
    }
}

impl KeyMap {
    pub fn defaults() -> KeyMap {
        KeyMap {
            bindings: DEFAULT_SHORTCUTS
                .iter()
                .filter_map(|(k, c)| Chord::parse(k).map(|ch| (ch, *c)))
                .collect(),
            global: Vec::new(),
        }
    }

    /// The key map `[shortcuts]` describes (§17.1): the defaults (§6.1); each
    /// table entry then binds its chord to its command, or unbinds the chord
    /// when the command is empty; `global` entries become the global hotkeys,
    /// and their chords also work in the window when nothing else has them.
    /// Entries that name no key or no command are skipped; the second list
    /// describes them (for the log).
    pub fn from_shortcuts(s: &Shortcuts) -> (KeyMap, Vec<String>) {
        let mut keys = KeyMap::defaults();
        let mut bad = Vec::new();
        for (chord, command) in &s.keys {
            match parse_entry(chord, command) {
                Ok((c, cmd)) => keys.set(c, cmd),
                Err(why) => bad.push(format!("shortcuts: {why}; ignored")),
            }
        }
        let (global, global_bad) = super::hotkeys::bindings_from_settings(s);
        bad.extend(global_bad);
        for &(c, cmd) in &global {
            if keys.lookup(c).is_none() {
                keys.bindings.push((c, cmd));
            }
        }
        keys.global = global;
        (keys, bad)
    }

    /// Binds `chord` to `cmd` in place of what it had (`None`: unbinds it).
    pub fn set(&mut self, chord: Chord, cmd: Option<Cmd>) {
        self.bindings.retain(|(c, _)| *c != chord);
        if let Some(cmd) = cmd {
            self.bindings.push((chord, cmd));
        }
    }

    pub fn lookup(&self, ch: Chord) -> Option<Cmd> {
        self.bindings
            .iter()
            .find(|(c, _)| *c == ch)
            .map(|(_, cmd)| *cmd)
    }

    /// Shortcut label shown in menus (first binding of the command).
    pub fn label_for(&self, cmd: Cmd) -> String {
        self.bindings
            .iter()
            .find(|(_, c)| *c == cmd)
            .map(|(ch, _)| ch.label())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords() {
        let c = Chord::parse("Ctrl+Shift+Tab");
        assert_eq!(
            c,
            Some(Chord {
                vk: 0x09,
                ctrl: true,
                shift: true,
                alt: false,
                win: false
            })
        );
        assert_eq!(c.map(|c| c.label()).as_deref(), Some("Ctrl+Shift+Tab"));
        assert_eq!(Chord::parse("F2").map(|c| c.vk), Some(0x71));
        assert_eq!(Chord::parse("Ctrl+O").map(|c| c.vk), Some(b'O' as u16));
        assert_eq!(Chord::parse("Ctrl+"), None);
        assert_eq!(Chord::parse("Bogus"), None);
    }

    #[test]
    fn chords_round_trip_through_their_labels() {
        // Every named key, with every modifier combination, reads back the same.
        let keys = NAMED_KEYS
            .iter()
            .map(|(_, vk)| *vk)
            .chain((0x30..=0x39).chain(0x41..=0x5A).chain(0x70..=0x87));
        for vk in keys {
            for m in 0..16u8 {
                let c = Chord {
                    vk,
                    ctrl: m & 1 != 0,
                    shift: m & 2 != 0,
                    alt: m & 4 != 0,
                    win: m & 8 != 0,
                };
                assert!(c.is_named(), "{c:?}");
                assert_eq!(Chord::parse(&c.label()), Some(c), "{}", c.label());
            }
        }
        // Modifiers in any order and case; the label puts them in one order.
        let c = Chord::parse("alt+WIN+p").unwrap();
        assert_eq!(c.label(), "Win+Alt+P");
        assert!(c.win && c.alt && !c.ctrl && !c.shift);
        assert_eq!(
            Chord::parse("Shift+Ctrl+Num5")
                .map(|c| c.label())
                .as_deref(),
            Some("Ctrl+Shift+Num5")
        );
        // Other spellings of hand-written files.
        assert_eq!(
            Chord::parse("Delete").map(|c| c.label()).as_deref(),
            Some("Del")
        );
        assert_eq!(
            Chord::parse("Ctrl+PageDown").map(|c| c.label()).as_deref(),
            Some("Ctrl+PgDn")
        );
        // Keys without a name cannot be written.
        let oem = Chord {
            vk: 0xBA,
            ctrl: true,
            ..Chord::default()
        };
        assert!(!oem.is_named());
        assert_eq!(oem.label(), "Ctrl+#186");
        assert_eq!(Chord::parse("Ctrl+#186"), None);
        assert_eq!(Chord::parse("Ctrl+Win"), None);
    }

    fn shortcuts(keys: &[(&str, &str)], global: &[&str]) -> Shortcuts {
        Shortcuts {
            keys: keys
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            global: global.iter().map(|g| g.to_string()).collect(),
        }
    }

    #[test]
    fn key_map_from_the_settings() {
        let chord = |s: &str| Chord::parse(s).unwrap();
        // Nothing set: the defaults.
        let (k, bad) = KeyMap::from_shortcuts(&Shortcuts::default());
        assert_eq!(k.bindings, KeyMap::defaults().bindings);
        assert!(k.global.is_empty() && bad.is_empty());

        let s = shortcuts(
            &[
                ("Ctrl+K", "file.open"),
                ("Ctrl+O", ""),
                ("ctrl+shift+l", "view.lyrics"),
                ("Space", "playback.playpause"),
                ("Ctrl+Bogus", "file.exit"),
                ("Ctrl+J", "file.nothing"),
                ("F9", " "),
            ],
            &[
                "Ctrl+Alt+P:playback.playpause",
                "Ctrl+Alt+Q:no.such",
                "Win+Alt+N:playback.next",
                "Ctrl+E:playback.stop",
            ],
        );
        let (k, bad) = KeyMap::from_shortcuts(&s);
        // Moved, removed, added and rebound chords.
        assert_eq!(k.lookup(chord("Ctrl+K")), Some(Cmd::Open));
        assert_eq!(k.lookup(chord("Ctrl+O")), None);
        assert_eq!(k.lookup(chord("Ctrl+Shift+L")), Some(Cmd::Lyrics));
        assert_eq!(k.lookup(chord("Ctrl+L")), Some(Cmd::Lyrics));
        assert_eq!(k.lookup(chord("Space")), Some(Cmd::PlayPause));
        assert_eq!(k.label_for(Cmd::Open), "Ctrl+K");
        assert_eq!(k.label_for(Cmd::Pause), "");
        // Invalid entries are skipped and named.
        assert_eq!(k.lookup(chord("Ctrl+J")), None);
        assert_eq!(k.lookup(chord("F9")), None);
        assert_eq!(
            bad,
            [
                "shortcuts: \"Ctrl+Bogus\" is not a key combination; ignored",
                "shortcuts: \"file.nothing\" is not a command; ignored",
                "shortcuts.global: \"no.such\" is not a command; ignored",
            ]
        );
        // Global hotkeys; their chords work in the window unless taken there.
        assert_eq!(
            k.global,
            [
                (chord("Ctrl+Alt+P"), Cmd::PlayPause),
                (chord("Win+Alt+N"), Cmd::Next),
                (chord("Ctrl+E"), Cmd::Stop),
            ]
        );
        assert_eq!(k.lookup(chord("Ctrl+Alt+P")), Some(Cmd::PlayPause));
        assert_eq!(k.lookup(chord("Ctrl+E")), Some(Cmd::Equalizer));
        assert_eq!(k.label_for(Cmd::Next), "Ctrl+Right");
        assert_eq!(k.label_for(Cmd::PlayPause), "Space");
    }

    #[test]
    fn defaults_and_ids() {
        let k = KeyMap::defaults();
        assert_eq!(k.label_for(Cmd::Open), "Ctrl+O");
        assert_eq!(k.label_for(Cmd::Pause), "Space");
        assert_eq!(Cmd::Open.id(), Some("file.open"));
        assert_eq!(Cmd::from_id("playback.playpause"), Some(Cmd::PlayPause));
        assert_eq!(k.bindings.len(), DEFAULT_SHORTCUTS.len());
        // Every bindable id is unique.
        let mut ids: Vec<_> = BINDABLE.iter().map(|(_, i)| *i).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), BINDABLE.len());
    }
}
