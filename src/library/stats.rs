//! Listening statistics (Faz 29): how a listen is classified, and summaries, top
//! lists and time series over a period of the listening history (`plays`, written
//! by [`Db::record_listen`]).
//!
//! Definitions shared by every query:
//! * A *listen* is a recorded row that is not a skip (completed or partial; see
//!   [`classify`]). Skips are counted apart; listening time sums every row.
//! * Artists are the track's artist tag (the album artist when it is blank), split
//!   into its values (`A; B` counts for both). Albums are (album artist, else
//!   artist; album), as the library tree groups them. Genres are the genre tag's
//!   values. Names group as the tree groups them, case-insensitively with Turkish
//!   İ/ı folded ([`query::fold`]), and show their most frequent spelling. Blank
//!   names are left out of top lists and distinct counts.
//! * Tags are the tracks' current ones (`tracks`); listens of tracks the database no
//!   longer has count in totals and time series, but under no artist, album or genre.
//! * Local time is UTC plus a fixed offset ([`Clock`]); days, hours, weekdays and
//!   calendar years are local. Daylight saving changes are not followed (Türkiye has
//!   none): elsewhere, listens from the other half of the year shift by an hour.
//!
//! Every query reads one state of the database and keeps nothing between calls.
//! They read whole periods of `plays` in start order and aggregate in Rust: with
//! the 2 MB page cache of README §10.1 an SQL `GROUP BY` sorts on disk, and a
//! covering index measured slower than reading the rows. Each column read through
//! the driver costs about as much as SQLite's own work on the row, so every pass
//! selects few. Top lists and summaries also need the tags of the tracks heard:
//! looked up one by one for a few, else read in one pass over `play_keys` and
//! `tracks`. For a period covering most of the history, that pass runs on the
//! database's side connection while this one reads `plays` (`Db::read_beside`;
//! when another connection commits meanwhile, the query reads again, in one
//! transaction). Speed (release build, 150,000 tracks, 500,000 listens) is measured
//! by `period_queries_at_scale` in `tests/stats.rs`.

use super::db::{Db, Outcome};
use super::query;
use super::track::TrackInfo;
use rusqlite::types::ValueRef;
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

const DAY: i64 = 86_400;

/// A listen shorter than this that did not count as a play is not recorded (a
/// glance at a track, quick Next presses): see [`classify`].
pub const SKIP_GRACE_MS: u64 = 2_000;
/// README §10.5: a play counts after half the track or this long, whichever comes
/// first (the controller's `COUNT_AFTER_MS`).
pub const COUNT_AFTER_MS: u64 = 240_000;
/// Up to this many tracks, tags are looked up one by one (two index lookups each);
/// more are matched in one pass over `play_keys` and `tracks` (~40 ms at 150,000
/// tracks, release build).
const LOOKUP_MAX: usize = 2_000;

// -- Classification -------------------------------------------------------------------

/// How a listen ended, as the player saw it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ending {
    /// The track played to its end (automatic transition, or the last track ended).
    Finished,
    /// The listener went to another track: Next, Previous, Random, a double-click,
    /// a queued item started by hand.
    MovedOn,
    /// Playback stopped, or the application closed.
    Stopped,
}

/// The play-count threshold of README §10.5: half the track, at most
/// [`COUNT_AFTER_MS`]; [`COUNT_AFTER_MS`] when the duration is unknown (0).
pub fn count_threshold_ms(duration_ms: u64) -> u64 {
    if duration_ms > 0 {
        (duration_ms / 2).min(COUNT_AFTER_MS)
    } else {
        COUNT_AFTER_MS
    }
}

/// Classifies a finished listen; `listened_ms` is the time actually heard, seeks
/// excluded (as the play count measures it). `None`: not worth recording.
///
/// 1. Heard at least [`count_threshold_ms`] → [`Outcome::Completed`]: exactly when
///    the play count went up, so completed listens and play counts agree.
/// 2. Else heard less than [`SKIP_GRACE_MS`] → `None` (not a listen).
/// 3. Else moved on to another track → [`Outcome::Skipped`]: after the first 2 s,
///    before half the track and before 4 minutes.
/// 4. Else (stopped, or the end reached after seeking) → [`Outcome::Partial`].
pub fn classify(listened_ms: u64, duration_ms: u64, ending: Ending) -> Option<Outcome> {
    if listened_ms >= count_threshold_ms(duration_ms) {
        return Some(Outcome::Completed);
    }
    if listened_ms < SKIP_GRACE_MS {
        return None;
    }
    Some(match ending {
        Ending::MovedOn => Outcome::Skipped,
        Ending::Finished | Ending::Stopped => Outcome::Partial,
    })
}

// -- Time -------------------------------------------------------------------------

/// "Now" and the local time offset the statistics are computed for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Clock {
    /// Unix seconds.
    pub now: i64,
    /// Seconds east of UTC (Türkiye: 10,800); see [`utc_offset_of`].
    pub utc_offset: i32,
}

impl Clock {
    pub fn new(now: i64, utc_offset: i32) -> Clock {
        Clock { now, utc_offset }
    }

    /// `now` in UTC.
    pub fn utc(now: i64) -> Clock {
        Clock { now, utc_offset: 0 }
    }

    /// The local day (days since 1970-01-01) of a Unix time.
    pub fn local_day(&self, unix: i64) -> i64 {
        unix.saturating_add(i64::from(self.utc_offset))
            .div_euclid(DAY)
    }

    /// The Unix time a local day starts.
    pub fn day_start(&self, day: i64) -> i64 {
        day.saturating_mul(DAY)
            .saturating_sub(i64::from(self.utc_offset))
    }

    /// The local hour (0–23) of a Unix time.
    pub fn local_hour(&self, unix: i64) -> usize {
        (unix
            .saturating_add(i64::from(self.utc_offset))
            .rem_euclid(DAY)
            / 3600) as usize
    }
}

/// The weekday of a local day, Monday = 0 … Sunday = 6.
pub fn weekday(day: i64) -> usize {
    // 1970-01-01 was a Thursday.
    (day + 3).rem_euclid(7) as usize
}

/// A calendar date (proleptic Gregorian).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub year: i32,
    /// 1–12.
    pub month: u8,
    /// 1–31.
    pub day: u8,
}

impl Date {
    pub fn new(year: i32, month: u8, day: u8) -> Date {
        Date { year, month, day }
    }

    /// The date of a day number (days since 1970-01-01).
    pub fn of_day(day: i64) -> Date {
        let (y, m, d) = civil_from_days(day);
        Date {
            year: y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            month: m as u8,
            day: d as u8,
        }
    }

    /// The day number (days since 1970-01-01); days out of range roll over into the
    /// next or previous month.
    pub fn day_number(self) -> i64 {
        days_from_civil(
            i64::from(self.year),
            u32::from(self.month),
            u32::from(self.day),
        )
    }
}

/// The local UTC offset, from the local wall-clock time at `unix_now` (for example
/// `sys::time::local_now()` and `sys::time::unix_now()` read together), rounded to
/// 15 minutes (every zone in use is a multiple of that).
pub fn utc_offset_of(local: Date, seconds_of_day: u32, unix_now: i64) -> i32 {
    let local_unix = local.day_number() * DAY + i64::from(seconds_of_day);
    let offset = local_unix - unix_now;
    let rounded = (offset + 450).div_euclid(900) * 900;
    rounded.clamp(-18 * 3600, 18 * 3600) as i32
}

