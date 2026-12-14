//! Toolbar items (Faz 41): what the toolbar can hold, in which order, at
//! which icon size and with or without text labels. The default list is
//! the toolbar of §6.2 (Stop · Play · Pause · Previous · Next · Random | order
//! combo | seekbar | volume); Preferences › Display › Toolbar edits a copy
//! and `config.toml` keeps it (`[toolbar]`, only when it differs).

use crate::app::commands::Cmd;
use crate::app::model::{Model, Order, PlayStatus};
use crate::config::settings::{IconSize, ToolbarSettings};
use crate::i18n::{self, Lang};
use crate::sys::d2d::Shape;
use crate::ui::icons;
use crate::ui::state::UiState;

/// An item of the toolbar. Buttons run a command; the order combo, the
/// seekbar and the volume are the controls of §7.3; separators and the
/// flexible space only arrange the others.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Tool {
    Stop,
    Play,
    Pause,
    Previous,
    Next,
    Random,
    /// The playback order combo.
    Order,
    Seekbar,
    Volume,
    Separator,
    /// Takes the free width when there is no seekbar.
    Spacer,
    PlayPause,
    PreviousPlaylist,
    NextPlaylist,
    /// Switches to the next playback order.
    OrderCycle,
    Mute,
    StopAfterCurrent,
    /// Set A, then Set B, then Clear.
    AbLoop,
    Equalizer,
    DspManager,
    Search,
    MiniPlayer,
    AlbumGrid,
    Lyrics,
    Preferences,
}

/// How an item is laid out.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Button,
    Combo,
    Seek,
    Volume,
    Separator,
    Spacer,
}

/// The default toolbar (§6.2).
pub const DEFAULT_ITEMS: [Tool; 12] = [
    Tool::Stop,
    Tool::Play,
    Tool::Pause,
    Tool::Previous,
    Tool::Next,
    Tool::Random,
    Tool::Separator,
    Tool::Order,
    Tool::Separator,
    Tool::Seekbar,
    Tool::Separator,
    Tool::Volume,
];

impl Tool {
    /// Every item, in the order of the Preferences list of available items.
    pub const ALL: [Tool; 25] = [
        Tool::Separator,
        Tool::Spacer,
        Tool::Stop,
        Tool::Play,
        Tool::Pause,
        Tool::PlayPause,
        Tool::Previous,
        Tool::Next,
        Tool::Random,
        Tool::Order,
        Tool::OrderCycle,
        Tool::Seekbar,
        Tool::Volume,
        Tool::Mute,
        Tool::StopAfterCurrent,
        Tool::AbLoop,
        Tool::PreviousPlaylist,
        Tool::NextPlaylist,
        Tool::Equalizer,
        Tool::DspManager,
        Tool::Search,
        Tool::MiniPlayer,
        Tool::AlbumGrid,
        Tool::Lyrics,
        Tool::Preferences,
    ];

