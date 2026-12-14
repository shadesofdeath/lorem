//! The listening statistics window's data (Faz 29): one [`Report`] per period,
//! built from the `library::stats` engine, and the [`Worker`] that builds it off
//! the UI thread on its own connection to the library database (WAL: it reads
//! while the library service writes, and a long report never holds up the
//! library reader's searches). An artist's, album's or genre's tracks for Send
//! to playlist are read there too ([`group_tracks`]).

use crate::library::db::{Db, Listen, Outcome};
use crate::library::query;
use crate::library::stats::{
    self, By, Clock, Date, DayTotal, ForgottenOptions, MonthTotal, Period, Ranked, Summary, Totals,
};
use crate::library::track::TrackInfo;
use crate::library::tree::{Pick, View};
use crate::sys::window::Poster;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Rows of each top list.
pub const TOP_LIMIT: usize = 50;
/// Rows of each rediscover list.
pub const REDISCOVER_LIMIT: usize = 50;
/// All time shows at least this many months (a short history is not one wide bar).
const MIN_MONTHS: i64 = 12;
/// At most this many months (a stray start time in 1970 must not make thousands).
const MAX_MONTHS: i64 = 1_200;
const DAY: i64 = 86_400;

/// The periods the window offers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Choice {
    /// Today and the six days before.
    Week,
    /// Today and the 29 days before.
    #[default]
    Month,
    ThisYear,
    LastYear,
    AllTime,
}

impl Choice {
    pub const ALL: [Choice; 5] = [
        Choice::Week,
        Choice::Month,
        Choice::ThisYear,
        Choice::LastYear,
        Choice::AllTime,
    ];

    /// The engine's period for this choice at `clock` (local calendar years).
    pub fn period(self, clock: Clock) -> Period {
        let year = local_date(clock, clock.now).year;
        match self {
            Choice::Week => Period::LastDays(7),
            Choice::Month => Period::LastDays(30),
            Choice::ThisYear => Period::Year(year),
            Choice::LastYear => Period::Year(year - 1),
            Choice::AllTime => Period::AllTime,
        }
    }

    /// Listens over time per day (periods of a month at most), else per month.
    pub fn daily(self) -> bool {
        matches!(self, Choice::Week | Choice::Month)
    }
}

/// The local date of a Unix time.
pub fn local_date(clock: Clock, unix: i64) -> Date {
    Date::of_day(clock.local_day(unix))
}

/// Now, with the UTC offset of the system's local time (both read together, as
/// `stats::utc_offset_of` asks).
pub fn system_clock() -> Clock {
    let now = crate::sys::time::unix_now();
    let l = crate::sys::time::local_now();
    let date = Date::new(
        i32::from(l.year),
        u8::try_from(l.month).unwrap_or(1),
        u8::try_from(l.day).unwrap_or(1),
    );
    let seconds = u32::from(l.hour) * 3600 + u32::from(l.minute) * 60 + u32::from(l.second);
    Clock::new(now, stats::utc_offset_of(date, seconds, now))
}

/// One bar of the listening-over-time chart: a local day, or a month (`date.day`
/// is 1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bucket {
    pub date: Date,
    pub totals: Totals,
}

/// What the window shows for one period.
#[derive(Clone, Debug)]
pub struct Report {
    pub choice: Choice,
    pub by: By,
    pub period: Period,
    pub clock: Clock,
    /// Listens recorded in the whole history (0: nothing was ever recorded).
    pub history: u64,
    pub summary: Summary,
    pub artists: Vec<Ranked>,
    pub albums: Vec<Ranked>,
    pub genres: Vec<Ranked>,
    pub tracks: Vec<Ranked>,
    pub skipped: Vec<Ranked>,
    /// The database rows of `tracks` and `skipped` (`None`: the database no longer
    /// has the track).
    pub track_rows: Vec<Option<TrackInfo>>,
    pub skipped_rows: Vec<Option<TrackInfo>>,
    /// Every day (when `choice.daily()`) or month of the period, empty ones too.
    pub timeline: Vec<Bucket>,
    pub hours: [Totals; 24],
    /// Monday first.
    pub weekdays: [Totals; 7],
    pub forgotten: Vec<TrackInfo>,
    pub recent: Vec<TrackInfo>,
}

