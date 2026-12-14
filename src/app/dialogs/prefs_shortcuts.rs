//! Preferences › Keyboard Shortcuts (§17.2, §16, §6.1): every command that can
//! have a shortcut, as Command · Shortcut · Global. Select a row, then Press
//! keys… (or Enter, F2, a double click) and press the new chord; Esc cancels,
//! plain Tab leaves. A chord another command has moves here only when it is
//! pressed a second time. Remove clears the row's shortcut, Reset all brings
//! back the defaults, Global makes the row's chord a system-wide hotkey (the
//! ones Windows refuses are named on the error line). Kept with OK / Apply as
//! `[shortcuts]`.

use super::Buttons;
use crate::app::commands::{parse_entry, Chord, Cmd, KeyMap, BINDABLE};
use crate::app::hotkeys;
use crate::config::settings::Shortcuts;
use crate::geom::{px, Rect};
use crate::i18n::Lang;
use crate::sys::d2d::Gfx;
use crate::sys::window::Mods;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::widgets::controls::{self, CheckLook, BUTTON_H, CHECK_BOX};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};
use std::collections::BTreeMap;

const HEADER_H: i32 = 20;
const ROW_H: i32 = 19;
const SCROLL_W: i32 = 12;
const CELL_PAD: i32 = 6;
const GAP: i32 = 6;
/// A message line under the buttons.
const LINE_H: i32 = 20;
const SHORTCUT_W: i32 = 150;
const GLOBAL_W: i32 = 60;

/// Press keys… · Remove · Reset all; like every text of the page, read at
/// layout and paint time (§18).
fn button_labels() -> [&'static str; 3] {
    [
        t!("shortcuts.press"),
        t!("shortcuts.remove"),
        t!("shortcuts.reset_all"),
    ]
}

const VK_BACK: u32 = 0x08;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;
const VK_DELETE: u32 = 0x2E;
const VK_F2: u32 = 0x71;
const VK_F4: u16 = 0x73;
const VK_F10: u16 = 0x79;

const FILE: &str = "menu.file.title";
const EDIT: &str = "menu.edit.title";
const VIEW: &str = "menu.view.title";
const PLAYBACK: &str = "menu.playback.title";
const LIBRARY: &str = "menu.library.title";
const HELP: &str = "menu.help.title";
const SORT: &str = "menu.edit.sort";
const LAYOUT: &str = "menu.view.layout";
const THEME: &str = "menu.view.theme";
const ORDER: &str = "menu.playback.order";
const SPEED: &str = "menu.playback.speed";
const SLEEP: &str = "menu.playback.sleep";
const SMART: &str = "menu.library.smart";
const CHAPTERS: &str = "menu.playback.chapters";
const SEEK: &str = "menu.playback.seek";
const STOP_AFTER: &str = "menu.playback.stop_after";
const AB: &str = "menu.playback.ab_loop";
const RG: &str = "menu.replaygain.title";
const TAGGING: &str = "menu.tagging.title";
const LYRICS: &str = "menu.lyrics.title";
const PLAYLIST: &str = "shortcuts.playlist";
const TAB: &str = "shortcuts.tab";
const RATING: &str = "menu.context.rating";
const QUICK: &str = "menu.edit.quick_tags";

