//! The track description the library-wide checks ([`super::duplicates`],
//! [`super::consistency`]) take: plain values borrowed from the caller, so 150,000
//! records cost no copies. [`TrackRecord::from_track`] fills one from a
//! [`TrackInfo`] (a `tracks` row with its stats, as `library::db` returns them).

use crate::library::track::TrackInfo;

/// One library track. Text fields hold the tag values as stored (empty = not set);
/// numbers use 0 for "not set".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrackRecord<'a> {
    /// File path; the folder is everything before the last `\` or `/`.
    pub path: &'a str,
    pub title: &'a str,
    pub artist: &'a str,
    pub album_artist: &'a str,
    pub album: &'a str,
    /// Date tag as stored (`2001`, `2001-05-01`, `05/01/2001`, …).
    pub date: &'a str,
    pub genre: &'a str,
    pub track_no: u32,
    pub track_total: u32,
    pub disc_no: u32,
    pub disc_total: u32,
    /// Length; 0 = unknown (such tracks are never duplicates).
    pub duration_ms: u64,
    /// Display name of the codec (`FLAC`, `MP3`, …).
    pub codec: &'a str,
    pub bitrate_kbps: u32,
    pub sample_rate: u32,
    /// Bits per sample of a lossless file, 0 for lossy ones.
    pub bits: u16,
    pub lossless: bool,
    /// 1–5 stars, 0 = not rated.
    pub rating: u8,
    pub play_count: u32,
    /// Number of filled tag fields: the better-tagged duplicate is the better keeper
    /// ([`tag_count`] counts them for a [`TrackInfo`]).
    pub tag_count: u32,
    /// Cover art is available for the track: embedded, or a cover file in its folder —
    /// as the caller determines.
    pub has_cover: bool,
}

impl<'a> TrackRecord<'a> {
    /// The record of a library track. `has_cover` is the embedded-art flag (`has_art`);
    /// set it yourself when cover files in the folder should count too.
    pub fn from_track(t: &'a TrackInfo) -> TrackRecord<'a> {
        TrackRecord {
            path: &t.path,
            title: &t.title,
            artist: &t.artist,
            album_artist: &t.album_artist,
            album: &t.album,
            date: &t.date,
            genre: &t.genre,
            track_no: t.track_no,
            track_total: t.track_total,
            disc_no: t.disc_no,
            disc_total: t.disc_total,
            duration_ms: t.duration_ms,
            codec: &t.codec,
            bitrate_kbps: t.bitrate,
            sample_rate: t.samplerate,
            bits: t.bits,
            lossless: t.lossless,
            rating: t.rating,
            play_count: t.play_count,
            tag_count: tag_count(t),
            has_cover: t.has_art,
        }
    }

    /// The folder of [`TrackRecord::path`] (empty for a bare file name).
    pub fn folder(&self) -> &'a str {
        match self.path.rfind(['\\', '/']) {
            Some(i) => &self.path[..i],
            None => "",
        }
    }
}

/// Filled tag fields of `t`: title, artist, album artist, album, date, genre, comment,
/// track / disc number and total, track and album ReplayGain, cover art and lyrics.
pub fn tag_count(t: &TrackInfo) -> u32 {
    let texts = [
        &t.title,
        &t.artist,
        &t.album_artist,
        &t.album,
        &t.date,
        &t.genre,
        &t.comment,
    ];
    let numbers = [t.track_no, t.track_total, t.disc_no, t.disc_total];
    let flags = [
        t.rg_track_gain.is_some(),
        t.rg_album_gain.is_some(),
        t.has_art,
        t.has_lyrics,
    ];
    let n = texts.iter().filter(|s| !s.trim().is_empty()).count()
        + numbers.iter().filter(|&&v| v > 0).count()
        + flags.iter().filter(|&&f| f).count();
    n as u32
}
