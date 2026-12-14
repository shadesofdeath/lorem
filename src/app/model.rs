//! Domain state shared by the window, the snapshot renderer and the commands.

use crate::config::settings::{PlaybackSettings, ReplayGainMode};
use crate::library::store::TrackStore;
use crate::library::track::TrackInfo;
use crate::playlist::model::Playlist;
use std::cell::Cell;
use std::sync::Arc;

/// Playback settings the player applies per track (README §8.1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioPrefs {
    pub replaygain: ReplayGainMode,
    pub rg_preamp_db: f32,
    pub rg_preamp_untagged_db: f32,
    pub rg_prevent_clipping: bool,
    /// Crossfade on automatic transitions (0 = gapless).
    pub crossfade_ms: u32,
    pub crossfade_same_album: bool,
}

impl Default for AudioPrefs {
    fn default() -> AudioPrefs {
        AudioPrefs::from_settings(&PlaybackSettings::default())
    }
}

impl AudioPrefs {
    pub fn from_settings(p: &PlaybackSettings) -> AudioPrefs {
        AudioPrefs {
            replaygain: p.replaygain,
            rg_preamp_db: p.rg_preamp_db,
            rg_preamp_untagged_db: p.rg_preamp_untagged_db,
            rg_prevent_clipping: p.rg_prevent_clipping,
            crossfade_ms: (p.crossfade_s.clamp(0.0, 10.0) * 1000.0).round() as u32,
            crossfade_same_album: p.crossfade_same_album,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum PlayStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub enum Order {
    #[default]
    Default,
    RepeatPlaylist,
    RepeatTrack,
    Shuffle,
    /// Faz 29: a weighted shuffle (rating, plays, skips, how recently heard)
    /// that keeps artists and albums apart.
    SmartShuffle,
}

impl Order {
    pub const ALL: [Order; 5] = [
        Order::Default,
        Order::RepeatPlaylist,
        Order::RepeatTrack,
        Order::Shuffle,
        Order::SmartShuffle,
    ];

    /// Both shuffles: the next track is drawn, Previous walks the history.
    pub fn is_shuffle(self) -> bool {
        matches!(self, Order::Shuffle | Order::SmartShuffle)
    }

    pub fn label(self) -> &'static str {
        match self {
            Order::Default => crate::t!("controller.order_default"),
            Order::RepeatPlaylist => crate::t!("controller.order_repeat_playlist"),
            Order::RepeatTrack => crate::t!("controller.order_repeat_track"),
            Order::Shuffle => crate::t!("controller.order_shuffle"),
            Order::SmartShuffle => crate::t!("controller.order_smart_shuffle"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Order::Default => "default",
            Order::RepeatPlaylist => "repeat_playlist",
            Order::RepeatTrack => "repeat_track",
            Order::Shuffle => "shuffle",
            Order::SmartShuffle => "smart_shuffle",
        }
    }

    pub fn parse(s: &str) -> Option<Order> {
        Order::ALL.into_iter().find(|o| o.key() == s.trim())
    }
}

/// The item that is playing (or paused).
#[derive(Clone, Debug)]
pub struct NowPlaying {
    /// Playlist index and item index inside it (`None` when the item was removed).
    pub playlist: Option<usize>,
    pub item: Option<usize>,
    pub track: u32,
    pub info: Arc<TrackInfo>,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// ICY `StreamTitle` of radio streams.
    pub stream_title: Option<String>,
}

#[derive(Default)]
pub struct Model {
    pub store: TrackStore,
    pub playlists: Vec<Playlist>,
    /// Visible (active) tab.
    pub active: usize,
    pub status: PlayStatus,
    pub now: Option<NowPlaying>,
    pub volume_db: f32,
    pub order: Order,
    pub speed: f32,
    /// ReplayGain and crossfade settings (§8.1).
    pub audio: AudioPrefs,
    /// What the open output device receives (Preferences › Output "Bit-perfect").
    pub device: Option<crate::audio::output::DeviceFormat>,
    /// How the audible DSD track reaches the device (Faz 27; `None` for PCM).
    pub dsd: Option<crate::audio::dop::DsdPath>,
    /// Queue entries: (playlist index, item index).
    pub queue: Vec<(usize, usize)>,
    pub stop_after_current: bool,
    /// Playback › Sleep timer (Faz 24; this session only).
    pub sleep: SleepTimer,
    /// Chapter marks of the playing track (Faz 24).
    pub chapters: Chapters,
    /// Preferences › Playback: "Stop after current" stays on after it has
    /// stopped playback instead of switching itself off (§17.2).
    pub keep_stop_after_current: bool,
    pub cursor_follows_playback: bool,
    /// Played items (playlist, item, track id), oldest first: Previous in Shuffle.
    pub history: Vec<(usize, usize, u32)>,
    /// Counts track starts (lets callers tell a restart from a resume).
    pub starts: u64,
    /// Last [`Model::playlist_duration`] result (README §19: the status bar shows
    /// it on every repaint; summing a 150,000-track playlist takes milliseconds).
    pub durations: DurationCache,
    /// Window title, status bar, tray tooltip and mini player formats (Faz 36).
    pub formats: crate::ui::formats::DisplayFormats,
    /// A-B loop, stop modes and intro scan (Faz 43).
    pub extras: super::playmodes::Extras,
}

/// Cache of one [`Model::playlist_duration`] result.
#[derive(Default)]
pub struct DurationCache(Cell<Option<(DurationKey, u64)>>);

/// What a playlist's total duration depends on: the playlist (its address, item
/// buffer and file), its revision and length, and the number of known tracks.
/// Track metadata replaced in place (fresh tags, a length found while playing) is
/// not seen here: see [`Model::forget_durations`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DurationKey {
    playlist: usize,
    items: usize,
    len: usize,
    rev: u64,
    file_id: u32,
    tracks: usize,
}

/// Playback › Sleep timer (Faz 24): pause after some minutes, or stop when the
/// playing track ends.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SleepTimer {
    /// The minutes chosen (0 = no countdown).
    pub minutes: u16,
    /// Clock tick (ms) at which playback pauses while `minutes > 0`.
    pub at: u64,
    /// Playback stops when the playing track ends (then this switches off).
    pub after_track: bool,
    /// dB added to the volume the engine gets: 0, or down to the fade's floor
    /// over the last seconds of the countdown (back to 0 when playback resumes).
    pub gain_db: f32,
}

/// The chapter marks of a track (Faz 24).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chapters {
    /// Store id of the track they belong to (0 = none).
    pub track: u32,
    /// Sorted by start.
    pub list: Vec<crate::tags::chapters::Chapter>,
}