/// The listens a statistic covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    AllTime,
    /// Today and the n − 1 local days before it (`LastDays(7)`: a week of whole
    /// days, today included).
    LastDays(u32),
    /// A local calendar year.
    Year(i32),
    /// Unix seconds, `from` included, `to` not.
    Range {
        from: i64,
        to: i64,
    },
}

impl Period {
    /// `[from, to)` in Unix seconds.
    pub fn bounds(self, clock: Clock) -> (i64, i64) {
        match self {
            Period::AllTime => (i64::MIN, i64::MAX),
            Period::LastDays(n) => {
                let today = clock.local_day(clock.now);
                let first = today - i64::from(n) + 1;
                (clock.day_start(first), clock.day_start(today + 1))
            }
            Period::Year(year) => {
                let first = days_from_civil(i64::from(year), 1, 1);
                let next = days_from_civil(i64::from(year) + 1, 1, 1);
                (clock.day_start(first), clock.day_start(next))
            }
            Period::Range { from, to } => (from, to),
        }
    }
}

// -- Results ----------------------------------------------------------------------

/// Counts of a set of history rows (see the module notes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Completed and partial listens.
    pub listens: u64,
    /// Completed listens (plays as the play count counts them).
    pub plays: u64,
    pub skips: u64,
    /// Time listened, every row, in ms.
    pub listened_ms: u64,
}

impl Totals {
    fn add(&mut self, outcome: Outcome, listened_ms: u64) {
        match outcome {
            Outcome::Completed => {
                self.listens += 1;
                self.plays += 1;
            }
            Outcome::Partial => self.listens += 1,
            Outcome::Skipped => self.skips += 1,
        }
        self.listened_ms = self.listened_ms.saturating_add(listened_ms);
    }

    fn merge(&mut self, other: &Totals) {
        self.listens += other.listens;
        self.plays += other.plays;
        self.skips += other.skips;
        self.listened_ms = self.listened_ms.saturating_add(other.listened_ms);
    }

    fn is_empty(&self) -> bool {
        self.listens == 0 && self.skips == 0
    }
}

/// [`summary`] of a period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub totals: Totals,
    /// Distinct tracks, artists and albums listened to (skips alone do not count).
    pub tracks: u64,
    pub artists: u64,
    pub albums: u64,
    /// Local days with at least one listen.
    pub active_days: u64,
    /// Start of the first and of the last row of the period, skips included (Unix
    /// seconds; 0 when there is none).
    pub first: i64,
    pub last: i64,
}

/// What a top list ranks by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum By {
    /// Listens (ties: listening time, then name).
    Listens,
    /// Listening time (ties: listens, then name).
    Time,
}

/// One entry of a top list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ranked {
    /// The artist, album, genre or track title (an untitled track's file name
    /// without extension; for a track the database no longer has, its file name).
    pub name: String,
    /// An album's artist; a track's artist tag (album artist when blank); else "".
    pub artist: String,
    /// A track's album; else "".
    pub album: String,
    /// A track's `path#subsong`; else "".
    pub key: String,
    pub totals: Totals,
    /// Distinct tracks listened to (1 for a track).
    pub tracks: u64,
}

/// One local day of [`per_day`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DayTotal {
    /// Days since 1970-01-01.
    pub day: i64,
    pub date: Date,
    pub totals: Totals,
}

/// One local month of [`per_month`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonthTotal {
    pub year: i32,
    /// 1–12.
    pub month: u8,
    pub totals: Totals,
    /// Days of the month with at least one listen.
    pub active_days: u32,
}

/// What [`forgotten_favourites`] looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ForgottenOptions {
    /// Rated at least this (1–5; 0 = ratings do not qualify a track)…
    pub min_rating: u8,
    /// …or played at least this often (0 = play counts do not qualify a track).
    pub min_plays: u32,
    /// Not heard (played, skipped or listened to) for this many days.
    pub days: u32,
    pub limit: usize,
}

impl Default for ForgottenOptions {
    fn default() -> ForgottenOptions {
        ForgottenOptions {
            min_rating: 4,
            min_plays: 5,
            days: 90,
            limit: 50,
        }
    }
}

// -- Queries ----------------------------------------------------------------------

/// Totals, distinct tracks / artists / albums, active days and first / last row.
pub fn summary(db: &Db, period: Period, clock: Clock) -> Result<Summary, String> {
    let (from, to) = period.bounds(clock);
    let want = Want {
        artists: true,
        albums: true,
        ..Want::default()
    };
    if covers_most(db.stats_conn(), from, to)? {
        let read = db.read_beside(
            |conn| summary_rows(conn, from, to, clock),
            move |conn| group_tags(conn, want, None),
        )?;
        if let Some(((s, kids), tags)) = read {
            return Ok(finish_summary(s, &kids, &tags));
        }
    }
    snapshot(db.stats_conn(), |conn| {
        let (s, kids) = summary_rows(conn, from, to, clock)?;
        let heard: Vec<u32> = kids
            .matching(|t| t.listens > 0)
            .into_iter()
            .map(|(kid, _)| kid)
            .collect();
        let tags = group_tags(conn, want, Some(&heard))?;
        Ok(finish_summary(s, &kids, &tags))
    })
}

/// [`summary`]'s pass over the rows: totals, first / last row, active days, and the
/// totals by key id.
fn summary_rows(
    conn: &Connection,
    from: i64,
    to: i64,
    clock: Clock,
) -> Result<(Summary, KidTotals), String> {
    let mut s = Summary::default();
    let mut kids = KidTotals::new(conn)?;
    let mut seen = false;
    let mut last_day: Option<i64> = None;
    each_row(conn, from, to, &mut |started, kid, ms, outcome| {
        if !seen {
            s.first = started;
            seen = true;
        }
        s.last = started;
        s.totals.add(outcome, ms);
        kids.add(kid, outcome, ms);
        if outcome != Outcome::Skipped {
            let day = clock.local_day(started);
            if last_day != Some(day) {
                s.active_days += 1;
                last_day = Some(day);
            }
        }
    })?;
    Ok((s, kids))
}

/// Distinct tracks, artists and albums listened to (skips alone do not count).
fn finish_summary(mut s: Summary, kids: &KidTotals, tags: &GroupTags) -> Summary {
    s.tracks = kids.totals.iter().filter(|(_, t)| t.listens > 0).count() as u64;
    let heard = |r: &&Rec| kids.get(r.kid).listens > 0;
    let artists: HashSet<u64, PreHashed> =
        tags.artists.iter().filter(heard).map(|r| r.key).collect();
    let albums: HashSet<u64, PreHashed> = tags.albums.iter().filter(heard).map(|r| r.key).collect();
    s.artists = artists.len() as u64;
    s.albums = albums.len() as u64;
    s
}

/// The `limit` artists listened to most (see the module notes for what an artist is).
pub fn top_artists(
    db: &Db,
    period: Period,
    clock: Clock,
    by: By,
    limit: usize,
) -> Result<Vec<Ranked>, String> {
    top_groups(db, period, clock, by, limit, Grouping::Artist)
}

