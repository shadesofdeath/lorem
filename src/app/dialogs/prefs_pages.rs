//! The settings pages of the Preferences window (§17.2) as form rows
//! ([`super::prefs_form`]): General, Display, Playback, Output, DSP, Lyrics,
//! Album Art, Radio and Advanced. Every row reads and writes the §17.1 keys of
//! [`crate::config::Settings`] (or the two `state.toml` values of
//! [`PrefsValues`]); buttons that act at once send a [`PrefsCmd`].

use super::prefs_form::{AppInfo, Choices, Row, Slider, TextBox, CHECK_INDENT};
use super::{PrefsCmd, PrefsValues};
use crate::config::settings::{
    limits, Language, Layout, LyricsAlign, LyricsFont, OutputSettings, Render, ReplayGainMode,
    Theme, TreeView,
};
use crate::library::track::TrackInfo;
use crate::util::log::Level;

/// Control ids of the pages' text boxes (Integrations uses 270 and 271).
pub const GROUPING_ID: u16 = 280;
pub const LYRICS_FOLDER_ID: u16 = 281;
pub const ART_CACHE_ID: u16 = 282;

/// General › Rendering: the renderer is chosen when the program starts.
pub const RESTART_NOTE: &str = "Applies after restart";
/// Output › Device: a stored device that is not connected now.
pub const UNAVAILABLE_DEVICE: &str = "Unavailable device";

const LANGUAGES: &[&str] = &["Auto", "English", "T\u{00FC}rk\u{00E7}e"];
/// The View › Layout names.
const LAYOUTS: &[&str] = &["Classic", "Advanced"];
const THEMES: &[&str] = &["System", "Light", "Dark"];
const RENDERS: &[&str] = &["Auto", "Hardware", "Software"];
const FONT_SIZES: &[&str] = &["Small", "Medium", "Large"];
/// The lyrics panel aligns left or centred (§13.4).
const ALIGNS: &[&str] = &["Left", "Center"];
/// The library tree's grouping names (`library::tree::View::label`, in the
/// order of [`TreeView::ALL`]).
const TREE_VIEWS: &[&str] = &[
    "Artist \u{203A} Album",
    "Genre \u{203A} Artist \u{203A} Album",
    "Year \u{203A} Album",
    "Folder",
];
const RG_MODES: &[&str] = &["Off", "Track", "Album", "Smart"];
const LOG_LEVELS: &[&str] = &["Error", "Warn", "Info", "Debug"];
const LEVELS: [Level; 4] = [Level::Error, Level::Warn, Level::Info, Level::Debug];

/// Index of `v` in `all` (0 when missing).
fn index_of<T: PartialEq>(all: &[T], v: &T) -> usize {
    all.iter().position(|x| x == v).unwrap_or(0)
}

/// Entry `i` of `all`, or `cur` when out of range.
fn pick<T: Copy>(all: &[T], i: usize, cur: T) -> T {
    all.get(i).copied().unwrap_or(cur)
}

fn tenths(x: f32) -> i32 {
    (x * 10.0).round() as i32
}

/// `+1.5 dB`, `-3.0 dB`, `0.0 dB`.
pub fn db_text(t: i32) -> String {
    if t == 0 {
        "0.0 dB".into()
    } else {
        format!("{:+.1} dB", t as f32 / 10.0)
    }
}

/// `Off`, `2.5 s`.
pub fn crossfade_text(t: i32) -> String {
    if t <= 0 {
        "Off".into()
    } else {
        format!("{:.1} s", t as f32 / 10.0)
    }
}

/// `Off`, `150 ms`.
pub fn fade_text(ms: i32) -> String {
    if ms <= 0 {
        "Off".into()
    } else {
        format!("{ms} ms")
    }
}

pub fn ms_text(ms: i32) -> String {
    format!("{ms} ms")
}

/// `1.00×`.
pub fn speed_text(p: i32) -> String {
    super::speed::label(u16::try_from(p.max(0)).unwrap_or(100))
}

fn rg_on(v: &PrefsValues) -> bool {
    v.settings.playback.replaygain != ReplayGainMode::Off
}