    /// The spelling in `config.toml` (`[toolbar] items`).
    pub fn id(self) -> &'static str {
        match self {
            Tool::Stop => "stop",
            Tool::Play => "play",
            Tool::Pause => "pause",
            Tool::Previous => "previous",
            Tool::Next => "next",
            Tool::Random => "random",
            Tool::Order => "order",
            Tool::Seekbar => "seekbar",
            Tool::Volume => "volume",
            Tool::Separator => "separator",
            Tool::Spacer => "spacer",
            Tool::PlayPause => "play_pause",
            Tool::PreviousPlaylist => "previous_playlist",
            Tool::NextPlaylist => "next_playlist",
            Tool::OrderCycle => "order_cycle",
            Tool::Mute => "mute",
            Tool::StopAfterCurrent => "stop_after_current",
            Tool::AbLoop => "ab_loop",
            Tool::Equalizer => "equalizer",
            Tool::DspManager => "dsp_manager",
            Tool::Search => "search",
            Tool::MiniPlayer => "mini_player",
            Tool::AlbumGrid => "album_grid",
            Tool::Lyrics => "lyrics",
            Tool::Preferences => "preferences",
        }
    }

    /// Parses an id; surrounding spaces and ASCII case are ignored.
    pub fn from_id(id: &str) -> Option<Tool> {
        let id = id.trim();
        Tool::ALL
            .iter()
            .copied()
            .find(|t| t.id().eq_ignore_ascii_case(id))
    }

    pub fn kind(self) -> Kind {
        match self {
            Tool::Order => Kind::Combo,
            Tool::Seekbar => Kind::Seek,
            Tool::Volume => Kind::Volume,
            Tool::Separator => Kind::Separator,
            Tool::Spacer => Kind::Spacer,
            _ => Kind::Button,
        }
    }

    /// Separators and spaces may be used any number of times; every other
    /// item once.
    pub fn repeatable(self) -> bool {
        matches!(self, Tool::Separator | Tool::Spacer)
    }

    /// Locale key of the item's name (also its tooltip and text label). The
    /// six transport buttons keep their tooltips of §7.3.
    pub fn label_key(self) -> &'static str {
        match self {
            Tool::Stop => "controller.tip_stop",
            Tool::Play => "controller.tip_play",
            Tool::Pause => "controller.tip_pause",
            Tool::Previous => "controller.tip_previous",
            Tool::Next => "controller.tip_next",
            Tool::Random => "controller.tip_random",
            Tool::Order => "tools.order",
            Tool::Seekbar => "tools.seekbar",
            Tool::Volume => "tools.volume",
            Tool::Separator => "tools.separator",
            Tool::Spacer => "tools.spacer",
            Tool::PlayPause => "tools.play_pause",
            Tool::PreviousPlaylist => "tools.previous_playlist",
            Tool::NextPlaylist => "tools.next_playlist",
            Tool::OrderCycle => "tools.order_cycle",
            Tool::Mute => "tools.mute",
            Tool::StopAfterCurrent => "tools.stop_after_current",
            Tool::AbLoop => "tools.ab_loop",
            Tool::Equalizer => "tools.equalizer",
            Tool::DspManager => "tools.dsp_manager",
            Tool::Search => "tools.search",
            Tool::MiniPlayer => "tools.mini_player",
            Tool::AlbumGrid => "tools.album_grid",
            Tool::Lyrics => "tools.lyrics",
            Tool::Preferences => "tools.preferences",
        }
    }

    /// The name in `lang`.
    pub fn label_in(self, lang: Lang) -> &'static str {
        i18n::text_in(lang, self.label_key())
    }

    /// The name in the interface language.
    pub fn label(self) -> &'static str {
        self.label_in(i18n::lang())
    }

    /// The glyph (16×16 design grid): the button's icon, and the item's
    /// picture in the Preferences lists.
    pub fn icon(self) -> &'static [Shape] {
        match self {
            Tool::Stop => icons::STOP,
            Tool::Play => icons::PLAY,
            Tool::Pause => icons::PAUSE,
            Tool::Previous => icons::PREVIOUS,
            Tool::Next => icons::NEXT,
            Tool::Random => icons::RANDOM,
            Tool::Order => icons::CHEVRON_DOWN,
            Tool::Seekbar => icons::TOOL_SEEKBAR,
            Tool::Volume => icons::VOLUME,
            Tool::Separator => icons::TOOL_SEPARATOR,
            Tool::Spacer => icons::TOOL_SPACER,
            Tool::PlayPause => icons::TOOL_PLAY_PAUSE,
            Tool::PreviousPlaylist => icons::TOOL_PREVIOUS_PLAYLIST,
            Tool::NextPlaylist => icons::TOOL_NEXT_PLAYLIST,
            Tool::OrderCycle => icons::TOOL_ORDER_CYCLE,
            Tool::Mute => icons::VOLUME_MUTE,
            Tool::StopAfterCurrent => icons::TOOL_STOP_AFTER,
            Tool::AbLoop => icons::TOOL_AB_LOOP,
            Tool::Equalizer => icons::TOOL_EQUALIZER,
            Tool::DspManager => icons::TOOL_DSP,
            Tool::Search => icons::SEARCH,
            Tool::MiniPlayer => icons::TOOL_MINI_PLAYER,
            Tool::AlbumGrid => icons::TOOL_ALBUM_GRID,
            Tool::Lyrics => icons::TOOL_LYRICS,
            Tool::Preferences => icons::TOOL_PREFERENCES,
        }
    }

    /// The command a click on the button runs now (`None` for the items that
    /// are not buttons). A-B loop follows the loop: Set A, Set B, Clear;
    /// the order button picks the order after the current one.
    pub fn cmd(self, m: &Model) -> Option<Cmd> {
        Some(match self {
            Tool::Stop => Cmd::Stop,
            Tool::Play => Cmd::Play,
            Tool::Pause => Cmd::Pause,
            Tool::Previous => Cmd::Previous,
            Tool::Next => Cmd::Next,
            Tool::Random => Cmd::Random,
            Tool::PlayPause => Cmd::PlayPause,
            Tool::PreviousPlaylist => Cmd::PrevTab,
            Tool::NextPlaylist => Cmd::NextTab,
            Tool::OrderCycle => Cmd::SetOrder(next_order(m.order)),
            Tool::Mute => Cmd::Mute,
            Tool::StopAfterCurrent => Cmd::StopAfterCurrent,
            Tool::AbLoop => match m.ab() {
                None => Cmd::AbSetA,
                Some(l) if l.b_ms.is_none() => Cmd::AbSetB,
                Some(_) => Cmd::AbClear,
            },
            Tool::Equalizer => Cmd::Equalizer,
            Tool::DspManager => Cmd::DspManager,
            Tool::Search => Cmd::LibrarySearch,
            Tool::MiniPlayer => Cmd::MiniPlayer,
            Tool::AlbumGrid => Cmd::AlbumGrid,
            Tool::Lyrics => Cmd::Lyrics,
            Tool::Preferences => Cmd::Preferences,
            Tool::Order | Tool::Seekbar | Tool::Volume | Tool::Separator | Tool::Spacer => {
                return None
            }
        })
    }

    /// Whether the button can be used now: the transport buttons follow
    /// §6.3 ([`crate::ui::paint::button_enabled`]); A-B loop needs a track
    /// it can loop (or a loop to clear); the playlist buttons need two
    /// playlists.
    pub fn enabled(self, m: &Model) -> bool {
        let e = crate::ui::paint::button_enabled(m);
        let stopped = m.status == PlayStatus::Stopped;
        match self {
            Tool::Stop => e[0],
            Tool::Play => e[1],
            Tool::Pause => e[2],
            Tool::Previous => e[3],
            Tool::Next => e[4],
            Tool::Random => e[5],
            Tool::PlayPause => e[1] || !stopped,
            Tool::AbLoop => m.ab_blocked().is_none() || m.ab().is_some(),
            Tool::PreviousPlaylist | Tool::NextPlaylist => m.playlists.len() > 1,
            _ => true,
        }
    }

    /// Buttons that switch something on show it (drawn pressed).
    pub fn checked(self, m: &Model, u: &UiState) -> bool {
        match self {
            Tool::Mute => m.volume_db == f32::NEG_INFINITY,
            Tool::StopAfterCurrent => m.stop_after_current,
            Tool::AbLoop => m.ab().is_some(),
            Tool::MiniPlayer => u.mini_player,
            Tool::AlbumGrid => u.grid.center,
            _ => false,
        }
    }
}

