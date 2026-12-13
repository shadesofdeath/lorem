//! Finding the lyrics of a track (README §13.1): embedded tags → `.lrc` /
//! `.txt` next to the file → global lyrics folder → local cache → LRCLIB.
//!
//! The first synced result wins. A plain one is kept while the later sources
//! are searched for a synced one, and shown when none has it; between several
//! plain results the earliest source wins, and a plain text also beats an
//! "instrumental" answer from LRCLIB.
//!
//! Only LRCLIB answers go to the cache ([`super::cache`]): a found record until
//! the cache is cleared, "not found" for seven days. While a usable entry
//! exists, LRCLIB is not asked again. Embedded and local lyrics are read
//! fresh every time.
//!
//! [`resolve`] and [`search_manual`] block (disk, database, network and up to
//! [`MAX_LIMITER_WAIT`] in the rate limiter): run them on the network worker
//! and post the result to the UI thread.

use std::path::PathBuf;
use std::time::Duration;

use super::cache::{key, CachedLyrics, LyricsCache};
use super::embedded;
use super::local::{self, LocalKind};
use super::lrc::{self, Lyrics};
use super::lrclib::{self, Lookup, LrclibError, LrclibRecord, MIN_INTERVAL_MS};
use crate::config::settings::LyricsSettings;
use crate::library::track::TrackInfo;
use crate::net::http::Http;
use crate::net::limit::{LimitedHttp, RateLimiter};

/// User-Agent for LRCLIB (README §13.2).
pub const USER_AGENT: &str = concat!(
    "Lorem/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/shadesofdeath/lorem)"
);
/// Host whose requests the limiter spaces at least [`MIN_INTERVAL_MS`] apart.
pub const LRCLIB_HOST: &str = "lrclib.net";
/// Longest wait for an LRCLIB slot; past it the lookup is treated like a 429
/// ([`Resolution::retry_after_s`]) instead of holding the worker.
pub const MAX_LIMITER_WAIT: Duration = Duration::from_secs(5);

/// What is looked up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// The track's own audio file; `None` for CUE sub-tracks (the image file is
    /// shared by all its tracks) and streams: then embedded lyrics and
    /// same-name files are skipped.
    pub path: Option<PathBuf>,
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: u64,
}

impl Query {
    /// The query for a track: title tag, artist (else album artist), album,
    /// duration; `path` only for whole files.
    pub fn from_track(track: &TrackInfo) -> Self {
        let artist = if track.artist.trim().is_empty() {
            &track.album_artist
        } else {
            &track.artist
        };
        let own_file = track.subsong == 0 && !track.is_stream() && !track.path.is_empty();
        Self {
            path: own_file.then(|| PathBuf::from(&track.path)),
            artist: artist.trim().to_string(),
            title: track.title.trim().to_string(),
            album: track.album.trim().to_string(),
            duration_ms: track.duration_ms,
        }
    }

    /// Duration in whole seconds (rounded).
    pub fn duration_s(&self) -> u32 {
        u32::try_from(self.duration_ms.saturating_add(500) / 1000).unwrap_or(u32::MAX)
    }

    /// Key of the track in `lyrics_cache` and `lyrics_offsets` ([`key`]).
    pub fn key(&self) -> String {
        key(&self.artist, &self.title, &self.album, self.duration_s())
    }
}

/// How to look up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Ask LRCLIB (Preferences › Lyrics; README default on).
    pub online: bool,
    /// Global lyrics folder; `None` = none.
    pub global_dir: Option<PathBuf>,
    /// Current time in Unix seconds (cache dates and expiry).
    pub now_unix: i64,
    /// Reload: when LRCLIB can be asked, a cache entry does not answer.
    pub refresh: bool,
}

impl Options {
    /// Options from the `[lyrics]` settings.
    pub fn from_settings(settings: &LyricsSettings, now_unix: i64) -> Self {
        let folder = settings.global_folder.trim();
        Self {
            online: settings.lrclib,
            global_dir: (!folder.is_empty()).then(|| PathBuf::from(folder)),
            now_unix,
            refresh: false,
        }
    }
}