impl Model {
    /// Chapters of the playing track (empty without any, or while the playing
    /// track's are not read yet).
    pub fn chapters(&self) -> &[crate::tags::chapters::Chapter] {
        match &self.now {
            Some(n) if n.track == self.chapters.track && self.status != PlayStatus::Stopped => {
                &self.chapters.list
            }
            _ => &[],
        }
    }

    /// The chapter the playing position is in (the first one before its start).
    pub fn chapter_at(&self) -> Option<usize> {
        let pos = self.now.as_ref()?.position_ms;
        let list = self.chapters();
        if list.is_empty() {
            return None;
        }
        Some(
            list.partition_point(|c| c.start_ms <= pos)
                .saturating_sub(1),
        )
    }

    /// The volume the engine plays at: the setting plus the sleep timer's fade.
    pub fn engine_volume_db(&self) -> f32 {
        if self.sleep.gain_db == 0.0 {
            self.volume_db
        } else {
            self.volume_db + self.sleep.gain_db
        }
    }

    pub fn new() -> Model {
        Model {
            store: TrackStore::new(),
            playlists: vec![Playlist::new(crate::t!("playlist.default"))],
            // §17.1 default `volume_db = -2.9`.
            volume_db: -2.9,
            speed: 1.0,
            cursor_follows_playback: true,
            ..Default::default()
        }
    }