/// The `limit` albums listened to most; `Ranked::artist` is the album's artist.
pub fn top_albums(
    db: &Db,
    period: Period,
    clock: Clock,
    by: By,
    limit: usize,
) -> Result<Vec<Ranked>, String> {
    top_groups(db, period, clock, by, limit, Grouping::Album)
}

/// The `limit` genres listened to most.
pub fn top_genres(
    db: &Db,
    period: Period,
    clock: Clock,
    by: By,
    limit: usize,
) -> Result<Vec<Ranked>, String> {
    top_groups(db, period, clock, by, limit, Grouping::Genre)
}

/// The `limit` tracks listened to most (ties: the track first recorded earlier).
pub fn top_tracks(
    db: &Db,
    period: Period,
    clock: Clock,
    by: By,
    limit: usize,
) -> Result<Vec<Ranked>, String> {
    let (from, to) = period.bounds(clock);
    snapshot(db.stats_conn(), |conn| {
        let kids = KidTotals::period(conn, from, to)?;
        let mut picked = kids.matching(|t| metric(t, by) > 0);
        picked.sort_by(|a, b| cmp_totals(&a.1, &b.1, by).then(a.0.cmp(&b.0)));
        picked.truncate(limit);
        tracks_ranked(conn, &picked)
    })
}

/// The `limit` tracks skipped most in the period (ties: fewer listens first, then
/// the track first recorded earlier). `Ranked::totals` has the track's listens too.
pub fn most_skipped(
    db: &Db,
    period: Period,
    clock: Clock,
    limit: usize,
) -> Result<Vec<Ranked>, String> {
    let (from, to) = period.bounds(clock);
    snapshot(db.stats_conn(), |conn| {
        let kids = KidTotals::period(conn, from, to)?;
        let mut picked = kids.matching(|t| t.skips > 0);
        picked.sort_by(|(a, x), (b, y)| {
            y.skips
                .cmp(&x.skips)
                .then(x.listens.cmp(&y.listens))
                .then(a.cmp(b))
        });
        picked.truncate(limit);
        tracks_ranked(conn, &picked)
    })
}

/// Totals of every local day with at least one row, oldest first (for a calendar
/// heatmap: days not listed had none).
pub fn per_day(db: &Db, period: Period, clock: Clock) -> Result<Vec<DayTotal>, String> {
    let (from, to) = period.bounds(clock);
    snapshot(db.stats_conn(), |conn| {
        let mut out: Vec<DayTotal> = Vec::new();
        each_row(conn, from, to, &mut |started, _, ms, outcome| {
            let day = clock.local_day(started);
            // Rows come by start time, so days only grow.
            if out.last().is_none_or(|d| d.day != day) {
                out.push(DayTotal {
                    day,
                    date: Date::of_day(day),
                    totals: Totals::default(),
                });
            }
            if let Some(d) = out.last_mut() {
                d.totals.add(outcome, ms);
            }
        })?;
        Ok(out)
    })
}

/// Totals of every local month with at least one row, oldest first.
pub fn per_month(db: &Db, period: Period, clock: Clock) -> Result<Vec<MonthTotal>, String> {
    let (from, to) = period.bounds(clock);
    snapshot(db.stats_conn(), |conn| {
        let mut out: Vec<MonthTotal> = Vec::new();
        let mut current: Option<(i64, Date)> = None;
        let mut active_day: Option<i64> = None;
        each_row(conn, from, to, &mut |started, _, ms, outcome| {
            let day = clock.local_day(started);
            let date = match current {
                Some((d, date)) if d == day => date,
                _ => {
                    let date = Date::of_day(day);
                    current = Some((day, date));
                    date
                }
            };
            if out
                .last()
                .is_none_or(|m| (m.year, m.month) != (date.year, date.month))
            {
                out.push(MonthTotal {
                    year: date.year,
                    month: date.month,
                    ..MonthTotal::default()
                });
            }
            if let Some(m) = out.last_mut() {
                m.totals.add(outcome, ms);
                if outcome != Outcome::Skipped && active_day != Some(day) {
                    m.active_days += 1;
                    active_day = Some(day);
                }
            }
        })?;
        Ok(out)
    })
}

/// Totals by local hour of the start (0–23).
pub fn per_hour(db: &Db, period: Period, clock: Clock) -> Result<[Totals; 24], String> {
    let (from, to) = period.bounds(clock);
    snapshot(db.stats_conn(), |conn| {
        let mut out = [Totals::default(); 24];
        each_row(conn, from, to, &mut |started, _, ms, outcome| {
            if let Some(t) = out.get_mut(clock.local_hour(started)) {
                t.add(outcome, ms);
            }
        })?;
        Ok(out)
    })
}

/// Totals by local weekday of the start, Monday first.
pub fn per_weekday(db: &Db, period: Period, clock: Clock) -> Result<[Totals; 7], String> {
    let (from, to) = period.bounds(clock);
    snapshot(db.stats_conn(), |conn| {
        let mut out = [Totals::default(); 7];
        each_row(conn, from, to, &mut |started, _, ms, outcome| {
            if let Some(t) = out.get_mut(weekday(clock.local_day(started))) {
                t.add(outcome, ms);
            }
        })?;
        Ok(out)
    })
}

/// Library tracks (in a library folder, not missing) rated at least
/// [`ForgottenOptions::min_rating`] or played at least
/// [`ForgottenOptions::min_plays`] times, and last heard — played, skipped or
/// listened to — more than [`ForgottenOptions::days`] ago; tracks never played do
/// not count. Best rated first, then most played, then longest forgotten. Tracks
/// come with their statistics, as from [`Db::tracks_by_ids`].
pub fn forgotten_favourites(
    db: &Db,
    clock: Clock,
    opts: ForgottenOptions,
) -> Result<Vec<(i64, TrackInfo)>, String> {
    if opts.limit == 0 || (opts.min_rating == 0 && opts.min_plays == 0) {
        return Ok(Vec::new());
    }
    let cutoff = clock
        .now
        .saturating_sub(i64::from(opts.days).saturating_mul(DAY));
    let ids = snapshot(db.stats_conn(), |conn| {
        // (key, rating, plays, last heard by the statistics)
        let mut found: Vec<(String, u8, u32, i64)> = Vec::new();
        {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT key, COALESCE(rating, 0), COALESCE(play_count, 0),
                       MAX(COALESCE(last_played, 0), COALESCE(last_skipped, 0))
                     FROM stats
                     WHERE ((?1 > 0 AND COALESCE(rating, 0) >= ?1)
                        OR (?2 > 0 AND COALESCE(play_count, 0) >= ?2))
                       AND COALESCE(last_played, 0) > 0
                       AND MAX(COALESCE(last_played, 0), COALESCE(last_skipped, 0)) < ?3",
                )
                .map_err(dberr)?;
            let mut rows = stmt
                .query(params![opts.min_rating, opts.min_plays, cutoff])
                .map_err(dberr)?;
            while let Some(r) = rows.next().map_err(dberr)? {
                let rating = int(r, 1)?.clamp(0, 5) as u8;
                let plays = int(r, 2)?.clamp(0, i64::from(u32::MAX)) as u32;
                found.push((text(r, 0)?.to_owned(), rating, plays, int(r, 3)?));
            }
        }
        found.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then(b.2.cmp(&a.2))
                .then(a.3.cmp(&b.3))
                .then_with(|| a.0.cmp(&b.0))
        });
        let bulk = if found.len() > LOOKUP_MAX {
            let keys: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
            Some(library_ids(conn, &keys)?)
        } else {
            None
        };
        let mut library = conn
            .prepare_cached(
                "SELECT id FROM tracks WHERE path = ?1 AND subsong = ?2 \
                 AND in_library = 1 AND missing = 0",
            )
            .map_err(dberr)?;
        // Partial listens move neither `last_played` nor `last_skipped`.
        let mut latest = conn
            .prepare_cached(
                "SELECT MAX(p.started) FROM play_keys k JOIN plays p ON p.kid = k.id \
                 WHERE k.key = ?1",
            )
            .map_err(dberr)?;
        let mut ids = Vec::new();
        for (i, (key, ..)) in found.iter().enumerate() {
            if ids.len() >= opts.limit {
                break;
            }
            let id = match &bulk {
                Some(bulk) => bulk.get(i).copied().flatten(),
                None => match split_key(key) {
                    Some((path, subsong)) => library
                        .query_row(params![path, subsong], |r| r.get::<_, i64>(0))
                        .optional()
                        .map_err(dberr)?,
                    None => None,
                },
            };
            let Some(id) = id else {
                continue;
            };
            let heard: Option<i64> = latest
                .query_row([key], |r| r.get(0))
                .optional()
                .map_err(dberr)?
                .flatten();
            if heard.is_some_and(|t| t >= cutoff) {
                continue;
            }
            ids.push(id);
        }
        Ok(ids)
    })?;
    db.tracks_by_ids(&ids)
}

