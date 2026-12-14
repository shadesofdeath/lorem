//! What a disc's tracks are called: from MusicBrainz (a release found by disc
//! ID), else from the CD-Text, else `Track 01`… — and the playlist items made
//! from it.

use super::access::Session;
use super::cdtext::CdText;
use super::toc::Toc;
use super::uri::CdUri;
use crate::library::track::TrackInfo;
use crate::tags::musicbrainz::{DiscRelease, Release};

/// Where the names came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MetaSource {
    #[default]
    None,
    CdText,
    MusicBrainz,
}

/// One track's names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackMeta {
    pub number: u8,
    pub title: String,
    pub artist: String,
    pub isrc: String,
    /// MusicBrainz track and recording MBIDs.
    pub mb_track: String,
    pub mb_recording: String,
}

/// A disc's names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscMeta {
    pub album: String,
    pub album_artist: String,
    pub date: String,
    pub genre: String,
    pub disc_no: u32,
    pub disc_total: u32,
    /// One per audio track, in order.
    pub tracks: Vec<TrackMeta>,
    pub source: MetaSource,
    /// MusicBrainz release and release group MBIDs.
    pub release_id: String,
    pub release_group_id: String,
    pub barcode: String,
}

impl DiscMeta {
    /// Track numbers only.
    pub fn blank(toc: &Toc) -> DiscMeta {
        DiscMeta {
            tracks: toc
                .audio_tracks()
                .map(|t| TrackMeta {
                    number: t.number,
                    ..TrackMeta::default()
                })
                .collect(),
            ..DiscMeta::default()
        }
    }

    /// From the CD-Text (blank when it has no titles).
    pub fn from_cd_text(toc: &Toc, text: &CdText) -> DiscMeta {
        let mut meta = DiscMeta::blank(toc);
        if text.is_empty() {
            return meta;
        }
        meta.source = MetaSource::CdText;
        meta.album = text.album.title.clone();
        meta.album_artist = text.album.performer.clone();
        meta.genre = text.genre.clone();
        meta.barcode = text.album.code.clone();
        for t in &mut meta.tracks {
            if let Some(item) = text.track(t.number) {
                t.title = item.title.clone();
                t.artist = item.performer.clone();
                t.isrc = item.code.clone();
            }
        }
        meta
    }

    /// From medium `medium` of a MusicBrainz release: the medium's tracks in
    /// order give the audio tracks' names (as many as both have).
    pub fn from_release(toc: &Toc, release: &Release, medium: usize) -> DiscMeta {
        let mut meta = DiscMeta::blank(toc);
        meta.source = MetaSource::MusicBrainz;
        meta.album = release.title.clone();
        meta.album_artist = release.artist.clone();
        meta.date = release.date.clone().unwrap_or_default();
        meta.genre = release.genres.first().cloned().unwrap_or_default();
        meta.release_id = release.id.clone();
        meta.release_group_id = release.release_group_id.clone().unwrap_or_default();
        meta.barcode = release.barcode.clone().unwrap_or_default();
        meta.disc_total = u32::try_from(release.media.len()).unwrap_or(0);
        let Some(m) = release.media.get(medium) else {
            return meta;
        };
        meta.disc_no = m.position;
        if let Some(title) = m.title.as_deref().filter(|t| !t.is_empty()) {
            if meta.disc_total > 1 {
                meta.album = format!("{} ({title})", release.title);
            }
        }
        for (t, mb) in meta.tracks.iter_mut().zip(&m.tracks) {
            t.title = mb.title.clone();
            t.artist = mb.artist.clone();
            t.isrc = mb.isrcs.first().cloned().unwrap_or_default();
            t.mb_track = mb.id.clone();
            t.mb_recording = mb.recording_id.clone();
        }
        meta
    }

    pub fn from_disc_release(toc: &Toc, d: &DiscRelease) -> DiscMeta {
        DiscMeta::from_release(toc, &d.release, d.medium)
    }

    pub fn track(&self, number: u8) -> Option<&TrackMeta> {
        self.tracks.iter().find(|t| t.number == number)
    }

