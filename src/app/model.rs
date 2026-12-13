//! Domain state shared by the window, the snapshot renderer and the commands.

use crate::library::store::TrackStore;
use crate::library::track::TrackInfo;
use crate::playlist::model::Playlist;
use std::sync::Arc;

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
}

impl Order {
    pub const ALL: [Order; 4] = [
        Order::Default,
        Order::RepeatPlaylist,
        Order::RepeatTrack,
        Order::Shuffle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Order::Default => "Default",
            Order::RepeatPlaylist => "Repeat playlist",
            Order::RepeatTrack => "Repeat track",
            Order::Shuffle => "Shuffle",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Order::Default => "default",
            Order::RepeatPlaylist => "repeat_playlist",
            Order::RepeatTrack => "repeat_track",
            Order::Shuffle => "shuffle",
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
    /// Queue entries: (playlist index, item index).
    pub queue: Vec<(usize, usize)>,
    pub stop_after_current: bool,
    pub cursor_follows_playback: bool,
    /// Played items (playlist, item, track id), oldest first: Previous in Shuffle.
    pub history: Vec<(usize, usize, u32)>,
    /// Counts track starts (lets callers tell a restart from a resume).
    pub starts: u64,
}

impl Model {
    pub fn new() -> Model {
        Model {
            store: TrackStore::new(),
            playlists: vec![Playlist::new("Default")],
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
            queue: Vec::new(),
            stop_after_current: false,
            cursor_follows_playback: true,
            history: Vec::new(),
            starts: 0,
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

    /// Total duration of a playlist in milliseconds.
    pub fn playlist_duration(&self, p: &Playlist) -> u64 {
        p.items
            .iter()
            .filter_map(|id| self.store.get(*id))
            .map(|t| t.duration_ms)
            .sum()
    }
}
