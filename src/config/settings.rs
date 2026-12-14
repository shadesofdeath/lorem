//! `config.toml` (README §17.1): typed settings with the README defaults,
//! lenient loading and atomic saving.
//!
//! [`Settings::load`] never fails. A missing file gives the defaults, a file
//! that is not valid TOML is kept as `config.toml.bak`, missing keys take
//! their defaults, and invalid values — unknown spellings, wrong types,
//! numbers out of range — are replaced or clamped with a short warning each.

use super::file;
use crate::audio::dsp::chain::{self, Effect};
use crate::audio::dsp::convolver::{ConvolverSettings, ImpulseResponse};
use crate::audio::dsp::crossfeed::CrossfeedSettings;
use crate::audio::dsp::declick::DeclickSettings;
use crate::audio::dsp::dehum::{DehumSettings, Mains};
use crate::audio::dsp::peq::{Band, PeqSettings};
use crate::i18n::{self, Lang};
use crate::t;
use crate::ui::formats;
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::path::Path;
use toml::{Table, Value};

/// Inclusive `(min, max)` ranges of the numeric settings (README §8.1,
/// §17.2); [`Settings::load`] clamps values outside them.
pub mod limits {
    use crate::audio::dsp::{convolver, crossfeed, declick, dehum, peq};

    /// `playback.volume_db`.
    pub const VOLUME_DB: (f32, f32) = (-60.0, 0.0);
    /// `playback.rg_preamp_db` and `playback.rg_preamp_untagged_db`.
    pub const RG_PREAMP_DB: (f32, f32) = (-15.0, 15.0);
    /// `playback.crossfade_s` (0 = off, gapless).
    pub const CROSSFADE_S: (f32, f32) = (0.0, 10.0);
    /// `playback.fade_ms` (pause/stop fade).
    pub const FADE_MS: (u32, u32) = (0, 500);
    /// `playback.speed`.
    pub const SPEED: (f32, f32) = (0.5, 2.0);
    /// `output.buffer_ms`.
    pub const BUFFER_MS: (u32, u32) = (50, 500);
    /// `output.asio_channel_offset` (Faz 34): the first output channel, 0-based.
    pub const ASIO_CHANNEL: (u32, u32) = (0, 255);
    /// Each `dsp.eq_bands_db` value and `dsp.eq_preamp_db`.
    pub const EQ_DB: (f32, f32) = (-12.0, 12.0);
    /// Number of `dsp.eq_bands_db` values.
    pub const EQ_BANDS: usize = 10;
    /// `dsp.peq_preamp_db` (Faz 26).
    pub const PEQ_PREAMP_DB: (f32, f32) = (-peq::MAX_PREAMP_DB, peq::MAX_PREAMP_DB);
    /// The gain of each `dsp.peq_bands` entry (dB).
    pub const PEQ_GAIN_DB: (f32, f32) = (-peq::MAX_GAIN_DB, peq::MAX_GAIN_DB);
    /// The frequency of each `dsp.peq_bands` entry (Hz).
    pub const PEQ_FREQ_HZ: (f32, f32) = (peq::MIN_FREQ_HZ, peq::MAX_FREQ_HZ);
    /// The Q of each `dsp.peq_bands` entry.
    pub const PEQ_Q: (f32, f32) = (peq::MIN_Q, peq::MAX_Q);
    /// Most `dsp.peq_bands` entries.
    pub const PEQ_BANDS: usize = peq::MAX_BANDS;
    /// `dsp.crossfeed_cutoff_hz`.
    pub const CROSSFEED_CUTOFF_HZ: (f32, f32) =
        (crossfeed::MIN_CUTOFF_HZ, crossfeed::MAX_CUTOFF_HZ);
    /// `dsp.crossfeed_feed_db`.
    pub const CROSSFEED_FEED_DB: (f32, f32) = (crossfeed::MIN_FEED_DB, crossfeed::MAX_FEED_DB);
    /// `dsp.convolver_gain_db` (Faz 33).
    pub const CONVOLVER_GAIN_DB: (f32, f32) = (convolver::MIN_GAIN_DB, convolver::MAX_GAIN_DB);
    /// `dsp.convolver_mix` (percent wet).
    pub const CONVOLVER_MIX: (u32, u32) = (0, 100);
    /// `dsp.declick_sensitivity` (Faz 48, percent).
    pub const DECLICK_SENSITIVITY: (u32, u32) =
        (declick::MIN_SENSITIVITY, declick::MAX_SENSITIVITY);
    /// `dsp.dehum_harmonics`: notched multiples above the mains frequency.
    pub const DEHUM_HARMONICS: (u32, u32) = (dehum::MIN_HARMONICS, dehum::MAX_HARMONICS);
    /// `dsp.dehum_q`.
    pub const DEHUM_Q: (f32, f32) = (dehum::MIN_Q, dehum::MAX_Q);
    /// `dsp.dehum_rumble_hz`.
    pub const DEHUM_RUMBLE_HZ: (f32, f32) = (dehum::MIN_RUMBLE_HZ, dehum::MAX_RUMBLE_HZ);
    /// `cd.read_offset` (Faz 39), samples.
    pub const CD_OFFSET: (f64, f64) = (
        -(crate::cd::access::MAX_OFFSET as f64),
        crate::cd::access::MAX_OFFSET as f64,
    );
    /// `cd.passes`: reads per sector in secure mode.
    pub const CD_PASSES: (u32, u32) = (2, 8);
    /// `cd.max_rereads`.
    pub const CD_REREADS: (u32, u32) = (0, 50);
}

/// Declares a closed set of string values: the enum plus `ALL`, `KEYS`,
/// `as_str`, `parse` (surrounding spaces and ASCII case ignored), `Display`
/// and serde impls. An unknown spelling is a deserialization error, which
/// [`Settings::load`] turns into a warning and the default value.
macro_rules! config_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident = $key:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
        pub enum $name {
            $( $(#[$vmeta])* $variant, )+
        }

        impl $name {
            /// Every value, in schema order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            /// The file spellings, in the order of `ALL`.
            pub const KEYS: &'static [&'static str] = &[$($key),+];

            /// The spelling written to the file.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $key,)+
                }
            }

            /// Parses a file spelling; surrounding spaces and ASCII case are ignored.
            pub fn parse(s: &str) -> Option<$name> {
                let s = s.trim();
                $name::ALL.iter().copied().find(|v| v.as_str().eq_ignore_ascii_case(s))
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> Result<$name, D::Error> {
                let s = <String as ::serde::Deserialize>::deserialize(d)?;
                $name::parse(&s).ok_or_else(|| {
                    <D::Error as ::serde::de::Error>::unknown_variant(&s, $name::KEYS)
                })
            }
        }
    };
}
pub(crate) use config_enum;

config_enum! {
    /// `general.language` (README §18): `auto` picks Turkish when the Windows
    /// UI language is Turkish, English otherwise.
    pub enum Language {
        #[default]
        Auto = "auto",
        En = "en",
        Tr = "tr",
    }
}

config_enum! {
    /// `general.layout`: classic = layout A, advanced = layout B. Same
    /// spellings as `ui::state::LayoutKind::key`.
    pub enum Layout {
        #[default]
        Classic = "classic",
        Advanced = "advanced",
        /// Faz 20: the panels picked in View › Layout › Customize… (kept in
        /// `state.toml`'s `[custom_layout]`).
        Custom = "custom",
    }
}

config_enum! {
    /// `general.theme`: `system` follows the Windows app theme. Same
    /// spellings as `ui::theme::ThemeMode::as_str`.
    pub enum Theme {
        #[default]
        System = "system",
        Light = "light",
        Dark = "dark",
    }
}

config_enum! {
    /// `general.render`: Direct2D rendering on the GPU, in software, or chosen
    /// by the app.
    pub enum Render {
        #[default]
        Auto = "auto",
        Hardware = "hardware",
        Software = "software",
    }
}

config_enum! {
    /// `display.lyrics_font`: lyrics text size.
    pub enum LyricsFont {
        Small = "small",
        #[default]
        Medium = "medium",
        Large = "large",
    }
}

config_enum! {
    /// `display.lyrics_align`: lyrics text alignment.
    pub enum LyricsAlign {
        #[default]
        Left = "left",
        Center = "center",
        Right = "right",
    }
}

/// `display.vis_refresh_hz` (Faz 32): redraws per second of the visualization
/// panels while they play, 30 or 60 (any other number is an invalid value).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum VisRefresh {
    #[default]
    Hz30,
    Hz60,
}

impl VisRefresh {
    pub const ALL: &'static [VisRefresh] = &[VisRefresh::Hz30, VisRefresh::Hz60];

    pub fn hz(self) -> u32 {
        match self {
            VisRefresh::Hz30 => 30,
            VisRefresh::Hz60 => 60,
        }
    }
}

impl TryFrom<u32> for VisRefresh {
    type Error = String;

    fn try_from(hz: u32) -> Result<VisRefresh, String> {
        VisRefresh::ALL
            .iter()
            .copied()
            .find(|r| r.hz() == hz)
            .ok_or_else(|| format!("{hz}: 30 or 60"))
    }
}

impl From<VisRefresh> for u32 {
    fn from(r: VisRefresh) -> u32 {
        r.hz()
    }
}

/// `playback.intro_scan_s` (Faz 43): how much of each track intro scan plays,
/// 5, 10, 15 or 30 seconds (any other number is an invalid value).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum IntroScan {
    S5,
    #[default]
    S10,
    S15,
    S30,
}

impl IntroScan {
    pub const ALL: &'static [IntroScan] = &[
        IntroScan::S5,
        IntroScan::S10,
        IntroScan::S15,
        IntroScan::S30,
    ];

    pub fn secs(self) -> u32 {
        match self {
            IntroScan::S5 => 5,
            IntroScan::S10 => 10,
            IntroScan::S15 => 15,
            IntroScan::S30 => 30,
        }
    }
}

impl TryFrom<u32> for IntroScan {
    type Error = String;

    fn try_from(s: u32) -> Result<IntroScan, String> {
        IntroScan::ALL
            .iter()
            .copied()
            .find(|i| i.secs() == s)
            .ok_or_else(|| format!("{s}: 5, 10, 15 or 30"))
    }
}

impl From<IntroScan> for u32 {
    fn from(i: IntroScan) -> u32 {
        i.secs()
    }
}

config_enum! {
    /// `display.tree_view`: grouping of the library tree (layout B).
    pub enum TreeView {
        #[default]
        ArtistAlbum = "artist_album",
        GenreArtistAlbum = "genre_artist_album",
        YearAlbum = "year_album",
        Folder = "folder",
    }
}

config_enum! {
    /// `playback.order` (README §8.1). Same spellings as
    /// `app::model::Order::key`.
    pub enum PlaybackOrder {
        #[default]
        Default = "default",
        RepeatPlaylist = "repeat_playlist",
        RepeatTrack = "repeat_track",
        Shuffle = "shuffle",
        SmartShuffle = "smart_shuffle",
    }
}

config_enum! {
    /// `output.dsd_output` (Faz 27): DSD converted to PCM, or sent to the DAC
    /// as DoP (DSD over PCM) in exclusive mode.
    pub enum DsdMode {
        #[default]
        Pcm = "pcm",
        Dop = "dop",
    }
}

config_enum! {
    /// `playback.replaygain` (README §8.1): `smart` uses the album gain while
    /// an album plays in order, the track gain otherwise.
    pub enum ReplayGainMode {
        Off = "off",
        Track = "track",
        Album = "album",
        #[default]
        Smart = "smart",
    }
}

/// Every `config.toml` setting; `Settings::default()` is the README §17.1
/// schema. Read with [`Settings::load`], write with [`Settings::save`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub general: GeneralSettings,
    pub display: DisplaySettings,
    pub playback: PlaybackSettings,
    pub output: OutputSettings,
    pub dsp: DspSettings,
    pub library: LibrarySettings,
    /// `[tagging]` (Faz 45): the quick tag presets.
    pub tagging: TaggingSettings,
    pub lyrics: LyricsSettings,
    pub art: ArtSettings,
    /// `[cd]` (Faz 39): audio CD playback and ripping.
    pub cd: CdSettings,
    pub lastfm: LastFmSettings,
    pub listenbrainz: ListenBrainzSettings,
    pub discord: DiscordSettings,
    pub shortcuts: Shortcuts,
    /// `[plugins]` (Faz 30): custom commands, event hooks and plugin
    /// processes, written by hand; Preferences › Plugins shows them.
    pub plugins: crate::plugins::PluginsConfig,
    /// `[toolbar]` (Faz 41): the toolbar's items, icon size and text labels;
    /// only the header while they are the defaults.
    pub toolbar: ToolbarSettings,
    /// `[menus]` (Faz 41): menu items Preferences › Display › Menus hides;
    /// only the header while none is hidden.
    pub menus: MenuSettings,
    /// `[appearance]` (Faz 42): colour scheme and fonts; only what differs
    /// from the defaults is written.
    pub appearance: AppearanceSettings,
}

/// `[general]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralSettings {
    pub language: Language,
    pub layout: Layout,
    pub theme: Theme,
    pub minimize_to_tray: bool,
    pub close_to_tray: bool,
    /// Check GitHub for a newer release at most once a day (README §16).
    pub check_updates: bool,
    pub render: Render,
}

impl Default for GeneralSettings {
    fn default() -> GeneralSettings {
        GeneralSettings {
            language: Language::Auto,
            layout: Layout::Classic,
            theme: Theme::System,
            minimize_to_tray: false,
            close_to_tray: false,
            check_updates: true,
            render: Render::Auto,
        }
    }
}

/// `[display]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplaySettings {
    /// Playlist grouping format string (README §15).
    pub group_format: String,
    /// Focus and scroll to the playing track when it changes.
    pub cursor_follows_playback: bool,
    pub lyrics_font: LyricsFont,
    pub lyrics_align: LyricsAlign,
    pub tree_view: TreeView,
    /// Visualization panels' redraws per second (Faz 32).
    pub vis_refresh_hz: VisRefresh,
    /// Main window title while a track plays (Faz 36; empty: the default).
    pub window_title: String,
    /// Left part of the status bar while a track plays.
    pub status_bar: String,
    /// Right part of the status bar (the playlist summary), in every state.
    pub status_bar_right: String,
    /// Tray icon tooltip while a track plays.
    pub tray_tooltip: String,
    /// Mini player, first line while a track plays.
    pub mini_player_title: String,
    /// Mini player, second line while a track plays.
    pub mini_player_info: String,
    /// Notation of musical keys (Faz 44).
    pub key_notation: KeyNotation,
}

impl Default for DisplaySettings {
    fn default() -> DisplaySettings {
        DisplaySettings {
            group_format: "%album artist% – %album%[ (%date%)]".to_owned(),
            cursor_follows_playback: true,
            lyrics_font: LyricsFont::Medium,
            lyrics_align: LyricsAlign::Left,
            tree_view: TreeView::ArtistAlbum,
            vis_refresh_hz: VisRefresh::Hz30,
            window_title: formats::DEFAULT_WINDOW_TITLE.to_owned(),
            status_bar: formats::DEFAULT_STATUS_BAR.to_owned(),
            status_bar_right: formats::DEFAULT_STATUS_BAR_RIGHT.to_owned(),
            tray_tooltip: formats::DEFAULT_TRAY_TOOLTIP.to_owned(),
            mini_player_title: formats::DEFAULT_MINI_TITLE.to_owned(),
            mini_player_info: formats::DEFAULT_MINI_INFO.to_owned(),
            key_notation: KeyNotation::Standard,
        }
    }
}

/// `[playback]` (README §8.1)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackSettings {
    pub order: PlaybackOrder,
    /// Volume, dB ([`limits::VOLUME_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub volume_db: f32,
    pub replaygain: ReplayGainMode,
    /// Preamp for files with ReplayGain tags, dB ([`limits::RG_PREAMP_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub rg_preamp_db: f32,
    /// Preamp for files without ReplayGain tags, dB ([`limits::RG_PREAMP_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub rg_preamp_untagged_db: f32,
    /// Lower the gain when the track peak would clip.
    pub rg_prevent_clipping: bool,
    /// The ReplayGain scan writes the true peak into `REPLAYGAIN_*_PEAK` instead of
    /// the sample peak (Faz 46; the results window's option).
    pub rg_true_peak_tags: bool,
    /// Crossfade on automatic transitions, seconds; 0 = gapless
    /// ([`limits::CROSSFADE_S`]).
    #[serde(serialize_with = "ser_f32")]
    pub crossfade_s: f32,
    /// Crossfade consecutive tracks of the same album too.
    pub crossfade_same_album: bool,
    /// Pause/stop fade, milliseconds ([`limits::FADE_MS`]).
    pub fade_ms: u32,
    /// Playback speed, pitch kept ([`limits::SPEED`]).
    #[serde(serialize_with = "ser_f32")]
    pub speed: f32,
    /// Reopen the last track, paused, on startup (`state.toml` `[resume]`).
    pub resume: bool,
    /// Stop when a track cannot be opened instead of skipping it (Faz 43;
    /// Playback › Stop after › Stop on error).
    pub stop_on_error: bool,
    /// Intro scan: the seconds of each track it plays (Faz 43).
    pub intro_scan_s: IntroScan,
    /// Keep the display on while playing (Faz 43).
    pub keep_display_awake: bool,
}

impl Default for PlaybackSettings {
    fn default() -> PlaybackSettings {
        PlaybackSettings {
            order: PlaybackOrder::Default,
            volume_db: -2.9,
            replaygain: ReplayGainMode::Smart,
            rg_preamp_db: 0.0,
            rg_preamp_untagged_db: 0.0,
            rg_prevent_clipping: true,
            rg_true_peak_tags: false,
            crossfade_s: 0.0,
            crossfade_same_album: false,
            fade_ms: 150,
            speed: 1.0,
            resume: true,
            stop_on_error: false,
            intro_scan_s: IntroScan::S10,
            keep_display_awake: false,
        }
    }
}

/// `[output]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    /// [`OutputSettings::DEFAULT_DEVICE`] follows the Windows default device;
    /// `asio:<driver name>` is an ASIO driver (Faz 34); anything else is a WASAPI
    /// device id.
    pub device: String,
    /// WASAPI exclusive mode.
    pub exclusive: bool,
    /// Output buffer, milliseconds ([`limits::BUFFER_MS`]).
    pub buffer_ms: u32,
    /// DSD playback (Faz 27).
    pub dsd_output: DsdMode,
    /// ASIO: the first output channel, 0-based (2 = outputs 3/4;
    /// [`limits::ASIO_CHANNEL`]).
    pub asio_channel_offset: u32,
    /// ASIO: one output channel instead of a pair.
    pub asio_mono: bool,
}

impl OutputSettings {
    /// The `device` value that follows the Windows default device.
    pub const DEFAULT_DEVICE: &'static str = "default";
    /// Prefix of an ASIO driver's `device` value (`asio:<driver name>`).
    pub const ASIO_PREFIX: &'static str = "asio:";
    /// Longest ASIO driver name kept.
    pub const ASIO_NAME_MAX: usize = 128;

    /// The `device` value of ASIO driver `name`.
    pub fn asio_device(name: &str) -> String {
        format!("{}{}", Self::ASIO_PREFIX, name.trim())
    }

    /// The chosen ASIO driver's name (`device = "asio:<name>"`); `None` for a
    /// WASAPI device or a malformed value.
    pub fn asio_driver(&self) -> Option<&str> {
        let id = self.device.trim();
        let prefix = Self::ASIO_PREFIX.len();
        if id.len() < prefix || !id[..prefix].eq_ignore_ascii_case(Self::ASIO_PREFIX) {
            return None;
        }
        let name = id[prefix..].trim();
        let ok = !name.is_empty()
            && name.chars().count() <= Self::ASIO_NAME_MAX
            && !name.chars().any(char::is_control);
        ok.then_some(name)
    }

    /// `device` names an ASIO driver (well formed or not).
    fn asio_like(&self) -> bool {
        let id = self.device.trim();
        id.len() >= Self::ASIO_PREFIX.len()
            && id[..Self::ASIO_PREFIX.len()].eq_ignore_ascii_case(Self::ASIO_PREFIX)
    }

    /// The chosen device id; `None` when following the default device (also
    /// for an empty value).
    pub fn device_id(&self) -> Option<&str> {
        let id = self.device.trim();
        (!id.is_empty() && !id.eq_ignore_ascii_case(Self::DEFAULT_DEVICE)).then_some(id)
    }
}