    /// Demo fixture state (§20.2): Harbour Lights playing at 1:23, Paper Boats selected.
    pub fn demo(status: PlayStatus) -> Model {
        let d = super::fixture::build();
        let mut m = Model {
            store: d.store,
            playlists: d.playlists,
            active: 0,
            status,
            now: None,
            volume_db: d.volume_db,
            order: Order::Default,
            speed: 1.0,
            audio: AudioPrefs::default(),
            device: None,
            dsd: None,
            queue: Vec::new(),
            stop_after_current: false,
            sleep: SleepTimer::default(),
            chapters: Chapters::default(),
            keep_stop_after_current: false,
            cursor_follows_playback: true,
            history: Vec::new(),
            starts: 0,
            durations: DurationCache::default(),
            formats: crate::ui::formats::DisplayFormats::default(),
            extras: super::playmodes::Extras::default(),
        };
        if status != PlayStatus::Stopped {
            if let Some(info) = m.store.get(d.playing).cloned() {
                let item = m
                    .playlists
                    .first()
                    .and_then(|p| p.items.iter().position(|&id| id == d.playing));
                m.now = Some(NowPlaying {
                    playlist: Some(0),
                    item,
                    track: d.playing,
                    duration_ms: info.duration_ms,
                    info,
                    position_ms: d.playing_pos_ms,
                    stream_title: None,
                });
            }
        }
        m
    }

    pub fn active_playlist(&self) -> Option<&Playlist> {
        self.playlists.get(self.active)
    }

    pub fn active_playlist_mut(&mut self) -> Option<&mut Playlist> {
        self.playlists.get_mut(self.active)
    }

    pub fn track(&self, id: u32) -> Option<&Arc<TrackInfo>> {
        self.store.get(id)
    }

    /// Is item `i` of playlist `p` the playing item?
    pub fn is_playing_item(&self, p: usize, i: usize) -> bool {
        match &self.now {
            Some(n) if self.status != PlayStatus::Stopped => {
                n.playlist == Some(p) && n.item == Some(i)
            }
            _ => false,
        }
    }

    /// 1-based queue position of an item, if queued.
    pub fn queue_position(&self, p: usize, i: usize) -> Option<usize> {
        self.queue
            .iter()
            .position(|&(qp, qi)| qp == p && qi == i)
            .map(|k| k + 1)
    }

    /// Item indices of playlist `pl` changed (`map[old] = new`, `None` = removed):
    /// the playing item, the queue and the shuffle history follow.
    pub fn remap_items(&mut self, pl: usize, map: &[Option<usize>]) {
        let f = |i: usize| map.get(i).copied().flatten();
        if let Some(n) = self.now.as_mut().filter(|n| n.playlist == Some(pl)) {
            n.item = n.item.and_then(f);
        }
        self.queue = self
            .queue
            .iter()
            .filter_map(|&(p, i)| {
                if p == pl {
                    f(i).map(|j| (p, j))
                } else {
                    Some((p, i))
                }
            })
            .collect();
        self.history = self
            .history
            .iter()
            .filter_map(|&(p, i, id)| {
                if p == pl {
                    f(i).map(|j| (p, j, id))
                } else {
                    Some((p, i, id))
                }
            })
            .collect();
    }

    /// Playlists were reordered, closed or inserted (`map[old] = new`, `None` = closed).
    pub fn remap_playlists(&mut self, map: &[Option<usize>]) {
        let f = |i: usize| map.get(i).copied().flatten();
        if let Some(n) = self.now.as_mut() {
            if let Some(p) = n.playlist {
                n.playlist = f(p);
                if n.playlist.is_none() {
                    n.item = None;
                }
            }
        }
        self.queue = self
            .queue
            .iter()
            .filter_map(|&(p, i)| f(p).map(|q| (q, i)))
            .collect();
        self.history = self
            .history
            .iter()
            .filter_map(|&(p, i, id)| f(p).map(|q| (q, i, id)))
            .collect();
    }

