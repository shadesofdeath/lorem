//! MusicBrainz release search and matching for the bulk tag editor.
//!
//! * [`search_releases`]: `/ws/2/release/?query=…` → [`ReleaseCandidate`]s,
//!   best first.
//! * [`fetch_release`]: `/ws/2/release/<MBID>?inc=…` → a [`Release`] with its
//!   media and tracks.
//! * [`match_tracks`]: which release track each local file is
//!   ([`TrackMatch`]); [`choose_medium`] and [`match_medium`] for one disc of
//!   a multi-disc release.
//! * [`proposed_tags`]: the tags of one matched track under the field names of
//!   [`crate::tags::fields`], ready for [`crate::tags::write::Edit::Set`].
//!
//! MusicBrainz rules (README §12): at most one request per second per client
//! (send through [`limited`], which spaces the requests with the shared
//! [`RateLimiter`] of [`crate::net::limit`]), the User-Agent with the contact
//! URL that the album art client sends ([`user_agent`]) and `fmt=json`.
//! HTTP 503/429 is [`MbError::Backoff`]. A request carries nothing but the
//! searched album and artist names or a release MBID.
//!
//! The network functions block: call them on a worker thread. Matching and
//! the tag proposal are pure.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::art::musicbrainz::{lucene_escape, API_ROOT, MIN_INTERVAL_MS};
use crate::i18n::Lang;
use crate::library::track::TrackInfo;
use crate::net::http::{self, Http, NetError, Request};
use crate::net::limit::{LimitedHttp, RateLimiter, BACKOFF_BASE, DEFAULT_RETRY_AFTER, MAX_DEFER};
use crate::net::url;
use crate::tags::fields::{
    ALBUM, ALBUM_ARTIST, ARTIST, DATE, DISC, DISCS, GENRE, TITLE, TRACK, TRACKS,
};
use crate::util::text;

/// Host of the MusicBrainz web service: the [`RateLimiter`] key.
pub const MB_HOST: &str = "musicbrainz.org";
/// Releases asked for per search (the API allows 1–100).
pub const SEARCH_LIMIT: u32 = 25;
/// `inc` of [`fetch_release`]: the tracks with their recordings and ISRCs,
/// artist credits (release, tracks, recordings), labels with catalog numbers,
/// the release group, the media and genres — all valid for a release lookup
/// (`isrcs` needs `recordings`).
pub const RELEASE_INC: &str = "recordings+artist-credits+labels+release-groups+media+genres+isrcs";
/// Longest wait for a MusicBrainz slot through [`limited`]; past it the
/// request is not sent and comes back as [`MbError::Backoff`] instead of
/// holding the worker.
pub const MAX_LIMITER_WAIT: Duration = Duration::from_secs(5);
/// MBID of MusicBrainz's special "Various Artists" artist.
pub const VARIOUS_ARTISTS_ID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";
/// Length difference that still counts as the same track.
pub const DURATION_GOOD_MS: u64 = 3_000;
/// Length difference that is weak evidence (scored 0.5).
pub const DURATION_WEAK_MS: u64 = 10_000;
/// Length difference from which two lengths count as different (scored 0).
pub const DURATION_MAX_MS: u64 = 30_000;
/// Lowest pair score the alignment assigns; weaker pairs stay unmatched.
pub const MIN_PAIR_SCORE: f32 = 0.35;

/// Release MBID (Vorbis `MUSICBRAINZ_ALBUMID`, ID3v2 `TXXX:MusicBrainz Album Id`).
pub const MUSICBRAINZ_ALBUMID: &str = "MUSICBRAINZ_ALBUMID";
/// Track MBID (`MUSICBRAINZ_RELEASETRACKID`, `TXXX:MusicBrainz Release Track Id`).
pub const MUSICBRAINZ_RELEASETRACKID: &str = "MUSICBRAINZ_RELEASETRACKID";
/// Recording MBID (`MUSICBRAINZ_TRACKID`; MP4 `MusicBrainz Track Id`).
pub const MUSICBRAINZ_TRACKID: &str = "MUSICBRAINZ_TRACKID";
/// Track artist MBIDs (`MUSICBRAINZ_ARTISTID`, `TXXX:MusicBrainz Artist Id`).
pub const MUSICBRAINZ_ARTISTID: &str = "MUSICBRAINZ_ARTISTID";
/// Release artist MBIDs (`MUSICBRAINZ_ALBUMARTISTID`, `TXXX:MusicBrainz Album Artist Id`).
pub const MUSICBRAINZ_ALBUMARTISTID: &str = "MUSICBRAINZ_ALBUMARTISTID";
/// Release group MBID (`MUSICBRAINZ_RELEASEGROUPID`, `TXXX:MusicBrainz Release Group Id`).
pub const MUSICBRAINZ_RELEASEGROUPID: &str = "MUSICBRAINZ_RELEASEGROUPID";

/// Placeholder label of releases without one (MusicBrainz style guideline).
const NO_LABEL: &str = "[no label]";
/// MBID of the `[no label]` label.
const NO_LABEL_ID: &str = "157afde4-4bf5-4039-8ad2-5a15acc85176";
/// Placeholder catalog number.
const NO_CATALOG_NUMBER: &str = "[none]";
/// Weight of the title in a pair score; the length has the rest.
const TITLE_WEIGHT: f32 = 0.5;
/// Value of an unknown title or length in a pair score.
const UNKNOWN: f32 = 0.5;
/// Title similarity at or below which two titles count as different.
const TITLE_FLOOR: f32 = 0.5;
/// Factor for a pair whose titles do not resemble at all.
const TITLE_MISMATCH: f32 = 0.5;
/// Factor for a pair whose local track (or disc) number disagrees.
const NUMBER_MISMATCH: f32 = 0.9;
/// Factor for titles that only match without bracketed parts or suffixes.
const STRIPPED_TITLE: f32 = 0.9;
/// Characters of a title key compared (bounds the Levenshtein cost).
const KEY_CHARS: usize = 48;
/// Largest `local × (release + local)` cost matrix solved exactly; larger
/// inputs are assigned greedily, best pairs first.
const ALIGN_LIMIT: usize = 320_000;
/// Score differences below this are ties.
const EPSILON: f32 = 1e-6;

/// MusicBrainz failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MbError {
    /// Transport failure (timeout, connection, …).
    Net(NetError),
    /// HTTP 503 or 429 — MusicBrainz is busy, or the rate limiter held the
    /// request back: ask again in `retry_after_s` seconds at the earliest. The
    /// limiter given to [`limited`] knows the exact wait
    /// ([`RateLimiter::wait_time`] of [`MB_HOST`]).
    Backoff { retry_after_s: u64 },
    /// HTTP 404: no release with that MBID.
    NotFound,
    /// Another unexpected HTTP status (400: query or MBID rejected).
    Status(u16),
    /// The body is not the expected JSON.
    Parse(String),
    /// Not a release MBID; nothing was sent.
    InvalidId(String),
}

impl MbError {
    /// Worth trying again later: back-off, temporary transport failures, 5xx.
    pub fn is_retryable(&self) -> bool {
        match self {
            MbError::Backoff { .. } => true,
            MbError::Net(e) => e.is_transient(),
            MbError::Status(status) => *status >= 500,
            MbError::NotFound | MbError::Parse(_) | MbError::InvalidId(_) => false,
        }
    }

    /// Seconds to wait before the next request, for [`MbError::Backoff`].
    pub fn retry_after_s(&self) -> Option<u64> {
        match self {
            MbError::Backoff { retry_after_s } => Some(*retry_after_s),
            _ => None,
        }
    }
}

impl fmt::Display for MbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MbError::Net(e) => write!(f, "MusicBrainz: {e}"),
            MbError::Backoff { retry_after_s } => {
                write!(f, "MusicBrainz is busy; retry in {retry_after_s} s")
            }
            MbError::NotFound => f.write_str("MusicBrainz: release not found"),
            MbError::Status(status) => write!(
                f,
                "MusicBrainz: {}",
                crate::t!("net.http_status", status = status)
            ),
            MbError::Parse(msg) => write!(
                f,
                "MusicBrainz: {}",
                crate::t!("net.invalid_response", message = msg)
            ),
            MbError::InvalidId(id) => write!(f, "not a MusicBrainz release ID: {id}"),
        }
    }
}

impl std::error::Error for MbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            MbError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for MbError {
    fn from(e: NetError) -> Self {
        MbError::Net(e)
    }
}

/// One release from [`search_releases`], for the candidate list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseCandidate {
    /// Release MBID.
    pub id: String,
    pub title: String,
    /// Artist credit as displayed: the names joined with their join phrases.
    pub artist: String,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub date: Option<String>,
    /// ISO 3166-1 code of the release country (`XW` worldwide, `XE` Europe).
    pub country: Option<String>,
    /// `Official`, `Promotion`, `Bootleg`, `Pseudo-Release`, …
    pub status: Option<String>,
    /// Disambiguation comment (`deluxe edition`, `remaster`), when set.
    pub disambiguation: Option<String>,
    /// Tracks over all media.
    pub track_count: u32,
    /// The media in order.
    pub media: Vec<MediumInfo>,
    /// First label (placeholders such as `[no label]` left out).
    pub label: Option<String>,
    /// First catalog number (`[none]` left out).
    pub catalog_number: Option<String>,
    pub barcode: Option<String>,
    pub release_group_id: Option<String>,
    /// Release group primary type: `Album`, `Single`, `EP`, `Broadcast`, `Other`.
    pub primary_type: Option<String>,
    /// Release group secondary types: `Compilation`, `Live`, `Soundtrack`, …
    pub secondary_types: Vec<String>,
    /// MusicBrainz search relevance, 0–100.
    pub score: u32,
}