impl Default for OutputSettings {
    fn default() -> OutputSettings {
        OutputSettings {
            device: OutputSettings::DEFAULT_DEVICE.to_owned(),
            exclusive: false,
            buffer_ms: 100,
            dsd_output: DsdMode::Pcm,
            asio_channel_offset: 0,
            asio_mono: false,
        }
    }
}

/// `[dsp]`
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DspSettings {
    pub eq_enabled: bool,
    /// Selected preset: a built-in name or a file in `eq\`.
    pub eq_preset: String,
    /// Band gains, dB, in the order of `audio::dsp::eq::BANDS_HZ`
    /// ([`limits::EQ_DB`]).
    #[serde(serialize_with = "ser_bands")]
    pub eq_bands_db: [f32; limits::EQ_BANDS],
    /// Equalizer preamp, dB ([`limits::EQ_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub eq_preamp_db: f32,
    /// Parametric equalizer switched on (Faz 26).
    pub peq_enabled: bool,
    /// Parametric equalizer preamp, dB ([`limits::PEQ_PREAMP_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub peq_preamp_db: f32,
    /// Parametric equalizer bands, at most [`limits::PEQ_BANDS`]; saved as
    /// `[[dsp.peq_bands]]` tables (`enabled`, `kind`, `freq_hz`, `gain_db`, `q`),
    /// an empty list as `peq_bands = []`.
    pub peq_bands: Vec<Band>,
    /// Display name of the headphone profile the bands came from (AutoEQ or an
    /// imported `ParametricEQ.txt`); empty when there is none.
    pub peq_profile: String,
    /// Headphone crossfeed switched on (stereo outputs only).
    pub crossfeed_enabled: bool,
    /// Crossfeed cutoff, Hz ([`limits::CROSSFEED_CUTOFF_HZ`]).
    #[serde(serialize_with = "ser_f32")]
    pub crossfeed_cutoff_hz: f32,
    /// Crossfeed feed level, dB ([`limits::CROSSFEED_FEED_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub crossfeed_feed_db: f32,
    /// The effects in processing order (Faz 33): `declick`, `dehum` (Faz 48),
    /// `equalizer`, `parametric_eq`, `crossfeed`, `convolver` and VST3 plugins as
    /// `vst3:<class id>` (Faz 38). A name this version does not know is kept (and
    /// reported once at load) so that a newer version's effects survive.
    pub chain: Vec<String>,
    /// Convolver switched on.
    pub convolver_enabled: bool,
    /// The impulse response file (WAV, FLAC or AIFF); empty when there is none.
    pub convolver_file: String,
    /// Scale the impulse response so that its frequency response peaks at 0 dB.
    pub convolver_normalize: bool,
    /// Convolver trim, dB ([`limits::CONVOLVER_GAIN_DB`]).
    #[serde(serialize_with = "ser_f32")]
    pub convolver_gain_db: f32,
    /// Wet share, percent ([`limits::CONVOLVER_MIX`]).
    pub convolver_mix: u32,
    /// Align each output channel's direct path to the earliest one.
    pub convolver_align: bool,
    /// Click removal switched on (Faz 48; it runs only where `chain` has
    /// `declick`).
    pub declick_enabled: bool,
    /// Click detection sensitivity, percent ([`limits::DECLICK_SENSITIVITY`]).
    pub declick_sensitivity: u32,
    /// Also remove crackle (very short, faint clicks).
    pub declick_crackle: bool,
    /// Output what is removed instead of the repaired signal (for tuning).
    pub declick_clicks_only: bool,
    /// Hum removal switched on (Faz 48; it runs only where `chain` has `dehum`).
    pub dehum_enabled: bool,
    /// Mains frequency: `auto`, `50` or `60`.
    pub dehum_mains: Mains,
    /// Notched multiples above the mains frequency
    /// ([`limits::DEHUM_HARMONICS`]).
    pub dehum_harmonics: u32,
    /// Q of every notch ([`limits::DEHUM_Q`]).
    #[serde(serialize_with = "ser_f32")]
    pub dehum_q: f32,
    /// The rumble high-pass (4th-order Butterworth) is on.
    pub dehum_rumble: bool,
    /// Its corner, Hz ([`limits::DEHUM_RUMBLE_HZ`]).
    #[serde(serialize_with = "ser_f32")]
    pub dehum_rumble_hz: f32,
    /// Folders scanned for VST3 plugins besides the common one (Faz 38).
    pub vst3_folders: Vec<String>,
    /// Also scan `%COMMONPROGRAMFILES%\VST3` (where installers put plugins).
    pub vst3_system_folder: bool,
    /// The plugin stages of the chain that are switched off (`vst3:<class id>`).
    pub vst3_off: Vec<String>,
    /// Named chains (DSP Manager): saved as `[[dsp.chain_presets]]` tables.
    pub chain_presets: Vec<ChainPreset>,
}

/// A named chain (`[[dsp.chain_presets]]`): the order and which effects are on.
/// The effects' own settings (equalizer bands, profiles, the impulse response)
/// are not part of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChainPreset {
    pub name: String,
    /// Effect names in order (as `dsp.chain`).
    pub chain: Vec<String>,
    /// The effects switched on.
    pub enabled: Vec<String>,
}

impl Default for DspSettings {
    fn default() -> DspSettings {
        let crossfeed = CrossfeedSettings::default();
        let declick = DeclickSettings::default();
        let dehum = DehumSettings::default();
        DspSettings {
            eq_enabled: false,
            eq_preset: "Flat".to_owned(),
            eq_bands_db: [0.0; limits::EQ_BANDS],
            eq_preamp_db: 0.0,
            peq_enabled: false,
            peq_preamp_db: 0.0,
            peq_bands: Vec::new(),
            peq_profile: String::new(),
            crossfeed_enabled: crossfeed.enabled,
            crossfeed_cutoff_hz: crossfeed.cutoff_hz,
            crossfeed_feed_db: crossfeed.feed_db,
            chain: chain::DEFAULT_CHAIN
                .iter()
                .map(|e| e.key().to_owned())
                .collect(),
            convolver_enabled: false,
            convolver_file: String::new(),
            convolver_normalize: true,
            convolver_gain_db: 0.0,
            convolver_mix: 100,
            convolver_align: false,
            declick_enabled: declick.enabled,
            declick_sensitivity: declick.sensitivity,
            declick_crackle: declick.crackle,
            declick_clicks_only: declick.clicks_only,
            dehum_enabled: dehum.enabled,
            dehum_mains: dehum.mains,
            dehum_harmonics: dehum.harmonics,
            dehum_q: dehum.q,
            dehum_rumble: dehum.rumble,
            dehum_rumble_hz: dehum.rumble_hz,
            vst3_folders: Vec::new(),
            vst3_system_folder: true,
            vst3_off: Vec::new(),
            chain_presets: Vec::new(),
        }
    }
}

impl DspSettings {
    /// The parametric equalizer as the engine and the window take it.
    pub fn peq(&self) -> PeqSettings {
        PeqSettings {
            enabled: self.peq_enabled,
            preamp_db: self.peq_preamp_db,
            bands: self.peq_bands.clone(),
        }
    }

    /// Keeps `peq` (values clamped, at most [`limits::PEQ_BANDS`] bands).
    pub fn set_peq(&mut self, peq: &PeqSettings) {
        let p = peq.sanitized();
        self.peq_enabled = p.enabled;
        self.peq_preamp_db = p.preamp_db;
        self.peq_bands = p.bands;
    }

    /// The crossfeed as the engine and the window take it.
    pub fn crossfeed(&self) -> CrossfeedSettings {
        CrossfeedSettings {
            enabled: self.crossfeed_enabled,
            cutoff_hz: self.crossfeed_cutoff_hz,
            feed_db: self.crossfeed_feed_db,
        }
    }

    /// Keeps `crossfeed` (values clamped).
    pub fn set_crossfeed(&mut self, crossfeed: &CrossfeedSettings) {
        let c = crossfeed.sanitized();
        self.crossfeed_enabled = c.enabled;
        self.crossfeed_cutoff_hz = c.cutoff_hz;
        self.crossfeed_feed_db = c.feed_db;
    }

    /// Click removal as the engine and the window take it.
    pub fn declick(&self) -> DeclickSettings {
        DeclickSettings {
            enabled: self.declick_enabled,
            sensitivity: self.declick_sensitivity,
            crackle: self.declick_crackle,
            clicks_only: self.declick_clicks_only,
        }
        .sanitized()
    }

    /// Keeps `declick` (values clamped).
    pub fn set_declick(&mut self, declick: &DeclickSettings) {
        let d = declick.sanitized();
        self.declick_enabled = d.enabled;
        self.declick_sensitivity = d.sensitivity;
        self.declick_crackle = d.crackle;
        self.declick_clicks_only = d.clicks_only;
    }

    /// Hum removal as the engine and the window take it.
    pub fn dehum(&self) -> DehumSettings {
        DehumSettings {
            enabled: self.dehum_enabled,
            mains: self.dehum_mains,
            harmonics: self.dehum_harmonics,
            q: self.dehum_q,
            rumble: self.dehum_rumble,
            rumble_hz: self.dehum_rumble_hz,
        }
        .sanitized()
    }

    /// Keeps `dehum` (values clamped).
    pub fn set_dehum(&mut self, dehum: &DehumSettings) {
        let h = dehum.sanitized();
        self.dehum_enabled = h.enabled;
        self.dehum_mains = h.mains;
        self.dehum_harmonics = h.harmonics;
        self.dehum_q = h.q;
        self.dehum_rumble = h.rumble;
        self.dehum_rumble_hz = h.rumble_hz;
    }

    /// A stage that changes the samples is on and in the chain: click or hum
    /// removal, the equalizer, the parametric equalizer (unless flat), the
    /// crossfeed, the convolver (with an impulse response) or a VST3 plugin
    /// (Faz 38). The bit-perfect verdict counts any of them as "equalizer is on"
    /// (§8.1).
    pub fn shapes_sound(&self) -> bool {
        self.effects().into_iter().any(|e| match e {
            Effect::ParametricEq => !self.peq().is_flat(),
            Effect::Convolver => {
                self.convolver_enabled
                    && !self.convolver_file.trim().is_empty()
                    && self.convolver_mix > 0
            }
            _ => self.is_enabled(e),
        })
    }

    /// The VST3 plugins of the chain, in order.
    pub fn plugins(&self) -> Vec<crate::audio::vst3::Tuid> {
        self.effects()
            .into_iter()
            .filter_map(Effect::plugin)
            .collect()
    }

    /// The known effects of `chain`, in order, each once.
    pub fn effects(&self) -> Vec<Effect> {
        let known: Vec<Effect> = self
            .chain
            .iter()
            .filter_map(|k| Effect::from_key(k))
            .collect();
        chain::members(&known)
    }

    /// Takes `effects` as the chain; names this version does not know stay after
    /// them. A plugin that left the chain loses its switch (it comes back on).
    pub fn set_effects(&mut self, effects: &[Effect]) {
        let unknown = self
            .chain
            .iter()
            .filter(|k| Effect::from_key(k).is_none())
            .cloned();
        let members = chain::members(effects);
        self.chain = members.iter().map(|e| e.key()).chain(unknown).collect();
        self.vst3_off.retain(|k| {
            Effect::from_key(k).is_some_and(|e| e.plugin().is_some() && members.contains(&e))
        });
    }

    /// The switch of `e`.
    pub fn is_enabled(&self, e: Effect) -> bool {
        match e {
            Effect::DeClick => self.declick_enabled,
            Effect::DeHum => self.dehum_enabled,
            Effect::Equalizer => self.eq_enabled,
            Effect::ParametricEq => self.peq_enabled,
            Effect::Crossfeed => self.crossfeed_enabled,
            Effect::Convolver => self.convolver_enabled,
            Effect::Vst3(_) => {
                let key = e.key();
                !self
                    .vst3_off
                    .iter()
                    .any(|k| k.trim().eq_ignore_ascii_case(&key))
            }
        }
    }

    /// `e` is heard: switched on and in the chain.
    pub fn is_on(&self, e: Effect) -> bool {
        self.is_enabled(e) && self.effects().contains(&e)
    }

    pub fn set_enabled(&mut self, e: Effect, on: bool) {
        match e {
            Effect::DeClick => self.declick_enabled = on,
            Effect::DeHum => self.dehum_enabled = on,
            Effect::Equalizer => self.eq_enabled = on,
            Effect::ParametricEq => self.peq_enabled = on,
            Effect::Crossfeed => self.crossfeed_enabled = on,
            Effect::Convolver => self.convolver_enabled = on,
            Effect::Vst3(_) => {
                let key = e.key();
                self.vst3_off
                    .retain(|k| !k.trim().eq_ignore_ascii_case(&key));
                if !on {
                    self.vst3_off.push(key);
                }
            }
        }
    }

    /// Switches `e` on or off; on puts it into the chain if it is missing (at its
    /// usual place), so that switching an effect on from its own window works.
    pub fn switch(&mut self, e: Effect, on: bool) {
        self.set_enabled(e, on);
        if on {
            let mut effects = self.effects();
            if chain::ensure(&mut effects, e) {
                self.set_effects(&effects);
            }
        }
    }

    /// The convolver as the engine takes it (`ir`: the loaded impulse response of
    /// `convolver_file`, if it loaded).
    pub fn convolver(&self, ir: Option<std::sync::Arc<ImpulseResponse>>) -> ConvolverSettings {
        let (min, max) = limits::CONVOLVER_MIX;
        ConvolverSettings {
            enabled: self.convolver_enabled,
            ir,
            normalize: self.convolver_normalize,
            gain_db: self.convolver_gain_db,
            mix: self.convolver_mix.clamp(min, max) as f32 / 100.0,
            align: self.convolver_align,
        }
    }

    /// The preset named `name` (case ignored).
    pub fn chain_preset(&self, name: &str) -> Option<&ChainPreset> {
        self.chain_presets
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(name.trim()))
    }

    /// Saves the current chain and switches as `name` (replacing a preset of that
    /// name); false for a blank name.
    pub fn save_chain_preset(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let plugins = self.effects().into_iter().filter(|e| e.plugin().is_some());
        let preset = ChainPreset {
            name: name.to_owned(),
            chain: self.chain.clone(),
            enabled: Effect::ALL
                .into_iter()
                .chain(plugins)
                .filter(|e| self.is_enabled(*e))
                .map(Effect::key)
                .collect(),
        };
        match self
            .chain_presets
            .iter_mut()
            .find(|p| p.name.trim().eq_ignore_ascii_case(name))
        {
            Some(p) => *p = preset,
            None => self.chain_presets.push(preset),
        }
        true
    }

    /// Applies the preset named `name`: its order and switches (an effect the
    /// preset does not name is off). False if there is none.
    pub fn load_chain_preset(&mut self, name: &str) -> bool {
        let Some(p) = self.chain_preset(name).cloned() else {
            return false;
        };
        self.chain = p.chain;
        self.vst3_off.clear();
        let plugins = self.effects().into_iter().filter(|e| e.plugin().is_some());
        for e in Effect::ALL.into_iter().chain(plugins) {
            let key = e.key();
            self.set_enabled(e, p.enabled.iter().any(|k| k.eq_ignore_ascii_case(&key)));
        }
        true
    }

    /// Deletes the preset named `name`; false if there is none.
    pub fn delete_chain_preset(&mut self, name: &str) -> bool {
        let before = self.chain_presets.len();
        self.chain_presets
            .retain(|p| !p.name.trim().eq_ignore_ascii_case(name.trim()));
        self.chain_presets.len() != before
    }
}

config_enum! {
    /// `display.key_notation` (Faz 44): how musical keys are shown and written.
    pub enum KeyNotation {
        /// `A minor` (tags: `Am`).
        #[default]
        Standard = "standard",
        /// `8A`.
        Camelot = "camelot",
        /// `1m`.
        OpenKey = "openkey",
    }
}

/// `[library]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySettings {
    /// Library folders.
    pub folders: Vec<String>,
    /// Watch the folders for changes.
    pub watch: bool,
}

impl Default for LibrarySettings {
    fn default() -> LibrarySettings {
        LibrarySettings {
            folders: Vec::new(),
            watch: true,
        }
    }
}

/// Most quick tag presets (`[[tagging.quick]]`, Faz 45): one bindable
/// command each (`tags.quick.1` … `tags.quick.20`).
pub const QUICK_TAGS_MAX: usize = 20;

config_enum! {
    /// `[[tagging.quick]] mode` (Faz 45): what a quick tag preset does to its
    /// field. `set` replaces the values, `add` appends the values a
    /// multi-value field lacks (a single-value field is replaced), `toggle`
    /// removes the values when every selected track has them and adds them
    /// otherwise, `clear` removes the field.
    pub enum QuickMode {
        #[default]
        Set = "set",
        Add = "add",
        Toggle = "toggle",
        Clear = "clear",
    }
}

/// One quick tag preset (`[[tagging.quick]]`, Faz 45): `Mood: Calm`,
/// `Rating: 5`, `Clear mood`. `field` is a tag field as Properties names it
/// (`Genre`, `Mood`, a custom name) or `Rating` (the library rating, 0–5);
/// `value` may hold several values separated by `; `.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickTag {
    pub name: String,
    pub field: String,
    pub value: String,
    pub mode: QuickMode,
}

config_enum! {
    /// `tagging.when_unwritable` (Faz 47): what happens to tag edits of a
    /// file that cannot be tagged (a format without a tag writer, a
    /// read-only file or medium, a CUE sheet track): ask each time, keep them
    /// in the library as external tags, or report them and keep nothing.
    pub enum WhenUnwritable {
        #[default]
        Ask = "ask",
        Library = "library",
        Never = "never",
    }
}

/// `[tagging]`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaggingSettings {
    /// Faz 47: tag edits of files that cannot be tagged.
    pub when_unwritable: WhenUnwritable,
    /// The quick tag presets in menu order (at most [`QUICK_TAGS_MAX`]); not
    /// written while empty, so a hand-added `[[tagging.quick]]` list stays
    /// valid TOML next to the section.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quick: Vec<QuickTag>,
}

config_enum! {
    /// `toolbar.icon_size` (Faz 41): 16 px icons in 24×22 buttons, or 24 px
    /// icons in 32×30 buttons.
    pub enum IconSize {
        #[default]
        Small = "small",
        Large = "large",
    }
}

impl IconSize {
    fn is_small(&self) -> bool {
        *self == IconSize::Small
    }
}

/// `[toolbar]` (Faz 41). Every key is left out while it has its default:
/// the §6.2 toolbar, small icons, no text labels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolbarSettings {
    /// The items in order (`crate::ui::tools::Tool` ids); `None`: the
    /// default toolbar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<String>>,
    #[serde(skip_serializing_if = "IconSize::is_small")]
    pub icon_size: IconSize,
    /// The buttons' names right of their icons.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub labels: bool,
}

/// `[menus]` (Faz 41).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MenuSettings {
    /// Hidden menu items (`crate::app::menu_custom` ids: `file.add_location`,
    /// `row.convert`); not written while empty. Their shortcuts still work.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
}

/// `[lyrics]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsSettings {
    /// Look lyrics up on LRCLIB.
    pub lrclib: bool,
    /// Global lyrics folder; empty = none.
    pub global_folder: String,
    /// Fetch the next track's lyrics ahead of time.
    pub prefetch_next: bool,
}

impl Default for LyricsSettings {
    fn default() -> LyricsSettings {
        LyricsSettings {
            lrclib: true,
            global_folder: String::new(),
            prefetch_next: true,
        }
    }
}

/// `[art]`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArtSettings {
    /// Search album art online.
    pub online: bool,
    /// Disk cache size limit, MB.
    pub cache_mb: u32,
}

impl Default for ArtSettings {
    fn default() -> ArtSettings {
        ArtSettings {
            online: true,
            cache_mb: 200,
        }
    }
}

/// `[cd]` (Faz 39, beyond README): reading and ripping audio CDs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CdSettings {
    /// Read offset correction in samples ([`limits::CD_OFFSET`]) for drives
    /// without a `drive_offsets` entry.
    pub read_offset: i32,
    /// Per drive: `"<vendor and product>=<offset>"` or `"E:=<offset>"`.
    pub drive_offsets: Vec<String>,
    /// Secure mode: every sector read `passes` times and compared.
    pub secure: bool,
    /// Reads per sector in secure mode ([`limits::CD_PASSES`]).
    pub passes: u32,
    /// Further reads of a sector whose copies disagree ([`limits::CD_REREADS`]).
    pub max_rereads: u32,
    /// Ask the drive for C2 error pointers.
    pub c2: bool,
    /// Output format: a converter format key (`flac`, `wav`, `alac`, …).
    pub format: String,
    /// The format's quality (a converter value; another one is the format's
    /// default).
    pub quality: u32,
    /// File names: a title format, `\` between folders.
    pub naming: String,
    /// Destination folder; empty: the first library folder, else Music.
    pub folder: String,
    /// Write a rip log next to the files.
    pub write_log: bool,
    /// Check the rips against AccurateRip.
    pub accuraterip: bool,
    /// Look discs up on MusicBrainz by disc ID.
    pub musicbrainz: bool,
}