    /// The artist of track `number`: its own, else the album's.
    pub fn artist_of(&self, number: u8) -> String {
        match self.track(number) {
            Some(t) if !t.artist.trim().is_empty() => t.artist.clone(),
            _ => self.album_artist.clone(),
        }
    }

    /// The title of track `number`, else `Track 03`.
    pub fn title_of(&self, number: u8) -> String {
        match self.track(number) {
            Some(t) if !t.title.trim().is_empty() => t.title.clone(),
            _ => default_title(number),
        }
    }

    /// The playlist item of track `number` of `session`'s disc.
    pub fn track_info(&self, session: &Session, number: u8) -> TrackInfo {
        self.track_info_for(session.letter, &session.toc, &session.disc_id, number)
    }

    pub fn track_info_for(&self, letter: char, toc: &Toc, disc_id: &str, number: u8) -> TrackInfo {
        let artist = self.artist_of(number);
        let album_artist = if self.album_artist.trim().is_empty() {
            String::new()
        } else {
            self.album_artist.clone()
        };
        TrackInfo {
            path: CdUri::new(letter, number, disc_id).to_string(),
            title: self.title_of(number),
            artist,
            album_artist,
            album: self.album.clone(),
            date: self.date.clone(),
            genre: self.genre.clone(),
            track_no: u32::from(number),
            track_total: u32::try_from(toc.audio_count()).unwrap_or(0),
            disc_no: self.disc_no,
            disc_total: self.disc_total,
            duration_ms: toc.duration_ms(number),
            codec: "CDDA".into(),
            bitrate: 1_411,
            samplerate: super::RATE,
            channels: 2,
            bits: 16,
            lossless: true,
            added: crate::sys::time::unix_now(),
            ..TrackInfo::default()
        }
    }
}

/// `Track 03` in the interface language.
pub fn default_title(number: u8) -> String {
    crate::t!("cd.track_title", number = format!("{number:02}"))
}