/// The order after `o` (the last one wraps to the first).
pub fn next_order(o: Order) -> Order {
    let i = Order::ALL.iter().position(|x| *x == o).unwrap_or(0);
    Order::ALL[(i + 1) % Order::ALL.len()]
}

/// Toolbar content height (96 DPI) with small and with large icons.
pub const CONTENT_H: i32 = 29;
pub const CONTENT_H_LARGE: i32 = 37;

/// The toolbar as configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolbarConfig {
    pub items: Vec<Tool>,
    /// 24 px icons in 32×30 buttons (instead of 16 px in 24×22).
    pub large: bool,
    /// The buttons' names right of their icons.
    pub labels: bool,
}

impl Default for ToolbarConfig {
    fn default() -> ToolbarConfig {
        ToolbarConfig {
            items: DEFAULT_ITEMS.to_vec(),
            large: false,
            labels: false,
        }
    }
}

impl ToolbarConfig {
    /// From `[toolbar]` (already checked when it was read: unknown ids and
    /// repeats are skipped here too).
    pub fn from_settings(s: &ToolbarSettings) -> ToolbarConfig {
        ToolbarConfig {
            items: s
                .items
                .as_deref()
                .map_or_else(|| DEFAULT_ITEMS.to_vec(), parse_items),
            large: s.icon_size == IconSize::Large,
            labels: s.labels,
        }
    }