impl Default for CdSettings {
    fn default() -> CdSettings {
        CdSettings {
            read_offset: 0,
            drive_offsets: Vec::new(),
            secure: true,
            passes: 2,
            max_rereads: 10,
            c2: false,
            format: "flac".to_owned(),
            quality: 5,
            naming: crate::library::naming::DEFAULT_TEMPLATE.to_owned(),
            folder: String::new(),
            write_log: true,
            accuraterip: true,
            musicbrainz: true,
        }
    }
}

impl CdSettings {
    /// The output format (FLAC when the key is unknown).
    pub fn codec(&self) -> crate::transcode::convert::Codec {
        crate::transcode::convert::Codec::parse(&self.format)
            .unwrap_or(crate::transcode::convert::Codec::Flac)
    }

    /// The read offsets for [`crate::cd::access::CdAccess::set_offsets`].
    pub fn offsets(&self) -> crate::cd::access::Offsets {
        crate::cd::access::Offsets::from_settings(self.read_offset, &self.drive_offsets)
    }
}

/// `[lastfm]` (README §16)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastFmSettings {
    pub enabled: bool,
    /// Empty = the key built in at compile time, if any.
    pub api_key: String,
    pub api_secret: String,
    /// Set once the user has authorized Lorem.
    pub session_key: String,
}

/// `[listenbrainz]` (README §16)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListenBrainzSettings {
    pub enabled: bool,
    pub token: String,
}

/// `[discord]` (README §16)
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordSettings {
    pub enabled: bool,
    /// Rich Presence stays off while this is empty.
    pub client_id: String,
}

/// `[shortcuts]`: user key bindings (README §16, §17.2). Each chord is a key
/// of the table; `global` lists the global hotkeys:
///
/// ```toml
/// [shortcuts]
/// "Ctrl+O" = "file.open"
/// global = ["Ctrl+Alt+P:playback.playpause"]
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shortcuts {
    /// Key chord → command id (`"Ctrl+O"` → `"file.open"`). A chord named
    /// `global` cannot be stored (the key is taken) and is skipped on save.
    pub keys: BTreeMap<String, String>,
    /// Global hotkeys, each `"Chord:command"`; see [`Shortcuts::global_bindings`].
    pub global: Vec<String>,
}

/// The `[shortcuts]` key that holds the global hotkeys.
const GLOBAL_KEY: &str = "global";

impl Shortcuts {
    /// The global hotkeys as `(chord, command)`. The command follows the last
    /// `:`, so a chord may contain one; malformed entries are skipped.
    pub fn global_bindings(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.global.iter().filter_map(|entry| split_global(entry))
    }
}

/// Splits `"Ctrl+Alt+P:playback.playpause"` into chord and command.
fn split_global(entry: &str) -> Option<(&str, &str)> {
    let (chord, command) = entry.rsplit_once(':')?;
    let (chord, command) = (chord.trim(), command.trim());
    (!chord.is_empty() && !command.is_empty()).then_some((chord, command))
}

impl Serialize for Shortcuts {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(None)?;
        for (chord, command) in self.keys.iter().filter(|(chord, _)| *chord != GLOBAL_KEY) {
            map.serialize_entry(chord, command)?;
        }
        map.serialize_entry(GLOBAL_KEY, &self.global)?;
        map.end()
    }
}

impl<'de> Deserialize<'de> for Shortcuts {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Shortcuts, D::Error> {
        struct ShortcutsVisitor;

        impl<'de> Visitor<'de> for ShortcutsVisitor {
            type Value = Shortcuts;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a table of key chords and command ids")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Shortcuts, A::Error> {
                let mut out = Shortcuts::default();
                while let Some(key) = map.next_key::<String>()? {
                    if key == GLOBAL_KEY {
                        out.global = map.next_value()?;
                    } else {
                        let command: String = map.next_value()?;
                        out.keys.insert(key, command);
                    }
                }
                Ok(out)
            }
        }

        d.deserialize_map(ShortcutsVisitor)
    }
}

/// A problem [`Settings::load`] found, for the status bar. `config.toml` is read
/// before the interface language is known, so the text is made when the warning
/// is shown (`Display`, `String::from`), in the language of that moment (§18).
/// Keys and values of the file stay as they are written.
#[derive(Clone, Debug, PartialEq)]
pub struct Warning {
    /// `config_load.*` key of the text.
    key: &'static str,
    /// The values of the text's `{name}`s.
    args: Vec<(&'static str, String)>,
}

impl Warning {
    fn new(key: &'static str, args: &[(&'static str, &dyn fmt::Display)]) -> Warning {
        Warning {
            key,
            args: args.iter().map(|(n, v)| (*n, v.to_string())).collect(),
        }
    }

    /// The text in `lang`.
    pub fn text_in(&self, lang: Lang) -> String {
        let args: Vec<(&str, &dyn fmt::Display)> = self
            .args
            .iter()
            .map(|(n, v)| (*n, v as &dyn fmt::Display))
            .collect();
        i18n::format(i18n::text_in(lang, self.key), &args)
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text_in(i18n::lang()))
    }
}

impl From<Warning> for String {
    fn from(w: Warning) -> String {
        w.to_string()
    }
}

/// What [`Settings::load`] found.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadResult {
    pub settings: Settings,
    /// Short messages for the status bar; empty for a clean file.
    pub warnings: Vec<Warning>,
    /// The caller should [`Settings::save`]: the file was missing, corrupt
    /// (now `config.toml.bak`) or lacked keys. Invalid values alone leave it
    /// `false`, so the user's text stays until they fix it or a setting
    /// changes.
    pub needs_write: bool,
}

impl LoadResult {
    fn defaults(warnings: Vec<Warning>, needs_write: bool) -> LoadResult {
        LoadResult {
            settings: Settings::default(),
            warnings,
            needs_write,
        }
    }
}

/// `[appearance]` (Faz 42, Preferences › Display › Colors and Fonts): the
/// colour overrides of each theme (`[appearance.light]`, `[appearance.dark]`:
/// `accent = "#RRGGBB"`, … see `ui::appearance::ColorKey`) and the fonts.
/// Only keys that differ from the defaults are written; by default the
/// section is a bare header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    /// Interface font family (empty: Segoe UI).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub font_family: String,
    /// Interface font size, percent (90–130).
    #[serde(skip_serializing_if = "is_hundred")]
    pub font_scale: u32,
    /// Playlist font family (empty: the interface font).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub playlist_font_family: String,
    /// Playlist font size in points (7–16; 0: the interface size).
    #[serde(skip_serializing_if = "is_zero")]
    pub playlist_font_size: u32,
    /// Lyrics font family (empty: the interface font; the size is
    /// `display.lyrics_font`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lyrics_font_family: String,
    /// Font of the format-string text boxes (empty: the interface font).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mono_font_family: String,
    /// Light theme colour overrides: colour name → `#RRGGBB`.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub light: BTreeMap<String, String>,
    /// Dark theme colour overrides.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub dark: BTreeMap<String, String>,
}

impl Default for AppearanceSettings {
    fn default() -> AppearanceSettings {
        AppearanceSettings {
            font_family: String::new(),
            font_scale: 100,
            playlist_font_family: String::new(),
            playlist_font_size: 0,
            lyrics_font_family: String::new(),
            mono_font_family: String::new(),
            light: BTreeMap::new(),
            dark: BTreeMap::new(),
        }
    }
}

impl AppearanceSettings {
    /// The colour overrides of the light (`dark == false`) or dark theme.
    pub fn colors(&self, dark: bool) -> &BTreeMap<String, String> {
        if dark {
            &self.dark
        } else {
            &self.light
        }
    }

    pub fn colors_mut(&mut self, dark: bool) -> &mut BTreeMap<String, String> {
        if dark {
            &mut self.dark
        } else {
            &mut self.light
        }
    }
}

fn is_hundred(v: &u32) -> bool {
    *v == 100
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

/// The `[appearance]` section: optional keys, checked by [`fix_appearance`].
const APPEARANCE: &str = "appearance";

/// First line of a saved `config.toml`.
const HEADER: &str = "# Lorem settings. A missing or invalid value falls back to its default.\n\n";

/// The `[shortcuts]` section: free-form chord keys, so keys are not checked
/// against the schema.
const SHORTCUTS: &str = "shortcuts";

/// The `[plugins]` section: lists of tables, checked by [`fix_plugins`].
const PLUGINS: &str = "plugins";

/// The `[tagging]` section; its `quick` list (absent by default) is checked
/// by [`fix_quick_tags`].
const TAGGING: &str = "tagging";
const QUICK: &str = "quick";

/// The `[toolbar]` and `[menus]` sections (Faz 41): their keys are absent by
/// default, checked by [`fix_toolbar`] and [`fix_menus`].
const TOOLBAR: &str = "toolbar";
const TOOLBAR_KEYS: [&str; 3] = ["items", "icon_size", "labels"];
const MENUS: &str = "menus";
const HIDDEN: &str = "hidden";

impl Settings {
    /// Reads `config.toml`; never fails.
    ///
    /// - missing file → defaults, `needs_write`;
    /// - unreadable file (locked, a folder, …) → defaults and a warning, the
    ///   file is left alone;
    /// - not UTF-8 / not TOML → the file is renamed to `config.toml.bak`
    ///   (replacing an older one), defaults, `needs_write`;
    /// - missing sections or keys → their defaults, `needs_write`;
    /// - unknown keys, invalid values, out-of-range numbers → ignored,
    ///   defaulted or clamped, one warning each.
    pub fn load(path: &Path) -> LoadResult {
        let name = file::display_name(path, "config.toml");
        let bytes = match file::read(path) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return LoadResult::defaults(Vec::new(), true),
            Err(e) => {
                let warning =
                    Warning::new("config_load.unreadable", &[("file", &name), ("error", &e)]);
                return LoadResult::defaults(vec![warning], false);
            }
        };
        if let Some(doc) = file::parse(&bytes) {
            return Settings::from_table(doc);
        }
        let bak = file::with_suffix(path, ".bak");
        match std::fs::rename(path, &bak) {
            Ok(()) => {
                let bak_name = file::display_name(&bak, "config.toml.bak");
                let warning = Warning::new(
                    "config_load.invalid_restored",
                    &[("file", &name), ("backup", &bak_name)],
                );
                LoadResult::defaults(vec![warning], true)
            }
            Err(e) => {
                // Without a backup the file must not be overwritten.
                let warning = Warning::new(
                    "config_load.invalid_no_backup",
                    &[("file", &name), ("error", &e)],
                );
                LoadResult::defaults(vec![warning], false)
            }
        }
    }

    /// Writes every key, sections in schema order, atomically
    /// (`config.toml.tmp` then a rename); creates the folder when missing.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        file::write_atomic(path, &self.to_text()?)
    }

    /// The text [`Settings::save`] writes.
    pub fn to_text(&self) -> io::Result<String> {
        let body = toml::to_string(self).map_err(io::Error::other)?;
        Ok(format!("{HEADER}{body}"))
    }

    /// Reads a `config.toml` that changed while Lorem runs (§17.1: the file is
    /// reloaded) like [`Settings::load`] reads one at start-up, except that the
    /// file is never touched: text that is not UTF-8 or not TOML is an `Err`
    /// with a short reason (`line 3: …`, in the interface language; toml's own
    /// message stays English), so the caller keeps its settings while the user
    /// is still typing instead of replacing the file with defaults.
    pub fn parse_edited(bytes: &[u8]) -> Result<LoadResult, String> {
        let text =
            std::str::from_utf8(bytes).map_err(|_| t!("config_load.not_utf8").to_string())?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        match toml::from_str::<Table>(text) {
            Ok(doc) => Ok(Settings::from_table(doc)),
            Err(e) => {
                let at = e.span().map_or(0, |s| s.start.min(text.len()));
                let line = text.as_bytes()[..at]
                    .iter()
                    .filter(|&&b| b == b'\n')
                    .count()
                    + 1;
                // One line for the status bar: toml's message may span several.
                let message: Vec<&str> = e
                    .message()
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                Err(t!(
                    "config_load.line",
                    line = line,
                    message = message.join(", ")
                ))
            }
        }
    }

    /// Checks a parsed document against the schema and deserializes it.
    fn from_table(mut doc: Table) -> LoadResult {
        let schema = schema();
        let mut warnings = Vec::new();
        let mut needs_write = false;

        doc.retain(|name, value| {
            if schema.contains_key(name) {
                return true;
            }
            warnings.push(if value.is_table() {
                Warning::new("config_load.unknown_section", &[("name", &name)])
            } else {
                Warning::new("config_load.unknown_setting", &[("name", &name)])
            });
            false
        });
        for (name, defaults) in &schema {
            match doc.get(name) {
                None => {
                    needs_write = true;
                    continue;
                }
                Some(section) if !section.is_table() => {
                    warnings.push(Warning::new("config_load.not_a_table", &[("name", name)]));
                    doc.remove(name);
                    needs_write = true;
                    continue;
                }
                Some(_) => {}
            }
            if name == SHORTCUTS || name == PLUGINS || name == APPEARANCE {
                continue;
            }
            let (Some(Value::Table(section)), Value::Table(defaults)) =
                (doc.get_mut(name), defaults)
            else {
                continue;
            };
            if defaults.keys().any(|key| !section.contains_key(key)) {
                needs_write = true;
            }
            section.retain(|key, _| {
                let known = defaults.contains_key(key)
                    || (name == TAGGING && key == QUICK)
                    || (name == TOOLBAR && TOOLBAR_KEYS.contains(&key))
                    || (name == MENUS && key == HIDDEN);
                if !known {
                    let setting = format!("{name}.{key}");
                    warnings.push(Warning::new(
                        "config_load.unknown_setting",
                        &[("name", &setting)],
                    ));
                }
                known
            });
        }

        for rule in RANGES {
            let default = schema.get(rule.0).and_then(|s| s.get(rule.1));
            clamp_number(&mut doc, default, rule, &mut warnings);
        }
        fix_bands(&mut doc, &mut warnings);
        fix_peq_bands(&mut doc, &mut warnings);
        fix_chain(&mut doc, &mut warnings);
        fix_chain_presets(&mut doc, &mut warnings);
        fix_plugins(&mut doc, &mut warnings);
        fix_appearance(&mut doc, &mut warnings);
        fix_quick_tags(&mut doc, &mut warnings);
        fix_toolbar(&mut doc, &mut warnings);
        fix_menus(&mut doc, &mut warnings);
        file::drop_invalid::<Settings>(&mut doc, |section, key, value| {
            warnings.push(invalid_value(&schema, section, key, value));
        });
        fix_formats(&mut doc, &mut warnings);

        let mut settings = match Settings::deserialize(Value::Table(doc)) {
            Ok(settings) => settings,
            Err(e) => {
                // Unreachable after `drop_invalid`; never overwrite the file then.
                warnings.push(Warning::new(
                    "config_load.not_applied",
                    &[("error", &e.message())],
                ));
                needs_write = false;
                Settings::default()
            }
        };
        settings.shortcuts.global.retain(|entry| {
            let ok = split_global(entry).is_some();
            if !ok {
                warnings.push(Warning::new("config_load.bad_global", &[("entry", entry)]));
            }
            ok
        });
        // Faz 39: a known output format, drive offsets that parse.
        if crate::transcode::convert::Codec::parse(&settings.cd.format).is_none() {
            warnings.push(Warning::new(
                "config_load.value_ignored",
                &[("setting", &"cd.format")],
            ));
            settings.cd.format = CdSettings::default().format;
        }
        settings.cd.drive_offsets.retain(|entry| {
            let ok = crate::cd::access::parse_entry(entry).is_some();
            if !ok {
                warnings.push(Warning::new(
                    "config_load.bad_drive_offset",
                    &[("entry", entry)],
                ));
            }
            ok
        });
        // Faz 34: `asio:` needs a driver name.
        if settings.output.asio_like() && settings.output.asio_driver().is_none() {
            warnings.push(Warning::new(
                "config_load.value_ignored",
                &[("setting", &"output.device")],
            ));
            settings.output.device = OutputSettings::DEFAULT_DEVICE.to_owned();
            needs_write = true;
        }
        LoadResult {
            settings,
            warnings,
            needs_write,
        }
    }
}

/// `Settings::default()` as a TOML table: the reference for key presence and
/// value types.
fn schema() -> Table {
    Table::try_from(Settings::default()).unwrap_or_default()
}

/// A numeric key and its inclusive range: `(section, key, (min, max))`.
type Rule = (&'static str, &'static str, (f64, f64));

const fn float_range(r: (f32, f32)) -> (f64, f64) {
    (r.0 as f64, r.1 as f64)
}

const fn int_range(r: (u32, u32)) -> (f64, f64) {
    (r.0 as f64, r.1 as f64)
}

/// The clamped numeric keys (`dsp.eq_bands_db` and `dsp.peq_bands` have their own
/// passes).
const RANGES: [Rule; 22] = [
    ("playback", "volume_db", float_range(limits::VOLUME_DB)),
    (
        "playback",
        "rg_preamp_db",
        float_range(limits::RG_PREAMP_DB),
    ),
    (
        "playback",
        "rg_preamp_untagged_db",
        float_range(limits::RG_PREAMP_DB),
    ),
    ("playback", "crossfade_s", float_range(limits::CROSSFADE_S)),
    ("playback", "fade_ms", int_range(limits::FADE_MS)),
    ("playback", "speed", float_range(limits::SPEED)),
    ("output", "buffer_ms", int_range(limits::BUFFER_MS)),
    (
        "output",
        "asio_channel_offset",
        int_range(limits::ASIO_CHANNEL),
    ),
    ("dsp", "eq_preamp_db", float_range(limits::EQ_DB)),
    ("dsp", "peq_preamp_db", float_range(limits::PEQ_PREAMP_DB)),
    (
        "dsp",
        "crossfeed_cutoff_hz",
        float_range(limits::CROSSFEED_CUTOFF_HZ),
    ),
    (
        "dsp",
        "crossfeed_feed_db",
        float_range(limits::CROSSFEED_FEED_DB),
    ),
    (
        "dsp",
        "convolver_gain_db",
        float_range(limits::CONVOLVER_GAIN_DB),
    ),
    ("dsp", "convolver_mix", int_range(limits::CONVOLVER_MIX)),
    (
        "dsp",
        "declick_sensitivity",
        int_range(limits::DECLICK_SENSITIVITY),
    ),
    ("dsp", "dehum_harmonics", int_range(limits::DEHUM_HARMONICS)),
    ("dsp", "dehum_q", float_range(limits::DEHUM_Q)),
    (
        "dsp",
        "dehum_rumble_hz",
        float_range(limits::DEHUM_RUMBLE_HZ),
    ),
    ("art", "cache_mb", int_range((0, u32::MAX))),
    ("cd", "read_offset", limits::CD_OFFSET),
    ("cd", "passes", int_range(limits::CD_PASSES)),
    ("cd", "max_rereads", int_range(limits::CD_REREADS)),
];

/// Clamps a numeric `section.key` into its range, keeping the TOML type of
/// its `default` (integer keys are rounded). NaN takes the default; other
/// types are left to the type check.
fn clamp_number(doc: &mut Table, default: Option<&Value>, rule: Rule, warnings: &mut Vec<Warning>) {
    let (section, key, (min, max)) = rule;
    let Some(value) = doc.get_mut(section).and_then(|s| s.get_mut(key)) else {
        return;
    };
    let x = match *value {
        Value::Integer(i) => i as f64,
        Value::Float(f) => f,
        _ => return,
    };
    let setting = format!("{section}.{key}");
    if x.is_nan() {
        warnings.push(Warning::new("config_load.nan", &[("setting", &setting)]));
        if let Some(default) = default {
            *value = default.clone();
        }
        return;
    }
    let clamped = x.clamp(min, max);
    if clamped != x {
        warnings.push(Warning::new(
            "config_load.clamped",
            &[
                ("setting", &setting),
                ("value", &fmt_num(clamped)),
                ("min", &fmt_num(min)),
                ("max", &fmt_num(max)),
            ],
        ));
    }
    *value = match default {
        Some(Value::Integer(_)) => Value::Integer(clamped.round() as i64),
        _ => Value::Float(clamped),
    };
}

