//! The library in backups (Faz 37): a consistent copy of the database while it
//! is in use ([`snapshot_file`], SQLite's `VACUUM INTO`), a restored copy
//! brought to this version ([`prepare_restored`]), and the merge of another
//! library's per-track user data into this one ([`Db::merge_user_data`],
//! Restore › Ratings and statistics only).
//!
//! The merge matches tracks the way the library compares paths: ASCII
//! case-insensitive, `/` and `\` alike, the subsong as a number. A backup key
//! matches a track of this library, or a key this library keeps statistics for
//! (files played outside the library). For each match:
//! * the rating is the backup's, when it has one;
//! * play and skip counts are the larger of the two (the same listens are
//!   often in both, so adding them would count them twice);
//! * first played is the earlier, last played and last skipped the later;
//! * the backup's listens join the listening history (one already there, same
//!   track and start, is kept);
//! * a lyrics offset is taken where this library has none;
//! * the date the track was added is the earlier.

use super::{
    any_case_key, normalize_path, register_functions, table_exists, user_version, Db, OrDbErr,
    BUSY_TIMEOUT, SCHEMA_VERSION,
};
use rusqlite::{params, Connection, OpenFlags, Transaction, TransactionBehavior};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// What [`Db::merge_user_data`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// Tracks of this library that took data from the backup.
    pub matched: usize,
    /// Tracks with user data in the backup (statistics, listens, offsets or
    /// added dates).
    pub in_backup: usize,
}

/// One `stats` row of the backup.
struct StatRow {
    key: String,
    play_count: i64,
    first_played: i64,
    last_played: i64,
    rating: i64,
    skip_count: i64,
    last_skipped: i64,
}

/// One listen of the backup: key, started, listened, duration, outcome.
type ListenRow = (String, i64, i64, i64, i64);

/// `key` (`path#subsong`) as the library compares keys.
fn match_key(key: &str) -> Option<String> {
    let (path, subsong) = key.rsplit_once('#')?;
    any_case_key(&format!("{}#{subsong}", normalize_path(path)))
}

fn open_plain(path: &Path, flags: OpenFlags) -> Result<Connection, String> {
    let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX).db()?;
    conn.busy_timeout(BUSY_TIMEOUT).db()?;
    // Indexes on `lfold(…)` are rebuilt by VACUUM.
    register_functions(&conn).db()?;
    Ok(conn)
}