/// Where lyrics came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Tags of the audio file.
    Embedded,
    /// `<audio name>.lrc` next to the file.
    LrcFile,
    /// `<audio name>.txt` next to the file.
    TxtFile,
    /// `<Artist> - <Title>.lrc` in the global lyrics folder.
    GlobalFolder,
    /// `lyrics_cache` (an earlier LRCLIB answer).
    Cache,
    /// LRCLIB, just now.
    Lrclib,
}

impl Source {
    /// The panel header label (README §13.1): `embedded`, `.lrc`, `.txt`,
    /// `cache`, `LRCLIB`; the global folder holds `.lrc` files and shows `.lrc`.
    pub fn label(self) -> &'static str {
        match self {
            Source::Embedded => "embedded",
            Source::LrcFile | Source::GlobalFolder => ".lrc",
            Source::TxtFile => ".txt",
            Source::Cache => "cache",
            Source::Lrclib => "LRCLIB",
        }
    }
}

/// Lyrics to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub source: Source,
    /// Has line times (LRC or `SYLT`).
    pub synced: bool,
    pub lyrics: Lyrics,
    /// The text as stored (LRC text when synced).
    pub text: String,
    /// The file it was read from (embedded and local sources).
    pub path: Option<PathBuf>,
}

impl Found {
    fn from_text(source: Source, text: String, path: Option<PathBuf>) -> Self {
        let lyrics = lrc::parse(&text);
        Self {
            source,
            synced: lyrics.synced,
            lyrics,
            text,
            path,
        }
    }
}

/// Result of a lookup.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Found(Found),
    /// LRCLIB marks the track instrumental (the panel shows `Instrumental`);
    /// the source is [`Source::Lrclib`] or [`Source::Cache`].
    Instrumental(Source),
    /// No source had lyrics (`No lyrics for this track`).
    NotFound,
}

impl Outcome {
    /// Exact panel header text: the source label, prefixed with `synced · `
    /// for synced lyrics; empty when nothing was found.
    pub fn label(&self) -> String {
        match self {
            Outcome::Found(f) if f.synced => format!("synced · {}", f.source.label()),
            Outcome::Found(f) => f.source.label().to_string(),
            Outcome::Instrumental(source) => source.label().to_string(),
            Outcome::NotFound => String::new(),
        }
    }

    pub fn found(&self) -> Option<&Found> {
        match self {
            Outcome::Found(f) => Some(f),
            _ => None,
        }
    }
}

/// [`resolve`]'s answer: the best outcome plus what went wrong on the way.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolution {
    pub outcome: Outcome,
    /// LRCLIB was not asked or answered 429: try again after this many seconds
    /// (only useful while nothing synced was found).
    pub retry_after_s: Option<u64>,
    /// Short reason when the cache or LRCLIB failed (`LRCLIB: …`,
    /// `database error: …`); the outcome is still the best of the rest.
    pub error: Option<String>,
}

impl Resolution {
    /// [`Outcome::label`].
    pub fn label(&self) -> String {
        self.outcome.label()
    }
}