/// Clamps every `dsp.eq_bands_db` value and pads (with 0) or truncates the
/// list to [`limits::EQ_BANDS`] values; a non-list is left to the type check.
fn fix_bands(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Array(values)) = doc.get_mut("dsp").and_then(|s| s.get_mut("eq_bands_db"))
    else {
        return;
    };
    let (min, max) = float_range(limits::EQ_DB);
    let (mut clamped, mut invalid) = (false, false);
    for value in values.iter_mut() {
        let x = match *value {
            Value::Integer(i) => i as f64,
            Value::Float(f) if !f.is_nan() => f,
            _ => {
                invalid = true;
                0.0
            }
        };
        let c = x.clamp(min, max);
        clamped |= c != x;
        *value = Value::Float(c);
    }
    if invalid {
        warnings.push(Warning::new("config_load.bands_nan", &[]));
    }
    if clamped {
        warnings.push(Warning::new(
            "config_load.bands_clamped",
            &[("min", &fmt_num(min)), ("max", &fmt_num(max))],
        ));
    }
    if values.len() != limits::EQ_BANDS {
        warnings.push(Warning::new(
            "config_load.bands_count",
            &[("expected", &limits::EQ_BANDS), ("got", &values.len())],
        ));
        values.resize(limits::EQ_BANDS, Value::Float(0.0));
    }
}

/// Checks the `dsp.peq_bands` entries (Faz 26): an entry that is not a table, or
/// whose switch, filter type or numbers cannot be read, is dropped; numbers out of
/// range are clamped; entries beyond [`limits::PEQ_BANDS`] are dropped. Keys a band
/// does not have are ignored, missing ones take their defaults. A non-list is left
/// to the type check.
fn fix_peq_bands(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Array(bands)) = doc.get_mut("dsp").and_then(|s| s.get_mut("peq_bands")) else {
        return;
    };
    let mut clamped = false;
    let mut kept = Vec::with_capacity(bands.len());
    for (i, band) in std::mem::take(bands).into_iter().enumerate() {
        match fix_peq_band(band, &mut clamped) {
            Some(b) => kept.push(b),
            None => warnings.push(Warning::new(
                "config_load.peq_band_invalid",
                &[("n", &(i + 1))],
            )),
        }
    }
    if clamped {
        warnings.push(Warning::new("config_load.peq_bands_clamped", &[]));
    }
    if kept.len() > limits::PEQ_BANDS {
        warnings.push(Warning::new(
            "config_load.peq_bands_count",
            &[("max", &limits::PEQ_BANDS), ("got", &kept.len())],
        ));
        kept.truncate(limits::PEQ_BANDS);
    }
    *bands = kept;
}

/// One `dsp.peq_bands` entry with its numbers in range (sets `clamped` when one
/// was not), or `None` when it cannot be used.
fn fix_peq_band(value: Value, clamped: &mut bool) -> Option<Value> {
    let Value::Table(mut band) = value else {
        return None;
    };
    if band.get("enabled").is_some_and(|v| !v.is_bool()) {
        return None;
    }
    if let Some(kind) = band.get("kind") {
        kind.as_str()
            .and_then(crate::audio::dsp::peq::BandKind::parse)?;
    }
    let ranges = [
        ("freq_hz", float_range(limits::PEQ_FREQ_HZ)),
        ("gain_db", float_range(limits::PEQ_GAIN_DB)),
        ("q", float_range(limits::PEQ_Q)),
    ];
    for (key, (min, max)) in ranges {
        let Some(value) = band.get_mut(key) else {
            continue;
        };
        let x = match *value {
            Value::Integer(i) => i as f64,
            Value::Float(f) if !f.is_nan() => f,
            _ => return None,
        };
        let c = x.clamp(min, max);
        *clamped |= c != x;
        *value = Value::Float(c);
    }
    Some(Value::Table(band))
}

/// Checks `dsp.chain` (Faz 33) entry by entry: an entry that is not text, or names
/// an effect already listed, is dropped; an unknown name is kept (a newer version's
/// effect) and reported. A non-list is left to the type check.
fn fix_chain(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Array(entries)) = doc.get_mut("dsp").and_then(|s| s.get_mut("chain")) else {
        return;
    };
    *entries = check_chain(std::mem::take(entries), Some(warnings));
}

/// The usable entries of a chain list (warnings as [`fix_chain`] says, if wanted).
fn check_chain(entries: Vec<Value>, mut warnings: Option<&mut Vec<Warning>>) -> Vec<Value> {
    let mut seen: Vec<String> = Vec::new();
    let mut kept = Vec::with_capacity(entries.len());
    for (i, entry) in entries.into_iter().enumerate() {
        let warning = match entry.as_str().map(str::trim) {
            None | Some("") => Some(Warning::new(
                "config_load.chain_entry_invalid",
                &[("n", &(i + 1))],
            )),
            Some(name) if seen.iter().any(|s| s == name) => Some(Warning::new(
                "config_load.chain_duplicate",
                &[("name", &name)],
            )),
            Some(name) => {
                seen.push(name.to_owned());
                kept.push(Value::String(name.to_owned()));
                Effect::from_key(name)
                    .is_none()
                    .then(|| Warning::new("config_load.chain_unknown", &[("name", &name)]))
            }
        };
        if let (Some(w), Some(list)) = (warning, warnings.as_deref_mut()) {
            list.push(w);
        }
    }
    kept
}

/// Checks the `dsp.chain_presets` entries (Faz 33): an entry that is not a table,
/// has no name, a name taken by an earlier entry, or lists that are not lists of
/// text is dropped; unknown keys of an entry are dropped; the lists are cleaned
/// like `dsp.chain` (silently). A non-list is left to the type check.
fn fix_chain_presets(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Array(presets)) = doc.get_mut("dsp").and_then(|s| s.get_mut("chain_presets"))
    else {
        return;
    };
    let mut names: Vec<String> = Vec::new();
    let mut kept = Vec::with_capacity(presets.len());
    for (i, preset) in std::mem::take(presets).into_iter().enumerate() {
        let invalid = || Warning::new("config_load.chain_preset_invalid", &[("n", &(i + 1))]);
        let Value::Table(mut fields) = preset else {
            warnings.push(invalid());
            continue;
        };
        fields.retain(|key, _| {
            let known = matches!(key, "name" | "chain" | "enabled");
            if !known {
                let field = format!("dsp.chain_presets[{i}].{key}");
                warnings.push(Warning::new(
                    "config_load.unknown_setting",
                    &[("name", &field)],
                ));
            }
            known
        });
        let name = fields
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
        let lists_ok = ["chain", "enabled"]
            .iter()
            .all(|k| fields.get(*k).is_none_or(Value::is_array));
        if name.is_empty() || !lists_ok {
            warnings.push(invalid());
            continue;
        }
        if names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            warnings.push(Warning::new(
                "config_load.chain_preset_duplicate",
                &[("name", &name)],
            ));
            continue;
        }
        for key in ["chain", "enabled"] {
            if let Some(Value::Array(list)) = fields.get_mut(key) {
                *list = check_chain(std::mem::take(list), None);
            }
        }
        fields.insert("name".to_owned(), Value::String(name.clone()));
        names.push(name);
        kept.push(Value::Table(fields));
    }
    *presets = kept;
}

/// Checks the hand-written `[plugins]` lists entry by entry, so that one typo
/// costs its key rather than the whole list: an unknown list or entry key, an
/// entry that is not a table and a value of the wrong type are dropped with a
/// Checks the `[display]` format strings (Faz 36): one longer than
/// [`formats::PATTERN_MAX`] takes its default, one with a syntax problem is
/// kept as written (Preferences shows the problem) while its default is used;
/// one warning each.
fn fix_formats(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Table(display)) = doc.get_mut("display") else {
        return;
    };
    for kind in formats::FormatKind::ALL {
        let Some(Value::String(pattern)) = display.get_mut(kind.key()) else {
            continue;
        };
        let Err(e) = formats::compile(pattern) else {
            continue;
        };
        if e == formats::PatternError::TooLong {
            kind.default_pattern().clone_into(pattern);
        }
        let setting = format!("display.{}", kind.key());
        let problem = formats::error_text_in(i18n::lang(), &e);
        warnings.push(Warning::new(
            "format_strings.config_invalid",
            &[("setting", &setting), ("problem", &problem)],
        ));
    }
}

/// warning each (`plugins.command[0].enabled: expected true or false; …`).
/// Unknown spellings (`mode = "every"`) are kept: they are saved back as
/// written and reported by the plugin checks (Preferences › Plugins).
/// Checks `[appearance]` key by key (Faz 42): unknown keys and colour names,
/// colours that are not `#RRGGBB`, sizes out of range (clamped) and values of
/// the wrong type are reported and dropped; colours are kept as `#RRGGBB` in
/// capitals.
fn fix_appearance(doc: &mut Table, warnings: &mut Vec<Warning>) {
    use crate::sys::fonts::{PLAYLIST_PT_RANGE, SCALE_RANGE};
    use crate::ui::appearance::{parse_hex, to_hex, ColorKey};
    let Some(Value::Table(section)) = doc.get_mut(APPEARANCE) else {
        return;
    };
    let unknown = |name: &str| Warning::new("config_load.unknown_setting", &[("name", &name)]);
    let clamped = |setting: &str, v: i64, (min, max): (u32, u32)| {
        Warning::new(
            "config_load.clamped",
            &[
                ("setting", &setting),
                ("value", &v),
                ("min", &min),
                ("max", &max),
            ],
        )
    };
    section.retain(|key, value| {
        let setting = format!("{APPEARANCE}.{key}");
        match key {
            "light" | "dark" => {
                let Value::Table(colors) = value else {
                    warnings.push(Warning::new(
                        "config_load.value_ignored",
                        &[("setting", &setting)],
                    ));
                    return false;
                };
                colors.retain(|name, v| {
                    let full = format!("{setting}.{name}");
                    if ColorKey::from_name(name).is_none() {
                        warnings.push(unknown(&full));
                        return false;
                    }
                    match v.as_str().and_then(parse_hex) {
                        Some(c) => {
                            *v = Value::String(to_hex(c));
                            true
                        }
                        None => {
                            let shown = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                            warnings.push(Warning::new(
                                "config_load.bad_color",
                                &[("setting", &full), ("value", &shown)],
                            ));
                            false
                        }
                    }
                });
                true
            }
            "font_family" | "playlist_font_family" | "lyrics_font_family" | "mono_font_family" => {
                let ok = value.is_str();
                if !ok {
                    warnings.push(Warning::new(
                        "config_load.expected_text",
                        &[("setting", &setting)],
                    ));
                }
                ok
            }
            "font_scale" | "playlist_font_size" => {
                let Some(n) = value.as_integer().or_else(|| {
                    value
                        .as_float()
                        .filter(|f| f.is_finite())
                        .map(|f| f.round() as i64)
                }) else {
                    warnings.push(Warning::new(
                        "config_load.expected_number",
                        &[("setting", &setting)],
                    ));
                    return false;
                };
                let (range, keep_zero) = if key == "font_scale" {
                    (SCALE_RANGE, false)
                } else {
                    (PLAYLIST_PT_RANGE, true)
                };
                let v = if keep_zero && n == 0 {
                    0
                } else {
                    n.clamp(i64::from(range.0), i64::from(range.1))
                };
                if v != n {
                    warnings.push(clamped(&setting, v, range));
                }
                *value = Value::Integer(v);
                true
            }
            _ => {
                warnings.push(unknown(&setting));
                false
            }
        }
    });
}

fn fix_plugins(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Table(section)) = doc.get_mut(PLUGINS) else {
        return;
    };
    section.retain(|list, value| {
        let setting = format!("{PLUGINS}.{list}");
        let Some((keys, accepts)) = plugin_entry(list) else {
            warnings.push(Warning::new(
                "config_load.unknown_setting",
                &[("name", &setting)],
            ));
            return false;
        };
        let Value::Array(entries) = value else {
            warnings.push(Warning::new(
                "config_load.expected_list",
                &[("setting", &setting)],
            ));
            return false;
        };
        let mut index = 0;
        entries.retain_mut(|entry| {
            let name = format!("{setting}[{index}]");
            index += 1;
            let Value::Table(fields) = entry else {
                warnings.push(Warning::new(
                    "config_load.value_ignored",
                    &[("setting", &name)],
                ));
                return false;
            };
            let mut schema = Table::new();
            schema.insert(name.clone(), Value::Table(keys.clone()));
            fields.retain(|key, v| {
                if !keys.contains_key(key) {
                    let field = format!("{name}.{key}");
                    warnings.push(Warning::new(
                        "config_load.unknown_setting",
                        &[("name", &field)],
                    ));
                    return false;
                }
                let mut probe = Table::new();
                probe.insert(key.to_owned(), v.clone());
                let ok = accepts(probe);
                if !ok {
                    warnings.push(invalid_value(&schema, &name, Some(key), v));
                }
                ok
            });
            true
        });
        true
    });
}

/// `[[tagging.quick]]` (Faz 45): a list of tables with string `name`,
/// `field`, `value` and a `mode`; unknown keys, values of the wrong type and
/// unknown modes are dropped with a warning each (the entry keeps its other
/// keys). Entries that are no table and those past [`QUICK_TAGS_MAX`] are
/// dropped; an entry without a field stays (in its place: the shortcuts
/// `tags.quick.N` follow positions) and says so when it is used.
fn fix_quick_tags(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Table(section)) = doc.get_mut(TAGGING) else {
        return;
    };
    let setting = format!("{TAGGING}.{QUICK}");
    let Some(value) = section.get_mut(QUICK) else {
        return;
    };
    let Value::Array(entries) = value else {
        warnings.push(Warning::new(
            "config_load.expected_list",
            &[("setting", &setting)],
        ));
        section.remove(QUICK);
        return;
    };
    let Ok(Value::Table(keys)) = Value::try_from(QuickTag::default()) else {
        return;
    };
    let mut index = 0;
    let mut kept = 0;
    entries.retain_mut(|entry| {
        let name = format!("{setting}[{index}]");
        index += 1;
        let Value::Table(fields) = entry else {
            warnings.push(Warning::new(
                "config_load.value_ignored",
                &[("setting", &name)],
            ));
            return false;
        };
        let mut schema = Table::new();
        schema.insert(name.clone(), Value::Table(keys.clone()));
        fields.retain(|key, v| {
            if !keys.contains_key(key) {
                let field = format!("{name}.{key}");
                warnings.push(Warning::new(
                    "config_load.unknown_setting",
                    &[("name", &field)],
                ));
                return false;
            }
            let ok = match v.as_str() {
                Some(text) => key != "mode" || QuickMode::parse(text).is_some(),
                None => false,
            };
            if !ok {
                warnings.push(invalid_value(&schema, &name, Some(key), v));
            }
            ok
        });
        if kept == QUICK_TAGS_MAX {
            warnings.push(Warning::new(
                "config_load.value_ignored",
                &[("setting", &name)],
            ));
            return false;
        }
        kept += 1;
        true
    });
}

/// `[toolbar]` (Faz 41): `items` a list of item ids (unknown ids and repeats
/// of a single-use item dropped, one warning each; the default list itself
/// is not kept, so it is not written back), `icon_size` small or large,
/// `labels` true or false.
fn fix_toolbar(doc: &mut Table, warnings: &mut Vec<Warning>) {
    let Some(Value::Table(section)) = doc.get_mut(TOOLBAR) else {
        return;
    };
    // Every key with a value of its type, for the warnings' wording.
    let mut schema = Table::new();
    if let Ok(Value::Table(keys)) = Value::try_from(ToolbarSettings {
        items: Some(Vec::new()),
        icon_size: IconSize::Large,
        labels: true,
    }) {
        schema.insert(TOOLBAR.into(), Value::Table(keys));
    }
    if let Some(v) = section.get("icon_size") {
        if v.as_str().and_then(IconSize::parse).is_none() {
            warnings.push(invalid_value(&schema, TOOLBAR, Some("icon_size"), v));
            section.remove("icon_size");
        }
    }
    if let Some(v) = section.get("labels") {
        if !v.is_bool() {
            warnings.push(invalid_value(&schema, TOOLBAR, Some("labels"), v));
            section.remove("labels");
        }
    }
    let Some(value) = section.get_mut("items") else {
        return;
    };
    let setting = format!("{TOOLBAR}.items");
    let Value::Array(entries) = value else {
        warnings.push(Warning::new(
            "config_load.expected_list",
            &[("setting", &setting)],
        ));
        section.remove("items");
        return;
    };
    let mut seen: Vec<crate::ui::tools::Tool> = Vec::new();
    let mut index = 0;
    entries.retain(|entry| {
        let name = format!("{setting}[{index}]");
        index += 1;
        let Some(id) = entry.as_str() else {
            warnings.push(Warning::new(
                "config_load.value_ignored",
                &[("setting", &name)],
            ));
            return false;
        };
        let Some(tool) = crate::ui::tools::Tool::from_id(id) else {
            warnings.push(Warning::new(
                "config_load.unknown_item",
                &[("setting", &setting), ("value", &id)],
            ));
            return false;
        };
        if !tool.repeatable() && seen.contains(&tool) {
            warnings.push(Warning::new(
                "config_load.duplicate_item",
                &[("setting", &setting), ("value", &id)],
            ));
            return false;
        }
        seen.push(tool);
        true
    });
    if seen == crate::ui::tools::DEFAULT_ITEMS {
        section.remove("items");
    }
}

/// `[menus]` (Faz 41): `hidden` a list of menu item ids; unknown ids, the
/// items that cannot be hidden (Preferences…, View › Toolbar and
/// Customize toolbar…) and repeats are dropped, one warning each, and a
/// menu always keeps one item.
fn fix_menus(doc: &mut Table, warnings: &mut Vec<Warning>) {
    use crate::app::menu_custom;
    let Some(Value::Table(section)) = doc.get_mut(MENUS) else {
        return;
    };
    let setting = format!("{MENUS}.{HIDDEN}");
    let Some(value) = section.get_mut(HIDDEN) else {
        return;
    };
    let Value::Array(entries) = value else {
        warnings.push(Warning::new(
            "config_load.expected_list",
            &[("setting", &setting)],
        ));
        section.remove(HIDDEN);
        return;
    };
    let mut kept: Vec<&'static str> = Vec::new();
    let mut index = 0;
    entries.retain(|entry| {
        let name = format!("{setting}[{index}]");
        index += 1;
        let Some(id) = entry.as_str() else {
            warnings.push(Warning::new(
                "config_load.value_ignored",
                &[("setting", &name)],
            ));
            return false;
        };
        let Some(e) = menu_custom::entry(id) else {
            warnings.push(Warning::new(
                "config_load.unknown_item",
                &[("setting", &setting), ("value", &id)],
            ));
            return false;
        };
        if e.protected {
            warnings.push(Warning::new(
                "config_load.protected_item",
                &[("setting", &setting), ("value", &id)],
            ));
            return false;
        }
        if kept.contains(&e.id) {
            warnings.push(Warning::new(
                "config_load.duplicate_item",
                &[("setting", &setting), ("value", &id)],
            ));
            return false;
        }
        kept.push(e.id);
        true
    });
    // A menu with every item hidden keeps its last one.
    for keep in menu_custom::emptied(&kept) {
        entries.retain(|e| e.as_str().and_then(menu_custom::entry).map(|e| e.id) != Some(keep));
        warnings.push(Warning::new(
            "config_load.menu_kept",
            &[("setting", &setting), ("value", &keep)],
        ));
    }
    let ids: Vec<Value> = entries
        .iter()
        .filter_map(|e| e.as_str())
        .filter_map(menu_custom::entry)
        .map(|e| Value::String(e.id.to_string()))
        .collect();
    *entries = ids;
}

/// Whether a table deserializes as an entry of one `[plugins]` list.
type EntryCheck = fn(Table) -> bool;

