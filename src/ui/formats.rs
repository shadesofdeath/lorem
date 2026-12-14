//! Format strings of the window chrome (Faz 36): the main window title, both
//! parts of the status bar, the tray icon tooltip and the mini player's two
//! lines, written in the pattern language of [`crate::playlist::titleformat`]
//! (`[display]` in `config.toml`, Preferences › Display › Formatting).
//!
//! A format applies while a track plays or is paused. Stopped, the texts are
//! fixed as before (§6.3): the title is "Lorem", the status bar says
//! "Stopped.", the tooltip is "Lorem" and the mini player shows the status bar's
//! texts. The right part of the status bar (the playlist summary) is formatted
//! in every state.
//!
//! The defaults reproduce the fixed texts of §6.3 exactly. They read the
//! playback fields of [`Fields`] (`%playback_time%`, `%length%`, `%paused%`,
//! `%chapter%`, `%speed%`, `%channel_mode%`, `%playlist_tracks%`, …), which are
//! translated where the old texts were, so one pattern serves every language. An
//! empty pattern, one longer than [`PATTERN_MAX`] and one the parser reports a
//! problem in are replaced by the default.

use crate::app::model::{Model, PlayStatus};
use crate::config::settings::DisplaySettings;
use crate::i18n::{self, Lang};
use crate::library::track::{format_duration, TrackInfo};
use crate::playlist::model::Playlist;
use crate::playlist::titleformat::{FieldSource, Format, Problem, ProblemKind};

/// The longest pattern kept (characters); the Preferences boxes take no more.
pub const PATTERN_MAX: usize = 1024;

/// Main window title: `Artist – Title — Lorem`, `(paused)` while paused; the
/// stream title for radio.
pub const DEFAULT_WINDOW_TITLE: &str = "[%artist% \u{2013} ]%title%[ %paused%] \u{2014} Lorem";
/// Left part of the status bar: `FLAC | 1411 kbps | 44100 Hz | stereo | 1:23 / 4:56`,
/// then the chapter, `(paused)` and a speed other than 1×.
pub const DEFAULT_STATUS_BAR: &str = "[%codec% | ][%bitrate% kbps | ][%samplerate% Hz | ]\
[%channel_mode% | ]%playback_time%[ / %length%][ | %chapter%][ %paused%][ | %speed%]";
/// Right part of the status bar: `46 tracks | 3:37:23` for the active playlist.
pub const DEFAULT_STATUS_BAR_RIGHT: &str = "[%playlist_tracks% | %playlist_length%]";
/// Tray icon tooltip: `Artist – Title` (the stream title for radio).
pub const DEFAULT_TRAY_TOOLTIP: &str = "[%artist% \u{2013} ]%title%";
/// Mini player, first line: the title (the stream title for radio).
pub const DEFAULT_MINI_TITLE: &str = "%title%";
/// Mini player, second line: `artist · album` (the album artist without an
/// artist), a stream's station under its stream title.
pub const DEFAULT_MINI_INFO: &str = "{if station}{if stream_title}%station%{end}\
{else}{if artist|album artist}{artist|album artist}[ \u{00B7} %album%]{else}%album%{end}{end}";

/// One of the formatted texts.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FormatKind {
    WindowTitle,
    StatusBar,
    StatusBarRight,
    TrayTooltip,
    MiniTitle,
    MiniInfo,
}

impl FormatKind {
    /// In the order of the Preferences page and of `[display]`.
    pub const ALL: [FormatKind; 6] = [
        FormatKind::WindowTitle,
        FormatKind::StatusBar,
        FormatKind::StatusBarRight,
        FormatKind::TrayTooltip,
        FormatKind::MiniTitle,
        FormatKind::MiniInfo,
    ];

    fn index(self) -> usize {
        match self {
            FormatKind::WindowTitle => 0,
            FormatKind::StatusBar => 1,
            FormatKind::StatusBarRight => 2,
            FormatKind::TrayTooltip => 3,
            FormatKind::MiniTitle => 4,
            FormatKind::MiniInfo => 5,
        }
    }