/// Library tracks (in a library folder, not missing) added in the period and never
/// played, skipped or listened to, newest first (same time: higher id first).
pub fn recently_added_unplayed(
    db: &Db,
    period: Period,
    clock: Clock,
    limit: usize,
) -> Result<Vec<(i64, TrackInfo)>, String> {
    let (from, to) = period.bounds(clock);
    if limit == 0 || from >= to {
        return Ok(Vec::new());
    }
    let ids = snapshot(db.stats_conn(), |conn| {
        let mut buf = Vec::with_capacity(256);
        // (added, id, key hash)
        let mut added: Vec<(i64, i64, u64)> = Vec::new();
        {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT id, path, subsong, added FROM tracks \
                     WHERE in_library = 1 AND missing = 0 AND added >= ?1 AND added < ?2",
                )
                .map_err(dberr)?;
            let mut rows = stmt.query(params![from, to]).map_err(dberr)?;
            while let Some(r) = rows.next().map_err(dberr)? {
                let ValueRef::Text(path) = r.get_ref(1).map_err(dberr)? else {
                    continue;
                };
                track_key(path, int(r, 2)?, &mut buf);
                added.push((int(r, 3)?, int(r, 0)?, hash_bytes(&buf)));
            }
        }
        if added.is_empty() {
            return Ok(Vec::new());
        }
        let mut heard: HashSet<u64, PreHashed> = HashSet::default();
        for sql in [
            "SELECT key FROM stats WHERE COALESCE(play_count, 0) > 0 OR skip_count > 0",
            "SELECT key FROM play_keys",
        ] {
            let mut stmt = conn.prepare_cached(sql).map_err(dberr)?;
            let mut rows = stmt.query([]).map_err(dberr)?;
            while let Some(r) = rows.next().map_err(dberr)? {
                if let ValueRef::Text(key) = r.get_ref(0).map_err(dberr)? {
                    heard.insert(key_hash(key, &mut buf));
                }
            }
        }
        added.retain(|a| !heard.contains(&a.2));
        added.sort_unstable_by(|a, b| b.cmp(a));
        added.truncate(limit);
        Ok(added.into_iter().map(|a| a.1).collect::<Vec<i64>>())
    })?;
    db.tracks_by_ids(&ids)
}

/// The key of an artist, album or genre name: [`query::fold`] of the trimmed text,
/// hashed; 0 for blank text. Statistics group names by it; smart shuffle and the
/// similar-artist radio tell artists apart by it.
pub fn name_key(text: &str) -> u64 {
    fold_key(text, &mut Vec::new())
}

/// The key of an album (`album` under `artist`, both [`name_key`]s); 0 when the
/// album is unknown.
pub fn album_key(artist: u64, album: u64) -> u64 {
    if album == 0 {
        return 0;
    }
    fmix(artist.rotate_left(29) ^ album ^ 0x2545_F491_4F6C_DD1D).max(1)
}

// -- Internals --------------------------------------------------------------------

fn dberr(e: rusqlite::Error) -> String {
    format!("database error: {e}")
}

/// Runs `f` inside one read transaction (unless one is open already).
fn snapshot<T>(
    conn: &Connection,
    f: impl FnOnce(&Connection) -> Result<T, String>,
) -> Result<T, String> {
    if !conn.is_autocommit() {
        return f(conn);
    }
    let tx = conn.unchecked_transaction().map_err(dberr)?;
    let out = f(&tx)?;
    tx.commit().map_err(dberr)?;
    Ok(out)
}

fn int(r: &Row<'_>, i: usize) -> Result<i64, String> {
    Ok(match r.get_ref(i).map_err(dberr)? {
        ValueRef::Integer(n) => n,
        ValueRef::Real(x) => x as i64,
        _ => 0,
    })
}

fn text<'r>(r: &'r Row<'_>, i: usize) -> Result<&'r str, String> {
    Ok(match r.get_ref(i).map_err(dberr)? {
        ValueRef::Text(t) => std::str::from_utf8(t).unwrap_or(""),
        _ => "",
    })
}

/// Calls `f(started, kid, listened_ms, outcome)` for the rows started in
/// `[from, to)`, by start time (one range of the `plays` primary key, no sort).
fn each_row(
    conn: &Connection,
    from: i64,
    to: i64,
    f: &mut dyn FnMut(i64, u32, u64, Outcome),
) -> Result<(), String> {
    if from >= to {
        return Ok(());
    }
    let mut stmt = conn
        .prepare_cached(
            "SELECT started, kid, listened_ms, outcome FROM plays \
             WHERE started >= ?1 AND started < ?2 ORDER BY started, kid",
        )
        .map_err(dberr)?;
    let mut rows = stmt.query(params![from, to]).map_err(dberr)?;
    while let Some(r) = rows.next().map_err(dberr)? {
        let Ok(kid) = u32::try_from(int(r, 1)?) else {
            continue;
        };
        let ms = u64::try_from(int(r, 2)?).unwrap_or(0);
        f(int(r, 0)?, kid, ms, Outcome::from_code(int(r, 3)?));
    }
    Ok(())
}