/// General: language, layout, theme, renderer; tray; file types; updates.
pub fn general() -> Vec<Row> {
    vec![
        Row::title("Interface"),
        Row::combo(
            "Language:",
            LANGUAGES,
            |v, _| index_of(Language::ALL, &v.settings.general.language),
            |v, _, i| {
                v.settings.general.language = pick(Language::ALL, i, v.settings.general.language)
            },
        ),
        Row::combo(
            "Layout:",
            LAYOUTS,
            |v, _| index_of(Layout::ALL, &v.settings.general.layout),
            |v, _, i| v.settings.general.layout = pick(Layout::ALL, i, v.settings.general.layout),
        ),
        Row::combo(
            "Theme:",
            THEMES,
            |v, _| index_of(Theme::ALL, &v.settings.general.theme),
            |v, _, i| v.settings.general.theme = pick(Theme::ALL, i, v.settings.general.theme),
        ),
        Row::combo(
            "Rendering:",
            RENDERS,
            |v, _| index_of(Render::ALL, &v.settings.general.render),
            |v, _, i| v.settings.general.render = pick(Render::ALL, i, v.settings.general.render),
        )
        .note(|_, _| RESTART_NOTE.into()),
        Row::title("System tray"),
        Row::check(
            "Minimize to tray",
            |v| v.settings.general.minimize_to_tray,
            |v, on| v.settings.general.minimize_to_tray = on,
        ),
        Row::check(
            "Close to tray",
            |v| v.settings.general.close_to_tray,
            |v, on| v.settings.general.close_to_tray = on,
        ),
        Row::title("File types"),
        Row::buttons(&[
            ("Register file types", PrefsCmd::RegisterFileTypes),
            ("Unregister", PrefsCmd::UnregisterFileTypes),
        ])
        .note(|_, info| file_types_text(info.file_types).into()),
        Row::title("Updates"),
        Row::check(
            "Check for updates",
            |v| v.settings.general.check_updates,
            |v, on| v.settings.general.check_updates = on,
        ),
    ]
}

/// General › File types state.
pub fn file_types_text(registered: Option<bool>) -> &'static str {
    match registered {
        Some(true) => "Registered",
        Some(false) => "Not registered",
        None => "",
    }
}

/// The track the grouping preview formats.
fn sample_track() -> TrackInfo {
    TrackInfo {
        title: "Harbour Lights".into(),
        artist: "Northern Static".into(),
        album_artist: "Northern Static".into(),
        album: "Low Tide Radio".into(),
        date: "2019".into(),
        genre: "Indie Rock".into(),
        track_no: 1,
        track_total: 10,
        disc_no: 1,
        disc_total: 1,
        duration_ms: 296_000,
        codec: "FLAC".into(),
        bitrate: 1411,
        samplerate: 44_100,
        channels: 2,
        bits: 16,
        lossless: true,
        path: "C:\\Music\\Northern Static\\Low Tide Radio\\01 Harbour Lights.flac".into(),
        ..TrackInfo::default()
    }
}

/// Display › the group header of the sample track for `format` ("" for no
/// grouping), as the playlist formats it.
pub fn group_preview(format: &str) -> String {
    if format.trim().is_empty() {
        return String::new();
    }
    crate::ui::fmt::group_title(format, &sample_track())
}

/// Display: grouping (with preview), cursor; lyrics font and alignment; tree.
pub fn display() -> Vec<Row> {
    vec![
        Row::title("Playlist"),
        Row::text(
            "Grouping:",
            TextBox {
                id: GROUPING_ID,
                cue: "No grouping",
                limit: 512,
                width: 0,
                unit: "",
                button: None,
                get: |v| v.settings.display.group_format.clone(),
                set: |v, s| v.settings.display.group_format = s.to_string(),
            },
        ),
        Row::preview("Preview:", |v| {
            group_preview(&v.settings.display.group_format)
        }),
        Row::check(
            "Cursor follows playback",
            |v| v.settings.display.cursor_follows_playback,
            |v, on| v.settings.display.cursor_follows_playback = on,
        ),
        Row::title("Lyrics"),
        Row::combo(
            "Font size:",
            FONT_SIZES,
            |v, _| index_of(LyricsFont::ALL, &v.settings.display.lyrics_font),
            |v, _, i| {
                v.settings.display.lyrics_font =
                    pick(LyricsFont::ALL, i, v.settings.display.lyrics_font)
            },
        ),
        Row::combo(
            "Alignment:",
            ALIGNS,
            |v, _| usize::from(v.settings.display.lyrics_align == LyricsAlign::Center),
            |v, _, i| {
                v.settings.display.lyrics_align = if i == 1 {
                    LyricsAlign::Center
                } else {
                    LyricsAlign::Left
                }
            },
        ),
        Row::title("Library"),
        Row::combo(
            "Tree view:",
            TREE_VIEWS,
            |v, _| index_of(TreeView::ALL, &v.settings.display.tree_view),
            |v, _, i| {
                v.settings.display.tree_view = pick(TreeView::ALL, i, v.settings.display.tree_view)
            },
        ),
    ]
}

fn preamp(get: fn(&PrefsValues) -> i32, set: fn(&mut PrefsValues, i32)) -> Slider {
    Slider {
        min: tenths(limits::RG_PREAMP_DB.0),
        max: tenths(limits::RG_PREAMP_DB.1),
        step: 5,
        page: 30,
        get,
        set,
        text: db_text,
    }
}