    /// The `[display]` key.
    pub fn key(self) -> &'static str {
        match self {
            FormatKind::WindowTitle => "window_title",
            FormatKind::StatusBar => "status_bar",
            FormatKind::StatusBarRight => "status_bar_right",
            FormatKind::TrayTooltip => "tray_tooltip",
            FormatKind::MiniTitle => "mini_player_title",
            FormatKind::MiniInfo => "mini_player_info",
        }
    }

    pub fn default_pattern(self) -> &'static str {
        match self {
            FormatKind::WindowTitle => DEFAULT_WINDOW_TITLE,
            FormatKind::StatusBar => DEFAULT_STATUS_BAR,
            FormatKind::StatusBarRight => DEFAULT_STATUS_BAR_RIGHT,
            FormatKind::TrayTooltip => DEFAULT_TRAY_TOOLTIP,
            FormatKind::MiniTitle => DEFAULT_MINI_TITLE,
            FormatKind::MiniInfo => DEFAULT_MINI_INFO,
        }
    }

    /// Locale key of the Preferences label.
    pub fn label_key(self) -> &'static str {
        match self {
            FormatKind::WindowTitle => "format_strings.window_title",
            FormatKind::StatusBar => "format_strings.status_bar",
            FormatKind::StatusBarRight => "format_strings.status_bar_right",
            FormatKind::TrayTooltip => "format_strings.tray_tooltip",
            FormatKind::MiniTitle => "format_strings.mini_title",
            FormatKind::MiniInfo => "format_strings.mini_info",
        }
    }

    /// The pattern `d` holds for this text.
    pub fn get(self, d: &DisplaySettings) -> &str {
        match self {
            FormatKind::WindowTitle => &d.window_title,
            FormatKind::StatusBar => &d.status_bar,
            FormatKind::StatusBarRight => &d.status_bar_right,
            FormatKind::TrayTooltip => &d.tray_tooltip,
            FormatKind::MiniTitle => &d.mini_player_title,
            FormatKind::MiniInfo => &d.mini_player_info,
        }
    }

    pub fn set(self, d: &mut DisplaySettings, pattern: &str) {
        let slot = match self {
            FormatKind::WindowTitle => &mut d.window_title,
            FormatKind::StatusBar => &mut d.status_bar,
            FormatKind::StatusBarRight => &mut d.status_bar_right,
            FormatKind::TrayTooltip => &mut d.tray_tooltip,
            FormatKind::MiniTitle => &mut d.mini_player_title,
            FormatKind::MiniInfo => &mut d.mini_player_info,
        };
        pattern.clone_into(slot);
    }
}

/// Why a pattern is not used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternError {
    /// More than [`PATTERN_MAX`] characters.
    TooLong,
    /// The first problem the parser reports.
    Syntax(Problem),
}

/// The compiled `pattern`: `Ok(None)` for an empty one (the default is used),
/// `Err` when it is too long or the parser reports a problem.
pub fn compile(pattern: &str) -> Result<Option<Format>, PatternError> {
    if pattern.trim().is_empty() {
        return Ok(None);
    }
    if pattern.chars().count() > PATTERN_MAX {
        return Err(PatternError::TooLong);
    }
    let (format, problems) = Format::parse_checked(pattern);
    match problems.into_iter().next() {
        Some(p) => Err(PatternError::Syntax(p)),
        None => Ok(Some(format)),
    }
}

/// What is wrong with a pattern, in `lang` (Preferences shows it under the
/// box; the page says that the default is used then).
pub fn error_text_in(lang: Lang, e: &PatternError) -> String {
    match e {
        PatternError::TooLong => i18n::format(
            i18n::text_in(lang, "format_strings.too_long"),
            &[("max", &PATTERN_MAX)],
        ),
        PatternError::Syntax(p) => match &p.kind {
            ProblemKind::UnclosedBrace => {
                i18n::text_in(lang, "format_strings.unclosed_brace").to_string()
            }
            ProblemKind::BadExpression => {
                i18n::text_in(lang, "format_strings.bad_expression").to_string()
            }
            ProblemKind::UnknownFilter(name) => i18n::format(
                i18n::text_in(lang, "format_strings.unknown_filter"),
                &[("name", name)],
            ),
            ProblemKind::StrayKeyword => {
                i18n::text_in(lang, "format_strings.stray_keyword").to_string()
            }
            ProblemKind::UnclosedIf => {
                i18n::text_in(lang, "format_strings.unclosed_if").to_string()
            }
            ProblemKind::UnbalancedBracket => {
                i18n::text_in(lang, "format_strings.unbalanced_bracket").to_string()
            }
        },
    }
}

/// Fields whose value changes while a track plays: a text using one is
/// refreshed with the elapsed time (at most once a second, §5.3).
const LIVE_FIELDS: &[&str] = &[
    "playback_time",
    "playbacktime",
    "elapsed",
    "playback_time_remaining",
    "remaining",
    "chapter",
];

/// The playlist summary fields: a right status part made of these only is
/// cached by the status bar while the playlist is unchanged.
const SUMMARY_FIELDS: &[&str] = &[
    "playlist_tracks",
    "playlist_count",
    "playlist_length",
    "playlist_duration",
];

/// One text's compiled format.
#[derive(Clone, Debug, PartialEq)]
struct Slot {
    format: Format,
    /// A pattern of the user's is in use (`false`: the default).
    custom: bool,
    live: bool,
    summary_only: bool,
}

impl Slot {
    fn new(format: Format, custom: bool) -> Slot {
        let fields = format.fields();
        Slot {
            live: fields.iter().any(|f| LIVE_FIELDS.contains(&f.as_str())),
            summary_only: fields.iter().all(|f| SUMMARY_FIELDS.contains(&f.as_str())),
            format,
            custom,
        }
    }

    fn default_of(kind: FormatKind) -> Slot {
        Slot::new(Format::parse(kind.default_pattern()), false)
    }
}

/// The formats in effect (`Model::formats`), compiled once per change.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayFormats {
    slots: [Slot; 6],
}

impl Default for DisplayFormats {
    fn default() -> DisplayFormats {
        DisplayFormats {
            slots: FormatKind::ALL.map(Slot::default_of),
        }
    }
}