/// Every key of a `[[plugins.<list>]]` entry with its default value (the
/// reference for value types), and whether a table deserializes as one.
fn plugin_entry(list: &str) -> Option<(Table, EntryCheck)> {
    use crate::plugins::{CommandConfig, HookConfig, ProcessConfig};
    fn accepts<T: serde::de::DeserializeOwned>(t: Table) -> bool {
        T::deserialize(Value::Table(t)).is_ok()
    }
    // The working folder is left out of a saved entry when unset.
    let dir = Some(String::new());
    let (keys, check): (Result<Table, _>, EntryCheck) = match list {
        "command" => (
            Table::try_from(CommandConfig {
                working_dir: dir,
                ..CommandConfig::default()
            }),
            accepts::<CommandConfig>,
        ),
        "hook" => (
            Table::try_from(HookConfig {
                working_dir: dir,
                ..HookConfig::default()
            }),
            accepts::<HookConfig>,
        ),
        "process" => (
            Table::try_from(ProcessConfig {
                working_dir: dir,
                ..ProcessConfig::default()
            }),
            accepts::<ProcessConfig>,
        ),
        _ => return None,
    };
    Some((keys.unwrap_or_default(), check))
}

/// The warning for a value that `file::drop_invalid` removed.
fn invalid_value(schema: &Table, section: &str, key: Option<&str>, value: &Value) -> Warning {
    let Some(key) = key else {
        return Warning::new("config_load.section_invalid", &[("section", &section)]);
    };
    let setting = format!("{section}.{key}");
    let text = match (schema.get(section).and_then(|s| s.get(key)), value) {
        (None, _) => "config_load.value_ignored",
        (Some(Value::String(_)), Value::String(s)) => {
            return Warning::new(
                "config_load.unknown_value",
                &[("setting", &setting), ("value", s)],
            );
        }
        (Some(Value::String(_)), _) => "config_load.expected_text",
        (Some(Value::Boolean(_)), v) if !v.is_bool() => "config_load.expected_bool",
        (Some(Value::Integer(_) | Value::Float(_)), v) if !(v.is_integer() || v.is_float()) => {
            "config_load.expected_number"
        }
        (Some(Value::Array(_)), v) if !v.is_array() => "config_load.expected_list",
        _ => "config_load.invalid_value",
    };
    Warning::new(text, &[("setting", &setting)])
}

/// A number as shown in warnings: whole numbers without a fraction, others
/// at `f32` precision (every float setting is an `f32`).
fn fmt_num(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        format!("{}", x as f32)
    }
}

/// Serializes an `f32` through its shortest decimal form, so `-2.9` is
/// written as `-2.9` (toml widens `f32` to `-2.9000000953674316` otherwise).
fn ser_f32<S: Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(widen(*v))
}

fn ser_bands<S: Serializer>(v: &[f32; limits::EQ_BANDS], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(v.iter().map(|&b| widen(b)))
}