    /// `[toolbar]`: the list only when it differs from the default one.
    pub fn to_settings(&self) -> ToolbarSettings {
        ToolbarSettings {
            items: (self.items != DEFAULT_ITEMS)
                .then(|| self.items.iter().map(|t| t.id().to_string()).collect()),
            icon_size: if self.large {
                IconSize::Large
            } else {
                IconSize::Small
            },
            labels: self.labels,
        }
    }

    /// Height of the toolbar's content (96 DPI, without its bottom line).
    pub fn content_h(&self) -> i32 {
        if self.large {
            CONTENT_H_LARGE
        } else {
            CONTENT_H
        }
    }
}

/// Item ids to items: unknown ids and repeats of a single-use item left out.
pub fn parse_items(ids: &[String]) -> Vec<Tool> {
    let mut out: Vec<Tool> = Vec::new();
    for t in ids.iter().filter_map(|id| Tool::from_id(id)) {
        if t.repeatable() || !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_parse_back() {
        for (i, t) in Tool::ALL.iter().enumerate() {
            assert_eq!(Tool::from_id(t.id()), Some(*t));
            assert_eq!(Tool::from_id(&t.id().to_uppercase()), Some(*t));
            assert!(Tool::ALL[..i].iter().all(|o| o.id() != t.id()));
        }
        assert_eq!(Tool::from_id("rewind"), None);
        // Every default item is in the list of available ones.
        assert!(DEFAULT_ITEMS.iter().all(|t| Tool::ALL.contains(t)));
    }

    #[test]
    fn names_exist_in_both_languages() {
        for t in Tool::ALL {
            for lang in [Lang::En, Lang::Tr] {
                let name = t.label_in(lang);
                assert!(!name.is_empty() && name != t.label_key(), "{t:?}");
            }
        }
    }

    #[test]
    fn buttons_have_commands_and_the_others_none() {
        let m = Model::default();
        for t in Tool::ALL {
            assert_eq!(t.cmd(&m).is_some(), t.kind() == Kind::Button, "{t:?}");
        }
        assert_eq!(Tool::AbLoop.cmd(&m), Some(Cmd::AbSetA));
        assert_eq!(
            Tool::OrderCycle.cmd(&m),
            Some(Cmd::SetOrder(Order::RepeatPlaylist))
        );
        assert_eq!(next_order(Order::SmartShuffle), Order::Default);
    }

    #[test]
    fn settings_round_trip_and_the_default_is_not_written() {
        let d = ToolbarConfig::default();
        assert_eq!(d.to_settings(), ToolbarSettings::default());
        assert_eq!(ToolbarConfig::from_settings(&ToolbarSettings::default()), d);
        let c = ToolbarConfig {
            items: vec![Tool::Play, Tool::Separator, Tool::Separator, Tool::Mute],
            large: true,
            labels: true,
        };
        let s = c.to_settings();
        assert_eq!(
            s.items.as_deref(),
            Some(&["play", "separator", "separator", "mute"].map(String::from)[..])
        );
        assert_eq!(ToolbarConfig::from_settings(&s), c);
        let ids = ["play", "PLAY", "nope", "spacer", "spacer"].map(String::from);
        assert_eq!(parse_items(&ids), [Tool::Play, Tool::Spacer, Tool::Spacer]);
    }
}
