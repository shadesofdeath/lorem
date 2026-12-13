//! Faz 29 preparation: listening history (recording, skip counts, retention,
//! renames) and the statistics of `library::stats`, every query checked with exact
//! numbers on a small library, plus the speed targets on a large one
//! (`period_queries_at_scale`, ignored: run it in a release build).

use lorem::library::db::{Db, Listen, Outcome, SkipStats, HISTORY_MAX};
use lorem::library::stats::{
    self, By, Clock, Date, DayTotal, Ending, ForgottenOptions, MonthTotal, Period, Ranked, Totals,
};
use lorem::library::track::TrackInfo;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Türkiye (UTC+3).
const OFFSET: i32 = 3 * 3600;

/// Unix time of a local time at [`OFFSET`].
fn at(y: i32, mo: u8, d: u8, h: i64, mi: i64) -> i64 {
    Date::new(y, mo, d).day_number() * 86_400 + h * 3600 + mi * 60 - i64::from(OFFSET)
}

/// Monday 2026-12-14, 12:00 local.
fn clock() -> Clock {
    Clock::new(at(2026, 12, 14, 12, 0), OFFSET)
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lorem-stats-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn key(name: &str) -> String {
    format!(r"C:\Music\{name}#0")
}

#[allow(clippy::too_many_arguments)]
fn track(
    name: &str,
    title: &str,
    artist: &str,
    album_artist: &str,
    album: &str,
    genre: &str,
    duration_ms: u64,
    added: i64,
) -> TrackInfo {
    TrackInfo {
        path: format!(r"C:\Music\{name}"),
        title: title.into(),
        artist: artist.into(),
        album_artist: album_artist.into(),
        album: album.into(),
        genre: genre.into(),
        duration_ms,
        size: 1_000,
        mtime: 1,
        added,
        ..TrackInfo::default()
    }
}

fn listen(
    name: &str,
    started: i64,
    listened_ms: u64,
    duration_ms: u64,
    outcome: Outcome,
) -> Listen {
    Listen {
        key: key(name),
        started,
        listened_ms,
        duration_ms,
        outcome,
    }
}

fn totals(listens: u64, plays: u64, skips: u64, listened_ms: u64) -> Totals {
    Totals {
        listens,
        plays,
        skips,
        listened_ms,
    }
}

/// The small library of the query tests (`t1.flac` …) and its 15 listens, as the
/// player would record them: [`Db::record_listen`] for every listen and
/// [`Db::record_play`] for the completed ones.
fn library() -> Db {
    fill_library(Db::open_in_memory().expect("db"))
}

/// [`library`] in `db`.
fn fill_library(mut db: Db) -> Db {
    let old = at(2025, 1, 1, 12, 0);
    db.upsert_tracks(
        &[
            track(
                "t1.flac", "Song A1", "Alpha", "", "First", "Rock", 200_000, old,
            ),
            track(
                "t2.flac",
                "Song A2",
                "Alpha",
                "",
                "First",
                "Rock; Pop",
                300_000,
                old,
            ),
            track(
                "t3.flac", "Song A3", "ALPHA", "", "Second", "rock", 180_000, old,
            ),
            track(
                "t4.flac",
                "Song B1",
                "Beta; Alpha",
                "Beta",
                "Duets",
                "Pop",
                240_000,
                old,
            ),
            track("t5.flac", "Song C1", "Gamma", "", "", "", 100_000, old),
            track(
                "t6.flac",
                "Comp 1",
                "Delta",
                "Various Artists",
                "Hits",
                "Pop",
                210_000,
                at(2026, 12, 6, 10, 0),
            ),
            track(
                "t7.flac",
                "Comp 2",
                "Epsilon",
                "Various Artists",
                "Hits",
                "Dance",
                190_000,
                old,
            ),
            track(
                "untitled track.mp3",
                "",
                "Gamma",
                "",
                "Live",
                "",
                150_000,
                old,
            ),
            track(
                "t9.flac",
                "New 1",
                "Zeta",
                "",
                "Fresh",
                "",
                200_000,
                at(2026, 12, 1, 9, 0),
            ),
            track(
                "t11.flac",
                "Old unplayed",
                "Zeta",
                "",
                "Fresh",
                "",
                200_000,
                old,
            ),
            track(
                "t13.flac",
                "New 2",
                "Zeta",
                "",
                "Fresh",
                "",
                200_000,
                at(2026, 12, 5, 9, 0),
            ),
        ],
        true,
    )
    .expect("library tracks");
    db.upsert_tracks(
        &[
            track(
                "t10.flac",
                "Outside 1",
                "Eta",
                "",
                "",
                "",
                200_000,
                at(2026, 12, 2, 9, 0),
            ),
            track(
                "t12.flac",
                "Outside 2",
                "Eta",
                "",
                "",
                "",
                200_000,
                at(2026, 12, 3, 9, 0),
            ),
        ],
        false,
    )
    .expect("other tracks");
    use Outcome::{Completed as C, Partial as P, Skipped as S};
    let mut listens = [
        listen("t1.flac", at(2026, 12, 14, 8, 0), 200_000, 200_000, C),
        listen("t2.flac", at(2026, 12, 14, 8, 5), 30_000, 300_000, S),
        listen("t1.flac", at(2026, 12, 13, 22, 30), 120_000, 200_000, C),
        listen("t4.flac", at(2026, 12, 10, 23, 59), 240_000, 240_000, C),
        listen("t3.flac", at(2026, 12, 8, 0, 10), 50_000, 180_000, P),
        listen("t6.flac", at(2026, 12, 7, 10, 0), 210_000, 210_000, C),
        listen("t7.flac", at(2026, 12, 7, 10, 4), 5_000, 190_000, S),
        listen("t5.flac", at(2026, 11, 20, 15, 0), 100_000, 100_000, C),
        listen("gone.flac", at(2026, 11, 20, 15, 30), 60_000, 120_000, C),
        listen(
            "untitled track.mp3",
            at(2026, 11, 1, 9, 0),
            150_000,
            150_000,
            C,
        ),
        listen("t1.flac", at(2026, 3, 5, 18, 0), 200_000, 200_000, C),
        listen("t2.flac", at(2025, 12, 31, 23, 30), 300_000, 300_000, C),
        listen("t3.flac", at(2026, 1, 1, 1, 0), 180_000, 180_000, C),
        listen("t4.flac", at(2025, 6, 15, 12, 0), 100_000, 240_000, S),
        listen("t2.flac", at(2025, 6, 15, 12, 10), 100_000, 300_000, P),
    ];
    // In the order they happened, as the player records them.
    listens.sort_by_key(|l| l.started);
    for l in &listens {
        // Every listen classifies as recorded.
        let ending = match l.outcome {
            Outcome::Skipped => Ending::MovedOn,
            _ => Ending::Stopped,
        };
        assert_eq!(
            stats::classify(l.listened_ms, l.duration_ms, ending),
            Some(l.outcome),
            "{l:?}"
        );
        db.record_listen(l).expect("listen");
        if l.outcome == Outcome::Completed {
            db.record_play(&l.key, l.started).expect("play");
        }
    }
    // A track outside the library, played long ago, rated.
    db.record_play(&key("t12.flac"), at(2026, 1, 10, 20, 0))
        .expect("play");
    for (name, rating) in [
        ("untitled track.mp3", 5),
        ("t6.flac", 4),
        ("t3.flac", 5),
        ("t11.flac", 5),
        ("t12.flac", 5),
        ("t13.flac", 3),
    ] {
        db.set_rating(&key(name), rating).expect("rating");
    }
    db
}

fn ranked(list: &[Ranked]) -> Vec<(&str, u64, u64, u64, u64, u64)> {
    list.iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.totals.listens,
                r.totals.plays,
                r.totals.skips,
                r.totals.listened_ms,
                r.tracks,
            )
        })
        .collect()
}