impl DisplayFormats {
    /// The formats of `[display]`.
    pub fn from_settings(d: &DisplaySettings) -> DisplayFormats {
        let mut f = DisplayFormats::default();
        for kind in FormatKind::ALL {
            f.set(kind, kind.get(d));
        }
        f
    }

    /// Uses `pattern` for `kind`, or the default (see [`compile`]); returns
    /// why the pattern is not used.
    pub fn set(&mut self, kind: FormatKind, pattern: &str) -> Option<PatternError> {
        let (slot, err) = match compile(pattern) {
            // The default pattern typed out is the default.
            Ok(Some(f)) if pattern != kind.default_pattern() => (Slot::new(f, true), None),
            Ok(_) => (Slot::default_of(kind), None),
            Err(e) => (Slot::default_of(kind), Some(e)),
        };
        self.slots[kind.index()] = slot;
        err
    }

    /// The text of `kind` for `src`.
    pub fn eval(&self, kind: FormatKind, src: &Fields) -> String {
        self.slots[kind.index()].format.eval(src)
    }

    /// A pattern of the user's is in use for `kind`.
    pub fn is_custom(&self, kind: FormatKind) -> bool {
        self.slots[kind.index()].custom
    }

    /// `kind` shows the elapsed time (or something else that changes while
    /// playing).
    pub fn is_live(&self, kind: FormatKind) -> bool {
        self.slots[kind.index()].live
    }

    /// `kind` reads only the playlist summary fields.
    pub fn is_summary_only(&self, kind: FormatKind) -> bool {
        self.slots[kind.index()].summary_only
    }
}

/// The playing track as the formats see it.
#[derive(Clone, Copy, Debug)]
struct Now<'a> {
    info: &'a TrackInfo,
    position_ms: u64,
    duration_ms: u64,
    /// ICY `StreamTitle` of radio (not empty).
    stream_title: Option<&'a str>,
    paused: bool,
    /// (number from 1, count) of the playing chapter.
    chapter: Option<(usize, usize)>,
}

impl Now<'_> {
    /// The length shown: unknown for streams and when not known yet.
    fn length(&self) -> Option<u64> {
        (!self.info.is_stream() && self.duration_ms > 0).then_some(self.duration_ms)
    }
}

/// The playlist the summary fields describe.
#[derive(Clone, Copy)]
enum List<'a> {
    /// The active playlist (its total is cached in the model).
    Model(&'a Model, &'a Playlist),
    /// Name, length, total duration (ms).
    Fixed(&'a str, usize, u64),
}

impl List<'_> {
    fn name(&self) -> &str {
        match self {
            List::Model(_, p) => &p.name,
            List::Fixed(name, _, _) => name,
        }
    }

    fn count(&self) -> usize {
        match self {
            List::Model(_, p) => p.len(),
            List::Fixed(_, n, _) => *n,
        }
    }

    fn length_ms(&self) -> u64 {
        match self {
            List::Model(m, p) => m.playlist_duration(p),
            List::Fixed(_, _, ms) => *ms,
        }
    }
}

/// The values the formats read: the track fields of [`TrackInfo::field`] for
/// the playing (or paused) track, plus:
///
/// - `%playback_time%` (`%elapsed%`): `1:23`; `%playback_time_remaining%`
///   (`%remaining%`): `3:33`, not for radio;
/// - `%length%` (`%duration%`): the playing length, not for radio or while
///   unknown;
/// - `%channel_mode%`: `mono`, `stereo`, `5.1`…;
/// - `%paused%`: `(paused)` while paused, translated; `%chapter%`: `Chapter
///   2/6`, translated; `%speed%`: `1.25×` at a speed other than 1×;
/// - radio: `%title%` is the stream title (`Artist – Title`) or the station
///   name, `%stream_title%` the stream title, `%station%` the station name;
///   `%artist%` and `%album artist%` are empty;
/// - the active playlist, in every state: `%playlist_name%`,
///   `%playlist_tracks%` (`46 tracks`, translated), `%playlist_count%` (46) and
///   `%playlist_length%` (`3:37:23`).
pub struct Fields<'a> {
    now: Option<Now<'a>>,
    speed: f32,
    list: Option<List<'a>>,
}

