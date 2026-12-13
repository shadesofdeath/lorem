//! Similar artists from online services (for the "similar artists" radio).
//!
//! * Online: Last.fm `artist.getSimilar` ([`get_similar`]). It needs only an
//!   API key — no secret, no session: the user's `[lastfm] api_key`, else the
//!   key built in at compile time ([`api_key`]). Without one,
//!   [`SimilarError::NoApiKey`] comes back and nothing is sent.
//! * [`match_library`] finds Last.fm's artists among the library's.
//! * Offline: [`rank_local`] orders library artists by genre overlap, era and
//!   plays — the fallback without a key or a connection, and for artists
//!   Last.fm does not know.
//! * [`radio_queue`] builds the radio's queue from the seed and the similar
//!   artists found in the library ([`similar_keys`]): pure, no network.
//!
//! A request carries nothing but the seed artist's name and the API key. Send
//! it through [`limited`] (Last.fm allows about five requests per second);
//! [`get_similar`] blocks: call it on a worker thread. Caching the answers is
//! the caller's business.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

use serde_json::Value;

use crate::library::track::TrackInfo;
use crate::net::http::{self, Http, NetError, Request};
use crate::net::limit::{LimitedHttp, RateLimiter, DEFAULT_RETRY_AFTER, MAX_DEFER};
use crate::net::url;
use crate::playlist::ops::XorShift;
use crate::playlist::smart_shuffle::{self, Candidate};
use crate::tags::musicbrainz::fold_for_match;

/// Last.fm web service root.
pub const API_ROOT: &str = crate::integrations::lastfm::API_ROOT;
/// Host of [`API_ROOT`]: the [`RateLimiter`] key.
pub const LASTFM_HOST: &str = "ws.audioscrobbler.com";
/// Spacing of Last.fm requests (at most five per second).
pub const MIN_INTERVAL_MS: u64 = 200;
/// Longest wait for a Last.fm slot through [`limited`]; past it the request is
/// not sent and comes back as [`SimilarError::RateLimited`].
pub const MAX_LIMITER_WAIT: Duration = Duration::from_secs(5);
/// Similar artists asked for when the caller gives no limit.
pub const DEFAULT_LIMIT: u32 = 50;
/// Most similar artists asked for.
pub const MAX_LIMIT: u32 = 100;

/// Weight of the genre overlap in [`rank_local`].
pub const GENRE_WEIGHT: f32 = 0.6;
/// Weight of the era proximity in [`rank_local`].
pub const ERA_WEIGHT: f32 = 0.3;
/// Weight of the popularity prior in [`rank_local`].
pub const PLAYS_WEIGHT: f32 = 0.1;
/// Years apart at which two eras have nothing in common any more.
pub const ERA_SPAN_YEARS: i32 = 20;

/// Last.fm API key built in at compile time, if any.
const BUILT_IN_KEY: Option<&str> = option_env!("LOREM_LASTFM_KEY");
/// Last.fm error code: the artist is unknown.
const ERROR_NOT_FOUND: u32 = 6;
/// Genre words that carry no meaning of their own.
const STOP_WORDS: [&str; 4] = ["and", "music", "of", "the"];

/// A similar artist from Last.fm.
#[derive(Debug, Clone, PartialEq)]
pub struct SimilarArtist {
    pub name: String,
    /// Similarity 0–1 as Last.fm rates it (1 = most similar).
    pub match_score: f32,
    /// MusicBrainz artist ID, when Last.fm knows it.
    pub mbid: Option<String>,
}

/// Similar-artist lookup failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimilarError {
    /// No Last.fm API key configured or built in; nothing was sent.
    NoApiKey,
    /// Last.fm error 6: it does not know the artist (Last.fm's message).
    ArtistNotFound(String),
    /// Another error reported by Last.fm (`{"error": code, "message": …}`):
    /// 10 invalid API key, 26 suspended key, 29 rate limit exceeded, …
    Api { code: u32, message: String },
    /// HTTP 429 without a Last.fm error body (also the rate limiter's): ask
    /// again in `retry_after_s` seconds at the earliest.
    RateLimited { retry_after_s: u64 },
    /// HTTP error without a Last.fm error body.
    Status(u16),
    /// Unexpected response body.
    Parse(String),
    /// Transport failure.
    Net(NetError),
}