/// Readable names of the bindable commands: the menu path, as text keys of the
/// menus (shown without `&` and `…`); commands without a menu item are named
/// after the menu they belong with (Playback) or the place they act on
/// (Playlist rows, Tab). A part without letters (a speed) is shown as it is.
const NAMES: &[(&str, &[&str])] = &[
    ("file.open", &[FILE, "menu.file.open"]),
    ("file.add_files", &[FILE, "menu.file.add_files"]),
    ("file.add_folder", &[FILE, "menu.file.add_folder"]),
    ("file.add_location", &[FILE, "menu.file.add_location"]),
    ("file.new_playlist", &[FILE, "menu.new_playlist"]),
    ("file.load_playlist", &[FILE, "menu.file.load_playlist"]),
    ("file.save_playlist", &[FILE, "menu.file.save_playlist"]),
    ("file.backup", &[FILE, "menu.file.backup"]),
    ("file.restore", &[FILE, "menu.file.restore"]),
    ("file.preferences", &[FILE, "menu.file.preferences"]),
    ("file.exit", &[FILE, "menu.file.exit"]),
    ("edit.undo", &[EDIT, "menu.edit.undo"]),
    ("edit.redo", &[EDIT, "menu.edit.redo"]),
    ("edit.cut", &[EDIT, "menu.edit.cut"]),
    ("edit.copy", &[EDIT, "menu.copy"]),
    ("edit.paste", &[EDIT, "menu.edit.paste"]),
    ("edit.select_all", &[EDIT, "menu.edit.select_all"]),
    (
        "edit.invert_selection",
        &[EDIT, "menu.edit.invert_selection"],
    ),
    ("edit.remove", &[EDIT, "menu.edit.remove"]),
    ("edit.crop", &[EDIT, "menu.edit.crop"]),
    ("edit.remove_dead", &[EDIT, "menu.edit.remove_dead"]),
    (
        "edit.remove_duplicates",
        &[EDIT, "menu.edit.remove_duplicates"],
    ),
    ("edit.sort_artist", &[EDIT, SORT, "menu.edit.sort_artist"]),
    ("edit.sort_album", &[EDIT, SORT, "menu.edit.sort_album"]),
    ("edit.sort_title", &[EDIT, SORT, "menu.edit.sort_title"]),
    (
        "edit.sort_tracknumber",
        &[EDIT, SORT, "menu.edit.sort_track_number"],
    ),
    ("edit.sort_path", &[EDIT, SORT, "menu.edit.sort_path"]),
    (
        "edit.sort_randomize",
        &[EDIT, SORT, "menu.edit.sort_randomize"],
    ),
    ("edit.sort_reverse", &[EDIT, SORT, "menu.edit.sort_reverse"]),
    (
        "view.layout_classic",
        &[VIEW, LAYOUT, "menu.view.layout_classic"],
    ),
    (
        "view.layout_advanced",
        &[VIEW, LAYOUT, "menu.view.layout_advanced"],
    ),
    (
        "view.layout_custom",
        &[VIEW, LAYOUT, "menu.view.layout_custom"],
    ),
    (
        "view.customize_layout",
        &[VIEW, LAYOUT, "menu.view.customize_layout"],
    ),
    (
        "view.theme_system",
        &[VIEW, THEME, "menu.view.theme_system"],
    ),
    ("view.theme_light", &[VIEW, THEME, "menu.view.theme_light"]),
    ("view.theme_dark", &[VIEW, THEME, "menu.view.theme_dark"]),
    ("view.lyrics", &[VIEW, "menu.view.lyrics"]),
    ("view.mini_player", &[VIEW, "menu.view.mini_player"]),
    ("view.toolbar", &[VIEW, "menu.view.toolbar"]),
    ("view.status_bar", &[VIEW, "menu.view.status_bar"]),
    (
        "view.waveform_seekbar",
        &[VIEW, "menu.view.waveform_seekbar"],
    ),
    ("view.album_grid", &[VIEW, "menu.view.album_grid"]),
    (
        "view.playlist_manager",
        &[VIEW, "menu.view.playlist_manager"],
    ),
    ("view.always_on_top", &[VIEW, "menu.view.always_on_top"]),
    (
        "view.customize_toolbar",
        &[VIEW, "menu.view.customize_toolbar"],
    ),
    ("playback.play", &[PLAYBACK, "menu.play"]),
    ("playback.pause", &[PLAYBACK, "menu.playback.pause"]),
    ("playback.playpause", &[PLAYBACK, "shortcuts.play_pause"]),
    ("playback.stop", &[PLAYBACK, "menu.stop"]),
    ("playback.previous", &[PLAYBACK, "menu.previous"]),
    ("playback.next", &[PLAYBACK, "menu.next"]),
    ("playback.random", &[PLAYBACK, "menu.playback.random"]),
    (
        "playback.play_cd",
        &[PLAYBACK, "menu.playback.play_cd_menu"],
    ),
    (
        "playback.order_default",
        &[PLAYBACK, ORDER, "menu.playback.order_default"],
    ),
    (
        "playback.order_repeat_playlist",
        &[PLAYBACK, ORDER, "menu.playback.order_repeat_playlist"],
    ),
    (
        "playback.order_repeat_track",
        &[PLAYBACK, ORDER, "menu.playback.order_repeat_track"],
    ),
    (
        "playback.order_shuffle",
        &[PLAYBACK, ORDER, "menu.playback.order_shuffle"],
    ),
    (
        "playback.order_smart_shuffle",
        &[PLAYBACK, ORDER, "menu.playback.order_smart_shuffle"],
    ),
    (
        "playback.artist_radio",
        &[PLAYBACK, "menu.playback.artist_radio"],
    ),
    (
        "list.artist_radio",
        &[PLAYLIST, "menu.context.artist_radio"],
    ),
    (
        "playback.stop_after_current",
        &[PLAYBACK, STOP_AFTER, "menu.playback.stop_after_current"],
    ),
    (
        "playback.stop_after_album",
        &[PLAYBACK, STOP_AFTER, "menu.playback.stop_after_album"],
    ),
    (
        "playback.stop_after_queue",
        &[PLAYBACK, STOP_AFTER, "menu.playback.stop_after_queue"],
    ),
    (
        "playback.stop_on_error",
        &[PLAYBACK, STOP_AFTER, "menu.playback.stop_on_error"],
    ),
    (
        "playback.ab_set_a",
        &[PLAYBACK, AB, "menu.playback.ab_set_a"],
    ),
    (
        "playback.ab_set_b",
        &[PLAYBACK, AB, "menu.playback.ab_set_b"],
    ),
    (
        "playback.ab_clear",
        &[PLAYBACK, AB, "menu.playback.ab_clear"],
    ),
    (
        "playback.intro_scan",
        &[PLAYBACK, SEEK, "menu.playback.intro_scan"],
    ),
    (
        "playback.cursor_follows",
        &[PLAYBACK, "menu.playback.cursor_follows"],
    ),
    (
        "playback.sleep_off",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_off"],
    ),
    (
        "playback.sleep_15",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_15"],
    ),
    (
        "playback.sleep_30",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_30"],
    ),
    (
        "playback.sleep_45",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_45"],
    ),
    (
        "playback.sleep_60",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_60"],
    ),
    (
        "playback.sleep_90",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_90"],
    ),
    (
        "playback.sleep_after_track",
        &[PLAYBACK, SLEEP, "menu.playback.sleep_after_track"],
    ),
    (
        "playback.next_chapter",
        &[PLAYBACK, CHAPTERS, "menu.playback.next_chapter"],
    ),
    (
        "playback.previous_chapter",
        &[PLAYBACK, CHAPTERS, "menu.playback.previous_chapter"],
    ),
    ("playback.speed_075", &[PLAYBACK, SPEED, "0.75\u{00D7}"]),
    ("playback.speed_100", &[PLAYBACK, SPEED, "1.00\u{00D7}"]),
    ("playback.speed_125", &[PLAYBACK, SPEED, "1.25\u{00D7}"]),
    ("playback.speed_150", &[PLAYBACK, SPEED, "1.50\u{00D7}"]),
    ("playback.equalizer", &[PLAYBACK, "menu.playback.equalizer"]),
    (
        "playback.parametric_eq",
        &[PLAYBACK, "menu.playback.parametric_eq"],
    ),
    ("playback.crossfeed", &[PLAYBACK, "menu.playback.crossfeed"]),
    (
        "playback.dsp_manager",
        &[PLAYBACK, "menu.playback.dsp_manager"],
    ),
    ("playback.exclusive", &[PLAYBACK, "menu.playback.exclusive"]),
    (
        "playback.seek_back",
        &[PLAYBACK, SEEK, "menu.playback.seek_back"],
    ),
    (
        "playback.seek_forward",
        &[PLAYBACK, SEEK, "menu.playback.seek_forward"],
    ),
    ("playback.volume_up", &[PLAYBACK, "shortcuts.volume_up"]),
    ("playback.volume_down", &[PLAYBACK, "shortcuts.volume_down"]),
    ("playback.mute", &[PLAYBACK, "shortcuts.mute"]),
    ("library.search", &[LIBRARY, "menu.library.search"]),
    ("library.radio", &[LIBRARY, "menu.library.radio"]),
    ("library.rescan", &[LIBRARY, "menu.library.rescan"]),
    ("library.configure", &[LIBRARY, "menu.library.configure"]),
    (
        "library.health_center",
        &[LIBRARY, "menu.library.health_center"],
    ),
    ("library.organize", &[LIBRARY, "menu.library.organize"]),
    ("library.statistics", &[LIBRARY, "menu.library.statistics"]),
    ("library.rip_cd", &[LIBRARY, "menu.library.rip_cd_menu"]),
    (
        "library.smart_most_played",
        &[LIBRARY, SMART, "menu.smart.most_played"],
    ),
    (
        "library.smart_recently_added",
        &[LIBRARY, SMART, "menu.smart.recently_added"],
    ),
    (
        "library.smart_never_played",
        &[LIBRARY, SMART, "menu.smart.never_played"],
    ),
    (
        "library.smart_top_rated",
        &[LIBRARY, SMART, "menu.smart.top_rated"],
    ),
    (
        "library.smart_recently_played",
        &[LIBRARY, SMART, "menu.smart.recently_played"],
    ),
    (
        "library.smart_forgotten",
        &[LIBRARY, SMART, "menu.smart.forgotten"],
    ),
    (
        "library.rg_scan_tracks",
        &[LIBRARY, RG, "menu.replaygain.scan_tracks"],
    ),
    (
        "library.rg_scan_albums",
        &[LIBRARY, RG, "menu.replaygain.scan_albums"],
    ),
    (
        "library.rg_remove",
        &[LIBRARY, RG, "menu.replaygain.remove"],
    ),
    (
        "library.auto_track_number",
        &[LIBRARY, TAGGING, "menu.tagging.auto_track_number"],
    ),
    (
        "library.format_from_file_name",
        &[LIBRARY, TAGGING, "menu.tagging.format_from_file_name"],
    ),
    (
        "library.bulk_tag_editor",
        &[LIBRARY, TAGGING, "menu.tagging.bulk_tag_editor"],
    ),
    (
        "library.analyze_bpm_key",
        &[LIBRARY, TAGGING, "menu.tagging.analyze_bpm_key"],
    ),
    (
        "library.import_tag_stats",
        &[LIBRARY, TAGGING, "menu.tagging.import_stats"],
    ),
    (
        "library.export_tag_stats",
        &[LIBRARY, TAGGING, "menu.tagging.export_stats"],
    ),
    (
        "library.export_external_tags",
        &[LIBRARY, TAGGING, "menu.tagging.export_external"],
    ),
    (
        "library.clear_external_tags",
        &[LIBRARY, TAGGING, "menu.tagging.clear_external"],
    ),
    (
        "library.lyrics_search",
        &[LIBRARY, LYRICS, "menu.lyrics.search"],
    ),
    (
        "library.lyrics_save",
        &[LIBRARY, LYRICS, "menu.lyrics.save_lrc"],
    ),
    (
        "library.lyrics_embed",
        &[LIBRARY, LYRICS, "menu.lyrics.embed"],
    ),
    (
        "library.lyrics_edit",
        &[LIBRARY, LYRICS, "menu.lyrics.edit"],
    ),
    ("help.check_updates", &[HELP, "menu.help.check_updates"]),
    ("help.about", &[HELP, "menu.help.about"]),
    ("list.play_focused", &[PLAYLIST, "menu.play"]),
    (
        "list.add_to_queue",
        &[PLAYLIST, "menu.context.add_to_queue"],
    ),
    ("list.properties", &[PLAYLIST, "menu.context.properties"]),
    (
        "list.show_in_explorer",
        &[PLAYLIST, "menu.context.show_in_explorer"],
    ),
    ("list.convert", &[PLAYLIST, "menu.context.convert"]),
    ("list.organize", &[PLAYLIST, "menu.context.organize"]),
    ("playlist.rename", &[TAB, "menu.context.rename"]),
    ("playlist.close", &[TAB, "menu.context.close_playlist"]),
    ("playlist.next_tab", &[TAB, "shortcuts.next_tab"]),
    ("playlist.prev_tab", &[TAB, "shortcuts.prev_tab"]),
    ("list.rate_1", &[PLAYLIST, RATING, "shortcuts.stars_1"]),
    ("list.rate_2", &[PLAYLIST, RATING, "shortcuts.stars_2"]),
    ("list.rate_3", &[PLAYLIST, RATING, "shortcuts.stars_3"]),
    ("list.rate_4", &[PLAYLIST, RATING, "shortcuts.stars_4"]),
    ("list.rate_5", &[PLAYLIST, RATING, "shortcuts.stars_5"]),
    (
        "list.rate_clear",
        &[PLAYLIST, RATING, "menu.context.rating_clear"],
    ),
    ("tags.quick.1", &[EDIT, QUICK, "1"]),
    ("tags.quick.2", &[EDIT, QUICK, "2"]),
    ("tags.quick.3", &[EDIT, QUICK, "3"]),
    ("tags.quick.4", &[EDIT, QUICK, "4"]),
    ("tags.quick.5", &[EDIT, QUICK, "5"]),
    ("tags.quick.6", &[EDIT, QUICK, "6"]),
    ("tags.quick.7", &[EDIT, QUICK, "7"]),
    ("tags.quick.8", &[EDIT, QUICK, "8"]),
    ("tags.quick.9", &[EDIT, QUICK, "9"]),
    ("tags.quick.10", &[EDIT, QUICK, "10"]),
    ("tags.quick.11", &[EDIT, QUICK, "11"]),
    ("tags.quick.12", &[EDIT, QUICK, "12"]),
    ("tags.quick.13", &[EDIT, QUICK, "13"]),
    ("tags.quick.14", &[EDIT, QUICK, "14"]),
    ("tags.quick.15", &[EDIT, QUICK, "15"]),
    ("tags.quick.16", &[EDIT, QUICK, "16"]),
    ("tags.quick.17", &[EDIT, QUICK, "17"]),
    ("tags.quick.18", &[EDIT, QUICK, "18"]),
    ("tags.quick.19", &[EDIT, QUICK, "19"]),
    ("tags.quick.20", &[EDIT, QUICK, "20"]),
    (
        "tags.edit_quick",
        &[EDIT, QUICK, "menu.edit.quick_tags_edit"],
    ),
];

/// A menu label as part of a name: without the `&` marker and the `…`.
fn plain(label: &str) -> String {
    crate::ui::menu::parse_label(label)
        .0
        .replace('\u{2026}', "")
}

/// The readable name of command id `id` in the interface language (the id
/// itself when it has none).
pub fn name(id: &str) -> String {
    name_in(crate::i18n::lang(), id)
}