impl Report {
    /// Nothing was listened to or skipped in the period.
    pub fn is_empty(&self) -> bool {
        self.summary.totals.listens == 0 && self.summary.totals.skips == 0
    }

    /// The period's first and last local day; all time runs from the first listen
    /// to today (`None` without any).
    pub fn days(&self) -> Option<(Date, Date)> {
        let c = self.clock;
        match self.period {
            Period::AllTime if self.summary.first == 0 && self.summary.last == 0 => None,
            Period::AllTime => Some((
                local_date(c, self.summary.first),
                local_date(c, self.summary.last.max(c.now)),
            )),
            p => {
                let (from, to) = p.bounds(c);
                (from < to).then(|| (local_date(c, from), local_date(c, to - 1)))
            }
        }
    }
}

/// A report to build: `clock` is read when the window asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub seq: u64,
    pub choice: Choice,
    pub by: By,
    pub clock: Clock,
}

/// What Send to playlist sends from a top list row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Group {
    /// The tracks whose artist tag (album artist when blank) has this value.
    Artist(String),
    /// An album as the library tree groups it: album artist (else artist) and album.
    Album {
        artist: String,
        album: String,
    },
    Genre(String),
}

/// Builds `req`'s report.
pub fn build_report(db: &Db, req: &Request) -> Result<Report, String> {
    build_report_until(db, req, &|| false)
}

/// [`build_report`], giving up between two queries once `stop` says so.
fn build_report_until(db: &Db, req: &Request, stop: &dyn Fn() -> bool) -> Result<Report, String> {
    let check = || {
        if stop() {
            Err("stopped".to_string())
        } else {
            Ok(())
        }
    };
    let (clock, by) = (req.clock, req.by);
    let period = req.choice.period(clock);
    let history = db.history_len()?;
    let summary = stats::summary(db, period, clock)?;
    let mut r = Report {
        choice: req.choice,
        by,
        period,
        clock,
        history,
        summary,
        artists: Vec::new(),
        albums: Vec::new(),
        genres: Vec::new(),
        tracks: Vec::new(),
        skipped: Vec::new(),
        track_rows: Vec::new(),
        skipped_rows: Vec::new(),
        timeline: Vec::new(),
        hours: [Totals::default(); 24],
        weekdays: [Totals::default(); 7],
        forgotten: Vec::new(),
        recent: Vec::new(),
    };
    if !r.is_empty() {
        check()?;
        r.artists = stats::top_artists(db, period, clock, by, TOP_LIMIT)?;
        check()?;
        r.albums = stats::top_albums(db, period, clock, by, TOP_LIMIT)?;
        check()?;
        r.genres = stats::top_genres(db, period, clock, by, TOP_LIMIT)?;
        check()?;
        r.tracks = stats::top_tracks(db, period, clock, by, TOP_LIMIT)?;
        r.track_rows = track_rows(db, &r.tracks)?;
        check()?;
        r.skipped = stats::most_skipped(db, period, clock, TOP_LIMIT)?;
        r.skipped_rows = track_rows(db, &r.skipped)?;
        check()?;
        r.timeline = if req.choice.daily() {
            fill_days(&stats::per_day(db, period, clock)?, period, clock)
        } else {
            fill_months(&stats::per_month(db, period, clock)?, period, clock)
        };
        check()?;
        r.hours = stats::per_hour(db, period, clock)?;
        check()?;
        r.weekdays = stats::per_weekday(db, period, clock)?;
    }
    check()?;
    let opts = ForgottenOptions {
        limit: REDISCOVER_LIMIT,
        ..ForgottenOptions::default()
    };
    r.forgotten = rows_only(stats::forgotten_favourites(db, clock, opts)?);
    check()?;
    r.recent = rows_only(stats::recently_added_unplayed(
        db,
        period,
        clock,
        REDISCOVER_LIMIT,
    )?);
    Ok(r)
}

fn rows_only(rows: Vec<(i64, TrackInfo)>) -> Vec<TrackInfo> {
    rows.into_iter().map(|(_, t)| t).collect()
}

/// `path#subsong` split (the subsong is the part after the last `#`).
fn split_key(key: &str) -> Option<(&str, u32)> {
    let (path, subsong) = key.rsplit_once('#')?;
    Some((path, subsong.parse().ok()?))
}