impl SimilarError {
    /// Temporary: operation failed in the backend (8), service offline (11),
    /// temporary error (16), rate limit (29 or HTTP 429), transport errors,
    /// HTTP 5xx and unreadable responses.
    pub fn is_retryable(&self) -> bool {
        match self {
            SimilarError::Api { code, .. } => matches!(code, 8 | 11 | 16 | 29),
            SimilarError::RateLimited { .. } | SimilarError::Parse(_) => true,
            SimilarError::Net(e) => e.is_transient(),
            SimilarError::Status(status) => *status >= 500,
            SimilarError::NoApiKey | SimilarError::ArtistNotFound(_) => false,
        }
    }

    /// The API key is missing or rejected — invalid (10), suspended (26) or
    /// an authentication failure (4): the user has to fix the key.
    pub fn is_auth(&self) -> bool {
        match self {
            SimilarError::NoApiKey => true,
            SimilarError::Api { code, .. } => matches!(code, 4 | 10 | 26),
            _ => false,
        }
    }

    /// Seconds to wait before the next request, for [`SimilarError::RateLimited`].
    pub fn retry_after_s(&self) -> Option<u64> {
        match self {
            SimilarError::RateLimited { retry_after_s } => Some(*retry_after_s),
            _ => None,
        }
    }
}

impl fmt::Display for SimilarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // In the interface language, like the other Last.fm messages (§18).
        let api = |f: &mut fmt::Formatter<'_>, code: u32, message: &str| {
            if message.is_empty() {
                f.write_str(&crate::t!("net.lastfm_error", code = code))
            } else {
                f.write_str(&crate::t!(
                    "net.lastfm_error_message",
                    code = code,
                    message = message
                ))
            }
        };
        match self {
            SimilarError::NoApiKey => write!(f, "Last.fm: {}", crate::t!("net.lastfm_no_key")),
            SimilarError::ArtistNotFound(message) => api(f, ERROR_NOT_FOUND, message),
            SimilarError::Api { code, message } => api(f, *code, message),
            SimilarError::RateLimited { .. } => {
                f.write_str(&crate::t!("net.lastfm_http", status = 429))
            }
            SimilarError::Status(status) => {
                f.write_str(&crate::t!("net.lastfm_http", status = status))
            }
            SimilarError::Parse(msg) => {
                f.write_str(&crate::t!("net.lastfm_invalid", message = msg))
            }
            SimilarError::Net(e) => write!(f, "Last.fm: {e}"),
        }
    }
}

impl std::error::Error for SimilarError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            SimilarError::Net(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NetError> for SimilarError {
    fn from(e: NetError) -> Self {
        SimilarError::Net(e)
    }
}

/// The Last.fm API key for [`get_similar`]: `configured` (`[lastfm] api_key`)
/// when set, else the key built in at compile time (`LOREM_LASTFM_KEY`), else
/// `None`. Unlike scrobbling, no secret is needed.
pub fn api_key(configured: &str) -> Option<String> {
    pick_key(configured, BUILT_IN_KEY)
}

fn pick_key(configured: &str, built_in: Option<&str>) -> Option<String> {
    [Some(configured), built_in]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|k| !k.is_empty())
        .map(str::to_string)
}

/// `http` paced for Last.fm: raises `limiter`'s spacing for [`LASTFM_HOST`]
/// to at least [`MIN_INTERVAL_MS`] and wraps `http` so that every request
/// waits for its slot (at most [`MAX_LIMITER_WAIT`]) and every 503/429 defers
/// the host. Share one limiter between all Last.fm callers.
pub fn limited<'a>(http: &'a dyn Http, limiter: &'a RateLimiter) -> LimitedHttp<'a> {
    limiter.ensure_interval(LASTFM_HOST, Duration::from_millis(MIN_INTERVAL_MS));
    LimitedHttp::new(http, limiter, MAX_LIMITER_WAIT)
}

