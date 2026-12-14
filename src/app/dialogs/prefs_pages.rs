//! The settings pages of the Preferences window (§17.2) as form rows
//! ([`super::prefs_form`]): General, Display (and its Formatting page, Faz
//! 36), Playback, Output, DSP, Lyrics, Album Art, Radio and Advanced. Every row reads and writes the §17.1 keys of
//! [`crate::config::Settings`] (or the two `state.toml` values of
//! [`PrefsValues`]); buttons that act at once send a [`PrefsCmd`].
//!
//! Labels, titles, buttons and fixed combo entries are locale keys of the
//! `[prefs.*]` sections (§18), read by the page in its language; the texts
//! built from the values take the language as an argument.

use super::prefs_form::{text, AppInfo, Choices, Row, Slider, TextBox, CHECK_INDENT};
use super::{PrefsCmd, PrefsValues};
use crate::config::settings::{
    limits, DsdMode, Language, Layout, LyricsAlign, LyricsFont, OutputSettings, Render,
    ReplayGainMode, Theme, TreeView,
};
use crate::i18n::Lang;
use crate::library::track::TrackInfo;
use crate::ui::formats::{self, FormatKind};
use crate::util::log::Level;

/// Control ids of the pages' text boxes (Integrations uses 270 and 271).
pub const GROUPING_ID: u16 = 280;
pub const LYRICS_FOLDER_ID: u16 = 281;
pub const ART_CACHE_ID: u16 = 282;
/// Display › Formatting, in the order of [`FormatKind::ALL`].
pub const FORMAT_IDS: [u16; 6] = [283, 284, 285, 286, 287, 288];

/// General › Rendering: the renderer is chosen when the program starts.
pub const RESTART_NOTE: &str = "prefs.general.restart_note";
/// Output › Device: a stored device that is not connected now.
pub const UNAVAILABLE_DEVICE: &str = "prefs.output.unavailable";
/// Output › Device: the default device, followed when it changes.
const FOLLOW_DEFAULT: &str = "prefs.output.follow_default";
/// A crossfade or fade of zero.
const OFF: &str = "prefs.playback.off";

/// General › Language: Auto (translated), then every language by its own name
/// in every interface language (as Windows lists them), in the order of
/// [`Language::ALL`].
const AUTO: &str = "prefs.general.auto";
const LANGUAGE_NAMES: [&str; 2] = ["English", "T\u{00FC}rk\u{00E7}e"];
/// The View › Layout names.
const LAYOUTS: &[&str] = &[
    "prefs.general.classic",
    "prefs.general.advanced",
    "prefs.general.custom",
];
const THEMES: &[&str] = &[
    "prefs.general.system",
    "prefs.general.light",
    "prefs.general.dark",
];
const RENDERS: &[&str] = &[
    "prefs.general.auto",
    "prefs.general.hardware",
    "prefs.general.software",
];
const FONT_SIZES: &[&str] = &[
    "prefs.display.small",
    "prefs.display.medium",
    "prefs.display.large",
];
/// The lyrics panel aligns left or centred (§13.4).
const ALIGNS: &[&str] = &["prefs.display.left", "prefs.display.center"];
/// The library tree's grouping names (`library::tree::View::label`, in the
/// order of [`TreeView::ALL`]).
const TREE_VIEWS: &[&str] = &[
    "prefs.display.view_artist_album",
    "prefs.display.view_genre_artist_album",
    "prefs.display.view_year_album",
    "prefs.display.view_folder",
];
const RG_MODES: &[&str] = &[
    "prefs.playback.off",
    "prefs.playback.track",
    "prefs.playback.album",
    "prefs.playback.smart",
];
const LOG_LEVELS: &[&str] = &[
    "prefs.advanced.error",
    "prefs.advanced.warn",
    "prefs.advanced.info",
    "prefs.advanced.debug",
];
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
pub fn crossfade_text(lang: Lang, t: i32) -> String {
    if t <= 0 {
        text(lang, OFF).into()
    } else {
        format!("{:.1} s", t as f32 / 10.0)
    }
}