/// The database row of each ranked track.
fn track_rows(db: &Db, list: &[Ranked]) -> Result<Vec<Option<TrackInfo>>, String> {
    list.iter()
        .map(|r| match split_key(&r.key) {
            Some((path, subsong)) => Ok(db.track_by_path(path, subsong)?.map(|(_, t)| t)),
            None => Ok(None),
        })
        .collect()
}

/// Every local day of `period` with the totals of `days` (the days that had
/// rows, oldest first, as `stats::per_day` gives them).
pub fn fill_days(days: &[DayTotal], period: Period, clock: Clock) -> Vec<Bucket> {
    let (from, to) = period.bounds(clock);
    let (first, last) = match period {
        Period::AllTime => match (days.first(), days.last()) {
            (Some(a), Some(b)) => (a.day, b.day.max(clock.local_day(clock.now))),
            _ => return Vec::new(),
        },
        _ if from >= to => return Vec::new(),
        _ => (clock.local_day(from), clock.local_day(to - 1)),
    };
    // A day per bar: more than a year of days is a period of another kind.
    let first = first.max(last - 400);
    let mut out: Vec<Bucket> = (first..=last)
        .map(|day| Bucket {
            date: Date::of_day(day),
            totals: Totals::default(),
        })
        .collect();
    for d in days {
        let slot = usize::try_from(d.day - first)
            .ok()
            .and_then(|i| out.get_mut(i));
        if let Some(b) = slot {
            b.totals = d.totals;
        }
    }
    out
}

/// Every month of `period` with the totals of `months` (`stats::per_month`): a
/// calendar year's twelve, else from the first month with listens (at least
/// [`MIN_MONTHS`] back) to this month.
pub fn fill_months(months: &[MonthTotal], period: Period, clock: Clock) -> Vec<Bucket> {
    let index = |year: i32, month: u8| i64::from(year) * 12 + i64::from(month) - 1;
    let (first, last) = match period {
        Period::Year(y) => (index(y, 1), index(y, 12)),
        _ => {
            let today = local_date(clock, clock.now);
            let now = index(today.year, today.month);
            let last = months
                .last()
                .map_or(now, |m| index(m.year, m.month).max(now));
            let first = months
                .first()
                .map_or(last, |m| index(m.year, m.month))
                .min(last - (MIN_MONTHS - 1));
            (first.max(last - (MAX_MONTHS - 1)), last)
        }
    };
    let mut out: Vec<Bucket> = (first..=last)
        .map(|i| Bucket {
            date: Date::new(
                i32::try_from(i.div_euclid(12)).unwrap_or(0),
                (i.rem_euclid(12) + 1) as u8,
                1,
            ),
            totals: Totals::default(),
        })
        .collect();
    for m in months {
        let slot = usize::try_from(index(m.year, m.month) - first)
            .ok()
            .and_then(|i| out.get_mut(i));
        if let Some(b) = slot {
            b.totals = m.totals;
        }
    }
    out
}

/// `text` as a quoted value of the query language (`"` doubled).
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

/// The library tracks of `group` in library order, grouped as the statistics
/// group them (values of multi-value tags, case folded); `now` is for the query
/// language.
pub fn group_tracks(db: &Db, group: &Group, now: i64) -> Result<Vec<TrackInfo>, String> {
    let rows = match group {
        Group::Album { artist, album } => db.tracks_for(&Pick::Group(
            View::ArtistAlbum,
            vec![artist.clone(), album.clone()],
        ))?,
        Group::Artist(name) => {
            let q = quoted(name);
            search(
                db,
                &format!("artist IS {q} OR (artist MISSING AND \"album artist\" IS {q})"),
                now,
            )?
        }
        Group::Genre(name) => search(db, &format!("genre IS {}", quoted(name)), now)?,
    };
    Ok(rows_only(rows))
}

fn search(db: &Db, q: &str, now: i64) -> Result<Vec<(i64, TrackInfo)>, String> {
    let compiled = query::compile(q, now).map_err(|e| e.to_string())?;
    db.search(&compiled, None)
}

/// What the window asks the worker.
#[derive(Clone, Debug)]
pub enum Job {
    Report(Request),
    /// The tracks of `group` for a new playlist called `name`.
    Tracks {
        seq: u64,
        group: Group,
        name: String,
        now: i64,
    },
}