fn titles(tracks: &[(i64, TrackInfo)]) -> Vec<&str> {
    tracks.iter().map(|(_, t)| t.title.as_str()).collect()
}

// -- Classification -------------------------------------------------------------------

#[test]
fn listens_classify_by_the_play_count_rule() {
    use Ending::{Finished, MovedOn, Stopped};
    use Outcome::{Completed, Partial, Skipped};
    assert_eq!(stats::count_threshold_ms(200_000), 100_000);
    assert_eq!(stats::count_threshold_ms(600_000), 240_000);
    assert_eq!(stats::count_threshold_ms(0), 240_000);
    assert_eq!(stats::count_threshold_ms(3_000), 1_500);
    let cases = [
        // (listened, duration, ending, outcome)
        (0, 200_000, MovedOn, None),
        (1_999, 200_000, MovedOn, None),
        (1_999, 200_000, Stopped, None),
        (2_000, 200_000, MovedOn, Some(Skipped)),
        (99_999, 200_000, MovedOn, Some(Skipped)),
        (100_000, 200_000, MovedOn, Some(Completed)),
        (100_000, 200_000, Stopped, Some(Completed)),
        (200_000, 200_000, Finished, Some(Completed)),
        (50_000, 200_000, Stopped, Some(Partial)),
        // The end reached after seeking past most of the track.
        (50_000, 200_000, Finished, Some(Partial)),
        // Long tracks count after 4 minutes; moving on before is a skip.
        (239_999, 600_000, MovedOn, Some(Skipped)),
        (240_000, 600_000, MovedOn, Some(Completed)),
        // Unknown duration: 4 minutes.
        (239_999, 0, Stopped, Some(Partial)),
        (240_000, 0, MovedOn, Some(Completed)),
        // A 3 s jingle counts after 1.5 s; the grace period does not hide it.
        (1_500, 3_000, MovedOn, Some(Completed)),
        (1_000, 3_000, MovedOn, None),
    ];
    for (listened, duration, ending, want) in cases {
        assert_eq!(
            stats::classify(listened, duration, ending),
            want,
            "{listened} of {duration} ms, {ending:?}"
        );
    }
}

// -- Recording ------------------------------------------------------------------------

#[test]
fn recording_counts_skips_once_and_follows_stored_spelling() {
    let mut db = Db::open_in_memory().expect("db");
    db.upsert_tracks(
        &[track("Song.flac", "Song", "A", "", "B", "", 200_000, 1)],
        true,
    )
    .expect("track");
    let lower = r"c:\music\song.flac#0".to_owned();
    let stored = key("Song.flac");
    let t0 = 1_800_000_000;
    let skip = |started: i64| Listen {
        key: lower.clone(),
        started,
        listened_ms: 30_000,
        duration_ms: 200_000,
        outcome: Outcome::Skipped,
    };
    db.record_listen(&skip(t0)).expect("skip");
    db.record_listen(&skip(t0)).expect("same skip again");
    let skips = db.skip_stats(std::slice::from_ref(&stored)).expect("skips");
    assert_eq!(
        skips.get(&stored),
        Some(&SkipStats {
            skip_count: 1,
            last_skipped: t0 + 30
        })
    );
    // A differently spelled key finds the same statistics.
    assert_eq!(
        db.skip_stats(std::slice::from_ref(&lower))
            .expect("skips")
            .get(&lower)
            .map(|s| s.skip_count),
        Some(1)
    );
    db.record_listen(&skip(t0 + 1000)).expect("second skip");
    // Re-recording a skip as completed takes the skip back.
    db.record_listen(&Listen {
        outcome: Outcome::Completed,
        listened_ms: 200_000,
        ..skip(t0)
    })
    .expect("corrected");
    let after = db.skip_stats(std::slice::from_ref(&stored)).expect("skips");
    assert_eq!(
        after.get(&stored),
        Some(&SkipStats {
            skip_count: 1,
            last_skipped: t0 + 1030
        })
    );
    // Listens are stored under the track's stored spelling, newest first.
    let listens = db.listens_of(&lower, 10).expect("listens");
    assert_eq!(listens.len(), 2);
    assert!(listens.iter().all(|l| l.key == stored));
    assert_eq!(
        listens.iter().map(|l| l.outcome).collect::<Vec<_>>(),
        [Outcome::Skipped, Outcome::Completed]
    );
    assert_eq!(listens[1].listened_ms, 200_000);
    // A listen does not count a play: that stays with record_play.
    let st = db.stats_for(std::slice::from_ref(&stored)).expect("stats");
    assert_eq!(st.get(&stored).map(|s| s.play_count), Some(0));
    // Streams and empty keys are not recorded.
    for key in ["http://radio.example/stream#0", "HTTPS://x#0", ""] {
        db.record_listen(&Listen {
            key: key.into(),
            ..skip(t0 + 5000)
        })
        .expect("ignored");
    }
    assert_eq!(db.history_len(), Ok(2));
    // A key the library does not know is recorded as given.
    db.record_listen(&Listen {
        key: r"D:\Elsewhere\x.mp3#2".into(),
        ..skip(t0 + 9000)
    })
    .expect("unknown key");
    let recent = db.recent_listens(2).expect("recent");
    assert_eq!(recent[0].key, r"D:\Elsewhere\x.mp3#2");
    assert_eq!(recent[1].started, t0 + 1000);
    // Clearing the rating of a track with history keeps its statistics row.
    db.set_rating(&stored, 4).expect("rate");
    db.set_rating(&stored, 0).expect("unrate");
    assert!(db
        .stats_for(std::slice::from_ref(&stored))
        .expect("stats")
        .contains_key(&stored));
}