impl ReleaseCandidate {
    /// The media the way MusicBrainz lists them: `CD`, `2×CD`,
    /// `CD + DVD-Video`; an unknown format is `?`. Empty without media.
    pub fn media_summary(&self) -> String {
        let mut groups: Vec<(&str, usize)> = Vec::new();
        for medium in &self.media {
            let format = medium.format.as_deref().unwrap_or("?");
            match groups.last_mut() {
                Some((f, n)) if *f == format => *n += 1,
                _ => groups.push((format, 1)),
            }
        }
        groups
            .iter()
            .map(|(format, n)| {
                if *n > 1 {
                    format!("{n}×{format}")
                } else {
                    (*format).to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" + ")
    }
}

/// Format and size of one medium of a [`ReleaseCandidate`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediumInfo {
    /// `CD`, `Digital Media`, `12" Vinyl`, …; `None` when unknown.
    pub format: Option<String>,
    pub track_count: u32,
}

/// A release from [`fetch_release`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    /// Release MBID.
    pub id: String,
    pub title: String,
    /// Release artist credit as displayed (the album artist).
    pub artist: String,
    /// MBIDs of the credited release artists, in credit order.
    pub artist_ids: Vec<String>,
    /// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub date: Option<String>,
    pub country: Option<String>,
    pub status: Option<String>,
    pub barcode: Option<String>,
    /// The `label-info` entries; placeholders (`[no label]`, `[none]`) are `None`.
    pub labels: Vec<LabelInfo>,
    pub release_group_id: Option<String>,
    pub primary_type: Option<String>,
    pub secondary_types: Vec<String>,
    /// First release date of the release group: the original date.
    pub first_release_date: Option<String>,
    /// Genres, most voted first: the votes of the release and of its release
    /// group added up; the release artists' genres when neither has any.
    pub genres: Vec<String>,
    /// Media in position order.
    pub media: Vec<Medium>,
}

impl Release {
    /// Tracks over all media.
    pub fn track_count(&self) -> usize {
        self.media.iter().map(|m| m.tracks.len()).sum()
    }

    /// Track `track_index` of medium `medium_index`.
    pub fn track(&self, medium_index: usize, track_index: usize) -> Option<&Track> {
        self.media.get(medium_index)?.tracks.get(track_index)
    }

    /// Credited to MusicBrainz's "Various Artists".
    pub fn is_various_artists(&self) -> bool {
        self.artist_ids.iter().any(|id| id == VARIOUS_ARTISTS_ID)
    }
}

/// One `label-info` entry of a [`Release`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelInfo {
    pub name: Option<String>,
    pub catalog_number: Option<String>,
}

/// A medium (disc, vinyl, digital medium) of a [`Release`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Medium {
    /// 1-based position on the release: the disc number.
    pub position: u32,
    /// `CD`, `Digital Media`, `12" Vinyl`, …
    pub format: Option<String>,
    /// Medium title (`Bonus Disc`), when it has one.
    pub title: Option<String>,
    /// Tracks in position order (pregap and data tracks are not included).
    pub tracks: Vec<Track>,
}

/// A track of a [`Medium`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Track {
    /// Track MBID.
    pub id: String,
    /// 1-based position on the medium: the track number.
    pub position: u32,
    /// Number as printed on the release (`A1`, `3`).
    pub number: String,
    pub title: String,
    /// Track artist credit as displayed; the recording's, else the release's,
    /// when the track has none.
    pub artist: String,
    /// MBIDs of the credited track artists.
    pub artist_ids: Vec<String>,
    /// Length in milliseconds: the track's, else the recording's.
    pub length_ms: Option<u64>,
    /// Recording MBID.
    pub recording_id: String,
    pub isrcs: Vec<String>,
}

/// A local file to match: what its tags and properties say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalTrack {
    /// Length in milliseconds; 0 = unknown.
    pub duration_ms: u64,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub title: String,
}

impl LocalTrack {
    /// The matching input of a library track (number 0 = none).
    pub fn from_track(track: &TrackInfo) -> LocalTrack {
        LocalTrack {
            duration_ms: track.duration_ms,
            disc: (track.disc_no > 0).then_some(track.disc_no),
            track: (track.track_no > 0).then_some(track.track_no),
            title: track.title.clone(),
        }
    }
}

/// Outcome of [`match_tracks`] / [`match_medium`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackMatch {
    /// For each local track, in input order: `(medium index, track index)`
    /// into [`Release::media`] and [`Medium::tracks`], or `None`.
    pub assignments: Vec<Option<(usize, usize)>>,
    /// Score of each local track's pair, 0–1 (0 when unmatched).
    pub pair_scores: Vec<f32>,
    /// Overall agreement, 0–1: the pair scores summed and divided by the
    /// larger of the local track count and the release tracks in scope.
    pub score: f32,
    /// The single medium matched against; `None` for the whole release.
    pub medium: Option<usize>,
    /// Local tracks without a release track (indices into the input).
    pub unmatched_local: Vec<usize>,
    /// Release tracks in scope without a local track.
    pub unmatched_release: Vec<(usize, usize)>,
    /// The track numbers decided the pairs (else the alignment did).
    pub by_number: bool,
    /// The local titles did not resemble the release's (another script or
    /// language — or another release) and were left out: only lengths and
    /// numbers decided, so the score deserves a second look.
    pub titles_ignored: bool,
}

/// User-Agent for MusicBrainz: the one the album art client sends
/// (`Lorem/<version> ( https://github.com/shadesofdeath/lorem )`).
pub fn user_agent() -> String {
    crate::art::lookup::user_agent()
}

/// `http` paced for MusicBrainz (README §12): raises `limiter`'s spacing for
/// [`MB_HOST`] to at least [`MIN_INTERVAL_MS`] and wraps `http` so that every
/// request waits for its slot — at most [`MAX_LIMITER_WAIT`]; past it the
/// request is not sent and becomes [`MbError::Backoff`] — and every 503/429
/// defers the host. Share one limiter between all MusicBrainz callers.
pub fn limited<'a>(http: &'a dyn Http, limiter: &'a RateLimiter) -> LimitedHttp<'a> {
    limiter.ensure_interval(MB_HOST, Duration::from_millis(MIN_INTERVAL_MS));
    LimitedHttp::new(http, limiter, MAX_LIMITER_WAIT)
}

/// The release MBID in `s`: a bare MBID, or a link containing
/// `/release/<MBID>` (`https://musicbrainz.org/release/<MBID>/recordings`),
/// lower-cased. `None` for anything else.
pub fn parse_release_id(s: &str) -> Option<String> {
    let s = s.trim();
    const MARK: &str = "/release/";
    let candidate = match s.to_ascii_lowercase().find(MARK) {
        Some(at) => s.get(at + MARK.len()..)?.split(['/', '?', '#']).next()?,
        None => s,
    };
    is_mbid(candidate).then(|| candidate.to_ascii_lowercase())
}

/// `8-4-4-4-12` hexadecimal digits.
fn is_mbid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// The Lucene query of [`search_releases`]: `release:"<album>" AND
/// artist:"<artist>"` (a blank part left out, Lucene syntax escaped). A known
/// track count adds a boost that never excludes a release:
/// `(<base>) OR (<base> AND (tracks:N OR tracksmedium:N))` — releases with
/// `N` tracks, or a medium of `N` tracks (one disc of a set), rank higher,
/// while editions with bonus or missing tracks are still found.
pub fn search_query(artist: &str, album: &str, track_count: Option<u32>) -> String {
    let mut clauses = Vec::with_capacity(2);
    let album = album.trim();
    if !album.is_empty() {
        clauses.push(format!("release:\"{}\"", lucene_escape(album)));
    }
    let artist = artist.trim();
    if !artist.is_empty() {
        clauses.push(format!("artist:\"{}\"", lucene_escape(artist)));
    }
    let base = clauses.join(" AND ");
    match track_count.filter(|&n| n > 0) {
        Some(n) if !base.is_empty() => {
            format!("({base}) OR ({base} AND (tracks:{n} OR tracksmedium:{n}))")
        }
        _ => base,
    }
}

/// Search URL: `…/ws/2/release/?query=<search_query>&fmt=json&limit=25`.
pub fn search_url(artist: &str, album: &str, track_count: Option<u32>) -> String {
    let query = search_query(artist, album, track_count);
    let limit = SEARCH_LIMIT.to_string();
    format!(
        "{API_ROOT}/release/?{}",
        url::query(&[("query", &query), ("fmt", "json"), ("limit", &limit)])
    )
}

/// Lookup URL: `…/ws/2/release/<mbid>?inc=<RELEASE_INC>&fmt=json`.
pub fn release_url(mbid: &str) -> String {
    format!(
        "{API_ROOT}/release/{}?inc={RELEASE_INC}&fmt=json",
        url::encode(mbid.trim())
    )
}

/// Searches releases by album title and artist (README §12 query style).
///
/// A known `track_count` boosts matching editions ([`search_query`]). When
/// nothing is found, the album is searched once more without bracketed parts
/// (`Album (Deluxe Edition)` → `Album`) and without the track boost — so up
/// to two requests: send through [`limited`]. The candidates are ranked by
/// MusicBrainz's score plus small bonuses: +10 for the same title (+5 when it
/// is only the same without bracketed parts), +5 for the same artist credit,
/// +10 for `track_count` tracks (+5 for a medium of that size), +2 for an
/// official release; ties keep MusicBrainz's order. A blank album returns no
/// candidates without a request.
pub fn search_releases(
    http: &dyn Http,
    artist: &str,
    album: &str,
    track_count: Option<u32>,
) -> Result<Vec<ReleaseCandidate>, MbError> {
    let (artist, album) = (artist.trim(), album.trim());
    if album.is_empty() {
        return Ok(Vec::new());
    }
    let tracks = track_count.filter(|&n| n > 0);
    let first = search_url(artist, album, tracks);
    let mut found = parse_search(&get_json(http, &first)?)?;
    if found.is_empty() {
        let bare = strip_brackets(album);
        let relaxed = search_url(artist, if bare.is_empty() { album } else { &bare }, None);
        if relaxed != first {
            found = parse_search(&get_json(http, &relaxed)?)?;
        }
    }
    Ok(rank_candidates(found, artist, album, tracks))
}

/// Parses a release search response (entries without a valid MBID are
/// skipped, `score` may be a number or a string). An error body without
/// `releases` gives no candidates.
pub fn parse_search(json: &str) -> Result<Vec<ReleaseCandidate>, MbError> {
    let raw: RawSearch = serde_json::from_str(json).map_err(parse_error)?;
    Ok(raw
        .releases
        .into_iter()
        .filter(|r| is_mbid(r.id.trim()))
        .map(candidate)
        .collect())
}

/// Looks a release up with its tracks ([`RELEASE_INC`]). `mbid` may be
/// anything [`parse_release_id`] accepts; otherwise [`MbError::InvalidId`]
/// comes back without a request.
pub fn fetch_release(http: &dyn Http, mbid: &str) -> Result<Release, MbError> {
    let Some(id) = parse_release_id(mbid) else {
        return Err(MbError::InvalidId(mbid.trim().to_string()));
    };
    parse_release(&get_json(http, &release_url(&id))?)
}