/// `artist.getSimilar` URL: `…/2.0/?method=artist.getsimilar&artist=…&
/// api_key=…&format=json&limit=…&autocorrect=1`. `autocorrect` lets Last.fm
/// fix common misspellings of the artist.
pub fn similar_url(api_key: &str, artist: &str, limit: u32) -> String {
    let limit = limit.to_string();
    let query = url::query(&[
        ("method", "artist.getsimilar"),
        ("artist", artist),
        ("api_key", api_key),
        ("format", "json"),
        ("limit", &limit),
        ("autocorrect", "1"),
    ]);
    format!("{API_ROOT}?{query}")
}

/// Artists similar to `artist`, most similar first (Last.fm's order; each
/// name once). `limit` 0 asks for [`DEFAULT_LIMIT`]; more than [`MAX_LIMIT`]
/// asks for that many. A blank `api_key` gives [`SimilarError::NoApiKey`]
/// and a blank `artist` no artists, both without a request. A Last.fm error
/// body wins over the HTTP status: error 6 is
/// [`SimilarError::ArtistNotFound`].
pub fn get_similar(
    http: &dyn Http,
    api_key: &str,
    artist: &str,
    limit: u32,
) -> Result<Vec<SimilarArtist>, SimilarError> {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        return Err(SimilarError::NoApiKey);
    }
    let artist = artist.trim();
    if artist.is_empty() {
        return Ok(Vec::new());
    }
    let limit = if limit == 0 {
        DEFAULT_LIMIT
    } else {
        limit.min(MAX_LIMIT)
    };
    let req = Request::get(similar_url(api_key, artist, limit))
        .header("Accept", "application/json")
        .header("User-Agent", &crate::build_info::user_agent());
    let resp = http::fetch(http, &req)?;
    let value = serde_json::from_str::<Value>(&resp.text()).ok();
    if let Some(error) = value.as_ref().and_then(api_error) {
        return Err(error);
    }
    if !resp.is_success() {
        return Err(match resp.status {
            429 => SimilarError::RateLimited {
                retry_after_s: resp
                    .retry_after_s()
                    .unwrap_or(DEFAULT_RETRY_AFTER.as_secs())
                    .clamp(1, MAX_DEFER.as_secs()),
            },
            status => SimilarError::Status(status),
        });
    }
    match value {
        Some(value) => similar_from(&value),
        None => Err(SimilarError::Parse("response is not JSON".into())),
    }
}

/// Parses an `artist.getSimilar` response: `similarartists.artist` as a list
/// (or a single object, as Last.fm sends one result), `match` as a number or
/// a string, an empty `mbid` as none. Entries without a name are skipped,
/// repeated names (same [`name_key`]) kept once. An error body gives its
/// error.
pub fn parse_similar(json: &str) -> Result<Vec<SimilarArtist>, SimilarError> {
    let value: Value =
        serde_json::from_str(json).map_err(|e| SimilarError::Parse(e.to_string()))?;
    if let Some(error) = api_error(&value) {
        return Err(error);
    }
    similar_from(&value)
}

fn similar_from(value: &Value) -> Result<Vec<SimilarArtist>, SimilarError> {
    let Some(root) = value.get("similarartists").filter(|v| v.is_object()) else {
        return Err(SimilarError::Parse("missing similarartists".into()));
    };
    let entries: Vec<&Value> = match root.get("artist") {
        Some(Value::Array(list)) => list.iter().collect(),
        Some(one @ Value::Object(_)) => vec![one],
        _ => Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut out: Vec<SimilarArtist> = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() || !seen.insert(name_key(name)) {
            continue;
        }
        let mbid = entry
            .get("mbid")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string);
        out.push(SimilarArtist {
            name: name.to_string(),
            match_score: entry.get("match").map_or(0.0, match_value),
            mbid,
        });
    }
    out.sort_by(|a, b| b.match_score.total_cmp(&a.match_score));
    Ok(out)
}

/// A `match` value (`"0.857727"` or `0.857727`) in 0–1; 0 when unreadable.
fn match_value(v: &Value) -> f32 {
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    n.filter(|n| n.is_finite())
        .map_or(0.0, |n| n.clamp(0.0, 1.0) as f32)
}

