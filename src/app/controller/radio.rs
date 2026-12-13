//! Radio stations in playlists (README §14.1–14.3): playing a station in the
//! "Radio" playlist, adding one to the current playlist, the favourites of the
//! tree's Radio branch.

use super::Controller;
use crate::library::track::TrackInfo;
use crate::playlist::model::Kind;
use crate::radio::browser::Station;
use crate::sys::d2d::Gfx;

/// The playlist stations started from the Radio browser and the tree play in
/// (README §14.2: without touching the active playlist), as named in English.
/// A new one is named in the interface language ([`radio_playlist_name`]).
pub const RADIO_PLAYLIST: &str = "Radio";

/// Name of a new "Radio" playlist, in the interface language (§18).
pub fn radio_playlist_name() -> &'static str {
    crate::t!("playlist.radio")
}

/// True for the "Radio" playlist's name in any interface language: it may have
/// been made before a language change.
fn is_radio_playlist(name: &str) -> bool {
    name == RADIO_PLAYLIST
        || [crate::i18n::Lang::En, crate::i18n::Lang::Tr]
            .iter()
            .any(|&l| crate::i18n::text_in(l, "playlist.radio") == name)
}

/// The playlist item of `s`: its stream URL titled with the station name.
pub fn station_track(s: &Station) -> TrackInfo {
    TrackInfo {
        path: s.stream_url().to_string(),
        title: s.name.trim().to_string(),
        codec: s.codec.trim().to_uppercase(),
        bitrate: s.bitrate,
        added: crate::sys::time::unix_now(),
        ..TrackInfo::default()
    }
}

/// HLS stations cannot be played (README §3, §14.1).
fn is_hls(s: &Station) -> bool {
    s.hls || crate::radio::icy::is_hls_url(s.stream_url())
}

impl Controller {
    /// New favourite stations (radio service): the tree's Radio branch follows.
    pub fn set_radio_favorites(&mut self, favs: Vec<Station>) {
        self.radio_favs = favs;
        let radio = self.radio_pairs();
        self.u.tree.set_radio(&radio);
        self.clamp_tree_scroll();
        self.dirty_tree();
    }

    /// A stream item started playing: its URL goes to the radio service, which
    /// counts it when it belongs to a known station.
    pub(super) fn note_stream_start(&mut self) {
        if self.m.status != crate::app::model::PlayStatus::Playing {
            return;
        }
        if let Some(n) = self.m.now.as_ref().filter(|n| n.info.is_stream()) {
            self.fx.stream_started = Some(n.info.path.clone());
        }
    }

    /// (uuid, name) of the favourites for the tree.
    pub(super) fn radio_pairs(&self) -> Vec<(String, String)> {
        self.radio_favs
            .iter()
            .map(|s| (s.uuid.clone(), s.name.trim().to_string()))
            .collect()
    }

    /// Plays `s` as the only item of the "Radio" playlist (made if missing, then
    /// shown). False for HLS stations (a status message says why).
    pub fn play_station(&mut self, gfx: &Gfx, s: &Station) -> bool {
        if is_hls(s) {
            self.message(crate::t!("radio.hls_unsupported"));
            return false;
        }
        let id = self.m.store.upsert(station_track(s));
        let existing = self
            .m
            .playlists
            .iter()
            .position(|p| is_radio_playlist(&p.name) && p.kind == Kind::Normal);
        match existing {
            Some(i) => {
                self.set_active_tab(gfx, i);
                self.replace_items(i, &[id]);
                if let Some(p) = self.m.playlists.get_mut(i) {
                    p.scroll_y = 0;
                }
            }
            None => self.new_playlist(gfx, radio_playlist_name(), vec![id]),
        }
        self.play_row(gfx, 0);
        self.fx.radio_played = Some(s.clone());
        self.redraw_all();
        true
    }

    /// Appends `s` to the current playlist (Radio browser › Add to current playlist).
    pub fn add_station(&mut self, gfx: &Gfx, s: &Station) {
        if is_hls(s) {
            self.message(crate::t!("radio.hls_unsupported"));
            return;
        }
        let id = self.m.store.upsert(station_track(s));
        let pl = self.editable_target(gfx);
        let end = self.m.playlists.get(pl).map_or(0, |p| p.len());
        self.insert_items(pl, end, &[id]);
        self.redraw_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_items_carry_name_codec_and_url() {
        let s = Station {
            uuid: "u".into(),
            name: " Night Ferry FM ".into(),
            url: "http://a.example/s".into(),
            url_resolved: "http://a.example/s.mp3".into(),
            codec: "mp3".into(),
            bitrate: 128,
            ..Station::default()
        };
        let t = station_track(&s);
        assert_eq!(t.path, "http://a.example/s.mp3");
        assert_eq!(t.title, "Night Ferry FM");
        assert_eq!((t.codec.as_str(), t.bitrate), ("MP3", 128));
        assert!(t.is_stream());
        let hls = Station {
            url: "http://a.example/live.m3u8".into(),
            ..s.clone()
        };
        assert!(!is_hls(&s));
        assert!(is_hls(&Station {
            url_resolved: String::new(),
            ..hls
        }));
    }
}