/// Writes a consistent copy of the library database `db` to `dest` (which
/// must not exist) while other connections go on reading and writing it, and
/// makes the copy ready for an archive: the lyrics cache (a cache) is
/// emptied, the file compacted, without a write-ahead log. Returns the copy's
/// schema version.
pub fn snapshot_file(db: &Path, dest: &Path) -> Result<i32, String> {
    let into = dest
        .to_str()
        .ok_or_else(|| "the path is not valid Unicode".to_string())?;
    {
        let src = open_plain(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        src.execute("VACUUM INTO ?1", [into]).db()?;
    }
    let copy = open_plain(dest, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    if table_exists(&copy, "lyrics_cache").db()? {
        copy.execute("DELETE FROM lyrics_cache", []).db()?;
    }
    copy.execute_batch("VACUUM;").db()?;
    let _: String = copy
        .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
        .db()?;
    user_version(&copy).db()
}

/// The schema version of the database file at `path` (only read).
pub fn file_schema_version(path: &Path) -> Result<i32, String> {
    let conn = open_plain(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    user_version(&conn).db()
}

/// Brings the restored library database at `path` to [`SCHEMA_VERSION`] with
/// the usual migrations and closes it again as one file. Returns the version
/// it had; a newer one than this Lorem knows is refused before anything is
/// written.
pub fn prepare_restored(path: &Path) -> Result<i32, String> {
    let before = file_schema_version(path)?;
    if before > SCHEMA_VERSION {
        return Err(format!("unsupported library database version {before}"));
    }
    drop(Db::open(path)?);
    let conn = open_plain(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let _: String = conn
        .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
        .db()?;
    Ok(before)
}

/// Every `(key, value)` row of `sql`.
fn rows_of<T>(
    conn: &Connection,
    sql: &str,
    f: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let mut stmt = conn.prepare(sql).db()?;
    let rows = stmt.query_map([], f).db()?;
    rows.collect::<rusqlite::Result<Vec<T>>>().db()
}

fn int(r: &rusqlite::Row<'_>, i: usize) -> rusqlite::Result<i64> {
    Ok(r.get::<_, Option<i64>>(i)?.unwrap_or(0))
}

fn key_of(r: &rusqlite::Row<'_>) -> rusqlite::Result<String> {
    Ok(format!("{}#{}", r.get::<_, String>(0)?, int(r, 1)?))
}

impl Db {
    /// Merges the ratings, statistics, listening history, lyrics offsets and
    /// added dates of the library database at `other` (schema 1 to
    /// [`SCHEMA_VERSION`], only read) into this one; see the module notes.
    pub fn merge_user_data(&self, other: &Path) -> Result<MergeReport, String> {
        let src = open_plain(other, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version = user_version(&src).db()?;
        if version > SCHEMA_VERSION {
            return Err(format!("unsupported library database version {version}"));
        }
        if version < 1 || !table_exists(&src, "stats").db()? {
            return Err("not a library database".to_string());
        }
        let history = version >= 4;
        let stats = rows_of(
            &src,
            if history {
                "SELECT key, play_count, first_played, last_played, rating, skip_count, \
                 last_skipped FROM stats"
            } else {
                "SELECT key, play_count, first_played, last_played, rating, 0, 0 FROM stats"
            },
            |r| {
                Ok(StatRow {
                    key: r.get(0)?,
                    play_count: int(r, 1)?.max(0),
                    first_played: int(r, 2)?,
                    last_played: int(r, 3)?,
                    rating: int(r, 4)?.clamp(0, 5),
                    skip_count: int(r, 5)?.max(0),
                    last_skipped: int(r, 6)?,
                })
            },
        )?;
        let listens: Vec<ListenRow> = if history {
            rows_of(
                &src,
                "SELECT k.key, p.started, p.listened_ms, p.duration_ms, p.outcome \
                 FROM plays p JOIN play_keys k ON k.id = p.kid",
                |r| Ok((r.get(0)?, r.get(1)?, int(r, 2)?, int(r, 3)?, int(r, 4)?)),
            )?
        } else {
            Vec::new()
        };
        let offsets: Vec<(String, i64)> = rows_of(
            &src,
            "SELECT key, offset_ms FROM lyrics_offsets WHERE offset_ms <> 0",
            |r| Ok((r.get(0)?, int(r, 1)?)),
        )?;
        let added: Vec<(String, i64)> = rows_of(
            &src,
            "SELECT path, subsong, added FROM tracks WHERE added > 0",
            |r| Ok((key_of(r)?, int(r, 2)?)),
        )?;
        drop(src);

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        // This library's keys as stored, by the key they match on: a track's
        // spelling first, then statistics keys of files outside the library.
        let mut tracks: HashMap<String, String> = HashMap::new();
        for key in rows_of(&tx, "SELECT path, subsong FROM tracks", key_of)? {
            if let Some(m) = match_key(&key) {
                tracks.entry(m).or_insert(key);
            }
        }
        let mut here = tracks.clone();
        for key in rows_of(&tx, "SELECT key FROM stats", |r| r.get::<_, String>(0))? {
            if let Some(m) = match_key(&key) {
                here.entry(m).or_insert(key);
            }
        }
        let find = |key: &str| match_key(key).and_then(|m| here.get(&m).cloned());
        let mut in_backup: HashSet<String> = HashSet::new();
        let mut note = |key: &str| {
            if let Some(m) = match_key(key) {
                in_backup.insert(m);
            }
        };
        let mut matched: HashSet<String> = HashSet::new();
        {
            let mut merge = tx
                .prepare(
                    "INSERT INTO stats(key, play_count, first_played, last_played, rating, \
                       skip_count, last_skipped)
                     VALUES (?1, ?2, NULLIF(?3, 0), NULLIF(?4, 0), NULLIF(?5, 0), ?6, NULLIF(?7, 0))
                     ON CONFLICT(key) DO UPDATE SET
                       play_count = MAX(COALESCE(play_count, 0), excluded.play_count),
                       first_played = CASE
                         WHEN COALESCE(first_played, 0) = 0 THEN excluded.first_played
                         WHEN excluded.first_played IS NULL THEN first_played
                         ELSE MIN(first_played, excluded.first_played) END,
                       last_played = NULLIF(MAX(COALESCE(last_played, 0),
                         COALESCE(excluded.last_played, 0)), 0),
                       rating = COALESCE(excluded.rating, rating),
                       skip_count = MAX(skip_count, excluded.skip_count),
                       last_skipped = NULLIF(MAX(COALESCE(last_skipped, 0),
                         COALESCE(excluded.last_skipped, 0)), 0)",
                )
                .db()?;
            for s in &stats {
                note(&s.key);
                let Some(key) = find(&s.key) else {
                    continue;
                };
                merge
                    .execute(params![
                        key,
                        s.play_count,
                        s.first_played,
                        s.last_played,
                        s.rating,
                        s.skip_count,
                        s.last_skipped,
                    ])
                    .db()?;
                matched.insert(key);
            }
            // A key with listens has a statistics row (`Db::record_listen`).
            let mut stat_row = tx
                .prepare(
                    "INSERT INTO stats(key, play_count) VALUES (?1, 0) ON CONFLICT(key) DO NOTHING",
                )
                .db()?;
            let mut key_row = tx
                .prepare("INSERT INTO play_keys(key) VALUES (?1) ON CONFLICT(key) DO NOTHING")
                .db()?;
            let mut listen = tx
                .prepare(
                    "INSERT OR IGNORE INTO plays(started, kid, listened_ms, duration_ms, outcome)
                     VALUES (?1, (SELECT id FROM play_keys WHERE key = ?2), ?3, ?4, ?5)",
                )
                .db()?;
            let mut known: HashSet<String> = HashSet::new();
            for (k, started, listened, duration, outcome) in &listens {
                note(k);
                let Some(key) = find(k) else {
                    continue;
                };
                if known.insert(key.clone()) {
                    stat_row.execute([&key]).db()?;
                    key_row.execute([&key]).db()?;
                }
                listen
                    .execute(params![started, key, listened, duration, outcome])
                    .db()?;
                matched.insert(key);
            }
            let mut offset = tx
                .prepare(
                    "INSERT INTO lyrics_offsets(key, offset_ms) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET offset_ms = excluded.offset_ms
                     WHERE COALESCE(offset_ms, 0) = 0",
                )
                .db()?;
            for (k, ms) in &offsets {
                note(k);
                if let Some(key) = find(k) {
                    offset.execute(params![key, ms]).db()?;
                    matched.insert(key);
                }
            }
            let mut date = tx
                .prepare(
                    "UPDATE tracks SET added = ?3
                     WHERE path = ?1 AND subsong = ?2 AND (COALESCE(added, 0) = 0 OR added > ?3)",
                )
                .db()?;
            for (k, when) in &added {
                note(k);
                // Only tracks have an added date.
                let Some(key) = match_key(k).and_then(|m| tracks.get(&m).cloned()) else {
                    continue;
                };
                let Some((path, subsong)) = key.rsplit_once('#') else {
                    continue;
                };
                let subsong = subsong.parse::<i64>().unwrap_or(0);
                date.execute(params![path, subsong, when]).db()?;
                matched.insert(key);
            }
        }
        tx.commit().db()?;
        Ok(MergeReport {
            matched: matched.len(),
            in_backup: in_backup.len(),
        })
    }

    /// The stored rating of `key`, for tests and checks (0 = none).
    #[cfg(test)]
    fn rating_of(&self, key: &str) -> i64 {
        use rusqlite::OptionalExtension;
        self.conn
            .query_row("SELECT rating FROM stats WHERE key = ?1", [key], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .optional()
            .ok()
            .flatten()
            .flatten()
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Listen, Outcome};
    use super::*;
    use crate::library::track::TrackInfo;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lorem-dbbackup-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn track(path: &str, added: i64) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: format!("T {path}"),
            artist: "Artist".into(),
            size: 1000,
            mtime: 1_700_000_000,
            added,
            ..TrackInfo::default()
        }
    }

    fn count(db: &Db, sql: &str) -> i64 {
        db.conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn stats_row(db: &Db, key: &str) -> (i64, i64, i64, i64, i64, i64) {
        db.conn
            .query_row(
                "SELECT COALESCE(play_count, 0), COALESCE(first_played, 0), \
                 COALESCE(last_played, 0), COALESCE(rating, 0), skip_count, \
                 COALESCE(last_skipped, 0) FROM stats WHERE key = ?1",
                [key],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap()
    }

    /// A copy taken while another connection writes is one consistent state:
    /// each write adds a track and its statistics in one transaction, so the
    /// copy has as many of one as of the other, passes the integrity check,
    /// keeps the schema version and has no lyrics cache or log file.
    #[test]
    fn a_snapshot_is_consistent_while_the_library_is_written() {
        let dir = temp_dir("snap");
        let path = dir.join("library.db");
        {
            let mut db = Db::open(&path).unwrap();
            db.upsert_tracks(&[track("C:\\M\\seed.flac", 10)], true)
                .unwrap();
            db.set_rating("C:\\M\\seed.flac#0", 4).unwrap();
            db.put_lyrics(
                "C:\\M\\seed.flac#0",
                &crate::lyrics::CachedLyrics::default(),
            )
            .unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let writer = {
            let (path, stop) = (path.clone(), Arc::clone(&stop));
            std::thread::spawn(move || {
                let mut db = Db::open(&path).unwrap();
                let mut n = 0u32;
                while !stop.load(Ordering::Acquire) && n < 5000 {
                    let p = format!("C:\\M\\w{n}.flac");
                    let tx = db.conn.transaction().unwrap();
                    tx.execute(
                        "INSERT INTO tracks(path, subsong, added, in_library) VALUES (?1, 0, 1, 1)",
                        [&p],
                    )
                    .unwrap();
                    tx.execute(
                        "INSERT INTO stats(key, play_count) VALUES (?1, 1)",
                        [format!("{p}#0")],
                    )
                    .unwrap();
                    tx.commit().unwrap();
                    n += 1;
                }
                n
            })
        };
        // Let the writer get going, then copy in the middle of its work.
        while count(&Db::open(&path).unwrap(), "SELECT COUNT(*) FROM tracks") < 50 {
            std::thread::yield_now();
        }
        let copies: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("copy{i}.db"))).collect();
        for c in &copies {
            assert_eq!(snapshot_file(&path, c).unwrap(), SCHEMA_VERSION);
        }
        stop.store(true, Ordering::Release);
        let written = writer.join().unwrap();
        assert!(written > 0);
        for c in &copies {
            assert!(!c.with_extension("db-wal").exists());
            let db = Db::open(c).unwrap();
            let ok: String = db
                .conn
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ok, "ok");
            let tracks = count(&db, "SELECT COUNT(*) FROM tracks");
            let stats = count(&db, "SELECT COUNT(*) FROM stats");
            assert_eq!(tracks, stats, "a half-written state");
            assert!(tracks >= 51);
            assert_eq!(count(&db, "SELECT COUNT(*) FROM lyrics_cache"), 0);
            assert_eq!(db.rating_of("C:\\M\\seed.flac#0"), 4);
        }
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn newer_databases_are_not_prepared() {
        let dir = temp_dir("newer");
        let path = dir.join("library.db");
        drop(Db::open(&path).unwrap());
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))
            .unwrap();
        assert!(prepare_restored(&path).unwrap_err().contains("version"));
        assert_eq!(file_schema_version(&path).unwrap(), SCHEMA_VERSION + 1);
        let mut here = Db::open(&dir.join("here.db")).unwrap();
        here.upsert_tracks(&[track("C:\\a.flac", 5)], true).unwrap();
        assert!(here.merge_user_data(&path).is_err());
        drop(std::fs::remove_dir_all(&dir));
    }

    /// An old (version 3) library is migrated: its statistics stay and the
    /// columns of version 4 appear.
    #[test]
    fn older_databases_are_migrated() {
        let dir = temp_dir("older");
        let path = dir.join("library.db");
        {
            let conn = Connection::open(&path).unwrap();
            register_functions(&conn).unwrap();
            let mut conn = conn;
            super::super::migrate(&mut conn, true).unwrap();
            // Back to version 3: no history, no skip columns.
            conn.execute_batch(
                "DROP TABLE plays; DROP TABLE play_keys; DROP TRIGGER IF EXISTS stats_key_au;
                 ALTER TABLE stats DROP COLUMN skip_count; ALTER TABLE stats DROP COLUMN last_skipped;
                 INSERT INTO stats(key, play_count, rating) VALUES ('C:\\x.mp3#0', 7, 3);
                 PRAGMA user_version = 3;",
            )
            .unwrap();
        }
        assert_eq!(prepare_restored(&path).unwrap(), 3);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(stats_row(&db, "C:\\x.mp3#0"), (7, 0, 0, 3, 0, 0));
        drop(db);
        drop(std::fs::remove_dir_all(&dir));
    }

    /// Ratings and statistics only: matched by path whatever its case or
    /// separators; ratings from the backup, counts the larger, dates the
    /// earlier / later, listens joined, offsets where none, added the earlier.
    #[test]
    fn user_data_merges_by_path() {
        let dir = temp_dir("merge");
        let backup = dir.join("backup.db");
        {
            let mut b = Db::open(&backup).unwrap();
            b.upsert_tracks(
                &[
                    track("C:\\Music\\One.flac", 100),
                    track("C:\\Music\\Two.flac", 900),
                    track("D:\\Elsewhere\\Gone.flac", 50),
                ],
                true,
            )
            .unwrap();
            b.set_rating("C:\\Music\\One.flac#0", 5).unwrap();
            b.record_play("C:\\Music\\One.flac#0", 1000).unwrap();
            b.record_play("C:\\Music\\One.flac#0", 3000).unwrap();
            b.record_play("C:\\Music\\One.flac#0", 3500).unwrap();
            b.record_listen(&Listen {
                key: "C:\\Music\\One.flac#0".into(),
                started: 3000,
                listened_ms: 200_000,
                duration_ms: 200_000,
                outcome: Outcome::Completed,
            })
            .unwrap();
            b.record_listen(&Listen {
                key: "C:\\Music\\Two.flac#0".into(),
                started: 4000,
                listened_ms: 5_000,
                duration_ms: 200_000,
                outcome: Outcome::Skipped,
            })
            .unwrap();
            b.set_rating("D:\\Elsewhere\\Gone.flac#0", 2).unwrap();
            b.set_lyrics_offset("C:\\Music\\Two.flac#0", 250).unwrap();
            // Played outside the library, in both.
            b.record_play("E:\\loose.mp3#0", 2000).unwrap();
        }
        let mut here = Db::open(&dir.join("here.db")).unwrap();
        here.upsert_tracks(
            &[
                // Another case and separators: the same files.
                track("c:/music/ONE.flac", 500),
                track("C:\\MUSIC\\two.FLAC", 800),
                track("C:\\Music\\Three.flac", 10),
            ],
            true,
        )
        .unwrap();
        here.record_play("c:/music/ONE.flac#0", 2000).unwrap();
        here.record_play("c:/music/ONE.flac#0", 5000).unwrap();
        here.set_rating("C:\\Music\\Three.flac#0", 1).unwrap();
        here.set_lyrics_offset("C:\\MUSIC\\two.FLAC#0", -100)
            .unwrap();
        here.record_play("E:\\LOOSE.mp3#0", 6000).unwrap();
        here.record_listen(&Listen {
            key: "c:/music/ONE.flac#0".into(),
            started: 3000,
            listened_ms: 1,
            duration_ms: 200_000,
            outcome: Outcome::Partial,
        })
        .unwrap();

        let report = here.merge_user_data(&backup).unwrap();
        // One, Two, loose matched; Gone is not in this library.
        assert_eq!(
            report,
            MergeReport {
                matched: 3,
                in_backup: 4
            }
        );
        // One: rating 5 from the backup, 3 plays (more than 2), first played
        // 1000 (earlier), last played 5000 (later).
        assert_eq!(
            stats_row(&here, "c:/music/ONE.flac#0"),
            (3, 1000, 5000, 5, 0, 0)
        );
        // Two: a skip and its date from the backup; no rating anywhere.
        let two = stats_row(&here, "C:\\MUSIC\\two.FLAC#0");
        assert_eq!((two.0, two.3, two.4), (0, 0, 1));
        assert!(two.5 > 0);
        // Three keeps its own rating; loose keeps the later play.
        assert_eq!(here.rating_of("C:\\Music\\Three.flac#0"), 1);
        assert_eq!(stats_row(&here, "E:\\LOOSE.mp3#0").0, 1);
        assert_eq!(stats_row(&here, "E:\\LOOSE.mp3#0").2, 6000);
        // The listen already here (same track and start) stays; Two's joins.
        assert_eq!(count(&here, "SELECT COUNT(*) FROM plays"), 2);
        assert_eq!(
            count(&here, "SELECT outcome FROM plays WHERE started = 3000"),
            Outcome::Partial.code()
        );
        // The offset here stays; added dates: the earlier one.
        assert_eq!(here.lyrics_offset("C:\\MUSIC\\two.FLAC#0").unwrap(), -100);
        assert_eq!(
            count(
                &here,
                "SELECT added FROM tracks WHERE path = 'c:/music/ONE.flac'"
            ),
            100
        );
        assert_eq!(
            count(
                &here,
                "SELECT added FROM tracks WHERE path = 'C:\\MUSIC\\two.FLAC'"
            ),
            800
        );
        assert!(!here
            .stats_for(&["D:\\Elsewhere\\Gone.flac#0".to_string()])
            .unwrap()
            .contains_key("D:\\Elsewhere\\Gone.flac#0"));
        // Merging again changes nothing more.
        let again = here.merge_user_data(&backup).unwrap();
        assert_eq!(again.matched, 3);
        assert_eq!(
            stats_row(&here, "c:/music/ONE.flac#0"),
            (3, 1000, 5000, 5, 0, 0)
        );
        assert_eq!(count(&here, "SELECT COUNT(*) FROM plays"), 2);
        drop(here);
        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn other_files_are_not_merged() {
        let dir = temp_dir("junk");
        let junk = dir.join("junk.db");
        Connection::open(&junk)
            .unwrap()
            .execute_batch("CREATE TABLE x(a); PRAGMA user_version = 2;")
            .unwrap();
        let here = Db::open(&dir.join("here.db")).unwrap();
        assert!(here.merge_user_data(&junk).is_err());
        std::fs::write(dir.join("text.db"), b"not a database at all").unwrap();
        assert!(here.merge_user_data(&dir.join("text.db")).is_err());
        assert!(here.merge_user_data(&dir.join("missing.db")).is_err());
        drop(here);
        drop(std::fs::remove_dir_all(&dir));
    }
}