/// The readable name of command id `id` in `lang`.
pub fn name_in(lang: Lang, id: &str) -> String {
    NAMES
        .iter()
        .find(|(i, _)| *i == id)
        .map(|(_, path)| {
            let parts: Vec<String> = path
                .iter()
                .map(|k| plain(crate::i18n::text_in(lang, k)))
                .collect();
            parts.join(" \u{203A} ")
        })
        .unwrap_or_else(|| id.to_string())
}

/// The name of row `r` (a command of `BINDABLE`).
fn row_name(r: usize) -> String {
    BINDABLE.get(r).map(|(_, id)| name(id)).unwrap_or_default()
}

/// The row (index into `BINDABLE`) of a command.
fn row_of(cmd: Cmd) -> Option<usize> {
    BINDABLE.iter().position(|(c, _)| *c == cmd)
}

/// The row of command id `id`.
pub fn row_of_id(id: &str) -> Option<usize> {
    BINDABLE.iter().position(|(_, i)| *i == id)
}

// ----- rules ----------------------------------------------------------------

/// Modifier keys alone (Shift, Ctrl, Alt, the Windows keys; both sides).
fn is_modifier(vk: u32) -> bool {
    matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// Keys that type text in the playlist (type to find) and in text boxes:
/// letters, digits, the numeric keypad, Plus, Comma, Minus and Period.
fn types_text(vk: u16) -> bool {
    matches!(vk, 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBB..=0xBE)
}

/// Why `c` cannot be a shortcut, if it cannot (README §6.1; the keys Windows
/// and the main window use before shortcuts are looked up, controller
/// `key_down`).
pub fn refusal(c: Chord) -> Option<String> {
    if !c.is_named() {
        return Some(t!("shortcuts.no_name").to_string());
    }
    let plain = !c.ctrl && !c.alt && !c.win;
    let vk = c.vk;
    let why = if vk == VK_F4 && c.alt && !c.ctrl && !c.win {
        t!("shortcuts.closes_window")
    } else if vk == VK_SPACE as u16 && c.alt && !c.ctrl && !c.win {
        t!("shortcuts.window_menu")
    } else if vk == VK_F10 && plain && !c.shift {
        t!("shortcuts.menu_bar")
    } else if vk == VK_F10 && plain {
        t!("shortcuts.context_menu")
    } else if types_text(vk) && plain {
        t!("shortcuts.types_text")
    } else if matches!(
        u32::from(vk),
        VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
    ) && !c.alt
        && !c.win
        && !(c.ctrl && matches!(u32::from(vk), VK_UP | VK_DOWN))
    {
        t!("shortcuts.moves_in_lists")
    } else if vk == VK_SPACE as u16 && c.ctrl && !c.alt && !c.win {
        t!("shortcuts.selects_rows")
    } else {
        return None;
    };
    Some(crate::i18n::format(why, &[("chord", &c.label())]))
}

/// Whether `c` can be a global hotkey: it needs Ctrl, Alt or the Windows key,
/// except the media keys and F13–F24, which no program types with.
pub fn global_allowed(c: Chord) -> bool {
    c.ctrl || c.alt || c.win || matches!(c.vk, 0xB0..=0xB3 | 0x7C..=0x87)
}

fn global_refused(c: Chord) -> String {
    t!("shortcuts.not_global", chord = c.label())
}

// ----- the editor's copy of [shortcuts] ---------------------------------------

/// A chord of a command, and whether it is also a global hotkey.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub chord: Chord,
    pub global: bool,
}

/// The editor's copy of `[shortcuts]`: the chords of each command (rows in
/// `BINDABLE` order) and the entries it does not understand, which are
/// written back as they were.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Model {
    rows: Vec<Vec<Binding>>,
    other_keys: BTreeMap<String, String>,
    other_global: Vec<String>,
}

impl Model {
    /// What `[shortcuts]` gives each command: the defaults with the table's
    /// entries (as `KeyMap::from_shortcuts` reads them), then the global
    /// hotkeys. A global chord another command has in the window goes to the
    /// global one (the hotkey is what runs); a second global entry for a chord
    /// is dropped (it could never be registered).
    pub fn from_settings(s: &Shortcuts) -> Model {
        let mut m = Model {
            rows: vec![Vec::new(); BINDABLE.len()],
            ..Model::default()
        };
        let mut map = KeyMap::defaults();
        for (chord, command) in &s.keys {
            match parse_entry(chord, command) {
                Ok((c, cmd)) => map.set(c, cmd),
                Err(_) => {
                    m.other_keys.insert(chord.clone(), command.clone());
                }
            }
        }
        for (chord, cmd) in map.bindings {
            if let Some(r) = row_of(cmd) {
                m.rows[r].push(Binding {
                    chord,
                    global: false,
                });
            }
        }
        for entry in &s.global {
            let parsed = entry.rsplit_once(':').and_then(|(c, k)| {
                let cmd = Cmd::from_id(k.trim())?;
                Some((Chord::parse(c.trim())?, row_of(cmd)?))
            });
            let Some((chord, r)) = parsed else {
                m.other_global.push(entry.clone());
                continue;
            };
            if m.rows
                .iter()
                .flatten()
                .any(|b| b.chord == chord && b.global)
            {
                continue;
            }
            for row in &mut m.rows {
                row.retain(|b| b.chord != chord);
            }
            m.rows[r].push(Binding {
                chord,
                global: true,
            });
        }
        m
    }

    /// The default shortcuts (§6.1), no global hotkeys.
    pub fn defaults() -> Model {
        Model::from_settings(&Shortcuts::default())
    }

    /// `[shortcuts]` for this copy: the chords that differ from the defaults
    /// (a removed default chord is written with an empty command) and the
    /// global hotkeys. A global chord no default uses needs no table entry:
    /// global chords work in the window as well.
    pub fn to_settings(&self) -> Shortcuts {
        let mut keys = self.other_keys.clone();
        let defaults = KeyMap::defaults().bindings;
        for (chord, cmd) in &defaults {
            match self.find(*chord) {
                Some((r, _)) if BINDABLE[r].0 == *cmd => {}
                Some((r, _)) => {
                    keys.insert(chord.label(), BINDABLE[r].1.to_string());
                }
                None => {
                    keys.insert(chord.label(), String::new());
                }
            }
        }
        let mut global = self.other_global.clone();
        for (r, row) in self.rows.iter().enumerate() {
            let id = BINDABLE[r].1;
            let mut sorted = row.clone();
            sorted.sort_by_key(|b| b.chord.label());
            for b in sorted {
                if b.global {
                    global.push(format!("{}:{id}", b.chord.label()));
                } else if !defaults.iter().any(|(c, _)| *c == b.chord) {
                    keys.insert(b.chord.label(), id.to_string());
                }
            }
        }
        Shortcuts { keys, global }
    }

    /// The bindings of row `r`.
    pub fn row(&self, r: usize) -> &[Binding] {
        self.rows.get(r).map(Vec::as_slice).unwrap_or_default()
    }

    /// The row holding `chord`, and its binding there.
    fn find(&self, chord: Chord) -> Option<(usize, Binding)> {
        self.rows
            .iter()
            .enumerate()
            .find_map(|(r, row)| row.iter().find(|b| b.chord == chord).map(|b| (r, *b)))
    }

    /// The row whose command has `chord`.
    pub fn owner(&self, chord: Chord) -> Option<usize> {
        self.find(chord).map(|(r, _)| r)
    }

    /// Row `r` gets `chord` as its only shortcut; whoever had it loses it.
    pub fn assign(&mut self, r: usize, chord: Chord, global: bool) {
        for row in &mut self.rows {
            row.retain(|b| b.chord != chord);
        }
        if let Some(row) = self.rows.get_mut(r) {
            *row = vec![Binding { chord, global }];
        }
    }

    /// Row `r` has no shortcut any more.
    pub fn clear(&mut self, r: usize) {
        if let Some(row) = self.rows.get_mut(r) {
            row.clear();
        }
    }

    /// Any chord of row `r` is a global hotkey (its Global box is ticked).
    pub fn is_global(&self, r: usize) -> bool {
        self.row(r).iter().any(|b| b.global)
    }

    pub fn set_global(&mut self, r: usize, on: bool) {
        if let Some(row) = self.rows.get_mut(r) {
            for b in row {
                b.global = on;
            }
        }
    }

    /// The Shortcut column of row `r`.
    pub fn label(&self, r: usize) -> String {
        let labels: Vec<String> = self.row(r).iter().map(|b| b.chord.label()).collect();
        labels.join(", ")
    }

    /// `chord` is a global hotkey of some command.
    fn has_global(&self, chord: Chord) -> bool {
        self.find(chord).is_some_and(|(_, b)| b.global)
    }
}

// ----- the page ---------------------------------------------------------------

/// A focusable control of the page.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum KeyItem {
    List,
    Press,
    Remove,
    Reset,
}

const BUTTON_ITEMS: [KeyItem; 3] = [KeyItem::Press, KeyItem::Remove, KeyItem::Reset];

/// Waiting for the new chord of a row.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Capture {
    row: usize,
    /// The modifiers held now (shown while no key is pressed); `vk` is 0.
    held: Chord,
    /// A chord another command has, pressed once: pressed again, it moves.
    pending: Option<Chord>,
}

#[derive(Clone, Copy, Debug, Default)]
struct PageLayout {
    list: Rect,
    header: Rect,
    rows: Rect,
    sb: Option<Rect>,
    shortcut_w: i32,
    global_w: i32,
    lines: [Rect; 2],
    error: Rect,
}