/// What the worker answers.
#[derive(Debug)]
pub enum Answer {
    Report {
        seq: u64,
        result: Result<Box<Report>, String>,
    },
    Tracks {
        seq: u64,
        name: String,
        result: Result<Vec<TrackInfo>, String>,
    },
}

/// Builds reports on a thread of its own, with its own connection to the library
/// database; of reports asked for meanwhile only the newest is built.
pub struct Worker {
    tx: Option<Sender<Job>>,
    out: Arc<Mutex<Vec<Answer>>>,
    posted: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// `db`: the library database (`None`: an empty one in memory); `wake` gets
    /// `WM_APP + msg` when answers are waiting.
    pub fn start(db: Option<PathBuf>, wake: Option<Poster>, msg: u32) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let out = Arc::new(Mutex::new(Vec::new()));
        let posted = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (answers, flag, halt) = (out.clone(), posted.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("listening-stats".into())
            .spawn(move || {
                let opened = match &db {
                    Some(path) => Db::open(path),
                    None => Db::open_in_memory(),
                };
                let answer = |a: Answer| {
                    if let Ok(mut v) = answers.lock() {
                        v.push(a);
                    }
                    if !flag.swap(true, Ordering::AcqRel) {
                        if let Some(p) = wake {
                            p.post(msg, 0, 0);
                        }
                    }
                };
                let stopped = || halt.load(Ordering::Acquire);
                while let Ok(job) = rx.recv() {
                    let mut jobs = vec![job];
                    jobs.extend(rx.try_iter());
                    let newest = jobs.iter().rposition(|j| matches!(j, Job::Report(_)));
                    for (i, job) in jobs.into_iter().enumerate() {
                        if stopped() {
                            return;
                        }
                        match job {
                            Job::Report(_) if Some(i) != newest => {}
                            Job::Report(req) => {
                                let result = match &opened {
                                    Ok(db) => build_report_until(db, &req, &stopped).map(Box::new),
                                    Err(e) => Err(e.clone()),
                                };
                                answer(Answer::Report {
                                    seq: req.seq,
                                    result,
                                });
                            }
                            Job::Tracks {
                                seq,
                                group,
                                name,
                                now,
                            } => {
                                let result = match &opened {
                                    Ok(db) => group_tracks(db, &group, now),
                                    Err(e) => Err(e.clone()),
                                };
                                answer(Answer::Tracks { seq, name, result });
                            }
                        }
                    }
                }
            })
            .map_err(|e| crate::log_error!("listening statistics thread: {e}"))
            .ok();
        Worker {
            tx: Some(tx),
            out,
            posted,
            stop,
            thread,
        }
    }

    pub fn send(&self, job: Job) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(job);
        }
    }

    /// The answers that came since the last call.
    pub fn take(&self) -> Vec<Answer> {
        self.posted.store(false, Ordering::Release);
        self.out
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }
}

impl Drop for Worker {
    /// Stops after the query running now (a report checks between its queries).
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// -- Demo history (snapshot mode) ---------------------------------------------------

/// Snapshot mode's "now": 14 December 2026, 12:00 in UTC+3.
pub fn demo_clock() -> Clock {
    let offset = 3 * 3600;
    let noon = Date::new(2026, 12, 14).day_number() * DAY + 12 * 3600;
    Clock::new(noon - i64::from(offset), offset)
}

/// A small deterministic random sequence (xorshift).
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }

    /// An index into `weights`, drawn by weight.
    fn pick(&mut self, weights: &[u64]) -> usize {
        let total: u64 = weights.iter().sum();
        let mut r = self.below(total);
        for (i, &w) in weights.iter().enumerate() {
            if r < w {
                return i;
            }
            r -= w;
        }
        weights.len().saturating_sub(1)
    }
}

/// Albums of the demo library added lately and never played.
const DEMO_NEW_ALBUMS: [(&str, u32); 3] = [
    ("Small Hours", 3),
    ("Quiet Machines", 12),
    ("North Facing", 24),
];
/// Demo tracks rated and played often, but not heard for months.
const DEMO_FORGOTTEN: [(&str, u8); 5] = [
    ("Apogee", 5),
    ("Glasshouse", 5),
    ("Mirror Season", 4),
    ("Orbit Decay", 4),
    ("Woodsmoke", 4),
];