/// [`each_row`] without the start time (one column less to read).
fn each_kid_row(
    conn: &Connection,
    from: i64,
    to: i64,
    f: &mut dyn FnMut(u32, u64, Outcome),
) -> Result<(), String> {
    if from >= to {
        return Ok(());
    }
    let mut stmt = conn
        .prepare_cached(
            "SELECT kid, listened_ms, outcome FROM plays WHERE started >= ?1 AND started < ?2",
        )
        .map_err(dberr)?;
    let mut rows = stmt.query(params![from, to]).map_err(dberr)?;
    while let Some(r) = rows.next().map_err(dberr)? {
        let Ok(kid) = u32::try_from(int(r, 0)?) else {
            continue;
        };
        let ms = u64::try_from(int(r, 1)?).unwrap_or(0);
        f(kid, ms, Outcome::from_code(int(r, 2)?));
    }
    Ok(())
}

/// Most history key ids [`KidTotals`] makes room for (4 bytes each). Ids are dense:
/// SQLite gives each new key the largest id + 1.
const KID_MAX: usize = 1 << 26;

/// Totals per history key id (`play_keys.id`) of the key ids with rows: `slot`, by
/// key id, points into `totals` (`NO_SLOT`: none yet).
struct KidTotals {
    slot: Vec<u32>,
    totals: Vec<(u32, Totals)>,
}

const NO_SLOT: u32 = u32::MAX;

impl KidTotals {
    /// Room for every key id of the snapshot.
    fn new(conn: &Connection) -> Result<KidTotals, String> {
        let max: i64 = conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM play_keys", [], |r| {
                r.get(0)
            })
            .map_err(dberr)?;
        let len = usize::try_from(max).unwrap_or(0).saturating_add(1);
        if len > KID_MAX {
            return Err(format!("listening history: key id {max} out of range"));
        }
        Ok(KidTotals {
            slot: vec![NO_SLOT; len],
            totals: Vec::new(),
        })
    }

    fn period(conn: &Connection, from: i64, to: i64) -> Result<KidTotals, String> {
        let mut kids = KidTotals::new(conn)?;
        each_kid_row(conn, from, to, &mut |kid, ms, outcome| {
            kids.add(kid, outcome, ms)
        })?;
        Ok(kids)
    }

    /// Rows whose key id has no `play_keys` row (there should be none) are left out.
    fn add(&mut self, kid: u32, outcome: Outcome, ms: u64) {
        let Some(slot) = self.slot.get_mut(kid as usize) else {
            return;
        };
        if *slot == NO_SLOT {
            *slot = self.totals.len() as u32;
            self.totals.push((kid, Totals::default()));
        }
        if let Some((_, t)) = self.totals.get_mut(*slot as usize) {
            t.add(outcome, ms);
        }
    }

    fn get(&self, kid: u32) -> Totals {
        self.slot
            .get(kid as usize)
            .and_then(|&slot| self.totals.get(slot as usize))
            .map_or_else(Totals::default, |&(_, t)| t)
    }

    /// The key ids whose totals pass `keep`, ascending, with their totals.
    fn matching(&self, keep: impl Fn(&Totals) -> bool) -> Vec<(u32, Totals)> {
        let mut out: Vec<(u32, Totals)> = self
            .totals
            .iter()
            .filter(|(_, t)| !t.is_empty() && keep(t))
            .copied()
            .collect();
        out.sort_unstable_by_key(|&(kid, _)| kid);
        out
    }
}

fn metric(t: &Totals, by: By) -> u64 {
    match by {
        By::Listens => t.listens,
        By::Time => t.listened_ms,
    }
}

/// Larger first by `by`, then by the other measure.
fn cmp_totals(a: &Totals, b: &Totals, by: By) -> Ordering {
    let (a1, a2, b1, b2) = match by {
        By::Listens => (a.listens, a.listened_ms, b.listens, b.listened_ms),
        By::Time => (a.listened_ms, a.listens, b.listened_ms, b.listens),
    };
    b1.cmp(&a1).then(b2.cmp(&a2))
}

/// The values of a multi-value tag (`a; b`), trimmed, blank ones left out (as
/// [`split_values`](super::db::split_values) has them, repeats included).
fn each_value<'a>(joined: &'a str, mut f: impl FnMut(&'a str)) {
    for value in joined.split(';').map(str::trim) {
        if !value.is_empty() {
            f(value);
        }
    }
}

/// Which tags a query of `tracks` selects, by column (after `path, subsong`).
#[derive(Clone, Copy, Debug, Default)]
struct Cols {
    title: Option<usize>,
    artist: Option<usize>,
    album_artist: Option<usize>,
    album: Option<usize>,
    genre: Option<usize>,
}

impl Cols {
    /// Every tag: `path, subsong, title, artist, album_artist, album, genre`.
    const ALL_SQL: &'static str = "path, subsong, title, artist, album_artist, album, genre";
    const ALL: Cols = Cols {
        title: Some(2),
        artist: Some(3),
        album_artist: Some(4),
        album: Some(5),
        genre: Some(6),
    };

    /// The columns [`group_tags`] needs for `want`, and where they are. Fewer
    /// columns are cheaper even unread: SQLite extracts every selected one.
    fn of(want: Want) -> (String, Cols) {
        let mut sql = String::from("path, subsong");
        let mut cols = Cols::default();
        let mut next = 2;
        let mut add = |name: &str| {
            sql.push_str(", ");
            sql.push_str(name);
            next += 1;
            Some(next - 1)
        };
        if want.artists || want.albums {
            cols.artist = add("artist");
            cols.album_artist = add("album_artist");
        }
        if want.albums {
            cols.album = add("album");
        }
        if want.genres {
            cols.genre = add("genre");
        }
        (sql, cols)
    }
}

/// Tags of a track for the statistics, read from its row when asked for (each
/// column read through the driver costs about as much as SQLite's work on the row).
struct Meta<'a, 's> {
    row: &'a Row<'s>,
    cols: Cols,
}

impl<'a> Meta<'a, '_> {
    fn col(&self, at: Option<usize>) -> &'a str {
        match at.map(|i| self.row.get_ref(i)) {
            Some(Ok(ValueRef::Text(t))) => std::str::from_utf8(t).unwrap_or(""),
            _ => "",
        }
    }

    fn title(&self) -> &'a str {
        self.col(self.cols.title)
    }

    fn album(&self) -> &'a str {
        self.col(self.cols.album)
    }

    fn genre(&self) -> &'a str {
        self.col(self.cols.genre)
    }

    /// The artist tag, else the album artist (whose values are the track's artists).
    fn track_artist(&self) -> &'a str {
        let artist = self.col(self.cols.artist);
        if artist.trim().is_empty() {
            self.col(self.cols.album_artist)
        } else {
            artist
        }
    }

    /// The album artist, else the artist (the library tree's artist).
    fn album_owner(&self) -> &'a str {
        let album_artist = self.col(self.cols.album_artist);
        if album_artist.is_empty() {
            self.col(self.cols.artist)
        } else {
            album_artist
        }
    }
}

/// The album key of `album` under `owner` (album artist, else artist); `None` for
/// a blank album.
fn album_key_of(owner: &str, album: &str, buf: &mut Vec<u8>) -> Option<u64> {
    let album = fold_key(album, buf);
    if album == 0 {
        return None;
    }
    Some(album_key(fold_key(owner, buf), album))
}