/// The error of a Last.fm error body (`{"error": 6, "message": "…"}`; the
/// code may be a string).
fn api_error(value: &Value) -> Option<SimilarError> {
    let code = match value.get("error")? {
        Value::Number(n) => n.as_u64()?,
        Value::String(s) => s.trim().parse().ok()?,
        _ => return None,
    };
    let code = u32::try_from(code).unwrap_or(u32::MAX);
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some(if code == ERROR_NOT_FOUND {
        SimilarError::ArtistNotFound(message)
    } else {
        SimilarError::Api { code, message }
    })
}

/// Comparison key of an artist name: case, diacritics and punctuation
/// ignored, `&`/`+` read as "and", a leading "The" (or trailing ", The")
/// dropped — `The Beatles`, `Beatles, The` and `beatles` match, and so do
/// `Simon & Garfunkel` and `Simon and Garfunkel`. A name without letters or
/// digits (`!!!`) is its own key.
pub fn name_key(name: &str) -> String {
    let folded = fold_for_match(name);
    let folded = folded.trim();
    let folded = folded.strip_suffix(", the").unwrap_or(folded);
    let spaced = folded.replace(['&', '+'], " and ");
    let words: Vec<&str> = spaced
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let words = match words.split_first() {
        Some((&"the", rest)) if !rest.is_empty() => rest,
        _ => &words[..],
    };
    let key = words.concat();
    if key.is_empty() {
        folded.chars().filter(|c| !c.is_whitespace()).collect()
    } else {
        key
    }
}

/// The similar artists that are in the library: `(library index, match
/// score)` in `similar`'s order, each library artist once, compared by
/// [`name_key`].
pub fn match_library(similar: &[SimilarArtist], library: &[String]) -> Vec<(usize, f32)> {
    let mut index: HashMap<String, usize> = HashMap::with_capacity(library.len());
    for (i, name) in library.iter().enumerate() {
        let key = name_key(name);
        if !key.is_empty() {
            index.entry(key).or_insert(i);
        }
    }
    let mut used = HashSet::new();
    similar
        .iter()
        .filter_map(|s| {
            let i = *index.get(&name_key(&s.name))?;
            used.insert(i).then_some((i, s.match_score))
        })
        .collect()
}

/// What the library knows about an artist, for [`rank_local`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArtistProfile {
    pub name: String,
    /// Genre tags of the artist's tracks (an entry may hold several values
    /// separated by `;`, `/`, `,` or `|`).
    pub genres: Vec<String>,
    /// First and last year of the artist's tracks; `None` when unknown.
    pub years: Option<(i32, i32)>,
    /// Plays of the artist's tracks.
    pub play_count: u64,
}

impl ArtistProfile {
    /// The profile of `name` from its tracks: their genre tags (each once),
    /// the range of the years in their date tags and their plays summed.
    pub fn from_tracks<'a>(
        name: &str,
        tracks: impl IntoIterator<Item = &'a TrackInfo>,
    ) -> ArtistProfile {
        let mut profile = ArtistProfile {
            name: name.to_string(),
            ..ArtistProfile::default()
        };
        let mut seen = HashSet::new();
        for track in tracks {
            let genre = track.genre.trim();
            if !genre.is_empty() && seen.insert(fold_for_match(genre)) {
                profile.genres.push(genre.to_string());
            }
            let year = crate::library::db::year_of(&track.date).and_then(|y| i32::try_from(y).ok());
            if let Some(y) = year {
                profile.years = Some(match profile.years {
                    Some((lo, hi)) => (lo.min(y), hi.max(y)),
                    None => (y, y),
                });
            }
            profile.play_count = profile
                .play_count
                .saturating_add(u64::from(track.play_count));
        }
        profile
    }
}