fn widen(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::peq::BandKind;
    use crate::config::file::TempDir;

    /// README §17.1 example schema, verbatim.
    const README_SCHEMA: &str = r##"[general]
language = "auto"            # auto | en | tr
layout = "classic"           # classic | advanced
theme = "system"             # system | light | dark
minimize_to_tray = false
close_to_tray = false
check_updates = true
render = "auto"              # auto | hardware | software

[display]
group_format = "%album artist% – %album%[ (%date%)]"
cursor_follows_playback = true
lyrics_font = "medium"       # small | medium | large
lyrics_align = "left"
tree_view = "artist_album"   # artist_album | genre_artist_album | year_album | folder

[playback]
order = "default"
volume_db = -2.9
replaygain = "smart"         # off | track | album | smart
rg_preamp_db = 0.0
rg_preamp_untagged_db = 0.0
rg_prevent_clipping = true
crossfade_s = 0.0
crossfade_same_album = false
fade_ms = 150
speed = 1.0
resume = true

[output]
device = "default"           # default | cihaz kimliği
exclusive = false
buffer_ms = 100

[dsp]
eq_enabled = false
eq_preset = "Flat"
eq_bands_db = [0,0,0,0,0,0,0,0,0,0]
eq_preamp_db = 0.0

[library]
folders = []
watch = true

[lyrics]
lrclib = true
global_folder = ""
prefetch_next = true

[art]
online = true
cache_mb = 200

[lastfm]
enabled = false
api_key = ""
api_secret = ""
session_key = ""

[listenbrainz]
enabled = false
token = ""

[discord]
enabled = false
client_id = ""

[shortcuts]
# "Ctrl+O" = "file.open"  … bütün komut kimlikleri; global = ["Ctrl+Alt+P:playback.playpause"]
"##;

    const SECTIONS: [&str; 18] = [
        "general",
        "display",
        "playback",
        "output",
        "dsp",
        "library",
        "tagging",
        "lyrics",
        "art",
        "cd",
        "lastfm",
        "listenbrainz",
        "discord",
        "shortcuts",
        "plugins",
        "toolbar",
        "menus",
        "appearance",
    ];

    fn from_text(text: &str) -> LoadResult {
        Settings::from_table(toml::from_str(text).expect("valid TOML"))
    }

    fn has_warning(r: &LoadResult, start: &str, part: &str) -> bool {
        texts(r)
            .iter()
            .any(|w| w.starts_with(start) && w.contains(part))
    }

    /// The warnings as the status bar shows them (English in the tests).
    fn texts(r: &LoadResult) -> Vec<String> {
        r.warnings.iter().map(Warning::to_string).collect()
    }

    #[test]
    fn readme_schema_is_the_default() {
        let r = from_text(&full_schema());
        assert_eq!(r.settings, Settings::default());
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(
            !r.needs_write,
            "every schema key is in the README block or in BEYOND_README"
        );
        // The README block alone lacks only the later keys, which are added.
        let r = from_text(README_SCHEMA);
        assert_eq!(r.settings, Settings::default());
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.needs_write, !BEYOND_README.is_empty());
    }

    /// Keys added after README §17.1 by the user-requested phases (Faz 19–48):
    /// (the README line they follow, the line).
    const BEYOND_README: [(&str, &str); 62] = [
        // Faz 39: audio CDs.
        ("cache_mb = 200\n", "\n[cd]\nread_offset = 0\n"),
        ("read_offset = 0\n", "drive_offsets = []\n"),
        ("drive_offsets = []\n", "secure = true\n"),
        ("secure = true\n", "passes = 2\n"),
        ("passes = 2\n", "max_rereads = 10\n"),
        ("max_rereads = 10\n", "c2 = false\n"),
        ("c2 = false\n", "format = \"flac\"\n"),
        ("format = \"flac\"\n", "quality = 5\n"),
        (
            "quality = 5\n",
            "naming = '%album artist%\\%album%\\[{tracknumber:pad(2)} ]%title%'\n",
        ),
        ("]%title%'\n", "folder = \"\"\n"),
        ("]%title%'\nfolder = \"\"\n", "write_log = true\n"),
        ("write_log = true\n", "accuraterip = true\n"),
        ("accuraterip = true\n", "musicbrainz = true\n"),
        // Faz 36: the window title, status bar, tray and mini player formats.
        (
            "year_album | folder\n",
            "window_title = \"[%artist% \u{2013} ]%title%[ %paused%] \u{2014} Lorem\"\n",
        ),
        (
            "%paused%] \u{2014} Lorem\"\n",
            "status_bar = \"[%codec% | ][%bitrate% kbps | ][%samplerate% Hz | ][%channel_mode% | ]\
             %playback_time%[ / %length%][ | %chapter%][ %paused%][ | %speed%]\"\n",
        ),
        (
            "[ | %speed%]\"\n",
            "status_bar_right = \"[%playlist_tracks% | %playlist_length%]\"\n",
        ),
        (
            "%playlist_length%]\"\n",
            "tray_tooltip = \"[%artist% \u{2013} ]%title%\"\n",
        ),
        (
            "tray_tooltip = \"[%artist% \u{2013} ]%title%\"\n",
            "mini_player_title = \"%title%\"\n",
        ),
        (
            "mini_player_title = \"%title%\"\n",
            "mini_player_info = \"{if station}{if stream_title}%station%{end}{else}\
             {if artist|album artist}{artist|album artist}[ \u{00B7} %album%]{else}%album%{end}{end}\"\n",
        ),
        ("buffer_ms = 100\n", "dsd_output = \"pcm\"\n"),
        // Faz 34: ASIO output channels.
        ("dsd_output = \"pcm\"\n", "asio_channel_offset = 0\n"),
        ("asio_channel_offset = 0\n", "asio_mono = false\n"),
        // Faz 26: parametric equalizer and crossfeed.
        ("eq_preamp_db = 0.0\n", "peq_enabled = false\n"),
        ("peq_enabled = false\n", "peq_preamp_db = 0.0\n"),
        ("peq_preamp_db = 0.0\n", "peq_bands = []\n"),
        ("peq_bands = []\n", "peq_profile = \"\"\n"),
        ("peq_profile = \"\"\n", "crossfeed_enabled = false\n"),
        (
            "crossfeed_enabled = false\n",
            "crossfeed_cutoff_hz = 700.0\n",
        ),
        ("crossfeed_cutoff_hz = 700.0\n", "crossfeed_feed_db = 4.5\n"),
        // Faz 33: the DSP chain and the convolver.
        (
            "crossfeed_feed_db = 4.5\n",
            "chain = [\"equalizer\", \"parametric_eq\", \"crossfeed\"]\n",
        ),
        ("\"crossfeed\"]\n", "convolver_enabled = false\n"),
        ("convolver_enabled = false\n", "convolver_file = \"\"\n"),
        ("convolver_file = \"\"\n", "convolver_normalize = true\n"),
        ("convolver_normalize = true\n", "convolver_gain_db = 0.0\n"),
        ("convolver_gain_db = 0.0\n", "convolver_mix = 100\n"),
        ("convolver_mix = 100\n", "convolver_align = false\n"),
        // Faz 48: click and hum removal.
        ("convolver_align = false\n", "declick_enabled = false\n"),
        ("declick_enabled = false\n", "declick_sensitivity = 50\n"),
        ("declick_sensitivity = 50\n", "declick_crackle = false\n"),
        ("declick_crackle = false\n", "declick_clicks_only = false\n"),
        ("declick_clicks_only = false\n", "dehum_enabled = false\n"),
        ("dehum_enabled = false\n", "dehum_mains = \"auto\"\n"),
        ("dehum_mains = \"auto\"\n", "dehum_harmonics = 5\n"),
        ("dehum_harmonics = 5\n", "dehum_q = 30.0\n"),
        ("dehum_q = 30.0\n", "dehum_rumble = true\n"),
        ("dehum_rumble = true\n", "dehum_rumble_hz = 20.0\n"),
        ("dehum_rumble_hz = 20.0\n", "chain_presets = []\n"),
        // Faz 38: VST3 plugins.
        ("convolver_align = false\n", "vst3_folders = []\n"),
        ("vst3_folders = []\n", "vst3_system_folder = true\n"),
        ("vst3_system_folder = true\n", "vst3_off = []\n"),
        // Faz 30: the plugin lists, empty by default (only the header).
        ("playback.playpause\"]\n", "\n[plugins]\n"),
        // Faz 32: the visualization panels' refresh rate.
        (
            "tree_view = \"artist_album\"   # artist_album | genre_artist_album | year_album | folder\n",
            "vis_refresh_hz = 30\n",
        ),
        // Faz 43: stop on error, intro scan, keeping the display on.
        ("resume = true\n", "stop_on_error = false\n"),
        ("stop_on_error = false\n", "intro_scan_s = 10\n"),
        ("intro_scan_s = 10\n", "keep_display_awake = false\n"),
        // Faz 45: the quick tag presets, none by default (only the header).
        ("watch = true\n", "\n[tagging]\n"),
        // Faz 47: external tags for files that cannot be tagged.
        ("\n[tagging]\n", "when_unwritable = \"ask\"\n"),
        // Faz 44: the notation of musical keys.
        ("vis_refresh_hz = 30\n", "key_notation = \"standard\"\n"),
        // Faz 46: peak tags from the true peak.
        ("rg_prevent_clipping = true\n", "rg_true_peak_tags = false\n"),
        // Faz 41: the toolbar and the menus, the defaults (only the headers).
        ("\n[plugins]\n", "\n[toolbar]\n"),
        ("\n[toolbar]\n", "\n[menus]\n"),
        // Faz 42: the colour scheme and fonts, none by default (only the header).
        ("\n[menus]\n", "\n[appearance]\n"),
    ];

    /// The README schema with the later keys in place.
    fn full_schema() -> String {
        let mut s = README_SCHEMA.to_string();
        for (after, line) in BEYOND_README {
            assert!(s.contains(after), "{after}");
            s = s.replacen(after, &format!("{after}{line}"), 1);
        }
        s
    }

    /// Faz 42: `[appearance]` is read key by key: colours as `#RRGGBB` (in
    /// capitals), in sub-tables or inline; unknown keys and colour names,
    /// bad colours, values of the wrong type and sizes out of range are
    /// reported; only non-default keys are written back.
    #[test]
    fn appearance_is_read_checked_and_written() {
        let r = from_text(
            "[appearance]\n\
             font_family = \"Calibri\"\n\
             font_scale = 110\n\
             playlist_font_size = 10\n\
             light = { accent = \"#00ff7f\", text = \"#1B1C1F\" }\n\
             [appearance.dark]\n\
             panel = \"101010\"\n",
        );
        assert!(r.warnings.is_empty(), "{:?}", texts(&r));
        let a = &r.settings.appearance;
        assert_eq!(a.font_family, "Calibri");
        assert_eq!((a.font_scale, a.playlist_font_size), (110, 10));
        assert_eq!(a.light.get("accent").map(String::as_str), Some("#00FF7F"));
        assert_eq!(a.dark.get("panel").map(String::as_str), Some("#101010"));

        let r = from_text(
            "[appearance]\n\
             font_scale = 300\n\
             playlist_font_size = 3\n\
             lyrics_font_family = 5\n\
             mono_font_family = \"Consolas\"\n\
             sparkle = true\n\
             dark = 7\n\
             [appearance.light]\n\
             accent = \"#12345\"\n\
             glow = \"#123456\"\n\
             text = \"#222222\"\n",
        );
        let w = texts(&r);
        for want in [
            "appearance.font_scale clamped to 130 (range 90 to 130)",
            "appearance.playlist_font_size clamped to 7 (range 7 to 16)",
            "appearance.lyrics_font_family: expected text; default used",
            "unknown setting appearance.sparkle ignored",
            "appearance.dark: invalid value ignored",
            "appearance.light.accent: \"#12345\" is not a #RRGGBB color; ignored",
            "unknown setting appearance.light.glow ignored",
        ] {
            assert!(w.iter().any(|x| x == want), "{want:?} in {w:?}");
        }
        assert_eq!(w.len(), 7, "{w:?}");
        let a = &r.settings.appearance;
        assert_eq!((a.font_scale, a.playlist_font_size), (130, 7));
        assert_eq!(a.lyrics_font_family, "");
        assert_eq!(a.mono_font_family, "Consolas");
        assert!(a.dark.is_empty());
        assert_eq!(a.light.len(), 1);

        // Written back: only what differs from the defaults.
        let text = r.settings.to_text().expect("text");
        let tail = &text[text.find("[appearance]").expect("section")..];
        assert_eq!(
            tail,
            "[appearance]\nfont_scale = 130\nplaylist_font_size = 7\n\
             mono_font_family = \"Consolas\"\n\n[appearance.light]\ntext = \"#222222\"\n"
        );
        let back = from_text(&text);
        assert_eq!(back.settings, r.settings);
        assert!(back.warnings.is_empty() && !back.needs_write);
        // `font_scale = 100` is the default: not written.
        let mut s = Settings::default();
        s.appearance.font_scale = 100;
        assert!(s.to_text().expect("text").ends_with("\n[appearance]\n"));
    }

    /// Faz 45: `[[tagging.quick]]` presets are read with their modes; bad
    /// keys, values and modes are dropped one by one, entries past 20 go, and
    /// a saved list reads back the same.
    #[test]
    fn quick_tag_presets_are_read_checked_and_written() {
        let r = from_text(
            "[tagging]\n\
             [[tagging.quick]]\nname = \"Calm\"\nfield = \"Mood\"\nvalue = \"Calm\"\nmode = \"toggle\"\n\
             [[tagging.quick]]\nname = \"Five\"\nfield = \"Rating\"\nvalue = \"5\"\n",
        );
        assert!(r.warnings.is_empty(), "{:?}", texts(&r));
        let q = &r.settings.tagging.quick;
        assert_eq!(q.len(), 2);
        assert_eq!(q[0].mode, QuickMode::Toggle);
        assert_eq!(q[1].mode, QuickMode::Set);
        assert_eq!(q[1].field, "Rating");
        let r = from_text(
            "[[tagging.quick]]\nname = \"A\"\nfield = \"Mood\"\nmode = \"flip\"\ncolor = 3\nvalue = 7\n\
             [[tagging.quick]]\nname = \"B\"\n",
        );
        let w = texts(&r);
        assert!(
            w.iter().any(|t| t.contains("tagging.quick[0].color")),
            "{w:?}"
        );
        assert!(
            w.iter()
                .any(|t| t.contains("tagging.quick[0]") && t.contains("mode")),
            "{w:?}"
        );
        assert!(
            w.iter()
                .any(|t| t.contains("tagging.quick[0]") && t.contains("value")),
            "{w:?}"
        );
        let q = &r.settings.tagging.quick;
        assert_eq!(q.len(), 2, "an entry without a field keeps its place");
        assert_eq!(
            (q[0].name.as_str(), q[0].mode, q[0].value.as_str()),
            ("A", QuickMode::Set, "")
        );
        assert_eq!(q[1].field, "");
        let r = from_text("[tagging]\nquick = 3\n");
        assert!(texts(&r).iter().any(|t| t.contains("tagging.quick")));
        assert!(r.settings.tagging.quick.is_empty());
        let many: String = (0..25)
            .map(|i| format!("[[tagging.quick]]\nname = \"P{i}\"\nfield = \"Mood\"\n"))
            .collect();
        let r = from_text(&many);
        assert_eq!(r.settings.tagging.quick.len(), QUICK_TAGS_MAX);
        assert_eq!(r.warnings.len(), 5);
        // Written and read back.
        let mut s = Settings::default();
        s.tagging.quick = crate::app::quick_tags::demo();
        let text = toml::to_string(&s).expect("serialize");
        assert!(text.contains("[[tagging.quick]]"), "{text}");
        let r = from_text(&text);
        assert!(r.warnings.is_empty(), "{:?}", texts(&r));
        assert_eq!(r.settings, s);
        // None by default: only the header.
        let text = toml::to_string(&Settings::default()).expect("serialize");
        assert!(
            text.contains("\n[tagging]\nwhen_unwritable = \"ask\"\n\n[lyrics]"),
            "{text}"
        );
        // Faz 47: the three answers, anything else the default with a warning.
        let r = from_text("[tagging]\nwhen_unwritable = \"library\"\n");
        assert_eq!(r.settings.tagging.when_unwritable, WhenUnwritable::Library);
        let r = from_text("[tagging]\nwhen_unwritable = \"sometimes\"\n");
        assert_eq!(r.settings.tagging.when_unwritable, WhenUnwritable::Ask);
        assert!(texts(&r)
            .iter()
            .any(|t| t.contains("tagging.when_unwritable")));
    }

    /// Faz 44: `display.key_notation` takes `standard`, `camelot` or `openkey`.
    #[test]
    fn key_notation_is_read_and_checked() {
        let r = from_text("[display]\nkey_notation = \"camelot\"\n");
        assert_eq!(r.settings.display.key_notation, KeyNotation::Camelot);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let r = from_text("[display]\nkey_notation = \"openkey\"\n");
        assert_eq!(r.settings.display.key_notation, KeyNotation::OpenKey);
        for bad in ["\"open key\"", "\"wheel\"", "1", "true"] {
            let r = from_text(&format!("[display]\nkey_notation = {bad}\n"));
            assert_eq!(
                r.settings.display.key_notation,
                KeyNotation::Standard,
                "{bad}"
            );
            assert!(
                texts(&r).iter().any(|w| w.contains("display.key_notation")),
                "{bad}: {:?}",
                texts(&r)
            );
        }
        let text = toml::to_string(&Settings::default()).expect("serialize");
        assert!(text.contains("key_notation = \"standard\""), "{text}");
    }

    /// Faz 46: `playback.rg_true_peak_tags` is a bool, off by default.
    #[test]
    fn true_peak_tags_is_read_and_checked() {
        assert!(!Settings::default().playback.rg_true_peak_tags);
        let r = from_text("[playback]\nrg_true_peak_tags = true\n");
        assert!(r.settings.playback.rg_true_peak_tags);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        for bad in ["\"yes\"", "1"] {
            let r = from_text(&format!("[playback]\nrg_true_peak_tags = {bad}\n"));
            assert!(!r.settings.playback.rg_true_peak_tags, "{bad}");
            assert!(
                texts(&r)
                    .iter()
                    .any(|w| w.contains("playback.rg_true_peak_tags")),
                "{bad}: {:?}",
                texts(&r)
            );
        }
    }

    /// Faz 32: `display.vis_refresh_hz` takes 30 or 60; anything else is an
    /// invalid value and the default stays.
    #[test]
    fn vis_refresh_is_read_and_checked() {
        let r = from_text("[display]\nvis_refresh_hz = 60\n");
        assert_eq!(r.settings.display.vis_refresh_hz, VisRefresh::Hz60);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        for bad in ["45", "0", "-30", "\"60\"", "60.0"] {
            let r = from_text(&format!("[display]\nvis_refresh_hz = {bad}\n"));
            assert_eq!(r.settings.display.vis_refresh_hz, VisRefresh::Hz30, "{bad}");
            assert!(
                texts(&r)
                    .iter()
                    .any(|w| w.contains("display.vis_refresh_hz")),
                "{bad}: {:?}",
                texts(&r)
            );
        }
        let text = toml::to_string(&Settings::default()).expect("serialize");
        assert!(text.contains("vis_refresh_hz = 30"), "{text}");
        assert_eq!(VisRefresh::try_from(60), Ok(VisRefresh::Hz60));
        assert_eq!(u32::from(VisRefresh::Hz60), 60);
    }

    /// Faz 43: `playback.intro_scan_s` takes 5, 10, 15 or 30; anything else is
    /// an invalid value and the default (10) stays. The two switches are read
    /// like every other one.
    #[test]
    fn playback_extras_are_read_and_checked() {
        let r = from_text(
            "[playback]\nintro_scan_s = 30\nstop_on_error = true\nkeep_display_awake = true\n",
        );
        assert_eq!(r.settings.playback.intro_scan_s, IntroScan::S30);
        assert!(r.settings.playback.stop_on_error);
        assert!(r.settings.playback.keep_display_awake);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        for bad in ["20", "0", "-5", "\"10\"", "10.0"] {
            let r = from_text(&format!("[playback]\nintro_scan_s = {bad}\n"));
            assert_eq!(r.settings.playback.intro_scan_s, IntroScan::S10, "{bad}");
            assert!(
                texts(&r)
                    .iter()
                    .any(|w| w.contains("playback.intro_scan_s")),
                "{bad}: {:?}",
                texts(&r)
            );
        }
        let r = from_text("[playback]\nstop_on_error = \"yes\"\nkeep_display_awake = 1\n");
        assert!(!r.settings.playback.stop_on_error);
        assert!(!r.settings.playback.keep_display_awake);
        assert!(has_warning(&r, "playback.stop_on_error", "true or false"));
        assert!(has_warning(
            &r,
            "playback.keep_display_awake",
            "true or false"
        ));
        let text = toml::to_string(&Settings::default()).expect("serialize");
        assert!(text.contains("intro_scan_s = 10"), "{text}");
        assert!(text.contains("stop_on_error = false"), "{text}");
        assert!(text.contains("keep_display_awake = false"), "{text}");
        assert_eq!(IntroScan::try_from(15), Ok(IntroScan::S15));
        assert_eq!(u32::from(IntroScan::S5), 5);
    }

    #[test]
    fn dsd_output_is_read_and_checked() {
        let r = from_text("[output]\ndsd_output = \"dop\"\n");
        assert_eq!(r.settings.output.dsd_output, DsdMode::Dop);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let r = from_text("[output]\ndsd_output = \"native\"\n");
        assert_eq!(r.settings.output.dsd_output, DsdMode::Pcm);
        assert!(!r.warnings.is_empty());
        let text = toml::to_string(&Settings::default()).expect("serialize");
        assert!(text.contains("dsd_output = \"pcm\""), "{text}");
    }

    /// Faz 34: an ASIO driver as the device, its channels checked.
    #[test]
    fn asio_device_and_channels_are_read_and_checked() {
        let r = from_text(
            "[output]\ndevice = \"asio:USB Audio ASIO Driver\"\nasio_channel_offset = 2\n\
             asio_mono = true\n",
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let o = &r.settings.output;
        assert_eq!(o.asio_driver(), Some("USB Audio ASIO Driver"));
        assert_eq!((o.asio_channel_offset, o.asio_mono), (2, true));
        // A WASAPI id is no driver; the prefix ignores case and spaces.
        let mut s = OutputSettings::default();
        assert_eq!(s.asio_driver(), None);
        s.device = "{0.0.0.00000000}.{abc}".into();
        assert_eq!(s.asio_driver(), None);
        s.device = " ASIO: Generic Low Latency ".into();
        assert_eq!(s.asio_driver(), Some("Generic Low Latency"));
        assert_eq!(OutputSettings::asio_device(" X "), "asio:X");
        // No name: the default device, with a warning; the offset is clamped.
        let r = from_text("[output]\ndevice = \"asio:  \"\nasio_channel_offset = 999\n");
        assert_eq!(r.settings.output.device, OutputSettings::DEFAULT_DEVICE);
        assert_eq!(r.settings.output.asio_channel_offset, 255);
        assert!(has_warning(&r, "output.device", "invalid value"));
        assert!(has_warning(&r, "output.asio_channel_offset", "255"));
        assert!(r.needs_write);
        let r = from_text("[output]\nasio_mono = 3\n");
        assert!(!r.settings.output.asio_mono);
        assert!(!r.warnings.is_empty());
    }

    /// Faz 36: the `[display]` format strings: a broken one is kept as
    /// written with a warning (its default is used), one that is too long
    /// takes its default; any text is a pattern.
    #[test]
    fn format_strings_are_read_and_checked() {
        let r = from_text(
            "[display]\nwindow_title = \"%title% \u{2014} Lorem\"\nstatus_bar = \"{codec:shout}\"\n\
             mini_player_title = \"\"\n",
        );
        assert_eq!(r.settings.display.window_title, "%title% \u{2014} Lorem");
        assert_eq!(r.settings.display.status_bar, "{codec:shout}");
        assert_eq!(r.settings.display.mini_player_title, "");
        assert_eq!(
            texts(&r),
            ["display.status_bar: Unknown filter \u{201C}shout\u{201D}. The default is used."]
        );
        let tr = r.warnings[0].text_in(Lang::Tr);
        assert!(
            tr.ends_with("Varsay\u{0131}lan kullan\u{0131}l\u{0131}yor."),
            "{tr}"
        );
        let long = "%title%".repeat(200);
        let r = from_text(&format!("[display]\ntray_tooltip = \"{long}\"\n"));
        assert_eq!(
            r.settings.display.tray_tooltip,
            formats::DEFAULT_TRAY_TOOLTIP
        );
        assert_eq!(
            texts(&r),
            ["display.tray_tooltip: Longer than 1024 characters. The default is used."]
        );
        // Not a text: the type check, then the default.
        let r = from_text("[display]\nmini_player_info = 3\n");
        assert_eq!(
            r.settings.display.mini_player_info,
            formats::DEFAULT_MINI_INFO
        );
        assert_eq!(r.warnings.len(), 1);
    }

    /// Faz 26: `dsp.peq_bands` as inline tables or `[[dsp.peq_bands]]`, values
    /// clamped, unusable entries dropped, at most 16 bands; the other new keys
    /// go through the ranges.
    #[test]
    fn parametric_eq_and_crossfeed_are_read_and_checked() {
        let r = from_text(
            "[dsp]\npeq_enabled = true\npeq_preamp_db = -5.5\npeq_profile = \"HD 650\"\n\
             peq_bands = [{ kind = \"low_shelf\", freq_hz = 105, gain_db = 6.5, q = 0.7 },\n\
             { enabled = false, freq_hz = 2950.0, gain_db = -3.1, q = 2.25 }]\n\
             crossfeed_enabled = true\ncrossfeed_cutoff_hz = 650\ncrossfeed_feed_db = 9.5\n",
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let d = &r.settings.dsp;
        assert_eq!(
            d.peq(),
            PeqSettings {
                enabled: true,
                preamp_db: -5.5,
                bands: vec![
                    Band::new(BandKind::LowShelf, 105.0, 6.5, 0.7),
                    Band {
                        enabled: false,
                        ..Band::new(BandKind::Peak, 2950.0, -3.1, 2.25)
                    },
                ],
            }
        );
        assert_eq!(d.peq_profile, "HD 650");
        assert_eq!(
            d.crossfeed(),
            CrossfeedSettings {
                enabled: true,
                cutoff_hz: 650.0,
                feed_db: 9.5,
            }
        );
        assert!(d.shapes_sound());
        // The table form reads the same.
        let r2 = from_text(
            "[dsp]\npeq_enabled = true\npeq_preamp_db = -5.5\npeq_profile = \"HD 650\"\n\
             crossfeed_enabled = true\ncrossfeed_cutoff_hz = 650\ncrossfeed_feed_db = 9.5\n\
             [[dsp.peq_bands]]\nkind = \"low_shelf\"\nfreq_hz = 105\ngain_db = 6.5\nq = 0.7\n\
             [[dsp.peq_bands]]\nenabled = false\nfreq_hz = 2950.0\ngain_db = -3.1\nq = 2.25\n",
        );
        assert_eq!(r2.settings, r.settings);
        assert!(r2.warnings.is_empty(), "{:?}", r2.warnings);

        // Out of range: clamped; unusable entries: dropped with their number.
        let r = from_text(
            "[dsp]\npeq_preamp_db = -40\ncrossfeed_cutoff_hz = 5000\ncrossfeed_feed_db = 0\n\
             peq_bands = [{ freq_hz = 5, gain_db = 30, q = 50 }, 'x', { kind = 'comb' },\n\
             { freq_hz = 'high' }, { enabled = 1 }, { gain_db = -2, colour = 'red' }]\n",
        );
        let d = &r.settings.dsp;
        assert_eq!(d.peq_preamp_db, -24.0);
        assert_eq!((d.crossfeed_cutoff_hz, d.crossfeed_feed_db), (2000.0, 1.0));
        assert_eq!(
            d.peq_bands,
            vec![
                Band::new(BandKind::Peak, 10.0, 24.0, 20.0),
                Band::new(BandKind::Peak, 1000.0, -2.0, Band::default().q),
            ]
        );
        for n in 2..=5 {
            assert!(
                has_warning(&r, &format!("dsp.peq_bands: entry {n} "), "ignored"),
                "{n}: {:?}",
                texts(&r)
            );
        }
        assert!(has_warning(&r, "dsp.peq_bands", "clamped"));
        for key in [
            "dsp.peq_preamp_db",
            "dsp.crossfeed_cutoff_hz",
            "dsp.crossfeed_feed_db",
        ] {
            assert!(has_warning(&r, key, " clamped to "), "{key}");
        }
        assert_eq!(r.warnings.len(), 8, "{:?}", texts(&r));

        // More than 16 bands: the first 16 are kept.
        let many: Vec<String> = (0..20)
            .map(|i| format!("{{ freq_hz = {} }}", 100 + i))
            .collect();
        let r = from_text(&format!("[dsp]\npeq_bands = [{}]\n", many.join(", ")));
        assert_eq!(r.settings.dsp.peq_bands.len(), limits::PEQ_BANDS);
        assert_eq!(r.settings.dsp.peq_bands[15].freq_hz, 115.0);
        assert!(has_warning(&r, "dsp.peq_bands", "20"), "{:?}", texts(&r));
        assert_eq!(r.warnings.len(), 1);

        // Not a list: the default, with the usual warning.
        let r = from_text("[dsp]\npeq_bands = \"low_shelf 105 Hz\"\n");
        assert!(r.settings.dsp.peq_bands.is_empty());
        assert!(has_warning(&r, "dsp.peq_bands", "expected a list"));

        // Off, flat or empty: nothing shapes the sound.
        let mut d = DspSettings::default();
        assert!(!d.shapes_sound());
        d.peq_enabled = true;
        assert!(
            !d.shapes_sound(),
            "an enabled but empty parametric EQ is flat"
        );
        d.peq_bands = vec![Band::new(BandKind::Peak, 1000.0, 3.0, 1.0)];
        assert!(d.shapes_sound());
        d.peq_enabled = false;
        d.crossfeed_enabled = true;
        assert!(d.shapes_sound());
        // set_peq / set_crossfeed keep values in range.
        d.set_peq(&PeqSettings {
            enabled: true,
            preamp_db: 99.0,
            bands: vec![Band::new(BandKind::Notch, 1.0, 0.0, 0.0); 20],
        });
        assert_eq!(d.peq_preamp_db, 24.0);
        assert_eq!(d.peq_bands.len(), limits::PEQ_BANDS);
        assert_eq!(d.peq_bands[0].freq_hz, 10.0);
        d.set_crossfeed(&CrossfeedSettings {
            enabled: true,
            cutoff_hz: 10.0,
            feed_db: 99.0,
        });
        assert_eq!((d.crossfeed_cutoff_hz, d.crossfeed_feed_db), (300.0, 15.0));
    }

    /// Faz 33: `dsp.chain` entry by entry (unknown names kept and reported,
    /// others dropped), the convolver keys through the ranges, the presets entry by
    /// entry.
    #[test]
    fn dsp_chain_and_convolver_are_read_and_checked() {
        let r = from_text(
            "[dsp]\nchain = [\"convolver\", \"equalizer\"]\nconvolver_enabled = true\n\
             convolver_file = 'C:\\IR\\room.wav'\nconvolver_normalize = false\n\
             convolver_gain_db = -3\nconvolver_mix = 65\nconvolver_align = true\n\
             [[dsp.chain_presets]]\nname = \"Room\"\nchain = [\"convolver\"]\nenabled = [\"convolver\"]\n",
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let d = &r.settings.dsp;
        assert_eq!(d.effects(), [Effect::Convolver, Effect::Equalizer]);
        let c = d.convolver(None);
        assert!(c.enabled && !c.normalize && c.align);
        assert_eq!((c.gain_db, c.mix), (-3.0, 0.65));
        assert_eq!(d.convolver_file, r"C:\IR\room.wav");
        assert_eq!(d.chain_presets.len(), 1);
        assert!(
            d.shapes_sound(),
            "the convolver with a file shapes the sound"
        );

        // Entry by entry: text only, each effect once, unknown names kept.
        let r = from_text(
            "[dsp]\nchain = [\"equalizer\", 3, \"\", \"equalizer\", \"vst3:Later\", \"crossfeed\"]\n\
             convolver_gain_db = 40\nconvolver_mix = 150\n",
        );
        let d = &r.settings.dsp;
        assert_eq!(d.chain, ["equalizer", "vst3:Later", "crossfeed"]);
        assert_eq!(d.effects(), [Effect::Equalizer, Effect::Crossfeed]);
        assert!(has_warning(&r, "dsp.chain: entry 2 ", "ignored"));
        assert!(has_warning(&r, "dsp.chain: entry 3 ", "ignored"));
        assert!(has_warning(&r, "dsp.chain: \"equalizer\"", "twice"));
        assert!(has_warning(
            &r,
            "dsp.chain: unknown effect \"vst3:Later\"",
            "kept"
        ));
        assert!(has_warning(&r, "dsp.convolver_gain_db clamped to 12", ""));
        assert!(has_warning(&r, "dsp.convolver_mix clamped to 100", ""));
        assert_eq!(texts(&r).len(), 6, "{:?}", texts(&r));
        let r = from_text("[dsp]\nconvolver_mix = -5\nchain = \"equalizer\"\n");
        assert_eq!(r.settings.dsp.convolver_mix, 0);
        assert_eq!(r.settings.dsp.chain, DspSettings::default().chain);
        assert!(has_warning(&r, "dsp.chain", "expected a list"));
        // An empty chain is a choice of its own.
        let r = from_text("[dsp]\nchain = []\n");
        assert!(r.settings.dsp.effects().is_empty() && r.warnings.is_empty());

        // Presets: tables with a name, unknown keys and bad entries dropped.
        let r = from_text(
            "[dsp]\nchain_presets = [\n\
             { name = \" A \", chain = [\"crossfeed\", 1, \"crossfeed\"], enabled = [\"crossfeed\"], extra = 1 },\n\
             'x',\n{ chain = [\"equalizer\"] },\n{ name = \"B\", enabled = \"crossfeed\" },\n\
             { name = \"a\" },\n{ name = \"C\" }]\n",
        );
        let p = &r.settings.dsp.chain_presets;
        assert_eq!(p.len(), 2, "{p:?}");
        assert_eq!(
            p[0],
            ChainPreset {
                name: "A".into(),
                chain: vec!["crossfeed".into()],
                enabled: vec!["crossfeed".into()],
            }
        );
        assert_eq!(p[1].name, "C");
        assert!(has_warning(
            &r,
            "unknown setting dsp.chain_presets[0].extra",
            ""
        ));
        for n in [2, 3, 4] {
            assert!(
                has_warning(&r, &format!("dsp.chain_presets: entry {n} "), "ignored"),
                "{n}: {:?}",
                texts(&r)
            );
        }
        assert!(has_warning(
            &r,
            "dsp.chain_presets: another preset is named \"a\"",
            ""
        ));
    }

    /// Faz 48: click and hum removal read, clamped and checked; written back the
    /// same; the chain names `declick` and `dehum`.
    #[test]
    fn restoration_settings_are_read_and_checked() {
        let r = from_text(
            "[dsp]\nchain = [\"declick\", \"dehum\", \"equalizer\"]\ndeclick_enabled = true\n\
             declick_sensitivity = 80\ndeclick_crackle = true\ndeclick_clicks_only = true\n\
             dehum_enabled = true\ndehum_mains = \"60\"\ndehum_harmonics = 8\ndehum_q = 45.5\n\
             dehum_rumble = false\ndehum_rumble_hz = 15\n",
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let d = &r.settings.dsp;
        assert_eq!(
            d.effects(),
            [Effect::DeClick, Effect::DeHum, Effect::Equalizer]
        );
        assert_eq!(
            d.declick(),
            DeclickSettings {
                enabled: true,
                sensitivity: 80,
                crackle: true,
                clicks_only: true,
            }
        );
        assert_eq!(
            d.dehum(),
            DehumSettings {
                enabled: true,
                mains: Mains::Hz60,
                harmonics: 8,
                q: 45.5,
                rumble: false,
                rumble_hz: 15.0,
            }
        );
        assert!(d.is_on(Effect::DeClick) && d.is_on(Effect::DeHum));
        assert!(d.shapes_sound());
        // Round trip.
        let text = toml::to_string(&r.settings).expect("serialize");
        let again = from_text(&text);
        assert!(again.warnings.is_empty(), "{:?}", again.warnings);
        assert_eq!(again.settings.dsp, *d);
        assert!(text.contains("dehum_mains = \"60\""), "{text}");

        // Out of range: clamped with a warning; a bad mains value: the default.
        let r = from_text(
            "[dsp]\ndeclick_sensitivity = 250\ndehum_harmonics = 0\ndehum_q = 400\n\
             dehum_rumble_hz = 2\ndehum_mains = \"55\"\ndeclick_crackle = \"yes\"\n",
        );
        let d = &r.settings.dsp;
        assert_eq!(d.declick_sensitivity, 100);
        assert_eq!(d.dehum_harmonics, 1);
        assert_eq!(d.dehum_q, 100.0);
        assert_eq!(d.dehum_rumble_hz, 10.0);
        assert_eq!(d.dehum_mains, Mains::Auto);
        assert!(!d.declick_crackle);
        assert!(has_warning(
            &r,
            "dsp.declick_sensitivity clamped to 100",
            ""
        ));
        assert!(has_warning(&r, "dsp.dehum_harmonics clamped to 1", ""));
        assert!(has_warning(&r, "dsp.dehum_q clamped to 100", ""));
        assert!(has_warning(&r, "dsp.dehum_rumble_hz clamped to 10", ""));
        assert!(
            texts(&r).iter().any(|w| w.contains("dsp.dehum_mains")),
            "{:?}",
            texts(&r)
        );
        assert!(
            texts(&r).iter().any(|w| w.contains("dsp.declick_crackle")),
            "{:?}",
            texts(&r)
        );
        assert_eq!(texts(&r).len(), 6, "{:?}", texts(&r));

        // Off by default and not in the default chain: nothing shapes the sound.
        let d = DspSettings::default();
        assert!(!d.declick_enabled && !d.dehum_enabled);
        assert!(!d.effects().contains(&Effect::DeClick));
        assert!(!d.effects().contains(&Effect::DeHum));
        assert!(!d.shapes_sound());
        // Switched on but out of the chain: not heard.
        let mut d = DspSettings {
            declick_enabled: true,
            dehum_enabled: true,
            ..DspSettings::default()
        };
        assert!(!d.is_on(Effect::DeClick) && !d.shapes_sound());
        // Switching on from the window puts each at the front of the chain.
        d.switch(Effect::DeHum, true);
        d.switch(Effect::DeClick, true);
        assert_eq!(
            d.effects(),
            [
                Effect::DeClick,
                Effect::DeHum,
                Effect::Equalizer,
                Effect::ParametricEq,
                Effect::Crossfeed
            ]
        );
        assert!(d.shapes_sound());
        // A chain preset keeps the order and the switches only.
        d.declick_sensitivity = 90;
        assert!(d.save_chain_preset("Vinyl"));
        let p = d.chain_preset("vinyl").expect("preset");
        assert!(
            p.enabled.contains(&"declick".to_owned()) && p.enabled.contains(&"dehum".to_owned())
        );
        assert_eq!(p.chain[..2], ["declick".to_owned(), "dehum".to_owned()]);
        // set_* clamp.
        let mut d = DspSettings::default();
        d.set_declick(&DeclickSettings {
            sensitivity: 500,
            ..DeclickSettings::default()
        });
        d.set_dehum(&DehumSettings {
            q: f32::NAN,
            harmonics: 99,
            ..DehumSettings::default()
        });
        assert_eq!(d.declick_sensitivity, 100);
        assert_eq!((d.dehum_q, d.dehum_harmonics), (30.0, 10));
    }

    #[test]
    fn chain_helpers_keep_unknown_names_and_presets_switch_effects() {
        let mut d = DspSettings {
            chain: vec!["crossfeed".into(), "vst3:Later".into()],
            ..DspSettings::default()
        };
        // Switching an effect on from its own window puts it back into the chain.
        d.switch(Effect::Equalizer, true);
        assert_eq!(d.chain, ["equalizer", "crossfeed", "vst3:Later"]);
        assert!(d.eq_enabled);
        d.switch(Effect::Crossfeed, false);
        assert_eq!(d.effects(), [Effect::Equalizer, Effect::Crossfeed]);
        d.set_effects(&[Effect::Convolver, Effect::Equalizer]);
        assert_eq!(d.chain, ["convolver", "equalizer", "vst3:Later"]);
        // Out of the chain, a switched-on effect does not shape the sound.
        d.set_effects(&[Effect::Convolver]);
        assert!(!d.shapes_sound());
        d.convolver_enabled = true;
        assert!(!d.shapes_sound(), "no impulse response file");
        d.convolver_file = "ir.wav".into();
        assert!(d.shapes_sound());
        d.convolver_mix = 0;
        assert!(!d.shapes_sound(), "no wet signal");

        // Presets: save, replace (case ignored), load, delete.
        let mut d = DspSettings::default();
        assert!(!d.save_chain_preset("  "));
        d.crossfeed_enabled = true;
        assert!(d.save_chain_preset("Phones"));
        d.set_effects(&[Effect::Convolver]);
        d.convolver_enabled = true;
        d.crossfeed_enabled = false;
        assert!(d.save_chain_preset("Room"));
        assert!(d.save_chain_preset("room"));
        assert_eq!(d.chain_presets.len(), 2);
        assert!(d.load_chain_preset("PHONES"));
        assert_eq!(d.effects(), chain::DEFAULT_CHAIN);
        assert!(d.crossfeed_enabled && !d.convolver_enabled && !d.eq_enabled);
        assert!(d.load_chain_preset("Room"));
        assert_eq!(d.effects(), [Effect::Convolver]);
        assert!(d.convolver_enabled && !d.crossfeed_enabled);
        assert!(!d.load_chain_preset("Nope"));
        assert!(d.delete_chain_preset("ROOM"));
        assert!(!d.delete_chain_preset("Room"));
        assert_eq!(d.chain_presets.len(), 1);
    }

    #[test]
    fn readme_schema_copy_is_verbatim() {
        let readme = include_str!("../../README.md").replace("\r\n", "\n");
        assert!(readme.contains(&format!("```toml\n{README_SCHEMA}```\n")));
    }

    #[test]
    fn schema_sections_in_order() {
        let text = toml::to_string(&Settings::default()).expect("serialize");
        let mut last = 0;
        for section in SECTIONS {
            let at = text
                .find(&format!("[{section}]\n"))
                .unwrap_or_else(|| panic!("[{section}] missing"));
            assert!(at >= last, "[{section}] out of order");
            last = at;
        }
        let schema = schema();
        assert_eq!(schema.len(), SECTIONS.len());
        for (section, key, _) in RANGES {
            assert!(schema[section].get(key).is_some(), "{section}.{key}");
        }
    }

    #[test]
    fn save_writes_every_key_and_round_trips() {
        let dir = TempDir::new("settings-round-trip");
        let path = dir.path("config.toml");
        let s = Settings {
            general: GeneralSettings {
                language: Language::Tr,
                layout: Layout::Advanced,
                theme: Theme::Dark,
                minimize_to_tray: true,
                close_to_tray: true,
                check_updates: false,
                render: Render::Software,
            },
            display: DisplaySettings {
                group_format: "%artist% – \"%album%\"".to_owned(),
                cursor_follows_playback: false,
                lyrics_font: LyricsFont::Large,
                lyrics_align: LyricsAlign::Center,
                tree_view: TreeView::GenreArtistAlbum,
                vis_refresh_hz: VisRefresh::Hz60,
                window_title: "%title% [(%artist%)] \u{2014} Lorem".to_owned(),
                status_bar: "%codec% | %playback_time%[ / %length%]".to_owned(),
                status_bar_right: "%playlist_name%: %playlist_count%".to_owned(),
                tray_tooltip: "%title%{if paused} %paused%{end}".to_owned(),
                mini_player_title: "{title:upper}".to_owned(),
                mini_player_info: "'quoted' \"text\" %album%".to_owned(),
                key_notation: KeyNotation::Camelot,
            },
            playback: PlaybackSettings {
                order: PlaybackOrder::RepeatTrack,
                volume_db: -12.5,
                replaygain: ReplayGainMode::Album,
                rg_preamp_db: 3.5,
                rg_preamp_untagged_db: -6.1,
                rg_prevent_clipping: false,
                rg_true_peak_tags: true,
                crossfade_s: 2.5,
                crossfade_same_album: true,
                fade_ms: 300,
                speed: 1.25,
                resume: false,
                stop_on_error: true,
                intro_scan_s: IntroScan::S5,
                keep_display_awake: true,
            },
            output: OutputSettings {
                device: "{0.0.0.00000000}.{9a2c-41}".to_owned(),
                exclusive: true,
                buffer_ms: 250,
                dsd_output: DsdMode::Dop,
                asio_channel_offset: 4,
                asio_mono: true,
            },
            dsp: DspSettings {
                eq_enabled: true,
                eq_preset: "Bass boost".to_owned(),
                eq_bands_db: [7.0, 6.0, 4.5, 2.5, 1.0, 0.0, 0.0, 0.1, -0.3, -12.0],
                eq_preamp_db: -4.0,
                peq_enabled: true,
                peq_preamp_db: -6.4,
                peq_bands: vec![
                    Band::new(BandKind::LowShelf, 105.0, 6.5, 0.7),
                    Band {
                        enabled: false,
                        ..Band::new(BandKind::Peak, 2950.0, -3.1, 2.25)
                    },
                ],
                peq_profile: "Sennheiser HD 650 (oratory1990) — ölçüm".to_owned(),
                crossfeed_enabled: true,
                crossfeed_cutoff_hz: 650.0,
                crossfeed_feed_db: 9.5,
                chain: vec!["convolver".into(), "crossfeed".into(), "equalizer".into()],
                convolver_enabled: true,
                convolver_file: r"C:\IR\Oda ölçümü.wav".to_owned(),
                convolver_normalize: false,
                convolver_gain_db: -4.5,
                convolver_mix: 65,
                convolver_align: true,
                declick_enabled: true,
                declick_sensitivity: 72,
                declick_crackle: true,
                declick_clicks_only: true,
                dehum_enabled: true,
                dehum_mains: Mains::Hz50,
                dehum_harmonics: 9,
                dehum_q: 42.5,
                dehum_rumble: false,
                dehum_rumble_hz: 25.0,
                vst3_folders: vec![r"D:\Eklentiler\VST3".to_owned()],
                vst3_system_folder: false,
                vst3_off: vec!["vst3:0123456789ABCDEF0011223344556677".into()],
                chain_presets: vec![
                    ChainPreset {
                        name: "Oda".to_owned(),
                        chain: vec!["convolver".into(), "equalizer".into()],
                        enabled: vec!["convolver".into()],
                    },
                    ChainPreset {
                        name: "Kulaklık".to_owned(),
                        chain: vec!["parametric_eq".into(), "crossfeed".into()],
                        enabled: Vec::new(),
                    },
                ],
            },
            library: LibrarySettings {
                folders: vec![r"C:\Music".to_owned(), r"D:\Müzik\Arşiv".to_owned()],
                watch: false,
            },
            tagging: TaggingSettings {
                when_unwritable: WhenUnwritable::Never,
                quick: crate::app::quick_tags::demo(),
            },
            lyrics: LyricsSettings {
                lrclib: false,
                global_folder: r"C:\Lyrics".to_owned(),
                prefetch_next: false,
            },
            art: ArtSettings {
                online: false,
                cache_mb: 0,
            },
            cd: CdSettings {
                read_offset: -30,
                drive_offsets: vec!["PLEXTOR DVDR PX-716A=+30".into(), "E:=+6".into()],
                secure: false,
                passes: 3,
                max_rereads: 20,
                c2: true,
                format: "wavpack".into(),
                quality: 2,
                naming: r"%artist%\%title%".into(),
                folder: r"D:\Rips".into(),
                write_log: false,
                accuraterip: false,
                musicbrainz: false,
            },
            lastfm: LastFmSettings {
                enabled: true,
                api_key: "key".to_owned(),
                api_secret: "secret".to_owned(),
                session_key: "session".to_owned(),
            },
            listenbrainz: ListenBrainzSettings {
                enabled: true,
                token: "token".to_owned(),
            },
            discord: DiscordSettings {
                enabled: true,
                client_id: "1234".to_owned(),
            },
            shortcuts: Shortcuts {
                keys: BTreeMap::from([
                    ("Ctrl+O".to_owned(), "file.open".to_owned()),
                    ("Shift+Del".to_owned(), String::new()),
                ]),
                global: vec!["Ctrl+Alt+P:playback.playpause".to_owned()],
            },
            plugins: demo_plugins(),
            toolbar: ToolbarSettings {
                items: Some(vec!["play_pause".into(), "spacer".into(), "mute".into()]),
                icon_size: IconSize::Large,
                labels: true,
            },
            menus: MenuSettings {
                hidden: vec!["file.exit".into(), "row.convert".into()],
            },
            appearance: AppearanceSettings {
                font_family: "Calibri".into(),
                font_scale: 115,
                playlist_font_size: 11,
                dark: [("accent".to_owned(), "#FFB74D".to_owned())].into(),
                ..AppearanceSettings::default()
            },
        };

        s.save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.starts_with("# "), "header comment");
        assert!(!dir.path("config.toml.tmp").exists());
        let written: Table = toml::from_str(&text).expect("saved file is TOML");
        for (section, keys) in schema() {
            let Value::Table(keys) = keys else {
                panic!("[{section}] is a table");
            };
            for key in keys.keys() {
                assert!(written[&section].get(key).is_some(), "{section}.{key}");
            }
        }
        // f32 values keep their short form.
        for line in [
            "volume_db = -12.5",
            "rg_preamp_untagged_db = -6.1",
            "eq_bands_db = [7.0, 6.0, 4.5, 2.5, 1.0, 0.0, 0.0, 0.1, -0.3, -12.0]",
            "peq_preamp_db = -6.4",
            "crossfeed_cutoff_hz = 650.0",
            "convolver_gain_db = -4.5",
            "chain = [\"convolver\", \"crossfeed\", \"equalizer\"]",
            "[[dsp.chain_presets]]\nname = \"Oda\"\nchain = [\"convolver\", \"equalizer\"]\nenabled = [\"convolver\"]\n",
            "[[dsp.peq_bands]]\nenabled = true\nkind = \"low_shelf\"\nfreq_hz = 105.0\ngain_db = 6.5\nq = 0.7\n",
            "kind = \"peak\"\nfreq_hz = 2950.0\ngain_db = -3.1\nq = 2.25\n",
            "\"Ctrl+O\" = \"file.open\"",
            "global = [\"Ctrl+Alt+P:playback.playpause\"]",
            "[toolbar]\nitems = [\"play_pause\", \"spacer\", \"mute\"]\nicon_size = \"large\"\nlabels = true\n",
            "[menus]\nhidden = [\"file.exit\", \"row.convert\"]\n",
            "[appearance]\nfont_family = \"Calibri\"\nfont_scale = 115\nplaylist_font_size = 11\n",
            "[appearance.dark]\naccent = \"#FFB74D\"\n",
        ] {
            assert!(text.contains(line), "{line:?} in\n{text}");
        }
        // Only what differs from the defaults (Faz 42).
        assert!(!text.contains("lyrics_font_family"), "{text}");
        assert!(!text.contains("[appearance.light]"), "{text}");

        let r = Settings::load(&path);
        assert_eq!(r.settings, s);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!r.needs_write);

        // The defaults survive a round trip too, `volume_db = -2.9` included.
        Settings::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("volume_db = -2.9\n"), "{text}");
        assert!(text.contains("[shortcuts]\nglobal = []"), "{text}");
        // Faz 41: `[toolbar]` and `[menus]` without keys; Faz 42: `[appearance]`.
        assert!(
            text.ends_with("\n[plugins]\n\n[toolbar]\n\n[menus]\n\n[appearance]\n"),
            "{text}"
        );
        let r = Settings::load(&path);
        assert_eq!(r.settings, Settings::default());
        assert!(r.warnings.is_empty() && !r.needs_write);
    }

    /// Faz 41: `[toolbar]` keeps the known items (case aside), drops unknown
    /// ids, repeats of single-use items and bad values with a warning each;
    /// the default list is not kept.
    #[test]
    fn toolbar_settings_are_checked() {
        let r = from_text(
            "[toolbar]\nitems = [\"Play\", \"separator\", \"bogus\", 7, \"play\", \
             \"separator\", \"mute\"]\nicon_size = \"huge\"\nlabels = \"yes\"\n",
        );
        let t = &r.settings.toolbar;
        assert_eq!(
            t.items.as_deref(),
            Some(&["Play", "separator", "separator", "mute"].map(String::from)[..])
        );
        assert_eq!(t.icon_size, IconSize::Small);
        assert!(!t.labels);
        let w = texts(&r);
        assert_eq!(w.len(), 5, "{w:?}");
        assert!(has_warning(&r, "toolbar.items", "bogus"), "{w:?}");
        assert!(has_warning(&r, "", "toolbar.items[3]"), "{w:?}");
        assert!(has_warning(&r, "", "toolbar.icon_size"), "{w:?}");
        assert!(has_warning(&r, "", "toolbar.labels"), "{w:?}");
        let cfg = crate::ui::tools::ToolbarConfig::from_settings(t);
        use crate::ui::tools::Tool;
        assert_eq!(
            cfg.items,
            [Tool::Play, Tool::Separator, Tool::Separator, Tool::Mute]
        );
        // The default list, written out by hand: not kept.
        let ids: Vec<String> = crate::ui::tools::DEFAULT_ITEMS
            .iter()
            .map(|t| format!("\"{}\"", t.id()))
            .collect();
        let r = from_text(&format!(
            "[toolbar]\nitems = [{}]\nicon_size = \"large\"\n",
            ids.join(", ")
        ));
        assert!(r.warnings.is_empty(), "{:?}", texts(&r));
        assert_eq!(r.settings.toolbar.items, None);
        assert_eq!(r.settings.toolbar.icon_size, IconSize::Large);
        // Not a list.
        let r = from_text("[toolbar]\nitems = \"play\"\n");
        assert_eq!(r.settings.toolbar, ToolbarSettings::default());
        assert_eq!(r.warnings.len(), 1, "{:?}", texts(&r));
        // An empty toolbar is allowed.
        let r = from_text("[toolbar]\nitems = []\n");
        assert!(r.warnings.is_empty());
        assert_eq!(r.settings.toolbar.items, Some(Vec::new()));
    }

    /// Faz 41: `[menus] hidden` drops unknown ids, protected items and
    /// repeats; a menu keeps its last item; ids are spelled as listed.
    #[test]
    fn hidden_menu_items_are_checked() {
        let r = from_text(
            "[menus]\nhidden = [\"File.Exit\", \"file.exit\", \"file.preferences\", \
             \"nope\", \"help.check_updates\", \"help.about\", \"view.toolbar\"]\n",
        );
        let w = texts(&r);
        assert_eq!(
            r.settings.menus.hidden,
            ["file.exit", "help.check_updates"],
            "{w:?}"
        );
        assert_eq!(w.len(), 5, "{w:?}");
        assert!(has_warning(&r, "", "nope"), "{w:?}");
        assert!(has_warning(&r, "", "file.preferences"), "{w:?}");
        assert!(has_warning(&r, "", "view.toolbar"), "{w:?}");
        assert!(has_warning(&r, "", "help.about"), "{w:?}");
        let r = from_text("[menus]\nhidden = \"file.exit\"\n");
        assert!(r.settings.menus.hidden.is_empty());
        assert_eq!(r.warnings.len(), 1);
        let r = from_text("[menus]\nhidden = [\"row.convert\", \"edit.undo\"]\n");
        assert!(r.warnings.is_empty(), "{:?}", texts(&r));
        assert_eq!(r.settings.menus.hidden, ["row.convert", "edit.undo"]);
    }

    /// One entry of each plugin list, with an unknown spelling in each
    /// spelled field.
    fn demo_plugins() -> crate::plugins::PluginsConfig {
        use crate::plugins::{
            CommandConfig, CommandMode, ConsoleMode, HookConfig, PluginsConfig, ProcessConfig,
            ShowIn,
        };
        PluginsConfig {
            command: vec![
                CommandConfig {
                    name: "Open in tag editor".to_owned(),
                    program: r"C:\Tools\tageditor.exe".to_owned(),
                    args: vec!["--batch".to_owned()],
                    track_args: vec!["%path%".to_owned()],
                    mode: CommandMode::All,
                    working_dir: Some("%folder%".to_owned()),
                    console: ConsoleMode::Visible,
                    show_in: vec![ShowIn::Row, ShowIn::Playback],
                    enabled: true,
                },
                CommandConfig {
                    name: "Every".to_owned(),
                    program: "x.exe".to_owned(),
                    mode: CommandMode::Other("every".to_owned()),
                    console: ConsoleMode::Other("Fullscreen".to_owned()),
                    show_in: vec![ShowIn::Other("toolbar".to_owned())],
                    enabled: false,
                    ..CommandConfig::default()
                },
            ],
            hook: vec![HookConfig {
                event: "track_begun".to_owned(),
                program: "notify.exe".to_owned(),
                args: vec!["%title%".to_owned()],
                ..HookConfig::default()
            }],
            process: vec![ProcessConfig {
                name: "scrobbler".to_owned(),
                program: "python.exe".to_owned(),
                args: vec!["scrobbler.py".to_owned()],
                restart: false,
                ..ProcessConfig::default()
            }],
        }
    }

    #[test]
    fn plugins_section_round_trips() {
        let s = Settings {
            plugins: demo_plugins(),
            ..Settings::default()
        };
        let text = s.to_text().expect("text");
        for line in [
            "[[plugins.command]]",
            "[[plugins.hook]]",
            "[[plugins.process]]",
            "mode = \"every\"",
            "console = \"Fullscreen\"",
            "show_in = [\"toolbar\"]",
            "event = \"track_begun\"",
        ] {
            assert!(text.contains(line), "{line:?} in\n{text}");
        }
        // An unset working folder is left out rather than written empty.
        assert_eq!(text.matches("working_dir").count(), 1, "{text}");
        let r = Settings::parse_edited(text.as_bytes()).expect("valid");
        assert_eq!(r.settings, s);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!r.needs_write);
        // Hand-written lists after the saved defaults stay valid TOML.
        let text = format!(
            "{}\n[[plugins.command]]\nname = \"A\"\nprogram = \"a.exe\"\n",
            Settings::default().to_text().expect("text")
        );
        let r = Settings::parse_edited(text.as_bytes()).expect("valid");
        assert_eq!(r.settings.plugins.command.len(), 1);
        assert_eq!(r.settings.plugins.command[0].name, "A");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    #[test]
    fn plugin_entries_are_checked_key_by_key() {
        let r = from_text(
            r#"
[plugins]
extra = 1
hook = 5
process = [1, { name = "p", program = "p.exe", restart = "yes" }]

[[plugins.command]]
name = "A"
program = "a.exe"
enabled = "yes"
nmae = "typo"
mode = "every"

[[plugins.command]]
name = 7
program = "b.exe"
"#,
        );
        let p = &r.settings.plugins;
        assert_eq!(p.command.len(), 2, "one bad key costs only that key");
        assert_eq!(p.command[0].name, "A");
        assert!(p.command[0].enabled);
        assert_eq!(
            p.command[0].mode,
            crate::plugins::CommandMode::Other("every".to_owned())
        );
        assert_eq!(
            (p.command[1].name.as_str(), p.command[1].program.as_str()),
            ("", "b.exe")
        );
        assert!(p.hook.is_empty());
        assert_eq!(p.process.len(), 1);
        assert_eq!(p.process[0].name, "p");
        assert!(p.process[0].restart);
        let mut warnings = texts(&r);
        warnings.sort();
        assert_eq!(
            warnings,
            [
                "plugins.command[0].enabled: expected true or false; default used",
                "plugins.command[1].name: expected text; default used",
                "plugins.hook: expected a list; default used",
                "plugins.process[0]: invalid value ignored",
                "plugins.process[1].restart: expected true or false; default used",
                "unknown setting plugins.command[0].nmae ignored",
                "unknown setting plugins.extra ignored",
            ]
        );
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = TempDir::new("settings-missing");
        let r = Settings::load(&dir.path("config.toml"));
        assert_eq!(r, LoadResult::defaults(Vec::new(), true));
    }

    #[test]
    fn missing_keys_are_filled() {
        let r = from_text("[playback]\nvolume_db = -10\n\n[shortcuts]\n");
        let mut want = Settings::default();
        want.playback.volume_db = -10.0;
        assert_eq!(r.settings, want);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(r.needs_write);

        let r = from_text("");
        assert_eq!(r.settings, Settings::default());
        assert!(r.warnings.is_empty() && r.needs_write);

        // Complete but for one key.
        let full = README_SCHEMA.replace("watch = true\n", "");
        let r = from_text(&full);
        assert_eq!(r.settings, Settings::default());
        assert!(r.warnings.is_empty() && r.needs_write);
    }

    #[test]
    fn corrupt_file_is_backed_up() {
        let dir = TempDir::new("settings-corrupt");
        let path = dir.path("config.toml");
        let bak = dir.path("config.toml.bak");
        std::fs::write(&bak, "old backup").expect("write");
        std::fs::write(&path, "[general\nlanguage = ").expect("write");
        let r = Settings::load(&path);
        assert_eq!(r.settings, Settings::default());
        assert_eq!(
            texts(&r),
            ["config.toml was invalid; defaults restored (backup: config.toml.bak)"]
        );
        assert!(r.needs_write);
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_to_string(&bak).expect("read"),
            "[general\nlanguage = "
        );

        // Not UTF-8 counts as corrupt too.
        std::fs::write(&path, b"[general]\nlanguage = \"\xFF\"\n").expect("write");
        let r = Settings::load(&path);
        assert_eq!(r.warnings.len(), 1);
        assert!(r.needs_write && !path.exists() && bak.exists());

        // Saving afterwards gives a clean file.
        r.settings.save(&path).expect("save");
        let r = Settings::load(&path);
        assert!(r.warnings.is_empty() && !r.needs_write);
    }

    #[test]
    fn unreadable_file_is_left_alone() {
        let dir = TempDir::new("settings-unreadable");
        let path = dir.path("config.toml");
        std::fs::create_dir(&path).expect("a folder in place of the file");
        let r = Settings::load(&path);
        assert_eq!(r.settings, Settings::default());
        assert_eq!(r.warnings.len(), 1);
        assert!(texts(&r)[0].starts_with("config.toml could not be read"));
        assert!(!r.needs_write);
        assert!(path.is_dir() && !dir.path("config.toml.bak").exists());
    }

    /// Faz 39: `[cd]` numbers are clamped, an unknown format and drive offsets
    /// that do not parse are dropped, each with a warning.
    #[test]
    fn cd_settings_are_checked() {
        let r = from_text(
            "[cd]\nread_offset = 4000\npasses = 1\nmax_rereads = 99\nformat = 'mp4'\n\
             drive_offsets = ['PLEXTOR PX-716A=+30', 'nonsense', 'E:=+6']\n",
        );
        let cd = &r.settings.cd;
        assert_eq!((cd.read_offset, cd.passes, cd.max_rereads), (3000, 2, 50));
        assert_eq!(cd.format, "flac");
        assert_eq!(cd.drive_offsets, ["PLEXTOR PX-716A=+30", "E:=+6"]);
        for key in ["cd.read_offset", "cd.passes", "cd.max_rereads"] {
            assert!(
                has_warning(&r, key, " clamped to "),
                "{key}: {:?}",
                r.warnings
            );
        }
        assert!(has_warning(&r, "cd.format", "invalid value ignored"));
        assert!(has_warning(&r, "cd.drive_offsets", "\"nonsense\""));
        assert_eq!(r.warnings.len(), 5, "{:?}", r.warnings);
        assert_eq!(cd.offsets().for_drive('D', "plextor  px-716a"), 30);
        assert_eq!(cd.offsets().for_drive('E', "Other"), 6);
        assert_eq!(cd.offsets().for_drive('F', "Other"), 3000);
    }

    #[test]
    fn out_of_range_numbers_are_clamped() {
        let r = from_text(
            "[playback]\nvolume_db = -80\nrg_preamp_db = 20.5\nrg_preamp_untagged_db = -16\n\
             crossfade_s = 12\nfade_ms = -5\nspeed = 2.5\n\
             [output]\nbuffer_ms = 1000\n\
             [dsp]\neq_bands_db = [13, -13, 1.5, 0, 0, 0, 0, 0, 0, 0, 4, 5]\neq_preamp_db = -20.0\n\
             [art]\ncache_mb = -1\n",
        );
        let p = &r.settings.playback;
        assert_eq!(
            (p.volume_db, p.rg_preamp_db, p.rg_preamp_untagged_db),
            (-60.0, 15.0, -15.0)
        );
        assert_eq!((p.crossfade_s, p.fade_ms, p.speed), (10.0, 0, 2.0));
        assert_eq!(r.settings.output.buffer_ms, 500);
        assert_eq!(
            r.settings.dsp.eq_bands_db,
            [12.0, -12.0, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(r.settings.dsp.eq_preamp_db, -12.0);
        assert_eq!(r.settings.art.cache_mb, 0);
        for key in [
            "playback.volume_db",
            "playback.rg_preamp_db",
            "playback.rg_preamp_untagged_db",
            "playback.crossfade_s",
            "playback.fade_ms",
            "playback.speed",
            "output.buffer_ms",
            "dsp.eq_preamp_db",
            "art.cache_mb",
        ] {
            assert!(
                has_warning(&r, key, " clamped to "),
                "{key}: {:?}",
                r.warnings
            );
        }
        assert!(has_warning(
            &r,
            "playback.volume_db",
            "clamped to -60 (range -60 to 0)"
        ));
        assert!(has_warning(&r, "dsp.eq_bands_db", "clamped"));
        assert!(has_warning(
            &r,
            "dsp.eq_bands_db",
            "expected 10 values, got 12"
        ));
        assert_eq!(r.warnings.len(), 11, "{:?}", r.warnings);

        let r = from_text(
            "[playback]\nspeed = 0.1\nvolume_db = nan\nfade_ms = 200.4\n\
             [output]\nbuffer_ms = 10\n\
             [dsp]\neq_bands_db = [1, -2.5, 'x']\n",
        );
        let p = &r.settings.playback;
        assert_eq!((p.speed, p.volume_db, p.fade_ms), (0.5, -2.9, 200));
        assert_eq!(r.settings.output.buffer_ms, 50);
        assert_eq!(
            r.settings.dsp.eq_bands_db,
            [1.0, -2.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
        assert!(has_warning(
            &r,
            "playback.speed",
            "clamped to 0.5 (range 0.5 to 2)"
        ));
        assert!(has_warning(&r, "playback.volume_db", "not a number"));
        assert!(has_warning(&r, "output.buffer_ms", "clamped to 50"));
        assert!(has_warning(&r, "dsp.eq_bands_db", "not numbers"));
        assert!(has_warning(&r, "dsp.eq_bands_db", "got 3"));
        assert_eq!(r.warnings.len(), 5, "{:?}", r.warnings);
    }

    #[test]
    fn unknown_enum_values_fall_back() {
        let r = from_text(
            "[general]\ntheme = \"blue\"\nlanguage = \" TR \"\nlayout = \"Advanced\"\n\
             [display]\nlyrics_align = \"center\"\ntree_view = \"year\"\n\
             [playback]\norder = \"random\"\nreplaygain = \"off\"\n",
        );
        let s = &r.settings;
        assert_eq!(s.general.theme, Theme::System);
        assert_eq!(s.general.language, Language::Tr);
        assert_eq!(s.general.layout, Layout::Advanced);
        assert_eq!(s.display.lyrics_align, LyricsAlign::Center);
        assert_eq!(s.display.tree_view, TreeView::ArtistAlbum);
        assert_eq!(s.playback.order, PlaybackOrder::Default);
        assert_eq!(s.playback.replaygain, ReplayGainMode::Off);
        let mut warnings = texts(&r);
        warnings.sort();
        assert_eq!(
            warnings,
            [
                "display.tree_view: unknown value \"year\"; default used",
                "general.theme: unknown value \"blue\"; default used",
                "playback.order: unknown value \"random\"; default used",
            ]
        );
    }

    #[test]
    fn wrong_types_fall_back() {
        let r = from_text(
            "[general]\ncheck_updates = \"yes\"\n\
             [playback]\nvolume_db = \"loud\"\nfade_ms = 200.0\n\
             [output]\ndevice = 5\n\
             [library]\nfolders = 'C:\\Music'\n\
             [dsp]\neq_bands_db = 3\n",
        );
        let s = &r.settings;
        let d = Settings::default();
        assert_eq!(s.general.check_updates, d.general.check_updates);
        assert_eq!(s.playback.volume_db, d.playback.volume_db);
        assert_eq!(s.playback.fade_ms, 200);
        assert_eq!(s.output.device, "default");
        assert!(s.library.folders.is_empty());
        assert_eq!(s.dsp.eq_bands_db, d.dsp.eq_bands_db);
        assert!(has_warning(
            &r,
            "general.check_updates",
            "expected true or false"
        ));
        assert!(has_warning(&r, "playback.volume_db", "expected a number"));
        assert!(has_warning(&r, "output.device", "expected text"));
        assert!(has_warning(&r, "library.folders", "expected a list"));
        assert!(has_warning(&r, "dsp.eq_bands_db", "expected a list"));
        assert_eq!(r.warnings.len(), 5, "{:?}", r.warnings);

        let r = from_text("general = 5\n[library]\nfolders = [1]\n");
        assert_eq!(r.settings, Settings::default());
        assert!(has_warning(&r, "[general]", "not a table"));
        assert!(has_warning(&r, "library.folders", "invalid value"));
        assert!(r.needs_write);
    }

    #[test]
    fn warnings_are_worded_when_shown() {
        // Read before the interface language is known; the text follows the
        // language of the moment it is shown (§18). Keys and values stay.
        let r = from_text("[general]\ntheme = \"blue\"\n[bogus]\nx = 1\n[playback]\nspeed = 9\n");
        let mut tr: Vec<String> = r.warnings.iter().map(|w| w.text_in(Lang::Tr)).collect();
        let en: Vec<String> = r.warnings.iter().map(|w| w.text_in(Lang::En)).collect();
        assert_eq!(en, texts(&r));
        tr.sort();
        assert_eq!(
            tr,
            [
                "bilinmeyen [bogus] bölümü yok sayıldı",
                "general.theme: bilinmeyen değer \"blue\"; varsayılan değer kullanıldı",
                "playback.speed 2 değerine sınırlandı (0.5 ile 2 arası)",
            ]
        );
        assert_eq!(String::from(r.warnings[0].clone()), en[0]);
        let e = Warning::new(
            "config_load.bands_count",
            &[("expected", &limits::EQ_BANDS), ("got", &3)],
        );
        assert_eq!(
            e.text_in(Lang::Tr),
            "dsp.eq_bands_db: 10 değer bekleniyordu, 3 değer var"
        );
        assert_eq!(e.to_string(), "dsp.eq_bands_db: expected 10 values, got 3");
    }

    #[test]
    fn warning_keys_exist() {
        // `Warning::new` takes its key as a plain literal, which the i18n key
        // test does not see.
        let src = include_str!("settings.rs");
        let mut n = 0;
        for part in src.split("\"config_load.").skip(1) {
            let Some(name) = part.split('"').next() else {
                continue;
            };
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                continue;
            }
            let key = format!("config_load.{name}");
            let key: &'static str = Box::leak(key.into_boxed_str());
            for lang in [Lang::En, Lang::Tr] {
                assert_ne!(i18n::text_in(lang, key), key, "{key} missing ({lang:?})");
            }
            n += 1;
        }
        assert!(n >= 20, "{n} keys");
    }

    #[test]
    fn unknown_keys_and_sections_are_reported() {
        let r = from_text("volume = 3\n[general]\nthemes = \"dark\"\n[bogus]\nx = 1\n");
        assert_eq!(r.settings, Settings::default());
        let mut warnings = texts(&r);
        warnings.sort();
        assert_eq!(
            warnings,
            [
                "unknown section [bogus] ignored",
                "unknown setting general.themes ignored",
                "unknown setting volume ignored",
            ]
        );
    }

    #[test]
    fn shortcuts_parse_and_round_trip() {
        let r = from_text(
            "[shortcuts]\n\"Ctrl+O\" = \"file.open\"\n\"Ctrl+Shift+:\" = \"view.lyrics\"\n\
             Delete = \"\"\nF5 = 5\n\
             global = [\"Ctrl+Alt+P:playback.playpause\", \"Ctrl+::playback.next\", \"broken\"]\n",
        );
        let sc = &r.settings.shortcuts;
        assert_eq!(sc.keys.len(), 3);
        assert_eq!(sc.keys["Ctrl+O"], "file.open");
        assert_eq!(sc.keys["Ctrl+Shift+:"], "view.lyrics");
        assert_eq!(sc.keys["Delete"], "");
        assert_eq!(
            sc.global_bindings().collect::<Vec<_>>(),
            [
                ("Ctrl+Alt+P", "playback.playpause"),
                ("Ctrl+:", "playback.next")
            ]
        );
        assert_eq!(sc.global.len(), 2);
        assert!(has_warning(&r, "shortcuts.F5", "invalid value ignored"));
        assert!(has_warning(&r, "shortcuts.global", "\"broken\""));
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);

        // toml 0.8 round trip, chords that need quoting included; a chord
        // named `global` cannot be stored and is skipped.
        let mut s = Settings {
            shortcuts: sc.clone(),
            ..Settings::default()
        };
        s.shortcuts
            .keys
            .insert("global".to_owned(), "skipped".to_owned());
        let text = toml::to_string(&s).expect("serialize");
        let back: Settings = toml::from_str(&text).expect("deserialize");
        s.shortcuts.keys.remove("global");
        assert_eq!(back, s);

        // `global` must hold a list.
        let r = from_text("[shortcuts]\nglobal = \"Ctrl+P:x\"\n");
        assert!(r.settings.shortcuts.global.is_empty());
        assert!(has_warning(&r, "shortcuts.global", "expected a list"));
    }

    fn check_enum<T: Copy + PartialEq + fmt::Debug + fmt::Display>(
        all: &[T],
        keys: &[&str],
        as_str: fn(T) -> &'static str,
        parse: fn(&str) -> Option<T>,
    ) {
        assert_eq!(all.len(), keys.len());
        for (&v, &key) in all.iter().zip(keys) {
            assert_eq!(as_str(v), key);
            assert_eq!(v.to_string(), key);
            assert_eq!(parse(key), Some(v));
            assert_eq!(parse(&format!(" {} ", key.to_uppercase())), Some(v));
        }
        assert_eq!(parse("bogus"), None);
        assert_eq!(parse(""), None);
    }

    #[test]
    fn enum_spellings() {
        check_enum(
            Language::ALL,
            Language::KEYS,
            Language::as_str,
            Language::parse,
        );
        check_enum(Layout::ALL, Layout::KEYS, Layout::as_str, Layout::parse);
        check_enum(Theme::ALL, Theme::KEYS, Theme::as_str, Theme::parse);
        check_enum(Render::ALL, Render::KEYS, Render::as_str, Render::parse);
        check_enum(
            LyricsFont::ALL,
            LyricsFont::KEYS,
            LyricsFont::as_str,
            LyricsFont::parse,
        );
        check_enum(
            LyricsAlign::ALL,
            LyricsAlign::KEYS,
            LyricsAlign::as_str,
            LyricsAlign::parse,
        );
        check_enum(
            TreeView::ALL,
            TreeView::KEYS,
            TreeView::as_str,
            TreeView::parse,
        );
        check_enum(
            PlaybackOrder::ALL,
            PlaybackOrder::KEYS,
            PlaybackOrder::as_str,
            PlaybackOrder::parse,
        );
        check_enum(
            ReplayGainMode::ALL,
            ReplayGainMode::KEYS,
            ReplayGainMode::as_str,
            ReplayGainMode::parse,
        );
        // README §8.1's four, then Faz 29's smart shuffle.
        assert_eq!(
            PlaybackOrder::KEYS,
            [
                "default",
                "repeat_playlist",
                "repeat_track",
                "shuffle",
                "smart_shuffle"
            ]
        );
        assert_eq!(
            TreeView::KEYS,
            ["artist_album", "genre_artist_album", "year_album", "folder"]
        );
    }

    #[test]
    fn output_device_id() {
        let mut o = OutputSettings::default();
        assert_eq!(o.device_id(), None);
        o.device = " Default ".to_owned();
        assert_eq!(o.device_id(), None);
        o.device = String::new();
        assert_eq!(o.device_id(), None);
        o.device = "{0.0.0.00000000}.{abc}".to_owned();
        assert_eq!(o.device_id(), Some("{0.0.0.00000000}.{abc}"));
    }

    #[test]
    fn edited_files_are_read_without_touching_them() {
        let mut s = Settings::default();
        s.general.theme = Theme::Dark;
        s.playback.volume_db = -7.5;
        s.dsp.eq_bands_db[3] = 4.5;
        let text = s.to_text().expect("text");
        assert!(text.starts_with(HEADER));
        // What `save` writes reads back unchanged, also with a BOM.
        let r = Settings::parse_edited(text.as_bytes()).expect("valid");
        assert_eq!(r.settings, s);
        assert!(r.warnings.is_empty() && !r.needs_write);
        let bom = format!("\u{feff}{text}");
        assert_eq!(
            Settings::parse_edited(bom.as_bytes())
                .expect("bom")
                .settings,
            s
        );
        // Lenient like `load`: a bad value falls back with a warning, a missing
        // key takes its default.
        let r = Settings::parse_edited(b"[general]\nlayout = \"custom\"\n").expect("valid TOML");
        assert_eq!(r.settings.general.layout, Layout::Custom);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let r = Settings::parse_edited(b"[general]\ntheme = \"purple\"\nlayout = \"advanced\"\n")
            .expect("valid TOML");
        assert_eq!(r.settings.general.theme, Theme::System);
        assert_eq!(r.settings.general.layout, Layout::Advanced);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.needs_write);
        // Not TOML / not UTF-8: an error naming the line, nothing else.
        let e = Settings::parse_edited(b"[general]\ntheme = \"dark\"\nlayout = \n").unwrap_err();
        assert!(e.starts_with("line 3: "), "{e}");
        assert!(!e.contains('\n'), "one line for the status bar: {e:?}");
        let e = Settings::parse_edited(b"\xFF\xFE[general]").unwrap_err();
        assert_eq!(e, "not UTF-8 text");
        // Multi-byte text before the error does not split a character.
        let e = Settings::parse_edited("# Müzik çalar ğüşıöç\n[[x".as_bytes()).unwrap_err();
        assert!(e.starts_with("line 2: "), "{e}");
    }
}