    /// Preferences › Output (§8.1): `Bit-perfect: yes` or `Bit-perfect: no (<reason>)`
    /// for the open output and the playing track; `eq` = equalizer enabled. The
    /// conditions are the README's: exclusive mode, volume 0 dB, ReplayGain off, EQ
    /// off, speed 1.00×, no crossfade, the file's own rate and channels and a device
    /// format that holds every source bit.
    pub fn bit_perfect_text(&self, eq: bool) -> String {
        use crate::audio::output::{bit_perfect, PathState, StreamHint};
        let dsd = self.dsd.as_ref().filter(|_| self.now.is_some());
        if let (Some(d), Some(dev)) = (dsd, self.device) {
            // DoP bypasses every DSP stage; a converted DSD track is not
            // bit-perfect whatever the settings.
            if dev.exclusive || d.dop {
                return match d.bit_perfect() {
                    Ok(()) => crate::t!("player.bit_perfect_dop", path = d.label()),
                    Err(reason) => crate::t!(
                        "player.bit_perfect_no",
                        reason = super::player::reason_text(reason)
                    ),
                };
            }
        }
        let verdict = match (self.device, &self.now) {
            (Some(d), _) if !d.exclusive => Err("shared mode"),
            (None, _) | (_, None) => Err("nothing is playing"),
            (Some(device), Some(now)) => {
                let i = &now.info;
                bit_perfect(&PathState {
                    device,
                    source: StreamHint {
                        rate: i.samplerate,
                        channels: i.channels,
                        mask: 0,
                        bits: if i.lossless { u32::from(i.bits) } else { 0 },
                    },
                    volume_db: self.volume_db,
                    replaygain: self.audio.replaygain != ReplayGainMode::Off,
                    eq,
                    speed: self.speed,
                    crossfade: self.audio.crossfade_ms > 0,
                })
            }
        };
        match verdict {
            Ok(()) => crate::t!("player.bit_perfect_yes").to_string(),
            Err(reason) => crate::t!(
                "player.bit_perfect_no",
                reason = super::player::reason_text(reason)
            ),
        }
    }

    /// Metadata of the playing stream (README §14.1): the ICY `StreamTitle`
    /// (`Artist - Title` is shown as `Artist – Title`, an empty one clears it) and
    /// the station name, which titles an untitled item (Add location…). Returns
    /// (title changed, item changed); `track` is the engine's item.
    pub fn set_stream_meta(
        &mut self,
        track: u32,
        name: Option<&str>,
        title: Option<&str>,
    ) -> (bool, bool) {
        let Some(n) = self.now.as_mut().filter(|n| n.track == track) else {
            return (false, false);
        };
        let mut title_changed = false;
        if let Some(raw) = title {
            let shown = match crate::radio::icy::split_artist_title(raw) {
                (Some(artist), title) => format!("{artist} \u{2013} {title}"),
                (None, title) => title,
            };
            let shown = (!shown.is_empty()).then_some(shown);
            if n.stream_title != shown {
                n.stream_title = shown;
                title_changed = true;
            }
        }
        let name = name.map(str::trim).filter(|s| !s.is_empty());
        let (Some(name), true) = (name, n.info.title.is_empty()) else {
            return (title_changed, false);
        };
        let mut t = (*n.info).clone();
        t.title = name.to_string();
        let id = self.store.upsert(t);
        if let (Some(arc), Some(n)) = (self.store.get(id).cloned(), self.now.as_mut()) {
            n.info = arc;
        }
        (true, true)
    }