/// Looks up the lyrics of `query` in README §13.1 order (see the module docs).
/// `http` is `None` when no network client exists (tests, offline start);
/// then LRCLIB is skipped like with `opts.online == false`. Cache failures
/// count as misses. Blocks; see the module docs.
pub fn resolve(
    query: &Query,
    opts: &Options,
    cache: &dyn LyricsCache,
    http: Option<&dyn Http>,
    limiter: &RateLimiter,
) -> Resolution {
    let mut res = Resolution {
        outcome: Outcome::NotFound,
        retry_after_s: None,
        error: None,
    };
    let mut plain: Option<Found> = None;
    let mut instrumental: Option<Source> = None;

    // 1. Embedded tags.
    if let Some(path) = &query.path {
        if let Some(e) = embedded::read(path) {
            let found = Found {
                source: Source::Embedded,
                synced: e.synced,
                lyrics: e.lyrics,
                text: e.text,
                path: Some(path.clone()),
            };
            if found.synced {
                res.outcome = Outcome::Found(found);
                return res;
            }
            plain.get_or_insert(found);
        }
    }

    // 2. Files next to the audio file, then the global folder.
    if let Some(l) = local::find(
        query.path.as_deref(),
        &query.artist,
        &query.title,
        opts.global_dir.as_deref(),
    ) {
        let source = match l.kind {
            LocalKind::Lrc => Source::LrcFile,
            LocalKind::Txt => Source::TxtFile,
            LocalKind::Global => Source::GlobalFolder,
        };
        let found = Found {
            source,
            synced: l.synced,
            lyrics: l.lyrics,
            text: l.text,
            path: Some(l.path),
        };
        if found.synced {
            res.outcome = Outcome::Found(found);
            return res;
        }
        plain.get_or_insert(found);
    }

    // 3. Cache, 4. LRCLIB: both need a title.
    if !query.title.trim().is_empty() {
        let key = query.key();
        let mut answered = false;
        let skip_cache = opts.refresh && opts.online && http.is_some();
        match cache.get(&key) {
            Ok(Some(entry)) if !entry.is_expired(opts.now_unix) && !skip_cache => {
                answered = true;
                if let Some(found) =
                    apply_entry(&entry, Source::Cache, &mut plain, &mut instrumental)
                {
                    res.outcome = Outcome::Found(found);
                    return res;
                }
            }
            Ok(_) => {}
            Err(e) => res.error = Some(e),
        }
        let online = if answered || !opts.online { None } else { http };
        if let Some(http) = online {
            limiter.ensure_interval(LRCLIB_HOST, Duration::from_millis(MIN_INTERVAL_MS));
            let limited = LimitedHttp::new(http, limiter, MAX_LIMITER_WAIT);
            let lookup = lrclib::get(
                &limited,
                USER_AGENT,
                &query.artist,
                &query.title,
                &query.album,
                query.duration_s(),
            );
            match lookup {
                Ok(Lookup::Found(record)) => {
                    let entry = CachedLyrics::from_record(&record, opts.now_unix);
                    if let Err(e) = cache.put(&key, &entry) {
                        res.error = Some(e);
                    }
                    if let Some(found) =
                        apply_entry(&entry, Source::Lrclib, &mut plain, &mut instrumental)
                    {
                        res.outcome = Outcome::Found(found);
                        return res;
                    }
                }
                Ok(Lookup::NotFound) => {
                    if let Err(e) = cache.put(&key, &CachedLyrics::not_found(opts.now_unix)) {
                        res.error = Some(e);
                    }
                }
                Ok(Lookup::RateLimited { retry_after_s })
                | Err(LrclibError::RateLimited { retry_after_s }) => {
                    res.retry_after_s = Some(retry_after_s);
                }
                Err(e) => res.error = Some(e.to_string()),
            }
        }
    }

    res.outcome = match (plain, instrumental) {
        (Some(found), _) => Outcome::Found(found),
        (None, Some(source)) => Outcome::Instrumental(source),
        (None, None) => Outcome::NotFound,
    };
    res
}

/// Uses a cache entry / LRCLIB answer: returns synced lyrics to show at once;
/// a plain text is kept unless an earlier source had one, and "instrumental"
/// is remembered.
fn apply_entry(
    entry: &CachedLyrics,
    source: Source,
    plain: &mut Option<Found>,
    instrumental: &mut Option<Source>,
) -> Option<Found> {
    if entry.not_found {
        return None;
    }
    if let Some(text) = entry.synced.as_deref().filter(|t| lrc::is_lrc(t)) {
        return Some(Found::from_text(source, text.to_string(), None));
    }
    if entry.instrumental {
        instrumental.get_or_insert(source);
    }
    let text = entry
        .plain
        .as_deref()
        .or(entry.synced.as_deref())
        .filter(|t| !t.trim().is_empty());
    if let Some(text) = text {
        if plain.is_none() {
            *plain = Some(Found::from_text(source, text.to_string(), None));
        }
    }
    None
}