/// Parses a release lookup response (the release needs a valid MBID). Media
/// and tracks are put in position order; a track without a length takes its
/// recording's.
pub fn parse_release(json: &str) -> Result<Release, MbError> {
    let raw: RawRelease = serde_json::from_str(json).map_err(parse_error)?;
    release_from_raw(raw)
}

/// Includes of a disc ID lookup (Faz 39): the tracks with their artists and
/// ISRCs, labels and release groups.
pub const DISC_INC: &str = "recordings+artist-credits+labels+release-groups+isrcs";

/// Disc ID lookup URL (Faz 39):
/// `…/ws/2/discid/<id>?toc=<toc>&cdstubs=no&inc=<DISC_INC>&fmt=json`. With a
/// `toc` (`first last leadout offset…`), MusicBrainz also answers an unknown
/// disc ID with the releases whose TOC is close.
pub fn discid_url(disc_id: &str, toc: &str) -> String {
    let mut params = Vec::new();
    if !toc.trim().is_empty() {
        params.push(("toc", toc.trim()));
    }
    params.push(("cdstubs", "no"));
    format!(
        "{API_ROOT}/discid/{}?{}&inc={DISC_INC}&fmt=json",
        url::encode(disc_id.trim()),
        url::query(&params)
    )
}

/// A release found by disc ID and the index (into [`Release::media`]) of the
/// medium that is the disc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscRelease {
    pub release: Release,
    pub medium: usize,
}

/// Looks a disc up by its MusicBrainz disc ID (and TOC, see [`discid_url`]):
/// the releases with the disc, best first ([`parse_disc`]). A 404 (unknown
/// disc) is no releases.
pub fn lookup_disc(
    http: &dyn Http,
    disc_id: &str,
    toc: &str,
    audio_tracks: usize,
) -> Result<Vec<DiscRelease>, MbError> {
    match get_json(http, &discid_url(disc_id, toc)) {
        Ok(json) => parse_disc(&json, disc_id, audio_tracks),
        Err(MbError::NotFound) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Parses a disc ID lookup response. The disc's medium is the one that lists
/// `disc_id`, else a CD with `audio_tracks` tracks, else any medium with that
/// many tracks, else the first. Releases whose medium lists the disc ID come
/// first; the order is otherwise MusicBrainz's.
pub fn parse_disc(
    json: &str,
    disc_id: &str,
    audio_tracks: usize,
) -> Result<Vec<DiscRelease>, MbError> {
    let raw: RawDiscResponse = serde_json::from_str(json).map_err(parse_error)?;
    let mut out: Vec<(bool, DiscRelease)> = Vec::new();
    for r in raw.releases {
        let positions: Vec<(u32, bool, bool, usize)> = r
            .media
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let tracks = if m.tracks.is_empty() {
                    m.track_count as usize
                } else {
                    m.tracks.len()
                };
                (
                    position_or(m.position, i),
                    m.discs.iter().any(|d| d.id.trim() == disc_id.trim()),
                    m.format.to_ascii_uppercase().contains("CD"),
                    tracks,
                )
            })
            .collect();
        let exact = positions.iter().find(|p| p.1);
        let pick = exact
            .or_else(|| positions.iter().find(|p| p.2 && p.3 == audio_tracks))
            .or_else(|| positions.iter().find(|p| p.3 == audio_tracks))
            .or(positions.first())
            .map(|p| p.0);
        let Ok(release) = release_from_raw(r) else {
            continue;
        };
        let medium = pick
            .and_then(|pos| release.media.iter().position(|m| m.position == pos))
            .unwrap_or(0);
        out.push((exact.is_some(), DiscRelease { release, medium }));
    }
    out.sort_by_key(|(exact, _)| !*exact);
    Ok(out.into_iter().map(|(_, d)| d).collect())
}

/// A release from its JSON (the release needs a valid MBID).
fn release_from_raw(raw: RawRelease) -> Result<Release, MbError> {
    let id = raw.id.trim().to_ascii_lowercase();
    if !is_mbid(&id) {
        return Err(MbError::Parse("release without a valid id".into()));
    }
    let artist = credit_text(&raw.artist_credit);
    let artist_ids = credit_ids(&raw.artist_credit);
    let group = raw.release_group.unwrap_or_default();
    let mut genres = merge_genres(&[raw.genres.as_slice(), group.genres.as_slice()]);
    if genres.is_empty() {
        let artist_genres: Vec<&[RawGenre]> = raw
            .artist_credit
            .iter()
            .filter_map(|c| c.artist.as_ref())
            .map(|a| a.genres.as_slice())
            .collect();
        genres = merge_genres(&artist_genres);
    }
    let mut media: Vec<Medium> = raw
        .media
        .into_iter()
        .enumerate()
        .map(|(i, m)| medium(i, m, &artist, &artist_ids))
        .collect();
    media.sort_by_key(|m| m.position);
    Ok(Release {
        id,
        title: raw.title.trim().to_string(),
        artist,
        artist_ids,
        date: non_empty(&raw.date),
        country: non_empty(&raw.country),
        status: non_empty(&raw.status),
        barcode: non_empty(&raw.barcode),
        labels: raw
            .label_info
            .iter()
            .map(|l| LabelInfo {
                name: label_name(l),
                catalog_number: catalog_number(l),
            })
            .collect(),
        release_group_id: non_empty(&group.id),
        primary_type: non_empty(&group.primary_type),
        secondary_types: clean_list(&group.secondary_types),
        first_release_date: non_empty(&group.first_release_date),
        genres,
        media,
    })
}

/// GETs `target` as JSON and maps the HTTP status: 404 → [`MbError::NotFound`];
/// 503 → [`MbError::Backoff`] with the larger of `Retry-After` and the first
/// back-off step ([`BACKOFF_BASE`]); 429 (also the limiter's) → `Backoff`
/// with `Retry-After`, else [`DEFAULT_RETRY_AFTER`]; other non-2xx →
/// [`MbError::Status`]. Waits are capped at [`MAX_DEFER`].
fn get_json(http: &dyn Http, target: &str) -> Result<String, MbError> {
    let req = Request::get(target)
        .header("Accept", "application/json")
        .header("User-Agent", &user_agent());
    let resp = http::fetch(http, &req)?;
    if resp.is_success() {
        return Ok(resp.text());
    }
    let cap = MAX_DEFER.as_secs();
    Err(match resp.status {
        404 => MbError::NotFound,
        429 => MbError::Backoff {
            retry_after_s: resp
                .retry_after_s()
                .unwrap_or(DEFAULT_RETRY_AFTER.as_secs())
                .clamp(1, cap),
        },
        503 => MbError::Backoff {
            retry_after_s: resp
                .retry_after_s()
                .unwrap_or(0)
                .max(BACKOFF_BASE.as_secs())
                .min(cap),
        },
        status => MbError::Status(status),
    })
}

fn parse_error(e: serde_json::Error) -> MbError {
    MbError::Parse(e.to_string())
}

/// What the user searched for, as comparison keys.
struct Wanted {
    title: String,
    bare_title: String,
    artist: String,
    tracks: Option<u32>,
}

impl Wanted {
    fn relevance(&self, c: &ReleaseCandidate) -> i64 {
        let mut r = i64::from(c.score);
        if !self.title.is_empty() && alnum_key(&c.title) == self.title {
            r += 10;
        } else if !self.bare_title.is_empty()
            && alnum_key(&strip_brackets(&c.title)) == self.bare_title
        {
            r += 5;
        }
        if !self.artist.is_empty() && alnum_key(&c.artist) == self.artist {
            r += 5;
        }
        if let Some(n) = self.tracks {
            if c.track_count == n {
                r += 10;
            } else if c.media.iter().any(|m| m.track_count == n) {
                r += 5;
            }
        }
        if c.status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("official"))
        {
            r += 2;
        }
        r
    }
}

/// The candidates by relevance (see [`search_releases`]); stable.
fn rank_candidates(
    found: Vec<ReleaseCandidate>,
    artist: &str,
    album: &str,
    tracks: Option<u32>,
) -> Vec<ReleaseCandidate> {
    let wanted = Wanted {
        title: alnum_key(album),
        bare_title: alnum_key(&strip_brackets(album)),
        artist: alnum_key(artist),
        tracks,
    };
    let mut ranked: Vec<(i64, ReleaseCandidate)> = found
        .into_iter()
        .map(|c| (wanted.relevance(&c), c))
        .collect();
    ranked.sort_by_key(|(r, _)| Reverse(*r));
    ranked.into_iter().map(|(_, c)| c).collect()
}

