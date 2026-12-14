//! Audio CDs in playlists (Faz 39): a disc plays in the "Audio CD" playlist,
//! which it replaces each time (as stations do the Radio one); names found
//! later (another MusicBrainz release chosen) update its items in place.

use super::Controller;
use crate::library::track::TrackInfo;
use crate::playlist::model::Kind;
use crate::sys::d2d::Gfx;

/// Name of a new "Audio CD" playlist, in the interface language (§18).
pub fn cd_playlist_name() -> &'static str {
    crate::t!("playlist.audio_cd")
}

/// True for the "Audio CD" playlist's name in any interface language.
fn is_cd_playlist(name: &str) -> bool {
    [crate::i18n::Lang::En, crate::i18n::Lang::Tr]
        .iter()
        .any(|&l| crate::i18n::text_in(l, "playlist.audio_cd") == name)
}

impl Controller {
    /// Playback › Play audio CD: `tracks` (in disc order) become the "Audio
    /// CD" playlist, which comes to the front, and the first one plays.
    pub fn play_cd(&mut self, gfx: &Gfx, tracks: Vec<TrackInfo>) {
        if tracks.is_empty() {
            return;
        }
        let ids: Vec<u32> = tracks.into_iter().map(|t| self.m.store.upsert(t)).collect();
        let existing = self
            .m
            .playlists
            .iter()
            .position(|p| is_cd_playlist(&p.name) && p.kind == Kind::Normal);
        match existing {
            Some(i) => {
                self.set_active_tab(gfx, i);
                self.replace_items(i, &ids);
                if let Some(p) = self.m.playlists.get_mut(i) {
                    p.scroll_y = 0;
                }
            }
            None => self.new_playlist(gfx, cd_playlist_name(), ids),
        }
        self.play_row(gfx, 0);
        self.redraw_all();
    }

    /// New names for a disc's tracks (the same `cdda://` locations): every
    /// playlist showing them, and the track playing, show the new ones.
    pub fn cd_names(&mut self, tracks: Vec<TrackInfo>) {
        let mut playing = None;
        for t in tracks {
            let path = t.path.clone();
            let id = self.m.store.upsert(t);
            if self.m.now.as_ref().is_some_and(|n| n.info.path == path) {
                playing = Some(id);
            }
        }
        if let (Some(id), Some(now)) = (playing, self.m.now.as_mut()) {
            if let Some(t) = self.m.store.get(id) {
                now.info = std::sync::Arc::clone(t);
            }
        }
        self.u.invalidate_lists();
        self.redraw_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{Model, PlayStatus};
    use crate::cd::access::Session;
    use crate::cd::drive::{MockDisc, MockDrive};
    use crate::cd::meta::DiscMeta;
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};

    fn demo_tracks() -> Vec<TrackInfo> {
        let disc = MockDisc::demo();
        let session = Session::read(Box::new(MockDrive::new('D', Some(disc)))).unwrap();
        let meta = DiscMeta::from_cd_text(&session.toc, &session.cd_text);
        session
            .toc
            .audio_tracks()
            .map(|t| meta.track_info(&session, t.number))
            .collect()
    }

    /// An `.m3u8` of the playlist keeps the `cdda://` items (with a base
    /// folder they are not made relative) and their names.
    #[test]
    fn cd_items_round_trip_through_m3u8() {
        use crate::playlist::format::{parse_m3u, write_m3u8};
        use crate::playlist::persist::{entry_for, stub_track};
        let tracks = demo_tracks();
        let entries: Vec<_> = tracks.iter().map(entry_for).collect();
        let base = std::path::Path::new(r"C:\Users\x\Music");
        let text = write_m3u8(&entries, Some(base), true);
        assert!(text.contains("cdda://D:/2?disc="), "{text}");
        let back = parse_m3u(&text, Some(base));
        assert_eq!(back.len(), 3);
        for (t, e) in tracks.iter().zip(&back) {
            let stub = stub_track(e);
            assert_eq!(stub.path, t.path);
            assert_eq!(stub.title, t.title);
            assert_eq!(stub.artist, t.artist);
            assert_eq!(stub.duration_ms / 1000, t.duration_ms / 1000);
            assert!(stub.is_cdda());
            assert_eq!(
                crate::cd::uri::parse(&stub.path).unwrap().track,
                t.track_no as u8
            );
        }
    }

    #[test]
    fn a_disc_plays_in_its_own_playlist_that_it_replaces() {
        let gfx = Gfx::new().unwrap();
        let mut c = Controller::new(
            Model::demo(PlayStatus::Stopped),
            UiState::new(ThemeMode::Light, SystemTheme::default()),
        );
        c.layout(&gfx, 1280, 769);
        let before = c.m.playlists.len();
        c.play_cd(&gfx, demo_tracks());
        assert_eq!(c.m.playlists.len(), before + 1);
        let p = c.m.active_playlist().unwrap();
        assert_eq!(p.name, "Audio CD");
        assert_eq!(p.items.len(), 3);
        let first = c.m.store.get(p.items[0]).unwrap();
        assert_eq!(first.title, "Harbour Lights");
        assert!(first.is_cdda() && !first.is_stream());
        // The same disc again: the playlist is reused, not doubled.
        c.play_cd(&gfx, demo_tracks());
        assert_eq!(c.m.playlists.len(), before + 1);
        assert_eq!(c.m.active_playlist().unwrap().items.len(), 3);
        // Names found later replace the CD-Text ones in place.
        let mut renamed = demo_tracks();
        renamed[1].title = "Undertow (Remastered)".into();
        let ids = c.m.active_playlist().unwrap().items.clone();
        c.cd_names(renamed);
        assert_eq!(c.m.active_playlist().unwrap().items, ids);
        assert_eq!(
            c.m.store.get(ids[1]).unwrap().title,
            "Undertow (Remastered)"
        );
    }
}