/// Playback: ReplayGain; crossfade and fades; resume and Stop after current.
pub fn playback() -> Vec<Row> {
    vec![
        Row::title("ReplayGain"),
        Row::combo(
            "Mode:",
            RG_MODES,
            |v, _| index_of(ReplayGainMode::ALL, &v.settings.playback.replaygain),
            |v, _, i| {
                v.settings.playback.replaygain =
                    pick(ReplayGainMode::ALL, i, v.settings.playback.replaygain)
            },
        ),
        Row::slider(
            "Preamp with RG info:",
            preamp(
                |v| tenths(v.settings.playback.rg_preamp_db),
                |v, x| v.settings.playback.rg_preamp_db = x as f32 / 10.0,
            ),
        )
        .enabled_if(rg_on),
        Row::slider(
            "Preamp without RG info:",
            preamp(
                |v| tenths(v.settings.playback.rg_preamp_untagged_db),
                |v, x| v.settings.playback.rg_preamp_untagged_db = x as f32 / 10.0,
            ),
        )
        .enabled_if(rg_on),
        Row::check(
            "Prevent clipping",
            |v| v.settings.playback.rg_prevent_clipping,
            |v, on| v.settings.playback.rg_prevent_clipping = on,
        )
        .enabled_if(rg_on),
        Row::title("Transitions"),
        Row::slider(
            "Crossfade:",
            Slider {
                min: tenths(limits::CROSSFADE_S.0),
                max: tenths(limits::CROSSFADE_S.1),
                step: 5,
                page: 10,
                get: |v| tenths(v.settings.playback.crossfade_s),
                set: |v, x| v.settings.playback.crossfade_s = x as f32 / 10.0,
                text: crossfade_text,
            },
        ),
        // `crossfade_same_album` off: consecutive tracks of one album stay gapless.
        Row::check(
            "Crossfade between tracks of the same album",
            |v| v.settings.playback.crossfade_same_album,
            |v, on| v.settings.playback.crossfade_same_album = on,
        )
        .enabled_if(|v| v.settings.playback.crossfade_s > 0.0),
        Row::slider(
            "Pause and stop fade:",
            Slider {
                min: limits::FADE_MS.0 as i32,
                max: limits::FADE_MS.1 as i32,
                step: 10,
                page: 50,
                get: |v| v.settings.playback.fade_ms as i32,
                set: |v, x| v.settings.playback.fade_ms = x.max(0) as u32,
                text: fade_text,
            },
        ),
        Row::title("Behavior"),
        Row::check(
            "Resume playback on startup",
            |v| v.settings.playback.resume,
            |v, on| v.settings.playback.resume = on,
        ),
        Row::check(
            "Keep \u{201C}Stop after current\u{201D} on after it stops",
            |v| v.keep_stop_after_current,
            |v, on| v.keep_stop_after_current = on,
        ),
    ]
}

/// Output › Device entries: Follow default, the devices, and the stored
/// device when it is not connected.
pub fn device_names(v: &PrefsValues, info: &AppInfo) -> Vec<String> {
    let mut names = vec!["Follow default".to_string()];
    names.extend(info.devices.iter().map(|d| d.name.clone()));
    if device_missing(v, info) {
        names.push(UNAVAILABLE_DEVICE.into());
    }
    names
}

fn device_missing(v: &PrefsValues, info: &AppInfo) -> bool {
    v.settings
        .output
        .device_id()
        .is_some_and(|id| !info.devices.iter().any(|d| d.id.eq_ignore_ascii_case(id)))
}

pub fn device_index(v: &PrefsValues, info: &AppInfo) -> usize {
    match v.settings.output.device_id() {
        None => 0,
        Some(id) => info
            .devices
            .iter()
            .position(|d| d.id.eq_ignore_ascii_case(id))
            .map_or(info.devices.len() + 1, |i| i + 1),
    }
}

/// Entry `i` picked: the unavailable entry keeps the stored device.
pub fn set_device(v: &mut PrefsValues, info: &AppInfo, i: usize) {
    if i == 0 {
        v.settings.output.device = OutputSettings::DEFAULT_DEVICE.to_string();
    } else if let Some(d) = info.devices.get(i - 1) {
        v.settings.output.device = d.id.clone();
    }
}

/// Output › the bit-perfect line.
pub fn bit_perfect_text(info: &AppInfo) -> String {
    if info.bit_perfect.is_empty() {
        "Bit-perfect: unknown".into()
    } else {
        info.bit_perfect.clone()
    }
}

