//! Similar-artist radio (Faz 29), controller side: which track seeds a radio
//! and what happens when the window's worker has built it
//! ([`crate::app::artist_radio`]).

use super::library::SendMode;
use super::Controller;
use crate::app::artist_radio::{seed_artist, Radio, Source};
use crate::library::track::TrackInfo;
use crate::sys::d2d::Gfx;

/// Window message: the radio asked for is built.
pub const APP_ARTIST_RADIO: u32 = 29;

impl Controller {
    /// Playback › Artist radio (the playing track) or the row menu's (the
    /// focused / first selected row): asks the window to build the radio.
    pub(super) fn start_artist_radio(&mut self, from_selection: bool) {
        let seed = if from_selection {
            self.selected_track()
        } else {
            self.m
                .now
                .as_ref()
                .map(|n| TrackInfo::clone(&n.info))
                .or_else(|| self.selected_track())
        };
        let Some(seed) = seed.filter(|t| !t.is_stream()) else {
            self.message(crate::t!("main.radio_no_seed").to_string());
            return;
        };
        let artist = seed_artist(&seed);
        if artist.is_empty() {
            self.message(crate::t!("main.radio_no_artist").to_string());
            return;
        }
        self.message(crate::t!("main.radio_building", artist = artist));
        self.fx.artist_radio = Some(seed);
    }

    /// The focused (else first selected) row's track of the active playlist.
    fn selected_track(&self) -> Option<TrackInfo> {
        let p = self.m.active_playlist()?;
        let i = p
            .focus
            .filter(|&f| p.is_selected(f))
            .or_else(|| p.first_selected())?;
        let id = *p.items.get(i)?;
        self.m.store.get(id).map(|t| TrackInfo::clone(t))
    }

    /// The radio is built: a new playlist "Radio: artist" that starts playing.
    pub fn artist_radio_ready(&mut self, gfx: &Gfx, radio: Radio) {
        if let Some(e) = &radio.error {
            crate::log_error!("artist radio: {e}");
        }
        if radio.tracks.is_empty() {
            self.message(crate::t!("main.radio_empty", artist = radio.artist));
            return;
        }
        let n = radio.tracks.len();
        let name = crate::t!("main.radio_playlist", artist = radio.artist);
        self.send_tracks_as(gfx, radio.tracks, SendMode::New, &name);
        self.play_row(gfx, 0);
        let text = match radio.source {
            Source::LastFm => crate::tn!("main.radio_ready_lastfm", n, artist = radio.artist),
            Source::Library => crate::tn!("main.radio_ready_library", n, artist = radio.artist),
        };
        self.message(text);
    }
}