/// A line under the buttons; put in words when painted, so that it follows
/// the interface language (§18).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Msg {
    /// Waiting for the new chord of a row.
    PressNew(usize),
    EscCancels,
    /// Why a chord cannot be a shortcut ([`refusal`]).
    Refused(Chord),
    PressAnother,
    /// The chord is the shortcut of another row.
    InUse(Chord, usize),
    PressAgain(Chord),
    /// The chord moved here from another row.
    Moved(Chord, usize),
    NotGlobal(Chord),
    WinOnlyGlobal,
    ResetDone,
}

impl Msg {
    fn text(self) -> String {
        match self {
            Msg::PressNew(r) => t!("shortcuts.press_new", name = row_name(r)),
            Msg::EscCancels => t!("shortcuts.esc_cancels").to_string(),
            Msg::Refused(c) => refusal(c).unwrap_or_default(),
            Msg::PressAnother => t!("shortcuts.press_another").to_string(),
            Msg::InUse(c, r) => t!("shortcuts.in_use", chord = c.label(), name = row_name(r)),
            Msg::PressAgain(c) => t!("shortcuts.press_again", chord = c.label()),
            Msg::Moved(c, r) => t!("shortcuts.moved", chord = c.label(), name = row_name(r)),
            Msg::NotGlobal(c) => global_refused(c),
            Msg::WinOnlyGlobal => t!("shortcuts.win_only_global").to_string(),
            Msg::ResetDone => t!("shortcuts.reset_done").to_string(),
        }
    }
}

pub struct ShortcutsPage {
    /// As shown.
    model: Model,
    /// As in the settings.
    saved: Model,
    selected: Option<usize>,
    capture: Option<Capture>,
    /// Up to two lines under the buttons: (line, emphasized). Emphasized lines
    /// (warnings) use `text`, the others `text.secondary`.
    message: Vec<(Msg, bool)>,
    /// Global hotkeys Windows did not register (`Gui::apply_global_hotkeys`).
    failures: Vec<(Chord, String)>,
    /// Press keys… · Remove · Reset all.
    buttons: Buttons,
    scroll: i32,
    hover_row: Option<usize>,
    hover_check: Option<usize>,
    sb_hover: bool,
    /// Scrollbar thumb drag: (mouse y at the press, scroll then).
    thumb_drag: Option<(i32, i32)>,
    l: PageLayout,
    scale: f32,
}

impl Default for ShortcutsPage {
    fn default() -> Self {
        ShortcutsPage::new()
    }
}

impl ShortcutsPage {
    /// The page with the default shortcuts (until [`ShortcutsPage::set`]).
    pub fn new() -> ShortcutsPage {
        let mut page = ShortcutsPage {
            model: Model::defaults(),
            saved: Model::defaults(),
            selected: None,
            capture: None,
            message: Vec::new(),
            failures: Vec::new(),
            buttons: Buttons::new(&button_labels(), None),
            scroll: 0,
            hover_row: None,
            hover_check: None,
            sb_hover: false,
            thumb_drag: None,
            l: PageLayout::default(),
            scale: 1.0,
        };
        page.update_buttons();
        page
    }

    /// The saved `[shortcuts]` (when the window opens): shown until edited.
    pub fn set(&mut self, s: &Shortcuts) {
        self.saved = Model::from_settings(s);
        self.model = self.saved.clone();
        self.capture = None;
        self.message.clear();
        self.update_buttons();
    }

    /// The global hotkeys that could not be registered, with the reason.
    pub fn set_failures(&mut self, failed: Vec<(Chord, String)>) {
        self.failures = failed;
    }

    /// The page is shown or hidden (hiding ends a capture).
    pub fn show(&mut self, visible: bool) {
        if !visible && self.capture.is_some() {
            self.capture = None;
            self.message.clear();
        }
    }

    pub fn model(&self) -> &Model {
        &self.model
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// Waiting for a chord: every key goes to the page.
    pub fn capturing(&self) -> bool {
        self.capture.is_some()
    }

    /// The lines under the buttons.
    pub fn message(&self) -> Vec<String> {
        self.message.iter().map(|(m, _)| m.text()).collect()
    }

    /// The error line: the global hotkeys Windows refused that are still
    /// global here.
    pub fn error_line(&self) -> Option<String> {
        let failed: Vec<(Chord, String)> = self
            .failures
            .iter()
            .filter(|(c, _)| self.model.has_global(*c))
            .cloned()
            .collect();
        hotkeys::failure_message(&failed)
    }

    /// The edits differ from the settings (Apply is enabled).
    pub fn is_dirty(&self) -> bool {
        self.model.to_settings() != self.saved.to_settings()
    }

    /// OK / Apply: `[shortcuts]` to keep, if it changed.
    pub fn take_save(&mut self) -> Option<Shortcuts> {
        if !self.is_dirty() {
            return None;
        }
        self.saved = self.model.clone();
        Some(self.model.to_settings())
    }

    fn update_buttons(&mut self) {
        let none = self.selected.is_none();
        let empty = self.selected.is_none_or(|r| self.model.row(r).is_empty());
        let defaults = self.model.to_settings() == Shortcuts::default();
        self.buttons.disabled = vec![none, empty, defaults];
    }

    /// Tab order of the enabled controls.
    pub fn focus_order(&self) -> Vec<KeyItem> {
        let mut order = vec![KeyItem::List];
        for (i, item) in BUTTON_ITEMS.iter().enumerate() {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                order.push(*item);
            }
        }
        order
    }

    // ----- layout and scrolling -------------------------------------------------

    /// Lays the page out in `area` (the right side of the window).
    pub fn layout(&mut self, gfx: &Gfx, area: Rect, s: f32) {
        self.scale = s;
        let gap = px(GAP, s);
        let bh = px(BUTTON_H, s);
        let line = px(LINE_H, s);
        let list_h = (area.h - gap - bh - gap - 3 * line).max(0);
        let list = Rect::new(area.x, area.y, area.w, list_h);
        let inner = list.inset_all(1);
        let header = Rect::new(inner.x, inner.y, inner.w, px(HEADER_H, s).min(inner.h));
        let body = Rect::new(
            inner.x,
            header.bottom(),
            inner.w,
            (inner.bottom() - header.bottom()).max(0),
        );
        let content = BINDABLE.len() as i32 * px(ROW_H, s);
        let (rows, sb) = if content > body.h {
            let sw = px(SCROLL_W, s);
            (
                Rect::new(body.x, body.y, (body.w - sw).max(0), body.h),
                Some(Rect::new(body.right() - sw, body.y, sw, body.h)),
            )
        } else {
            (body, None)
        };
        let global_w = px(GLOBAL_W, s).min(rows.w / 3);
        let shortcut_w = px(SHORTCUT_W, s).min(rows.w / 3);
        let by = list.bottom() + gap;
        self.buttons.labels = button_labels().to_vec();
        let w: Vec<i32> = self
            .buttons
            .labels
            .iter()
            .map(|label| controls::button_width(gfx, label, s))
            .collect();
        // Press keys… · Remove at the left, Reset all at the right.
        self.buttons.rects = vec![
            Rect::new(area.x, by, w[0], bh),
            Rect::new(area.x + w[0] + gap, by, w[1], bh),
            Rect::new(area.right() - w[2], by, w[2], bh),
        ];
        let my = by + bh + gap;
        self.l = PageLayout {
            list,
            header,
            rows,
            sb,
            shortcut_w,
            global_w,
            lines: [
                Rect::new(area.x, my, area.w, line),
                Rect::new(area.x, my + line, area.w, line),
            ],
            error: Rect::new(area.x, my + 2 * line, area.w, line),
        };
        self.set_scroll(self.scroll);
    }

    fn row_h(&self) -> i32 {
        px(ROW_H, self.scale).max(1)
    }

    fn max_scroll(&self) -> i32 {
        (BINDABLE.len() as i32 * self.row_h() - self.l.rows.h).max(0)
    }

    fn set_scroll(&mut self, v: i32) {
        self.scroll = v.clamp(0, self.max_scroll());
    }

    fn thumb(&self) -> Option<Rect> {
        thumb_rect(
            self.l.sb?,
            (BINDABLE.len() as i32 * self.row_h()) as u64,
            self.l.rows.h,
            self.scroll as i64,
            true,
            self.scale,
        )
    }

    /// Scrolls so that row `r` is in view.
    fn reveal(&mut self, r: usize) {
        let h = self.row_h();
        let y = r as i32 * h;
        if y < self.scroll {
            self.set_scroll(y);
        } else if y + h > self.scroll + self.l.rows.h {
            self.set_scroll(y + h - self.l.rows.h);
        }
    }

    /// Scrolls so that row `r` is a third of the way down the list.
    pub fn scroll_to(&mut self, r: usize) {
        let visible = (self.l.rows.h / self.row_h()).max(1) as usize;
        let top = r.saturating_sub(visible / 3);
        self.set_scroll(top as i32 * self.row_h());
    }

    /// Mouse wheel over the page (`lines`: the system's wheel setting).
    pub fn wheel(&mut self, delta: i32, lines: i32) {
        let step = delta * lines.clamp(1, 20) * self.row_h() / 120;
        self.set_scroll(self.scroll - step);
    }

    /// Rows per page (PgUp / PgDn).
    fn page_rows(&self) -> usize {
        (self.l.rows.h / self.row_h() - 1).max(1) as usize
    }

    // ----- editing ---------------------------------------------------------------

