//! Similar-artist radio (Faz 29): a playlist of a track's artist and the
//! library artists most like it, in smart-shuffle order.
//!
//! The work runs on a short-lived thread ([`run`]): the library's tracks come
//! from a database connection of its own; the similar artists from Last.fm when
//! the user turned Last.fm on and a key is available (the request carries only
//! the artist's name and the key), else — and when Last.fm fails or knows no
//! library artist — from the library alone ([`similar::rank_local`]: genres, era,
//! plays). [`build`] is the pure part.

use crate::integrations::similar::{
    self, ArtistProfile, RadioOptions, RadioSeed, SimilarArtist, MIN_INTERVAL_MS,
};
use crate::library::db::{split_values, Db};
use crate::library::track::TrackInfo;
use crate::net::http::Http;
use crate::net::limit::RateLimiter;
use crate::playlist::smart_shuffle::{self, Candidate};
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Tracks in a radio playlist.
pub const RADIO_LEN: usize = 50;

/// Where the similar artists came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    LastFm,
    Library,
}

/// A radio ready to play: its seed artist and tracks (empty: nothing found).
#[derive(Clone, Debug, PartialEq)]
pub struct Radio {
    pub artist: String,
    pub tracks: Vec<TrackInfo>,
    pub source: Source,
    /// The library could not be read (the reason, for the log).
    pub error: Option<String>,
}

/// The artist a radio of `t` is named after: the artist tag's first value,
/// else the album artist's.
pub fn seed_artist(t: &TrackInfo) -> String {
    let tag = if t.artist.trim().is_empty() {
        &t.album_artist
    } else {
        &t.artist
    };
    split_values(tag)
        .first()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The radio of `seed` from the library's `tracks`: up to [`RADIO_LEN`] tracks of
/// the seed's artist and the similar artists (`online`: Last.fm's answer; `None`
/// or no library match → ranked from the library), the seed track itself left
/// out, artists and albums kept apart. Deterministic for `rng_seed`.
pub fn build(
    tracks: &[TrackInfo],
    seed: &TrackInfo,
    online: Option<&[SimilarArtist]>,
    now: i64,
    rng_seed: u64,
) -> Radio {
    let artist = seed_artist(seed);
    let names = similar::radio_artists(tracks.iter());
    let mut source = Source::Library;
    let mut matches = Vec::new();
    if let Some(list) = online.filter(|l| !l.is_empty()) {
        matches = similar::match_library(list, &names);
        if !matches.is_empty() {
            source = Source::LastFm;
        }
    }
    if matches.is_empty() {
        matches = local_ranks(tracks, &names, &artist);
    }
    let similar_keys = similar::similar_keys(&matches, &names);
    let cands: Vec<Candidate> = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| Candidate::from_track(i as i64, t, t.skip_count))
        .collect();
    let seed_at = tracks
        .iter()
        .position(|t| t.subsong == seed.subsong && t.path.eq_ignore_ascii_case(&seed.path));
    let radio_seed = match seed_at {
        Some(i) => RadioSeed::Track(i as i64),
        None => RadioSeed::Artist(smart_shuffle::artist_key(&artist)),
    };
    let opts = RadioOptions {
        len: RADIO_LEN,
        shuffle: smart_shuffle::Options {
            now,
            ..smart_shuffle::Options::default()
        },
        ..RadioOptions::default()
    };
    let ids = similar::radio_queue(radio_seed, &similar_keys, &cands, &[], &opts, rng_seed);
    Radio {
        artist,
        tracks: ids
            .into_iter()
            .filter_map(|id| {
                usize::try_from(id)
                    .ok()
                    .and_then(|i| tracks.get(i))
                    .cloned()
            })
            .collect(),
        source,
        error: None,
    }
}

/// Library artists ranked by likeness to `seed` from their tags and plays.
fn local_ranks(tracks: &[TrackInfo], names: &[String], seed: &str) -> Vec<(usize, f32)> {
    let mut by_artist: HashMap<String, Vec<&TrackInfo>> = HashMap::new();
    for t in tracks {
        by_artist
            .entry(similar::name_key(&seed_artist(t)))
            .or_default()
            .push(t);
    }
    let profile = |name: &str| {
        let of = by_artist.get(&similar::name_key(name));
        ArtistProfile::from_tracks(name, of.into_iter().flatten().copied())
    };
    let seed = profile(seed);
    let candidates: Vec<ArtistProfile> = names.iter().map(|n| profile(n)).collect();
    similar::rank_local(&seed, &candidates)
}

/// Last.fm's similar artists of `artist` (`None` on any failure, logged).
pub fn similar_online(http: &dyn Http, api_key: &str, artist: &str) -> Option<Vec<SimilarArtist>> {
    let limiter = RateLimiter::new(Duration::from_millis(MIN_INTERVAL_MS));
    let limited = similar::limited(http, &limiter);
    match similar::get_similar(&limited, api_key, artist, similar::DEFAULT_LIMIT) {
        Ok(list) => Some(list),
        Err(e) => {
            crate::log_error!("similar artists: {e}");
            None
        }
    }
}