/// The demo library in a database in memory, with a year of made-up listening
/// (`history`: some eight hundred listens, evenings most, some skips, a few
/// favourites not heard since the spring) as of [`demo_clock`].
pub fn demo_db(library: &[TrackInfo], history: bool) -> Result<Db, String> {
    let clock = demo_clock();
    let now = clock.now;
    let mut tracks: Vec<TrackInfo> = library.iter().filter(|t| !t.is_stream()).cloned().collect();
    for (i, t) in tracks.iter_mut().enumerate() {
        let new = DEMO_NEW_ALBUMS.iter().find(|(a, _)| *a == t.album);
        t.added = match new {
            // An album at once, its first track the newest.
            Some((_, days)) => now - i64::from(*days) * DAY - i64::from(t.track_no) * 60,
            None => now - 700 * DAY + i as i64 * 600,
        };
    }
    let mut db = Db::open_in_memory()?;
    db.upsert_tracks(&tracks, true)?;
    if !history {
        return Ok(db);
    }
    // Heard: everything but the new albums; the five demo albums most.
    let heard: Vec<&TrackInfo> = tracks
        .iter()
        .filter(|t| !DEMO_NEW_ALBUMS.iter().any(|(a, _)| *a == t.album))
        .collect();
    let weights: Vec<u64> = heard
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let album = match t.album.as_str() {
                "Low Tide Radio" => 40,
                "Glass Orchard" => 30,
                "Paper Satellites" => 22,
                "Signal Path" => 14,
                "Winter Sessions" => 10,
                _ => 5,
            };
            // Earlier tracks of an album a little more.
            album * 10 / (u64::from(t.track_no.max(1)) + 4) + (i as u64 % 3)
        })
        .collect();
    // Evenings most, a morning bump, quiet nights.
    let hours: [u64; 24] = [
        3, 1, 1, 0, 0, 0, 1, 4, 9, 7, 5, 5, 6, 5, 4, 5, 6, 8, 12, 16, 18, 17, 12, 7,
    ];
    let mut dice = Dice(0x5DEE_CE66_D1CE_4E5B);
    let forgotten = |t: &TrackInfo| DEMO_FORGOTTEN.iter().any(|(title, _)| *title == t.title);
    let mut listens: Vec<Listen> = Vec::new();
    for n in 0..1_000u64 {
        // More listening lately: half the listens fall in the last 120 days.
        let days_ago = if n % 2 == 0 {
            dice.below(120)
        } else {
            dice.below(365)
        };
        let mut t = heard[dice.pick(&weights)];
        // Favourites forgotten since the spring are heard only before.
        if forgotten(t) && days_ago < 150 {
            t = heard[(n as usize * 7) % heard.len()];
            if forgotten(t) {
                continue;
            }
        }
        // Weekends a little more (Saturday and Sunday keep every draw).
        let day = clock.local_day(now) - days_ago as i64;
        if stats::weekday(day) < 5 && dice.below(5) == 0 {
            continue;
        }
        let hour = dice.pick(&hours) as i64;
        let started =
            clock.day_start(day) + hour * 3_600 + dice.below(3_600) as i64 + n as i64 % 60;
        if started >= now {
            continue;
        }
        let d = t.duration_ms.max(60_000);
        let (outcome, listened_ms) = match dice.below(100) {
            0..=11 => (Outcome::Skipped, 3_000 + dice.below(20_000)),
            12..=19 => (Outcome::Partial, d / 5 + dice.below(d / 5)),
            _ => (Outcome::Completed, d),
        };
        listens.push(Listen {
            key: t.key(),
            started,
            listened_ms,
            duration_ms: d,
            outcome,
        });
    }
    // The forgotten favourites: played often last winter.
    for (k, (title, _)) in DEMO_FORGOTTEN.iter().enumerate() {
        let Some(t) = tracks.iter().find(|t| t.title == *title) else {
            continue;
        };
        for p in 0..(6 + k as i64) {
            let day = clock.local_day(now) - 200 - p * 9 - k as i64 * 3;
            listens.push(Listen {
                key: t.key(),
                started: clock.day_start(day) + 20 * 3_600 + k as i64 * 600,
                listened_ms: t.duration_ms,
                duration_ms: t.duration_ms,
                outcome: Outcome::Completed,
            });
        }
    }
    listens.sort_by_key(|l| l.started);
    for l in &listens {
        db.record_listen(l)?;
        if l.outcome == Outcome::Completed {
            db.record_play(&l.key, l.started)?;
        }
    }
    for t in &tracks {
        if let Some((_, rating)) = DEMO_FORGOTTEN.iter().find(|(title, _)| *title == t.title) {
            db.set_rating(&t.key(), *rating)?;
        } else if t.album == "Low Tide Radio" && t.track_no <= 2 {
            db.set_rating(&t.key(), 5)?;
        }
    }
    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u8, d: u8) -> Date {
        Date::new(y, m, d)
    }

    #[test]
    fn choices_map_to_periods() {
        let c = demo_clock();
        assert_eq!(local_date(c, c.now), day(2026, 12, 14));
        assert_eq!(Choice::Week.period(c), Period::LastDays(7));
        assert_eq!(Choice::Month.period(c), Period::LastDays(30));
        assert_eq!(Choice::ThisYear.period(c), Period::Year(2026));
        assert_eq!(Choice::LastYear.period(c), Period::Year(2025));
        assert_eq!(Choice::AllTime.period(c), Period::AllTime);
        assert!(Choice::Week.daily() && Choice::Month.daily());
        assert!(!Choice::ThisYear.daily() && !Choice::AllTime.daily());
        // New Year's Eve, 23:30 local, is still the old year.
        let eve = Clock::new(
            day(2026, 12, 31).day_number() * DAY + 23 * 3600 + 1800 - 3 * 3600,
            3 * 3600,
        );
        assert_eq!(Choice::ThisYear.period(eve), Period::Year(2026));
        let utc = Clock::utc(eve.now);
        assert_eq!(Choice::ThisYear.period(utc), Period::Year(2026));
        let ahead = Clock::new(eve.now, 5 * 3600);
        assert_eq!(Choice::ThisYear.period(ahead), Period::Year(2027));
    }

    #[test]
    fn the_system_clock_has_a_whole_quarter_hour_offset() {
        let c = system_clock();
        assert_eq!(c.utc_offset % 900, 0);
        assert!(c.utc_offset.abs() <= 18 * 3600);
        assert!(c.now > 1_700_000_000);
    }

    #[test]
    fn days_and_months_are_filled() {
        let c = demo_clock();
        let t = |listens| Totals {
            listens,
            plays: listens,
            skips: 0,
            listened_ms: listens * 1000,
        };
        let today = c.local_day(c.now);
        let days = [
            DayTotal {
                day: today - 3,
                date: Date::of_day(today - 3),
                totals: t(2),
            },
            DayTotal {
                day: today,
                date: Date::of_day(today),
                totals: t(5),
            },
        ];
        let week = fill_days(&days, Period::LastDays(7), c);
        assert_eq!(week.len(), 7);
        assert_eq!(week[0].date, day(2026, 12, 8));
        assert_eq!(week[6].date, day(2026, 12, 14));
        let counts: Vec<u64> = week.iter().map(|b| b.totals.listens).collect();
        assert_eq!(counts, [0, 0, 0, 2, 0, 0, 5]);
        assert_eq!(fill_days(&days, Period::LastDays(30), c).len(), 30);
        assert!(fill_days(&[], Period::AllTime, c).is_empty());

        let months = [
            MonthTotal {
                year: 2026,
                month: 3,
                totals: t(4),
                active_days: 2,
            },
            MonthTotal {
                year: 2026,
                month: 11,
                totals: t(9),
                active_days: 5,
            },
        ];
        let year = fill_months(&months, Period::Year(2026), c);
        assert_eq!(year.len(), 12);
        assert_eq!(year[0].date, day(2026, 1, 1));
        assert_eq!(year[2].totals.listens, 4);
        assert_eq!(year[10].totals.listens, 9);
        assert_eq!(year[11].totals.listens, 0);
        // All time: at least twelve months, up to this month.
        let all = fill_months(&months, Period::AllTime, c);
        assert_eq!(all.len(), 12);
        assert_eq!(all[0].date, day(2026, 1, 1));
        assert_eq!(all[11].date, day(2026, 12, 1));
        let old = [MonthTotal {
            year: 2024,
            month: 6,
            totals: t(1),
            active_days: 1,
        }];
        let all = fill_months(&old, Period::AllTime, c);
        assert_eq!(all.len(), 31);
        assert_eq!(all[0].date, day(2024, 6, 1));
        assert_eq!(all[0].totals.listens, 1);
        assert_eq!(fill_months(&[], Period::AllTime, c).len(), 12);
    }

    #[test]
    fn keys_split_at_the_last_hash() {
        assert_eq!(split_key(r"C:\a#b\x.flac#2"), Some((r"C:\a#b\x.flac", 2)));
        assert_eq!(split_key("no subsong"), None);
        assert_eq!(quoted("A \"B\""), "\"A \"\"B\"\"\"");
    }

    #[test]
    fn the_demo_history_makes_a_full_report() {
        let demo = crate::app::fixture::build();
        let library: Vec<TrackInfo> = demo.store.iter().map(|t| (**t).clone()).collect();
        let db = demo_db(&library, true).expect("demo db");
        let req = |choice| Request {
            seq: 1,
            choice,
            by: By::Listens,
            clock: demo_clock(),
        };
        let r = build_report(&db, &req(Choice::ThisYear)).expect("report");
        assert!(r.history > 300, "{}", r.history);
        assert!(r.summary.totals.listens > 200);
        assert!(r.summary.totals.skips > 10);
        assert_eq!(
            r.artists.first().map(|a| a.name.as_str()),
            Some("Northern Static")
        );
        assert_eq!(r.timeline.len(), 12);
        assert!(r.hours[20].listens > r.hours[4].listens);
        assert_eq!(r.track_rows.len(), r.tracks.len());
        assert!(r.track_rows.iter().all(Option::is_some));
        let forgotten: Vec<&str> = r.forgotten.iter().map(|t| t.title.as_str()).collect();
        for (title, _) in DEMO_FORGOTTEN {
            assert!(forgotten.contains(&title), "{title} in {forgotten:?}");
        }
        let month = build_report(&db, &req(Choice::Month)).expect("report");
        assert_eq!(month.timeline.len(), 30);
        assert!(month.recent.iter().any(|t| t.album == "Small Hours"));
        assert!(month.recent.iter().all(|t| t.play_count == 0));
        let week = build_report(&db, &req(Choice::Week)).expect("report");
        assert!(week.recent.iter().all(|t| t.album == "Small Hours"));
        // Without a history: the library is there, nothing was heard.
        let empty = demo_db(&library, false).expect("demo db");
        let r = build_report(&empty, &req(Choice::AllTime)).expect("report");
        assert_eq!(r.history, 0);
        assert!(r.is_empty() && r.artists.is_empty() && r.timeline.is_empty());
        assert!(r.forgotten.is_empty());
        assert_eq!(r.recent.len(), REDISCOVER_LIMIT, "every track is unplayed");
        assert_eq!(r.days(), None);
        // The three albums added this month.
        let r = build_report(&empty, &req(Choice::Month)).expect("report");
        assert_eq!(r.recent.len(), 18);
        assert_eq!(
            r.days(),
            Some((Date::new(2026, 11, 15), Date::new(2026, 12, 14)))
        );
    }

    #[test]
    fn group_tracks_follow_the_statistics_groups() {
        let demo = crate::app::fixture::build();
        let library: Vec<TrackInfo> = demo.store.iter().map(|t| (**t).clone()).collect();
        let db = demo_db(&library, false).expect("demo db");
        let now = demo_clock().now;
        let artist =
            group_tracks(&db, &Group::Artist("northern static".into()), now).expect("artist");
        // Low Tide Radio (10) and Coastline Demos (6).
        assert_eq!(artist.len(), 16);
        let album = group_tracks(
            &db,
            &Group::Album {
                artist: "Northern Static".into(),
                album: "Low Tide Radio".into(),
            },
            now,
        )
        .expect("album");
        assert_eq!(album.len(), 10);
        assert_eq!(album[0].title, "Harbour Lights");
        let genre = group_tracks(&db, &Group::Genre("Jazz".into()), now).expect("genre");
        assert!(!genre.is_empty() && genre.iter().all(|t| t.genre == "Jazz"));
        let quote =
            group_tracks(&db, &Group::Artist("A \"quoted\" name".into()), now).expect("quoted");
        assert!(quote.is_empty());
    }
}