    /// Selects row `r` (a capture of another row ends).
    pub fn select(&mut self, r: usize) {
        if r >= BINDABLE.len() {
            return;
        }
        if self.capture.is_some_and(|c| c.row != r) {
            self.capture = None;
        }
        if self.selected != Some(r) {
            self.message.clear();
        }
        self.selected = Some(r);
        self.reveal(r);
        self.update_buttons();
    }

    /// Press keys…: waits for the selected row's new chord.
    pub fn start_capture(&mut self) {
        let Some(row) = self.selected else {
            return;
        };
        self.capture = Some(Capture {
            row,
            held: Chord::default(),
            pending: None,
        });
        self.message = vec![(Msg::PressNew(row), false), (Msg::EscCancels, false)];
        self.reveal(row);
    }

    fn cancel_capture(&mut self) {
        if self.capture.take().is_some() {
            self.message.clear();
        }
    }

    /// Ends a capture (a click elsewhere, the window lost the keyboard).
    pub fn end_capture(&mut self) {
        self.cancel_capture();
    }

    /// A chord pressed while capturing.
    fn offer(&mut self, chord: Chord) {
        let Some(cap) = self.capture else {
            return;
        };
        if refusal(chord).is_some() {
            self.capture = Some(Capture {
                pending: None,
                ..cap
            });
            self.message = vec![(Msg::Refused(chord), true), (Msg::PressAnother, false)];
            return;
        }
        let row = cap.row;
        let owner = self.model.owner(chord);
        if let Some(o) = owner.filter(|&o| o != row) {
            if cap.pending != Some(chord) {
                self.capture = Some(Capture {
                    pending: Some(chord),
                    ..cap
                });
                self.message = vec![
                    (Msg::InUse(chord, o), true),
                    (Msg::PressAgain(chord), false),
                ];
                return;
            }
        }
        let was_global = self.model.is_global(row);
        let global = chord.win || (was_global && global_allowed(chord));
        self.model.assign(row, chord, global);
        self.capture = None;
        self.message.clear();
        if let Some(o) = owner.filter(|&o| o != row) {
            self.message.push((Msg::Moved(chord, o), false));
        }
        if was_global && !global {
            self.message.push((Msg::NotGlobal(chord), true));
        }
        self.update_buttons();
    }

    /// Remove: the selected row has no shortcut any more.
    pub fn remove(&mut self) {
        if let Some(r) = self.selected {
            self.capture = None;
            self.model.clear(r);
            self.message.clear();
            self.update_buttons();
        }
    }

    /// Reset all: the default shortcuts, no global hotkeys.
    pub fn reset_all(&mut self) {
        self.capture = None;
        self.model = Model::defaults();
        self.message = vec![(Msg::ResetDone, false)];
        self.update_buttons();
    }

    /// Ticks or clears the Global box of row `r`.
    pub fn toggle_global(&mut self, r: usize) {
        let row = self.model.row(r);
        if row.is_empty() {
            return;
        }
        let on = !self.model.is_global(r);
        if on {
            if let Some(b) = row.iter().find(|b| !global_allowed(b.chord)) {
                self.message = vec![(Msg::NotGlobal(b.chord), true)];
                return;
            }
        } else if row.iter().any(|b| b.chord.win) {
            self.message = vec![(Msg::WinOnlyGlobal, true)];
            return;
        }
        self.model.set_global(r, on);
        self.message.clear();
        self.update_buttons();
    }

    /// Space / Enter / click on a button.
    pub fn press(&mut self, item: KeyItem) {
        let enabled = |i: usize| !self.buttons.disabled.get(i).copied().unwrap_or(true);
        match item {
            KeyItem::Press if enabled(0) => self.start_capture(),
            KeyItem::Remove if enabled(1) => self.remove(),
            KeyItem::Reset if enabled(2) => self.reset_all(),
            _ => {}
        }
    }

    // ----- keyboard --------------------------------------------------------------

    /// A key pressed while `focus` has the keyboard focus (`win`: a Windows key
    /// is held). Returns whether the page used it; while capturing it uses all
    /// keys except a plain Tab, which ends the capture and moves the focus.
    pub fn key_down(&mut self, focus: KeyItem, vk: u32, mods: Mods, win: bool) -> bool {
        if let Some(cap) = self.capture.as_mut() {
            if is_modifier(vk) {
                cap.held = held(mods, win);
                return true;
            }
            if vk == VK_ESCAPE {
                self.cancel_capture();
                return true;
            }
            if vk == VK_TAB && !mods.ctrl && !mods.alt && !win {
                self.cancel_capture();
                return false;
            }
            let Ok(vk) = u16::try_from(vk) else {
                return true;
            };
            self.offer(Chord {
                vk,
                ctrl: mods.ctrl,
                shift: mods.shift,
                alt: mods.alt,
                win,
            });
            return true;
        }
        if focus != KeyItem::List {
            if matches!(vk, VK_RETURN | VK_SPACE) && !mods.any() {
                self.press(focus);
                return true;
            }
            return false;
        }
        if mods.alt || win {
            return false;
        }
        let n = BINDABLE.len();
        let cur = self.selected;
        let target = match vk {
            VK_UP => Some(cur.map_or(0, |r| r.saturating_sub(1))),
            VK_DOWN => Some(cur.map_or(0, |r| (r + 1).min(n - 1))),
            VK_PRIOR => Some(cur.map_or(0, |r| r.saturating_sub(self.page_rows()))),
            VK_NEXT => Some(cur.map_or(0, |r| (r + self.page_rows()).min(n - 1))),
            VK_HOME => Some(0),
            VK_END => Some(n - 1),
            _ => None,
        };
        if let Some(t) = target {
            if !mods.ctrl {
                self.select(t);
            }
            return true;
        }
        match vk {
            VK_RETURN | VK_F2 if !mods.ctrl && !mods.shift => {
                if self.selected.is_some() {
                    self.start_capture();
                    return true;
                }
                false
            }
            VK_SPACE if !mods.ctrl && !mods.shift => {
                if let Some(r) = self.selected {
                    self.toggle_global(r);
                }
                true
            }
            VK_DELETE | VK_BACK if !mods.ctrl && !mods.shift => {
                self.remove();
                true
            }
            _ => false,
        }
    }

    /// A key released: the held modifiers shown while capturing change.
    /// Returns whether to repaint.
    pub fn key_up(&mut self, mods: Mods, win: bool) -> bool {
        match self.capture.as_mut() {
            Some(cap) => {
                let h = held(mods, win);
                std::mem::replace(&mut cap.held, h) != h
            }
            None => false,
        }
    }

    // ----- mouse ------------------------------------------------------------------