/// Output: device, exclusive mode, buffer; the bit-perfect status.
pub fn output() -> Vec<Row> {
    vec![
        Row::title("Device"),
        Row::combo_with(
            "Device:",
            Choices::Dynamic(device_names),
            device_index,
            set_device,
        )
        .wide(),
        Row::check(
            "Exclusive mode",
            |v| v.settings.output.exclusive,
            |v, on| v.settings.output.exclusive = on,
        ),
        Row::slider(
            "Buffer:",
            Slider {
                min: limits::BUFFER_MS.0 as i32,
                max: limits::BUFFER_MS.1 as i32,
                step: 10,
                page: 50,
                get: |v| v.settings.output.buffer_ms as i32,
                set: |v, x| v.settings.output.buffer_ms = x.max(0) as u32,
                text: ms_text,
            },
        ),
        Row::title("Signal path"),
        Row::info("", |_, info| bit_perfect_text(info)),
    ]
}

/// DSP: equalizer on / off and its window; speed.
pub fn dsp() -> Vec<Row> {
    vec![
        Row::title("Equalizer"),
        Row::check(
            "Enable equalizer",
            |v| v.settings.dsp.eq_enabled,
            |v, on| v.settings.dsp.eq_enabled = on,
        ),
        Row::buttons(&[("Open equalizer\u{2026}", PrefsCmd::OpenEqualizer)]),
        Row::title("Speed"),
        Row::slider(
            "Speed:",
            Slider {
                min: (limits::SPEED.0 * 100.0).round() as i32,
                max: (limits::SPEED.1 * 100.0).round() as i32,
                step: 5,
                page: 25,
                get: |v| (v.settings.playback.speed * 100.0).round() as i32,
                set: |v, x| v.settings.playback.speed = x as f32 / 100.0,
                text: speed_text,
            },
        ),
    ]
}

/// Lyrics: the source order (§13.1, only LRCLIB can be switched off) with the
/// prefetch of the next track's lyrics (an LRCLIB request, §13.2); the global
/// lyrics folder; the cache.
pub fn lyrics() -> Vec<Row> {
    vec![
        Row::title("Sources"),
        Row::line("Lyrics are looked up in this order:").secondary(),
        Row::line("1. Tags of the audio file").indent(CHECK_INDENT),
        Row::line("2. A .lrc or .txt file next to it, then the global lyrics folder")
            .indent(CHECK_INDENT),
        Row::line("3. Lyrics cache").indent(CHECK_INDENT),
        Row::check(
            "4. LRCLIB (lrclib.net)",
            |v| v.settings.lyrics.lrclib,
            |v, on| v.settings.lyrics.lrclib = on,
        ),
        Row::check(
            "Fetch the next track\u{2019}s lyrics in advance",
            |v| v.settings.lyrics.prefetch_next,
            |v, on| v.settings.lyrics.prefetch_next = on,
        )
        .indent(CHECK_INDENT)
        .enabled_if(|v| v.settings.lyrics.lrclib),
        Row::title("Global lyrics folder"),
        Row::text(
            "Folder:",
            TextBox {
                id: LYRICS_FOLDER_ID,
                cue: "None",
                limit: 1024,
                width: 0,
                unit: "",
                button: Some(("Browse\u{2026}", PrefsCmd::PickLyricsFolder)),
                get: |v| v.settings.lyrics.global_folder.clone(),
                set: |v, s| v.settings.lyrics.global_folder = s.trim().to_string(),
            },
        ),
        Row::title("Cache"),
        Row::buttons(&[("Clear cache", PrefsCmd::ClearLyricsCache)]),
    ]
}

/// Album Art › cache size box: whole megabytes; anything else keeps the value.
fn set_cache_mb(v: &mut PrefsValues, s: &str) {
    if let Ok(mb) = s.trim().parse::<u32>() {
        v.settings.art.cache_mb = mb;
    }
}

/// Album Art: online search; cache size and Clear cache.
pub fn album_art() -> Vec<Row> {
    vec![
        Row::title("Online"),
        Row::check(
            "Search for album art online",
            |v| v.settings.art.online,
            |v, on| v.settings.art.online = on,
        ),
        Row::title("Cache"),
        Row::text(
            "Cache size:",
            TextBox {
                id: ART_CACHE_ID,
                cue: "",
                limit: 7,
                width: 80,
                unit: "MB",
                button: None,
                get: |v| v.settings.art.cache_mb.to_string(),
                set: set_cache_mb,
            },
        )
        .note(|_, _| "0 turns the cache off".into()),
        Row::buttons(&[("Clear cache", PrefsCmd::ClearArtCache)]),
    ]
}

/// Radio: clear the recently played stations; export the favorites.
pub fn radio() -> Vec<Row> {
    vec![
        Row::title("Recently played"),
        Row::buttons(&[("Clear recently played", PrefsCmd::ClearRadioRecent)]),
        Row::title("Favorites"),
        Row::buttons(&[("Export favorites\u{2026}", PrefsCmd::ExportRadioFavorites)])
            .note(|_, _| "Saved as an M3U8 playlist".into()),
    ]
}