/// History key ids by the hash of their key, ASCII-lowercased (paths compare so in
/// `tracks`, and [`track_key`] spells them so): the ids in `kids` (ascending), or
/// every id.
fn key_ids(
    conn: &Connection,
    kids: Option<&[u32]>,
) -> Result<HashMap<u64, u32, PreHashed>, String> {
    let wanted: Option<Vec<bool>> = kids.map(|kids| {
        let mut wanted = vec![false; kids.last().map_or(0, |&k| k as usize + 1)];
        for &kid in kids {
            if let Some(w) = wanted.get_mut(kid as usize) {
                *w = true;
            }
        }
        wanted
    });
    let mut by_hash: HashMap<u64, u32, PreHashed> =
        HashMap::with_capacity_and_hasher(kids.map_or(0, <[u32]>::len), PreHashed::default());
    let mut buf = Vec::with_capacity(256);
    let mut stmt = conn
        .prepare_cached("SELECT id, key FROM play_keys")
        .map_err(dberr)?;
    let mut rows = stmt.query([]).map_err(dberr)?;
    while let Some(r) = rows.next().map_err(dberr)? {
        let Ok(kid) = u32::try_from(int(r, 0)?) else {
            continue;
        };
        if let Some(wanted) = &wanted {
            if !wanted.get(kid as usize).copied().unwrap_or(false) {
                continue;
            }
        }
        if let ValueRef::Text(key) = r.get_ref(1).map_err(dberr)? {
            by_hash.insert(key_hash(key, &mut buf), kid);
        }
    }
    Ok(by_hash)
}

/// Calls `f(kid, tags)` for each key id in `kids` (ascending) whose track the
/// database has, with every tag: one lookup each for a few, one pass over
/// `tracks` for many.
fn each_meta(
    conn: &Connection,
    kids: &[u32],
    f: &mut dyn FnMut(u32, &Meta<'_, '_>),
) -> Result<(), String> {
    let columns = Cols::ALL_SQL;
    if kids.is_empty() {
        return Ok(());
    }
    if kids.len() <= LOOKUP_MAX {
        let mut key_of = conn
            .prepare_cached("SELECT key FROM play_keys WHERE id = ?1")
            .map_err(dberr)?;
        let mut track = conn
            .prepare_cached(&format!(
                "SELECT {columns} FROM tracks WHERE path = ?1 AND subsong = ?2"
            ))
            .map_err(dberr)?;
        for &kid in kids {
            let key: Option<String> = key_of
                .query_row([kid], |r| r.get(0))
                .optional()
                .map_err(dberr)?;
            let Some((path, subsong)) = key.as_deref().and_then(split_key) else {
                continue;
            };
            let mut rows = track.query(params![path, subsong]).map_err(dberr)?;
            if let Some(r) = rows.next().map_err(dberr)? {
                f(
                    kid,
                    &Meta {
                        row: r,
                        cols: Cols::ALL,
                    },
                );
            }
        }
        return Ok(());
    }
    let by_hash = key_ids(conn, Some(kids))?;
    let mut buf = Vec::with_capacity(256);
    let mut stmt = conn
        .prepare_cached(&format!("SELECT {columns} FROM tracks"))
        .map_err(dberr)?;
    let mut rows = stmt.query([]).map_err(dberr)?;
    while let Some(r) = rows.next().map_err(dberr)? {
        let ValueRef::Text(path) = r.get_ref(0).map_err(dberr)? else {
            continue;
        };
        track_key(path, int(r, 1)?, &mut buf);
        if let Some(&kid) = by_hash.get(&hash_bytes(&buf)) {
            f(
                kid,
                &Meta {
                    row: r,
                    cols: Cols::ALL,
                },
            );
        }
    }
    Ok(())
}

/// What [`group_tags`] gathers.
#[derive(Clone, Copy, Debug, Default)]
struct Want {
    artists: bool,
    albums: bool,
    genres: bool,
    /// The spellings too (top lists show them; counts do not need them).
    names: bool,
}

/// One group a track counts for: its key id, the group's key, and its spelling on
/// this track (and, for albums, the album artist's) in [`GroupTags::names`].
#[derive(Clone, Copy, Debug)]
struct Rec {
    kid: u32,
    key: u64,
    name: u32,
    artist: u32,
}

const NO_NAME: u32 = u32::MAX;

/// The groups the tracks of history keys count for, by [`group_tags`]. A track
/// counts once for each group (`A; a` is one artist).
#[derive(Default)]
struct GroupTags {
    artists: Vec<Rec>,
    albums: Vec<Rec>,
    genres: Vec<Rec>,
    /// Each spelling once.
    names: Vec<String>,
    /// `names` by the hash of the spelling.
    interned: HashMap<u64, u32, PreHashed>,
}

impl GroupTags {
    fn name(&mut self, spelling: &str, want: Want) -> u32 {
        if !want.names {
            return NO_NAME;
        }
        let hash = hash_bytes(spelling.as_bytes());
        if let Some(&at) = self.interned.get(&hash) {
            if self.names.get(at as usize).is_some_and(|n| n == spelling) {
                return at;
            }
        }
        // New (or another spelling with the same hash: kept apart, not interned).
        let at = self.names.len() as u32;
        self.names.push(spelling.to_owned());
        self.interned.entry(hash).or_insert(at);
        at
    }

    /// Credits the track `kid` to each group among the values of `joined` once.
    fn credit(
        &mut self,
        grouping: Grouping,
        kid: u32,
        joined: &str,
        want: Want,
        buf: &mut Vec<u8>,
        seen: &mut Vec<u64>,
    ) {
        seen.clear();
        each_value(joined, |value| {
            let key = fold_key(value, buf);
            if key == 0 || seen.contains(&key) {
                return;
            }
            seen.push(key);
            let name = self.name(value, want);
            let list = match grouping {
                Grouping::Genre => &mut self.genres,
                _ => &mut self.artists,
            };
            list.push(Rec {
                kid,
                key,
                name,
                artist: NO_NAME,
            });
        });
    }

    fn add(
        &mut self,
        kid: u32,
        meta: &Meta<'_, '_>,
        want: Want,
        buf: &mut Vec<u8>,
        seen: &mut Vec<u64>,
    ) {
        if want.artists {
            self.credit(Grouping::Artist, kid, meta.track_artist(), want, buf, seen);
        }
        if want.genres {
            self.credit(Grouping::Genre, kid, meta.genre(), want, buf, seen);
        }
        if want.albums {
            let (owner, album) = (meta.album_owner(), meta.album());
            if let Some(key) = album_key_of(owner, album, buf) {
                let name = self.name(album.trim(), want);
                let artist = self.name(owner.trim(), want);
                self.albums.push(Rec {
                    kid,
                    key,
                    name,
                    artist,
                });
            }
        }
    }
}