/// `Off`, `150 ms`.
pub fn fade_text(lang: Lang, ms: i32) -> String {
    if ms <= 0 {
        text(lang, OFF).into()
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

/// General › Language entries (see [`LANGUAGE_NAMES`]).
pub fn language_names(lang: Lang, _: &PrefsValues, _: &AppInfo) -> Vec<String> {
    let mut names = vec![text(lang, AUTO).to_string()];
    names.extend(LANGUAGE_NAMES.iter().map(|n| n.to_string()));
    names
}

/// General: language, layout, theme, renderer; tray; file types; updates.
pub fn general() -> Vec<Row> {
    vec![
        Row::title("prefs.general.interface"),
        Row::combo_with(
            "prefs.general.language",
            Choices::Dynamic(language_names),
            |v, _| index_of(Language::ALL, &v.settings.general.language),
            |v, _, i| {
                v.settings.general.language = pick(Language::ALL, i, v.settings.general.language)
            },
        ),
        Row::combo(
            "prefs.general.layout",
            LAYOUTS,
            |v, _| index_of(Layout::ALL, &v.settings.general.layout),
            |v, _, i| v.settings.general.layout = pick(Layout::ALL, i, v.settings.general.layout),
        ),
        Row::combo(
            "prefs.general.theme",
            THEMES,
            |v, _| index_of(Theme::ALL, &v.settings.general.theme),
            |v, _, i| v.settings.general.theme = pick(Theme::ALL, i, v.settings.general.theme),
        ),
        Row::combo(
            "prefs.general.rendering",
            RENDERS,
            |v, _| index_of(Render::ALL, &v.settings.general.render),
            |v, _, i| v.settings.general.render = pick(Render::ALL, i, v.settings.general.render),
        )
        .note(|lang, _, _| text(lang, RESTART_NOTE).into()),
        Row::title("prefs.general.tray"),
        Row::check(
            "prefs.general.minimize_to_tray",
            |v| v.settings.general.minimize_to_tray,
            |v, on| v.settings.general.minimize_to_tray = on,
        ),
        Row::check(
            "prefs.general.close_to_tray",
            |v| v.settings.general.close_to_tray,
            |v, on| v.settings.general.close_to_tray = on,
        ),
        Row::title("prefs.general.file_types"),
        Row::buttons(&[
            ("prefs.general.register", PrefsCmd::RegisterFileTypes),
            ("prefs.general.unregister", PrefsCmd::UnregisterFileTypes),
        ])
        .note(|lang, _, info| file_types_text(lang, info.file_types).into()),
        Row::title("prefs.general.updates"),
        Row::check(
            "prefs.general.check_updates",
            |v| v.settings.general.check_updates,
            |v, on| v.settings.general.check_updates = on,
        ),
    ]
}

/// General › File types state.
pub fn file_types_text(lang: Lang, registered: Option<bool>) -> &'static str {
    match registered {
        Some(true) => text(lang, "prefs.general.registered"),
        Some(false) => text(lang, "prefs.general.not_registered"),
        None => "",
    }
}

/// The track the grouping preview formats.
pub fn sample_track() -> TrackInfo {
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

/// Display › Grouping preset: the group formats offered, in the order of
/// [`GROUP_PRESET_LABELS`] (Faz 19); its last label, "Custom", stands for any
/// other format.
pub const GROUP_PRESETS: &[&str] = &[
    "%album artist% \u{2013} %album%[ (%date%)]",
    "%artist% \u{2013} %album%",
    "%album artist% \u{2013} %album%[ (%date%)]{if totaldiscs > 1} \u{00B7} CD{discnumber}{end}",
    "%album artist%",
    "{genre|\"?\"}",
    "{date:year|\"?\"}",
    "{folder}",
    "",
];
const GROUP_PRESET_LABELS: &[&str] = &[
    "prefs.display.preset_album_year",
    "prefs.display.preset_artist_album",
    "prefs.display.preset_album_disc",
    "prefs.display.preset_album_artist",
    "prefs.display.preset_genre",
    "prefs.display.preset_year",
    "prefs.display.preset_folder",
    "prefs.display.preset_none",
    "prefs.display.preset_custom",
];

/// The Grouping preset entry of `format`: its preset, else "Custom".
fn group_preset_index(format: &str) -> usize {
    let f = format.trim();
    GROUP_PRESETS
        .iter()
        .position(|p| *p == f)
        .unwrap_or(GROUP_PRESETS.len())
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
        Row::title("prefs.display.playlist"),
        Row::combo(
            "prefs.display.group_preset",
            GROUP_PRESET_LABELS,
            |v, _| group_preset_index(&v.settings.display.group_format),
            |v, _, i| {
                if let Some(p) = GROUP_PRESETS.get(i) {
                    v.settings.display.group_format = (*p).to_string();
                }
            },
        ),
        Row::text(
            "prefs.display.grouping",
            TextBox {
                id: GROUPING_ID,
                cue: "prefs.display.no_grouping",
                limit: 512,
                width: 0,
                unit: "",
                button: None,
                get: |v| v.settings.display.group_format.clone(),
                set: |v, s| v.settings.display.group_format = s.to_string(),
            },
        ),
        Row::preview("prefs.display.preview", "prefs.display.no_grouping", |v| {
            group_preview(&v.settings.display.group_format)
        }),
        Row::check(
            "prefs.display.cursor_follows",
            |v| v.settings.display.cursor_follows_playback,
            |v, on| v.settings.display.cursor_follows_playback = on,
        ),
        Row::title("prefs.display.lyrics"),
        Row::combo(
            "prefs.display.font_size",
            FONT_SIZES,
            |v, _| index_of(LyricsFont::ALL, &v.settings.display.lyrics_font),
            |v, _, i| {
                v.settings.display.lyrics_font =
                    pick(LyricsFont::ALL, i, v.settings.display.lyrics_font)
            },
        ),
        Row::combo(
            "prefs.display.alignment",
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
        Row::title("prefs.display.library"),
        Row::combo(
            "prefs.display.tree_view",
            TREE_VIEWS,
            |v, _| index_of(TreeView::ALL, &v.settings.display.tree_view),
            |v, _, i| {
                v.settings.display.tree_view = pick(TreeView::ALL, i, v.settings.display.tree_view)
            },
        ),
    ]
}

/// Display › Formatting (Faz 36): a box per format string of `[display]`
/// with its Reset button and, under it, what it gives for the playing (or
/// selected) track, or why it is not used.
pub fn formatting() -> Vec<Row> {
    type Get = fn(&PrefsValues) -> String;
    type Set = fn(&mut PrefsValues, &str);
    let fields: [(Get, Set); 6] = [
        (
            |v| v.settings.display.window_title.clone(),
            |v, s| v.settings.display.window_title = s.to_string(),
        ),
        (
            |v| v.settings.display.status_bar.clone(),
            |v, s| v.settings.display.status_bar = s.to_string(),
        ),
        (
            |v| v.settings.display.status_bar_right.clone(),
            |v, s| v.settings.display.status_bar_right = s.to_string(),
        ),
        (
            |v| v.settings.display.tray_tooltip.clone(),
            |v, s| v.settings.display.tray_tooltip = s.to_string(),
        ),
        (
            |v| v.settings.display.mini_player_title.clone(),
            |v, s| v.settings.display.mini_player_title = s.to_string(),
        ),
        (
            |v| v.settings.display.mini_player_info.clone(),
            |v, s| v.settings.display.mini_player_info = s.to_string(),
        ),
    ];
    let mut rows = vec![
        Row::title("format_strings.title"),
        Row::line("format_strings.intro").secondary(),
    ];
    for ((kind, id), (get, set)) in FormatKind::ALL.into_iter().zip(FORMAT_IDS).zip(fields) {
        rows.push(Row::text(
            kind.label_key(),
            TextBox {
                id,
                cue: "format_strings.cue",
                limit: formats::PATTERN_MAX,
                width: 0,
                unit: "",
                button: Some(("format_strings.reset", PrefsCmd::ResetFormat(kind))),
                get,
                set,
            },
        ));
        rows.push(Row::format_preview(kind));
    }
    rows
}

fn preamp(get: fn(&PrefsValues) -> i32, set: fn(&mut PrefsValues, i32)) -> Slider {
    Slider {
        min: tenths(limits::RG_PREAMP_DB.0),
        max: tenths(limits::RG_PREAMP_DB.1),
        step: 5,
        page: 30,
        get,
        set,
        text: |_, t| db_text(t),
    }
}

/// Playback: ReplayGain; crossfade and fades; resume and Stop after current.
pub fn playback() -> Vec<Row> {
    vec![
        Row::title("prefs.playback.replaygain"),
        Row::combo(
            "prefs.playback.mode",
            RG_MODES,
            |v, _| index_of(ReplayGainMode::ALL, &v.settings.playback.replaygain),
            |v, _, i| {
                v.settings.playback.replaygain =
                    pick(ReplayGainMode::ALL, i, v.settings.playback.replaygain)
            },
        ),
        Row::slider(
            "prefs.playback.preamp_rg",
            preamp(
                |v| tenths(v.settings.playback.rg_preamp_db),
                |v, x| v.settings.playback.rg_preamp_db = x as f32 / 10.0,
            ),
        )
        .enabled_if(rg_on),
        Row::slider(
            "prefs.playback.preamp_no_rg",
            preamp(
                |v| tenths(v.settings.playback.rg_preamp_untagged_db),
                |v, x| v.settings.playback.rg_preamp_untagged_db = x as f32 / 10.0,
            ),
        )
        .enabled_if(rg_on),
        Row::check(
            "prefs.playback.prevent_clipping",
            |v| v.settings.playback.rg_prevent_clipping,
            |v, on| v.settings.playback.rg_prevent_clipping = on,
        )
        .enabled_if(rg_on),
        Row::title("prefs.playback.transitions"),
        Row::slider(
            "prefs.playback.crossfade",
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
            "prefs.playback.same_album",
            |v| v.settings.playback.crossfade_same_album,
            |v, on| v.settings.playback.crossfade_same_album = on,
        )
        .enabled_if(|v| v.settings.playback.crossfade_s > 0.0),
        Row::slider(
            "prefs.playback.fade",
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
        Row::title("prefs.playback.behavior"),
        Row::check(
            "prefs.playback.resume",
            |v| v.settings.playback.resume,
            |v, on| v.settings.playback.resume = on,
        ),
        Row::check(
            "prefs.playback.keep_stop_after_current",
            |v| v.keep_stop_after_current,
            |v, on| v.keep_stop_after_current = on,
        ),
    ]
}

/// Output › Device entries: Follow default, the devices, and the stored
/// device when it is not connected.
pub fn device_names(lang: Lang, v: &PrefsValues, info: &AppInfo) -> Vec<String> {
    let mut names = vec![text(lang, FOLLOW_DEFAULT).to_string()];
    names.extend(info.devices.iter().map(|d| d.name.clone()));
    if device_missing(v, info) {
        names.push(text(lang, UNAVAILABLE_DEVICE).into());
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

/// Output › the bit-perfect line (the application's text,
/// `Model::bit_perfect_text`, once it has sent one).
pub fn bit_perfect_text(lang: Lang, info: &AppInfo) -> String {
    if info.bit_perfect.is_empty() {
        text(lang, "prefs.output.bit_perfect_unknown").into()
    } else {
        info.bit_perfect.clone()
    }
}

/// Output: device, exclusive mode, buffer; the bit-perfect status.
pub fn output() -> Vec<Row> {
    vec![
        Row::title("prefs.output.device_group"),
        Row::combo_with(
            "prefs.output.device",
            Choices::Dynamic(device_names),
            device_index,
            set_device,
        )
        .wide(),
        Row::check(
            "prefs.output.exclusive",
            |v| v.settings.output.exclusive,
            |v, on| v.settings.output.exclusive = on,
        ),
        // Faz 27: DSD files straight to the DAC (DoP needs exclusive mode).
        Row::check(
            "prefs.output.dop",
            |v| v.settings.output.dsd_output == DsdMode::Dop,
            |v, on| {
                v.settings.output.dsd_output = if on { DsdMode::Dop } else { DsdMode::Pcm };
            },
        ),
        Row::line("prefs.output.dop_hint")
            .secondary()
            .indent(CHECK_INDENT),
        Row::slider(
            "prefs.output.buffer",
            Slider {
                min: limits::BUFFER_MS.0 as i32,
                max: limits::BUFFER_MS.1 as i32,
                step: 10,
                page: 50,
                get: |v| v.settings.output.buffer_ms as i32,
                set: |v, x| v.settings.output.buffer_ms = x.max(0) as u32,
                text: |_, ms| ms_text(ms),
            },
        ),
        Row::title("prefs.output.signal_path"),
        Row::info("", |lang, _, info| bit_perfect_text(lang, info)),
    ]
}

/// DSP: equalizer on / off and its window; speed.
pub fn dsp() -> Vec<Row> {
    vec![
        Row::title("prefs.dsp.equalizer"),
        Row::check(
            "prefs.dsp.enable_equalizer",
            |v| v.settings.dsp.eq_enabled,
            |v, on| v.settings.dsp.eq_enabled = on,
        ),
        Row::buttons(&[("prefs.dsp.open_equalizer", PrefsCmd::OpenEqualizer)]),
        Row::title("prefs.dsp.speed_group"),
        Row::slider(
            "prefs.dsp.speed",
            Slider {
                min: (limits::SPEED.0 * 100.0).round() as i32,
                max: (limits::SPEED.1 * 100.0).round() as i32,
                step: 5,
                page: 25,
                get: |v| (v.settings.playback.speed * 100.0).round() as i32,
                set: |v, x| v.settings.playback.speed = x as f32 / 100.0,
                text: |_, p| speed_text(p),
            },
        ),
    ]
}

/// Lyrics: the source order (§13.1, only LRCLIB can be switched off) with the
/// prefetch of the next track's lyrics (an LRCLIB request, §13.2); the global
/// lyrics folder; the cache.
pub fn lyrics() -> Vec<Row> {
    vec![
        Row::title("prefs.lyrics.sources"),
        Row::line("prefs.lyrics.order").secondary(),
        Row::line("prefs.lyrics.source_tags").indent(CHECK_INDENT),
        Row::line("prefs.lyrics.source_files").indent(CHECK_INDENT),
        Row::line("prefs.lyrics.source_cache").indent(CHECK_INDENT),
        Row::check(
            "prefs.lyrics.lrclib",
            |v| v.settings.lyrics.lrclib,
            |v, on| v.settings.lyrics.lrclib = on,
        ),
        Row::check(
            "prefs.lyrics.prefetch",
            |v| v.settings.lyrics.prefetch_next,
            |v, on| v.settings.lyrics.prefetch_next = on,
        )
        .indent(CHECK_INDENT)
        .enabled_if(|v| v.settings.lyrics.lrclib),
        Row::title("prefs.lyrics.global_folder"),
        Row::text(
            "prefs.lyrics.folder",
            TextBox {
                id: LYRICS_FOLDER_ID,
                cue: "prefs.lyrics.no_folder",
                limit: 1024,
                width: 0,
                unit: "",
                button: Some(("prefs.browse", PrefsCmd::PickLyricsFolder)),
                get: |v| v.settings.lyrics.global_folder.clone(),
                set: |v, s| v.settings.lyrics.global_folder = s.trim().to_string(),
            },
        ),
        Row::title("prefs.cache"),
        Row::buttons(&[("prefs.clear_cache", PrefsCmd::ClearLyricsCache)]),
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
        Row::title("prefs.art.online"),
        Row::check(
            "prefs.art.search_online",
            |v| v.settings.art.online,
            |v, on| v.settings.art.online = on,
        ),
        Row::title("prefs.cache"),
        Row::text(
            "prefs.art.cache_size",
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
        .note(|lang, _, _| text(lang, "prefs.art.cache_off_note").into()),
        Row::buttons(&[("prefs.clear_cache", PrefsCmd::ClearArtCache)]),
    ]
}

/// Radio: clear the recently played stations; export the favorites.
pub fn radio() -> Vec<Row> {
    vec![
        Row::title("prefs.radio.recent"),
        Row::buttons(&[("prefs.radio.clear_recent", PrefsCmd::ClearRadioRecent)]),
        Row::title("prefs.radio.favorites"),
        Row::buttons(&[("prefs.radio.export", PrefsCmd::ExportRadioFavorites)])
            .note(|lang, _, _| text(lang, "prefs.radio.export_note").into()),
    ]
}

/// Advanced: log level; data folder; reset.
pub fn advanced() -> Vec<Row> {
    vec![
        Row::title("prefs.advanced.logging"),
        Row::combo(
            "prefs.advanced.log_level",
            LOG_LEVELS,
            |v, _| index_of(&LEVELS, &v.log_level),
            |v, _, i| v.log_level = pick(&LEVELS, i, v.log_level),
        ),
        Row::title("prefs.advanced.data"),
        Row::buttons(&[
            ("prefs.advanced.open_data_folder", PrefsCmd::OpenDataFolder),
            ("prefs.advanced.backup", PrefsCmd::Backup),
            ("prefs.advanced.restore", PrefsCmd::Restore),
        ]),
        Row::title("prefs.advanced.reset"),
        Row::buttons(&[("prefs.advanced.reset_all", PrefsCmd::ResetAllSettings)]),
    ]
}

#[cfg(test)]
mod tests {
    use super::super::prefs_form::{default_values, Effect, FormPage, Kind, Target};
    use super::*;
    use crate::geom::Rect;
    use crate::i18n::text_in;
    use crate::sys::mmdevice::DeviceInfo;
    use crate::sys::window::Mods;

    fn measure(s: &str, _w: u16) -> i32 {
        s.chars().count() as i32 * 7
    }

    /// The row whose English label is `label`.
    fn row_named(rows: &[Row], label: &str) -> usize {
        rows.iter()
            .position(|r| r.label_in(Lang::En) == label)
            .unwrap_or_else(|| panic!("row {label:?}"))
    }

    /// A page's rows.
    type Rows = fn() -> Vec<Row>;

    /// Every settings page, by its English name.
    const PAGES: [(&str, Rows); 10] = [
        ("General", general),
        ("Display", display),
        ("Formatting", formatting),
        ("Playback", playback),
        ("Output", output),
        ("DSP", dsp),
        ("Lyrics", lyrics),
        ("Album Art", album_art),
        ("Radio", radio),
        ("Advanced", advanced),
    ];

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
            Kind::Slider(s) => ((s.get)(v), (s.text)(Lang::En, (s.get)(v))),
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
        assert_eq!(note(Lang::En, &v, &info), "");
        info.file_types = Some(true);
        assert_eq!(note(Lang::En, &v, &info), "Registered");
        assert_eq!(note(Lang::Tr, &v, &info), "Kayıtlı");
        info.file_types = Some(false);
        assert_eq!(note(Lang::En, &v, &info), "Not registered");
        let r = row_named(f.rows(), "Rendering:");
        assert_eq!(
            f.rows()[r].note.map(|n| n(Lang::En, &v, &info)),
            Some("Applies after restart".into())
        );
        // The languages by their own names; Auto in the interface language.
        assert_eq!(
            language_names(Lang::En, &v, &info),
            ["Auto", "English", "T\u{00FC}rk\u{00E7}e"]
        );
        assert_eq!(
            language_names(Lang::Tr, &v, &info),
            ["Otomatik", "English", "T\u{00FC}rk\u{00E7}e"]
        );
        assert_eq!(
            language_names(Lang::En, &v, &info).len(),
            Language::ALL.len()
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
        // Grouping presets (Faz 19): picking one writes its format; any other
        // format shows as Custom, which keeps the text.
        assert_eq!(GROUP_PRESETS.len() + 1, GROUP_PRESET_LABELS.len());
        choose(display, "Grouping preset:", 1, &mut v, &info);
        assert_eq!(v.settings.display.group_format, GROUP_PRESETS[1]);
        assert_eq!(group_preset_index(&v.settings.display.group_format), 1);
        choose(display, "Grouping preset:", 7, &mut v, &info);
        assert_eq!(v.settings.display.group_format, "");
        assert!(f.edit_text(row, "{genre}/{codec}", &mut v));
        assert_eq!(group_preset_index(&v.settings.display.group_format), 8);
        choose(display, "Grouping preset:", 8, &mut v, &info);
        assert_eq!(v.settings.display.group_format, "{genre}/{codec}");
        assert_eq!(
            group_preset_index(
                &crate::config::settings::Settings::default()
                    .display
                    .group_format
            ),
            0
        );
        assert_eq!(
            group_preview(GROUP_PRESETS[2]),
            "Northern Static \u{2013} Low Tide Radio (2019)"
        );
        assert_eq!(group_preview(GROUP_PRESETS[5]), "2019");
        assert_eq!(
            group_preview(GROUP_PRESETS[6]),
            "C:\\Music\\Northern Static\\Low Tide Radio"
        );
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
            assert_eq!(text_in(Lang::En, TREE_VIEWS[i]), view.label());
        }
        assert_eq!(TREE_VIEWS.len(), TreeView::ALL.len());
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
        assert_eq!(fade_text(Lang::En, 0), "Off");
        assert_eq!(fade_text(Lang::Tr, 0), "Kapalı");
        assert_eq!(crossfade_text(Lang::Tr, 25), "2.5 s");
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
            ..AppInfo::default()
        };
        assert_eq!(
            device_names(Lang::En, &v, &info),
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
            device_names(Lang::En, &v, &info).last().map(String::as_str),
            Some("Unavailable device")
        );
        assert_eq!(device_index(&v, &info), 3);
        choose(output, "Device:", 3, &mut v, &info);
        assert_eq!(v.settings.output.device, "{gone}");
        toggle(output, "Exclusive mode", &mut v);
        assert!(v.settings.output.exclusive);
        assert_eq!(v.settings.output.dsd_output, DsdMode::Pcm);
        toggle(output, "Send DSD to the DAC as DoP", &mut v);
        assert_eq!(v.settings.output.dsd_output, DsdMode::Dop);
        toggle(output, "Send DSD to the DAC as DoP", &mut v);
        assert_eq!(v.settings.output.dsd_output, DsdMode::Pcm);
        assert_eq!(slider_value(output, "Buffer:", &v), (100, "100 ms".into()));
        key(output, "Buffer:", VK_HOME, &mut v);
        assert_eq!(v.settings.output.buffer_ms, 50);
        key(output, "Buffer:", VK_END, &mut v);
        assert_eq!(v.settings.output.buffer_ms, 500);
        assert_eq!(
            bit_perfect_text(Lang::En, &info),
            "Bit-perfect: no (shared mode)"
        );
        assert_eq!(
            bit_perfect_text(Lang::En, &AppInfo::default()),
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
                Effect::Command(PrefsCmd::Backup),
                Effect::Command(PrefsCmd::Restore),
                Effect::Command(PrefsCmd::ResetAllSettings)
            ]
        );
    }

    /// The content area of the Preferences window of client size `size` (96
    /// DPI) at `scale` (§7.7): right of the page list, above the bottom
    /// buttons.
    fn content(size: (i32, i32), scale: f32) -> Rect {
        let p = |v| crate::geom::px(v, scale);
        super::super::prefs::content_rect((p(size.0), p(size.1)), scale)
    }

    #[test]
    fn every_page_fits_the_smallest_window() {
        // In both languages (§18): the page's own language, not the process
        // one (tests run in parallel), and the label column as wide as the
        // longest label of that language.
        for lang in [Lang::En, Lang::Tr] {
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                let area = content((640, 480), scale);
                assert_eq!(
                    area.right(),
                    crate::geom::px(640, scale) - crate::geom::px(12, scale)
                );
                for (name, rows) in PAGES {
                    let mut f = FormPage::new(rows());
                    f.relabel(lang);
                    let m = |s: &str, w: u16| (measure(s, w) as f32 * scale).round() as i32;
                    f.layout(&m, area, scale);
                    assert!(
                        f.bottom() <= area.bottom(),
                        "{name} {lang:?} at {scale}: {} > {}",
                        f.bottom(),
                        area.bottom()
                    );
                    let v = default_values();
                    let labels: Vec<String> = f
                        .cut_texts(&m, area, scale, &v, &AppInfo::default())
                        .into_iter()
                        .filter(|c| c.starts_with("label "))
                        .collect();
                    assert!(labels.is_empty(), "{name} {lang:?} at {scale}: {labels:?}");
                }
            }
        }
    }

    /// The layout follows the page's language: Turkish labels are measured,
    /// not the English ones.
    #[test]
    fn the_label_column_follows_the_language() {
        let area = content((720, 520), 1.0);
        let mut en = FormPage::new(playback());
        en.relabel(Lang::En);
        en.layout(&measure, area, 1.0);
        let mut tr = FormPage::new(playback());
        tr.relabel(Lang::Tr);
        tr.layout(&measure, area, 1.0);
        assert_eq!(tr.lang(), Lang::Tr);
        let row = row_named(en.rows(), "Mode:");
        let widest = |lang: Lang| {
            playback()
                .iter()
                .filter(|r| matches!(r.kind, Kind::Combo(_) | Kind::Slider(_)))
                .map(|r| measure(r.label_in(lang), 400))
                .max()
                .unwrap_or(0)
        };
        assert_eq!(en.rect(row).x, area.x + widest(Lang::En) + 12);
        assert_eq!(tr.rect(row).x, area.x + widest(Lang::Tr) + 12);
        assert_ne!(widest(Lang::En), widest(Lang::Tr));
    }

    /// Demo data from the application for the text checks: two devices, a
    /// stored one that is gone, file types in either state.
    fn infos() -> Vec<AppInfo> {
        let devices = vec![
            DeviceInfo {
                id: "{a}".into(),
                name: "Speakers (High Definition Audio Device)".into(),
            },
            DeviceInfo {
                id: "{b}".into(),
                name: "Headphones (USB Audio Device)".into(),
            },
        ];
        [None, Some(true), Some(false)]
            .into_iter()
            .map(|file_types| AppInfo {
                devices: devices.clone(),
                bit_perfect: String::new(),
                file_types,
                ..AppInfo::default()
            })
            .collect()
    }

    /// Values that bring out every text: a stored device that is gone, a
    /// grouping, a crossfade.
    fn text_values() -> Vec<PrefsValues> {
        let mut gone = default_values();
        gone.settings.output.device = "{gone}".into();
        gone.settings.playback.crossfade_s = 10.0;
        gone.settings.lyrics.global_folder = "D:\\Lyrics".into();
        gone.settings.display.group_format = String::new();
        vec![default_values(), gone]
    }

    /// Every text a page shows, in `lang`: labels, entries, values, notes,
    /// cue banners, button labels.
    fn shown_texts(f: &FormPage, lang: Lang) -> Vec<String> {
        let mut out = Vec::new();
        for v in text_values() {
            for info in infos() {
                for r in f.rows() {
                    out.push(r.label_in(lang).to_string());
                    if let Some(note) = r.note {
                        out.push(note(lang, &v, &info));
                    }
                    match &r.kind {
                        Kind::Combo(c) => out.extend(c.choices.labels(lang, &v, &info)),
                        Kind::Slider(s) => {
                            for x in [s.min, s.min + s.step, s.max, (s.get)(&v)] {
                                out.push((s.text)(lang, x));
                            }
                        }
                        Kind::Text(b) => {
                            out.push(text(lang, b.cue).into());
                            out.extend(b.button.as_ref().map(|&(k, _)| text(lang, k).to_string()));
                        }
                        Kind::Buttons(list) => {
                            out.extend(list.iter().map(|&(k, _)| text(lang, k).to_string()))
                        }
                        Kind::Info(i) => out.push(i(lang, &v, &info)),
                        Kind::Preview { empty, .. } => out.push(text(lang, empty).into()),
                        Kind::FormatPreview(_) => {
                            out.push(text(lang, "format_strings.empty").into());
                            out.extend(
                                super::super::prefs_form::pattern_errors()
                                    .iter()
                                    .map(|e| formats::error_text_in(lang, e)),
                            );
                        }
                        Kind::Title | Kind::Line | Kind::Check { .. } => {}
                    }
                }
            }
        }
        out
    }

    /// Display › Formatting (Faz 36): each box edits its own `[display]` key
    /// and its Reset button asks for that key's default; the previews sit
    /// under the boxes.
    #[test]
    fn formatting_boxes_edit_their_patterns() {
        let mut f = FormPage::new(formatting());
        let mut v = default_values();
        for (i, kind) in FormatKind::ALL.into_iter().enumerate() {
            let label = text_in(Lang::En, kind.label_key());
            let row = row_named(f.rows(), label);
            assert!(matches!(f.rows()[row + 1].kind, Kind::FormatPreview(k) if k == kind));
            assert!(f.edit_text(row, "%title% %album%", &mut v));
            assert_eq!(kind.get(&v.settings.display), "%title% %album%");
            // The other patterns are untouched.
            for other in FormatKind::ALL.into_iter().skip(i + 1) {
                assert_eq!(other.get(&v.settings.display), other.default_pattern());
            }
            assert_eq!(
                f.press(Target { row, part: 1 }, &mut v),
                Effect::Command(PrefsCmd::ResetFormat(kind))
            );
        }
        // Tab order: box, Reset, next box…; the previews take no focus.
        let order = f.focus_order(&v);
        assert_eq!(order.len(), 12);
        assert!(order
            .iter()
            .all(|t| !matches!(f.rows()[t.row].kind, Kind::FormatPreview(_))));
    }

    /// Every key the pages use is in both locale files (they are read through
    /// `i18n::text_in`, which the source scan of `i18n` does not see): a
    /// missing one would show as the key itself.
    #[test]
    fn every_text_of_the_pages_has_a_translation() {
        let keys = [
            RESTART_NOTE,
            UNAVAILABLE_DEVICE,
            FOLLOW_DEFAULT,
            OFF,
            AUTO,
            "prefs.general.registered",
            "prefs.general.not_registered",
            "prefs.output.bit_perfect_unknown",
            "prefs.art.cache_off_note",
            "prefs.radio.export_note",
        ];
        for key in keys {
            assert_ne!(text_in(Lang::En, key), key, "{key} missing in en.toml");
            assert_ne!(text_in(Lang::Tr, key), key, "{key} missing in tr.toml");
        }
        for (name, rows) in PAGES {
            let f = FormPage::new(rows());
            for lang in [Lang::En, Lang::Tr] {
                for s in shown_texts(&f, lang) {
                    let key = s.starts_with("prefs.") || s.starts_with("format_strings.");
                    assert!(!key, "{name} {lang:?}: key {s:?}");
                }
            }
            // A Turkish text differs from the English one somewhere on every page.
            assert_ne!(
                shown_texts(&f, Lang::En),
                shown_texts(&f, Lang::Tr),
                "{name}"
            );
        }
    }

    /// Nothing is cut off or runs into the control after it, in either
    /// language, with the real UI font: every page at the default and the
    /// smallest window size, at the usual scales (§18, §7.7).
    #[test]
    fn every_text_fits_in_both_languages() {
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = crate::sys::d2d::Gfx::new().expect("gfx");
        let mut cut = Vec::new();
        for lang in [Lang::En, Lang::Tr] {
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let m =
                    |s: &str, w: u16| gfx.measure(s, crate::ui::draw::font(scale, w)).ceil() as i32;
                for size in [(720, 520), (640, 480)] {
                    let area = content(size, scale);
                    for (name, rows) in PAGES {
                        let mut f = FormPage::new(rows());
                        f.relabel(lang);
                        f.layout(&m, area, scale);
                        for v in text_values() {
                            for info in infos() {
                                for c in f.cut_texts(&m, area, scale, &v, &info) {
                                    let c = format!("{name} {lang:?} {size:?} at {scale}: {c}");
                                    if !cut.contains(&c) {
                                        cut.push(c);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(cut.is_empty(), "{cut:#?}");
        // The check itself finds texts that do not fit.
        let m = |s: &str, w: u16| gfx.measure(s, crate::ui::draw::font(1.0, w)).ceil() as i32;
        let narrow = Rect::new(0, 0, 300, 1000);
        let mut f = FormPage::new(general());
        f.relabel(Lang::Tr);
        f.layout(&m, narrow, 1.0);
        let v = default_values();
        let found = f.cut_texts(&m, narrow, 1.0, &v, &AppInfo::default());
        assert!(found.iter().any(|c| c.starts_with("note ")), "{found:?}");
    }

    #[test]
    fn text_box_ids_are_unique() {
        let mut ids = Vec::new();
        for rows in [
            general(),
            display(),
            formatting(),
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
        let mut expected = vec![GROUPING_ID];
        expected.extend(FORMAT_IDS);
        expected.extend([LYRICS_FOLDER_ID, ART_CACHE_ID]);
        assert_eq!(ids, expected);
        assert!(!ids.contains(&super::super::prefs_integrations::TOKEN_ID));
        assert!(!ids.contains(&super::super::prefs_integrations::CLIENT_ID));
    }
}