    /// The row at `y` inside the rows area.
    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.l.rows.contains(x, y) {
            return None;
        }
        let r = ((y - self.l.rows.y + self.scroll) / self.row_h()) as usize;
        (r < BINDABLE.len()).then_some(r)
    }

    /// The Global cell of a row is at `x`.
    fn in_global_column(&self, x: i32) -> bool {
        x >= self.l.rows.right() - self.l.global_w && x < self.l.rows.right()
    }

    /// Mouse moved: true when something must be repainted.
    pub fn hover_at(&mut self, x: i32, y: i32) -> bool {
        if let Some((grab, s0)) = self.thumb_drag {
            if let (Some(sb), Some(th)) = (self.l.sb, self.thumb()) {
                let track = (sb.h - th.h).max(1);
                let v = s0 + ((y - grab) as i64 * self.max_scroll() as i64 / track as i64) as i32;
                let old = self.scroll;
                self.set_scroll(v);
                return old != self.scroll;
            }
            return false;
        }
        let row = self.row_at(x, y);
        let check = row.filter(|&r| self.in_global_column(x) && !self.model.row(r).is_empty());
        let sb = self.l.sb.is_some_and(|sb| sb.contains(x, y));
        let changed = std::mem::replace(&mut self.hover_row, row) != row
            || std::mem::replace(&mut self.hover_check, check) != check
            || std::mem::replace(&mut self.sb_hover, sb) != sb;
        self.buttons.hover_at(x, y) | changed
    }

    pub fn leave(&mut self) {
        self.hover_row = None;
        self.hover_check = None;
        self.sb_hover = false;
        self.buttons.hover = None;
    }

    /// Left button down: the control hit and whether it takes the mouse
    /// capture (a button until it is released, the scrollbar thumb).
    pub fn mouse_down(&mut self, x: i32, y: i32, double: bool) -> Option<(KeyItem, bool)> {
        if let Some(i) = self.buttons.at(x, y) {
            if i != 0 {
                self.cancel_capture();
            }
            self.buttons.pressed = Some(i);
            self.buttons.hover = Some(i);
            return Some((BUTTON_ITEMS[i], true));
        }
        if !self.l.list.contains(x, y) {
            return None;
        }
        if let (Some(sb), Some(th)) = (self.l.sb, self.thumb()) {
            if th.contains(x, y) {
                self.thumb_drag = Some((y, self.scroll));
                return Some((KeyItem::List, true));
            }
            if sb.contains(x, y) {
                let page = self.l.rows.h - self.row_h();
                self.set_scroll(if y < th.y {
                    self.scroll - page
                } else {
                    self.scroll + page
                });
                return Some((KeyItem::List, false));
            }
        }
        if let Some(r) = self.row_at(x, y) {
            if self.capture.is_some_and(|c| c.row != r) || !double {
                self.cancel_capture();
            }
            self.select(r);
            if self.in_global_column(x) && !self.model.row(r).is_empty() {
                self.toggle_global(r);
            } else if double {
                self.start_capture();
            }
        }
        Some((KeyItem::List, false))
    }

    /// Left button up: presses the button the press started on.
    pub fn mouse_up(&mut self, x: i32, y: i32) {
        self.thumb_drag = None;
        if let Some(i) = self.buttons.release(x, y) {
            self.press(BUTTON_ITEMS[i]);
        }
    }

    /// The mouse capture was lost.
    pub fn cancel_press(&mut self) {
        self.buttons.pressed = None;
        self.thumb_drag = None;
    }

    // ----- painting ---------------------------------------------------------------

    /// The text of row `r`'s Shortcut cell and whether it is a cue (secondary).
    fn shortcut_cell(&self, r: usize) -> (String, bool) {
        match self.capture.filter(|c| c.row == r) {
            Some(cap) => match cap.pending {
                Some(p) => (p.label(), false),
                None if cap.held != Chord::default() => (held_label(cap.held), false),
                None => (t!("shortcuts.press").to_string(), true),
            },
            None => (self.model.label(r), false),
        }
    }

    /// Draws the page. `focus`: the control with the keyboard focus (`None`
    /// when the window does not have it); `cues`: focus rectangles are shown.
    pub fn paint(&self, cx: &Ctx, focus: Option<KeyItem>, cues: bool) {
        let (c, t, s) = (cx.c, cx.t, self.scale);
        let l = &self.l;
        let pad = px(CELL_PAD, s);
        c.fill(l.list, t.surface);
        c.frame(l.list, t.line, 1);
        // Header.
        let h = l.header;
        let rows = l.rows;
        let gx = rows.right() - l.global_w;
        let sx = gx - l.shortcut_w;
        c.fill(h, t.header_bg);
        c.hline(h.x, h.bottom() - 1, h.w, t.line_header);
        c.vline(sx - 1, h.y, h.h - 1, t.line_header);
        c.vline(gx - 1, h.y, h.h - 1, t.line_header);
        let hr = |x: i32, w: i32| Rect::new(x + pad, h.y, (w - 2 * pad).max(0), h.h - 1);
        cx.text(t!("shortcuts.command"), hr(h.x, sx - h.x), t.text_header);
        cx.text(
            t!("shortcuts.shortcut"),
            hr(sx, l.shortcut_w),
            t.text_header,
        );
        cx.text(
            t!("shortcuts.global"),
            hr(gx, h.right() - gx),
            t.text_header,
        );
        // Rows.
        let row_h = self.row_h();
        let active = focus == Some(KeyItem::List);
        c.push_clip(rows);
        for r in 0..BINDABLE.len() {
            let y = rows.y + r as i32 * row_h - self.scroll;
            if y + row_h <= rows.y || y >= rows.bottom() {
                continue;
            }
            let rr = Rect::new(rows.x, y, rows.w, row_h);
            let selected = self.selected == Some(r);
            let on_accent = selected && active;
            let bg = if on_accent {
                Some(t.selection)
            } else if selected {
                Some(t.selection_inactive)
            } else if self.hover_row == Some(r) {
                Some(t.hover_row)
            } else {
                None
            };
            if let Some(bg) = bg {
                c.fill(rr, bg);
            }
            let text = if on_accent { t.selection_text } else { t.text };
            cx.text(
                &row_name(r),
                Rect::new(rows.x + pad, y, (sx - rows.x - 2 * pad).max(0), row_h),
                text,
            );
            let cell = Rect::new(sx, y, l.shortcut_w, row_h);
            let (label, cue) = self.shortcut_cell(r);
            let capturing = self.capture.is_some_and(|cap| cap.row == r);
            if capturing {
                // The chord being captured: a box like a focused text box.
                let b = cell.inset(1, px(4, s), 1, px(2, s));
                c.fill(b, t.surface);
                c.frame(b, t.accent, 1);
                let color = if cue { t.text_secondary } else { t.text };
                cx.text(&label, b.inset(0, px(4, s), 0, px(4, s)), color);
            } else {
                cx.text(&label, cell.inset(0, pad, 0, pad), text);
            }
            if !self.model.row(r).is_empty() {
                let bs = px(CHECK_BOX, s);
                let bx = gx + pad;
                let checked = self.model.is_global(r);
                controls::draw_checkbox(
                    cx,
                    Rect::new(bx, y, bs, row_h),
                    "",
                    CheckLook {
                        checked,
                        hover: self.hover_check == Some(r),
                        focused: false,
                        disabled: false,
                    },
                );
                if checked && on_accent && !t.dark {
                    // The ticked box is `accent`, like the selection: outlined.
                    let by = y + (row_h - bs) / 2;
                    c.frame(Rect::new(bx, by, bs, bs), t.selection_text, 1);
                }
            }
            if on_accent && !capturing {
                draw_row_focus(cx, rr, true);
            }
        }
        c.pop_clip();
        if let Some(sb) = l.sb {
            let st = if self.thumb_drag.is_some() {
                ScrollState::Drag
            } else if self.sb_hover {
                ScrollState::Hover
            } else {
                ScrollState::Normal
            };
            draw_scrollbar(cx, sb, self.thumb(), st);
        }
        // Buttons and the lines under them.
        let bf = match focus {
            Some(item) if cues => BUTTON_ITEMS.iter().position(|b| *b == item),
            _ => None,
        };
        self.buttons.draw(cx, bf);
        for ((m, strong), r) in self.message.iter().zip(l.lines) {
            cx.text(
                &m.text(),
                r,
                if *strong { t.text } else { t.text_secondary },
            );
        }
        if self.message.is_empty() {
            cx.text(t!("shortcuts.hint"), l.lines[0], t.text_secondary);
        }
        if let Some(e) = self.error_line() {
            cx.text(&e, l.error, t.text);
        }
    }
}

/// The modifiers of a capture in progress.
fn held(mods: Mods, win: bool) -> Chord {
    Chord {
        vk: 0,
        ctrl: mods.ctrl,
        shift: mods.shift,
        alt: mods.alt,
        win,
    }
}

/// `Ctrl+Alt+…` for the modifiers held so far.
fn held_label(c: Chord) -> String {
    let mut s = String::new();
    for (on, name) in [
        (c.win, "Win+"),
        (c.ctrl, "Ctrl+"),
        (c.shift, "Shift+"),
        (c.alt, "Alt+"),
    ] {
        if on {
            s.push_str(name);
        }
    }
    s.push('\u{2026}');
    s
}