/// A canned MusicBrainz disc ID response for the demo disc
/// ([`super::drive::MockDisc::demo`]): two releases, the first with the disc
/// ID on its medium. Used by the tests and the snapshots.
pub fn demo_disc_json(disc_id: &str) -> String {
    let track = |id: &str, n: u32, title: &str, ms: u32| {
        format!(
            r#"{{"id":"{id}","position":{n},"number":"{n}","title":"{title}","length":{ms},
               "recording":{{"id":"{id}","title":"{title}","isrcs":["GBXYZ26000{n:02}"]}}}}"#
        )
    };
    let tracks = [
        track(
            "11111111-1111-4111-8111-111111111101",
            1,
            "Harbour Lights",
            12_000,
        ),
        track(
            "11111111-1111-4111-8111-111111111102",
            2,
            "Undertow",
            16_000,
        ),
        track(
            "11111111-1111-4111-8111-111111111103",
            3,
            "Pilot Light",
            10_000,
        ),
    ]
    .join(",");
    let release = |id: &str, date: &str, country: &str, disc: &str| {
        format!(
            r#"{{"id":"{id}","title":"Low Tide Radio","status":"Official","date":"{date}",
               "country":"{country}","barcode":"0123456789012",
               "artist-credit":[{{"name":"Northern Static","artist":{{"id":"22222222-2222-4222-8222-222222222222","name":"Northern Static"}}}}],
               "release-group":{{"id":"33333333-3333-4333-8333-333333333333","primary-type":"Album"}},
               "label-info":[{{"catalog-number":"NS-001","label":{{"name":"Quiet Harbour"}}}}],
               "media":[{{"position":1,"format":"CD","discs":[{disc}],"track-count":3,"tracks":[{tracks}]}}]}}"#
        )
    };
    let exact = format!(r#"{{"id":"{disc_id}"}}"#);
    format!(
        r#"{{"id":"{disc_id}","sectors":2850,"releases":[{},{}]}}"#,
        release(
            "44444444-4444-4444-8444-444444444444",
            "2019-03-08",
            "GB",
            &exact
        ),
        release(
            "55555555-5555-4555-8555-555555555555",
            "2021-11-19",
            "XE",
            ""
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::super::drive::MockDisc;
    use super::*;
    use crate::net::http::MockHttp;
    use crate::tags::musicbrainz;

    #[test]
    fn cd_text_names_the_tracks() {
        let disc = MockDisc::demo();
        let meta = DiscMeta::from_cd_text(&disc.toc, &disc.cd_text);
        assert_eq!(meta.source, MetaSource::CdText);
        assert_eq!(meta.album, "Low Tide Radio");
        assert_eq!(meta.title_of(2), "Undertow");
        assert_eq!(meta.artist_of(3), "Northern Static");
        let info = meta.track_info_for('D', &disc.toc, "abc", 2);
        assert_eq!(info.path, "cdda://D:/2?disc=abc");
        assert_eq!((info.track_no, info.track_total), (2, 3));
        assert_eq!(info.duration_ms, 16_000);
        assert!(info.is_cdda() && !info.is_stream());
    }

    #[test]
    fn blank_discs_get_numbered_titles() {
        let disc = MockDisc::new(&[100, 100], 1);
        let meta = DiscMeta::from_cd_text(&disc.toc, &disc.cd_text);
        assert_eq!(meta.source, MetaSource::None);
        assert_eq!(meta.title_of(2), "Track 02");
        let tr = crate::i18n::text_in(crate::i18n::Lang::Tr, "cd.track_title");
        assert_eq!(crate::i18n::format(tr, &[("number", &"02")]), "Parça 02");
    }

    #[test]
    fn musicbrainz_disc_lookup_through_the_mock() {
        let disc = MockDisc::demo();
        let id = super::super::discid::musicbrainz_id(&disc.toc);
        let toc = super::super::discid::musicbrainz_toc(&disc.toc);
        let http = MockHttp::new();
        http.on(
            &format!("{}/discid/", crate::art::musicbrainz::API_ROOT),
            200,
            &demo_disc_json(&id),
        );
        let found = musicbrainz::lookup_disc(&http, &id, &toc, 3).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].release.country.as_deref(), Some("GB"));
        let req = &http.requests()[0];
        assert!(
            req.url.contains(&format!("/discid/{id}?toc=1%203%20")),
            "{}",
            req.url
        );
        assert!(req.url.contains("cdstubs=no"));
        assert!(req
            .header_value("User-Agent")
            .is_some_and(|u| u.starts_with("Lorem/")));
        let meta = DiscMeta::from_disc_release(&disc.toc, &found[0]);
        assert_eq!(meta.source, MetaSource::MusicBrainz);
        assert_eq!(meta.title_of(1), "Harbour Lights");
        assert_eq!(meta.album_artist, "Northern Static");
        assert_eq!(meta.date, "2019-03-08");
        assert_eq!(meta.disc_no, 1);
        assert_eq!(meta.track(3).unwrap().isrc, "GBXYZ2600003");
        assert_eq!(meta.release_id, "44444444-4444-4444-8444-444444444444");
        // Unknown disc: no releases.
        let http = MockHttp::new();
        http.on(crate::art::musicbrainz::API_ROOT, 404, "{}");
        assert!(musicbrainz::lookup_disc(&http, &id, &toc, 3)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_disc_medium_is_picked_by_disc_id_then_track_count() {
        let json = r#"{"releases":[
            {"id":"66666666-6666-4666-8666-666666666666","title":"Box",
             "media":[
               {"position":1,"format":"CD","track-count":2,"tracks":[]},
               {"position":2,"format":"CD","track-count":3,"tracks":[]},
               {"position":3,"format":"CD","track-count":3,"discs":[{"id":"DISC"}],"tracks":[]}]},
            {"id":"77777777-7777-4777-8777-777777777777","title":"Other",
             "media":[
               {"position":1,"format":"Vinyl","track-count":3,"tracks":[]},
               {"position":2,"format":"CD","track-count":3,"tracks":[]}]}]}"#;
        let found = musicbrainz::parse_disc(json, "DISC", 3).unwrap();
        assert_eq!(found[0].medium, 2);
        assert_eq!(found[1].medium, 1);
        let found = musicbrainz::parse_disc(json, "NONE", 3).unwrap();
        assert_eq!(found[0].medium, 1, "the first CD with three tracks");
    }
}