/// The groups of the tracks of history keys: those in `kids` (ascending; one lookup
/// each for a few, else one pass over `tracks`), or every key (one pass).
fn group_tags(conn: &Connection, want: Want, kids: Option<&[u32]>) -> Result<GroupTags, String> {
    let (columns, cols) = Cols::of(want);
    let mut tags = GroupTags::default();
    let (mut buf, mut seen) = (Vec::with_capacity(256), Vec::new());
    if let Some(kids) = kids.filter(|kids| kids.len() <= LOOKUP_MAX) {
        let mut key_of = conn
            .prepare_cached("SELECT key FROM play_keys WHERE id = ?1")
            .map_err(dberr)?;
        let mut track = conn
            .prepare_cached(&format!(
                "SELECT {columns} FROM tracks WHERE path = ?1 AND subsong = ?2"
            ))
            .map_err(dberr)?;
        for &kid in kids {
            let key: Option<String> = key_of
                .query_row([kid], |r| r.get(0))
                .optional()
                .map_err(dberr)?;
            let Some((path, subsong)) = key.as_deref().and_then(split_key) else {
                continue;
            };
            let mut rows = track.query(params![path, subsong]).map_err(dberr)?;
            if let Some(r) = rows.next().map_err(dberr)? {
                tags.add(kid, &Meta { row: r, cols }, want, &mut buf, &mut seen);
            }
        }
        return Ok(tags);
    }
    let by_hash = key_ids(conn, kids)?;
    let mut stmt = conn
        .prepare_cached(&format!("SELECT {columns} FROM tracks"))
        .map_err(dberr)?;
    let mut rows = stmt.query([]).map_err(dberr)?;
    while let Some(r) = rows.next().map_err(dberr)? {
        let ValueRef::Text(path) = r.get_ref(0).map_err(dberr)? else {
            continue;
        };
        track_key(path, int(r, 1)?, &mut buf);
        if let Some(&kid) = by_hash.get(&hash_bytes(&buf)) {
            tags.add(kid, &Meta { row: r, cols }, want, &mut buf, &mut seen);
        }
    }
    Ok(tags)
}

/// Whether `[from, to)` holds a quarter or more of the history's time span: then
/// reading the tags of every history key beside the rows (on the side connection)
/// beats reading those of the period's keys after them.
fn covers_most(conn: &Connection, from: i64, to: i64) -> Result<bool, String> {
    // One MIN or MAX per query: SQLite then reads one end of the primary key.
    let (first, last): (Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT (SELECT MIN(started) FROM plays), (SELECT MAX(started) FROM plays)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(dberr)?;
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(false);
    };
    let span = last.saturating_sub(first).max(0).saturating_add(1);
    let covered = to
        .min(last.saturating_add(1))
        .saturating_sub(from.max(first))
        .max(0);
    Ok(covered.saturating_mul(4) >= span)
}

/// The ids of library tracks (in a library folder, not missing) with these keys, by
/// position, in one pass over `tracks`.
fn library_ids(conn: &Connection, keys: &[&str]) -> Result<Vec<Option<i64>>, String> {
    let mut buf = Vec::with_capacity(256);
    let mut at: HashMap<u64, usize, PreHashed> =
        HashMap::with_capacity_and_hasher(keys.len(), PreHashed::default());
    for (i, key) in keys.iter().enumerate() {
        at.entry(key_hash(key.as_bytes(), &mut buf)).or_insert(i);
    }
    let mut out = vec![None; keys.len()];
    let mut stmt = conn
        .prepare_cached("SELECT id, path, subsong FROM tracks WHERE in_library = 1 AND missing = 0")
        .map_err(dberr)?;
    let mut rows = stmt.query([]).map_err(dberr)?;
    while let Some(r) = rows.next().map_err(dberr)? {
        let ValueRef::Text(path) = r.get_ref(1).map_err(dberr)? else {
            continue;
        };
        track_key(path, int(r, 2)?, &mut buf);
        if let Some(slot) = at.get(&hash_bytes(&buf)).and_then(|&i| out.get_mut(i)) {
            *slot = Some(int(r, 0)?);
        }
    }
    Ok(out)
}

/// What a group-by top list groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grouping {
    Artist,
    Album,
    Genre,
}

/// Spellings of a group (in [`GroupTags::names`]) with how often each was seen;
/// the best is the most frequent (ties: the first in byte order).
#[derive(Default)]
struct Spellings(Vec<(u32, u64)>);

impl Spellings {
    fn add(&mut self, name: u32, weight: u64) {
        match self.0.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 += weight,
            None => self.0.push((name, weight)),
        }
    }

    fn best(&self, names: &[String]) -> String {
        let text = |n: u32| names.get(n as usize).map_or("", String::as_str);
        let mut best: Option<(u32, u64)> = None;
        for &(n, w) in &self.0 {
            if best.is_none_or(|(b, bw)| w > bw || (w == bw && text(n) < text(b))) {
                best = Some((n, w));
            }
        }
        best.map(|(n, _)| text(n).to_owned()).unwrap_or_default()
    }
}

#[derive(Default)]
struct Group {
    names: Spellings,
    /// Albums: their artist's spellings.
    artists: Spellings,
    totals: Totals,
    tracks: u64,
}

fn top_groups(
    db: &Db,
    period: Period,
    clock: Clock,
    by: By,
    limit: usize,
    grouping: Grouping,
) -> Result<Vec<Ranked>, String> {
    let (from, to) = period.bounds(clock);
    let want = Want {
        artists: grouping == Grouping::Artist,
        albums: grouping == Grouping::Album,
        genres: grouping == Grouping::Genre,
        names: true,
    };
    if covers_most(db.stats_conn(), from, to)? {
        let read = db.read_beside(
            |conn| KidTotals::period(conn, from, to),
            move |conn| group_tags(conn, want, None),
        )?;
        if let Some((kids, tags)) = read {
            return Ok(rank_groups(&kids, &tags, grouping, by, limit));
        }
    }
    snapshot(db.stats_conn(), |conn| {
        let kids = KidTotals::period(conn, from, to)?;
        let listed: Vec<u32> = kids
            .matching(|_| true)
            .into_iter()
            .map(|(kid, _)| kid)
            .collect();
        let tags = group_tags(conn, want, Some(&listed))?;
        Ok(rank_groups(&kids, &tags, grouping, by, limit))
    })
}

/// The `limit` groups with the most of `by` (ties: by name, then by artist).
fn rank_groups(
    kids: &KidTotals,
    tags: &GroupTags,
    grouping: Grouping,
    by: By,
    limit: usize,
) -> Vec<Ranked> {
    let recs = match grouping {
        Grouping::Artist => &tags.artists,
        Grouping::Album => &tags.albums,
        Grouping::Genre => &tags.genres,
    };
    let mut groups: HashMap<u64, Group, PreHashed> = HashMap::default();
    for r in recs {
        let t = kids.get(r.kid);
        if t.is_empty() {
            continue;
        }
        let group = groups.entry(r.key).or_default();
        group.totals.merge(&t);
        if t.listens > 0 {
            group.tracks += 1;
        }
        group.names.add(r.name, t.listens + t.skips);
        if r.artist != NO_NAME {
            group.artists.add(r.artist, t.listens + t.skips);
        }
    }
    let mut out: Vec<Ranked> = groups
        .into_values()
        .filter(|g| metric(&g.totals, by) > 0)
        .map(|g| Ranked {
            name: g.names.best(&tags.names),
            artist: g.artists.best(&tags.names),
            album: String::new(),
            key: String::new(),
            totals: g.totals,
            tracks: g.tracks,
        })
        .collect();
    out.sort_by(|a, b| {
        cmp_totals(&a.totals, &b.totals, by)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.artist.cmp(&b.artist))
    });
    out.truncate(limit);
    out
}