// JSON as MusicBrainz sends it. Every field is optional and lenient: `null`,
// a missing key or a number where text is expected never fails the parse.

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawSearch {
    #[serde(deserialize_with = "de_list")]
    releases: Vec<RawRelease>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawRelease {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(deserialize_with = "de_u32")]
    score: u32,
    #[serde(deserialize_with = "de_string")]
    title: String,
    #[serde(deserialize_with = "de_string")]
    status: String,
    #[serde(deserialize_with = "de_string")]
    disambiguation: String,
    #[serde(rename = "artist-credit", deserialize_with = "de_list")]
    artist_credit: Vec<RawCredit>,
    #[serde(rename = "release-group")]
    release_group: Option<RawGroup>,
    #[serde(deserialize_with = "de_string")]
    date: String,
    #[serde(deserialize_with = "de_string")]
    country: String,
    #[serde(deserialize_with = "de_string")]
    barcode: String,
    #[serde(rename = "label-info", deserialize_with = "de_list")]
    label_info: Vec<RawLabelInfo>,
    #[serde(rename = "track-count", deserialize_with = "de_u32")]
    track_count: u32,
    #[serde(deserialize_with = "de_list")]
    media: Vec<RawMedium>,
    #[serde(deserialize_with = "de_list")]
    genres: Vec<RawGenre>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawCredit {
    #[serde(deserialize_with = "de_string")]
    name: String,
    #[serde(deserialize_with = "de_string")]
    joinphrase: String,
    artist: Option<RawArtist>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawArtist {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(deserialize_with = "de_string")]
    name: String,
    #[serde(deserialize_with = "de_list")]
    genres: Vec<RawGenre>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawGroup {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(rename = "primary-type", deserialize_with = "de_string")]
    primary_type: String,
    #[serde(rename = "secondary-types", deserialize_with = "de_list")]
    secondary_types: Vec<String>,
    #[serde(rename = "first-release-date", deserialize_with = "de_string")]
    first_release_date: String,
    #[serde(deserialize_with = "de_list")]
    genres: Vec<RawGenre>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawLabelInfo {
    #[serde(rename = "catalog-number", deserialize_with = "de_string")]
    catalog_number: String,
    label: Option<RawLabel>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawLabel {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(deserialize_with = "de_string")]
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawDiscResponse {
    #[serde(deserialize_with = "de_list")]
    releases: Vec<RawRelease>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawDisc {
    #[serde(deserialize_with = "de_string")]
    id: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawMedium {
    #[serde(deserialize_with = "de_u32")]
    position: u32,
    #[serde(deserialize_with = "de_list")]
    discs: Vec<RawDisc>,
    #[serde(deserialize_with = "de_string")]
    title: String,
    #[serde(deserialize_with = "de_string")]
    format: String,
    #[serde(rename = "track-count", deserialize_with = "de_u32")]
    track_count: u32,
    #[serde(deserialize_with = "de_list")]
    tracks: Vec<RawTrack>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawTrack {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(deserialize_with = "de_u32")]
    position: u32,
    #[serde(deserialize_with = "de_string")]
    number: String,
    #[serde(deserialize_with = "de_string")]
    title: String,
    #[serde(deserialize_with = "de_opt_u64")]
    length: Option<u64>,
    #[serde(rename = "artist-credit", deserialize_with = "de_list")]
    artist_credit: Vec<RawCredit>,
    recording: Option<RawRecording>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawRecording {
    #[serde(deserialize_with = "de_string")]
    id: String,
    #[serde(deserialize_with = "de_string")]
    title: String,
    #[serde(deserialize_with = "de_opt_u64")]
    length: Option<u64>,
    #[serde(rename = "artist-credit", deserialize_with = "de_list")]
    artist_credit: Vec<RawCredit>,
    #[serde(deserialize_with = "de_list")]
    isrcs: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawGenre {
    #[serde(deserialize_with = "de_string")]
    name: String,
    #[serde(deserialize_with = "de_i64")]
    count: i64,
}

fn candidate(r: RawRelease) -> ReleaseCandidate {
    let group = r.release_group.unwrap_or_default();
    let media: Vec<MediumInfo> = r
        .media
        .iter()
        .map(|m| MediumInfo {
            format: non_empty(&m.format),
            track_count: if m.track_count > 0 {
                m.track_count
            } else {
                u32::try_from(m.tracks.len()).unwrap_or(u32::MAX)
            },
        })
        .collect();
    let track_count = if r.track_count > 0 {
        r.track_count
    } else {
        media
            .iter()
            .fold(0u32, |sum, m| sum.saturating_add(m.track_count))
    };
    ReleaseCandidate {
        id: r.id.trim().to_ascii_lowercase(),
        title: r.title.trim().to_string(),
        artist: credit_text(&r.artist_credit),
        date: non_empty(&r.date),
        country: non_empty(&r.country),
        status: non_empty(&r.status),
        disambiguation: non_empty(&r.disambiguation),
        track_count,
        media,
        label: r.label_info.iter().find_map(label_name),
        catalog_number: r.label_info.iter().find_map(catalog_number),
        barcode: non_empty(&r.barcode),
        release_group_id: non_empty(&group.id),
        primary_type: non_empty(&group.primary_type),
        secondary_types: clean_list(&group.secondary_types),
        score: r.score.min(100),
    }
}

fn medium(index: usize, m: RawMedium, release_artist: &str, release_ids: &[String]) -> Medium {
    let mut tracks: Vec<Track> = m
        .tracks
        .into_iter()
        .enumerate()
        .map(|(i, t)| track(i, t, release_artist, release_ids))
        .collect();
    tracks.sort_by_key(|t| t.position);
    Medium {
        position: position_or(m.position, index),
        format: non_empty(&m.format),
        title: non_empty(&m.title),
        tracks,
    }
}

fn track(index: usize, t: RawTrack, release_artist: &str, release_ids: &[String]) -> Track {
    let recording = t.recording.unwrap_or_default();
    let (artist, artist_ids) = if !t.artist_credit.is_empty() {
        (credit_text(&t.artist_credit), credit_ids(&t.artist_credit))
    } else if !recording.artist_credit.is_empty() {
        (
            credit_text(&recording.artist_credit),
            credit_ids(&recording.artist_credit),
        )
    } else {
        (release_artist.to_string(), release_ids.to_vec())
    };
    let title = if t.title.trim().is_empty() {
        recording.title.trim().to_string()
    } else {
        t.title.trim().to_string()
    };
    let position = position_or(t.position, index);
    let number = match t.number.trim() {
        "" => position.to_string(),
        n => n.to_string(),
    };
    Track {
        id: t.id.trim().to_string(),
        position,
        number,
        title,
        artist,
        artist_ids,
        length_ms: t.length.or(recording.length).filter(|&ms| ms > 0),
        recording_id: recording.id.trim().to_string(),
        isrcs: clean_list(&recording.isrcs),
    }
}

/// `position`, or the 1-based `index` when MusicBrainz gave none.
fn position_or(position: u32, index: usize) -> u32 {
    if position > 0 {
        position
    } else {
        u32::try_from(index.saturating_add(1)).unwrap_or(u32::MAX)
    }
}

/// Artist credit as displayed: credited names (else artist names) with
/// their join phrases.
fn credit_text(credits: &[RawCredit]) -> String {
    let mut out = String::new();
    for credit in credits {
        let name = if credit.name.trim().is_empty() {
            credit.artist.as_ref().map_or("", |a| a.name.as_str())
        } else {
            credit.name.as_str()
        };
        out.push_str(name);
        out.push_str(&credit.joinphrase);
    }
    out.trim().to_string()
}

/// MBIDs of the credited artists, in order, each once.
fn credit_ids(credits: &[RawCredit]) -> Vec<String> {
    let ids = credits
        .iter()
        .filter_map(|c| c.artist.as_ref())
        .map(|a| a.id.as_str());
    unique(ids)
}

fn label_name(info: &RawLabelInfo) -> Option<String> {
    let label = info.label.as_ref()?;
    if label.id.trim().eq_ignore_ascii_case(NO_LABEL_ID)
        || label.name.trim().eq_ignore_ascii_case(NO_LABEL)
    {
        return None;
    }
    non_empty(&label.name)
}

fn catalog_number(info: &RawLabelInfo) -> Option<String> {
    non_empty(&info.catalog_number).filter(|c| !c.eq_ignore_ascii_case(NO_CATALOG_NUMBER))
}

/// Genre names by votes summed over `lists` (case-insensitive names; the
/// first spelling wins), most voted first, ties by name.
fn merge_genres(lists: &[&[RawGenre]]) -> Vec<String> {
    let mut merged: Vec<(String, String, i64)> = Vec::new();
    for genre in lists.iter().flat_map(|l| l.iter()) {
        let name = genre.name.trim();
        if name.is_empty() {
            continue;
        }
        let key = text::fold(name);
        let votes = genre.count.max(0);
        match merged.iter_mut().find(|(k, _, _)| *k == key) {
            Some(entry) => entry.2 = entry.2.saturating_add(votes),
            None => merged.push((key, name.to_string(), votes)),
        }
    }
    merged.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    merged.into_iter().map(|(_, name, _)| name).collect()
}

fn non_empty(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Trimmed non-empty values, each once, in order.
fn clean_list(values: &[String]) -> Vec<String> {
    unique(values.iter().map(String::as_str))
}

fn unique<'a>(values: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        let v = v.trim();
        if !v.is_empty() && !out.iter().any(|o| o.as_str() == v) {
            out.push(v.to_string());
        }
    }
    out
}

fn de_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

/// A number, or a string holding one.
fn number(v: &Value) -> Option<f64> {
    let n = match v {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    n.is_finite().then_some(n)
}

fn de_u32<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    // Float-to-int `as` saturates (negative → 0).
    Ok(number(&Value::deserialize(d)?).map_or(0, |n| n as u32))
}

fn de_i64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(number(&Value::deserialize(d)?).map_or(0, |n| n as i64))
}

fn de_opt_u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(number(&Value::deserialize(d)?)
        .filter(|n| *n >= 0.0)
        .map(|n| n as u64))
}

/// A list, with `null` read as empty.
fn de_list<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

/// Comparison form of `s`: [`text::fold`]ed (case; Turkish `I ı İ` → `i`),
/// common Latin diacritics removed (`é` → `e`, `ş` → `s`, `ß` → `ss`,
/// `æ` → `ae`) and combining marks dropped. Punctuation and spaces stay.
pub fn fold_for_match(s: &str) -> String {
    let folded = text::fold(s);
    let mut out = String::with_capacity(folded.len());
    for c in folded.chars() {
        match base_letter(c) {
            Some(base) => out.push_str(base),
            None if ('\u{300}'..='\u{36F}').contains(&c) => {}
            None => out.push(c),
        }
    }
    out
}

/// ASCII form of a lower-case Latin letter with a diacritic.
fn base_letter(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' | 'ǐ' => "i",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' | 'ǒ' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'þ' => "th",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ǔ' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        _ => return None,
    })
}

/// [`fold_for_match`] with only letters and digits kept.
fn alnum_key(s: &str) -> String {
    fold_for_match(s)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// `s` without `(…)`, `[…]` and `{…}` parts, spaces collapsed.
fn strip_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A folded title without bracketed parts, ` - …` suffixes (`- Remastered
/// 2011`) and `feat.` credits.
fn strip_decorations(folded: &str) -> String {
    const CUTS: [&str; 7] = [
        " - ",
        " – ",
        " — ",
        " feat. ",
        " feat ",
        " ft. ",
        " featuring ",
    ];
    let bare = strip_brackets(folded);
    let cut = CUTS
        .iter()
        .filter_map(|sep| bare.find(sep))
        .filter(|&i| i > 0)
        .min();
    match cut {
        Some(i) => bare.get(..i).unwrap_or(&bare).to_string(),
        None => bare,
    }
}

/// A local title without a leading track number written into it
/// (`01 - Intro`, `1. Intro`, `03) Intro`); `7 Seconds` stays as it is.
fn strip_track_prefix(title: &str) -> &str {
    let t = title.trim_start();
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=3).contains(&digits) {
        return title;
    }
    let rest = t.get(digits..).unwrap_or("").trim_start();
    let mut chars = rest.chars();
    if matches!(chars.next(), Some('-' | '–' | '.' | ')' | '_')) {
        let after = chars.as_str();
        if after.starts_with(char::is_whitespace) && !after.trim().is_empty() {
            return after.trim_start();
        }
    }
    title
}

/// Placeholder titles of untagged or ripped files: they say nothing.
fn is_generic(key: &[char]) -> bool {
    const GENERIC: [&str; 14] = [
        "audiotrack",
        "faixa",
        "notitle",
        "parca",
        "piste",
        "pista",
        "sanstitre",
        "spur",
        "titel",
        "traccia",
        "track",
        "unknown",
        "untitled",
        "utwor",
    ];
    let word: String = key.iter().collect();
    let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
    (stem.is_empty() && key.len() <= 3) || GENERIC.contains(&stem)
}

/// A title prepared for comparison: letters and digits of the folded title,
/// and of the title without decorations.
#[derive(Debug, Clone, PartialEq)]
struct TitleKey {
    full: Vec<char>,
    stripped: Vec<char>,
}

/// The comparison key of a title; `None` when it says nothing (blank, or a
/// generic local title). Local titles lose a leading track number first.
fn title_key(title: &str, local: bool) -> Option<TitleKey> {
    let title = if local {
        strip_track_prefix(title)
    } else {
        title
    };
    let folded = fold_for_match(title);
    let mut full: Vec<char> = folded.chars().filter(|c| c.is_alphanumeric()).collect();
    if full.is_empty() || (local && is_generic(&full)) {
        return None;
    }
    let mut stripped: Vec<char> = strip_decorations(&folded)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if stripped.is_empty() {
        stripped.clone_from(&full);
    }
    full.truncate(KEY_CHARS);
    stripped.truncate(KEY_CHARS);
    Some(TitleKey { full, stripped })
}

/// Title similarity 0–1: the normalised Levenshtein similarity of the keys,
/// or [`STRIPPED_TITLE`] × that of the undecorated keys when higher.
fn key_similarity(a: &TitleKey, b: &TitleKey) -> f32 {
    let full = lev_similarity(&a.full, &b.full);
    if full >= 1.0 || (a.stripped == a.full && b.stripped == b.full) {
        return full;
    }
    full.max(STRIPPED_TITLE * lev_similarity(&a.stripped, &b.stripped))
}

/// `1 − distance / longer length` (1 for two empty keys).
fn lev_similarity(a: &[char], b: &[char]) -> f32 {
    let longer = a.len().max(b.len());
    if longer == 0 {
        return 1.0;
    }
    1.0 - levenshtein(a, b) as f32 / longer as f32
}

/// Edit distance (insertions, deletions, substitutions).
fn levenshtein(a: &[char], b: &[char]) -> usize {
    if a.is_empty() {
        return b.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(ca != cb);
            cur[j + 1] = substitute.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Length closeness 0–1: 1 up to [`DURATION_GOOD_MS`] apart, 0.5 at
/// [`DURATION_WEAK_MS`], 0 from [`DURATION_MAX_MS`], linear in between.
fn duration_similarity(a: u64, b: u64) -> f32 {
    let diff = a.abs_diff(b);
    if diff <= DURATION_GOOD_MS {
        1.0
    } else if diff <= DURATION_WEAK_MS {
        let span = (DURATION_WEAK_MS - DURATION_GOOD_MS) as f32;
        1.0 - 0.5 * (diff - DURATION_GOOD_MS) as f32 / span
    } else if diff < DURATION_MAX_MS {
        let span = (DURATION_MAX_MS - DURATION_WEAK_MS) as f32;
        0.5 - 0.5 * (diff - DURATION_WEAK_MS) as f32 / span
    } else {
        0.0
    }
}

/// A local track prepared for scoring.
struct LocalKey {
    duration: Option<u64>,
    disc: Option<u32>,
    track: Option<u32>,
    title: Option<TitleKey>,
}

impl LocalKey {
    fn new(t: &LocalTrack) -> LocalKey {
        LocalKey {
            duration: (t.duration_ms > 0).then_some(t.duration_ms),
            disc: t.disc.filter(|&d| d > 0),
            track: t.track.filter(|&n| n > 0),
            title: title_key(&t.title, true),
        }
    }
}

/// A release track prepared for scoring.
struct Slot {
    medium: usize,
    track: usize,
    medium_position: u32,
    position: u32,
    duration: Option<u64>,
    title: Option<TitleKey>,
}

/// Score 0–1 of pairing `local` with `slot` (see [`match_tracks`]); `title`
/// is their title similarity, `None` when unknown. `use_disc`: disc numbers
/// count (whole multi-disc release).
fn pair_score(title: Option<f32>, local: &LocalKey, slot: &Slot, use_disc: bool) -> f32 {
    let resemblance = title.map(|t| ((t - TITLE_FLOOR) / (1.0 - TITLE_FLOOR)).clamp(0.0, 1.0));
    let closeness = match (local.duration, slot.duration) {
        (Some(a), Some(b)) => duration_similarity(a, b),
        _ => UNKNOWN,
    };
    let mut score =
        TITLE_WEIGHT * resemblance.unwrap_or(UNKNOWN) + (1.0 - TITLE_WEIGHT) * closeness;
    if title.is_some_and(|t| t <= TITLE_FLOOR) {
        score *= TITLE_MISMATCH;
    }
    if let Some(number) = local.track {
        let disc_ok = !use_disc || local.disc.is_none_or(|d| d == slot.medium_position);
        if number != slot.position || !disc_ok {
            score *= NUMBER_MISMATCH;
        }
    }
    score
}

/// Local and release tracks prepared once for all scopes of one match.
struct Context {
    local: Vec<LocalKey>,
    slots: Vec<Slot>,
    /// `titles[local][slot]`: title similarity; `None` when unknown, or for
    /// every pair when the local titles do not resemble the release's.
    titles: Vec<Vec<Option<f32>>>,
    /// Position of each medium.
    positions: Vec<u32>,
    /// The titles were left out (see [`TrackMatch::titles_ignored`]).
    titles_ignored: bool,
}

impl Context {
    fn new(local: &[LocalTrack], release: &Release) -> Context {
        let local: Vec<LocalKey> = local.iter().map(LocalKey::new).collect();
        let slots: Vec<Slot> = release
            .media
            .iter()
            .enumerate()
            .flat_map(|(m, medium)| {
                medium
                    .tracks
                    .iter()
                    .enumerate()
                    .map(move |(t, track)| Slot {
                        medium: m,
                        track: t,
                        medium_position: medium.position,
                        position: track.position,
                        duration: track.length_ms.filter(|&ms| ms > 0),
                        title: title_key(&track.title, false),
                    })
            })
            .collect();
        let mut titles: Vec<Vec<Option<f32>>> = local
            .iter()
            .map(|l| {
                slots
                    .iter()
                    .map(|s| match (&l.title, &s.title) {
                        (Some(a), Some(b)) => Some(key_similarity(a, b)),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        // Titles in another script or language (or garbage) would veto every
        // pair: unless at least half of the titled local tracks resemble some
        // release title, titles are left out.
        let titled = local.iter().filter(|l| l.title.is_some()).count();
        let resembling = titles
            .iter()
            .filter(|row| row.iter().flatten().any(|&t| t > TITLE_FLOOR))
            .count();
        let titles_ignored = resembling * 2 < titled;
        if titles_ignored {
            for row in &mut titles {
                row.fill(None);
            }
        }
        Context {
            local,
            slots,
            titles,
            positions: release.media.iter().map(|m| m.position).collect(),
            titles_ignored,
        }
    }

    /// Slots of one medium, or of the whole release.
    fn scope(&self, medium: Option<usize>) -> Vec<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| medium.is_none_or(|m| s.medium == m))
            .map(|(j, _)| j)
            .collect()
    }
}

/// Assigns release tracks to local tracks.
///
/// Every pair of a local and a release track gets a score 0–1:
/// - title similarity `T`: the normalised Levenshtein similarity of the
///   folded titles (case, diacritics, punctuation and spaces ignored), or
///   0.9 × that of the titles without bracketed parts, ` - …` suffixes and
///   `feat.` credits when higher; a local `01 - ` prefix is ignored;
/// - length closeness `D`: 1 up to ±3 s, 0.5 at ±10 s, 0 from ±30 s
///   (linear in between);
/// - `score = 0.5·T' + 0.5·D` with `T' = clamp((T − 0.5) / 0.5, 0, 1)`; an
///   unknown title or length counts 0.5; titles that do not resemble at all
///   (`T ≤ 0.5`) halve the score, and a local track (or disc) number that
///   disagrees multiplies it by 0.9.
///
/// Blank and generic local titles (`Track 01`, `Untitled`) are unknown, and
/// so are all titles when fewer than half of the titled local tracks
/// resemble a release title (another script or language;
/// [`TrackMatch::titles_ignored`]).
///
/// When there are as many local tracks as release tracks, all numbered (with
/// disc numbers for a multi-disc release), and every numbered pair checks out
/// (lengths within ±10 s, titles resembling), the numbers decide. Otherwise
/// an optimal assignment (Hungarian method, every release track used at most
/// once) maximises the sum of `score − MIN_PAIR_SCORE`: pairs below
/// [`MIN_PAIR_SCORE`] stay unmatched.
///
/// For a multi-disc release whose local tracks carry at most one disc number,
/// the best single medium ([`choose_medium`]) is tried too and kept when it
/// scores higher than the whole release — one disc of a set finds its medium
/// even with a wrong disc tag.
pub fn match_tracks(local: &[LocalTrack], release: &Release) -> TrackMatch {
    let ctx = Context::new(local, release);
    let whole = match_scope(&ctx, None);
    if release.media.len() > 1 && single_disc(local) {
        if let Some(one) = best_medium(&ctx, local) {
            if one.score > whole.score + EPSILON {
                return one;
            }
        }
    }
    whole
}

/// [`match_tracks`] against medium `medium_index` alone (disc numbers are
/// ignored). An index past the media matches nothing.
pub fn match_medium(local: &[LocalTrack], release: &Release, medium_index: usize) -> TrackMatch {
    match_scope(&Context::new(local, release), Some(medium_index))
}

/// The medium the local tracks match best on their own ([`match_medium`]
/// scores; on a tie, the one whose position is the local tracks' common disc
/// number, else the first). `None` without media, local tracks or any match.
pub fn choose_medium(local: &[LocalTrack], release: &Release) -> Option<usize> {
    best_medium(&Context::new(local, release), local).and_then(|m| m.medium)
}

fn best_medium(ctx: &Context, local: &[LocalTrack]) -> Option<TrackMatch> {
    let disc = common_disc(local);
    let position = |m: Option<usize>| m.and_then(|i| ctx.positions.get(i).copied());
    let mut best: Option<TrackMatch> = None;
    for m in 0..ctx.positions.len() {
        let candidate = match_scope(ctx, Some(m));
        let better = match &best {
            None => true,
            Some(b) => {
                candidate.score > b.score + EPSILON
                    || ((candidate.score - b.score).abs() <= EPSILON
                        && disc.is_some()
                        && position(Some(m)) == disc
                        && position(b.medium) != disc)
            }
        };
        if better {
            best = Some(candidate);
        }
    }
    best.filter(|b| b.score > 0.0)
}

/// The local tracks carry at most one distinct disc number.
fn single_disc(local: &[LocalTrack]) -> bool {
    let mut discs = local.iter().filter_map(|t| t.disc.filter(|&d| d > 0));
    match discs.next() {
        None => true,
        Some(first) => discs.all(|d| d == first),
    }
}

/// The disc number all numbered local tracks share.
fn common_disc(local: &[LocalTrack]) -> Option<u32> {
    let mut discs = local.iter().filter_map(|t| t.disc.filter(|&d| d > 0));
    let first = discs.next()?;
    discs.all(|d| d == first).then_some(first)
}

fn match_scope(ctx: &Context, medium: Option<usize>) -> TrackMatch {
    let scope = ctx.scope(medium);
    let use_disc = medium.is_none() && ctx.positions.len() > 1;
    let scores: Vec<Vec<f32>> = ctx
        .local
        .iter()
        .enumerate()
        .map(|(i, local)| {
            scope
                .iter()
                .map(|&j| pair_score(ctx.titles[i][j], local, &ctx.slots[j], use_disc))
                .collect()
        })
        .collect();
    let (chosen, by_number) = match by_numbers(ctx, &scope, use_disc) {
        Some(chosen) => (chosen, true),
        None => (align(&scores, scope.len()), false),
    };
    build(ctx, &scope, &scores, &chosen, medium, by_number)
}

/// The pairs given by the track (and disc) numbers, when there are as many
/// local tracks as slots, every number exists once and every pair checks out:
/// lengths within [`DURATION_WEAK_MS`], titles resembling (when known).
fn by_numbers(ctx: &Context, scope: &[usize], use_disc: bool) -> Option<Vec<Option<usize>>> {
    if ctx.local.is_empty() || ctx.local.len() != scope.len() {
        return None;
    }
    let mut index: HashMap<(u32, u32), usize> = HashMap::with_capacity(scope.len());
    for (k, &j) in scope.iter().enumerate() {
        let slot = ctx.slots.get(j)?;
        let disc = if use_disc { slot.medium_position } else { 0 };
        if index.insert((disc, slot.position), k).is_some() {
            return None;
        }
    }
    let mut taken = vec![false; scope.len()];
    let mut chosen = Vec::with_capacity(ctx.local.len());
    for (i, key) in ctx.local.iter().enumerate() {
        let disc = if use_disc { key.disc? } else { 0 };
        let k = *index.get(&(disc, key.track?))?;
        if std::mem::replace(&mut taken[k], true) {
            return None;
        }
        let j = scope[k];
        let slot = &ctx.slots[j];
        if key
            .duration
            .zip(slot.duration)
            .is_some_and(|(a, b)| a.abs_diff(b) > DURATION_WEAK_MS)
        {
            return None;
        }
        if ctx.titles[i][j].is_some_and(|t| t <= TITLE_FLOOR) {
            return None;
        }
        chosen.push(Some(k));
    }
    Some(chosen)
}

/// The best assignment for `scores[local][slot]`: the Hungarian method on
/// `MIN_PAIR_SCORE − score` with a free "unmatched" column per local track,
/// or greedy (best pairs first) beyond [`ALIGN_LIMIT`].
fn align(scores: &[Vec<f32>], slots: usize) -> Vec<Option<usize>> {
    let n = scores.len();
    if n == 0 || slots == 0 {
        return vec![None; n];
    }
    if n.saturating_mul(slots + n) > ALIGN_LIMIT {
        return greedy(scores, slots);
    }
    let threshold = f64::from(MIN_PAIR_SCORE);
    let cost: Vec<Vec<f64>> = scores
        .iter()
        .map(|row| {
            let mut c: Vec<f64> = row.iter().map(|&s| threshold - f64::from(s)).collect();
            c.resize(slots + n, 0.0);
            c
        })
        .collect();
    hungarian(&cost)
        .into_iter()
        .zip(scores)
        .map(|(col, row)| {
            col.filter(|&j| j < slots && row.get(j).is_some_and(|&s| s >= MIN_PAIR_SCORE))
        })
        .collect()
}

/// Greedy assignment: pairs at or above [`MIN_PAIR_SCORE`], best first.
fn greedy(scores: &[Vec<f32>], slots: usize) -> Vec<Option<usize>> {
    let mut pairs: Vec<(f32, usize, usize)> = scores
        .iter()
        .enumerate()
        .flat_map(|(i, row)| {
            row.iter()
                .enumerate()
                .filter(|&(_, &s)| s >= MIN_PAIR_SCORE)
                .map(move |(j, &s)| (s, i, j))
        })
        .collect();
    pairs.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut out = vec![None; scores.len()];
    let mut taken = vec![false; slots];
    for (_, i, j) in pairs {
        if out[i].is_none() && !taken[j] {
            out[i] = Some(j);
            taken[j] = true;
        }
    }
    out
}

/// Minimum-cost assignment of every row to its own column (`rows ≤ columns`)
/// by the Hungarian method with potentials, O(rows² · columns). Returns each
/// row's column.
fn hungarian(cost: &[Vec<f64>]) -> Vec<Option<usize>> {
    let n = cost.len();
    let m = cost.first().map_or(0, Vec::len);
    if n == 0 || m < n || cost.iter().any(|row| row.len() != m) {
        return vec![None; n];
    }
    // 1-based rows and columns; column 0 is the virtual start, row 0 "none".
    let mut u = vec![0.0f64; n + 1];
    let mut v = vec![0.0f64; m + 1];
    let mut row_of = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];
    'rows: for i in 1..=n {
        row_of[0] = i;
        let mut j0 = 0usize;
        let mut min_v = vec![f64::INFINITY; m + 1];
        let mut used = vec![false; m + 1];
        loop {
            used[j0] = true;
            let i0 = row_of[j0];
            let row = &cost[i0 - 1];
            let mut delta = f64::INFINITY;
            let mut j1 = 0usize;
            for j in 1..=m {
                if used[j] {
                    continue;
                }
                let reduced = row[j - 1] - u[i0] - v[j];
                if reduced < min_v[j] {
                    min_v[j] = reduced;
                    way[j] = j0;
                }
                if min_v[j] < delta {
                    delta = min_v[j];
                    j1 = j;
                }
            }
            if j1 == 0 {
                // No free column (only with non-finite costs): stop here.
                break 'rows;
            }
            for ((&is_used, &r), (vj, mv)) in used
                .iter()
                .zip(&row_of)
                .zip(v.iter_mut().zip(min_v.iter_mut()))
            {
                if is_used {
                    u[r] += delta;
                    *vj -= delta;
                } else {
                    *mv -= delta;
                }
            }
            j0 = j1;
            if row_of[j0] == 0 {
                break;
            }
        }
        while j0 != 0 {
            let prev = way[j0];
            row_of[j0] = row_of[prev];
            j0 = prev;
        }
    }
    let mut col_of = vec![None; n];
    for (j, &r) in row_of.iter().enumerate().skip(1) {
        if r != 0 {
            col_of[r - 1] = Some(j - 1);
        }
    }
    col_of
}

fn build(
    ctx: &Context,
    scope: &[usize],
    scores: &[Vec<f32>],
    chosen: &[Option<usize>],
    medium: Option<usize>,
    by_number: bool,
) -> TrackMatch {
    let n = ctx.local.len();
    let mut out = TrackMatch {
        assignments: vec![None; n],
        pair_scores: vec![0.0; n],
        medium,
        by_number,
        titles_ignored: ctx.titles_ignored,
        ..TrackMatch::default()
    };
    let mut taken = vec![false; scope.len()];
    let mut total = 0.0f32;
    for i in 0..n {
        let pick = chosen.get(i).copied().flatten();
        let pair = pick.and_then(|k| {
            let slot = ctx.slots.get(*scope.get(k)?)?;
            let score = *scores.get(i)?.get(k)?;
            Some((k, slot, score))
        });
        match pair {
            Some((k, slot, score)) => {
                taken[k] = true;
                out.assignments[i] = Some((slot.medium, slot.track));
                out.pair_scores[i] = score;
                total += score;
            }
            None => out.unmatched_local.push(i),
        }
    }
    for (k, &j) in scope.iter().enumerate() {
        if !taken[k] {
            let slot = &ctx.slots[j];
            out.unmatched_release.push((slot.medium, slot.track));
        }
    }
    let denominator = n.max(scope.len());
    out.score = if denominator == 0 {
        0.0
    } else {
        (total / denominator as f32).clamp(0.0, 1.0)
    };
    out
}

/// The tags for local files matched to track `track_index` of medium
/// `medium_index`: `(field name, value)` pairs under the names of
/// [`crate::tags::fields`] (each name already canonical, so
/// `Edit::Set { name, values: fields::split(&name, &value) }` writes it;
/// several values are joined with `; ` as in the Properties window).
///
/// In this order, each only when known: `Title`, `Artist` (the track
/// credit), `Album`, `Album artist` (the release credit), `Date` (as
/// MusicBrainz gives it: `YYYY-MM-DD`, `YYYY-MM` or `YYYY`), `Track number`,
/// `Total tracks` (of the medium), `Disc number`, `Total discs`
/// (`total_discs`, 0 = the release's medium count), `Genre` (the most voted
/// one, capitalised by [`genre_display`]), then the custom fields
/// `MUSICBRAINZ_ALBUMID` (release), `MUSICBRAINZ_RELEASETRACKID` (track),
/// `MUSICBRAINZ_TRACKID` (recording), `MUSICBRAINZ_ARTISTID`,
/// `MUSICBRAINZ_ALBUMARTISTID`, `MUSICBRAINZ_RELEASEGROUPID`, `LABEL`,
/// `CATALOGNUMBER`, `BARCODE`, `RELEASECOUNTRY`, `RELEASETYPE` (primary and
/// secondary types, lower case), `RELEASESTATUS` (lower case),
/// `ORIGINALDATE` (release group's first release), `MEDIA` (medium format)
/// and `ISRC`. Every one of them is stored and read back by
/// [`crate::tags::write`] in Vorbis comments, ID3v2, MP4 and APE tags.
/// (`COMPILATION` is left out although [`Release::is_various_artists`] knows
/// it: lofty 0.21 writes the MP4 `cpil` flag as a 4-byte integer that it
/// reads back as false.) Indices past the release give nothing.
pub fn proposed_tags(
    release: &Release,
    medium_index: usize,
    track_index: usize,
    total_discs: u32,
) -> Vec<(String, String)> {
    let Some(medium) = release.media.get(medium_index) else {
        return Vec::new();
    };
    let Some(track) = medium.tracks.get(track_index) else {
        return Vec::new();
    };
    let mut tags = Proposal::default();
    let artist = if track.artist.trim().is_empty() {
        &release.artist
    } else {
        &track.artist
    };
    tags.add(TITLE, &track.title);
    tags.add(ARTIST, artist);
    tags.add(ALBUM, &release.title);
    tags.add(ALBUM_ARTIST, &release.artist);
    tags.add_opt(DATE, release.date.as_deref());
    tags.add(TRACK, &position_or(track.position, track_index).to_string());
    tags.add(TRACKS, &medium.tracks.len().to_string());
    tags.add(
        DISC,
        &position_or(medium.position, medium_index).to_string(),
    );
    let discs = if total_discs > 0 {
        total_discs.to_string()
    } else {
        release.media.len().to_string()
    };
    tags.add(DISCS, &discs);
    if let Some(genre) = release.genres.first() {
        tags.add(GENRE, &genre_display(genre));
    }
    tags.add(MUSICBRAINZ_ALBUMID, &release.id);
    tags.add(MUSICBRAINZ_RELEASETRACKID, &track.id);
    tags.add(MUSICBRAINZ_TRACKID, &track.recording_id);
    tags.add_list(MUSICBRAINZ_ARTISTID, &track.artist_ids);
    tags.add_list(MUSICBRAINZ_ALBUMARTISTID, &release.artist_ids);
    tags.add_opt(
        MUSICBRAINZ_RELEASEGROUPID,
        release.release_group_id.as_deref(),
    );
    let labels = unique(release.labels.iter().filter_map(|l| l.name.as_deref()));
    tags.add_list("LABEL", &labels);
    let catalog_numbers = unique(
        release
            .labels
            .iter()
            .filter_map(|l| l.catalog_number.as_deref()),
    );
    tags.add_list("CATALOGNUMBER", &catalog_numbers);
    tags.add_opt("BARCODE", release.barcode.as_deref());
    tags.add_opt("RELEASECOUNTRY", release.country.as_deref());
    let types: Vec<String> = release
        .primary_type
        .iter()
        .chain(&release.secondary_types)
        .map(|t| t.to_lowercase())
        .collect();
    tags.add_list("RELEASETYPE", &unique(types.iter().map(String::as_str)));
    if let Some(status) = &release.status {
        tags.add("RELEASESTATUS", &status.to_lowercase());
    }
    tags.add_opt("ORIGINALDATE", release.first_release_date.as_deref());
    tags.add_opt("MEDIA", medium.format.as_deref());
    tags.add_list("ISRC", &track.isrcs);
    tags.0
}

/// Collects `(name, value)` pairs, skipping blank values.
#[derive(Default)]
struct Proposal(Vec<(String, String)>);

impl Proposal {
    fn add(&mut self, name: &str, value: &str) {
        let value = value.trim();
        if !value.is_empty() {
            self.0.push((name.to_string(), value.to_string()));
        }
    }

    fn add_opt(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value {
            self.add(name, value);
        }
    }

    fn add_list(&mut self, name: &str, values: &[String]) {
        self.add(name, &crate::tags::fields::join(values));
    }
}

/// A MusicBrainz genre name (lower case, `uk garage`) for a tag: English title
/// case whatever the interface language (`drum and bass` → `Drum and Bass`,
/// `synth-pop` → `Synth-Pop`), with known abbreviations in capitals
/// (`r&b` → `R&B`, `edm` → `EDM`, `uk garage` → `UK Garage`).
pub fn genre_display(name: &str) -> String {
    const UPPER: [&str; 13] = [
        "aor", "dnb", "ebm", "edm", "idm", "mpb", "nwobhm", "opm", "r&b", "rnb", "uk", "ukg", "us",
    ];
    fn flush(word: &mut String, out: &mut String) {
        if UPPER.contains(&word.to_ascii_lowercase().as_str()) {
            out.push_str(&word.to_ascii_uppercase());
        } else {
            out.push_str(word);
        }
        word.clear();
    }
    let titled = text::title_case_in(Lang::En, name.trim());
    let mut out = String::with_capacity(titled.len());
    let mut word = String::new();
    for c in titled.chars() {
        if c.is_whitespace() || matches!(c, '-' | '/' | '(' | ')') {
            flush(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn levenshtein_distances() {
        assert_eq!(levenshtein(&chars(""), &chars("")), 0);
        assert_eq!(levenshtein(&chars(""), &chars("abc")), 3);
        assert_eq!(levenshtein(&chars("abc"), &chars("")), 3);
        assert_eq!(levenshtein(&chars("kitten"), &chars("sitting")), 3);
        assert_eq!(levenshtein(&chars("flaw"), &chars("lawn")), 2);
        assert_eq!(levenshtein(&chars("işık"), &chars("isik")), 2);
        assert!(close(lev_similarity(&chars("abcd"), &chars("abcd")), 1.0));
        assert!(close(lev_similarity(&chars("abcd"), &chars("abce")), 0.75));
        assert!(close(lev_similarity(&[], &[]), 1.0));
    }

    /// Brute-force minimum over all injective row → column maps.
    fn brute_force(cost: &[Vec<f64>]) -> f64 {
        fn go(cost: &[Vec<f64>], row: usize, used: &mut Vec<bool>) -> f64 {
            if row == cost.len() {
                return 0.0;
            }
            let mut best = f64::INFINITY;
            for j in 0..used.len() {
                if !used[j] {
                    used[j] = true;
                    best = best.min(cost[row][j] + go(cost, row + 1, used));
                    used[j] = false;
                }
            }
            best
        }
        let mut used = vec![false; cost[0].len()];
        go(cost, 0, &mut used)
    }

    #[test]
    fn hungarian_finds_the_cheapest_assignment() {
        let cost = vec![
            vec![4.0, 1.0, 3.0],
            vec![2.0, 0.0, 5.0],
            vec![3.0, 2.0, 2.0],
        ];
        assert_eq!(hungarian(&cost), vec![Some(1), Some(0), Some(2)]);
        // More columns than rows.
        let wide = vec![vec![9.0, 2.0, 7.0, 8.0], vec![6.0, 4.0, 3.0, 7.0]];
        assert_eq!(hungarian(&wide), vec![Some(1), Some(2)]);
        // Invalid shapes give no assignment.
        assert_eq!(hungarian(&[vec![1.0], vec![2.0]]), vec![None, None]);
        assert!(hungarian(&[]).is_empty());
        // Optimal against brute force on pseudo-random matrices.
        let mut seed = 0x2545_f491_u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            ((seed >> 33) % 1000) as f64 / 100.0 - 3.0
        };
        for rows in 1..=5 {
            for cols in rows..=6 {
                for _ in 0..8 {
                    let cost: Vec<Vec<f64>> = (0..rows)
                        .map(|_| (0..cols).map(|_| next()).collect())
                        .collect();
                    let picked = hungarian(&cost);
                    let mut seen = vec![false; cols];
                    let mut total = 0.0;
                    for (row, col) in picked.iter().enumerate() {
                        let col = col.expect("every row assigned");
                        assert!(!seen[col], "column used twice");
                        seen[col] = true;
                        total += cost[row][col];
                    }
                    assert!((total - brute_force(&cost)).abs() < 1e-9);
                }
            }
        }
    }

    #[test]
    fn alignment_leaves_weak_pairs_unmatched() {
        // Row 1 only fits column 0, which row 0 wants more: row 1 stays out
        // rather than taking a pair below the threshold.
        let scores = vec![vec![0.95, 0.30], vec![0.80, 0.10]];
        assert_eq!(align(&scores, 2), vec![Some(0), None]);
        // Giving up a slightly better pair can fit two good ones.
        let scores = vec![vec![0.90, 0.85], vec![0.88, 0.20]];
        assert_eq!(align(&scores, 2), vec![Some(1), Some(0)]);
        assert_eq!(align(&[vec![0.2]], 1), vec![None]);
        assert_eq!(align(&[], 3), Vec::<Option<usize>>::new());
        assert_eq!(align(&[vec![], vec![]], 0), vec![None, None]);
    }

    #[test]
    fn greedy_takes_the_best_pairs_first() {
        let scores = vec![vec![0.90, 0.85], vec![0.88, 0.20], vec![0.1, 0.4]];
        assert_eq!(greedy(&scores, 2), vec![Some(0), None, Some(1)]);
    }

    #[test]
    fn duration_closeness_is_piecewise_linear() {
        assert!(close(duration_similarity(200_000, 200_000), 1.0));
        assert!(close(duration_similarity(200_000, 203_000), 1.0));
        assert!(close(duration_similarity(206_500, 200_000), 0.75));
        assert!(close(duration_similarity(200_000, 210_000), 0.5));
        assert!(close(duration_similarity(200_000, 220_000), 0.25));
        assert!(close(duration_similarity(200_000, 230_000), 0.0));
        assert!(close(duration_similarity(0, 600_000), 0.0));
    }

    #[test]
    fn folding_removes_case_and_diacritics() {
        assert_eq!(fold_for_match("Café Ünlü ŞARKI"), "cafe unlu sarki");
        assert_eq!(fold_for_match("Ærøskøbing Straße"), "aeroskobing strasse");
        assert_eq!(fold_for_match("İstanbul'da Işık"), "istanbul'da isik");
        assert_eq!(fold_for_match("Cafe\u{301}"), "cafe");
        assert_eq!(fold_for_match("Δέλτα"), "δέλτα");
        assert_eq!(alnum_key("Don't Stop (Live)!"), "dontstoplive");
    }

    #[test]
    fn title_keys_and_similarity() {
        let local = |s: &str| title_key(s, true);
        let release = |s: &str| title_key(s, false).expect("release key");
        let sim = |a: &str, b: &str| key_similarity(&local(a).expect("local key"), &release(b));
        assert!(close(sim("Harbour Lights", "Harbour Lights"), 1.0));
        assert!(close(sim("harbour lights!", "Harbour Lights"), 1.0));
        assert!(close(sim("01 - Harbour Lights", "Harbour Lights"), 1.0));
        assert!(close(sim("3. Harbour Lights", "Harbour Lights"), 1.0));
        assert!(close(sim("Café Nights", "Cafe Nights"), 1.0));
        // Decorations only match at 0.9.
        assert!(close(
            sim("Harbour Lights (Remastered 2011)", "Harbour Lights"),
            0.9
        ));
        assert!(close(sim("Harbour Lights - Live", "Harbour Lights"), 0.9));
        assert!(close(
            sim("Harbour Lights", "Harbour Lights feat. Mara Velden"),
            0.9
        ));
        // Unrelated titles stay below the floor, typos above.
        assert!(sim("Bonus Song", "Other Song") <= TITLE_FLOOR);
        assert!(sim("Paper Satelites", "Paper Satellites") > 0.9);
        // A number title keeps its number.
        assert!(close(sim("7 Seconds", "7 Seconds"), 1.0));
        assert_eq!(strip_track_prefix("7 Seconds"), "7 Seconds");
        assert_eq!(strip_track_prefix("1-800-273-8255"), "1-800-273-8255");
        assert_eq!(strip_track_prefix("2.5 Hours"), "2.5 Hours");
        assert_eq!(strip_track_prefix("03) Intro"), "Intro");
        assert_eq!(strip_track_prefix("12 - "), "12 - ");
        // Generic and blank local titles say nothing; release titles keep them.
        for generic in [
            "Track 01", "track1", "Piste 3", "Untitled", "02", "", "  -  ",
        ] {
            assert_eq!(local(generic), None, "{generic:?}");
        }
        assert!(local("1979").is_some());
        assert!(title_key("Untitled", false).is_some());
    }

    fn key(duration: u64, track: Option<u32>, disc: Option<u32>) -> LocalKey {
        LocalKey {
            duration: (duration > 0).then_some(duration),
            disc,
            track,
            title: None,
        }
    }

    fn slot(position: u32, medium_position: u32, duration: Option<u64>) -> Slot {
        Slot {
            medium: 0,
            track: 0,
            medium_position,
            position,
            duration,
            title: None,
        }
    }

    #[test]
    fn pair_score_formula() {
        let s = slot(3, 1, Some(200_000));
        // Perfect title and length.
        assert!(close(
            pair_score(Some(1.0), &key(200_500, Some(3), None), &s, false),
            1.0
        ));
        // Unknown title, exact length: 0.5·0.5 + 0.5.
        assert!(close(
            pair_score(None, &key(200_000, None, None), &s, false),
            0.75
        ));
        // Unknown length, exact title.
        assert!(close(
            pair_score(Some(1.0), &key(0, None, None), &s, false),
            0.75
        ));
        // Decorated title (0.9 → 0.8), exact length.
        assert!(close(
            pair_score(Some(0.9), &key(200_000, None, None), &s, false),
            0.9
        ));
        // Titles that do not resemble: halved.
        assert!(close(
            pair_score(Some(0.3), &key(200_000, None, None), &s, false),
            0.25
        ));
        // Same title, very different length.
        assert!(close(
            pair_score(Some(1.0), &key(300_000, None, None), &s, false),
            0.5
        ));
        // A disagreeing number costs 10 %.
        assert!(close(
            pair_score(Some(1.0), &key(200_000, Some(4), None), &s, false),
            0.9
        ));
        // Disc numbers only count across media.
        let k = key(200_000, Some(3), Some(2));
        assert!(close(pair_score(Some(1.0), &k, &s, false), 1.0));
        assert!(close(pair_score(Some(1.0), &k, &s, true), 0.9));
        assert!(close(
            pair_score(Some(1.0), &k, &slot(3, 2, Some(200_000)), true),
            1.0
        ));
    }

    #[test]
    fn search_query_forms() {
        assert_eq!(
            search_query("Northern Static", "Low Tide Radio", None),
            r#"release:"Low Tide Radio" AND artist:"Northern Static""#
        );
        assert_eq!(
            search_query(" ", "Low Tide Radio", Some(0)),
            r#"release:"Low Tide Radio""#
        );
        assert_eq!(
            search_query("AC/DC", "Who? (Live)", Some(12)),
            r#"(release:"Who\? \(Live\)" AND artist:"AC\/DC") OR (release:"Who\? \(Live\)" AND artist:"AC\/DC" AND (tracks:12 OR tracksmedium:12))"#
        );
        assert_eq!(search_query("", "", Some(3)), "");
        assert_eq!(
            release_url(" 5F6C2A3E-8B1D-4C9A-9E2F-1A7B3C5D7E90 "),
            "https://musicbrainz.org/ws/2/release/5F6C2A3E-8B1D-4C9A-9E2F-1A7B3C5D7E90?inc=recordings+artist-credits+labels+release-groups+media+genres+isrcs&fmt=json"
        );
    }

    #[test]
    fn release_ids_are_validated() {
        let id = "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90";
        assert_eq!(parse_release_id(id).as_deref(), Some(id));
        assert_eq!(
            parse_release_id(" 5F6C2A3E-8B1D-4C9A-9E2F-1A7B3C5D7E90 ").as_deref(),
            Some(id)
        );
        for link in [
            "https://musicbrainz.org/release/5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90",
            "https://musicbrainz.org/release/5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90/recordings",
            "musicbrainz.org/Release/5F6C2A3E-8b1d-4c9a-9e2f-1a7b3c5d7e90?tab=1",
            "https://beta.musicbrainz.org/release/5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90#tracks",
        ] {
            assert_eq!(parse_release_id(link).as_deref(), Some(id), "{link}");
        }
        for bad in [
            "",
            "5f6c2a3e8b1d4c9a9e2f1a7b3c5d7e90",
            "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e9",
            "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e9g",
            "https://musicbrainz.org/release-group/5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90",
            "https://musicbrainz.org/release/",
            "ılık-8b1d-4c9a-9e2f-1a7b3c5d7e90",
        ] {
            assert_eq!(parse_release_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn genre_names_are_capitalized() {
        for (raw, want) in [
            ("rock", "Rock"),
            ("drum and bass", "Drum and Bass"),
            ("synth-pop", "Synth-Pop"),
            ("r&b", "R&B"),
            ("contemporary r&b", "Contemporary R&B"),
            ("edm", "EDM"),
            ("uk garage", "UK Garage"),
            ("k-pop", "K-Pop"),
            ("indie", "Indie"),
            ("hip hop", "Hip Hop"),
            (" a cappella ", "A Cappella"),
            ("", ""),
        ] {
            assert_eq!(genre_display(raw), want, "{raw}");
        }
        // English rules even with a Turkish interface.
        assert_eq!(text::title_case_in(Lang::Tr, "indie"), "İndie");
        assert_eq!(genre_display("indie"), "Indie");
    }

    #[test]
    fn genres_merge_by_votes() {
        let g = |name: &str, count: i64| RawGenre {
            name: name.into(),
            count,
        };
        let release = [g("dream pop", 3), g("Shoegaze", 5)];
        let group = [
            g("shoegaze", 4),
            g("indie rock", 1),
            g("noise", -2),
            g(" ", 9),
        ];
        assert_eq!(
            merge_genres(&[&release, &group]),
            vec!["Shoegaze", "dream pop", "indie rock", "noise"]
        );
        assert!(merge_genres(&[]).is_empty());
    }

    #[test]
    fn errors_describe_themselves() {
        assert_eq!(
            MbError::Status(500).to_string(),
            "MusicBrainz: HTTP status 500"
        );
        assert_eq!(
            MbError::Parse("x".into()).to_string(),
            "MusicBrainz: invalid response: x"
        );
        assert_eq!(
            MbError::Net(NetError::Timeout).to_string(),
            "MusicBrainz: request timed out"
        );
        assert_eq!(
            MbError::Backoff { retry_after_s: 4 }.to_string(),
            "MusicBrainz is busy; retry in 4 s"
        );
        assert!(MbError::Backoff { retry_after_s: 4 }.is_retryable());
        assert_eq!(
            MbError::Backoff { retry_after_s: 4 }.retry_after_s(),
            Some(4)
        );
        assert!(MbError::Net(NetError::Timeout).is_retryable());
        assert!(!MbError::Net(NetError::Parse(String::new())).is_retryable());
        assert!(MbError::Status(502).is_retryable());
        assert!(!MbError::Status(400).is_retryable());
        assert!(!MbError::NotFound.is_retryable());
        assert!(!MbError::InvalidId("x".into()).is_retryable());
        assert_eq!(MbError::NotFound.retry_after_s(), None);
    }

    #[test]
    fn media_summary_groups_formats() {
        let medium = |format: Option<&str>| MediumInfo {
            format: format.map(str::to_string),
            track_count: 10,
        };
        let c = |media: Vec<MediumInfo>| ReleaseCandidate {
            media,
            ..ReleaseCandidate::default()
        };
        assert_eq!(c(vec![]).media_summary(), "");
        assert_eq!(c(vec![medium(Some("CD"))]).media_summary(), "CD");
        assert_eq!(
            c(vec![
                medium(Some("CD")),
                medium(Some("CD")),
                medium(Some("DVD-Video"))
            ])
            .media_summary(),
            "2×CD + DVD-Video"
        );
        assert_eq!(
            c(vec![medium(None), medium(Some("12\" Vinyl"))]).media_summary(),
            "? + 12\" Vinyl"
        );
    }
}