    /// Total duration of a playlist in milliseconds. Cached while the playlist's
    /// revision, its length and the number of tracks stay the same, until
    /// [`Model::forget_durations`].
    pub fn playlist_duration(&self, p: &Playlist) -> u64 {
        let key = DurationKey {
            playlist: p as *const Playlist as usize,
            items: p.items.as_ptr() as usize,
            len: p.items.len(),
            rev: p.rev(),
            file_id: p.file_id,
            tracks: self.store.len(),
        };
        if let Some((k, total)) = self.durations.0.get() {
            if k == key {
                return total;
            }
        }
        let total = p
            .items
            .iter()
            .filter_map(|id| self.store.get(*id))
            .map(|t| t.duration_ms)
            .sum();
        self.durations.0.set(Some((key, total)));
        total
    }

    /// Drops the cached playlist duration: track lengths may have changed without
    /// a playlist revision (metadata replaced in the store). The main window does
    /// this whenever it repaints the playlist rows, which show that metadata.
    pub fn forget_durations(&self) {
        self.durations.0.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::convert::SampleFormat;
    use crate::audio::output::DeviceFormat;

    #[test]
    fn stream_meta_sets_the_title_and_names_untitled_items() {
        let mut m = Model::default();
        let id = m.store.upsert(TrackInfo {
            path: "http://radio.example/live".into(),
            ..TrackInfo::default()
        });
        let info = m.store.get(id).cloned().unwrap_or_default();
        m.now = Some(NowPlaying {
            playlist: None,
            item: None,
            track: id,
            info,
            position_ms: 0,
            duration_ms: 0,
            stream_title: None,
        });
        // Another item's metadata is ignored.
        assert_eq!(
            m.set_stream_meta(id + 1, Some("X"), Some("Y")),
            (false, false)
        );
        assert_eq!(
            m.set_stream_meta(
                id,
                Some(" Night Ferry FM "),
                Some("Aster Lane - Porch Light")
            ),
            (true, true)
        );
        let n = m
            .now
            .as_ref()
            .map(|n| (n.stream_title.clone(), n.info.title.clone()));
        assert_eq!(
            n,
            Some((
                Some("Aster Lane \u{2013} Porch Light".to_string()),
                "Night Ferry FM".to_string()
            ))
        );
        assert_eq!(
            m.store.get(id).map(|t| t.title.as_str()),
            Some("Night Ferry FM")
        );
        // Same title: nothing to repaint; a titled item keeps its title.
        assert_eq!(
            m.set_stream_meta(id, Some("Other"), Some("Aster Lane - Porch Light")),
            (false, false)
        );
        // Titles without an artist are shown as they are; an empty one clears it.
        assert_eq!(m.set_stream_meta(id, None, Some("News")), (true, false));
        assert_eq!(
            m.now
                .as_ref()
                .and_then(|n| n.stream_title.clone())
                .as_deref(),
            Some("News")
        );
        assert_eq!(m.set_stream_meta(id, None, Some("")), (true, false));
        assert_eq!(m.now.as_ref().and_then(|n| n.stream_title.clone()), None);
    }

    #[test]
    fn dsd_tracks_report_their_path() {
        use crate::audio::dop::DsdPath;
        let mut m = Model::demo(PlayStatus::Playing);
        m.volume_db = -12.0;
        let device = DeviceFormat {
            rate: 176_400,
            channels: 2,
            sample: SampleFormat::I32,
            exclusive: true,
        };
        m.device = Some(device);
        let mut path = DsdPath {
            token: 1,
            dsd_rate: 2_822_400,
            channels: 2,
            dop: true,
            rate: 176_400,
            fallback: None,
        };
        m.dsd = Some(path.clone());
        // DoP bypasses volume and every DSP stage.
        assert_eq!(
            m.bit_perfect_text(true),
            "Bit-perfect: yes (DSD64 \u{b7} DoP)"
        );
        path.dop = false;
        path.rate = 88_200;
        path.fallback = Some("unsupported DSD rate");
        m.dsd = Some(path);
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (DSD is converted to PCM)"
        );
        // In shared mode the general verdict comes first.
        m.device = Some(DeviceFormat {
            exclusive: false,
            ..device
        });
        assert_eq!(m.bit_perfect_text(false), "Bit-perfect: no (shared mode)");
    }

