//! Scrobble tracking (§16): feeds the playing track to the listening-time
//! tracker and hands "now playing" and scrobble events to the window layer,
//! which passes them to the scrobbler thread.

use super::Controller;
use crate::app::model::PlayStatus;
use crate::integrations::scrobble::{Sample, ScrobbleEvent, ScrobbleItem, Tracked};
use crate::library::track::TrackInfo;

impl Controller {
    /// Runs with every position update (after the play count check).
    pub(super) fn track_scrobble(&mut self) {
        let Some(n) = self.m.now.as_ref() else {
            self.scrobbling.reset();
            return;
        };
        let sample = Sample {
            track: n.track,
            serial: self.player.serial(),
            position_ms: n.position_ms,
            duration_ms: n.duration_ms,
            playing: self.m.status == PlayStatus::Playing,
        };
        let Some(item) = scrobble_item(&n.info, n.duration_ms) else {
            self.scrobbling.reset();
            return;
        };
        let now = crate::sys::time::unix_now();
        match self.scrobbling.sample(sample, now) {
            Some(Tracked::NowPlaying) => {
                self.fx
                    .scrobble
                    .push(ScrobbleEvent::NowPlaying(ScrobbleItem {
                        timestamp: now,
                        ..item
                    }))
            }
            Some(Tracked::Scrobble { started_at }) => {
                self.fx.scrobble.push(ScrobbleEvent::Scrobble(ScrobbleItem {
                    timestamp: started_at,
                    ..item
                }))
            }
            None => {}
        }
    }
}

/// What the services get for `info` (timestamp left 0). Radio streams are not
/// sent (no duration; an ICY title is not a reliable artist and title), nor are
/// tracks without an artist or a title (Last.fm needs both).
pub(crate) fn scrobble_item(info: &TrackInfo, duration_ms: u64) -> Option<ScrobbleItem> {
    let (artist, title) = (info.artist.trim(), info.title.trim());
    if info.is_stream() || artist.is_empty() || title.is_empty() {
        return None;
    }
    Some(ScrobbleItem {
        artist: artist.to_string(),
        title: title.to_string(),
        album: info.album.trim().to_string(),
        album_artist: info.album_artist.trim().to_string(),
        track_no: (info.track_no > 0).then_some(info.track_no),
        duration_s: u32::try_from(duration_ms.saturating_add(500) / 1000).unwrap_or(u32::MAX),
        timestamp: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_need_artist_and_title_and_no_stream() {
        let info = TrackInfo {
            path: r"C:\Music\a.flac".into(),
            title: " Harbour Lights ".into(),
            artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            track_no: 3,
            ..TrackInfo::default()
        };
        let item = scrobble_item(&info, 295_600).unwrap();
        assert_eq!(item.title, "Harbour Lights");
        assert_eq!(item.album_artist, "");
        assert_eq!(item.track_no, Some(3));
        assert_eq!(item.duration_s, 296);
        let no_number = TrackInfo {
            track_no: 0,
            ..info.clone()
        };
        assert_eq!(scrobble_item(&no_number, 0).unwrap().track_no, None);
        for bad in [
            TrackInfo {
                artist: " ".into(),
                ..info.clone()
            },
            TrackInfo {
                title: String::new(),
                ..info.clone()
            },
            TrackInfo {
                path: "https://radio.example/stream".into(),
                ..info.clone()
            },
        ] {
            assert_eq!(scrobble_item(&bad, 200_000), None);
        }
    }
}