impl<'a> Fields<'a> {
    /// The state of `m`: its track while playing or paused, its active playlist.
    pub fn of(m: &'a Model) -> Fields<'a> {
        let now = m
            .now
            .as_ref()
            .filter(|_| m.status != PlayStatus::Stopped)
            .map(|n| Now {
                info: &n.info,
                position_ms: n.position_ms,
                duration_ms: n.duration_ms,
                stream_title: n.stream_title.as_deref().filter(|s| !s.is_empty()),
                paused: m.status == PlayStatus::Paused,
                chapter: m.chapter_at().map(|i| (i + 1, m.chapters().len())),
            });
        Fields {
            now,
            speed: m.speed,
            list: m.active_playlist().map(|p| List::Model(m, p)),
        }
    }

    fn playlist_field(&self, name: &str) -> Option<Option<String>> {
        let value = |f: fn(&List) -> String| self.list.as_ref().map(f);
        Some(match name {
            "playlist_name" => self
                .list
                .as_ref()
                .map(|l| l.name().to_string())
                .filter(|s| !s.is_empty()),
            "playlist_tracks" => value(|l| {
                let n = l.count();
                crate::tn!(
                    "status.tracks",
                    n,
                    count = crate::ui::fmt::format_count(n as u64)
                )
            }),
            "playlist_count" => value(|l| l.count().to_string()),
            "playlist_length" | "playlist_duration" => value(|l| format_duration(l.length_ms())),
            _ => return None,
        })
    }
}

impl FieldSource for Fields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        if let Some(v) = self.playlist_field(name) {
            return v;
        }
        if name == "speed" {
            return ((self.speed - 1.0).abs() > 0.001)
                .then(|| format!("{:.2}\u{00D7}", self.speed));
        }
        let n = self.now.as_ref()?;
        let info = n.info;
        let stream = info.is_stream();
        match name {
            "playback_time" | "playbacktime" | "elapsed" => Some(format_duration(n.position_ms)),
            "playback_time_remaining" | "remaining" => n
                .length()
                .map(|d| format_duration(d.saturating_sub(n.position_ms))),
            "length" | "duration" => n.length().map(format_duration),
            "channel_mode" => (info.channels > 0).then(|| info.channels_label().to_string()),
            "paused" => n.paused.then(|| crate::t!("status.paused").to_string()),
            "chapter" => n
                .chapter
                .map(|(i, count)| crate::t!("status.chapter", n = i, count = count)),
            "stream_title" => n.stream_title.map(str::to_string),
            "station" => stream.then(|| info.display_title()),
            "title" if stream => Some(
                n.stream_title
                    .map_or_else(|| info.display_title(), str::to_string),
            ),
            "artist" | "album artist" | "albumartist" if stream => None,
            other => info.field(other),
        }
    }
}

/// What the Preferences previews format (`AppInfo`): the playing or paused
/// track, else the selected one as if it had just started.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub track: TrackInfo,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub stream_title: Option<String>,
    pub paused: bool,
    pub chapter: Option<(usize, usize)>,
    pub speed: f32,
    /// The active playlist: name, length, total duration (ms).
    pub playlist: Option<(String, usize, u64)>,
}

impl Default for Sample {
    /// The Preferences example track at 1:23 in a 46-track playlist (the demo
    /// fixture's), for snapshots and when no track is known.
    fn default() -> Sample {
        let track = crate::app::dialogs::prefs_pages::sample_track();
        Sample {
            duration_ms: track.duration_ms,
            track,
            position_ms: 83_000,
            stream_title: None,
            paused: false,
            chapter: None,
            speed: 1.0,
            playlist: Some(("Default".to_string(), 46, 13_043_000)),
        }
    }
}

impl Sample {
    /// The state of `m` for the previews: the playing or paused track; else
    /// the focused, selected or first track of the active playlist at 0:00;
    /// else the example track.
    pub fn of(m: &Model) -> Sample {
        let playlist = m
            .active_playlist()
            .map(|p| (p.name.clone(), p.len(), m.playlist_duration(p)));
        if let Some(n) = m.now.as_ref().filter(|_| m.status != PlayStatus::Stopped) {
            return Sample {
                track: TrackInfo::clone(&n.info),
                position_ms: n.position_ms,
                duration_ms: n.duration_ms,
                stream_title: n.stream_title.clone().filter(|s| !s.is_empty()),
                paused: m.status == PlayStatus::Paused,
                chapter: m.chapter_at().map(|i| (i + 1, m.chapters().len())),
                speed: m.speed,
                playlist,
            };
        }
        let selected = m.active_playlist().and_then(|p| {
            let i = p
                .focus
                .filter(|&i| p.is_selected(i))
                .or_else(|| p.first_selected())
                .unwrap_or(0);
            p.items.get(i).and_then(|&id| m.store.get(id))
        });
        match selected {
            Some(t) => Sample {
                track: TrackInfo::clone(t),
                position_ms: 0,
                duration_ms: t.duration_ms,
                stream_title: None,
                paused: false,
                chapter: None,
                speed: m.speed,
                playlist,
            },
            None => Sample {
                speed: m.speed,
                playlist,
                ..Sample::default()
            },
        }
    }

    /// The same track in the same state (the position aside).
    pub fn same_track(&self, other: &Sample) -> bool {
        self.track == other.track
            && self.stream_title == other.stream_title
            && self.paused == other.paused
            && self.speed == other.speed
            && self.playlist == other.playlist
    }

    pub fn fields(&self) -> Fields<'_> {
        Fields {
            now: Some(Now {
                info: &self.track,
                position_ms: self.position_ms,
                duration_ms: self.duration_ms,
                stream_title: self.stream_title.as_deref().filter(|s| !s.is_empty()),
                paused: self.paused,
                chapter: self.chapter,
            }),
            speed: self.speed,
            list: self
                .playlist
                .as_ref()
                .map(|(name, n, ms)| List::Fixed(name, *n, *ms)),
        }
    }
}