#[test]
fn history_is_trimmed_to_the_newest_listens() {
    let db = Db::open_in_memory().expect("db");
    for i in 0..10i64 {
        let name = format!("t{}.flac", i % 4);
        db.record_listen(&listen(&name, 1_000 + i, 60_000, 200_000, Outcome::Partial))
            .expect("listen");
    }
    assert_eq!(db.history_len(), Ok(10));
    assert_eq!(db.trim_history(20), Ok(0));
    assert_eq!(db.trim_history(3), Ok(7));
    let left = db.recent_listens(10).expect("recent");
    assert_eq!(
        left.iter().map(|l| l.started).collect::<Vec<_>>(),
        [1_009, 1_008, 1_007]
    );
    // `t2` lost all its listens; the others kept their newest.
    assert!(db.listens_of(&key("t2.flac"), 5).expect("t2").is_empty());
    for name in ["t0.flac", "t1.flac", "t3.flac"] {
        assert_eq!(db.listens_of(&key(name), 5).expect("kept").len(), 1);
    }
    assert_eq!(db.clear_history(), Ok(3));
    assert_eq!(db.history_len(), Ok(0));
    assert_eq!(db.trim_history(HISTORY_MAX), Ok(0));
}

#[test]
fn renamed_files_take_their_history_along() {
    let dir = temp_dir("rename");
    let mut db = Db::open(&dir.join("library.db")).expect("db");
    db.upsert_tracks(
        &[
            track("a.flac", "A", "X", "", "Y", "", 200_000, 1),
            track("b.flac", "B", "X", "", "Y", "", 200_000, 1),
            track("c.flac", "C", "X", "", "Y", "", 200_000, 1),
        ],
        true,
    )
    .expect("tracks");
    let t0 = 1_800_000_000;
    for (name, started, outcome) in [
        ("a.flac", t0, Outcome::Completed),
        ("a.flac", t0 + 500, Outcome::Skipped),
        ("b.flac", t0, Outcome::Partial),
        ("b.flac", t0 + 900, Outcome::Completed),
        ("c.flac", t0 + 50, Outcome::Completed),
    ] {
        db.record_listen(&listen(name, started, 150_000, 200_000, outcome))
            .expect("listen");
    }
    // A plain rename keeps the listens and the skip count.
    db.rename_path(r"C:\Music\c.flac", r"C:\Music\Moved\c.flac")
        .expect("rename");
    let moved = r"C:\Music\Moved\c.flac#0".to_owned();
    assert_eq!(db.listens_of(&moved, 5).expect("moved").len(), 1);
    assert!(db.listens_of(&key("c.flac"), 5).expect("old").is_empty());
    // A file moved over another one merges both histories; the moved file's listen
    // wins where both started at the same second.
    db.rename_path(r"C:\Music\a.flac", r"C:\Music\b.flac")
        .expect("rename over");
    let merged = db.listens_of(&key("b.flac"), 10).expect("merged");
    assert_eq!(
        merged
            .iter()
            .map(|l| (l.started - t0, l.outcome))
            .collect::<Vec<_>>(),
        [
            (900, Outcome::Completed),
            (500, Outcome::Skipped),
            (0, Outcome::Completed)
        ]
    );
    assert!(db.listens_of(&key("a.flac"), 5).expect("a").is_empty());
    assert_eq!(db.history_len(), Ok(4));
    let skips = db.skip_stats(&[key("b.flac")]).expect("skips");
    assert_eq!(skips.get(&key("b.flac")).map(|s| s.skip_count), Some(1));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

// -- Time -----------------------------------------------------------------------------

#[test]
fn periods_are_local_calendar_ranges() {
    let c = clock();
    assert_eq!(
        Period::LastDays(7).bounds(c),
        (at(2026, 12, 8, 0, 0), at(2026, 12, 15, 0, 0))
    );
    assert_eq!(
        Period::LastDays(1).bounds(c),
        (at(2026, 12, 14, 0, 0), at(2026, 12, 15, 0, 0))
    );
    assert_eq!(
        Period::Year(2026).bounds(c),
        (at(2026, 1, 1, 0, 0), at(2027, 1, 1, 0, 0))
    );
    let (from, to) = Period::LastDays(0).bounds(c);
    assert_eq!(from, to);
    assert_eq!(Period::Range { from: 5, to: 9 }.bounds(c), (5, 9));
    assert_eq!(c.local_hour(at(2026, 12, 14, 23, 59)), 23);
    assert_eq!(
        stats::weekday(c.local_day(at(2026, 12, 13, 23, 59))),
        6,
        "Sunday"
    );
    assert_eq!(Date::of_day(c.local_day(c.now)), Date::new(2026, 12, 14));
    // The local offset from a wall-clock reading, rounded to 15 minutes.
    let now = c.now;
    assert_eq!(
        stats::utc_offset_of(Date::new(2026, 12, 14), 12 * 3600 + 3, now),
        OFFSET
    );
    assert_eq!(
        stats::utc_offset_of(Date::new(2026, 12, 14), 3 * 3600 + 30 * 60 - 2, now),
        -(5 * 3600 + 30 * 60)
    );
}

// -- Queries --------------------------------------------------------------------------

#[test]
fn summaries_count_listens_tracks_artists_albums_and_days() {
    let db = library();
    let c = clock();
    let all = stats::summary(&db, Period::AllTime, c).expect("all");
    assert_eq!(all.totals, totals(12, 10, 3, 2_045_000));
    assert_eq!(
        (all.tracks, all.artists, all.albums, all.active_days),
        (8, 4, 5, 11)
    );
    assert_eq!(
        (all.first, all.last),
        (at(2025, 6, 15, 12, 0), at(2026, 12, 14, 8, 5))
    );

    let week = stats::summary(&db, Period::LastDays(7), c).expect("week");
    assert_eq!(week.totals, totals(4, 3, 1, 640_000));
    assert_eq!(
        (week.tracks, week.artists, week.albums, week.active_days),
        (3, 2, 3, 4)
    );
    assert_eq!(week.first, at(2026, 12, 8, 0, 10));

    let month = stats::summary(&db, Period::LastDays(30), c).expect("month");
    assert_eq!(month.totals, totals(7, 6, 2, 1_015_000));
    assert_eq!(
        (month.tracks, month.artists, month.albums, month.active_days),
        (6, 4, 4, 6)
    );

    let year = stats::summary(&db, Period::Year(2026), c).expect("2026");
    assert_eq!(year.totals, totals(10, 9, 2, 1_545_000));
    assert_eq!(
        (year.tracks, year.artists, year.albums, year.active_days),
        (7, 4, 5, 9)
    );

    let last_year = stats::summary(&db, Period::Year(2025), c).expect("2025");
    assert_eq!(last_year.totals, totals(2, 1, 1, 500_000));
    assert_eq!(
        (
            last_year.tracks,
            last_year.artists,
            last_year.albums,
            last_year.active_days
        ),
        (1, 1, 1, 2)
    );

    // The same listens in UTC: the 00:10 listen of 8 December was on the 7th, and
    // the New Year's listen at 01:00 still in 2025.
    let utc = Clock::utc(c.now);
    let week_utc = stats::summary(&db, Period::LastDays(7), utc).expect("week utc");
    assert_eq!(week_utc.totals, totals(3, 3, 1, 590_000));
    let year_utc = stats::summary(&db, Period::Year(2026), utc).expect("2026 utc");
    assert_eq!(year_utc.totals, totals(9, 8, 2, 1_365_000));

    let none = stats::summary(&db, Period::Year(2024), c).expect("2024");
    assert_eq!(none, stats::Summary::default());
    let empty = Db::open_in_memory().expect("empty");
    assert_eq!(
        stats::summary(&empty, Period::AllTime, c),
        Ok(stats::Summary::default())
    );
}

#[test]
fn top_artists_albums_and_genres() {
    let db = library();
    let c = clock();
    let all = Period::AllTime;
    let artists = stats::top_artists(&db, all, c, By::Listens, 10).expect("artists");
    assert_eq!(
        ranked(&artists),
        [
            ("Alpha", 8, 6, 2, 1_520_000, 4),
            ("Gamma", 2, 2, 0, 250_000, 2),
            ("Beta", 1, 1, 1, 340_000, 1),
            ("Delta", 1, 1, 0, 210_000, 1),
        ]
    );
    let by_time = stats::top_artists(&db, all, c, By::Time, 10).expect("artists by time");
    assert_eq!(
        by_time.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["Alpha", "Beta", "Gamma", "Delta", "Epsilon"]
    );
    assert_eq!(by_time[4].totals, totals(0, 0, 1, 5_000));
    let two = stats::top_artists(&db, all, c, By::Listens, 2).expect("two");
    assert_eq!(
        two.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["Alpha", "Gamma"]
    );
    let week = stats::top_artists(&db, Period::LastDays(7), c, By::Listens, 10).expect("week");
    assert_eq!(
        ranked(&week),
        [
            ("Alpha", 4, 3, 1, 640_000, 3),
            ("Beta", 1, 1, 0, 240_000, 1)
        ]
    );

    let albums = stats::top_albums(&db, all, c, By::Listens, 10).expect("albums");
    assert_eq!(
        albums
            .iter()
            .map(|r| (r.name.as_str(), r.artist.as_str()))
            .collect::<Vec<_>>(),
        [
            ("First", "Alpha"),
            ("Second", "ALPHA"),
            ("Duets", "Beta"),
            ("Hits", "Various Artists"),
            ("Live", "Gamma"),
        ]
    );
    assert_eq!(
        ranked(&albums)[..2],
        [
            ("First", 5, 4, 1, 950_000, 2),
            ("Second", 2, 1, 0, 230_000, 1)
        ]
    );
    assert_eq!(albums[3].totals, totals(1, 1, 1, 215_000));
    let albums_by_time = stats::top_albums(&db, all, c, By::Time, 3).expect("albums by time");
    assert_eq!(
        albums_by_time
            .iter()
            .map(|r| r.name.as_str())
            .collect::<Vec<_>>(),
        ["First", "Duets", "Second"]
    );

    let genres = stats::top_genres(&db, all, c, By::Listens, 10).expect("genres");
    assert_eq!(
        ranked(&genres),
        [
            ("Rock", 7, 5, 1, 1_180_000, 3),
            ("Pop", 4, 3, 2, 980_000, 3)
        ]
    );
    let genres_by_time = stats::top_genres(&db, all, c, By::Time, 10).expect("genres by time");
    assert_eq!(ranked(&genres_by_time)[2], ("Dance", 0, 0, 1, 5_000, 0));
    assert!(
        stats::top_genres(&db, Period::Year(2024), c, By::Listens, 10)
            .expect("none")
            .is_empty()
    );
}

#[test]
fn top_tracks_and_most_skipped() {
    let db = library();
    let c = clock();
    let top = stats::top_tracks(&db, Period::AllTime, c, By::Listens, 20).expect("tracks");
    assert_eq!(
        top.iter()
            .map(|r| (
                r.name.as_str(),
                r.artist.as_str(),
                r.album.as_str(),
                r.totals.listens,
                r.totals.listened_ms
            ))
            .collect::<Vec<_>>(),
        [
            ("Song A1", "Alpha", "First", 3, 520_000),
            ("Song A2", "Alpha", "First", 2, 430_000),
            ("Song A3", "ALPHA", "Second", 2, 230_000),
            ("Song B1", "Beta; Alpha", "Duets", 1, 340_000),
            ("Comp 1", "Delta", "Hits", 1, 210_000),
            ("untitled track", "Gamma", "Live", 1, 150_000),
            ("Song C1", "Gamma", "", 1, 100_000),
            ("gone", "", "", 1, 60_000),
        ]
    );
    assert_eq!(top[0].key, key("t1.flac"));
    assert_eq!(top[7].key, key("gone.flac"));
    assert_eq!(top[1].totals, totals(2, 1, 1, 430_000));
    assert!(top.iter().all(|r| r.tracks == 1));

    let by_time = stats::top_tracks(&db, Period::AllTime, c, By::Time, 4).expect("by time");
    assert_eq!(
        by_time.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["Song A1", "Song A2", "Song B1", "Song A3"]
    );
    let week = stats::top_tracks(&db, Period::LastDays(7), c, By::Listens, 10).expect("week");
    assert_eq!(
        week.iter()
            .map(|r| (r.name.as_str(), r.totals))
            .collect::<Vec<_>>(),
        [
            ("Song A1", totals(2, 2, 0, 320_000)),
            ("Song B1", totals(1, 1, 0, 240_000)),
            ("Song A3", totals(1, 0, 0, 50_000)),
        ]
    );

    let skipped = stats::most_skipped(&db, Period::AllTime, c, 10).expect("skipped");
    assert_eq!(
        skipped
            .iter()
            .map(|r| (r.name.as_str(), r.totals))
            .collect::<Vec<_>>(),
        [
            ("Comp 2", totals(0, 0, 1, 5_000)),
            ("Song B1", totals(1, 1, 1, 340_000)),
            ("Song A2", totals(2, 1, 1, 430_000)),
        ]
    );
    let skipped_week = stats::most_skipped(&db, Period::LastDays(7), c, 10).expect("week");
    assert_eq!(
        skipped_week
            .iter()
            .map(|r| (r.name.as_str(), r.totals))
            .collect::<Vec<_>>(),
        [("Song A2", totals(0, 0, 1, 30_000))]
    );
    assert!(stats::top_tracks(&db, Period::AllTime, c, By::Listens, 0)
        .expect("zero")
        .is_empty());
}

#[test]
fn time_series_by_day_month_hour_and_weekday() {
    let db = library();
    let c = clock();
    let days = stats::per_day(&db, Period::LastDays(7), c).expect("days");
    let day = |y, m, d, t| DayTotal {
        day: Date::new(y, m, d).day_number(),
        date: Date::new(y, m, d),
        totals: t,
    };
    assert_eq!(
        days,
        [
            day(2026, 12, 8, totals(1, 0, 0, 50_000)),
            day(2026, 12, 10, totals(1, 1, 0, 240_000)),
            day(2026, 12, 13, totals(1, 1, 0, 120_000)),
            day(2026, 12, 14, totals(1, 1, 1, 230_000)),
        ]
    );
    let all_days = stats::per_day(&db, Period::AllTime, c).expect("all days");
    assert_eq!(all_days.len(), 11);
    assert_eq!(all_days[0], day(2025, 6, 15, totals(1, 0, 1, 200_000)));
    assert_eq!(
        all_days.iter().map(|d| d.totals.listened_ms).sum::<u64>(),
        2_045_000
    );

    let months = stats::per_month(&db, Period::AllTime, c).expect("months");
    let month = |year, month, t, active_days| MonthTotal {
        year,
        month,
        totals: t,
        active_days,
    };
    assert_eq!(
        months,
        [
            month(2025, 6, totals(1, 0, 1, 200_000), 1),
            month(2025, 12, totals(1, 1, 0, 300_000), 1),
            month(2026, 1, totals(1, 1, 0, 180_000), 1),
            month(2026, 3, totals(1, 1, 0, 200_000), 1),
            month(2026, 11, totals(3, 3, 0, 310_000), 2),
            month(2026, 12, totals(5, 4, 2, 855_000), 5),
        ]
    );

    let hours = stats::per_hour(&db, Period::AllTime, c).expect("hours");
    let mut want = [Totals::default(); 24];
    want[0] = totals(1, 0, 0, 50_000);
    want[1] = totals(1, 1, 0, 180_000);
    want[8] = totals(1, 1, 1, 230_000);
    want[9] = totals(1, 1, 0, 150_000);
    want[10] = totals(1, 1, 1, 215_000);
    want[12] = totals(1, 0, 1, 200_000);
    want[15] = totals(2, 2, 0, 160_000);
    want[18] = totals(1, 1, 0, 200_000);
    want[22] = totals(1, 1, 0, 120_000);
    want[23] = totals(2, 2, 0, 540_000);
    assert_eq!(hours, want);

    let weekdays = stats::per_weekday(&db, Period::AllTime, c).expect("weekdays");
    assert_eq!(
        weekdays,
        [
            totals(2, 2, 2, 445_000),
            totals(1, 0, 0, 50_000),
            totals(1, 1, 0, 300_000),
            totals(3, 3, 0, 620_000),
            totals(2, 2, 0, 160_000),
            Totals::default(),
            totals(3, 2, 1, 470_000),
        ]
    );
    // In UTC the New Year's listen moves to Wednesday 31 December, 22:00.
    let utc = stats::per_weekday(&db, Period::AllTime, Clock::utc(c.now)).expect("utc");
    assert_eq!(utc[2].listens, 2);
}

#[test]
fn forgotten_favourites_and_recent_additions() {
    let db = library();
    let c = clock();
    let opts = ForgottenOptions {
        min_rating: 4,
        min_plays: 2,
        days: 7,
        limit: 10,
    };
    // Rated 5: `t3` (heard partly on 8 December), `untitled track` (played on
    // 1 November), `t12` (outside the library); rated 4: `t6` (played on
    // 7 December, 10:00); `t1` (3 plays) was played today and `t11` never.
    let found = stats::forgotten_favourites(&db, c, opts).expect("forgotten");
    assert_eq!(titles(&found), ["", "Comp 1"]);
    assert_eq!(found[0].1.path, r"C:\Music\untitled track.mp3");
    assert_eq!(found[0].1.rating, 5);
    assert_eq!(found[1].1.play_count, 1);
    let one =
        stats::forgotten_favourites(&db, c, ForgottenOptions { limit: 1, ..opts }).expect("one");
    assert_eq!(one.len(), 1);
    // Ten days: 7 December is recent again.
    let ten =
        stats::forgotten_favourites(&db, c, ForgottenOptions { days: 10, ..opts }).expect("ten");
    assert_eq!(titles(&ten), [""]);
    // Two days: the partial listen of 8 December is old enough, and the play count
    // rule finds nothing more (only `t1` has 2 plays, today).
    let two =
        stats::forgotten_favourites(&db, c, ForgottenOptions { days: 2, ..opts }).expect("two");
    assert_eq!(titles(&two), ["Song A3", "", "Comp 1"]);
    let plays_only = stats::forgotten_favourites(
        &db,
        c,
        ForgottenOptions {
            min_rating: 0,
            min_plays: 1,
            days: 20,
            limit: 10,
        },
    )
    .expect("plays only");
    // Played, and last heard before 24 November: `untitled track` (rated 5, so
    // first) and `t5`; `t3` was heard partly on 8 December, `t2` skipped today,
    // `t12` and `gone` are not in the library.
    assert_eq!(titles(&plays_only), ["", "Song C1"]);
    assert!(
        stats::forgotten_favourites(&db, c, ForgottenOptions { limit: 0, ..opts })
            .expect("none")
            .is_empty()
    );

    let added = stats::recently_added_unplayed(&db, Period::LastDays(30), c, 10).expect("added");
    // `t13` (5 Dec., rated but never played), `t9` (1 Dec.); `t6` was played,
    // `t10` and `t12` are outside the library, `t11` is old.
    assert_eq!(titles(&added), ["New 2", "New 1"]);
    let one_added =
        stats::recently_added_unplayed(&db, Period::LastDays(30), c, 1).expect("one added");
    assert_eq!(titles(&one_added), ["New 2"]);
    let all_added = stats::recently_added_unplayed(&db, Period::AllTime, c, 10).expect("all");
    assert_eq!(titles(&all_added), ["New 2", "New 1", "Old unplayed"]);
}

#[test]
fn file_databases_read_the_tags_beside_the_rows() {
    // A database file has a side connection: long periods read the tags of every
    // history key there while this connection reads the rows. The results are
    // those of the database in memory, which reads one after the other.
    let dir = temp_dir("beside");
    let file = fill_library(Db::open(&dir.join("library.db")).expect("file db"));
    let memory = library();
    let c = clock();
    for period in [
        Period::AllTime,
        Period::Year(2026),
        Period::Year(2025),
        Period::LastDays(7),
    ] {
        let both = |f: &dyn Fn(&Db) -> Result<Vec<Ranked>, String>| {
            let (a, b) = (f(&file), f(&memory));
            assert_eq!(a, b, "{period:?}");
            a.expect("ranked").len()
        };
        assert_eq!(
            stats::summary(&file, period, c),
            stats::summary(&memory, period, c),
            "{period:?}"
        );
        let mut listed = 0;
        for by in [By::Listens, By::Time] {
            listed += both(&|db| stats::top_artists(db, period, c, by, 10));
            listed += both(&|db| stats::top_albums(db, period, c, by, 10));
            listed += both(&|db| stats::top_genres(db, period, c, by, 10));
        }
        assert!(listed > 0, "{period:?}");
    }
    drop(file);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn many_tracks_take_one_pass_over_the_library() {
    // More played tracks than the statistics look up one by one: their tags come
    // from one pass over `tracks`, matched by key whatever its letter case.
    let mut db = Db::open_in_memory().expect("db");
    let base = at(2026, 1, 1, 12, 0);
    let tracks: Vec<TrackInfo> = (0..2_400)
        .map(|i| {
            let artist = format!("Artist {}", i % 40);
            track(
                &format!("{artist}\\{i}.flac"),
                &format!("Song {i}"),
                &artist,
                "",
                &format!("Album {}", i % 120),
                &format!("Genre {}", i % 6),
                200_000,
                base,
            )
        })
        .collect();
    db.upsert_tracks(&tracks, true).expect("tracks");
    // One listen each, two for artist 7's tracks; every other key in capitals.
    let mut started = base;
    for (i, t) in tracks.iter().enumerate() {
        for _ in 0..if i % 40 == 7 { 2 } else { 1 } {
            started += 600;
            let key = if i % 2 == 1 {
                t.key().to_uppercase()
            } else {
                t.key()
            };
            db.record_listen(&Listen {
                key,
                started,
                listened_ms: 200_000,
                duration_ms: 200_000,
                outcome: Outcome::Completed,
            })
            .expect("listen");
        }
    }
    let (c, all) = (clock(), Period::AllTime);
    let names = |list: &[Ranked]| list.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
    let s = stats::summary(&db, all, c).expect("summary");
    assert_eq!(
        (s.totals.listens, s.tracks, s.artists, s.albums),
        (2_460, 2_400, 40, 120)
    );
    let artists = stats::top_artists(&db, all, c, By::Listens, 2).expect("artists");
    assert_eq!(names(&artists), ["Artist 7", "Artist 0"]);
    assert_eq!((artists[0].totals.listens, artists[0].tracks), (120, 60));
    // Albums 7, 47 and 87 are artist 7's: 20 tracks, 40 listens each.
    let albums = stats::top_albums(&db, all, c, By::Listens, 3).expect("albums");
    assert_eq!(names(&albums), ["Album 47", "Album 7", "Album 87"]);
    assert!(albums
        .iter()
        .all(|a| a.artist == "Artist 7" && a.totals.listens == 40 && a.tracks == 20));
    // Artist 7's tracks (7 + 40k) fall in genres 1, 5 and 3 by turns.
    let genres = stats::top_genres(&db, all, c, By::Listens, 6).expect("genres");
    assert_eq!(
        names(&genres),
        ["Genre 1", "Genre 3", "Genre 5", "Genre 0", "Genre 2", "Genre 4"]
    );
    let counts: Vec<u64> = genres.iter().map(|g| g.totals.listens).collect();
    assert_eq!(counts, [420, 420, 420, 400, 400, 400]);
    let top = stats::top_tracks(&db, all, c, By::Listens, 5_000).expect("tracks");
    assert_eq!(top.len(), 2_400);
    assert!(top[..60]
        .iter()
        .all(|t| t.totals.listens == 2 && t.artist == "Artist 7"));
    assert!(top
        .iter()
        .all(|t| t.name.starts_with("Song ") && t.album.starts_with("Album ")));
}

// -- Speed ----------------------------------------------------------------------------

/// xorshift64 for the generated library.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The best of three runs, printed.
fn timed<T>(label: &str, worst: &mut Vec<(String, Duration)>, mut f: impl FnMut() -> T) -> T {
    let mut best = Duration::MAX;
    let mut out = None;
    for _ in 0..3 {
        let t = Instant::now();
        out = Some(f());
        best = best.min(t.elapsed());
    }
    println!("{:>8.1} ms  {label}", best.as_secs_f64() * 1000.0);
    worst.push((label.to_owned(), best));
    out.expect("ran")
}

/// Removes a folder when dropped, also when the test fails: declare it before
/// anything that keeps files in it open (locals are dropped in reverse order).
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 150,000 tracks (5,000 artists, 15,000 albums, every 50th track by two artists)
/// and 500,000 listens over five years (Zipf-like track popularity; 80 % completed,
/// 10 % partial, 10 % skipped), statistics and ratings to match. Every query must
/// take less than 100 ms in a release build:
/// `cargo test --release --test stats period_queries_at_scale -- --ignored --nocapture`
#[test]
#[ignore = "benchmark: cargo test --release --test stats period_queries_at_scale -- --ignored --nocapture"]
fn period_queries_at_scale() {
    use rusqlite::{params, Connection};
    let dir = temp_dir("scale");
    // The database is 150 MB: gone even when an assertion fails.
    let _remove = RemoveOnDrop(dir.clone());
    let path = dir.join("library.db");
    let n = 150_000usize;
    let now = at(2026, 12, 14, 12, 0);
    let c = Clock::new(now, OFFSET);
    let started = Instant::now();
    let mut keys = Vec::with_capacity(n);
    let mut durations = Vec::with_capacity(n);
    {
        let mut db = Db::open(&path).expect("open");
        let mut batch = Vec::with_capacity(500);
        for i in 0..n {
            let (artist, album) = (i / 30, i / 10);
            let artist_tag = if i % 50 == 0 {
                format!("Artist {artist}; Artist {}", (artist + 7) % 5_000)
            } else {
                format!("Artist {artist}")
            };
            let t = TrackInfo {
                path: format!(
                    r"C:\Music\Artist {artist}\Album {album}\{:02} Title of track {i}.flac",
                    i % 10 + 1
                ),
                title: format!("Title of track {i}"),
                artist: artist_tag,
                album: format!("Album {album}"),
                genre: ["Rock", "Pop", "Jazz", "Folk; Pop"][artist % 4].into(),
                date: "2001".into(),
                duration_ms: 150_000 + (i as u64 % 7) * 30_000,
                size: 30_000_000,
                mtime: 1,
                added: now - 5 * 365 * 86_400 + (i as i64) * 1_000,
                codec: "FLAC".into(),
                ..TrackInfo::default()
            };
            keys.push(t.key());
            durations.push(t.duration_ms);
            batch.push(t);
            if batch.len() == 500 {
                db.upsert_tracks(&batch, true).expect("upsert");
                batch.clear();
            }
        }
    }
    // The history straight into the tables (recording 500,000 listens one by one
    // would take minutes).
    let listens = 500_000u64;
    let mut gen = Gen(0x9E37_79B9_7F4A_7C15);
    let mut cumulative = Vec::with_capacity(n);
    let mut sum = 0.0;
    for k in 0..n {
        sum += 1.0 / ((k + 1) as f64).powf(0.8);
        cumulative.push(sum);
    }
    let mut perm: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        perm.swap(i, gen.below(i as u64 + 1) as usize);
    }
    let t0 = now - 5 * 365 * 86_400;
    let mut starts: Vec<i64> = (0..listens)
        .map(|_| t0 + gen.below((now - t0) as u64) as i64)
        .collect();
    starts.sort_unstable();
    {
        let conn = Connection::open(&path).expect("raw connection");
        let tx = conn.unchecked_transaction().expect("tx");
        // (kid, completed, skipped, first, last completed, last skipped)
        type KeyRun = (i64, u32, u32, i64, i64, i64);
        let mut per_key: Vec<Option<KeyRun>> = vec![None; n];
        let mut next_kid = 0i64;
        {
            let mut add_key = tx
                .prepare("INSERT INTO play_keys(id, key) VALUES (?1, ?2)")
                .expect("prepare");
            let mut add = tx
                .prepare("INSERT OR IGNORE INTO plays VALUES (?1, ?2, ?3, ?4, ?5)")
                .expect("prepare");
            for &st in &starts {
                // The same track in the same second is one listen: draw another.
                loop {
                    let r = gen.unit() * sum;
                    let k = perm[cumulative.partition_point(|&x| x < r).min(n - 1)];
                    let entry = per_key[k].get_or_insert_with(|| {
                        next_kid += 1;
                        add_key.execute(params![next_kid, keys[k]]).expect("key");
                        (next_kid, 0, 0, st, 0, 0)
                    });
                    let duration = durations[k];
                    let roll = gen.below(10);
                    let (outcome, listened) = match roll {
                        0 => (Outcome::Skipped, 2_000 + gen.below(30_000)),
                        1 => (Outcome::Partial, 2_000 + gen.below(duration / 2 - 2_000)),
                        _ => (Outcome::Completed, duration),
                    };
                    let added = add
                        .execute(params![
                            st,
                            entry.0,
                            listened as i64,
                            duration as i64,
                            outcome.code()
                        ])
                        .expect("listen");
                    if added == 0 {
                        continue;
                    }
                    match outcome {
                        Outcome::Completed => {
                            entry.1 += 1;
                            entry.4 = st;
                        }
                        Outcome::Skipped => {
                            entry.2 += 1;
                            entry.5 = st;
                        }
                        Outcome::Partial => {}
                    }
                    break;
                }
            }
            let mut stats = tx
                .prepare(
                    "INSERT INTO stats(key, play_count, first_played, last_played, rating,
                       skip_count, last_skipped) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .expect("prepare");
            for (k, entry) in per_key.iter().enumerate() {
                let Some((_, plays, skips, first, last, last_skip)) = *entry else {
                    continue;
                };
                let rating = if k % 20 == 0 { (k % 5 + 1) as i64 } else { 0 };
                stats
                    .execute(params![
                        keys[k],
                        plays,
                        (plays > 0).then_some(first),
                        (plays > 0).then_some(last),
                        (rating > 0).then_some(rating),
                        skips,
                        (skips > 0).then_some(last_skip)
                    ])
                    .expect("stats");
            }
        }
        tx.commit().expect("commit");
        let played = per_key.iter().filter(|e| e.is_some()).count();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .expect("checkpoint");
        println!(
            "generated {n} tracks, {listens} listens over {played} tracks in {:.1} s; file {:.0} MB",
            started.elapsed().as_secs_f64(),
            std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) as f64 / 1e6
        );
    }

    let db = Db::open(&path).expect("reopen");
    assert_eq!(db.history_len(), Ok(listens));
    let mut results: Vec<(String, Duration)> = Vec::new();
    let year = Period::Year(2026);
    let month = Period::LastDays(30);
    let all = Period::AllTime;
    let s = timed("summary, all time", &mut results, || {
        stats::summary(&db, all, c).expect("summary")
    });
    assert_eq!(s.totals.listens + s.totals.skips, listens);
    timed("summary, last 30 days", &mut results, || {
        stats::summary(&db, month, c).expect("summary")
    });
    timed("summary, 2026", &mut results, || {
        stats::summary(&db, year, c).expect("summary")
    });
    let top = timed("top artists, all time, by listens", &mut results, || {
        stats::top_artists(&db, all, c, By::Listens, 50).expect("artists")
    });
    assert_eq!(top.len(), 50);
    timed("top artists, all time, by time", &mut results, || {
        stats::top_artists(&db, all, c, By::Time, 50).expect("artists")
    });
    timed("top artists, last 30 days", &mut results, || {
        stats::top_artists(&db, month, c, By::Listens, 50).expect("artists")
    });
    timed("top albums, all time", &mut results, || {
        stats::top_albums(&db, all, c, By::Listens, 50).expect("albums")
    });
    let genres = timed("top genres, all time", &mut results, || {
        stats::top_genres(&db, all, c, By::Listens, 50).expect("genres")
    });
    assert_eq!(genres.len(), 4);
    timed("top tracks, all time", &mut results, || {
        stats::top_tracks(&db, all, c, By::Listens, 50).expect("tracks")
    });
    timed("most skipped, all time", &mut results, || {
        stats::most_skipped(&db, all, c, 50).expect("skipped")
    });
    timed("per day, all time", &mut results, || {
        stats::per_day(&db, all, c).expect("days")
    });
    timed("per month, all time", &mut results, || {
        stats::per_month(&db, all, c).expect("months")
    });
    timed("per hour, all time", &mut results, || {
        stats::per_hour(&db, all, c).expect("hours")
    });
    timed("per weekday, all time", &mut results, || {
        stats::per_weekday(&db, all, c).expect("weekdays")
    });
    let forgotten = timed("forgotten favourites", &mut results, || {
        stats::forgotten_favourites(&db, c, ForgottenOptions::default()).expect("forgotten")
    });
    assert!(!forgotten.is_empty());
    timed(
        "recently added, never played, 30 days",
        &mut results,
        || stats::recently_added_unplayed(&db, month, c, 50).expect("added"),
    );
    timed(
        "recently added, never played, all time",
        &mut results,
        || stats::recently_added_unplayed(&db, all, c, 50).expect("added"),
    );
    let skips = timed("skip counts of 150,000 keys", &mut results, || {
        db.skip_stats(&keys).expect("skips")
    });
    assert!(!skips.is_empty());
    timed("trim history (nothing to trim)", &mut results, || {
        db.trim_history(HISTORY_MAX).expect("trim")
    });
    let t = Instant::now();
    for i in 0..100 {
        db.record_listen(&Listen {
            key: keys[i * 1_000].clone(),
            started: now + i as i64,
            listened_ms: 30_000,
            duration_ms: 200_000,
            outcome: Outcome::Skipped,
        })
        .expect("listen");
    }
    println!(
        "{:>8.3} ms  record one listen (mean of 100)",
        t.elapsed().as_secs_f64() * 10.0
    );
    // 100 over the limit now: the oldest go, with the keys left without listens.
    let t = Instant::now();
    assert_eq!(db.trim_history(HISTORY_MAX), Ok(100));
    println!(
        "{:>8.1} ms  trim history (100 over)",
        t.elapsed().as_secs_f64() * 1e3
    );
    assert_eq!(db.history_len(), Ok(HISTORY_MAX as u64));
    drop(db);
    if cfg!(not(debug_assertions)) {
        for (label, took) in &results {
            assert!(
                *took < Duration::from_millis(100),
                "{label}: {took:?} (target: under 100 ms)"
            );
        }
    }
}