/// Advanced: log level; data folder; reset.
pub fn advanced() -> Vec<Row> {
    vec![
        Row::title("Logging"),
        Row::combo(
            "Log level:",
            LOG_LEVELS,
            |v, _| index_of(&LEVELS, &v.log_level),
            |v, _, i| v.log_level = pick(&LEVELS, i, v.log_level),
        ),
        Row::title("Data"),
        Row::buttons(&[("Open data folder", PrefsCmd::OpenDataFolder)]),
        Row::title("Reset"),
        Row::buttons(&[("Reset all settings\u{2026}", PrefsCmd::ResetAllSettings)]),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::prefs_form::{default_values, Effect, FormPage, Kind, Target};
    use super::*;
    use crate::geom::Rect;
    use crate::sys::mmdevice::DeviceInfo;
    use crate::sys::window::Mods;

    fn measure(s: &str, _w: u16) -> i32 {
        s.chars().count() as i32 * 7
    }

    fn row_named(rows: &[Row], label: &str) -> usize {
        rows.iter()
            .position(|r| r.label == label)
            .unwrap_or_else(|| panic!("row {label:?}"))
    }

    /// Picks entry `i` of the combo labelled `label` on a fresh page.
    fn choose(rows: fn() -> Vec<Row>, label: &str, i: usize, v: &mut PrefsValues, info: &AppInfo) {
        let mut f = FormPage::new(rows());
        let row = row_named(f.rows(), label);
        f.choose(row, i, v, info);
    }

    fn shown(rows: fn() -> Vec<Row>, label: &str, v: &PrefsValues, info: &AppInfo) -> usize {
        let f = FormPage::new(rows());
        let row = row_named(f.rows(), label);
        f.combo_index(row, v, info).expect("combo")
    }

    fn toggle(rows: fn() -> Vec<Row>, label: &str, v: &mut PrefsValues) -> Effect {
        let mut f = FormPage::new(rows());
        let row = row_named(f.rows(), label);
        f.press(Target::row(row), v)
    }

    fn slider_value(rows: fn() -> Vec<Row>, label: &str, v: &PrefsValues) -> (i32, String) {
        let f = FormPage::new(rows());
        let row = row_named(f.rows(), label);
        match &f.rows()[row].kind {
            Kind::Slider(s) => ((s.get)(v), (s.text)((s.get)(v))),
            _ => panic!("slider {label:?}"),
        }
    }

    fn key(rows: fn() -> Vec<Row>, label: &str, vk: u32, v: &mut PrefsValues) {
        let mut f = FormPage::new(rows());
        let row = row_named(f.rows(), label);
        f.key(Target::row(row), vk, Mods::NONE, v, &AppInfo::default());
    }

    const VK_RIGHT: u32 = 0x27;
    const VK_LEFT: u32 = 0x25;
    const VK_END: u32 = 0x23;
    const VK_HOME: u32 = 0x24;

    #[test]
    fn general_maps_to_the_settings() {
        let mut v = default_values();
        let info = AppInfo::default();
        assert_eq!(shown(general, "Language:", &v, &info), 0);
        choose(general, "Language:", 2, &mut v, &info);
        assert_eq!(v.settings.general.language, Language::Tr);
        choose(general, "Layout:", 1, &mut v, &info);
        assert_eq!(v.settings.general.layout, Layout::Advanced);
        choose(general, "Theme:", 2, &mut v, &info);
        assert_eq!(v.settings.general.theme, Theme::Dark);
        assert_eq!(shown(general, "Theme:", &v, &info), 2);
        choose(general, "Rendering:", 2, &mut v, &info);
        assert_eq!(v.settings.general.render, Render::Software);
        assert_eq!(toggle(general, "Minimize to tray", &mut v), Effect::Changed);
        assert_eq!(toggle(general, "Close to tray", &mut v), Effect::Changed);
        assert!(v.settings.general.minimize_to_tray && v.settings.general.close_to_tray);
        toggle(general, "Check for updates", &mut v);
        assert!(!v.settings.general.check_updates);
        // File types: the buttons and the state note.
        let mut f = FormPage::new(general());
        let row = f
            .rows()
            .iter()
            .position(|r| matches!(r.kind, Kind::Buttons(_)))
            .expect("buttons");
        assert_eq!(
            f.press(Target { row, part: 0 }, &mut v),
            Effect::Command(PrefsCmd::RegisterFileTypes)
        );
        assert_eq!(
            f.press(Target { row, part: 1 }, &mut v),
            Effect::Command(PrefsCmd::UnregisterFileTypes)
        );
        let note = f.rows()[row].note.expect("note");
        let mut info = AppInfo::default();
        assert_eq!(note(&v, &info), "");
        info.file_types = Some(true);
        assert_eq!(note(&v, &info), "Registered");
        info.file_types = Some(false);
        assert_eq!(note(&v, &info), "Not registered");
        let r = row_named(f.rows(), "Rendering:");
        assert_eq!(
            f.rows()[r].note.map(|n| n(&v, &info)),
            Some(RESTART_NOTE.into())
        );
    }

    #[test]
    fn display_maps_to_the_settings() {
        let mut v = default_values();
        let info = AppInfo::default();
        let f = FormPage::new(display());
        let row = row_named(f.rows(), "Grouping:");
        assert!(f.edit_text(row, "%genre%", &mut v));
        assert_eq!(v.settings.display.group_format, "%genre%");
        // The preview formats the sample track like the playlist header.
        assert_eq!(
            group_preview("%album artist% \u{2013} %album%[ (%date%)]"),
            "Northern Static \u{2013} Low Tide Radio (2019)"
        );
        assert_eq!(group_preview("%genre%"), "Indie Rock");
        assert_eq!(group_preview("  "), "");
        toggle(display, "Cursor follows playback", &mut v);
        assert!(!v.settings.display.cursor_follows_playback);
        choose(display, "Font size:", 2, &mut v, &info);
        assert_eq!(v.settings.display.lyrics_font, LyricsFont::Large);
        choose(display, "Alignment:", 1, &mut v, &info);
        assert_eq!(v.settings.display.lyrics_align, LyricsAlign::Center);
        // Right (not offered by the panel) shows as Left.
        v.settings.display.lyrics_align = LyricsAlign::Right;
        assert_eq!(shown(display, "Alignment:", &v, &info), 0);
        choose(display, "Alignment:", 0, &mut v, &info);
        assert_eq!(v.settings.display.lyrics_align, LyricsAlign::Left);
        for (i, view) in crate::library::tree::View::ALL.iter().enumerate() {
            choose(display, "Tree view:", i, &mut v, &info);
            assert_eq!(v.settings.display.tree_view.as_str(), view.key());
            assert_eq!(TREE_VIEWS[i], view.label());
        }
    }

    #[test]
    fn playback_maps_to_the_settings() {
        let mut v = default_values();
        let info = AppInfo::default();
        assert_eq!(shown(playback, "Mode:", &v, &info), 3, "Smart");
        for (i, m) in ReplayGainMode::ALL.iter().enumerate() {
            choose(playback, "Mode:", i, &mut v, &info);
            assert_eq!(v.settings.playback.replaygain, *m);
        }
        assert_eq!(
            slider_value(playback, "Preamp with RG info:", &v),
            (0, "0.0 dB".into())
        );
        key(playback, "Preamp with RG info:", VK_RIGHT, &mut v);
        key(playback, "Preamp with RG info:", VK_RIGHT, &mut v);
        assert_eq!(v.settings.playback.rg_preamp_db, 1.0);
        key(playback, "Preamp without RG info:", VK_HOME, &mut v);
        assert_eq!(v.settings.playback.rg_preamp_untagged_db, -15.0);
        assert_eq!(
            slider_value(playback, "Preamp without RG info:", &v),
            (-150, "-15.0 dB".into())
        );
        assert_eq!(db_text(25), "+2.5 dB");
        toggle(playback, "Prevent clipping", &mut v);
        assert!(!v.settings.playback.rg_prevent_clipping);
        // Crossfade 0–10 s in 0.5 s steps; Off at 0.
        assert_eq!(slider_value(playback, "Crossfade:", &v), (0, "Off".into()));
        key(playback, "Crossfade:", VK_RIGHT, &mut v);
        assert_eq!(v.settings.playback.crossfade_s, 0.5);
        key(playback, "Crossfade:", VK_END, &mut v);
        assert_eq!(
            slider_value(playback, "Crossfade:", &v),
            (100, "10.0 s".into())
        );
        // Fade 0–500 ms in 10 ms steps.
        assert_eq!(
            slider_value(playback, "Pause and stop fade:", &v),
            (150, "150 ms".into())
        );
        key(playback, "Pause and stop fade:", VK_LEFT, &mut v);
        assert_eq!(v.settings.playback.fade_ms, 140);
        key(playback, "Pause and stop fade:", VK_HOME, &mut v);
        assert_eq!(fade_text(0), "Off");
        toggle(playback, "Resume playback on startup", &mut v);
        assert!(!v.settings.playback.resume);
        let keep = "Keep \u{201C}Stop after current\u{201D} on after it stops";
        toggle(playback, keep, &mut v);
        assert!(v.keep_stop_after_current);
    }

    #[test]
    fn playback_rows_depend_on_replaygain_and_crossfade() {
        let rows = playback();
        let mut v = default_values();
        let enabled = |label: &str, v: &PrefsValues| rows[row_named(&rows, label)].is_enabled(v);
        let same_album = "Crossfade between tracks of the same album";
        assert!(enabled("Preamp with RG info:", &v));
        assert!(!enabled(same_album, &v), "no crossfade");
        v.settings.playback.crossfade_s = 2.0;
        assert!(enabled(same_album, &v));
        v.settings.playback.replaygain = ReplayGainMode::Off;
        for label in [
            "Preamp with RG info:",
            "Preamp without RG info:",
            "Prevent clipping",
        ] {
            assert!(!enabled(label, &v), "{label}");
        }
        assert!(enabled("Mode:", &v));
        // A disabled checkbox does not toggle.
        v.settings.playback.crossfade_s = 0.0;
        assert_eq!(toggle(playback, same_album, &mut v), Effect::None);
        assert!(!v.settings.playback.crossfade_same_album);
    }

    #[test]
    fn output_maps_devices_and_settings() {
        let mut v = default_values();
        let info = AppInfo {
            devices: vec![
                DeviceInfo {
                    id: "{dev-a}".into(),
                    name: "Speakers".into(),
                },
                DeviceInfo {
                    id: "{dev-b}".into(),
                    name: "Headphones".into(),
                },
            ],
            bit_perfect: "Bit-perfect: no (shared mode)".into(),
            file_types: None,
        };
        assert_eq!(
            device_names(&v, &info),
            ["Follow default", "Speakers", "Headphones"]
        );
        assert_eq!(device_index(&v, &info), 0);
        choose(output, "Device:", 2, &mut v, &info);
        assert_eq!(v.settings.output.device, "{dev-b}");
        assert_eq!(device_index(&v, &info), 2);
        // Ids compare without case, like the Output device menu.
        v.settings.output.device = "{DEV-A}".into();
        assert_eq!(device_index(&v, &info), 1);
        choose(output, "Device:", 0, &mut v, &info);
        assert_eq!(v.settings.output.device, OutputSettings::DEFAULT_DEVICE);
        // A stored device that is not connected: its own entry, kept when picked.
        v.settings.output.device = "{gone}".into();
        assert_eq!(
            device_names(&v, &info).last().map(String::as_str),
            Some(UNAVAILABLE_DEVICE)
        );
        assert_eq!(device_index(&v, &info), 3);
        choose(output, "Device:", 3, &mut v, &info);
        assert_eq!(v.settings.output.device, "{gone}");
        toggle(output, "Exclusive mode", &mut v);
        assert!(v.settings.output.exclusive);
        assert_eq!(slider_value(output, "Buffer:", &v), (100, "100 ms".into()));
        key(output, "Buffer:", VK_HOME, &mut v);
        assert_eq!(v.settings.output.buffer_ms, 50);
        key(output, "Buffer:", VK_END, &mut v);
        assert_eq!(v.settings.output.buffer_ms, 500);
        assert_eq!(bit_perfect_text(&info), "Bit-perfect: no (shared mode)");
        assert_eq!(
            bit_perfect_text(&AppInfo::default()),
            "Bit-perfect: unknown"
        );
    }

    #[test]
    fn dsp_maps_to_the_settings() {
        let mut v = default_values();
        toggle(dsp, "Enable equalizer", &mut v);
        assert!(v.settings.dsp.eq_enabled);
        let mut f = FormPage::new(dsp());
        let row = f
            .rows()
            .iter()
            .position(|r| matches!(r.kind, Kind::Buttons(_)))
            .expect("button");
        assert_eq!(
            f.press(Target { row, part: 0 }, &mut v),
            Effect::Command(PrefsCmd::OpenEqualizer)
        );
        assert_eq!(
            slider_value(dsp, "Speed:", &v),
            (100, "1.00\u{00D7}".into())
        );
        key(dsp, "Speed:", VK_RIGHT, &mut v);
        assert_eq!(v.settings.playback.speed, 1.05);
        key(dsp, "Speed:", VK_HOME, &mut v);
        assert_eq!(slider_value(dsp, "Speed:", &v), (50, "0.50\u{00D7}".into()));
        key(dsp, "Speed:", VK_END, &mut v);
        assert_eq!(v.settings.playback.speed, 2.0);
    }

    #[test]
    fn lyrics_maps_to_the_settings() {
        let mut v = default_values();
        let rows = lyrics();
        let prefetch = "Fetch the next track\u{2019}s lyrics in advance";
        assert!(rows[row_named(&rows, prefetch)].is_enabled(&v));
        toggle(lyrics, "4. LRCLIB (lrclib.net)", &mut v);
        assert!(!v.settings.lyrics.lrclib);
        assert!(
            !rows[row_named(&rows, prefetch)].is_enabled(&v),
            "an LRCLIB request"
        );
        v.settings.lyrics.lrclib = true;
        toggle(lyrics, prefetch, &mut v);
        assert!(!v.settings.lyrics.prefetch_next);
        let mut f = FormPage::new(lyrics());
        let row = row_named(f.rows(), "Folder:");
        assert!(f.edit_text(row, " D:\\Lyrics ", &mut v));
        assert_eq!(v.settings.lyrics.global_folder, "D:\\Lyrics");
        assert_eq!(
            f.press(Target { row, part: 1 }, &mut v),
            Effect::Command(PrefsCmd::PickLyricsFolder)
        );
        let clear = f
            .rows()
            .iter()
            .position(|r| matches!(r.kind, Kind::Buttons(_)))
            .expect("clear");
        assert_eq!(
            f.press(Target::row(clear), &mut v),
            Effect::Command(PrefsCmd::ClearLyricsCache)
        );
    }

    #[test]
    fn album_art_maps_to_the_settings() {
        let mut v = default_values();
        toggle(album_art, "Search for album art online", &mut v);
        assert!(!v.settings.art.online);
        let mut f = FormPage::new(album_art());
        let row = row_named(f.rows(), "Cache size:");
        assert!(f.edit_text(row, "512", &mut v));
        assert_eq!(v.settings.art.cache_mb, 512);
        // Not a number: the value stays.
        assert!(!f.edit_text(row, "lots", &mut v));
        assert!(!f.edit_text(row, "-5", &mut v));
        assert!(!f.edit_text(row, "", &mut v));
        assert_eq!(v.settings.art.cache_mb, 512);
        assert!(f.edit_text(row, "0", &mut v));
        assert_eq!(v.settings.art.cache_mb, 0);
        let clear = f
            .rows()
            .iter()
            .position(|r| matches!(r.kind, Kind::Buttons(_)))
            .expect("clear");
        assert_eq!(
            f.press(Target::row(clear), &mut v),
            Effect::Command(PrefsCmd::ClearArtCache)
        );
    }

    #[test]
    fn radio_and_advanced_buttons_and_log_level() {
        let mut v = default_values();
        let info = AppInfo::default();
        let mut f = FormPage::new(radio());
        let order: Vec<Effect> = f
            .focus_order(&v)
            .into_iter()
            .map(|t| f.press(t, &mut v))
            .collect::<Vec<_>>();
        assert_eq!(
            order,
            [
                Effect::Command(PrefsCmd::ClearRadioRecent),
                Effect::Command(PrefsCmd::ExportRadioFavorites)
            ]
        );
        assert_eq!(shown(advanced, "Log level:", &v, &info), 2, "Info");
        for (i, level) in LEVELS.iter().enumerate() {
            choose(advanced, "Log level:", i, &mut v, &info);
            assert_eq!(v.log_level, *level);
        }
        let mut f = FormPage::new(advanced());
        let cmds: Vec<Effect> = f
            .focus_order(&v)
            .into_iter()
            .skip(1)
            .map(|t| f.press(t, &mut v))
            .collect();
        assert_eq!(
            cmds,
            [
                Effect::Command(PrefsCmd::OpenDataFolder),
                Effect::Command(PrefsCmd::ResetAllSettings)
            ]
        );
    }

    #[test]
    fn every_page_fits_the_smallest_window() {
        // Content area of the 640×480 window (§7.7): right of the page list,
        // above the bottom buttons.
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let p = |v| crate::geom::px(v, scale);
            let row_y = p(480) - p(12) - p(23);
            let area = Rect::new(
                p(12) + p(180) + p(12),
                p(12),
                p(640) - p(12) - p(180) - p(12) - p(12),
                row_y - 2 * p(12),
            );
            for (name, rows) in [
                ("General", general as fn() -> Vec<Row>),
                ("Display", display),
                ("Playback", playback),
                ("Output", output),
                ("DSP", dsp),
                ("Lyrics", lyrics),
                ("Album Art", album_art),
                ("Radio", radio),
                ("Advanced", advanced),
            ] {
                let mut f = FormPage::new(rows());
                let m = |s: &str, w: u16| (measure(s, w) as f32 * scale).round() as i32;
                f.layout(&m, area, scale);
                assert!(
                    f.bottom() <= area.bottom(),
                    "{name} at {scale}: {} > {}",
                    f.bottom(),
                    area.bottom()
                );
            }
        }
    }

    #[test]
    fn text_box_ids_are_unique() {
        let mut ids = Vec::new();
        for rows in [
            general(),
            display(),
            playback(),
            output(),
            dsp(),
            lyrics(),
            album_art(),
            radio(),
            advanced(),
        ] {
            for r in rows {
                if let Kind::Text(b) = r.kind {
                    ids.push(b.id);
                }
            }
        }
        assert_eq!(ids, [GROUPING_ID, LYRICS_FOLDER_ID, ART_CACHE_ID]);
        assert!(!ids.contains(&super::super::prefs_integrations::TOKEN_ID));
        assert!(!ids.contains(&super::super::prefs_integrations::CLIENT_ID));
    }
}