/// Library artists ranked by likeness to `seed`, without Last.fm:
/// `(candidate index, score)`, best first (ties by index), for every
/// candidate except the seed itself (same [`name_key`]) and blank names.
///
/// `score = 0.6·G + 0.3·E + 0.1·P`, each part in 0–1:
/// - `G`, genre overlap: the Jaccard index `|A ∩ B| / |A ∪ B|` of the genre
///   token sets — each genre value folded (case, diacritics), split into
///   words (spaces, `-`, `_`; `&` and `n` read as "and"; "and", "the",
///   "of", "music" dropped), every word plus the joined words of a
///   multi-word genre (`Synth-Pop` → `synth`, `pop`, `synthpop`); 0 when
///   either side has no genre;
/// - `E`, era proximity: `1 − min(gap, 20) / 20`, `gap` the years between
///   the two year ranges (0 when they overlap); 0.5 when either is unknown;
/// - `P`, popularity prior: `ln(1 + plays) / ln(1 + most plays of the
///   ranked candidates)`; 0 when none of them has been played.
pub fn rank_local(seed: &ArtistProfile, candidates: &[ArtistProfile]) -> Vec<(usize, f32)> {
    let seed_key = name_key(&seed.name);
    let seed_tokens = genre_tokens(&seed.genres);
    let ranked_ones: Vec<(usize, &ArtistProfile)> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            let key = name_key(&c.name);
            !key.is_empty() && key != seed_key
        })
        .collect();
    let max_plays = ranked_ones
        .iter()
        .map(|(_, c)| c.play_count)
        .max()
        .unwrap_or(0);
    let mut ranked: Vec<(usize, f32)> = ranked_ones
        .into_iter()
        .map(|(i, c)| {
            let genre = jaccard(&seed_tokens, &genre_tokens(&c.genres));
            let era = era_proximity(seed.years, c.years);
            let plays = popularity(c.play_count, max_plays);
            (
                i,
                GENRE_WEIGHT * genre + ERA_WEIGHT * era + PLAYS_WEIGHT * plays,
            )
        })
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked
}

/// Genre tokens of [`rank_local`].
fn genre_tokens(genres: &[String]) -> HashSet<String> {
    let mut tokens = HashSet::new();
    for genre in genres {
        for part in genre.split([';', '/', ',', '|']) {
            let folded = fold_for_match(part);
            let words: Vec<String> = folded
                .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
                .map(|w| {
                    w.chars()
                        .filter(|c| c.is_alphanumeric() || *c == '&')
                        .collect::<String>()
                })
                .filter(|w| !w.is_empty())
                .map(|w| match w.as_str() {
                    "&" | "n" => "and".to_string(),
                    _ => w,
                })
                .filter(|w| !STOP_WORDS.contains(&w.as_str()))
                .collect();
            if words.len() > 1 {
                tokens.insert(words.concat());
            }
            tokens.extend(words);
        }
    }
    tokens
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let common = a.intersection(b).count();
    let all = a.len() + b.len() - common;
    common as f32 / all as f32
}

fn era_proximity(a: Option<(i32, i32)>, b: Option<(i32, i32)>) -> f32 {
    let (Some(a), Some(b)) = (a, b) else {
        return 0.5;
    };
    let (a_lo, a_hi) = (a.0.min(a.1), a.0.max(a.1));
    let (b_lo, b_hi) = (b.0.min(b.1), b.0.max(b.1));
    let gap = a_lo.max(b_lo).saturating_sub(a_hi.min(b_hi)).max(0);
    1.0 - gap.min(ERA_SPAN_YEARS) as f32 / ERA_SPAN_YEARS as f32
}

fn popularity(plays: u64, max_plays: u64) -> f32 {
    if max_plays == 0 {
        return 0.0;
    }
    ((plays as f64).ln_1p() / (max_plays as f64).ln_1p()) as f32
}

// -- Similar-artist radio -------------------------------------------------------------

/// Where a similar-artist radio starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioSeed {
    /// An artist, by [`smart_shuffle::artist_key`].
    Artist(u64),
    /// A track, by [`Candidate::id`]: its artist seeds the radio; the track itself
    /// (playing already) is left out.
    Track(i64),
}

/// How [`radio_queue`] fills the queue.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadioOptions {
    /// Tracks in the queue.
    pub len: usize,
    /// Weight of the seed artist beside the similar artists' match scores (0–1):
    /// 1 = as much as a perfect match.
    pub seed_weight: f32,
    /// Similar artists matching less than this are left out.
    pub min_similarity: f32,
    /// Most similar artists in one queue (the best matches; the seed comes on top).
    pub max_artists: usize,
    /// Tracks played less than this many seconds before `shuffle.now` are left out
    /// while there are enough others.
    pub recent_secs: i64,
    /// Spacing, weights and "now" of the order.
    pub shuffle: smart_shuffle::Options,
}