/// Focus rectangle of the selected row, as in the playlist: dotted in the
/// light theme (`focus.on_selection` on a selected row), a solid `accent`
/// frame in the dark.
fn draw_row_focus(cx: &Ctx, r: Rect, selected: bool) {
    let t = cx.t;
    let f = r.inset_all(1);
    if t.focus_dotted {
        cx.c.dotted_frame(
            f,
            if selected {
                t.focus_on_selection
            } else {
                t.focus
            },
        );
    } else {
        cx.c.frame(f, t.accent, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::menus::{menubar, MenuEnv};
    use crate::app::model::{Model as AppModel, PlayStatus};
    use crate::ui::menu::{Action as MenuAction, Menu};
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};
    use crate::ui::widgets::menubar::titles;

    const NONE: Mods = Mods::NONE;
    const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
    };
    const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
    };
    const ALT: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: true,
    };
    const CTRL_ALT: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: true,
    };

    fn chord(s: &str) -> Chord {
        Chord::parse(s).unwrap()
    }

    fn row(id: &str) -> usize {
        row_of_id(id).unwrap()
    }

    /// A page with `s` saved and row `id` selected.
    fn page(s: &Shortcuts, id: &str) -> ShortcutsPage {
        let mut p = ShortcutsPage::new();
        p.set(s);
        p.select(row(id));
        p
    }

    fn keys(p: &mut ShortcutsPage, list: &[(u32, Mods)]) -> Vec<bool> {
        list.iter()
            .map(|&(vk, m)| p.key_down(KeyItem::List, vk, m, false))
            .collect()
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

    /// (path, command) of every command item in `menu`, depth first.
    fn walk(menu: &Menu, path: &str, out: &mut Vec<(String, Cmd)>) {
        for item in &menu.items {
            let label = item.label.replace("&&", "\u{1}").replace('&', "");
            let label = label.replace('\u{1}', "&").replace('\u{2026}', "");
            let p = format!("{path} \u{203A} {label}");
            match &item.action {
                MenuAction::Cmd(c) => out.push((p, *c)),
                MenuAction::Submenu(m) => walk(m, &p, out),
                MenuAction::Separator => {}
            }
        }
    }

    fn menu_env<'a>(m: &'a AppModel, u: &'a UiState, keys: &'a KeyMap) -> MenuEnv<'a> {
        MenuEnv {
            m,
            u,
            keys,
            always_on_top: false,
            exclusive: false,
            crossfeed: false,
            devices: &[],
            device: None,
            asio: &[],
            asio_device: None,
            can_undo: true,
            can_redo: true,
            lyrics_visible: false,
            sleep_left_ms: None,
            quick_tags: &[],
        }
    }

    /// The names use the menus' texts: in both languages, a command in the
    /// menu bar is named by its menu path.
    #[test]
    fn every_command_has_a_name_and_menu_items_match_the_menus() {
        for (_, id) in BINDABLE {
            assert!(NAMES.iter().any(|(i, _)| i == id), "no name for {id}");
        }
        assert_eq!(NAMES.len(), BINDABLE.len());
        let m = AppModel::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let keys = KeyMap::defaults();
        let env = menu_env(&m, &u, &keys);
        for lang in [Lang::En, Lang::Tr] {
            let mut items = Vec::new();
            for (i, (top, _)) in titles(lang).iter().enumerate() {
                let menu = crate::app::menus::in_lang(lang, || menubar(i, &env));
                walk(&menu, top, &mut items);
            }
            let mut checked = 0;
            for (path, cmd) in items {
                if let Some(id) = cmd.id() {
                    assert_eq!(name_in(lang, id), path, "{lang:?} {id}");
                    checked += 1;
                }
            }
            assert!(checked >= 70, "{checked}");
        }
        assert_eq!(name_in(Lang::En, "file.open"), "File \u{203A} Open");
        assert_eq!(name_in(Lang::Tr, "file.open"), "Dosya \u{203A} A\u{e7}");
        assert_eq!(
            name_in(Lang::Tr, "playback.speed_075"),
            "\u{c7}alma \u{203A} H\u{131}z \u{203A} 0.75\u{00D7}"
        );
        assert_eq!(name("no.such"), "no.such");
    }

    /// Every part of a name is a text key of both languages, but the speeds,
    /// which are the same in every language.
    #[test]
    fn name_parts_are_text_keys() {
        for (id, path) in NAMES {
            for part in path.iter() {
                if !part.chars().any(char::is_alphabetic) {
                    continue;
                }
                for lang in [Lang::En, Lang::Tr] {
                    assert_ne!(crate::i18n::text_in(lang, part), *part, "{id}: {part}");
                }
            }
        }
    }

    #[test]
    fn the_model_writes_only_what_differs_from_the_defaults() {
        let d = Model::defaults();
        assert_eq!(d.to_settings(), Shortcuts::default());
        assert_eq!(d.label(row("file.open")), "Ctrl+O");
        assert_eq!(d.owner(chord("Space")), Some(row("playback.pause")));

        let mut m = d.clone();
        m.assign(row("file.open"), chord("Ctrl+K"), false);
        m.assign(row("playback.playpause"), chord("Ctrl+O"), true);
        m.assign(row("playback.next"), chord("Win+Alt+N"), true);
        m.assign(row("playback.stop"), chord("Ctrl+Alt+S"), false);
        m.clear(row("edit.remove"));
        let s = m.to_settings();
        assert_eq!(
            s,
            shortcuts(
                &[
                    ("Ctrl+Alt+S", "playback.stop"),
                    ("Ctrl+K", "file.open"),
                    ("Ctrl+O", "playback.playpause"),
                    ("Ctrl+Right", ""),
                    ("Del", ""),
                ],
                &["Ctrl+O:playback.playpause", "Win+Alt+N:playback.next"],
            )
        );
        // Read back: the same copy.
        let back = Model::from_settings(&s);
        assert_eq!(back.to_settings(), s);
        for (r, (_, id)) in BINDABLE.iter().enumerate() {
            let mut a = back.row(r).to_vec();
            let mut b = m.row(r).to_vec();
            a.sort_by_key(|b| b.chord.label());
            b.sort_by_key(|b| b.chord.label());
            assert_eq!(a, b, "{id}");
        }
        // The key map the application builds from it agrees.
        let (k, bad) = KeyMap::from_shortcuts(&s);
        assert!(bad.is_empty(), "{bad:?}");
        assert_eq!(k.lookup(chord("Ctrl+K")), Some(Cmd::Open));
        assert_eq!(k.lookup(chord("Ctrl+O")), Some(Cmd::PlayPause));
        assert_eq!(k.lookup(chord("Del")), None);
        assert_eq!(
            k.global,
            [
                (chord("Ctrl+O"), Cmd::PlayPause),
                (chord("Win+Alt+N"), Cmd::Next)
            ]
        );
    }

    #[test]
    fn entries_it_does_not_understand_are_kept() {
        let s = shortcuts(
            &[
                ("Ctrl+Bogus", "file.exit"),
                ("Ctrl+J", "file.nothing"),
                ("ctrl+k", "file.open"),
            ],
            &["Ctrl+Alt+Q:no.such", "Ctrl+Alt+P:playback.playpause"],
        );
        let mut p = page(&s, "file.exit");
        // Not edited: nothing to save, although the text is not canonical.
        assert!(!p.is_dirty());
        assert_eq!(p.take_save(), None);
        assert_eq!(p.model().label(row("file.open")), "Ctrl+O, Ctrl+K");
        assert!(p.model().is_global(row("playback.playpause")));
        // Edited: the unknown entries go back unchanged.
        p.toggle_global(row("playback.playpause"));
        let out = p.take_save().unwrap();
        assert_eq!(out.keys["Ctrl+Bogus"], "file.exit");
        assert_eq!(out.keys["Ctrl+J"], "file.nothing");
        assert_eq!(out.keys["Ctrl+K"], "file.open");
        assert!(!out.keys.contains_key("ctrl+k"));
        assert_eq!(out.keys["Ctrl+Alt+P"], "playback.playpause");
        assert_eq!(out.global, ["Ctrl+Alt+Q:no.such"]);
        assert!(!p.is_dirty());
        // A chord bound in the window and global for another command: the
        // global one has it; a second global entry for a chord is dropped.
        let s = shortcuts(&[], &["Ctrl+E:playback.stop", "Ctrl+E:playback.play"]);
        let m = Model::from_settings(&s);
        assert_eq!(m.label(row("playback.equalizer")), "");
        assert_eq!(m.label(row("playback.stop")), "Ctrl+E");
        assert_eq!(m.label(row("playback.play")), "");
    }

    #[test]
    fn capture_takes_a_chord() {
        let mut p = page(&Shortcuts::default(), "file.open");
        assert!(!p.capturing());
        assert!(p.key_down(KeyItem::List, VK_RETURN, NONE, false));
        assert!(p.capturing());
        assert_eq!(
            p.message()[0],
            "Press the new shortcut for File \u{203A} Open"
        );
        assert_eq!(
            p.shortcut_cell(row("file.open")),
            ("Press keys\u{2026}".to_string(), true)
        );
        // Modifiers alone only show what is held.
        assert!(p.key_down(KeyItem::List, 0x11, CTRL, false));
        assert!(p.key_down(KeyItem::List, 0x12, CTRL_ALT, false));
        assert_eq!(
            p.shortcut_cell(row("file.open")),
            ("Ctrl+Alt+\u{2026}".to_string(), false)
        );
        assert!(p.key_up(CTRL, false));
        assert_eq!(p.shortcut_cell(row("file.open")).0, "Ctrl+\u{2026}");
        // The key ends it.
        assert!(p.key_down(KeyItem::List, u32::from(b'K'), CTRL, false));
        assert!(!p.capturing());
        assert_eq!(p.model().label(row("file.open")), "Ctrl+K");
        assert!(p.message().is_empty());
        assert!(p.is_dirty());
        // Esc cancels, whatever is held.
        p.start_capture();
        assert!(p.key_down(KeyItem::List, VK_ESCAPE, SHIFT, false));
        assert!(!p.capturing());
        assert_eq!(p.model().label(row("file.open")), "Ctrl+K");
        // A plain Tab ends it and is left to the window (focus moves on);
        // Ctrl+Tab is a chord.
        p.start_capture();
        assert!(!p.key_down(KeyItem::List, VK_TAB, NONE, false));
        assert!(!p.capturing());
        p.start_capture();
        assert!(!p.key_down(KeyItem::List, VK_TAB, SHIFT, false));
        p.select(row("playback.random"));
        p.start_capture();
        assert!(p.key_down(KeyItem::List, VK_TAB, CTRL_ALT, false));
        assert_eq!(p.model().label(row("playback.random")), "Ctrl+Alt+Tab");
    }

    #[test]
    fn capture_rules() {
        let take = |vk: u32, m: Mods, win: bool| {
            let mut p = page(&Shortcuts::default(), "playback.random");
            p.start_capture();
            assert!(p.key_down(KeyItem::List, vk, m, win));
            let label = p.model().label(row("playback.random"));
            (
                label,
                p.capturing(),
                p.message().first().map(|s| s.to_string()),
            )
        };
        // Plain keys that type text need Ctrl, Alt or the Windows key.
        let (l, cap, msg) = take(u32::from(b'R'), NONE, false);
        assert_eq!((l.as_str(), cap), ("", true));
        assert_eq!(
            msg.as_deref(),
            Some("R types text: add Ctrl, Alt or the Windows key")
        );
        assert_eq!(take(u32::from(b'R'), SHIFT, false).0, "");
        assert_eq!(take(0x65, NONE, false).0, "");
        assert_eq!(take(u32::from(b'R'), ALT, false).0, "Alt+R");
        assert_eq!(take(u32::from(b'7'), CTRL, false).0, "Ctrl+7");
        // Plain function, editing and media keys are fine.
        assert_eq!(take(0x74, NONE, false).0, "F5");
        assert_eq!(take(0x74, SHIFT, false).0, "Shift+F5");
        assert_eq!(take(0x2D, NONE, false).0, "Ins");
        assert_eq!(take(0xB3, NONE, false).0, "MediaPlayPause");
        // Keys the window uses first.
        for (vk, m, why) in [
            (0x79, NONE, "F10 opens the menu bar"),
            (0x79, SHIFT, "Shift+F10 opens the context menu"),
            (0x73, ALT, "Alt+F4 closes the window"),
            (0x20, ALT, "Alt+Space opens the window menu"),
            (0x20, CTRL, "Ctrl+Space selects rows in lists"),
            (0x26, NONE, "Up moves through lists"),
            (0x24, CTRL, "Ctrl+Home moves through lists"),
            (0x22, SHIFT, "Shift+PgDn moves through lists"),
        ] {
            let (l, cap, msg) = take(vk, m, false);
            assert_eq!((l.as_str(), cap), ("", true), "{why}");
            assert_eq!(msg.as_deref(), Some(why));
        }
        assert_eq!(take(0x26, ALT, false).0, "Alt+Up");
        // Keys without a name.
        let (l, _, msg) = take(0xBA, CTRL, false);
        assert_eq!(l, "");
        assert_eq!(
            msg.as_deref(),
            Some("This key cannot be used in a shortcut")
        );
        // The Windows key: global only.
        let mut p = page(&Shortcuts::default(), "playback.random");
        p.start_capture();
        assert!(p.key_down(KeyItem::List, u32::from(b'R'), ALT, true));
        assert_eq!(p.model().label(row("playback.random")), "Win+Alt+R");
        assert!(p.model().is_global(row("playback.random")));
        p.toggle_global(row("playback.random"));
        assert!(p.model().is_global(row("playback.random")));
        assert_eq!(
            p.message(),
            ["Shortcuts with the Windows key work only as global shortcuts"]
        );
    }

    #[test]
    fn a_chord_in_use_moves_on_the_second_press() {
        let mut p = page(&Shortcuts::default(), "playback.random");
        p.start_capture();
        assert!(p.key_down(KeyItem::List, u32::from(b'O'), CTRL, false));
        // Still capturing, nothing changed yet.
        assert!(p.capturing());
        assert_eq!(
            p.message(),
            [
                "Ctrl+O is already used by File \u{203A} Open",
                "Press Ctrl+O again to move it here, or Esc to cancel",
            ]
        );
        assert_eq!(p.model().label(row("file.open")), "Ctrl+O");
        assert_eq!(p.shortcut_cell(row("playback.random")).0, "Ctrl+O");
        // Another chord in use asks again; a free one is taken.
        assert!(p.key_down(KeyItem::List, u32::from(b'S'), CTRL, false));
        assert!(p.message()[0].contains("File \u{203A} Save playlist"));
        assert!(p.key_down(KeyItem::List, u32::from(b'O'), CTRL, false));
        assert!(p.capturing());
        assert!(p.key_down(KeyItem::List, u32::from(b'O'), CTRL, false));
        assert!(!p.capturing());
        assert_eq!(p.model().label(row("playback.random")), "Ctrl+O");
        assert_eq!(p.model().label(row("file.open")), "");
        assert_eq!(p.message(), ["Ctrl+O moved here from File \u{203A} Open"]);
        // Esc after the first press keeps both as they were.
        p.select(row("edit.copy"));
        p.start_capture();
        p.key_down(KeyItem::List, u32::from(b'V'), CTRL, false);
        p.key_down(KeyItem::List, VK_ESCAPE, NONE, false);
        assert_eq!(p.model().label(row("edit.copy")), "Ctrl+C");
        assert_eq!(p.model().label(row("edit.paste")), "Ctrl+V");
        // Its own chord again is no conflict.
        p.start_capture();
        p.key_down(KeyItem::List, u32::from(b'C'), CTRL, false);
        assert!(!p.capturing());
        assert_eq!(p.model().label(row("edit.copy")), "Ctrl+C");
    }

    #[test]
    fn remove_and_reset_all() {
        let s = shortcuts(
            &[("Ctrl+K", "file.open")],
            &["Ctrl+Alt+P:playback.playpause"],
        );
        let mut p = page(&s, "edit.remove");
        assert_eq!(p.focus_order(), BUTTON_ITEMS_WITH_LIST.to_vec());
        assert!(p.key_down(KeyItem::List, VK_DELETE, NONE, false));
        assert_eq!(p.model().label(row("edit.remove")), "");
        // Remove is disabled now: Tab skips it.
        assert_eq!(
            p.focus_order(),
            [KeyItem::List, KeyItem::Press, KeyItem::Reset]
        );
        p.press(KeyItem::Reset);
        assert_eq!(p.model(), &Model::defaults());
        assert_eq!(p.message(), ["All shortcuts are back to their defaults"]);
        assert_eq!(p.take_save(), Some(Shortcuts::default()));
        // Nothing left to reset.
        assert_eq!(p.focus_order(), BUTTON_ITEMS_WITH_LIST[..3].to_vec());
        p.press(KeyItem::Reset);
        assert!(!p.is_dirty());
    }

    const BUTTON_ITEMS_WITH_LIST: [KeyItem; 4] = [
        KeyItem::List,
        KeyItem::Press,
        KeyItem::Remove,
        KeyItem::Reset,
    ];

    #[test]
    fn global_box() {
        let mut p = page(&Shortcuts::default(), "playback.next");
        let next = row("playback.next");
        // Space toggles the selected row (Ctrl+Right may be global).
        assert!(p.key_down(KeyItem::List, VK_SPACE, NONE, false));
        assert!(p.model().is_global(next));
        assert_eq!(
            p.model().to_settings(),
            shortcuts(&[], &["Ctrl+Right:playback.next"])
        );
        // A new chord keeps the box when it can be global.
        p.start_capture();
        p.key_down(KeyItem::List, u32::from(b'N'), CTRL_ALT, false);
        assert_eq!(
            p.model().to_settings(),
            shortcuts(&[("Ctrl+Right", "")], &["Ctrl+Alt+N:playback.next"])
        );
        // … and loses it when it cannot.
        p.start_capture();
        p.key_down(KeyItem::List, 0x75, NONE, false);
        assert!(!p.model().is_global(next));
        assert_eq!(
            p.message(),
            ["F6 cannot be a global shortcut: it needs Ctrl, Alt or the Windows key"]
        );
        p.toggle_global(next);
        assert!(!p.model().is_global(next));
        // Media keys may be global without a modifier.
        p.start_capture();
        p.key_down(KeyItem::List, 0xB0, NONE, false);
        p.toggle_global(next);
        assert_eq!(
            p.model().to_settings(),
            shortcuts(&[("Ctrl+Right", "")], &["MediaNext:playback.next"])
        );
        // No shortcut, no box.
        p.select(row("file.exit"));
        p.toggle_global(row("file.exit"));
        assert!(!p.model().is_global(row("file.exit")));
        // Clearing it.
        p.toggle_global(next);
        assert_eq!(
            p.model().to_settings(),
            shortcuts(&[("Ctrl+Right", ""), ("MediaNext", "playback.next")], &[])
        );
    }

    #[test]
    fn the_error_line_names_refused_hotkeys_still_global() {
        let s = shortcuts(
            &[],
            &["Ctrl+Alt+P:playback.playpause", "Ctrl+Alt+N:playback.next"],
        );
        let mut p = page(&s, "playback.next");
        assert_eq!(p.error_line(), None);
        p.set_failures(vec![(
            chord("Ctrl+Alt+N"),
            "already in use by another program".into(),
        )]);
        assert_eq!(
            p.error_line().as_deref(),
            Some("Global shortcut Ctrl+Alt+N is not available: already in use by another program")
        );
        p.toggle_global(row("playback.next"));
        assert_eq!(p.error_line(), None);
    }

    #[test]
    fn keyboard_in_the_list() {
        let mut p = ShortcutsPage::new();
        p.l.rows = Rect::new(0, 0, 400, 19 * 10);
        assert_eq!(keys(&mut p, &[(VK_DOWN, NONE)]), [true]);
        assert_eq!(p.selected(), Some(0));
        keys(&mut p, &[(VK_NEXT, NONE), (VK_DOWN, NONE)]);
        assert_eq!(p.selected(), Some(10));
        assert_eq!(p.scroll, 19);
        keys(&mut p, &[(VK_END, NONE)]);
        assert_eq!(p.selected(), Some(BINDABLE.len() - 1));
        keys(&mut p, &[(VK_HOME, NONE), (VK_UP, NONE)]);
        assert_eq!(p.selected(), Some(0));
        assert_eq!(p.scroll, 0);
        // Keys the window handles: Esc, Tab, Ctrl+Tab, Alt combinations.
        assert_eq!(
            keys(&mut p, &[(VK_ESCAPE, NONE), (VK_TAB, NONE), (VK_TAB, CTRL)]),
            [false, false, false]
        );
        assert!(!p.key_down(KeyItem::List, u32::from(b'O'), ALT, false));
        // F2 starts a capture; on a button, Space presses it.
        assert!(p.key_down(KeyItem::List, VK_F2, NONE, false));
        assert!(p.capturing());
        p.key_down(KeyItem::List, VK_ESCAPE, NONE, false);
        assert!(p.key_down(KeyItem::Press, VK_SPACE, NONE, false));
        assert!(p.capturing());
    }

    #[test]
    fn menus_show_the_edited_shortcuts() {
        let mut p = page(&Shortcuts::default(), "file.open");
        p.start_capture();
        p.key_down(KeyItem::List, u32::from(b'K'), CTRL_ALT, false);
        p.select(row("file.exit"));
        p.start_capture();
        p.key_down(KeyItem::List, 0x73, CTRL, false);
        let s = p.take_save().unwrap();
        let (keys, _) = KeyMap::from_shortcuts(&s);
        let m = AppModel::demo(PlayStatus::Playing);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let file = menubar(0, &menu_env(&m, &u, &keys));
        let shortcut = |label: &str| {
            file.items
                .iter()
                .find(|i| i.label == label)
                .map(|i| i.shortcut.clone())
        };
        assert_eq!(shortcut("&Open\u{2026}").as_deref(), Some("Ctrl+Alt+K"));
        assert_eq!(shortcut("E&xit").as_deref(), Some("Ctrl+F4"));
        assert_eq!(shortcut("&New playlist").as_deref(), Some("Ctrl+N"));
    }
}