    #[test]
    fn bit_perfect_text_names_the_first_reason() {
        let mut m = Model::demo(PlayStatus::Playing);
        m.volume_db = 0.0;
        m.speed = 1.0;
        m.audio.replaygain = ReplayGainMode::Off;
        m.audio.crossfade_ms = 0;
        let info = m.now.as_ref().map(|n| n.info.clone());
        let Some(info) = info else {
            panic!("demo plays a track");
        };
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (nothing is playing)"
        );
        let exclusive = DeviceFormat {
            rate: info.samplerate,
            channels: info.channels,
            sample: SampleFormat::I32,
            exclusive: true,
        };
        m.device = Some(DeviceFormat {
            exclusive: false,
            ..exclusive
        });
        assert_eq!(m.bit_perfect_text(false), "Bit-perfect: no (shared mode)");
        m.device = Some(exclusive);
        assert_eq!(m.bit_perfect_text(false), "Bit-perfect: yes");
        assert_eq!(
            m.bit_perfect_text(true),
            "Bit-perfect: no (equalizer is on)"
        );
        m.volume_db = -2.9;
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (volume is not 0 dB)"
        );
        m.volume_db = 0.0;
        m.audio.replaygain = ReplayGainMode::Album;
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (ReplayGain is on)"
        );
        m.audio.replaygain = ReplayGainMode::Off;
        m.speed = 1.25;
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (speed is not 1.00\u{00D7})"
        );
        m.speed = 1.0;
        m.audio.crossfade_ms = 2000;
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (crossfade is on)"
        );
        m.audio.crossfade_ms = 0;
        m.device = Some(DeviceFormat {
            rate: info.samplerate * 2,
            ..exclusive
        });
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (sample rate is converted)"
        );
        m.now = None;
        m.device = Some(exclusive);
        assert_eq!(
            m.bit_perfect_text(false),
            "Bit-perfect: no (nothing is playing)"
        );
    }

    #[test]
    fn playlist_duration_is_cached_per_revision() {
        let mut m = Model::new();
        let track = |path: &str, ms: u64| TrackInfo {
            path: path.into(),
            duration_ms: ms,
            ..TrackInfo::default()
        };
        let a = m.store.upsert(track("C:\\m\\a.flac", 1_000));
        let b = m.store.upsert(track("C:\\m\\b.flac", 2_500));
        let total = |m: &Model| m.active_playlist().map(|p| m.playlist_duration(p));
        assert_eq!(total(&m), Some(0));
        if let Some(p) = m.active_playlist_mut() {
            p.items = vec![a, b, a];
            p.touch();
        }
        assert_eq!(total(&m), Some(4_500));
        // A new track in the store is noticed (the key holds the track count).
        let c = m.store.upsert(track("C:\\m\\c.flac", 500));
        if let Some(p) = m.active_playlist_mut() {
            p.items.push(c);
            p.touch();
        }
        assert_eq!(total(&m), Some(5_000));
        // Metadata replaced in place keeps the cached total until it is forgotten.
        m.store.upsert(track("C:\\m\\b.flac", 3_000));
        assert_eq!(total(&m), Some(5_000));
        m.forget_durations();
        assert_eq!(total(&m), Some(5_500));
        // Another playlist is another key.
        m.playlists.push(Playlist::with_items("Other", vec![c]));
        let other = m.playlists.get(1).map(|p| m.playlist_duration(p));
        assert_eq!(other, Some(500));
        assert_eq!(total(&m), Some(5_500));
    }
}