impl Default for RadioOptions {
    fn default() -> RadioOptions {
        RadioOptions {
            len: 50,
            seed_weight: 1.0,
            min_similarity: 0.05,
            max_artists: 30,
            recent_secs: 2 * 86_400,
            shuffle: smart_shuffle::Options::default(),
        }
    }
}

/// The artist names of library tracks to give [`match_library`] or (as profile
/// names) [`rank_local`], so that [`similar_keys`] finds the artists
/// [`Candidate::from_track`] gives the tracks: each track's artist tag's first
/// value (album artist when blank), each artist once, first spelling seen.
pub fn radio_artists<'a>(tracks: impl IntoIterator<Item = &'a TrackInfo>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for track in tracks {
        let tag = if track.artist.trim().is_empty() {
            &track.album_artist
        } else {
            &track.artist
        };
        let Some(first) = crate::library::db::split_values(tag).first().copied() else {
            continue;
        };
        let key = smart_shuffle::artist_key(first);
        if key != 0 && seen.insert(key) {
            names.push(first.to_string());
        }
    }
    names
}

/// `(library index, score)` pairs of [`match_library`] or [`rank_local`] as
/// `(artist key, score)` for [`radio_queue`]; `library` is the list they indexed.
pub fn similar_keys(matches: &[(usize, f32)], library: &[String]) -> Vec<(u64, f32)> {
    matches
        .iter()
        .filter_map(|&(i, score)| {
            let key = smart_shuffle::artist_key(library.get(i)?);
            (key != 0).then_some((key, score))
        })
        .collect()
}