/// What [`Sample::of`] reads from the model, cheap to compare: the window
/// makes a new sample only when this changes (it is checked after every
/// event while Preferences is open).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampleKey {
    /// Store id of the playing track, else of the track the sample shows
    /// (0: none).
    track: u32,
    status: u8,
    /// The second shown.
    second: u64,
    speed: u32,
    chapter: Option<usize>,
    /// Length of the stream title.
    stream: usize,
    /// Active playlist, its length and revision.
    playlist: Option<(usize, usize, u64)>,
}

impl SampleKey {
    pub fn of(m: &Model) -> SampleKey {
        let status = match m.status {
            PlayStatus::Stopped => 0,
            PlayStatus::Playing => 1,
            PlayStatus::Paused => 2,
        };
        let playlist = m.active_playlist().map(|p| (m.active, p.len(), p.rev()));
        let base = SampleKey {
            status,
            speed: m.speed.to_bits(),
            playlist,
            ..SampleKey::default()
        };
        match m.now.as_ref().filter(|_| m.status != PlayStatus::Stopped) {
            Some(n) => SampleKey {
                track: n.track,
                second: n.position_ms / 1000,
                chapter: m.chapter_at(),
                stream: n.stream_title.as_ref().map_or(0, String::len),
                ..base
            },
            None => SampleKey {
                track: m.active_playlist().map_or(0, |p| {
                    p.focus
                        .filter(|&i| p.is_selected(i))
                        .or_else(|| p.first_selected())
                        .and_then(|i| p.items.get(i).copied())
                        .unwrap_or(0)
                }),
                ..base
            },
        }
    }
}