/// Free-text LRCLIB search for the "Search lyrics…" dialog (README §13.2
/// `/api/search?q=`), spaced by `limiter` like [`resolve`]; a slot further
/// away than [`MAX_LIMITER_WAIT`] gives [`LrclibError::RateLimited`]. Blocks.
pub fn search_manual(
    http: &dyn Http,
    limiter: &RateLimiter,
    q: &str,
) -> Result<Vec<LrclibRecord>, LrclibError> {
    limiter.ensure_interval(LRCLIB_HOST, Duration::from_millis(MIN_INTERVAL_MS));
    let limited = LimitedHttp::new(http, limiter, MAX_LIMITER_WAIT);
    lrclib::search(&limited, USER_AGENT, q)
}

/// Stores the record picked in the search dialog as the cache entry of
/// `query` (replacing an earlier answer) and returns what to show.
pub fn remember(
    cache: &dyn LyricsCache,
    query: &Query,
    record: &LrclibRecord,
    now_unix: i64,
) -> Result<Outcome, String> {
    let entry = CachedLyrics::from_record(record, now_unix);
    cache.put(&query.key(), &entry)?;
    let mut plain = None;
    let mut instrumental = None;
    if let Some(found) = apply_entry(&entry, Source::Lrclib, &mut plain, &mut instrumental) {
        return Ok(Outcome::Found(found));
    }
    Ok(match (plain, instrumental) {
        (Some(found), _) => Outcome::Found(found),
        (None, Some(source)) => Outcome::Instrumental(source),
        (None, None) => Outcome::NotFound,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_and_labels() {
        assert!(USER_AGENT.starts_with("Lorem/"));
        assert!(USER_AGENT.ends_with(" (https://github.com/shadesofdeath/lorem)"));
        assert!(!USER_AGENT.contains("( "));
        let found = |source, synced| {
            Outcome::Found(Found {
                source,
                synced,
                lyrics: Lyrics::default(),
                text: String::new(),
                path: None,
            })
        };
        assert_eq!(found(Source::Embedded, true).label(), "synced · embedded");
        assert_eq!(found(Source::Embedded, false).label(), "embedded");
        assert_eq!(found(Source::LrcFile, true).label(), "synced · .lrc");
        assert_eq!(found(Source::TxtFile, false).label(), ".txt");
        assert_eq!(found(Source::GlobalFolder, false).label(), ".lrc");
        assert_eq!(found(Source::Cache, true).label(), "synced · cache");
        assert_eq!(found(Source::Lrclib, true).label(), "synced · LRCLIB");
        assert_eq!(Outcome::Instrumental(Source::Lrclib).label(), "LRCLIB");
        assert_eq!(Outcome::NotFound.label(), "");
    }

    #[test]
    fn queries_from_tracks() {
        let mut t = TrackInfo {
            path: r"C:\Music\a.flac".into(),
            title: " Harbour Lights ".into(),
            album_artist: "Various Artists".into(),
            artist: "Barış".into(),
            album: "Low Tide".into(),
            duration_ms: 295_600,
            ..TrackInfo::default()
        };
        let q = Query::from_track(&t);
        assert_eq!(
            q.path.as_deref(),
            Some(std::path::Path::new(r"C:\Music\a.flac"))
        );
        assert_eq!(
            (q.artist.as_str(), q.title.as_str()),
            ("Barış", "Harbour Lights")
        );
        assert_eq!(q.duration_s(), 296);
        assert_eq!(q.key(), key("barış", "harbour lights", "low tide", 296));
        t.artist.clear();
        t.subsong = 2;
        let q = Query::from_track(&t);
        assert_eq!(q.artist, "Various Artists");
        assert_eq!(q.path, None, "CUE sub-track");
        t.subsong = 0;
        t.path = "https://radio.example/stream".into();
        assert_eq!(Query::from_track(&t).path, None, "stream");
        let settings = LyricsSettings {
            lrclib: true,
            global_folder: "  ".into(),
            prefetch_next: true,
        };
        let o = Options::from_settings(&settings, 7);
        assert!(o.online && o.global_dir.is_none() && o.now_unix == 7);
    }
}