/// The radio's queue: up to `opts.len` track ids (`Candidate::id`) of the seed
/// artist and the similar artists (`similar`: artist key and match score, as from
/// [`similar_keys`]), in a smart-shuffled order.
///
/// * Each artist's share of the queue follows its weight: the seed's is
///   `seed_weight`, a similar artist's its score (at least `min_similarity`, the
///   best `max_artists`, an artist listed twice counts once with its best score).
///   Artists without tracks give their share to the others.
/// * Tracks in `exclude` (the current queue, say), repeated ids and the seed track
///   are left out, and so are tracks played in the last `recent_secs` unless fewer
///   than `len` tracks would be left.
/// * Within an artist, tracks are drawn by [`smart_shuffle::weight`]; the order
///   keeps artists and albums apart ([`smart_shuffle::shuffle_weighted`]).
///
/// Deterministic for `rng_seed`; no network, no database.
pub fn radio_queue(
    seed: RadioSeed,
    similar: &[(u64, f32)],
    tracks: &[Candidate],
    exclude: &[i64],
    opts: &RadioOptions,
    rng_seed: u64,
) -> Vec<i64> {
    if opts.len == 0 || tracks.is_empty() {
        return Vec::new();
    }
    let (seed_artist, seed_track) = match seed {
        RadioSeed::Artist(key) => (key, None),
        RadioSeed::Track(id) => (
            tracks.iter().find(|c| c.id == id).map_or(0, |c| c.artist),
            Some(id),
        ),
    };

    // Artist weights: the seed first, then the best matches.
    let mut matched: Vec<(u64, f32)> = Vec::new();
    for &(key, score) in similar {
        if key == 0 || key == seed_artist || score.is_nan() || score < opts.min_similarity {
            continue;
        }
        match matched.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = entry.1.max(score),
            None => matched.push((key, score)),
        }
    }
    matched.sort_by(|a, b| b.1.total_cmp(&a.1));
    matched.truncate(opts.max_artists);
    let mut artists: Vec<(u64, f64)> = Vec::with_capacity(matched.len() + 1);
    if seed_artist != 0 && opts.seed_weight > 0.0 {
        artists.push((seed_artist, f64::from(opts.seed_weight)));
    }
    artists.extend(matched.iter().map(|&(k, s)| (k, f64::from(s))));
    let slot: HashMap<u64, usize> = artists
        .iter()
        .enumerate()
        .map(|(i, &(k, _))| (k, i))
        .collect();

    // Each artist's tracks: fresh ones, and recently played ones in reserve.
    let mut skip: HashSet<i64> = exclude.iter().copied().collect();
    skip.extend(seed_track);
    let now = opts.shuffle.now;
    let recent = |c: &Candidate| {
        now > 0 && c.last_played > 0 && now.saturating_sub(c.last_played) < opts.recent_secs
    };
    let mut fresh: Vec<Vec<usize>> = vec![Vec::new(); artists.len()];
    let mut reserve: Vec<Vec<usize>> = vec![Vec::new(); artists.len()];
    let mut fresh_count = 0;
    for (i, c) in tracks.iter().enumerate() {
        let Some(&a) = slot.get(&c.artist) else {
            continue;
        };
        if !skip.insert(c.id) {
            continue;
        }
        if recent(c) {
            reserve[a].push(i);
        } else {
            fresh[a].push(i);
            fresh_count += 1;
        }
    }
    if fresh_count < opts.len {
        for (f, r) in fresh.iter_mut().zip(reserve.iter_mut()) {
            f.append(r);
        }
    }
    let total: f64 = artists
        .iter()
        .zip(&fresh)
        .filter(|(_, pool)| !pool.is_empty())
        .map(|(&(_, w), _)| w)
        .sum();
    if total <= 0.0 {
        return Vec::new();
    }

    // Draw about twice each artist's share, so that the order has room to space
    // them; each track then weighs its artist's share split by track weight.
    let mut rng = XorShift::new(rng_seed);
    let mut picked: Vec<Candidate> = Vec::new();
    let mut weights: Vec<f64> = Vec::new();
    for (&(_, artist_weight), pool) in artists.iter().zip(&fresh) {
        if pool.is_empty() {
            continue;
        }
        let share = artist_weight / total;
        let quota = ((2.0 * opts.len as f64 * share).ceil() as usize).clamp(1, pool.len());
        let mut raced: Vec<(f64, usize, f64)> = pool
            .iter()
            .map(|&i| {
                let w = tracks
                    .get(i)
                    .map_or(1.0, |c| smart_shuffle::weight(c, &opts.shuffle));
                let u = ((rng.next_u64() >> 11) + 1) as f64 / (1u64 << 53) as f64;
                (-u.ln() / w, i, w)
            })
            .collect();
        raced.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        raced.truncate(quota);
        let sum: f64 = raced.iter().map(|r| r.2).sum();
        for (_, i, w) in raced {
            if let Some(&c) = tracks.get(i) {
                picked.push(c);
                weights.push(share * w / sum);
            }
        }
    }
    let order = smart_shuffle::shuffle_weighted(&picked, &weights, &opts.shuffle, rng.next_u64());
    order
        .into_iter()
        .take(opts.len)
        .filter_map(|i| picked.get(i).map(|c| c.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn set(words: &[&str]) -> HashSet<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn keys_come_from_config_or_build() {
        assert_eq!(pick_key(" abc ", Some("built")).as_deref(), Some("abc"));
        assert_eq!(pick_key("", Some("built")).as_deref(), Some("built"));
        assert_eq!(pick_key("  ", Some(" ")), None);
        assert_eq!(pick_key("", None), None);
    }

    #[test]
    fn names_compare_loosely() {
        assert_eq!(name_key("The Beatles"), "beatles");
        assert_eq!(name_key("Beatles, The"), "beatles");
        assert_eq!(name_key("  beatles "), "beatles");
        assert_eq!(
            name_key("Simon & Garfunkel"),
            name_key("Simon and Garfunkel")
        );
        assert_eq!(name_key("Sigur Rós"), "sigurros");
        assert_eq!(name_key("AC/DC"), "acdc");
        assert_eq!(name_key("The The"), "the");
        assert_eq!(name_key("Işıl Kaya"), name_key("ISIL KAYA"));
        assert_eq!(name_key("!!!"), "!!!");
        assert_eq!(name_key("   "), "");
        assert_ne!(name_key("Theatre"), name_key("Atre"));
    }

    #[test]
    fn genre_tokens_split_and_normalise() {
        assert_eq!(
            genre_tokens(&["Synth-Pop".into()]),
            set(&["synth", "pop", "synthpop"])
        );
        assert_eq!(
            genre_tokens(&["Drum & Bass".into()]),
            genre_tokens(&["drum and bass".into()])
        );
        assert_eq!(
            genre_tokens(&["drum 'n' bass".into()]),
            set(&["drum", "bass", "drumbass"])
        );
        assert_eq!(
            genre_tokens(&["Rock; Indie Rock".into(), "rock".into()]),
            set(&["rock", "indie", "indierock"])
        );
        assert_eq!(genre_tokens(&["R&B".into()]), set(&["r&b"]));
        assert_eq!(genre_tokens(&["World Music".into()]), set(&["world"]));
        assert_eq!(
            genre_tokens(&["Türkçe Pop".into()]),
            set(&["turkce", "pop", "turkcepop"])
        );
        assert!(genre_tokens(&["Music".into(), " ".into()]).is_empty());
    }

    #[test]
    fn similarity_parts() {
        assert!(close(
            jaccard(&set(&["a", "b"]), &set(&["b", "c"])),
            1.0 / 3.0
        ));
        assert!(close(jaccard(&set(&[]), &set(&["b"])), 0.0));
        assert!(close(
            era_proximity(Some((1990, 1999)), Some((1995, 2005))),
            1.0
        ));
        assert!(close(
            era_proximity(Some((1970, 1975)), Some((1985, 1990))),
            0.5
        ));
        assert!(close(
            era_proximity(Some((1960, 1965)), Some((2001, 2010))),
            0.0
        ));
        assert!(close(
            era_proximity(Some((1999, 1990)), Some((2004, 2004))),
            0.75
        ));
        assert!(close(era_proximity(None, Some((2001, 2010))), 0.5));
        assert!(close(popularity(0, 0), 0.0));
        assert!(close(popularity(0, 10), 0.0));
        assert!(close(popularity(10, 10), 1.0));
        assert!(close(popularity(3, 15), 0.5));
    }

    #[test]
    fn match_values_are_clamped() {
        assert!(close(match_value(&Value::from("0.25")), 0.25));
        assert!(close(match_value(&Value::from(0.5)), 0.5));
        assert!(close(match_value(&Value::from("1.7")), 1.0));
        assert!(close(match_value(&Value::from(-1)), 0.0));
        assert!(close(match_value(&Value::from("n/a")), 0.0));
        assert!(close(match_value(&Value::Null), 0.0));
    }

    #[test]
    fn url_carries_the_parameters_in_order() {
        assert_eq!(
            similar_url("k3y", "Sigur Rós & Co", 50),
            "https://ws.audioscrobbler.com/2.0/?method=artist.getsimilar&artist=Sigur%20R%C3%B3s%20%26%20Co&api_key=k3y&format=json&limit=50&autocorrect=1"
        );
    }

    #[test]
    fn errors_describe_themselves() {
        assert_eq!(
            SimilarError::NoApiKey.to_string(),
            "Last.fm: API key not set"
        );
        assert_eq!(
            SimilarError::ArtistNotFound("The artist you supplied could not be found".into())
                .to_string(),
            "Last.fm error 6: The artist you supplied could not be found"
        );
        assert_eq!(
            SimilarError::Api {
                code: 10,
                message: String::new()
            }
            .to_string(),
            "Last.fm error 10"
        );
        assert_eq!(
            SimilarError::Status(502).to_string(),
            "Last.fm returned HTTP 502"
        );
        assert_eq!(
            SimilarError::RateLimited { retry_after_s: 3 }.to_string(),
            "Last.fm returned HTTP 429"
        );
        assert!(SimilarError::NoApiKey.is_auth());
        assert!(!SimilarError::NoApiKey.is_retryable());
        assert_eq!(
            SimilarError::RateLimited { retry_after_s: 3 }.retry_after_s(),
            Some(3)
        );
        assert_eq!(SimilarError::Status(500).retry_after_s(), None);
    }
}