/// A Preferences preview line: the text of `pattern` (its default when empty)
/// for `sample` as the window title or the tooltip would show it, or why the
/// pattern is not used.
pub fn preview(kind: FormatKind, pattern: &str, sample: &Sample) -> Result<String, PatternError> {
    let mut f = DisplayFormats::default();
    if let Some(e) = f.set(kind, pattern) {
        return Err(e);
    }
    let text = f.eval(kind, &sample.fields());
    Ok(match kind {
        FormatKind::WindowTitle if text.trim().is_empty() => "Lorem".to_string(),
        FormatKind::TrayTooltip => {
            let line: String = text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            match line.trim() {
                "" => "Lorem".to_string(),
                s => s.to_string(),
            }
        }
        _ => text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::Chapters;
    use crate::tags::chapters::Chapter;
    use crate::ui::fmt;
    use std::sync::Arc;

    // ----- the texts before Faz 36, kept here to compare the defaults with

    fn old_artist_title(m: &Model) -> Option<String> {
        let n = m.now.as_ref()?;
        if n.info.is_stream() {
            return Some(match &n.stream_title {
                Some(s) if !s.is_empty() => s.clone(),
                _ => n.info.display_title(),
            });
        }
        let artist = n.info.artist.as_str();
        let title = n.info.display_title();
        Some(if artist.is_empty() {
            title
        } else {
            format!("{artist} \u{2013} {title}")
        })
    }

    fn old_window_title(m: &Model) -> String {
        match (m.status, old_artist_title(m)) {
            (PlayStatus::Playing, Some(at)) => format!("{at} \u{2014} Lorem"),
            (PlayStatus::Paused, Some(at)) => {
                format!("{at} {} \u{2014} Lorem", crate::t!("status.paused"))
            }
            _ => "Lorem".to_string(),
        }
    }

    fn old_status_left(m: &Model) -> String {
        let n = match (&m.now, m.status) {
            (Some(n), PlayStatus::Playing | PlayStatus::Paused) => n,
            _ => return crate::t!("status.stopped").to_string(),
        };
        let t = &n.info;
        let mut parts: Vec<String> = Vec::new();
        if !t.codec.is_empty() {
            parts.push(t.codec.clone());
        }
        if t.bitrate > 0 {
            parts.push(format!("{} kbps", t.bitrate));
        }
        if t.samplerate > 0 {
            parts.push(format!("{} Hz", t.samplerate));
        }
        if t.channels > 0 {
            parts.push(t.channels_label().to_string());
        }
        let pos = format_duration(n.position_ms);
        if t.is_stream() || n.duration_ms == 0 {
            parts.push(pos);
        } else {
            parts.push(format!("{pos} / {}", format_duration(n.duration_ms)));
        }
        if let Some(i) = m.chapter_at() {
            parts.push(crate::t!(
                "status.chapter",
                n = i + 1,
                count = m.chapters().len()
            ));
        }
        let mut s = parts.join(" | ");
        if m.status == PlayStatus::Paused {
            s.push(' ');
            s.push_str(crate::t!("status.paused"));
        }
        if (m.speed - 1.0).abs() > 0.001 {
            s.push_str(&format!(" | {:.2}\u{00D7}", m.speed));
        }
        s
    }

    fn old_status_right(m: &Model) -> String {
        let Some(p) = m.active_playlist() else {
            return String::new();
        };
        let n = p.len();
        format!(
            "{} | {}",
            crate::tn!("status.tracks", n, count = fmt::format_count(n as u64)),
            format_duration(m.playlist_duration(p))
        )
    }

    fn old_tooltip(m: &Model) -> String {
        let text = match m.status {
            PlayStatus::Stopped => None,
            PlayStatus::Playing | PlayStatus::Paused => old_artist_title(m),
        };
        let text: String = text
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let text = text.trim();
        if text.is_empty() {
            return crate::t!("app.name").to_string();
        }
        crate::app::tray::fit_utf16(text, crate::sys::tray::TIP_MAX)
    }

    fn old_mini(m: &Model) -> (String, String) {
        let Some(n) = m.now.as_ref().filter(|_| m.status != PlayStatus::Stopped) else {
            return (old_status_left(m), old_status_right(m));
        };
        let info = &n.info;
        if info.is_stream() {
            return match n.stream_title.as_deref().filter(|s| !s.is_empty()) {
                Some(s) => (s.to_string(), info.display_title()),
                None => (info.display_title(), String::new()),
            };
        }
        let artist = if info.artist.is_empty() {
            &info.album_artist
        } else {
            &info.artist
        };
        let parts: Vec<&str> = [artist.as_str(), info.album.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        (info.display_title(), parts.join(" \u{00B7} "))
    }

    /// The new texts equal the old ones in `m`.
    fn assert_same(m: &Model, what: &str) {
        assert_eq!(fmt::window_title(m), old_window_title(m), "{what}: title");
        assert_eq!(fmt::status_left(m), old_status_left(m), "{what}: status");
        assert_eq!(fmt::status_right(m), old_status_right(m), "{what}: right");
        assert_eq!(crate::app::tray::tooltip(m), old_tooltip(m), "{what}: tray");
        let v = crate::app::mini_player::View::new(m, None);
        assert_eq!((v.title, v.sub), old_mini(m), "{what}: mini player");
    }

    /// The demo model in `status` with its playing track changed by `f`.
    fn playing(status: PlayStatus, f: impl FnOnce(&mut TrackInfo)) -> Model {
        let mut m = Model::demo(PlayStatus::Playing);
        m.status = status;
        if let Some(n) = m.now.as_mut() {
            let mut info = TrackInfo::clone(&n.info);
            f(&mut info);
            n.duration_ms = info.duration_ms;
            n.info = Arc::new(info);
        }
        m
    }

    fn radio(stream_title: Option<&str>) -> Model {
        let mut m = playing(PlayStatus::Playing, |t| {
            *t = TrackInfo {
                path: "https://radio.example/stream".into(),
                title: "Example FM".into(),
                codec: "MP3".into(),
                bitrate: 128,
                samplerate: 44_100,
                channels: 2,
                ..TrackInfo::default()
            };
        });
        if let Some(n) = m.now.as_mut() {
            n.stream_title = stream_title.map(str::to_string);
            n.position_ms = 754_000;
        }
        m
    }

    #[test]
    fn the_defaults_give_the_texts_of_before() {
        for status in [PlayStatus::Playing, PlayStatus::Paused, PlayStatus::Stopped] {
            assert_same(&Model::demo(status), &format!("demo {status:?}"));
        }
        assert_same(&Model::new(), "no playlist content");
        let mut m = Model::new();
        m.playlists.clear();
        assert_same(&m, "no playlist");
        // Missing tags: no artist (the album artist in the mini player), no
        // title (the file name), no album, nothing technical, no length.
        type Change = fn(&mut TrackInfo);
        let cases: [(&str, Change); 7] = [
            ("no artist", |t| t.artist.clear()),
            ("no artists", |t| {
                t.artist.clear();
                t.album_artist.clear();
            }),
            ("no title", |t| t.title.clear()),
            ("no album", |t| t.album.clear()),
            ("nothing", |t| {
                let path = t.path.clone();
                *t = TrackInfo {
                    path,
                    ..TrackInfo::default()
                };
            }),
            ("mono 5.1", |t| t.channels = 6),
            ("CUE track", |t| {
                t.path = "C:\\Music\\Live\\Concert.cue".into();
                t.subsong = 3;
                t.title = "Third Song".into();
                t.duration_ms = 3_725_000;
            }),
        ];
        for (what, f) in cases {
            for status in [PlayStatus::Playing, PlayStatus::Paused] {
                assert_same(&playing(status, f), &format!("{what} {status:?}"));
            }
        }
        // Radio, with and without a stream title; paused radio.
        assert_same(
            &radio(Some("Northern Static \u{2013} Harbour Lights")),
            "radio",
        );
        assert_same(&radio(None), "radio without a title");
        assert_same(&radio(Some("")), "radio with an empty title");
        let mut m = radio(Some("Artist \u{2013} Song"));
        m.status = PlayStatus::Paused;
        assert_same(&m, "paused radio");
        // A speed, a chapter, both while paused, a long position.
        let mut m = Model::demo(PlayStatus::Paused);
        m.speed = 1.25;
        assert_same(&m, "speed");
        let n = m.now.as_ref().map_or(0, |n| n.track);
        m.chapters = Chapters {
            track: n,
            list: (0..3)
                .map(|i| Chapter {
                    start_ms: i * 60_000,
                    title: String::new(),
                })
                .collect(),
        };
        assert_same(&m, "chapter, speed, paused");
        m.status = PlayStatus::Playing;
        m.speed = 1.0;
        if let Some(n) = m.now.as_mut() {
            n.position_ms = 3_725_000;
        }
        assert_same(&m, "chapter");
        // A length not known yet.
        let mut m = Model::demo(PlayStatus::Playing);
        if let Some(n) = m.now.as_mut() {
            n.duration_ms = 0;
        }
        assert_same(&m, "unknown length");
        // Stopped with a track still loaded.
        let mut m = Model::demo(PlayStatus::Playing);
        m.status = PlayStatus::Stopped;
        assert_same(&m, "stopped, track kept");
    }

    #[test]
    fn the_defaults_are_the_schema_defaults() {
        let d = DisplaySettings::default();
        for kind in FormatKind::ALL {
            assert_eq!(kind.get(&d), kind.default_pattern(), "{kind:?}");
            assert_eq!(
                compile(kind.default_pattern()).map(|f| f.is_some()),
                Ok(true)
            );
        }
        let f = DisplayFormats::from_settings(&d);
        assert_eq!(f, DisplayFormats::default());
        assert!(FormatKind::ALL.iter().all(|&k| !f.is_custom(k)));
        // Only the status bar shows the elapsed time by default.
        let live: Vec<FormatKind> = FormatKind::ALL
            .into_iter()
            .filter(|&k| f.is_live(k))
            .collect();
        assert_eq!(live, [FormatKind::StatusBar]);
        assert!(f.is_summary_only(FormatKind::StatusBarRight));
        assert!(!f.is_summary_only(FormatKind::StatusBar));
    }

    #[test]
    fn own_patterns_are_used() {
        let d = DisplaySettings {
            window_title: "%title% (%playback_time% / %remaining%)".into(),
            status_bar: "%samplerate% Hz \u{00B7} %bitrate% kbps \u{00B7} %elapsed%".into(),
            status_bar_right: "%playlist_name%: %playlist_count% \u{00B7} %playlist_duration%"
                .into(),
            tray_tooltip: "%title%{if paused} %paused%{end}\n%album%".into(),
            mini_player_title: "{title:upper}".into(),
            mini_player_info: "[%album% ][(%date%)]".into(),
            ..DisplaySettings::default()
        };
        let mut m = Model::demo(PlayStatus::Playing);
        m.formats = DisplayFormats::from_settings(&d);
        assert!(m.formats.is_live(FormatKind::WindowTitle));
        assert!(m.formats.is_custom(FormatKind::WindowTitle));
        assert!(!m.formats.is_summary_only(FormatKind::StatusBarRight));
        assert_eq!(fmt::window_title(&m), "Harbour Lights (1:23 / 3:33)");
        assert_eq!(
            fmt::status_left(&m),
            "44100 Hz \u{00B7} 1411 kbps \u{00B7} 1:23"
        );
        let name = m
            .active_playlist()
            .map(|p| p.name.clone())
            .unwrap_or_default();
        assert_eq!(
            fmt::status_right(&m),
            format!("{name}: 46 \u{00B7} 3:37:23")
        );
        // One line in the tray.
        assert_eq!(
            crate::app::tray::tooltip(&m),
            "Harbour Lights Low Tide Radio"
        );
        let v = crate::app::mini_player::View::new(&m, None);
        assert_eq!(v.title, "HARBOUR LIGHTS");
        assert_eq!(v.sub, "Low Tide Radio (2019)");
        m.status = PlayStatus::Paused;
        assert_eq!(
            crate::app::tray::tooltip(&m),
            "Harbour Lights (paused) Low Tide Radio"
        );
        // Stopped: the fixed texts; the right part still follows its format.
        m.status = PlayStatus::Stopped;
        assert_eq!(fmt::window_title(&m), "Lorem");
        assert_eq!(fmt::status_left(&m), "Stopped.");
        assert_eq!(crate::app::tray::tooltip(&m), "Lorem");
        assert_eq!(
            fmt::status_right(&m),
            format!("{name}: 46 \u{00B7} 3:37:23")
        );
        // A title format that gives nothing: "Lorem".
        m.status = PlayStatus::Playing;
        m.formats.set(FormatKind::WindowTitle, "[%comment%]");
        assert_eq!(fmt::window_title(&m), "Lorem");
        // Radio: no artist, the stream title as the title.
        let mut r = radio(Some("Artist \u{2013} Song"));
        r.formats = m.formats.clone();
        r.formats.set(
            FormatKind::WindowTitle,
            "[%artist% \u{2013} ]%title% @ %station%",
        );
        assert_eq!(fmt::window_title(&r), "Artist \u{2013} Song @ Example FM");
        r.formats.set(
            FormatKind::StatusBar,
            "%playback_time%[ / %length%][ %remaining%]",
        );
        assert_eq!(fmt::status_left(&r), "12:34");
    }

    #[test]
    fn broken_patterns_fall_back_to_the_default() {
        let mut f = DisplayFormats::default();
        let broken = [
            "%codec% {playback_time:shout}",
            "{if artist}%artist%",
            "%title%{end}",
            "[%artist% \u{2013} %title%",
            "{artist",
            "{%%}",
        ];
        let m = Model::demo(PlayStatus::Playing);
        for p in broken {
            assert!(compile(p).is_err(), "{p}");
            assert!(f.set(FormatKind::StatusBar, p).is_some(), "{p}");
            assert!(!f.is_custom(FormatKind::StatusBar));
            assert_eq!(
                f.eval(FormatKind::StatusBar, &Fields::of(&m)),
                "FLAC | 1411 kbps | 44100 Hz | stereo | 1:23 / 4:56",
                "{p}"
            );
        }
        let long = "%title%".repeat(PATTERN_MAX / 7 + 1);
        assert_eq!(compile(&long), Err(PatternError::TooLong));
        assert_eq!(compile("  "), Ok(None));
        assert!(f.set(FormatKind::StatusBar, "").is_none());
        // The texts of every error, in both languages, name the problem.
        for lang in [Lang::En, Lang::Tr] {
            for e in crate::app::dialogs::prefs_form::pattern_errors() {
                let text = error_text_in(lang, &e);
                assert!(!text.contains("format_strings."), "{lang:?} {e:?}");
                assert!(!text.is_empty());
            }
        }
        let e = compile("{title:shout}").unwrap_err();
        assert_eq!(
            error_text_in(Lang::En, &e),
            "Unknown filter \u{201C}shout\u{201D}."
        );
        assert_eq!(
            error_text_in(Lang::Tr, &e),
            "Bilinmeyen s\u{00FC}zge\u{00E7} \u{201C}shout\u{201D}."
        );
        assert_eq!(
            error_text_in(Lang::En, &PatternError::TooLong),
            "Longer than 1024 characters."
        );
    }

    #[test]
    fn previews_format_the_sample() {
        let s = Sample::default();
        let p = |k: FormatKind, pattern: &str| preview(k, pattern, &s);
        assert_eq!(
            p(FormatKind::WindowTitle, DEFAULT_WINDOW_TITLE).as_deref(),
            Ok("Northern Static \u{2013} Harbour Lights \u{2014} Lorem")
        );
        assert_eq!(
            p(FormatKind::StatusBar, "").as_deref(),
            Ok("FLAC | 1411 kbps | 44100 Hz | stereo | 1:23 / 4:56")
        );
        assert_eq!(
            p(FormatKind::StatusBarRight, DEFAULT_STATUS_BAR_RIGHT).as_deref(),
            Ok("46 tracks | 3:37:23")
        );
        assert_eq!(
            p(FormatKind::MiniInfo, "").as_deref(),
            Ok("Northern Static \u{00B7} Low Tide Radio")
        );
        assert_eq!(
            p(FormatKind::WindowTitle, "[%comment%]").as_deref(),
            Ok("Lorem")
        );
        assert_eq!(
            p(FormatKind::TrayTooltip, "%title%\t%album%").as_deref(),
            Ok("Harbour Lights Low Tide Radio")
        );
        assert_eq!(p(FormatKind::MiniTitle, "[%comment%]").as_deref(), Ok(""));
        assert!(p(FormatKind::MiniTitle, "{title:shout}").is_err());
        // The playing track, else the selected one at 0:00.
        let m = Model::demo(PlayStatus::Paused);
        let s = Sample::of(&m);
        assert!(s.paused);
        assert_eq!(s.position_ms, 83_000);
        assert_eq!(
            preview(FormatKind::WindowTitle, "", &s).as_deref(),
            Ok("Northern Static \u{2013} Harbour Lights (paused) \u{2014} Lorem")
        );
        let m = Model::demo(PlayStatus::Stopped);
        let s = Sample::of(&m);
        assert!(!s.paused);
        assert_eq!(s.position_ms, 0);
        let selected = m
            .active_playlist()
            .and_then(|p| p.first_selected().and_then(|i| p.items.get(i)))
            .and_then(|&id| m.store.get(id))
            .map(|t| t.display_title());
        assert_eq!(selected.as_deref(), Some(s.track.display_title().as_str()));
        // Nothing to show: the example track.
        let mut m = Model::new();
        m.playlists.clear();
        assert_eq!(Sample::of(&m).track, Sample::default().track);
    }

    #[test]
    fn the_sample_key_follows_what_the_sample_shows() {
        let mut m = Model::demo(PlayStatus::Playing);
        let k = SampleKey::of(&m);
        assert_eq!(k, SampleKey::of(&m));
        if let Some(n) = m.now.as_mut() {
            n.position_ms += 400;
        }
        // Same second (1:23.4).
        assert_eq!(k, SampleKey::of(&m));
        if let Some(n) = m.now.as_mut() {
            n.position_ms += 1000;
        }
        assert_ne!(k, SampleKey::of(&m));
        let k = SampleKey::of(&m);
        m.status = PlayStatus::Paused;
        assert_ne!(k, SampleKey::of(&m));
        let k = SampleKey::of(&m);
        m.speed = 1.5;
        assert_ne!(k, SampleKey::of(&m));
    }
}