/// Builds the radio of `seed` from the library database at `db` (blocking: call
/// it on a worker thread). `lastfm`: the HTTP client and API key when Last.fm may
/// be asked.
pub fn run(
    db: &Path,
    lastfm: Option<(&dyn Http, &str)>,
    seed: &TrackInfo,
    now: i64,
    rng_seed: u64,
) -> Radio {
    let tracks = match library_tracks(db, now) {
        Ok(t) => t,
        Err(e) => {
            return Radio {
                artist: seed_artist(seed),
                tracks: Vec::new(),
                source: Source::Library,
                error: Some(e),
            }
        }
    };
    let artist = seed_artist(seed);
    let online = match lastfm {
        Some((http, key)) if !artist.is_empty() => similar_online(http, key, &artist),
        _ => None,
    };
    build(&tracks, seed, online.as_deref(), now, rng_seed)
}

/// Every library track with its statistics.
fn library_tracks(db: &Path, now: i64) -> Result<Vec<TrackInfo>, String> {
    let db = Db::open(db)?;
    let all = crate::library::query::compile("", now).map_err(|e| e.to_string())?;
    Ok(db.search(&all, None)?.into_iter().map(|(_, t)| t).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    fn track(path: &str, artist: &str, genre: &str, date: &str) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: path.into(),
            artist: artist.into(),
            album: format!("{artist} album"),
            genre: genre.into(),
            date: date.into(),
            duration_ms: 200_000,
            ..TrackInfo::default()
        }
    }

    fn library() -> Vec<TrackInfo> {
        let mut v = Vec::new();
        for (artist, genre, date) in [
            ("Seed Band", "Synth-Pop", "1985"),
            ("Near Band", "Synthpop", "1986"),
            ("Far Band", "Death Metal", "2015"),
        ] {
            for k in 0..6 {
                v.push(track(
                    &format!(r"C:\M\{artist}\{k}.flac"),
                    artist,
                    genre,
                    date,
                ));
            }
        }
        v
    }

    #[test]
    fn the_library_ranks_by_genre_and_era_without_lastfm() {
        let lib = library();
        let seed = lib[0].clone();
        let radio = build(&lib, &seed, None, 1_700_000_000, 7);
        assert_eq!(radio.artist, "Seed Band");
        assert_eq!(radio.source, Source::Library);
        assert!(!radio.tracks.is_empty());
        assert!(
            !radio.tracks.iter().any(|t| t.path == seed.path),
            "the seed is left out"
        );
        let count = |a: &str| radio.tracks.iter().filter(|t| t.artist == a).count();
        assert!(count("Seed Band") > 0 && count("Near Band") > 0);
        assert!(count("Near Band") >= count("Far Band"));
        // Deterministic for a seed.
        assert_eq!(build(&lib, &seed, None, 1_700_000_000, 7), radio);
    }

    #[test]
    fn lastfm_matches_lead_when_they_are_in_the_library() {
        let lib = library();
        let seed = lib[0].clone();
        let artist = |name: &str, match_score: f32| SimilarArtist {
            name: name.into(),
            match_score,
            mbid: None,
        };
        let similar = vec![artist("far band", 1.0), artist("Unknown Elsewhere", 0.9)];
        let radio = build(&lib, &seed, Some(&similar), 1_700_000_000, 7);
        assert_eq!(radio.source, Source::LastFm);
        assert!(radio.tracks.iter().any(|t| t.artist == "Far Band"));
        // Nothing of Last.fm's in the library: the library's own ranking.
        let none = vec![similar[1].clone()];
        assert_eq!(
            build(&lib, &seed, Some(&none), 1_700_000_000, 7).source,
            Source::Library
        );
    }

    #[test]
    fn the_online_lookup_sends_only_the_artist_and_key() {
        let http = MockHttp::new();
        http.on(
            similar::API_ROOT,
            200,
            r#"{"similarartists":{"artist":[{"name":"Near Band","match":"0.8"}]}}"#,
        );
        let got = similar_online(&http, "KEY", "Seed Band").expect("answer");
        assert_eq!(got.len(), 1);
        let reqs = http.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].url,
            similar::similar_url("KEY", "Seed Band", similar::DEFAULT_LIMIT)
        );
        assert!(reqs[0].body.is_none());
    }

    #[test]
    fn a_missing_library_is_reported_not_panicked() {
        let dir = std::env::temp_dir().join(format!("lorem-radio-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let db = dir.join("library.db");
        let seed = track(r"C:\M\x.flac", "Nobody", "", "");
        let radio = run(&db, None, &seed, 1_700_000_000, 1);
        assert!(radio.tracks.is_empty());
        assert_eq!(radio.artist, "Nobody");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