/// [`Ranked`] entries of these key ids, in order, with their tracks' tags.
fn tracks_ranked(conn: &Connection, picked: &[(u32, Totals)]) -> Result<Vec<Ranked>, String> {
    let mut keys: HashMap<u32, String> = HashMap::with_capacity(picked.len());
    if picked.len() <= LOOKUP_MAX {
        let mut key_of = conn
            .prepare_cached("SELECT key FROM play_keys WHERE id = ?1")
            .map_err(dberr)?;
        for &(kid, _) in picked {
            let key: Option<String> = key_of
                .query_row([kid], |r| r.get(0))
                .optional()
                .map_err(dberr)?;
            if let Some(key) = key {
                keys.insert(kid, key);
            }
        }
    } else {
        let wanted: HashSet<u32> = picked.iter().map(|&(kid, _)| kid).collect();
        let mut stmt = conn
            .prepare_cached("SELECT id, key FROM play_keys")
            .map_err(dberr)?;
        let mut rows = stmt.query([]).map_err(dberr)?;
        while let Some(r) = rows.next().map_err(dberr)? {
            let Ok(kid) = u32::try_from(int(r, 0)?) else {
                continue;
            };
            if wanted.contains(&kid) {
                keys.insert(kid, text(r, 1)?.to_owned());
            }
        }
    }
    let mut sorted: Vec<u32> = picked.iter().map(|&(kid, _)| kid).collect();
    sorted.sort_unstable();
    let mut tags: HashMap<u32, (String, String, String)> = HashMap::new();
    each_meta(conn, &sorted, &mut |kid, meta| {
        tags.insert(
            kid,
            (
                meta.title().to_owned(),
                meta.track_artist().to_owned(),
                meta.album().to_owned(),
            ),
        );
    })?;
    let mut out = Vec::with_capacity(picked.len());
    for &(kid, totals) in picked {
        let key = keys.remove(&kid).unwrap_or_default();
        let (mut name, artist, album) = tags.remove(&kid).unwrap_or_default();
        if name.is_empty() {
            let path = split_key(&key).map_or(key.as_str(), |(path, _)| path);
            name = file_title(path).to_owned();
        }
        out.push(Ranked {
            name,
            artist,
            album,
            key,
            totals,
            tracks: 1,
        });
    }
    Ok(out)
}

/// A file name without its extension (as an untitled track shows).
fn file_title(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) if i > 0 => &name[..i],
        _ => name,
    }
}

/// `path#subsong` → (path, subsong), split at the last `#`.
fn split_key(key: &str) -> Option<(&str, i64)> {
    let (path, subsong) = key.rsplit_once('#')?;
    Some((path, subsong.parse().ok()?))
}

/// The key `path#subsong` of a track row, ASCII-lowercased (paths compare so, as in
/// the `tracks` path column), in `buf`.
fn track_key(path: &[u8], subsong: i64, buf: &mut Vec<u8>) {
    buf.clear();
    buf.extend(path.iter().map(u8::to_ascii_lowercase));
    buf.push(b'#');
    if subsong < 0 {
        buf.push(b'-');
    }
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    let mut n = subsong.unsigned_abs();
    loop {
        at -= 1;
        digits[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    buf.extend_from_slice(&digits[at..]);
}

/// The hash of a stored key, ASCII-lowercased (as [`track_key`] spells it).
fn key_hash(key: &[u8], buf: &mut Vec<u8>) -> u64 {
    buf.clear();
    buf.extend(key.iter().map(u8::to_ascii_lowercase));
    hash_bytes(buf)
}

/// [`name_key`] with a reusable buffer.
fn fold_key(text: &str, buf: &mut Vec<u8>) -> u64 {
    buf.clear();
    query::fold_into(text.trim(), buf);
    if buf.is_empty() {
        0
    } else {
        hash_bytes(buf).max(1)
    }
}

/// 64-bit hash of bytes, 8 at a time. Each step is a bijection of the state, so two
/// inputs of one length that differ in a single 8-byte word never collide; the
/// finaliser spreads the bits.
fn hash_bytes(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (bytes.len() as u64).wrapping_mul(K);
    let mut words = bytes.chunks_exact(8);
    for w in &mut words {
        let mut b = [0u8; 8];
        b.copy_from_slice(w);
        h = (h.rotate_left(23) ^ u64::from_le_bytes(b)).wrapping_mul(K);
    }
    let rest = words.remainder();
    if !rest.is_empty() {
        let mut b = [0u8; 8];
        b[..rest.len()].copy_from_slice(rest);
        h = (h.rotate_left(23) ^ u64::from_le_bytes(b)).wrapping_mul(K);
    }
    fmix(h)
}

/// MurmurHash3's 64-bit finaliser.
fn fmix(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^= h >> 33;
    h = h.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    h ^ (h >> 33)
}

/// Hashing for keys that are hashes already.
#[derive(Default)]
struct IdentityHasher(u64);

impl Hasher for IdentityHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(b);
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type PreHashed = BuildHasherDefault<IdentityHasher>;

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * shifted + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The (year, month, day) of a day number (H. Hinnant's algorithm).
fn civil_from_days(day: i64) -> (i64, u32, u32) {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_round_trips() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        for day in (-800_000..800_000).step_by(997) {
            let (y, m, d) = civil_from_days(day);
            assert_eq!(days_from_civil(y, m, d), day);
        }
        assert_eq!(weekday(0), 3, "1970-01-01 was a Thursday");
        assert_eq!(weekday(Date::new(2026, 12, 14).day_number()), 0, "a Monday");
    }

    #[test]
    fn keys_hash_like_tracks_spell_them() {
        let mut buf = Vec::new();
        track_key(br"C:\Music\Ab.flac", 3, &mut buf);
        let from_track = hash_bytes(&buf);
        assert_eq!(key_hash(br"c:\music\aB.FLAC#3", &mut buf), from_track);
        assert_ne!(key_hash(br"c:\music\ab.flac#30", &mut buf), from_track);
        assert_ne!(
            hash_bytes(b"c:\\music\\artist\\album\\01 title.flac#0"),
            hash_bytes(b"c:\\music\\artist\\album\\02 title.flac#0")
        );
        assert_ne!(hash_bytes(b""), hash_bytes(b"\0"));
        assert_eq!(split_key(r"C:\a#b.flac#2"), Some((r"C:\a#b.flac", 2)));
        assert_eq!(file_title(r"C:\Music\x.y.flac"), "x.y");
        assert_eq!(file_title(r"C:\Music\.hidden"), ".hidden");
    }

    #[test]
    fn name_keys_fold_like_the_tree() {
        assert_eq!(name_key("  Ilse CORVA "), name_key("ilse corva"));
        assert_eq!(name_key("İzmir"), name_key("izmir"));
        assert_eq!(name_key("BEYONCÉ"), name_key("beyoncé"));
        assert_ne!(name_key("beyoncé"), name_key("beyonce"));
        assert_eq!(name_key(" "), 0);
        assert_ne!(name_key("a"), 0);
        assert_eq!(album_key(name_key("x"), 0), 0);
        assert_ne!(
            album_key(name_key("a"), name_key("b")),
            album_key(name_key("b"), name_key("a"))
        );
    }
}
