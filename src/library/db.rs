//! Library database (README §10.1).
//!
//! SQLite in WAL mode with the §10.1 schema. `PRAGMA user_version` holds the schema
//! version and [`Db::open`] applies the missing migrations in order.
//!
//! * `tracks_fts` (FTS5, external content) indexes [`query::fold`]-ed title, artist,
//!   album artist, album and genre. Triggers keep it in sync through `lfold()`, which
//!   every connection registers together with `lfilename()` (see [`query`]) and
//!   `lkey()` (the library tree's grouping key), so the database must only be written
//!   through a [`Db`].
//! * `track_values` holds one row per value of artist, album artist, genre and
//!   composer (tags join several values with `; `).
//! * `tags_version` is the [`TAGS_VERSION`] of the tag reading that wrote a row: the
//!   scanner reads a file again when its row is older, even if the file did not
//!   change, so fields added later (composer, version 5) fill in by themselves.
//! * `stats` is keyed by `path#subsong` ([`TrackInfo::key`]) and is independent of
//!   `tracks`: rescans, missing files and purges never touch it; renames move it.
//! * `missing` is the Unix time a file was found missing (0 = present), so that
//!   [`Db::purge_missing`] can drop rows after 30 days.
//! * `plays` and `play_keys` are the listening history, keyed like `stats` and
//!   moved with it (see `db/history.rs` and [`Db::record_listen`]).
//! * Paths are Windows paths with `\` separators, compared ASCII-case-insensitively
//!   (`COLLATE NOCASE`); folder prefixes match on component boundaries.
//!
//! Threading: a [`Db`] is `Send` but not `Sync`; give each thread its own connection
//! (for example a scanner that writes and a reader for searches). WAL lets readers run
//! during a write and the busy timeout queues concurrent writers.

use super::query::{self, Compiled, SqlValue};
use super::track::TrackInfo;
use super::tree::{Entry, Pick, View};
use crate::radio::browser::Station;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{
    params, params_from_iter, Connection, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub mod backup;
mod external;
mod history;
mod scrobble_queue;
pub use history::{Listen, Outcome, SkipStats, HISTORY_MAX};
pub use scrobble_queue::QueuedScrobble;

/// Schema version stored in `PRAGMA user_version`.
pub const SCHEMA_VERSION: i32 = 6;

/// What a row's tag reading covers (`tracks.tags_version`): rows written with an
/// older value are read again by the next scan (see [`RowState::stale_tags`]).
/// 1: composer (schema version 5); rows from before have 0.
/// 2: tempo and musical key (schema version 6, Faz 44).
pub const TAGS_VERSION: i64 = 2;

/// How long a statement waits for another connection's write transaction.
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// Ids per `IN (…)` list in [`Db::tracks_by_ids`].
const ID_CHUNK: usize = 500;
/// From this many keys on, [`Db::stats_for`] reads the statistics table in one pass
/// instead of one or two queries per key (most tracks have no statistics).
const STATS_BULK: usize = 2_000;
const DAY: i64 = 86_400;

/// One migration step: upgrades the schema by one version inside the transaction.
/// The flag says whether FTS5 is available.
type Migration = fn(&Transaction<'_>, bool) -> rusqlite::Result<()>;

/// `MIGRATIONS[n]` upgrades version `n` to `n + 1`. Append new steps; never change a
/// shipped one.
const MIGRATIONS: &[Migration] = &[
    migrate_v1, migrate_v2, migrate_v3, migrate_v4, migrate_v5, migrate_v6,
];

const _: () = assert!(MIGRATIONS.len() == SCHEMA_VERSION as usize);

/// README §10.1 (version 3 drops `tracks_path` again, see [`migrate_v3`]), plus:
/// * `tracks_library`: the library tracks in the default order ([`LIBRARY_ORDER`]), used
///   only as [`search_sql`] decides (150,000 tracks in order: ~20 ms instead of ~110 ms);
/// * `track_values_track`: replacing a track's values would scan the table without it;
/// * `track_values_value`: exact multi-value matches (`artist IS …`, `genre IS …`) look
///   values up instead of folding every row;
/// * a trigger dropping the values of deleted rows.
const SCHEMA_V1: &str = "
CREATE TABLE tracks(
  id INTEGER PRIMARY KEY, path TEXT NOT NULL COLLATE NOCASE, subsong INTEGER NOT NULL DEFAULT 0,
  size INTEGER, mtime INTEGER, added INTEGER, duration_ms INTEGER,
  codec TEXT, bitrate INTEGER, samplerate INTEGER, channels INTEGER, bits INTEGER, lossless INTEGER,
  title TEXT, artist TEXT, album_artist TEXT, album TEXT, date TEXT, year INTEGER, genre TEXT,
  track_no INTEGER, track_total INTEGER, disc_no INTEGER, disc_total INTEGER, comment TEXT,
  rg_track_gain REAL, rg_track_peak REAL, rg_album_gain REAL, rg_album_peak REAL,
  has_art INTEGER, has_lyrics INTEGER, in_library INTEGER NOT NULL DEFAULT 0, missing INTEGER NOT NULL DEFAULT 0,
  UNIQUE(path, subsong));
CREATE TABLE track_values(track_id INTEGER, field TEXT, value TEXT);
CREATE TABLE stats(key TEXT PRIMARY KEY, play_count INTEGER, first_played INTEGER, last_played INTEGER, rating INTEGER);
CREATE TABLE folders(id INTEGER PRIMARY KEY, path TEXT UNIQUE, watch INTEGER);
CREATE TABLE lyrics_cache(key TEXT PRIMARY KEY, source TEXT, synced TEXT, plain TEXT, instrumental INTEGER, not_found INTEGER, fetched_at INTEGER);
CREATE TABLE lyrics_offsets(key TEXT PRIMARY KEY, offset_ms INTEGER);
CREATE TABLE radio_favorites(uuid TEXT PRIMARY KEY, name TEXT, url TEXT, codec TEXT, bitrate INTEGER, countrycode TEXT, tags TEXT, added INTEGER);
CREATE TABLE radio_recent(uuid TEXT PRIMARY KEY, name TEXT, url TEXT, played_at INTEGER);
CREATE TABLE scrobble_queue(id INTEGER PRIMARY KEY, service TEXT, payload TEXT, created INTEGER, attempts INTEGER);
CREATE INDEX tracks_album ON tracks(album_artist, album, disc_no, track_no);
CREATE INDEX tracks_genre ON tracks(genre);
CREATE INDEX tracks_year ON tracks(year);
CREATE INDEX tracks_path ON tracks(path);
CREATE INDEX tracks_library ON tracks(COALESCE(NULLIF(album_artist, ''), artist) COLLATE NOCASE,
  album COLLATE NOCASE, disc_no, track_no, path, subsong, in_library, missing)
  WHERE in_library = 1 AND missing = 0;
CREATE INDEX track_values_track ON track_values(track_id);
CREATE INDEX track_values_value ON track_values(field, lfold(value));
CREATE TRIGGER tracks_values_ad AFTER DELETE ON tracks BEGIN
  DELETE FROM track_values WHERE track_id = old.id;
END;
";

/// The folded full-text index. A delete must repeat the indexed values exactly, which
/// `lfold()` (deterministic) guarantees.
const FTS_V1: &str = "
CREATE VIRTUAL TABLE tracks_fts USING fts5(title, artist, album_artist, album, genre, content='tracks', content_rowid='id');
CREATE TRIGGER tracks_fts_ai AFTER INSERT ON tracks BEGIN
  INSERT INTO tracks_fts(rowid, title, artist, album_artist, album, genre)
  VALUES (new.id, lfold(new.title), lfold(new.artist), lfold(new.album_artist), lfold(new.album), lfold(new.genre));
END;
CREATE TRIGGER tracks_fts_ad AFTER DELETE ON tracks BEGIN
  INSERT INTO tracks_fts(tracks_fts, rowid, title, artist, album_artist, album, genre)
  VALUES ('delete', old.id, lfold(old.title), lfold(old.artist), lfold(old.album_artist), lfold(old.album), lfold(old.genre));
END;
CREATE TRIGGER tracks_fts_au AFTER UPDATE OF title, artist, album_artist, album, genre ON tracks
WHEN old.title IS NOT new.title OR old.artist IS NOT new.artist OR old.album_artist IS NOT new.album_artist
  OR old.album IS NOT new.album OR old.genre IS NOT new.genre
BEGIN
  INSERT INTO tracks_fts(tracks_fts, rowid, title, artist, album_artist, album, genre)
  VALUES ('delete', old.id, lfold(old.title), lfold(old.artist), lfold(old.album_artist), lfold(old.album), lfold(old.genre));
  INSERT INTO tracks_fts(rowid, title, artist, album_artist, album, genre)
  VALUES (new.id, lfold(new.title), lfold(new.artist), lfold(new.album_artist), lfold(new.album), lfold(new.genre));
END;
";

/// `?1`–`?35`: path, subsong, size, mtime, added, duration, codec, bitrate, samplerate,
/// channels, bits, lossless, title, artist, album artist, album, date, year, genre,
/// track, tracks, disc, discs, comment, four ReplayGain values, art, lyrics, library,
/// region start and end, composer, the tags version, tempo and key.
const UPSERT_SQL: &str = "
INSERT INTO tracks(path, subsong, size, mtime, added, duration_ms, codec, bitrate, samplerate,
  channels, bits, lossless, title, artist, album_artist, album, date, year, genre, track_no,
  track_total, disc_no, disc_total, comment, rg_track_gain, rg_track_peak, rg_album_gain,
  rg_album_peak, has_art, has_lyrics, in_library, missing, start_ms, end_ms, composer,
  tags_version, bpm, initial_key)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19,
  ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, 0, ?32, ?33, ?34, ?35, ?36, ?37)
ON CONFLICT(path, subsong) DO UPDATE SET
  size = excluded.size, mtime = excluded.mtime, added = COALESCE(NULLIF(added, 0), excluded.added),
  duration_ms = excluded.duration_ms, codec = excluded.codec, bitrate = excluded.bitrate,
  samplerate = excluded.samplerate, channels = excluded.channels, bits = excluded.bits,
  lossless = excluded.lossless, title = excluded.title, artist = excluded.artist,
  album_artist = excluded.album_artist, album = excluded.album, date = excluded.date,
  year = excluded.year, genre = excluded.genre, track_no = excluded.track_no,
  track_total = excluded.track_total, disc_no = excluded.disc_no,
  disc_total = excluded.disc_total, comment = excluded.comment,
  rg_track_gain = excluded.rg_track_gain, rg_track_peak = excluded.rg_track_peak,
  rg_album_gain = excluded.rg_album_gain, rg_album_peak = excluded.rg_album_peak,
  has_art = excluded.has_art, has_lyrics = excluded.has_lyrics,
  in_library = MAX(in_library, excluded.in_library), missing = 0,
  start_ms = excluded.start_ms, end_ms = excluded.end_ms, composer = excluded.composer,
  tags_version = excluded.tags_version, bpm = excluded.bpm,
  initial_key = excluded.initial_key
RETURNING id";

/// Columns read by [`track_from_row`], over the aliases of [`FROM_TRACKS`].
const TRACK_COLUMNS: &str = "t.id, t.path, t.subsong, t.size, t.mtime, t.added, t.duration_ms, \
     t.codec, t.bitrate, t.samplerate, t.channels, t.bits, t.lossless, t.title, t.artist, \
     t.album_artist, t.album, t.date, t.genre, t.track_no, t.track_total, t.disc_no, \
     t.disc_total, t.comment, t.rg_track_gain, t.rg_track_peak, t.rg_album_gain, \
     t.rg_album_peak, t.has_art, t.has_lyrics, s.play_count, s.last_played, s.rating, \
     t.start_ms, t.end_ms, s.skip_count, t.composer, t.bpm, t.initial_key, t.true_peak, \
     t.lra, t.album_true_peak, t.album_lra";

/// The statement shape [`query::compile`] targets (see also [`search_sql`]).
const FROM_TRACKS: &str = "FROM tracks t LEFT JOIN stats s ON s.key = t.path || '#' || t.subsong";

/// Search order when none is given: album artist, album, disc, track, path. The
/// `tracks_library` index repeats these expressions; keep them identical.
const LIBRARY_ORDER: &str = "COALESCE(NULLIF(t.album_artist, ''), t.artist) COLLATE NOCASE, \
     t.album COLLATE NOCASE, t.disc_no, t.track_no, t.path, t.subsong";

/// The library tree's artist: the album artist, else the artist. The same expression
/// leads the `tracks_library` index, so conditions on it can use that index.
const TREE_ARTIST: &str = "COALESCE(NULLIF(t.album_artist, ''), t.artist)";

/// One stored spelling of [`TREE_ARTIST`] per NOCASE class among the library tracks,
/// from a walk of `tracks_library` alone (no sort, no table reads; `GROUP BY` would
/// read the table).
const ARTIST_SPELLINGS: &str = "SELECT DISTINCT COALESCE(NULLIF(t.album_artist, ''), t.artist) \
     COLLATE NOCASE FROM tracks t INDEXED BY tracks_library \
     WHERE t.in_library = 1 AND t.missing = 0";

/// Every stored genre spelling (of any row), from a walk of `tracks_genre` alone.
const GENRE_SPELLINGS: &str = "SELECT DISTINCT genre FROM tracks INDEXED BY tracks_genre";

const STATE_COLUMNS: &str = "id, path, subsong, size, mtime, in_library, missing, tags_version";

/// Play statistics of one `path#subsong` key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub play_count: u32,
    /// Unix seconds; 0 = never played.
    pub first_played: i64,
    /// Unix seconds; 0 = never played.
    pub last_played: i64,
    /// 1–5; 0 = unrated.
    pub rating: u8,
    /// Times the listener moved on early (Faz 29).
    pub skip_count: u32,
}

/// A library folder (Preferences › Library).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub id: i64,
    pub path: String,
    /// "Watch for changes".
    pub watch: bool,
}

/// A stored row as the scanner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RowState {
    pub id: i64,
    pub path: String,
    pub subsong: u32,
    /// -1 when unknown, so that it never matches a file.
    pub size: i64,
    pub mtime: i64,
    pub in_library: bool,
    pub missing: bool,
    /// Written by an older tag reading ([`TAGS_VERSION`]): read the file again.
    pub stale_tags: bool,
}

/// A connection to the library database.
pub struct Db {
    conn: Connection,
    fts: bool,
    /// The file (`None` in memory), for [`Db::side`].
    path: Option<PathBuf>,
    /// A second, read-only connection to the same file, opened by the first sorted
    /// [`Db::search_ids`] of everything or plain words: it reads the sort values
    /// while this connection walks the library order (see [`Db::sorted_walk_ids`]).
    side: Mutex<Option<Connection>>,
}

impl Db {
    /// Opens the database at `path`, creating it and its folder if needed: sets the
    /// pragmas, registers the SQL functions and applies the migrations.
    pub fn open(path: &Path) -> Result<Db, String> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create library folder: {e}"))?;
        }
        Db::init(Connection::open(path).db()?, Some(path.to_path_buf()))
    }

    /// A private in-memory database (tests, tools).
    pub fn open_in_memory() -> Result<Db, String> {
        Db::init(Connection::open_in_memory().db()?, None)
    }

    fn init(mut conn: Connection, path: Option<PathBuf>) -> Result<Db, String> {
        conn.busy_timeout(BUSY_TIMEOUT).db()?;
        register_functions(&conn).db()?;
        enable_wal(&conn).db()?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL; PRAGMA cache_size = -2048; \
             PRAGMA temp_store = FILE; PRAGMA mmap_size = 0;",
        )
        .db()?;
        conn.set_prepared_statement_cache_capacity(32);
        let fts5 = fts5_compiled(&conn);
        migrate(&mut conn, fts5)?;
        // Faz 47: kept beside the numbered schema versions (see `db/external.rs`).
        conn.execute_batch(external::SCHEMA).db()?;
        let fts = fts5 && table_exists(&conn, "tracks_fts").db()?;
        Ok(Db {
            conn,
            fts,
            path,
            side: Mutex::new(None),
        })
    }

    /// Whether word search (FTS5) works. Without it README §10.1 asks for an indexed
    /// `LIKE` fallback; the bundled SQLite always has FTS5, so word queries simply fail
    /// when this is false.
    pub fn fts_available(&self) -> bool {
        self.fts
    }

    /// The schema version (`PRAGMA user_version`).
    pub fn schema_version(&self) -> Result<i32, String> {
        user_version(&self.conn).db()
    }

    // -- Folders ------------------------------------------------------------------

    /// Library folders, sorted by path.
    pub fn folders(&self) -> Result<Vec<Folder>, String> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, path, watch FROM folders ORDER BY path COLLATE NOCASE")
            .db()?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Folder {
                    id: r.get(0)?,
                    path: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    watch: r.get::<_, Option<i64>>(2)?.unwrap_or(1) != 0,
                })
            })
            .db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    /// Adds a library folder, or updates the watch flag of an existing one (folders
    /// compare case-insensitively), and returns its id. Stored tracks below it rejoin
    /// the library at once; the next scan confirms them.
    pub fn add_folder(&self, path: &str, watch: bool) -> Result<i64, String> {
        let path = normalize_path(path);
        if path.is_empty() {
            return Err("empty folder path".into());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        let existing: Option<i64> = tx
            .query_row(
                "SELECT id FROM folders WHERE path = ?1 COLLATE NOCASE",
                [&path],
                |r| r.get(0),
            )
            .optional()
            .db()?;
        let id = match existing {
            Some(id) => {
                tx.execute(
                    "UPDATE folders SET path = ?2, watch = ?3 WHERE id = ?1",
                    params![id, path, watch],
                )
                .db()?;
                id
            }
            None => {
                tx.execute(
                    "INSERT INTO folders(path, watch) VALUES (?1, ?2)",
                    params![path, watch],
                )
                .db()?;
                tx.last_insert_rowid()
            }
        };
        let (lo, hi) = bounds(&path);
        tx.execute(
            "UPDATE tracks SET in_library = 1 WHERE in_library = 0 AND path >= ?1 AND path < ?2",
            params![lo, hi],
        )
        .db()?;
        tx.commit().db()?;
        Ok(id)
    }

    /// Removes a library folder. Tracks below it that no remaining folder covers leave
    /// the library (`in_library = 0`); their rows and statistics stay.
    pub fn remove_folder(&self, path: &str) -> Result<(), String> {
        let path = normalize_path(path);
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        let removed = tx
            .execute(
                "DELETE FROM folders WHERE path = ?1 COLLATE NOCASE",
                [&path],
            )
            .db()?;
        if removed > 0 {
            let remaining: Vec<String> = {
                let mut stmt = tx.prepare("SELECT path FROM folders").db()?;
                let rows = stmt.query_map([], |r| r.get(0)).db()?;
                rows.collect::<rusqlite::Result<_>>().db()?
            };
            let covered = remaining
                .iter()
                .any(|r| r.eq_ignore_ascii_case(&path) || is_under(&path, r));
            if !covered {
                let (lo, hi) = bounds(&path);
                let mut sql = String::from(
                    "UPDATE tracks SET in_library = 0 WHERE in_library = 1 AND path >= ?1 AND path < ?2",
                );
                let mut args = vec![lo, hi];
                for inner in remaining.iter().filter(|r| is_under(r, &path)) {
                    let (lo, hi) = bounds(inner);
                    let n = args.len();
                    sql.push_str(&format!(
                        " AND NOT (path >= ?{} AND path < ?{})",
                        n + 1,
                        n + 2
                    ));
                    args.push(lo);
                    args.push(hi);
                }
                tx.execute(&sql, params_from_iter(args.iter())).db()?;
            }
        }
        tx.commit().db()
    }

    /// Sets "Watch for changes" of a library folder.
    pub fn set_watch(&self, path: &str, watch: bool) -> Result<(), String> {
        let changed = self
            .conn
            .execute(
                "UPDATE folders SET watch = ?2 WHERE path = ?1 COLLATE NOCASE",
                params![normalize_path(path), watch],
            )
            .db()?;
        if changed == 0 {
            return Err("folder not found".into());
        }
        Ok(())
    }

    // -- Tracks -------------------------------------------------------------------

    /// Inserts or updates tracks (matched by path + subsong) in one transaction and
    /// returns their row ids in order. Existing rows keep their id and `added` time
    /// (new rows take `TrackInfo::added`, or now when it is 0); `missing` is cleared;
    /// `in_library` is set when asked and never cleared here. Multi-value fields are
    /// split into `track_values`; CUE regions (`start_ms`, `end_ms`) are stored; `id`,
    /// statistics and `art_key` are not.
    pub fn upsert_tracks(
        &mut self,
        tracks: &[TrackInfo],
        in_library: bool,
    ) -> Result<Vec<i64>, String> {
        if tracks.is_empty() {
            return Ok(Vec::new());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .db()?;
        let ids = upsert_all(&tx, tracks, in_library, unix_now()).db()?;
        tx.commit().db()?;
        Ok(ids)
    }

    /// The row of `path#subsong` (path compared case-insensitively), with statistics.
    pub fn track_by_path(
        &self,
        path: &str,
        subsong: u32,
    ) -> Result<Option<(i64, TrackInfo)>, String> {
        let sql =
            format!("SELECT {TRACK_COLUMNS} {FROM_TRACKS} WHERE t.path = ?1 AND t.subsong = ?2");
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        stmt.query_row(params![path, subsong], track_from_row)
            .optional()
            .db()
    }

    /// Rows by id, in the order of `ids`; unknown ids are skipped. Returned tracks have
    /// `id = 0` and their statistics filled in.
    pub fn tracks_by_ids(&self, ids: &[i64]) -> Result<Vec<(i64, TrackInfo)>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; ID_CHUNK].join(", ");
        let sql = format!("SELECT {TRACK_COLUMNS} {FROM_TRACKS} WHERE t.id IN ({marks})");
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        let mut found: HashMap<i64, TrackInfo> = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(ID_CHUNK) {
            let Some(&last) = chunk.last() else {
                continue;
            };
            // Short chunks repeat their last id, so one statement serves every chunk.
            let args = chunk
                .iter()
                .copied()
                .chain(std::iter::repeat(last))
                .take(ID_CHUNK);
            let rows = stmt
                .query_map(params_from_iter(args), track_from_row)
                .db()?;
            for row in rows {
                let (id, t) = row.db()?;
                found.insert(id, t);
            }
        }
        let mut out: Vec<(i64, TrackInfo)> = Vec::with_capacity(ids.len());
        let mut first_at: HashMap<i64, usize> = HashMap::new();
        for &id in ids {
            if let Some(t) = found.remove(&id) {
                first_at.insert(id, out.len());
                out.push((id, t));
            } else if let Some(&i) = first_at.get(&id) {
                let t = out[i].1.clone();
                out.push((id, t));
            }
        }
        Ok(out)
    }

    /// Ids of the library tracks (present, `in_library = 1`) matching `q`, sorted by
    /// `order` (a [`query::order_by`] field and descending flag) or, without one, in
    /// library order (album artist, album, disc, track, path).
    ///
    /// A sort field is applied outside SQL: SQLite returns the matches in library
    /// order with the field's value, and sorting by that value (folded for text) with
    /// equal values in library order gives exactly `ORDER BY value, library order`,
    /// without folding every value through `lfold()` and SQLite's sorter. Everything
    /// and plain words read the values apart from the library order (see
    /// [`Db::sorted_walk_ids`]): 150,000 tracks by a field in 26–47 ms, by path ~54
    /// (reading each row's value in library order: 60–100 ms; in SQL ~160 ms).
    pub fn search_ids(
        &self,
        q: &Compiled,
        order: Option<(&str, bool)>,
    ) -> Result<Vec<i64>, String> {
        if let Some((field, descending)) = order {
            if let Some(ids) = self.sorted_walk_ids(q, field, descending)? {
                return Ok(ids);
            }
        }
        self.collect_rows("t.id", q, order, |r| r.get(0))
    }

    /// Like [`Db::search_ids`], with the tracks (`id = 0`, statistics filled in).
    pub fn search(
        &self,
        q: &Compiled,
        order: Option<(&str, bool)>,
    ) -> Result<Vec<(i64, TrackInfo)>, String> {
        self.collect_rows(TRACK_COLUMNS, q, order, track_from_row)
    }

    /// Like [`Db::search`], handing each row to `f` in order instead of collecting
    /// them: the caller keeps what it needs (the Library search window keeps every
    /// id and header text, but only the rows it shows). Unsorted searches never hold
    /// more than one row; sorted ones are collected first.
    pub fn search_each(
        &self,
        q: &Compiled,
        order: Option<(&str, bool)>,
        mut f: impl FnMut(i64, TrackInfo),
    ) -> Result<(), String> {
        let (sql, key) = search_sql(TRACK_COLUMNS, q, order)?;
        if key.is_some() {
            for (id, t) in self.collect_rows(TRACK_COLUMNS, q, order, track_from_row)? {
                f(id, t);
            }
            return Ok(());
        }
        let mut stmt = self.conn.prepare(&sql).db()?;
        let mut rows = stmt
            .query(params_from_iter(q.params.iter().map(sql_value)))
            .db()?;
        while let Some(r) = rows.next().db()? {
            let (id, t) = track_from_row(r).db()?;
            f(id, t);
        }
        Ok(())
    }

    /// The rows of a search selecting `columns` (read by `read`), in the order asked
    /// for (sorted in place: a sorted search holds its rows once).
    fn collect_rows<T>(
        &self,
        columns: &str,
        q: &Compiled,
        order: Option<(&str, bool)>,
        read: impl Fn(&Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>, String> {
        let (sql, key) = search_sql(columns, q, order)?;
        let mut stmt = self.conn.prepare(&sql).db()?;
        let key_col = stmt.column_count().saturating_sub(1);
        let mut rows = stmt
            .query(params_from_iter(q.params.iter().map(sql_value)))
            .db()?;
        let (col, descending) = match key {
            Some(Outside::Column(col, descending)) => (col, descending),
            outside => {
                let mut items = Vec::new();
                while let Some(r) = rows.next().db()? {
                    items.push(read(r).db()?);
                }
                if matches!(outside, Some(Outside::Shuffle)) {
                    shuffle(&mut items);
                }
                return Ok(items);
            }
        };
        let (mut items, mut keys) = (Vec::new(), SortKeys::default());
        while let Some(r) = rows.next().db()? {
            keys.push(r.get_ref(key_col).db()?, col);
            items.push(read(r).db()?);
        }
        permute(&mut items, keys.order(descending));
        Ok(items)
    }

    /// [`Db::search_ids`] for everything or plain words sorted by `field` (`None`
    /// for other queries, `random` and unknown fields). The ids come from the walk of
    /// `tracks_library` in library order, as unsorted; the values of every track from
    /// a second statement ([`SortValues`]), merged by id: reading a column of each
    /// row in library order cost more than all the rest (150,000 rows: ~35 ms of page
    /// reads through the 2 MB cache, where one pass over the whole table takes ~20 ms
    /// and over a covering index ~6 ms). The second statement runs on the side
    /// connection while this one walks; or after the walk in the same transaction —
    /// in memory, inside a transaction, or when another connection committed
    /// meanwhile (`PRAGMA data_version` tells), since the two would not have seen the
    /// same rows.
    fn sorted_walk_ids(
        &self,
        q: &Compiled,
        field: &str,
        descending: bool,
    ) -> Result<Option<Vec<i64>>, String> {
        if q.where_sql != "1" && q.where_sql != WORDS_ONLY {
            return Ok(None);
        }
        let Some(col) = query::sort_column(field) else {
            return Ok(None);
        };
        let values = SortValues {
            col,
            stats: query::sort_uses_stats(field),
        };
        let walk = format!(
            "SELECT t.id FROM tracks t INDEXED BY tracks_library \
             WHERE t.in_library = 1 AND t.missing = 0 AND ({}) ORDER BY {LIBRARY_ORDER}",
            q.where_sql
        );
        let read_ids = |conn: &Connection| -> rusqlite::Result<Vec<i64>> {
            let mut stmt = conn.prepare_cached(&walk)?;
            let rows = stmt.query_map(params_from_iter(q.params.iter().map(sql_value)), |r| {
                r.get(0)
            })?;
            rows.collect()
        };
        // Inside a transaction this connection may see its own uncommitted rows,
        // which the side connection does not (and `data_version` does not tell).
        if let (Some(path), true) = (&self.path, self.conn.is_autocommit()) {
            let before = data_version(&self.conn).db()?;
            let side = &self.side;
            let (ids, read) = std::thread::scope(|s| {
                let reading = s.spawn(|| side_values(side, path, values));
                (read_ids(&self.conn), reading.join().ok().flatten())
            });
            let ids = ids.db()?;
            if let Some((value_ids, keys)) = read {
                if data_version(&self.conn).db()? == before {
                    if let Some(keys) = keys.by_rank(&ids, &value_ids) {
                        return Ok(Some(in_order(&ids, &keys.order(descending))));
                    }
                }
            }
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred).db()?;
        let ids = read_ids(&tx).db()?;
        let (value_ids, keys) = values.read(&tx).db()?;
        tx.commit().db()?;
        let keys = keys
            .by_rank(&ids, &value_ids)
            .ok_or("a library track has no sort value")?;
        Ok(Some(in_order(&ids, &keys.order(descending))))
    }

    /// The tracks with these ids (statistics filled in, `id = 0`), in the order of
    /// `ids`; ids no longer in the database are left out.
    pub fn tracks_by_id(&self, ids: &[i64]) -> Result<Vec<(i64, TrackInfo)>, String> {
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                "SELECT {TRACK_COLUMNS} {FROM_TRACKS} WHERE t.id = ?1"
            ))
            .db()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(row) = stmt.query_row([id], track_from_row).optional().db()? {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Copies the write-ahead log into the database file and empties it
    /// (`PRAGMA wal_checkpoint(TRUNCATE)`): (busy, log frames, checkpointed frames).
    pub fn checkpoint(&self) -> Result<(i64, i64, i64), String> {
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .db()
    }

    /// (library tracks, albums). An album is a distinct (album artist or artist,
    /// album) pair among library tracks with an album tag, compared case-insensitively.
    pub fn counts(&self) -> Result<(u64, u64), String> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT (SELECT COUNT(*) FROM tracks WHERE in_library = 1 AND missing = 0),
                        (SELECT COUNT(*) FROM (SELECT 1 FROM tracks
                           WHERE in_library = 1 AND missing = 0 AND album <> ''
                           GROUP BY lfold(COALESCE(NULLIF(album_artist, ''), artist)), lfold(album)))",
            )
            .db()?;
        let (tracks, albums): (i64, i64) =
            stmt.query_row([], |r| Ok((r.get(0)?, r.get(1)?))).db()?;
        Ok((tracks.max(0) as u64, albums.max(0) as u64))
    }

    /// Moves the rows of a renamed file or folder: rows at `old` and below `old\` take
    /// the new path and keep their id and `added` time; their statistics move to the
    /// new keys and `missing` is cleared. Returns the number of rows moved.
    pub fn rename_path(&mut self, old: &str, new: &str) -> Result<usize, String> {
        let (old, new) = (normalize_path(old), normalize_path(new));
        if old.is_empty() || new.is_empty() {
            return Ok(0);
        }
        let (old_base, new_base) = (folder_base(&old), folder_base(&new));
        let moves: Vec<(i64, String)> = self
            .rows_at_or_under(&old)?
            .into_iter()
            .filter_map(|row| {
                if row.path.len() == old.len() {
                    return Some((row.id, new.clone()));
                }
                let rest = row.path.get(old_base.len()..)?;
                Some((row.id, format!("{new_base}{rest}")))
            })
            .collect();
        self.apply_moves(&moves)
    }

    /// Applies the file organizer's renames ([`crate::library::organize`]) in one
    /// transaction: for each `(old, new)` file path in order, the rows at `old` (every
    /// subsong; paths compare as everywhere here) take the path `new`, keeping their
    /// ids, `added` times and values, with `missing` cleared; a row already at `new`
    /// with the same subsong is replaced. Statistics follow (`old#n` → `new#n`), also
    /// those of files without a row. A step's `new` may be a later step's `old`, so
    /// apply the steps once and in order. Returns the number of rows moved.
    ///
    /// Only rows, statistics and external tags (Faz 47) name files: the art
    /// cache, lyrics and the scrobble queue use tag-based keys. A table added
    /// later that stores a `path` or a `path#subsong` key must follow here too.
    pub fn rename_files(&mut self, steps: &[(String, String)]) -> Result<usize, String> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .db()?;
        let mut moved = 0;
        {
            let mut rows = tx
                .prepare_cached("SELECT id FROM tracks WHERE path = ?1")
                .db()?;
            let mut keys = tx
                .prepare_cached("SELECT key FROM stats WHERE key >= ?1 AND key < ?2")
                .db()?;
            let mut stats = tx
                .prepare_cached("UPDATE OR REPLACE stats SET key = ?2 WHERE key = ?1")
                .db()?;
            for (old, new) in steps {
                let (old, new) = (normalize_path(old), normalize_path(new));
                if old.is_empty() || new.is_empty() || old == new {
                    continue;
                }
                let ids = rows
                    .query_map([&old], |r| r.get::<_, i64>(0))
                    .db()?
                    .collect::<rusqlite::Result<Vec<i64>>>()
                    .db()?;
                let moves: Vec<(i64, String)> =
                    ids.into_iter().map(|id| (id, new.clone())).collect();
                moved += move_all(&tx, &moves).db()?;
                // External tags of files without a row (Faz 47).
                external::move_path(&tx, &old, &new, None).db()?;
                // Statistics of files without a row: `old#n` ('$' follows '#').
                let lo = format!("{old}#");
                let left = keys
                    .query_map(params![lo, format!("{old}$")], |r| r.get::<_, String>(0))
                    .db()?
                    .collect::<rusqlite::Result<Vec<String>>>()
                    .db()?;
                for key in left {
                    let Some(subsong) = key.get(lo.len()..).filter(|s| s.parse::<u32>().is_ok())
                    else {
                        continue;
                    };
                    stats
                        .execute(params![key, format!("{new}#{subsong}")])
                        .db()?;
                }
            }
        }
        tx.commit().db()?;
        Ok(moved)
    }

    // -- Library tree -------------------------------------------------------------

    /// The leaf groups of the layout B library tree (README §7.5) in `view`, from the
    /// library tracks, in no particular order:
    /// * Artist › Album: `[artist, album]` (the artist is the album artist, else the
    ///   artist); detail the album's smallest year, `""` when it has none;
    /// * Genre › Artist › Album: `[genre, artist, album]`, detail as above;
    /// * Year › Album: `[year, album]`, detail an artist of the album (its most
    ///   frequent known one);
    /// * Folder: one entry per directory that directly holds tracks — the library
    ///   folder as stored (the deepest one when folders nest), then the names of the
    ///   sub-folders down to the directory — counting the tracks directly inside.
    ///   Tracks outside every library folder are left out.
    ///
    /// Album views group values as the tree does (`lkey()`: [`query::fold`] of the
    /// trimmed text — case-insensitive, Turkish İ/ı folded — with NULL and empty
    /// alike). Each level shows its most frequent stored spelling, `""` when unknown;
    /// a multi-value tag counts as one value. Folder paths compare
    /// ASCII-case-insensitively.
    pub fn tree_entries(&self, view: View) -> Result<Vec<Entry>, String> {
        // One snapshot for the folders and the tracks.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred).db()?;
        let entries = match view {
            View::Folder => {
                let roots = self.folders()?.into_iter().map(|f| f.path).collect();
                folder_entries(&tx, roots)?
            }
            _ => album_entries(&tx, view)?,
        };
        tx.commit().db()?;
        Ok(entries)
    }

    /// The library tracks below a tree node, in library order:
    /// * [`Pick::All`]: every library track;
    /// * a group of an album view: the tracks whose leading grouping values match
    ///   `values` the way [`Db::tree_entries`] groups them (`""` = unknown, years
    ///   compare as numbers); fewer values than levels select a whole branch;
    /// * a Folder group: the tracks at or below the folder that `values` name (library
    ///   folder, then sub-folder names), on whole path components and ASCII
    ///   case-insensitively, so a nested library folder's tracks are included;
    /// * the Radio branch: nothing.
    ///
    /// Empty `values` select every library track, more values than the view has
    /// levels nothing.
    pub fn tracks_for(&self, pick: &Pick) -> Result<Vec<(i64, TrackInfo)>, String> {
        let (view, values) = match pick {
            Pick::All => (View::ArtistAlbum, &[][..]),
            Pick::Group(view, values) => (*view, values.as_slice()),
            Pick::Radio | Pick::Station(_) | Pick::Browse => return Ok(Vec::new()),
        };
        // One snapshot for the spelling lookups and the tracks.
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Deferred).db()?;
        let Some(filter) = pick_filter(&tx, view, values)? else {
            return Ok(Vec::new());
        };
        let tracks = {
            let mut stmt = tx.prepare(&filter.sql()).db()?;
            let rows = stmt
                .query_map(params_from_iter(filter.args.iter()), track_from_row)
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()?
        };
        tx.commit().db()?;
        Ok(tracks)
    }

    /// The values the filter panel groups (Faz 32b) of every library track, in
    /// library order: one walk of `tracks_library`, the order [`Pick::All`] gives.
    /// The titles (only the search box looks at them) are read when `titles`.
    pub fn facet_rows(
        &self,
        titles: bool,
        mut each: impl FnMut(i64, &super::facets::Source<'_>),
    ) -> Result<(), String> {
        let title = if titles { "t.title" } else { "NULL" };
        let sql = format!(
            "SELECT t.id, t.artist, t.album_artist, t.album, t.genre, t.year, t.codec, \
             t.composer, {title} FROM tracks t INDEXED BY tracks_library \
             WHERE t.in_library = 1 AND t.missing = 0 ORDER BY {LIBRARY_ORDER}"
        );
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(r) = rows.next().db()? {
            let id: i64 = r.get(0).db()?;
            let text = |i: usize| -> Result<Cow<'_, str>, String> {
                Ok(sql_text(r.get_ref(i).db()?).unwrap_or_default())
            };
            let (artist, album_artist, album, genre) = (text(1)?, text(2)?, text(3)?, text(4)?);
            let (codec, composer, title) = (text(6)?, text(7)?, text(8)?);
            let year = match r.get_ref(5).db()? {
                ValueRef::Integer(n) => Some(n),
                _ => None,
            };
            each(
                id,
                &super::facets::Source {
                    artist: &artist,
                    album_artist: &album_artist,
                    album: &album,
                    genre: &genre,
                    year,
                    codec: &codec,
                    composer: &composer,
                    title: &title,
                },
            );
        }
        Ok(())
    }

    /// Calls `each` with the id and the album grid's values ([`super::albums`],
    /// Faz 35) of every library track, in library order: a walk of the
    /// `tracks_library` index reading only those columns.
    pub fn album_rows(
        &self,
        mut each: impl FnMut(i64, &super::albums::AlbumSource<'_>),
    ) -> Result<(), String> {
        let sql = format!(
            "SELECT t.id, t.artist, t.album_artist, t.album, t.year, t.added, t.path \
             FROM tracks t INDEXED BY tracks_library \
             WHERE t.in_library = 1 AND t.missing = 0 ORDER BY {LIBRARY_ORDER}"
        );
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(r) = rows.next().db()? {
            let id: i64 = r.get(0).db()?;
            let text = |i: usize| -> Result<Cow<'_, str>, String> {
                Ok(sql_text(r.get_ref(i).db()?).unwrap_or_default())
            };
            let (artist, album_artist, album, path) = (text(1)?, text(2)?, text(3)?, text(6)?);
            let year = match r.get_ref(4).db()? {
                ValueRef::Integer(n) => Some(n),
                _ => None,
            };
            let added = match r.get_ref(5).db()? {
                ValueRef::Integer(n) => n,
                _ => 0,
            };
            each(
                id,
                &super::albums::AlbumSource {
                    artist: &artist,
                    album_artist: &album_artist,
                    album: &album,
                    year,
                    added,
                    path: &path,
                },
            );
        }
        Ok(())
    }

    // -- Statistics ---------------------------------------------------------------

    /// Statistics of the given `path#subsong` keys; keys without any are absent.
    /// A key whose path differs only in case from a stored track finds that track's
    /// statistics.
    pub fn stats_for(&self, keys: &[String]) -> Result<HashMap<String, Stats>, String> {
        if keys.len() >= STATS_BULK {
            return self.stats_for_many(keys);
        }
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT play_count, first_played, last_played, rating, skip_count FROM stats \
                 WHERE key = ?1",
            )
            .db()?;
        let mut out = HashMap::new();
        for key in keys {
            let mut found = stmt.query_row([key], stats_from_row).optional().db()?;
            if found.is_none() {
                if let Some(canonical) = self.canonical_key(key)? {
                    found = stmt
                        .query_row([&canonical], stats_from_row)
                        .optional()
                        .db()?;
                }
            }
            if let Some(stats) = found {
                out.insert(key.clone(), stats);
            }
        }
        Ok(out)
    }

    /// [`Db::stats_for`] for many keys (a 150,000-track playlist): the whole table is
    /// read once. A key without statistics of its own looks for the stored spelling of
    /// its path, as there, only when a statistics key equals it apart from ASCII case
    /// (the stored spelling differs only so: the path column is `COLLATE NOCASE`).
    fn stats_for_many(&self, keys: &[String]) -> Result<HashMap<String, Stats>, String> {
        let mut all: HashMap<String, Stats> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare_cached(
                    "SELECT play_count, first_played, last_played, rating, skip_count, key \
                     FROM stats",
                )
                .db()?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, Option<String>>(5)?, stats_from_row(r)?))
                })
                .db()?;
            for row in rows {
                if let (Some(key), stats) = row.db()? {
                    all.insert(key, stats);
                }
            }
        }
        let spellings: std::collections::HashSet<String> =
            all.keys().map(|k| k.to_ascii_lowercase()).collect();
        let mut out = HashMap::new();
        for key in keys {
            let found = match all.get(key) {
                Some(stats) => Some(*stats),
                None => match any_case_key(key) {
                    Some(probe) if spellings.contains(&probe) => self
                        .canonical_key(key)?
                        .and_then(|canonical| all.get(&canonical).copied()),
                    _ => None,
                },
            };
            if let Some(stats) = found {
                out.insert(key.clone(), stats);
            }
        }
        Ok(out)
    }

    /// Counts one play: `play_count + 1`, `last_played = when_unix`, `first_played`
    /// set on the first play. Returns the new statistics.
    pub fn record_play(&self, key: &str, when_unix: i64) -> Result<Stats, String> {
        let key = self.canonical_key(key)?.unwrap_or_else(|| key.to_owned());
        let mut stmt = self
            .conn
            .prepare_cached(
                "INSERT INTO stats(key, play_count, first_played, last_played, rating)
                 VALUES (?1, 1, ?2, ?2, NULL)
                 ON CONFLICT(key) DO UPDATE SET play_count = COALESCE(play_count, 0) + 1,
                   first_played = COALESCE(NULLIF(first_played, 0), excluded.first_played),
                   last_played = excluded.last_played
                 RETURNING play_count, first_played, last_played, rating, skip_count",
            )
            .db()?;
        stmt.query_row(params![key, when_unix], stats_from_row).db()
    }

    /// Sets the play count (an import from tags, Faz 24); the dates stay. A row
    /// left without plays or rating is removed.
    pub fn set_play_count(&self, key: &str, plays: u32) -> Result<(), String> {
        let key = self.canonical_key(key)?.unwrap_or_else(|| key.to_owned());
        if plays > 0 {
            self.conn
                .prepare_cached(
                    "INSERT INTO stats(key, play_count, first_played, last_played, rating)
                     VALUES (?1, ?2, NULL, NULL, NULL)
                     ON CONFLICT(key) DO UPDATE SET play_count = excluded.play_count",
                )
                .db()?
                .execute(params![key, plays])
                .db()?;
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        tx.execute("UPDATE stats SET play_count = 0 WHERE key = ?1", [&key])
            .db()?;
        // As in `set_rating`: a row without rating, skips or listens goes.
        tx.execute(
            "DELETE FROM stats WHERE key = ?1 AND COALESCE(rating, 0) = 0
               AND skip_count = 0 AND NOT EXISTS (SELECT 1 FROM play_keys WHERE key = ?1)",
            [&key],
        )
        .db()?;
        tx.commit().db()
    }

    /// Stores the true peak (dBTP) and loudness range (LU) of a track and its album
    /// measured by the ReplayGain scan (Faz 46); `None` clears a value. Only rows
    /// the library has; returns whether one changed.
    pub fn set_loudness(&self, path: &str, subsong: u32, l: &Loudness) -> Result<bool, String> {
        let n = self
            .conn
            .prepare_cached(
                "UPDATE tracks SET true_peak = ?3, lra = ?4, album_true_peak = ?5,
                 album_lra = ?6 WHERE path = ?1 AND subsong = ?2",
            )
            .db()?
            .execute(params![
                path,
                subsong,
                l.true_peak.map(f64::from),
                l.lra.map(f64::from),
                l.album_true_peak.map(f64::from),
                l.album_lra.map(f64::from)
            ])
            .db()?;
        Ok(n > 0)
    }

    /// Sets the rating (clamped to 5); 0 clears it.
    pub fn set_rating(&self, key: &str, rating: u8) -> Result<(), String> {
        let key = self.canonical_key(key)?.unwrap_or_else(|| key.to_owned());
        let rating = rating.min(5);
        if rating > 0 {
            self.conn
                .prepare_cached(
                    "INSERT INTO stats(key, play_count, first_played, last_played, rating)
                     VALUES (?1, 0, NULL, NULL, ?2)
                     ON CONFLICT(key) DO UPDATE SET rating = excluded.rating",
                )
                .db()?
                .execute(params![key, rating])
                .db()?;
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        tx.execute("UPDATE stats SET rating = NULL WHERE key = ?1", [&key])
            .db()?;
        // A row left without plays, skips, listens or rating carries nothing (the
        // row of a key with listens stays: renames move listens with it).
        tx.execute(
            "DELETE FROM stats WHERE key = ?1 AND COALESCE(play_count, 0) = 0
               AND skip_count = 0 AND NOT EXISTS (SELECT 1 FROM play_keys WHERE key = ?1)",
            [&key],
        )
        .db()?;
        tx.commit().db()
    }

    /// Deletes rows missing for at least `older_than_days` (with their values and
    /// index entries; statistics stay). Returns the number of rows deleted.
    pub fn purge_missing(&self, now_unix: i64, older_than_days: i64) -> Result<usize, String> {
        let cutoff = now_unix.saturating_sub(older_than_days.saturating_mul(DAY));
        self.conn
            .execute(
                "DELETE FROM tracks WHERE missing <> 0 AND missing <= ?1",
                [cutoff],
            )
            .db()
    }

    /// `path#subsong` with the path as stored, when a track matches `key` and its
    /// stored path differs in case.
    fn canonical_key(&self, key: &str) -> Result<Option<String>, String> {
        let Some((path, subsong)) = key.rsplit_once('#') else {
            return Ok(None);
        };
        let Ok(subsong) = subsong.parse::<u32>() else {
            return Ok(None);
        };
        let stored: Option<String> = self
            .conn
            .prepare_cached("SELECT path FROM tracks WHERE path = ?1 AND subsong = ?2")
            .db()?
            .query_row(params![path, subsong], |r| r.get(0))
            .optional()
            .db()?;
        Ok(stored
            .filter(|p| p != path)
            .map(|p| format!("{p}#{subsong}")))
    }

    // -- Scanner support ----------------------------------------------------------

    /// Streams the rows below `folder` in NOCASE path order, then subsong.
    pub(crate) fn rows_under(
        &self,
        folder: &str,
        f: &mut dyn FnMut(RowState) -> Result<(), String>,
    ) -> Result<(), String> {
        let (lo, hi) = bounds(folder);
        let sql = format!(
            "SELECT {STATE_COLUMNS} FROM tracks WHERE path >= ?1 AND path < ?2 ORDER BY path, subsong"
        );
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        let mut rows = stmt.query(params![lo, hi]).db()?;
        while let Some(row) = rows.next().db()? {
            f(state_from_row(row).db()?)?;
        }
        Ok(())
    }

    /// The rows of one path (all subsongs).
    pub(crate) fn rows_at(&self, path: &str) -> Result<Vec<RowState>, String> {
        let sql = format!("SELECT {STATE_COLUMNS} FROM tracks WHERE path = ?1 ORDER BY subsong");
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        let rows = stmt.query_map([path], state_from_row).db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    /// The rows at `path` and below `path\`.
    pub(crate) fn rows_at_or_under(&self, path: &str) -> Result<Vec<RowState>, String> {
        let (lo, hi) = bounds(path);
        let sql = format!(
            "SELECT {STATE_COLUMNS} FROM tracks WHERE path = ?1 UNION ALL \
             SELECT {STATE_COLUMNS} FROM tracks WHERE path >= ?2 AND path < ?3"
        );
        let mut stmt = self.conn.prepare_cached(&sql).db()?;
        let rows = stmt.query_map(params![path, lo, hi], state_from_row).db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    /// Gives rows new paths in one transaction (keeping ids; statistics follow, a row
    /// already at a target path is replaced) and clears their `missing`.
    pub(crate) fn apply_moves(&mut self, moves: &[(i64, String)]) -> Result<usize, String> {
        if moves.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .db()?;
        let moved = move_all(&tx, moves).db()?;
        tx.commit().db()?;
        Ok(moved)
    }

    /// Every row as written by tag reading `version` (tests: rows from before
    /// a [`TAGS_VERSION`] change).
    #[cfg(test)]
    pub(crate) fn set_tags_version(&self, version: i64) {
        self.conn
            .execute("UPDATE tracks SET tags_version = ?1", [version])
            .expect("tags version");
    }

    /// Marks rows present; `true` also puts them in the library.
    pub(crate) fn mark_found(&mut self, rows: &[(i64, bool)]) -> Result<(), String> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .db()?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE tracks SET missing = 0, in_library = MAX(in_library, ?2) WHERE id = ?1",
                )
                .db()?;
            for (id, library) in rows {
                stmt.execute(params![id, library]).db()?;
            }
        }
        tx.commit().db()
    }

    /// Marks present rows missing as of `now_unix`; returns how many changed.
    pub(crate) fn mark_missing(&mut self, ids: &[i64], now_unix: i64) -> Result<usize, String> {
        if ids.is_empty() {
            return Ok(0);
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .db()?;
        let mut changed = 0;
        {
            let mut stmt = tx
                .prepare_cached("UPDATE tracks SET missing = ?2 WHERE id = ?1 AND missing = 0")
                .db()?;
            for id in ids {
                // 0 means present, so the time is at least 1.
                changed += stmt.execute(params![id, now_unix.max(1)]).db()?;
            }
        }
        tx.commit().db()?;
        Ok(changed)
    }
}

// -- Paths --------------------------------------------------------------------------

/// The canonical text of a path: `\` separators and no trailing separator, except
/// after a drive (`C:\`).
pub fn normalize_path(path: &str) -> String {
    let mut s = path.replace('/', "\\");
    while s.len() > 1 && s.ends_with('\\') && !is_drive_root(&s) {
        s.pop();
    }
    s
}

fn is_drive_root(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

/// Whether `path` lies below the normalized `folder`: ASCII case-insensitive, on a
/// component boundary (`C:\Music` contains `C:\Music\a.flac`, not `C:\Music2\a.flac`).
pub fn is_under(path: &str, folder: &str) -> bool {
    let base = folder_base(folder).as_bytes();
    let p = path.as_bytes();
    p.len() > base.len() + 1 && p[base.len()] == b'\\' && p[..base.len()].eq_ignore_ascii_case(base)
}

/// `folder` without its trailing separator (`C:\` → `C:`).
fn folder_base(folder: &str) -> &str {
    folder.strip_suffix('\\').unwrap_or(folder)
}

/// `[lo, hi)` such that `path >= lo AND path < hi` (NOCASE) selects exactly the paths
/// below `folder`: `folder\` sorts first and `]` follows `\`.
fn bounds(folder: &str) -> (String, String) {
    let base = folder_base(folder);
    (format!("{base}\\"), format!("{base}]"))
}

// -- Values -------------------------------------------------------------------------

/// The year of a date tag: the first four digits of its first run of at least four
/// digits (`1999-05-01`, `05/01/1999` and `1999` all give 1999).
pub fn year_of(date: &str) -> Option<i64> {
    let b = date.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !b[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i - start >= 4 {
            let year = date.get(start..start + 4)?.parse::<i64>().ok()?;
            return (year > 0).then_some(year);
        }
    }
    None
}

/// The values of a multi-value tag (`a; b` → `a`, `b`): trimmed, without empty or
/// repeated values.
pub fn split_values(joined: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for value in joined.split(';').map(str::trim) {
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

// -- Lyrics cache and offsets (README §10.1, §13.2, §13.4) --------------------------

impl Db {
    /// The `lyrics_cache` entry for `key` ([`crate::lyrics::key`]), expired or not;
    /// [`crate::lyrics::CachedLyrics::is_expired`] decides whether it still counts.
    pub fn lyrics_cached(&self, key: &str) -> Result<Option<crate::lyrics::CachedLyrics>, String> {
        self.conn
            .prepare_cached(
                "SELECT source, synced, plain, instrumental, not_found, fetched_at \
                 FROM lyrics_cache WHERE key = ?1",
            )
            .db()?
            .query_row([key], |r| {
                let flag = |i: usize| r.get::<_, Option<i64>>(i).map(|v| v.unwrap_or(0) != 0);
                Ok(crate::lyrics::CachedLyrics {
                    source: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    synced: r.get(1)?,
                    plain: r.get(2)?,
                    instrumental: flag(3)?,
                    not_found: flag(4)?,
                    fetched_at: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .optional()
            .db()
    }

    /// Stores the `lyrics_cache` entry for `key`, replacing an earlier one.
    pub fn put_lyrics(&self, key: &str, entry: &crate::lyrics::CachedLyrics) -> Result<(), String> {
        self.conn
            .prepare_cached(
                "INSERT INTO lyrics_cache(key, source, synced, plain, instrumental, not_found, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(key) DO UPDATE SET source = excluded.source, synced = excluded.synced,
                   plain = excluded.plain, instrumental = excluded.instrumental,
                   not_found = excluded.not_found, fetched_at = excluded.fetched_at",
            )
            .db()?
            .execute(params![
                key,
                entry.source,
                entry.synced,
                entry.plain,
                entry.instrumental,
                entry.not_found,
                entry.fetched_at
            ])
            .db()?;
        Ok(())
    }

    /// Empties `lyrics_cache` (Preferences › Lyrics); offsets are kept. Returns the
    /// number of entries removed.
    pub fn clear_lyrics_cache(&self) -> Result<usize, String> {
        self.conn.execute("DELETE FROM lyrics_cache", []).db()
    }

    /// The user's lyrics offset for `key` in milliseconds (positive = lyrics earlier);
    /// 0 when none is stored.
    pub fn lyrics_offset(&self, key: &str) -> Result<i32, String> {
        let ms: Option<i64> = self
            .conn
            .prepare_cached("SELECT offset_ms FROM lyrics_offsets WHERE key = ?1")
            .db()?
            .query_row([key], |r| r.get::<_, Option<i64>>(0))
            .optional()
            .db()?
            .flatten();
        Ok(ms.map_or(0, |v| {
            i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX })
        }))
    }

    /// Stores the user's lyrics offset for `key`; 0 deletes the row.
    pub fn set_lyrics_offset(&self, key: &str, offset_ms: i32) -> Result<(), String> {
        if offset_ms == 0 {
            self.conn
                .prepare_cached("DELETE FROM lyrics_offsets WHERE key = ?1")
                .db()?
                .execute([key])
                .db()?;
        } else {
            self.conn
                .prepare_cached(
                    "INSERT INTO lyrics_offsets(key, offset_ms) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET offset_ms = excluded.offset_ms",
                )
                .db()?
                .execute(params![key, offset_ms])
                .db()?;
        }
        Ok(())
    }
}

// -- Radio favourites and recently played (README §10.1, §14.2) -----------------------

/// Recently played stations kept (README §14.2 "Recently played").
pub const RADIO_RECENT_MAX: usize = 100;

impl Db {
    /// Favourite stations, oldest first (the order they were added).
    pub fn radio_favorites(&self) -> Result<Vec<Station>, String> {
        let mut st = self
            .conn
            .prepare_cached(
                "SELECT uuid, name, url, codec, bitrate, countrycode, tags                  FROM radio_favorites ORDER BY added, rowid",
            )
            .db()?;
        let rows = st
            .query_map([], |r| {
                let url = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                Ok(Station {
                    uuid: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    hls: crate::radio::icy::is_hls_url(&url),
                    url_resolved: url.clone(),
                    url,
                    codec: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    bitrate: r
                        .get::<_, Option<i64>>(4)?
                        .map_or(0, |b| u32::try_from(b).unwrap_or(0)),
                    countrycode: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                    tags: r.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    ..Station::default()
                })
            })
            .db()?;
        rows.collect::<Result<Vec<_>, _>>().db()
    }

    /// Adds `s` to the favourites (an existing entry keeps its place and gets the new
    /// details).
    pub fn add_radio_favorite(&self, s: &Station, now_unix: i64) -> Result<(), String> {
        self.conn
            .prepare_cached(
                "INSERT INTO radio_favorites(uuid, name, url, codec, bitrate, countrycode, tags, added)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(uuid) DO UPDATE SET name = excluded.name, url = excluded.url,
                   codec = excluded.codec, bitrate = excluded.bitrate,
                   countrycode = excluded.countrycode, tags = excluded.tags",
            )
            .db()?
            .execute(params![
                s.uuid,
                s.name,
                s.stream_url(),
                s.codec,
                i64::from(s.bitrate),
                s.countrycode,
                s.tags,
                now_unix
            ])
            .db()?;
        Ok(())
    }

    pub fn remove_radio_favorite(&self, uuid: &str) -> Result<(), String> {
        self.conn
            .prepare_cached("DELETE FROM radio_favorites WHERE uuid = ?1")
            .db()?
            .execute([uuid])
            .db()?;
        Ok(())
    }

    /// Recently played stations, newest first (at most [`RADIO_RECENT_MAX`]).
    pub fn radio_recent(&self) -> Result<Vec<Station>, String> {
        let mut st = self
            .conn
            .prepare_cached(
                "SELECT uuid, name, url FROM radio_recent ORDER BY played_at DESC, rowid DESC LIMIT ?1",
            )
            .db()?;
        let rows = st
            .query_map([RADIO_RECENT_MAX as i64], |r| {
                let url = r.get::<_, Option<String>>(2)?.unwrap_or_default();
                Ok(Station {
                    uuid: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    hls: crate::radio::icy::is_hls_url(&url),
                    url_resolved: url.clone(),
                    url,
                    ..Station::default()
                })
            })
            .db()?;
        rows.collect::<Result<Vec<_>, _>>().db()
    }

    /// The station (uuid, name) streamed from `url`: a favourite, else a recently
    /// played one (a station item started from a playlist counts as a start too).
    pub fn radio_station_by_url(&self, url: &str) -> Result<Option<(String, String)>, String> {
        for sql in [
            "SELECT uuid, name FROM radio_favorites WHERE url = ?1 LIMIT 1",
            "SELECT uuid, name FROM radio_recent WHERE url = ?1 ORDER BY played_at DESC LIMIT 1",
        ] {
            let found = self
                .conn
                .prepare_cached(sql)
                .db()?
                .query_row([url], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                })
                .optional()
                .db()?;
            if let Some(f) = found.filter(|(uuid, _)| !uuid.is_empty()) {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }

    /// Records a start of station `uuid`, keeping the newest [`RADIO_RECENT_MAX`].
    pub fn add_radio_recent(
        &self,
        uuid: &str,
        name: &str,
        url: &str,
        now_unix: i64,
    ) -> Result<(), String> {
        self.conn
            .prepare_cached(
                "INSERT INTO radio_recent(uuid, name, url, played_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(uuid) DO UPDATE SET name = excluded.name, url = excluded.url,
                   played_at = excluded.played_at",
            )
            .db()?
            .execute(params![uuid, name, url, now_unix])
            .db()?;
        self.conn
            .prepare_cached(
                "DELETE FROM radio_recent WHERE uuid NOT IN
                 (SELECT uuid FROM radio_recent ORDER BY played_at DESC, rowid DESC LIMIT ?1)",
            )
            .db()?
            .execute([RADIO_RECENT_MAX as i64])
            .db()?;
        Ok(())
    }

    /// Preferences › Radio "clear recently played"; returns the rows removed.
    pub fn clear_radio_recent(&self) -> Result<usize, String> {
        self.conn.execute("DELETE FROM radio_recent", []).db()
    }
}

// -- Internals ----------------------------------------------------------------------

/// Short error text for database failures.
trait OrDbErr<T> {
    fn db(self) -> Result<T, String>;
}

impl<T> OrDbErr<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T, String> {
        self.map_err(|e| format!("database error: {e}"))
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn register_functions(conn: &Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("lfold", 1, flags, |ctx| {
        Ok(sql_text(ctx.get_raw(0)).map(|s| query::fold(&s)))
    })?;
    conn.create_scalar_function("lfilename", 1, flags, |ctx| {
        Ok(sql_text(ctx.get_raw(0)).map(|s| query::file_name(&s).to_owned()))
    })?;
    // Never NULL: unknown values give ''.
    conn.create_scalar_function("lkey", 1, flags, |ctx| {
        let text = sql_text(ctx.get_raw(0));
        Ok(group_key(text.as_deref().unwrap_or_default()))
    })
}

/// A function argument as text, borrowed from SQLite where possible (the functions
/// run once per row).
fn sql_text(value: ValueRef<'_>) -> Option<Cow<'_, str>> {
    match value {
        ValueRef::Null => None,
        ValueRef::Integer(n) => Some(Cow::Owned(n.to_string())),
        ValueRef::Real(x) => Some(Cow::Owned(x.to_string())),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(String::from_utf8_lossy(bytes)),
    }
}

fn sql_value(value: &SqlValue) -> Value {
    match value {
        SqlValue::Text(s) => Value::Text(s.clone()),
        SqlValue::Int(n) => Value::Integer(*n),
        SqlValue::Real(x) => Value::Real(*x),
    }
}

/// Switches a file database to WAL (in-memory ones stay "memory"; a no-op once set).
/// The one-time switch of a new file upgrades a read lock, where SQLite answers "busy"
/// at once instead of waiting, so connections racing to create the file retry here.
fn enable_wal(conn: &Connection) -> rusqlite::Result<()> {
    let started = Instant::now();
    loop {
        match conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0)) {
            Ok(_) => return Ok(()),
            Err(e) if is_busy(&e) && started.elapsed() < BUSY_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

fn fts5_compiled(conn: &Connection) -> bool {
    conn.query_row("SELECT sqlite_compileoption_used('ENABLE_FTS5')", [], |r| {
        r.get::<_, i64>(0)
    })
    .is_ok_and(|used| used != 0)
}

fn table_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
}

fn user_version(conn: &Connection) -> rusqlite::Result<i32> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
}

/// Brings the schema to [`SCHEMA_VERSION`], one transaction per step. The version is
/// re-read under the write lock since another connection may have migrated meanwhile.
fn migrate(conn: &mut Connection, fts: bool) -> Result<(), String> {
    migrate_to(conn, fts, SCHEMA_VERSION)
}

/// [`migrate`] up to `target` (at most [`SCHEMA_VERSION`]); a newer database is an
/// error.
fn migrate_to(conn: &mut Connection, fts: bool, target: i32) -> Result<(), String> {
    loop {
        let version = user_version(conn).db()?;
        if version == target {
            return Ok(());
        }
        if !(0..target).contains(&version) {
            return Err(format!("unsupported library database version {version}"));
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .db()?;
        let current = user_version(&tx).db()?;
        if current == version {
            let Some(step) = MIGRATIONS.get(version as usize) else {
                return Err(format!("unsupported library database version {version}"));
            };
            step(&tx, fts).db()?;
            tx.pragma_update(None, "user_version", version + 1).db()?;
            tx.commit().db()?;
        }
    }
}

/// Tests: a library database at schema `version`, as an older Lorem left it (the
/// migrations up to there, with the full-text index and its functions).
#[cfg(test)]
pub(crate) fn create_at_version(path: &Path, version: i32) -> Result<Connection, String> {
    let mut conn = Connection::open(path).db()?;
    register_functions(&conn).db()?;
    migrate_to(&mut conn, true, version)?;
    Ok(conn)
}

fn migrate_v1(tx: &Transaction<'_>, fts: bool) -> rusqlite::Result<()> {
    tx.execute_batch(SCHEMA_V1)?;
    if fts {
        tx.execute_batch(FTS_V1)?;
    }
    Ok(())
}

/// Version 2: the region of a CUE sheet track (README §9) within its image, in ms;
/// `end_ms` NULL = to the end of the file.
fn migrate_v2(tx: &Transaction<'_>, _fts: bool) -> rusqlite::Result<()> {
    tx.execute_batch(
        "ALTER TABLE tracks ADD COLUMN start_ms INTEGER NOT NULL DEFAULT 0;
         ALTER TABLE tracks ADD COLUMN end_ms INTEGER;",
    )
}

/// Version 3: `tracks_path` goes. `UNIQUE(path, subsong)` already indexes the path
/// first (with the column's NOCASE collation, like `tracks_path`), and every lookup
/// and range by path uses that index; a second copy only cost every written row one
/// more index update and the file 14 MB at 150,000 tracks (built afresh; more when
/// it grew row by row). An existing file keeps its size: the freed pages (16 MB and
/// 17 ms at 150,000 tracks) are reused as the library grows, without a VACUUM.
fn migrate_v3(tx: &Transaction<'_>, _fts: bool) -> rusqlite::Result<()> {
    tx.execute_batch("DROP INDEX IF EXISTS tracks_path;")
}

/// Version 4 (Faz 29): the listening history — `plays` and `play_keys`, skip counts
/// on `stats` and the trigger that moves listens with their statistics (see
/// `db/history.rs`). Existing rows keep their values; old statistics get no skips.
fn migrate_v4(tx: &Transaction<'_>, _fts: bool) -> rusqlite::Result<()> {
    tx.execute_batch(history::SCHEMA_V4)
}

/// Version 5 (Faz 32c): the composer (multi-value: its single values go to
/// `track_values` as `composer`) and `tags_version`. Existing rows have no
/// composer and tags version 0, so the next scan reads their files again (see
/// [`TAGS_VERSION`]); that refresh is the upsert of a changed file, which keeps the
/// row's id, `added` time and library flag, and statistics and the listening
/// history are keyed by path, so nothing stored per track is lost.
fn migrate_v5(tx: &Transaction<'_>, _fts: bool) -> rusqlite::Result<()> {
    tx.execute_batch(
        "ALTER TABLE tracks ADD COLUMN composer TEXT;
         ALTER TABLE tracks ADD COLUMN tags_version INTEGER NOT NULL DEFAULT 0;",
    )
}

/// Version 6 (Faz 44): `bpm` (the `BPM` tag, 0.1 steps) and `initial_key` (the
/// standard short form, `Am`). Rows from before read as stale ([`TAGS_VERSION`] 2),
/// so the next scan reads their tags again and fills both. Faz 46: `true_peak`
/// (dBTP), `lra` (LU) and their album values from the ReplayGain scan; no tag holds
/// them, so the upsert of a tag reading leaves them alone ([`Db::set_loudness`]).
fn migrate_v6(tx: &Transaction<'_>, _fts: bool) -> rusqlite::Result<()> {
    tx.execute_batch(
        "ALTER TABLE tracks ADD COLUMN bpm REAL;
         ALTER TABLE tracks ADD COLUMN initial_key TEXT;
         ALTER TABLE tracks ADD COLUMN true_peak REAL;
         ALTER TABLE tracks ADD COLUMN lra REAL;
         ALTER TABLE tracks ADD COLUMN album_true_peak REAL;
         ALTER TABLE tracks ADD COLUMN album_lra REAL;",
    )
}

/// What the ReplayGain scan measured beyond the tags (Faz 46): true peak in dBTP,
/// loudness range in LU, of the track and of its album.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Loudness {
    pub true_peak: Option<f32>,
    pub lra: Option<f32>,
    pub album_true_peak: Option<f32>,
    pub album_lra: Option<f32>,
}

impl Loudness {
    /// The values of `t`.
    pub fn of(t: &TrackInfo) -> Loudness {
        Loudness {
            true_peak: t.true_peak,
            lra: t.lra,
            album_true_peak: t.album_true_peak,
            album_lra: t.album_lra,
        }
    }

    /// Puts the values into `t`.
    pub fn apply(&self, t: &mut TrackInfo) {
        t.true_peak = self.true_peak;
        t.lra = self.lra;
        t.album_true_peak = self.album_true_peak;
        t.album_lra = self.album_lra;
    }
}

fn text_or_null(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}

/// 0 means "unknown" in [`TrackInfo`] and is stored as NULL, which is what the query
/// language's `MISSING` tests.
fn num_or_null(n: u32) -> Option<i64> {
    (n != 0).then_some(i64::from(n))
}

fn to_i64(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn to_u32(n: i64) -> u32 {
    n.clamp(0, i64::from(u32::MAX)) as u32
}

fn to_u16(n: i64) -> u16 {
    n.clamp(0, i64::from(u16::MAX)) as u16
}

fn stats_key(path: &str, subsong: i64) -> String {
    format!("{path}#{subsong}")
}

fn upsert_all(
    conn: &Connection,
    tracks: &[TrackInfo],
    in_library: bool,
    now: i64,
) -> rusqlite::Result<Vec<i64>> {
    let mut upsert = conn.prepare_cached(UPSERT_SQL)?;
    let mut clear = conn.prepare_cached("DELETE FROM track_values WHERE track_id = ?1")?;
    let mut add = conn
        .prepare_cached("INSERT INTO track_values(track_id, field, value) VALUES (?1, ?2, ?3)")?;
    let mut ids = Vec::with_capacity(tracks.len());
    // Faz 47: tracks with external tags are stored with them on top.
    let overlays = external::any(conn)?;
    for t in tracks {
        let overlaid;
        let t = match overlays
            .then(|| external::overlay_for(conn, &t.path, t.subsong))
            .transpose()?
            .flatten()
        {
            Some(o) => {
                let mut c = t.clone();
                crate::library::external::apply(&mut c, &o);
                overlaid = c;
                &overlaid
            }
            None => t,
        };
        let added = if t.added != 0 { t.added } else { now };
        let id: i64 = upsert.query_row(
            params![
                t.path,
                t.subsong,
                to_i64(t.size),
                t.mtime,
                added,
                to_i64(t.duration_ms),
                text_or_null(&t.codec),
                num_or_null(t.bitrate),
                num_or_null(t.samplerate),
                num_or_null(u32::from(t.channels)),
                num_or_null(u32::from(t.bits)),
                t.lossless,
                text_or_null(&t.title),
                text_or_null(&t.artist),
                text_or_null(&t.album_artist),
                text_or_null(&t.album),
                text_or_null(&t.date),
                year_of(&t.date),
                text_or_null(&t.genre),
                num_or_null(t.track_no),
                num_or_null(t.track_total),
                num_or_null(t.disc_no),
                num_or_null(t.disc_total),
                text_or_null(&t.comment),
                t.rg_track_gain.map(f64::from),
                t.rg_track_peak.map(f64::from),
                t.rg_album_gain.map(f64::from),
                t.rg_album_peak.map(f64::from),
                t.has_art,
                t.has_lyrics,
                in_library,
                to_i64(t.start_ms),
                t.end_ms.map(to_i64),
                text_or_null(&t.composer),
                TAGS_VERSION,
                t.bpm.map(f64::from),
                text_or_null(&t.key),
            ],
            |r| r.get(0),
        )?;
        clear.execute([id])?;
        for (field, joined) in [
            ("artist", &t.artist),
            ("album_artist", &t.album_artist),
            ("genre", &t.genre),
            ("composer", &t.composer),
        ] {
            for value in split_values(joined) {
                add.execute(params![id, field, value])?;
            }
        }
        ids.push(id);
    }
    Ok(ids)
}

fn move_all(conn: &Connection, moves: &[(i64, String)]) -> rusqlite::Result<usize> {
    let mut get = conn.prepare_cached("SELECT path, subsong FROM tracks WHERE id = ?1")?;
    let mut evict =
        conn.prepare_cached("DELETE FROM tracks WHERE path = ?1 AND subsong = ?2 AND id <> ?3")?;
    let mut set = conn.prepare_cached("UPDATE tracks SET path = ?2, missing = 0 WHERE id = ?1")?;
    let mut stats = conn.prepare_cached("UPDATE OR REPLACE stats SET key = ?2 WHERE key = ?1")?;
    let overlays = external::any(conn)?;
    let mut moved = 0;
    for (id, new_path) in moves {
        let row = get
            .query_row([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .optional()?;
        let Some((old_path, subsong)) = row else {
            continue;
        };
        evict.execute(params![new_path, subsong, id])?;
        set.execute(params![id, new_path])?;
        if old_path != *new_path {
            stats.execute(params![
                stats_key(&old_path, subsong),
                stats_key(new_path, subsong)
            ])?;
            if overlays {
                external::move_path(conn, &old_path, new_path, Some(to_u32(subsong)))?;
            }
        }
        moved += 1;
    }
    Ok(moved)
}

/// The `where_sql` of a query of plain words ([`query::compile`]'s full-text match).
const WORDS_ONLY: &str = "t.id IN (SELECT rowid FROM tracks_fts WHERE tracks_fts MATCH ?)";

/// How a search's rows, which its statement returns in library order, still have to
/// be ordered (see [`Db::search_ids`]).
#[derive(Clone, Copy)]
enum Outside {
    /// By the sort column, an extra last column; descending if set.
    Column(query::SortColumn, bool),
    /// Shuffled (`random`): no sort by `RANDOM()` in SQL.
    Shuffle,
}

/// `None`: the statement returns the rows in their final order.
type SortOutside = Option<Outside>;

/// The search statement selecting `columns`, and how its rows still have to be
/// sorted. The planner cannot know how many rows a filter keeps, and guessing wrong
/// costs several times the right plan, so the shape is chosen here:
/// * everything, or plain words, in library order (also before a sort by a field
///   outside SQL): walk the partial `tracks_library` index, which needs no sort and
///   bounds the cost by the library size (150,000 tracks: ~20 ms, one-letter
///   prefixes included);
/// * anything else: hide that index (a unary `+` keeps the filter from implying the
///   index's `WHERE`), so the filter uses its own index and the matches are sorted.
fn search_sql(
    columns: &str,
    q: &Compiled,
    order: Option<(&str, bool)>,
) -> Result<(String, SortOutside), String> {
    let (columns, order, key) = match order {
        None => (columns.to_owned(), LIBRARY_ORDER.to_owned(), None),
        Some((field, descending)) => match query::sort_column(field) {
            Some(col) => (
                format!("{columns}, {}", col.expr),
                LIBRARY_ORDER.to_owned(),
                Some(Outside::Column(col, descending)),
            ),
            None if query::sort_is_random(field) => (
                columns.to_owned(),
                LIBRARY_ORDER.to_owned(),
                Some(Outside::Shuffle),
            ),
            None => return Err(format!("unknown sort field: {field}")),
        },
    };
    let walk = order == LIBRARY_ORDER && (q.where_sql == "1" || q.where_sql == WORDS_ONLY);
    let (index, filter) = if walk {
        (
            " INDEXED BY tracks_library",
            "t.in_library = 1 AND t.missing = 0",
        )
    } else {
        ("", "+t.in_library = 1 AND +t.missing = 0")
    };
    Ok((
        format!(
            "SELECT {columns} FROM tracks t{index} LEFT JOIN stats s \
             ON s.key = t.path || '#' || t.subsong WHERE {filter} AND ({}) ORDER BY {order}",
            q.where_sql
        ),
        key,
    ))
}

/// A sort value as SQLite orders it: NULL, then numbers, then text (byte order,
/// as the BINARY collation), then blobs. Text and blob bytes live in [`SortKeys`].
#[derive(Clone, Copy, Debug)]
enum SortValue {
    Null,
    Int(i64),
    Real(f64),
    Text(u32, u32),
    Blob(u32, u32),
}

impl SortValue {
    /// SQLite's type order: NULL, numbers, text, blobs.
    fn class(self) -> usize {
        match self {
            SortValue::Null => 0,
            SortValue::Int(_) | SortValue::Real(_) => 1,
            SortValue::Text(..) => 2,
            SortValue::Blob(..) => 3,
        }
    }
}

/// The sort values of a search's rows, their text in one string.
#[derive(Default)]
struct SortKeys {
    values: Vec<SortValue>,
    bytes: Vec<u8>,
}

impl SortKeys {
    /// Adds the next row's value of `col`: folded columns store text values (and
    /// numbers, as `lfold()` turns them into text) folded, as `lfold()` returns them,
    /// file names as `lfold(lfilename())` does.
    fn push(&mut self, v: ValueRef<'_>, col: query::SortColumn) {
        let value = match v {
            ValueRef::Null => SortValue::Null,
            v if col.folded => {
                let start = self.bytes.len();
                let v = match v {
                    // Only the file name needs converting from UTF-8.
                    ValueRef::Text(path) if col.file_name => ValueRef::Text(file_name_bytes(path)),
                    v => v,
                };
                match v {
                    // What `fold_into` makes of ASCII, without checking it twice.
                    ValueRef::Text(b) if b.is_ascii() => {
                        self.bytes.extend(b.iter().map(u8::to_ascii_lowercase));
                    }
                    v => self.push_folded(v, col),
                }
                SortValue::Text(start as u32, (self.bytes.len() - start) as u32)
            }
            ValueRef::Integer(n) => SortValue::Int(n),
            ValueRef::Real(x) => SortValue::Real(x),
            ValueRef::Text(b) => {
                let start = self.bytes.len();
                self.bytes.extend_from_slice(b);
                SortValue::Text(start as u32, b.len() as u32)
            }
            ValueRef::Blob(b) => {
                let start = self.bytes.len();
                self.bytes.extend_from_slice(b);
                SortValue::Blob(start as u32, b.len() as u32)
            }
        };
        self.values.push(value);
    }

    /// Appends the folded text of `v` (a number as its text; NULL appends nothing).
    fn push_folded(&mut self, v: ValueRef<'_>, col: query::SortColumn) {
        if let Some(text) = sql_text(v) {
            let text = if col.file_name {
                query::file_name(&text)
            } else {
                &text
            };
            query::fold_into(text, &mut self.bytes);
        }
    }

    /// These values (read in another order, `scan_ids[i]` the row of value `i`) in
    /// the order of `ids`; `None` when one of `ids` has no value.
    fn by_rank(self, ids: &[i64], scan_ids: &[i64]) -> Option<SortKeys> {
        let ranks = Ranks::new(ids);
        let mut values: Vec<Option<SortValue>> = vec![None; ids.len()];
        for (&id, &v) in scan_ids.iter().zip(&self.values) {
            if let Some(slot) = ranks.get(id).and_then(|rank| values.get_mut(rank)) {
                *slot = Some(v);
            }
        }
        Some(SortKeys {
            values: values.into_iter().collect::<Option<Vec<_>>>()?,
            bytes: self.bytes,
        })
    }

    /// Numbers as SQLite compares them (an integer against a real numerically).
    fn cmp(&self, a: SortValue, b: SortValue) -> Ordering {
        use SortValue::*;
        match (a, b) {
            (Int(x), Int(y)) => x.cmp(&y),
            (Int(x), Real(y)) => cmp_int_real(x, y),
            (Real(x), Int(y)) => cmp_int_real(y, x).reverse(),
            (Real(x), Real(y)) => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            _ => a.class().cmp(&b.class()),
        }
    }

    fn bytes_of(&self, v: SortValue) -> &[u8] {
        match v {
            SortValue::Text(start, len) | SortValue::Blob(start, len) => self
                .bytes
                .get(start as usize..start as usize + len as usize)
                .unwrap_or_default(),
            _ => &[],
        }
    }

    /// Row indices sorted by value, ties in the order the rows came (library order),
    /// descending too. Each type class is sorted on its own; integers and text sort
    /// as integer keys that end in the row, so that most of the work is sorting
    /// plain integers and every tie keeps the row order.
    fn order(&self, descending: bool) -> Vec<usize> {
        let mut classes: [Vec<u32>; 4] = Default::default();
        for (i, v) in self.values.iter().enumerate() {
            classes[v.class()].push(i as u32);
        }
        let mut out = Vec::with_capacity(self.values.len());
        for class in 0..4 {
            let class = if descending { 3 - class } else { class };
            let rows = &mut classes[class];
            match class {
                1 => self.sort_numbers(rows, descending),
                2 | 3 => self.sort_bytes(rows, descending),
                // NULLs are all equal.
                _ => {}
            }
            out.extend(rows.iter().map(|&r| r as usize));
        }
        out
    }

    /// Sorts the rows of numbers: integers as (order-preserving key, row); with a real
    /// among them, by comparison (rare: no column holds reals).
    fn sort_numbers(&self, rows: &mut [u32], descending: bool) {
        let keys: Option<Vec<u128>> = rows
            .iter()
            .map(|&r| match self.values[r as usize] {
                SortValue::Int(x) => {
                    let key = (x as u64) ^ (1 << 63);
                    let key = if descending { !key } else { key };
                    Some(u128::from(key) << 64 | u128::from(r))
                }
                _ => None,
            })
            .collect();
        match keys {
            Some(mut keys) => {
                keys.sort_unstable();
                for (slot, key) in rows.iter_mut().zip(keys) {
                    *slot = key as u32;
                }
            }
            None => rows.sort_unstable_by(|&a, &b| {
                let o = self.cmp(self.values[a as usize], self.values[b as usize]);
                let o = if descending { o.reverse() } else { o };
                o.then(a.cmp(&b))
            }),
        }
    }

    /// The bytes of row `r`'s value from `depth` on.
    fn rest(&self, r: u32, depth: usize) -> &[u8] {
        self.bytes_of(self.values[r as usize])
            .get(depth..)
            .unwrap_or_default()
    }

    /// Sorts the rows of text (or blob) values by their bytes, 8 at a time: a run of
    /// rows sorts by (next 8 bytes, how many bytes are left up to 9, row), and runs
    /// that still agree with bytes left go on 8 bytes further. Bytes past the end
    /// count as zero, the count of bytes left puts a value before its extensions.
    /// Bytes every row of a run shares are skipped first (paths share long prefixes).
    fn sort_bytes(&self, rows: &mut [u32], descending: bool) {
        let mut keys: Vec<u128> = Vec::with_capacity(rows.len());
        let mut work = vec![(0, rows.len(), 0)];
        while let Some((start, end, depth)) = work.pop() {
            let run = &mut rows[start..end];
            let Some((&head, tail)) = run.split_first() else {
                continue;
            };
            let first = self.rest(head, depth);
            let mut shared = first.len();
            for &r in tail {
                shared = common_prefix(&first[..shared], self.rest(r, depth));
                if shared == 0 {
                    break;
                }
            }
            let depth = depth + shared;
            keys.clear();
            keys.extend(run.iter().map(|&r| {
                let rest = self.rest(r, depth);
                let mut chunk = [0u8; 8];
                let n = rest.len().min(8);
                chunk[..n].copy_from_slice(&rest[..n]);
                let (chunk, left) = (u64::from_be_bytes(chunk), rest.len().min(9) as u64);
                let (chunk, left) = if descending {
                    (!chunk, 9 - left)
                } else {
                    (chunk, left)
                };
                u128::from(chunk) << 64 | u128::from(left) << 32 | u128::from(r)
            }));
            keys.sort_unstable();
            for (slot, key) in run.iter_mut().zip(&keys) {
                *slot = *key as u32;
            }
            // Equal (chunk, left) with more than 8 bytes left: on to the next 8.
            let more: u128 = if descending { 0 } else { 9 };
            let mut i = 0;
            while i < keys.len() {
                let head = keys[i] >> 32;
                let mut j = i + 1;
                while j < keys.len() && keys[j] >> 32 == head {
                    j += 1;
                }
                if j - i > 1 && (head & 0xFFFF_FFFF) == more {
                    work.push((start + i, start + j, depth + 8));
                }
                i = j;
            }
        }
    }
}

/// How many leading bytes `a` and `b` share.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut i = 0;
    while i + 8 <= n && a[i..i + 8] == b[i..i + 8] {
        i += 8;
    }
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// The part of a path's bytes after its last `\` or `/` (what [`query::file_name`]
/// keeps; a separator is never part of a longer UTF-8 sequence).
fn file_name_bytes(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'\\' || b == b'/') {
        Some(at) => &path[at + 1..],
        None => path,
    }
}

/// Hashes statistics keys (paths) 8 bytes per step, several times faster than the
/// default hasher on 80-byte keys; the keys are the database's, not an attacker's.
#[derive(Default)]
struct KeyHasher(u64);

impl std::hash::Hasher for KeyHasher {
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517C_C1B7_2722_0A95;
        let mut h = self.0;
        let mut words = bytes.chunks_exact(8);
        for w in &mut words {
            let mut b = [0u8; 8];
            b.copy_from_slice(w);
            h = (h.rotate_left(5) ^ u64::from_le_bytes(b)).wrapping_mul(K);
        }
        for &b in words.remainder() {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    fn finish(&self) -> u64 {
        (self.0 ^ (self.0 >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
    }
}

/// The places of ids in a list (each id once), for merging the rows of another
/// statement: an array by id when the ids are dense enough (rowids usually are),
/// else a map.
enum Ranks {
    Dense(Vec<u32>),
    Sparse(HashMap<i64, u32>),
}

impl Ranks {
    fn new(ids: &[i64]) -> Ranks {
        let (min, max) = ids
            .iter()
            .fold((0, 0), |(lo, hi), &id| (id.min(lo), id.max(hi)));
        if min >= 0 && max as u64 <= ids.len() as u64 * 4 + 4096 {
            let mut at = vec![u32::MAX; max as usize + 1];
            for (rank, &id) in ids.iter().enumerate() {
                at[id as usize] = rank as u32;
            }
            Ranks::Dense(at)
        } else {
            Ranks::Sparse(
                ids.iter()
                    .enumerate()
                    .map(|(rank, &id)| (id, rank as u32))
                    .collect(),
            )
        }
    }

    fn get(&self, id: i64) -> Option<usize> {
        let rank = match self {
            Ranks::Dense(at) => *at.get(usize::try_from(id).ok()?)?,
            Ranks::Sparse(map) => *map.get(&id)?,
        };
        (rank != u32::MAX).then_some(rank as usize)
    }
}

/// `ids` in `order` (indices into `ids`).
fn in_order(ids: &[i64], order: &[usize]) -> Vec<i64> {
    order.iter().filter_map(|&i| ids.get(i).copied()).collect()
}

/// Reads the sort values of every track for [`Db::sorted_walk_ids`], in whatever
/// order is cheapest, with their ids.
#[derive(Clone, Copy)]
struct SortValues {
    col: query::SortColumn,
    /// `col` is a statistics column (an expression over `s`).
    stats: bool,
}

impl SortValues {
    /// `SELECT id, value FROM tracks`: SQLite takes the smallest covering index
    /// (album, track, genre, year, path) or one pass over the table. A statistics
    /// value comes from the whole (small) `stats` table read into a map by key, the
    /// key `path#subsong` from the path index, instead of a join lookup per track; a
    /// track without statistics takes `col` over NULL statistics, as the join gives.
    fn read(self, conn: &Connection) -> rusqlite::Result<(Vec<i64>, SortKeys)> {
        let (col, expr) = (self.col, self.col.expr);
        let (mut ids, mut keys) = (Vec::new(), SortKeys::default());
        if !self.stats {
            let mut stmt = conn.prepare_cached(&format!("SELECT t.id, {expr} FROM tracks t"))?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                ids.push(r.get(0)?);
                keys.push(r.get_ref(1)?, col);
            }
            return Ok((ids, keys));
        }
        let none: Value = conn.query_row(
            &format!(
                "SELECT {expr} FROM (SELECT NULL AS key, NULL AS play_count, \
                 NULL AS first_played, NULL AS last_played, NULL AS rating) s"
            ),
            [],
            |r| r.get(0),
        )?;
        let mut stats: HashMap<Vec<u8>, Value, BuildHasherDefault<KeyHasher>> = HashMap::default();
        {
            let mut stmt = conn.prepare_cached(&format!("SELECT s.key, {expr} FROM stats s"))?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                // The join compares text keys only (NULL and blobs never match).
                if let ValueRef::Text(key) = r.get_ref(0)? {
                    stats.insert(key.to_vec(), r.get(1)?);
                }
            }
        }
        let mut stmt =
            conn.prepare_cached("SELECT t.id, t.path || '#' || t.subsong FROM tracks t")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            ids.push(r.get(0)?);
            let value = match r.get_ref(1)? {
                ValueRef::Text(key) => stats.get(key).unwrap_or(&none),
                _ => &none,
            };
            keys.push(ValueRef::from(value), col);
        }
        Ok((ids, keys))
    }
}

/// [`SortValues::read`] on the side connection of the database at `path`, opened on
/// first use; `None` when it cannot be opened or read (the caller reads on its own).
fn side_values(
    side: &Mutex<Option<Connection>>,
    path: &Path,
    values: SortValues,
) -> Option<(Vec<i64>, SortKeys)> {
    let mut side = side.lock().ok()?;
    if side.is_none() {
        *side = open_side(path).ok();
    }
    values.read(side.as_ref()?).ok()
}

/// The side connection: read-only, with the functions, and a small page cache since
/// it only scans (each page is read once per scan).
fn open_side(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    register_functions(&conn)?;
    conn.execute_batch(
        "PRAGMA query_only = 1; PRAGMA cache_size = -256; PRAGMA temp_store = FILE; \
         PRAGMA mmap_size = 0;",
    )?;
    Ok(conn)
}

/// Changes on each commit of another connection (`PRAGMA data_version`).
fn data_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA data_version", [], |r| r.get(0))
}

/// Puts `items` in `order` (`order[k]`: the index of the item that goes to place `k`)
/// in place, following the permutation's cycles.
fn permute<T>(items: &mut [T], mut order: Vec<usize>) {
    const DONE: usize = usize::MAX;
    for start in 0..order.len() {
        if order[start] == DONE {
            continue;
        }
        let mut k = start;
        while order[k] != start {
            let from = order[k];
            if from >= items.len() {
                break;
            }
            items.swap(k, from);
            order[k] = DONE;
            k = from;
        }
        order[k] = DONE;
    }
}

/// Shuffles `items` (Fisher–Yates; seeded by the clock and a call counter, so that
/// two searches in the same instant differ), as `ORDER BY RANDOM()` would order them
/// but without SQLite's sorter (150,000 rows: ~40 ms of it).
fn shuffle<T>(items: &mut [T]) {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mut state = nanos ^ CALLS.fetch_add(1, AtomicOrdering::Relaxed).rotate_right(17);
    // SplitMix64.
    let mut next = move || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    for i in (1..items.len()).rev() {
        items.swap(i, (next() % (i as u64 + 1)) as usize);
    }
}

/// An integer against a real, numerically (as SQLite compares them).
fn cmp_int_real(i: i64, r: f64) -> Ordering {
    if r.is_nan() {
        // SQLite: NaN is stored as NULL, which never reaches here.
        return Ordering::Greater;
    }
    if r >= i64::MAX as f64 {
        return Ordering::Less;
    }
    if r < i64::MIN as f64 {
        return Ordering::Greater;
    }
    let t = r.trunc() as i64;
    match i.cmp(&t) {
        Ordering::Equal => (i as f64 - t as f64)
            .partial_cmp(&(r - t as f64))
            .unwrap_or(Ordering::Equal),
        o => o,
    }
}

// -- Library tree -------------------------------------------------------------------

/// The library tree's grouping key of a value, as `library::tree` groups its nodes:
/// [`query::fold`] of the trimmed text (`""` = unknown). Also the `lkey()` SQL function.
fn group_key(value: &str) -> String {
    query::fold(value.trim())
}

/// A grouping level of an album view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Genre,
    Artist,
    Album,
    Year,
}

/// The levels of an album view, outermost first (none for Folder).
fn view_levels(view: View) -> &'static [Level] {
    match view {
        View::ArtistAlbum => &[Level::Artist, Level::Album],
        View::GenreArtistAlbum => &[Level::Genre, Level::Artist, Level::Album],
        View::YearAlbum => &[Level::Year, Level::Album],
        View::Folder => &[],
    }
}

/// The stored spellings of one grouped value with their track counts.
#[derive(Default)]
struct Spellings(Vec<(String, u32)>);

impl Spellings {
    fn add(&mut self, spelling: &str, tracks: u32) {
        match self.0.iter().position(|(s, _)| s == spelling) {
            Some(i) => self.0[i].1 = self.0[i].1.saturating_add(tracks),
            None => self.0.push((spelling.to_owned(), tracks)),
        }
    }

    /// The most frequent spelling, ties going to the first in byte order; `known`
    /// skips blank ones. `""` when there is none.
    fn best(&self, known: bool) -> &str {
        let mut best: Option<&(String, u32)> = None;
        for e in &self.0 {
            if known && e.0.trim().is_empty() {
                continue;
            }
            if best.is_none_or(|b| e.1 > b.1 || (e.1 == b.1 && e.0 < b.0)) {
                best = Some(e);
            }
        }
        best.map_or("", |(s, _)| s.as_str())
    }

    fn tracks(&self) -> u32 {
        self.0.iter().fold(0, |sum, (_, n)| sum.saturating_add(*n))
    }
}

/// A node of an album view while its rows are merged.
#[derive(Default)]
struct AlbumGroup {
    spellings: Spellings,
    /// Leaves only, as are the fields below.
    tracks: u32,
    year: Option<i64>,
    artists: Spellings,
}

/// The statement of `album_entries` with its number of levels. Columns: the levels,
/// the track count, the smallest year, then (Year › Album) the artist. No index has the
/// stored values in order and the year is only in the table, so it is scanned once and
/// the groups sorted.
fn album_sql(view: View) -> (usize, String) {
    let library = "FROM tracks t NOT INDEXED WHERE t.in_library = 1 AND t.missing = 0";
    match view {
        View::GenreArtistAlbum => (
            3,
            format!(
                "SELECT t.genre, {TREE_ARTIST}, t.album, COUNT(*), MIN(t.year) {library} \
                 GROUP BY 1, 2, 3"
            ),
        ),
        View::YearAlbum => (
            2,
            format!(
                "SELECT t.year, t.album, COUNT(*), MIN(t.year), {TREE_ARTIST} {library} \
                 GROUP BY 1, 2, 5"
            ),
        ),
        View::ArtistAlbum | View::Folder => (
            2,
            format!("SELECT {TREE_ARTIST}, t.album, COUNT(*), MIN(t.year) {library} GROUP BY 1, 2"),
        ),
    }
}

/// [`Db::tree_entries`] for the album views. SQL groups the library rows by their stored
/// values; those groups merge here by key, so each level can show its most frequent
/// spelling.
fn album_entries(conn: &Connection, view: View) -> Result<Vec<Entry>, String> {
    let (depth, sql) = album_sql(view);
    let artist_column = (view == View::YearAlbum).then_some(depth + 2);
    // Keyed by the keys of the levels down to the node.
    let mut groups: HashMap<Vec<String>, AlbumGroup> = HashMap::new();
    let mut stmt = conn.prepare_cached(&sql).db()?;
    let mut rows = stmt.query([]).db()?;
    while let Some(row) = rows.next().db()? {
        let tracks = to_u32(row.get::<_, Option<i64>>(depth).db()?.unwrap_or(0));
        let year: Option<i64> = row.get(depth + 1).db()?;
        let mut key = Vec::with_capacity(depth);
        for level in 0..depth {
            let value = sql_text(row.get_ref(level).db()?).unwrap_or_default();
            key.push(group_key(&value));
            let group = groups.entry(key.clone()).or_default();
            group.spellings.add(&value, tracks);
            if level + 1 == depth {
                group.tracks = group.tracks.saturating_add(tracks);
                group.year = match (group.year, year) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                if let Some(column) = artist_column {
                    let artist = sql_text(row.get_ref(column).db()?).unwrap_or_default();
                    group.artists.add(&artist, tracks);
                }
            }
        }
    }
    let spelling = |key: &[String]| -> String {
        match key.last() {
            Some(last) if !last.is_empty() => groups
                .get(key)
                .map_or("", |g| g.spellings.best(false))
                .to_owned(),
            _ => String::new(),
        }
    };
    let mut entries = Vec::new();
    for (key, group) in &groups {
        if key.len() < depth {
            continue;
        }
        let path = (1..=depth).map(|n| spelling(&key[..n])).collect();
        let detail = match artist_column {
            Some(_) => group.artists.best(true).to_owned(),
            None => group.year.map(|y| y.to_string()).unwrap_or_default(),
        };
        entries.push(Entry {
            path,
            detail,
            tracks: group.tracks,
        });
    }
    Ok(entries)
}

/// [`Db::tree_entries`] for the Folder view: the library paths are grouped by directory
/// here (consecutive rows mostly share one).
fn folder_entries(conn: &Connection, mut roots: Vec<String>) -> Result<Vec<Entry>, String> {
    // Deepest first, so that nested library folders win.
    roots.sort_by_key(|r| std::cmp::Reverse(folder_base(r).len()));
    // ASCII-lowercased directory → its spellings.
    let mut dirs: HashMap<String, Spellings> = HashMap::new();
    let mut add = |dir: &str, tracks: u32| {
        dirs.entry(dir.to_ascii_lowercase())
            .or_default()
            .add(dir, tracks);
    };
    let mut run: Option<(String, u32)> = None;
    {
        let mut stmt = conn
            .prepare_cached("SELECT path FROM tracks WHERE in_library = 1 AND missing = 0")
            .db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(row) = rows.next().db()? {
            let Some(path) = sql_text(row.get_ref(0).db()?) else {
                continue;
            };
            let Some(cut) = path.rfind('\\') else {
                continue;
            };
            let dir = &path[..cut];
            match &mut run {
                Some((d, n)) if d.as_str() == dir => *n += 1,
                _ => {
                    if let Some((d, n)) = run.replace((dir.to_owned(), 1)) {
                        add(&d, n);
                    }
                }
            }
        }
    }
    if let Some((d, n)) = run {
        add(&d, n);
    }
    let mut entries = Vec::with_capacity(dirs.len());
    for spellings in dirs.values() {
        let dir = spellings.best(false);
        let found = roots
            .iter()
            .find_map(|root| path_below(dir, root).map(|below| (root, below)));
        let Some((root, below)) = found else {
            continue;
        };
        let mut path = vec![root.clone()];
        if !below.is_empty() {
            path.extend(below.split('\\').map(str::to_owned));
        }
        entries.push(Entry {
            path,
            detail: String::new(),
            tracks: spellings.tracks(),
        });
    }
    Ok(entries)
}

/// The part of directory `dir` below the library folder `root` — `""` for the folder
/// itself — or `None` when `dir` lies outside it.
fn path_below<'a>(dir: &'a str, root: &str) -> Option<&'a str> {
    let base = folder_base(root);
    if dir.eq_ignore_ascii_case(base) {
        Some("")
    } else if is_under(dir, root) {
        dir.get(base.len() + 1..)
    } else {
        None
    }
}

/// The folder a Folder-view node stands for: the library folder, then the sub-folder
/// names joined with `\`. `None` without a library folder.
fn folder_of(values: &[String]) -> Option<String> {
    let (root, names) = values.split_first()?;
    let mut folder = normalize_path(root);
    if folder.is_empty() {
        return None;
    }
    for name in names {
        if !folder.ends_with('\\') {
            folder.push('\\');
        }
        folder.push_str(name);
    }
    Some(normalize_path(&folder))
}

/// The statement of [`Db::tracks_for`]: conditions on the library tracks, with how the
/// rows are found.
struct TrackFilter {
    /// Walk `tracks_library`: library order without a sort, and the artist, album and
    /// path are read from the index. Otherwise another index finds the rows (the
    /// genre's or the year's), which are then sorted.
    walk: bool,
    conds: Vec<String>,
    args: Vec<Value>,
}

impl TrackFilter {
    fn sql(&self) -> String {
        let (index, filter) = if self.walk {
            (
                " INDEXED BY tracks_library",
                "t.in_library = 1 AND t.missing = 0",
            )
        } else {
            // As in `search_sql`, a unary `+` hides `tracks_library`.
            ("", "+t.in_library = 1 AND +t.missing = 0")
        };
        let mut sql = format!(
            "SELECT {TRACK_COLUMNS} FROM tracks t{index} LEFT JOIN stats s \
             ON s.key = t.path || '#' || t.subsong WHERE {filter}"
        );
        for cond in &self.conds {
            sql.push_str(" AND ");
            sql.push_str(cond);
        }
        sql.push_str(" ORDER BY ");
        sql.push_str(LIBRARY_ORDER);
        sql
    }
}

/// The statement selecting the tracks of the tree node `values` in `view`; `None` when
/// no track can match.
fn pick_filter(
    conn: &Connection,
    view: View,
    values: &[String],
) -> Result<Option<TrackFilter>, String> {
    let mut filter = TrackFilter {
        walk: true,
        conds: Vec::new(),
        args: Vec::new(),
    };
    if values.is_empty() {
        return Ok(Some(filter));
    }
    if view == View::Folder {
        let Some(folder) = folder_of(values) else {
            return Ok(None);
        };
        let (lo, hi) = bounds(&folder);
        filter
            .conds
            .push("(t.path = ? OR (t.path >= ? AND t.path < ?))".to_owned());
        filter.args.extend([folder, lo, hi].map(Value::Text));
        return Ok(Some(filter));
    }
    let levels = view_levels(view);
    let Some(picked) = levels.get(..values.len()) else {
        return Ok(None);
    };
    // The most selective level finds the rows: the artist through `tracks_library`,
    // else the genre or the year through its own index.
    let by_artist = picked.contains(&Level::Artist);
    filter.walk = by_artist;
    for (&level, value) in picked.iter().zip(values) {
        let key = group_key(value);
        let args = &mut filter.args;
        let cond = match level {
            Level::Artist => spellings_in(conn, ARTIST_SPELLINGS, TREE_ARTIST, true, &key, args)?,
            Level::Genre if !by_artist => {
                spellings_in(conn, GENRE_SPELLINGS, "t.genre", false, &key, args)?
            }
            Level::Genre => Some(key_eq("t.genre", key, args)),
            Level::Album => Some(key_eq("t.album", key, args)),
            Level::Year if key.is_empty() => Some("t.year IS NULL".to_owned()),
            Level::Year => key.parse::<i64>().ok().map(|year| {
                args.push(Value::Integer(year));
                "t.year = ?".to_owned()
            }),
        };
        match cond {
            Some(cond) => filter.conds.push(cond),
            None => return Ok(None),
        }
    }
    Ok(Some(filter))
}

/// `lkey(column) = key`.
fn key_eq(column: &str, key: String, args: &mut Vec<Value>) -> String {
    args.push(Value::Text(key));
    format!("lkey({column}) = ?")
}

/// `expr` limited to the stored values whose key is `key`. `list` gives one row per
/// stored spelling, or per NOCASE class when `nocase`, so that the condition is an
/// index lookup instead of a key computed for every row; a NULL row means `IS NULL`.
/// `None` when no value has the key.
fn spellings_in(
    conn: &Connection,
    list: &str,
    expr: &str,
    nocase: bool,
    key: &str,
    args: &mut Vec<Value>,
) -> Result<Option<String>, String> {
    let mut null = false;
    let mut found = Vec::new();
    {
        let mut stmt = conn.prepare_cached(list).db()?;
        let mut rows = stmt.query([]).db()?;
        while let Some(row) = rows.next().db()? {
            match sql_text(row.get_ref(0).db()?) {
                None => null |= key.is_empty(),
                Some(v) if group_key(&v) == key => found.push(v.into_owned()),
                Some(_) => {}
            }
        }
    }
    let mut parts = Vec::new();
    if null {
        parts.push(format!("{expr} IS NULL"));
    }
    if !found.is_empty() {
        let collate = if nocase { " COLLATE NOCASE" } else { "" };
        let marks = vec!["?"; found.len()].join(", ");
        parts.push(format!("{expr}{collate} IN ({marks})"));
        args.extend(found.into_iter().map(Value::Text));
    }
    Ok(match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(format!("({})", parts.join(" OR "))),
    })
}

fn track_from_row(r: &Row<'_>) -> rusqlite::Result<(i64, TrackInfo)> {
    let text = |i: usize| -> rusqlite::Result<String> {
        Ok(r.get::<_, Option<String>>(i)?.unwrap_or_default())
    };
    let int = |i: usize| -> rusqlite::Result<i64> { Ok(r.get::<_, Option<i64>>(i)?.unwrap_or(0)) };
    let real = |i: usize| -> rusqlite::Result<Option<f32>> {
        Ok(r.get::<_, Option<f64>>(i)?.map(|v| v as f32))
    };
    let track = TrackInfo {
        id: 0,
        path: text(1)?,
        subsong: to_u32(int(2)?),
        size: int(3)?.max(0) as u64,
        mtime: int(4)?,
        added: int(5)?,
        duration_ms: int(6)?.max(0) as u64,
        codec: text(7)?,
        bitrate: to_u32(int(8)?),
        samplerate: to_u32(int(9)?),
        channels: to_u16(int(10)?),
        bits: to_u16(int(11)?),
        lossless: int(12)? != 0,
        title: text(13)?,
        artist: text(14)?,
        album_artist: text(15)?,
        album: text(16)?,
        date: text(17)?,
        genre: text(18)?,
        track_no: to_u32(int(19)?),
        track_total: to_u32(int(20)?),
        disc_no: to_u32(int(21)?),
        disc_total: to_u32(int(22)?),
        comment: text(23)?,
        rg_track_gain: real(24)?,
        rg_track_peak: real(25)?,
        rg_album_gain: real(26)?,
        rg_album_peak: real(27)?,
        has_art: int(28)? != 0,
        has_lyrics: int(29)? != 0,
        play_count: to_u32(int(30)?),
        last_played: int(31)?,
        rating: int(32)?.clamp(0, 5) as u8,
        start_ms: int(33)?.max(0) as u64,
        end_ms: r.get::<_, Option<i64>>(34)?.map(|v| v.max(0) as u64),
        skip_count: to_u32(int(35)?),
        composer: text(36)?,
        bpm: real(37)?,
        key: text(38)?,
        true_peak: real(39)?,
        lra: real(40)?,
        album_true_peak: real(41)?,
        album_lra: real(42)?,
        ..TrackInfo::default()
    };
    Ok((r.get(0)?, track))
}

/// `path#subsong` with the path in ASCII lower case and the subsong as a number: the
/// same for every spelling of a key that the path column's NOCASE comparison joins
/// (see [`Db::stats_for_many`]).
fn any_case_key(key: &str) -> Option<String> {
    let (path, subsong) = key.rsplit_once('#')?;
    let subsong = subsong.parse::<u32>().ok()?;
    Some(format!("{}#{subsong}", path.to_ascii_lowercase()))
}

fn stats_from_row(r: &Row<'_>) -> rusqlite::Result<Stats> {
    let int = |i: usize| -> rusqlite::Result<i64> { Ok(r.get::<_, Option<i64>>(i)?.unwrap_or(0)) };
    Ok(Stats {
        play_count: to_u32(int(0)?),
        first_played: int(1)?,
        last_played: int(2)?,
        rating: int(3)?.clamp(0, 5) as u8,
        skip_count: to_u32(int(4)?),
    })
}

fn state_from_row(r: &Row<'_>) -> rusqlite::Result<RowState> {
    let int = |i: usize, missing: i64| -> rusqlite::Result<i64> {
        Ok(r.get::<_, Option<i64>>(i)?.unwrap_or(missing))
    };
    Ok(RowState {
        id: r.get(0)?,
        path: r.get(1)?,
        subsong: to_u32(int(2, 0)?),
        size: int(3, -1)?,
        mtime: int(4, -1)?,
        in_library: int(5, 0)? != 0,
        missing: int(6, 0)? != 0,
        stale_tags: int(7, 0)? < TAGS_VERSION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::query::compile;
    use std::path::PathBuf;

    fn station(uuid: &str, name: &str, url: &str) -> Station {
        Station {
            uuid: uuid.into(),
            name: name.into(),
            url: url.into(),
            codec: "MP3".into(),
            bitrate: 128,
            countrycode: "TR".into(),
            tags: "jazz,night".into(),
            ..Station::default()
        }
    }

    #[test]
    fn radio_favorites_and_recent() {
        let db = mem();
        assert!(db.radio_favorites().expect("favs").is_empty());
        let a = station("a", "Alpha", "http://a.example/stream");
        let mut b = station("b", "Beta", "http://b.example/live.m3u8");
        b.url_resolved = "http://b.example/live.m3u8".into();
        db.add_radio_favorite(&a, NOW).expect("add a");
        db.add_radio_favorite(&b, NOW + 1).expect("add b");
        // Updating keeps the place.
        let mut a2 = a.clone();
        a2.name = "Alpha FM".into();
        db.add_radio_favorite(&a2, NOW + 5).expect("update a");
        let favs = db.radio_favorites().expect("favs");
        assert_eq!(
            favs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["Alpha FM", "Beta"]
        );
        assert_eq!(favs[0].stream_url(), "http://a.example/stream");
        assert_eq!((favs[0].bitrate, favs[0].codec.as_str()), (128, "MP3"));
        assert_eq!(favs[0].tags, "jazz,night");
        assert!(!favs[0].hls);
        assert!(favs[1].hls, "HLS by URL");
        db.remove_radio_favorite("a").expect("remove");
        assert_eq!(db.radio_favorites().expect("favs").len(), 1);

        for i in 0..(RADIO_RECENT_MAX as i64 + 5) {
            let id = format!("s{i}");
            db.add_radio_recent(&id, &id, "http://x.example/", NOW + i)
                .expect("recent");
        }
        db.add_radio_recent("s3", "Three", "http://3.example/", NOW + 1000)
            .expect("again");
        let recent = db.radio_recent().expect("recent");
        assert_eq!(recent.len(), RADIO_RECENT_MAX);
        assert_eq!(recent[0].uuid, "s3");
        assert_eq!(recent[0].name, "Three");
        assert_eq!(recent[1].uuid, format!("s{}", RADIO_RECENT_MAX as i64 + 4));
        // Stations by stream URL: favourites first, then the newest recent one.
        assert_eq!(
            db.radio_station_by_url("http://b.example/live.m3u8")
                .expect("by url"),
            Some(("b".to_string(), "Beta".to_string()))
        );
        assert_eq!(
            db.radio_station_by_url("http://3.example/")
                .expect("by url"),
            Some(("s3".to_string(), "Three".to_string()))
        );
        assert_eq!(
            db.radio_station_by_url("http://none.example/")
                .expect("by url"),
            None
        );
        assert_eq!(db.clear_radio_recent().expect("clear"), RADIO_RECENT_MAX);
        assert!(db.radio_recent().expect("recent").is_empty());
    }

    const NOW: i64 = 1_700_000_000;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lorem-db-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn mem() -> Db {
        Db::open_in_memory().expect("open")
    }

    fn track(path: &str, title: &str, artist: &str, album: &str, genre: &str) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            genre: genre.into(),
            size: 1000,
            mtime: NOW - 500,
            added: NOW - 1000,
            ..TrackInfo::default()
        }
    }

    fn insert(db: &mut Db, tracks: &[TrackInfo]) -> Vec<i64> {
        db.upsert_tracks(tracks, true).expect("upsert")
    }

    /// Ids of the library tracks matching `query`, ascending.
    fn ids(db: &Db, query: &str) -> Vec<i64> {
        let q = compile(query, NOW).expect("compile");
        let mut ids = db.search_ids(&q, None).expect("search");
        ids.sort_unstable();
        ids
    }

    #[test]
    fn permuting_in_place() {
        let mut seed = 0x9e37_79b9_u64;
        for n in 0..60usize {
            let mut order: Vec<usize> = (0..n).collect();
            for i in (1..n).rev() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                order.swap(i, (seed % (i as u64 + 1)) as usize);
            }
            let items: Vec<String> = (0..n).map(|i| format!("v{i}")).collect();
            let expected: Vec<String> = order.iter().map(|&i| items[i].clone()).collect();
            let mut got = items;
            permute(&mut got, order);
            assert_eq!(got, expected, "{n}");
        }
    }

    #[test]
    fn shuffling_keeps_every_item_and_varies() {
        let items: Vec<u32> = (0..200).collect();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..5 {
            let mut got = items.clone();
            shuffle(&mut got);
            seen.insert(got.clone());
            got.sort_unstable();
            assert_eq!(got, items);
        }
        assert!(seen.len() > 1, "consecutive shuffles differ");
        let (mut none, mut one) = (Vec::<u8>::new(), vec![7]);
        shuffle(&mut none);
        shuffle(&mut one);
        assert_eq!(one, [7]);
    }

    /// In memory the sort values of `search_ids` are read after the walk; in a file,
    /// on the side connection while it runs.
    #[test]
    fn sorting_outside_sql_matches_order_by() {
        check_sorting_outside_sql(mem());
        let dir = temp_dir("sort");
        let db = Db::open(&dir.join("library.db")).expect("open");
        check_sorting_outside_sql(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The side connection reads each sort afresh: it sees what another connection
    /// committed since the last one.
    #[test]
    fn sorted_ids_follow_other_connections() {
        let dir = temp_dir("sort-side");
        let mut a = Db::open(&dir.join("library.db")).expect("open a");
        let mut b = Db::open(&dir.join("library.db")).expect("open b");
        let q = compile("", NOW).expect("compile");
        let sorted = |db: &Db, field: &str, descending: bool| -> Vec<i64> {
            db.search_ids(&q, Some((field, descending)))
                .expect("search")
        };
        let second = track(r"C:\M\b.flac", "B", "X", "Al", "Rock");
        let b_id = insert(&mut a, std::slice::from_ref(&second))[0];
        assert_eq!(sorted(&a, "title", false), [b_id]);
        let a_id = insert(&mut b, &[track(r"C:\M\a.flac", "A", "X", "Al", "Rock")])[0];
        assert_eq!(sorted(&a, "title", false), [a_id, b_id]);
        assert_eq!(sorted(&a, "title", true), [b_id, a_id]);
        b.set_rating(&second.key(), 5).expect("rate");
        assert_eq!(sorted(&a, "rating", true), [b_id, a_id]);
        assert!(a.side.lock().expect("side").is_some());
        drop((a, b));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn check_sorting_outside_sql(mut db: Db) {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let titles = [
            "Işık",
            "ışık",
            "ISIK",
            "isik",
            "İstanbul",
            "istanbul",
            "Straße",
            "strasse",
            "",
            "10",
            "9",
            "a",
            "A",
            "b",
            "Zeta",
            "zeta ",
            "Ölüm",
            "olum",
            "Ça",
            "ca",
        ];
        let artists = ["Mara", "mara", "Ömer Işık", "OMER ISIK", "", "Zed"];
        let albums = ["Glass", "glass", "", "Harbour", "Ü"];
        let dates = ["2001", "2001-05-01", "", "1999", "02"];
        let codecs = ["FLAC", "flac", "MP3", "", "Opus"];
        let mut tracks = Vec::new();
        for i in 0..240 {
            let mut t = track(
                &format!(
                    "C:\\M\\{}\\{} {i:03}.{}",
                    ["a", "B", "c"][next(3)],
                    titles[next(titles.len())],
                    ["flac", "MP3", "ogg"][next(3)]
                ),
                titles[next(titles.len())],
                artists[next(artists.len())],
                albums[next(albums.len())],
                ["Rock", "rock", "Jazz", ""][next(4)],
            );
            t.album_artist = if next(3) == 0 {
                artists[next(artists.len())].into()
            } else {
                String::new()
            };
            t.date = dates[next(dates.len())].into();
            t.codec = codecs[next(codecs.len())].into();
            t.track_no = next(4) as u32;
            t.disc_no = next(2) as u32;
            t.bitrate = [0, 128, 320, 900][next(4)];
            t.samplerate = [0, 44_100, 48_000][next(3)];
            t.comment = ["", "x", "X", "ä"][next(4)].into();
            t.added = NOW - next(5) as i64 * 100;
            tracks.push(t);
        }
        let ids = insert(&mut db, &tracks);
        for (i, t) in tracks.iter().enumerate() {
            match next(4) {
                0 => db.set_rating(&t.key(), next(6) as u8).expect("rate"),
                1 => {
                    db.record_play(&t.key(), NOW - next(9) as i64)
                        .expect("play");
                }
                _ => {}
            }
            // Odd stored values: NULLs, text in a number column, a real.
            let id = ids[i];
            let odd = match next(12) {
                0 => "UPDATE tracks SET title = NULL WHERE id = ?1",
                1 => "UPDATE tracks SET year = NULL, track_no = NULL WHERE id = ?1",
                2 => "UPDATE tracks SET year = 'n/a' WHERE id = ?1",
                3 => "UPDATE tracks SET year = 2001.5, added = NULL WHERE id = ?1",
                4 => "UPDATE tracks SET missing = 1 WHERE id = ?1",
                5 => "UPDATE tracks SET date = 2001, artist = NULL WHERE id = ?1",
                _ => continue,
            };
            db.conn.execute(odd, [id]).expect("odd value");
        }
        let fields = [
            "artist",
            "album artist",
            "album",
            "title",
            "genre",
            "date",
            "year",
            "tracknumber",
            "codec",
            "bitrate",
            "samplerate",
            "rating",
            "playcount",
            "last played",
            "added",
            "path",
            "filename",
            "comment",
        ];
        for query in [
            "",
            "a",
            "genre IS rock",
            "title MISSING OR rating GREATER 2",
        ] {
            let q = compile(query, NOW).expect("compile");
            for field in fields {
                for descending in [false, true] {
                    let order = query::order_by(field, descending).expect("field");
                    let sql = format!(
                        "SELECT t.id {FROM_TRACKS} WHERE +t.in_library = 1 AND +t.missing = 0 \
                         AND ({}) ORDER BY {order}",
                        q.where_sql
                    );
                    let mut stmt = db.conn.prepare(&sql).expect("prepare");
                    let expected: Vec<i64> = stmt
                        .query_map(params_from_iter(q.params.iter().map(sql_value)), |r| {
                            r.get(0)
                        })
                        .expect("query")
                        .collect::<rusqlite::Result<_>>()
                        .expect("rows");
                    let got = db
                        .search_ids(&q, Some((field, descending)))
                        .expect("search");
                    assert_eq!(got, expected, "{query:?} by {field} desc={descending}");
                    let rows = db.search(&q, Some((field, descending))).expect("rows");
                    assert_eq!(rows.iter().map(|r| r.0).collect::<Vec<_>>(), expected);
                }
            }
        }
        // Random order is still SQL's; unknown fields are refused.
        let all = compile("", NOW).expect("compile");
        let mut random = db
            .search_ids(&all, Some(("random", false)))
            .expect("random");
        random.sort_unstable();
        assert_eq!(random, super::tests::ids(&db, ""));
        assert!(db.search_ids(&all, Some(("nonsense", false))).is_err());
        let side = db.side.lock().expect("side").is_some();
        assert_eq!(side, db.path.is_some(), "the side connection scanned");
    }

    #[test]
    fn sort_keys_order_like_sqlite() {
        let col = query::SortColumn {
            expr: "",
            folded: false,
            file_name: false,
        };
        let mut keys = SortKeys::default();
        let long = "x".repeat(40);
        let values: Vec<Value> = vec![
            Value::Text("ab".into()),
            Value::Null,
            Value::Integer(-3),
            Value::Text("ab\0".into()),
            Value::Real(2.5),
            Value::Blob(vec![1]),
            Value::Text(format!("{long}b")),
            Value::Integer(2),
            Value::Text("abcdefgh".into()),
            Value::Text(format!("{long}a")),
            Value::Integer(i64::MIN),
            Value::Text("abcdefghi".into()),
            Value::Null,
            Value::Text("ab".into()),
            Value::Integer(2),
            Value::Text(long.clone()),
            Value::Integer(i64::MAX),
        ];
        for v in &values {
            keys.push(ValueRef::from(v), col);
        }
        // SQLite's ORDER BY of the same values, ties by row.
        let conn = Connection::open_in_memory().expect("open");
        conn.execute("CREATE TABLE v(row INTEGER, x)", [])
            .expect("table");
        for (row, v) in values.iter().enumerate() {
            conn.execute("INSERT INTO v VALUES (?1, ?2)", params![row as i64, v])
                .expect("insert");
        }
        for (descending, sql) in [
            (false, "SELECT row FROM v ORDER BY x, row"),
            (true, "SELECT row FROM v ORDER BY x DESC, row"),
        ] {
            let mut stmt = conn.prepare(sql).expect("prepare");
            let expected: Vec<usize> = stmt
                .query_map([], |r| r.get::<_, i64>(0))
                .expect("query")
                .map(|r| r.expect("row") as usize)
                .collect();
            assert_eq!(keys.order(descending), expected, "desc={descending}");
        }
        // Merging by id: every id needs a value.
        let scanned = SortKeys {
            values: vec![SortValue::Int(1), SortValue::Int(2), SortValue::Int(3)],
            bytes: Vec::new(),
        };
        let merged = scanned.by_rank(&[30, 10], &[10, 20, 30]).expect("merged");
        assert!(matches!(
            merged.values[..],
            [SortValue::Int(3), SortValue::Int(1)]
        ));
        let scanned = SortKeys {
            values: vec![SortValue::Int(1)],
            bytes: Vec::new(),
        };
        assert!(scanned.by_rank(&[5, 6], &[5]).is_none());
        let sparse = Ranks::new(&[1 << 40, -2, 7]);
        assert_eq!(
            (sparse.get(-2), sparse.get(7), sparse.get(8)),
            (Some(1), Some(2), None)
        );
        let dense = Ranks::new(&[3, 1]);
        assert_eq!(
            (dense.get(1), dense.get(2), dense.get(-1)),
            (Some(1), None, None)
        );
    }

    fn values(db: &Db, id: i64) -> Vec<(String, String)> {
        let mut stmt = db
            .conn
            .prepare(
                "SELECT field, value FROM track_values WHERE track_id = ?1 ORDER BY field, value",
            )
            .expect("prepare");
        let rows = stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("query");
        rows.collect::<rusqlite::Result<_>>().expect("rows")
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    /// The terms of the full-text index.
    fn fts_terms(db: &Db) -> Vec<String> {
        db.conn
            .execute_batch(
                "CREATE VIRTUAL TABLE IF NOT EXISTS temp.vocab USING fts5vocab(main, tracks_fts, row)",
            )
            .expect("vocab");
        let mut stmt = db
            .conn
            .prepare("SELECT term FROM temp.vocab ORDER BY term")
            .expect("prepare");
        let rows = stmt.query_map([], |r| r.get(0)).expect("query");
        rows.collect::<rusqlite::Result<_>>().expect("rows")
    }

    #[test]
    fn schema_has_every_table_index_and_trigger() {
        let db = mem();
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        assert!(db.fts_available(), "the bundled SQLite has FTS5");
        let mut stmt = db
            .conn
            .prepare("SELECT name FROM sqlite_master WHERE type IN ('table', 'index', 'trigger')")
            .expect("prepare");
        let names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows");
        for name in [
            "tracks",
            "track_values",
            "stats",
            "folders",
            "lyrics_cache",
            "lyrics_offsets",
            "radio_favorites",
            "radio_recent",
            "scrobble_queue",
            "tracks_fts",
            "tracks_album",
            "tracks_genre",
            "tracks_year",
            "tracks_library",
            "track_values_track",
            "track_values_value",
            "tracks_values_ad",
            "tracks_fts_ai",
            "tracks_fts_ad",
            "tracks_fts_au",
            "plays",
            "play_keys",
            "plays_kid",
            "stats_key_au",
        ] {
            assert!(names.iter().any(|n| n == name), "{name} missing");
        }
        assert!(
            !names.iter().any(|n| n == "tracks_path"),
            "the UNIQUE index covers paths (version 3)"
        );
    }

    #[test]
    fn every_track_field_round_trips() {
        let mut db = mem();
        let t = TrackInfo {
            id: 77,
            path: r"C:\Music\Artist\Album\01 Song.flac".into(),
            subsong: 2,
            title: "Song".into(),
            artist: "A; B".into(),
            album_artist: "Album Artist".into(),
            album: "Album".into(),
            date: "1999-05-01".into(),
            genre: "Rock; Pop".into(),
            composer: "Lennon; McCartney".into(),
            comment: "Remastered".into(),
            bpm: Some(127.5),
            key: "F#m".into(),
            track_no: 1,
            track_total: 12,
            disc_no: 2,
            disc_total: 3,
            duration_ms: 245_123,
            codec: "FLAC".into(),
            bitrate: 912,
            samplerate: 96_000,
            channels: 2,
            bits: 24,
            lossless: true,
            size: 30_000_000_000,
            mtime: NOW - 60,
            added: NOW - 3600,
            rg_track_gain: Some(-6.53),
            rg_track_peak: Some(0.988_123),
            rg_album_gain: Some(-7.25),
            rg_album_peak: Some(1.0),
            true_peak: Some(0.48),
            lra: Some(6.5),
            album_true_peak: Some(1.25),
            album_lra: Some(9.0),
            rating: 4,
            play_count: 3,
            skip_count: 1,
            last_played: NOW - 10,
            has_art: true,
            has_lyrics: true,
            start_ms: 1000,
            end_ms: Some(2000),
            art_key: 99,
        };
        let ids = insert(&mut db, std::slice::from_ref(&t));
        // The scan's measurements are stored apart from the tags (Faz 46).
        assert_eq!(db.set_loudness(&t.path, 2, &Loudness::of(&t)), Ok(true));
        for when in [NOW - 30, NOW - 20, NOW - 10] {
            db.record_play(&t.key(), when).expect("play");
        }
        db.set_rating(&t.key(), 4).expect("rate");
        let skip = Listen {
            key: t.key(),
            started: NOW - 5,
            listened_ms: 5_000,
            duration_ms: t.duration_ms,
            outcome: Outcome::Skipped,
        };
        db.record_listen(&skip).expect("skip");
        // Not stored: the app's id and the art key (the CUE region is, since version 2).
        let expected = TrackInfo {
            id: 0,
            art_key: 0,
            ..t.clone()
        };
        let found = db.track_by_path(&t.path, 2).expect("lookup");
        assert_eq!(found, Some((ids[0], expected.clone())));
        let upper = db.track_by_path(&t.path.to_uppercase(), 2).expect("lookup");
        assert_eq!(upper.map(|(id, _)| id), Some(ids[0]));
        assert_eq!(db.track_by_path(&t.path, 0), Ok(None));
        assert_eq!(db.tracks_by_ids(&ids), Ok(vec![(ids[0], expected)]));
        // Empty and zero values come back as such.
        let bare = TrackInfo {
            path: r"C:\Music\bare.wav".into(),
            added: NOW,
            ..TrackInfo::default()
        };
        let bare_id = db
            .upsert_tracks(std::slice::from_ref(&bare), false)
            .expect("upsert");
        assert_eq!(
            db.track_by_path(&bare.path, 0),
            Ok(Some((bare_id[0], bare)))
        );
    }

    /// Faz 46: the scan's true peak and loudness range stay through the upserts of
    /// tag readings (writing the ReplayGain tags changes the file) and reach the
    /// query language; unknown files are left alone.
    #[test]
    fn loudness_survives_tag_readings() {
        let mut db = mem();
        let a = track(r"C:\M\a.flac", "A", "X", "Al", "Rock");
        let b = track(r"C:\M\b.flac", "B", "X", "Al", "Rock");
        let ids_ab = insert(&mut db, &[a.clone(), b.clone()]);
        let l = Loudness {
            true_peak: Some(0.48),
            lra: Some(6.4),
            album_true_peak: Some(0.9),
            album_lra: Some(8.25),
        };
        assert_eq!(db.set_loudness(r"c:\m\A.FLAC", 0, &l), Ok(true));
        assert_eq!(db.set_loudness(r"C:\M\none.flac", 0, &l), Ok(false));
        let reread = TrackInfo {
            rg_track_gain: Some(-6.5),
            mtime: a.mtime + 10,
            ..a.clone()
        };
        db.upsert_tracks(&[reread], true).expect("upsert");
        let (_, t) = db.track_by_path(&a.path, 0).expect("lookup").expect("row");
        assert_eq!(Loudness::of(&t), l);
        assert_eq!(t.rg_track_gain, Some(-6.5));
        assert_eq!(ids(&db, "true peak GREATER 0"), vec![ids_ab[0]]);
        assert_eq!(ids(&db, "true peak IS 0.48"), vec![ids_ab[0]]);
        assert_eq!(ids(&db, "lra LESS 7"), vec![ids_ab[0]]);
        assert_eq!(ids(&db, "album lra IS 8.3"), vec![ids_ab[0]]);
        assert_eq!(ids(&db, "album true peak GREATER 0.5"), vec![ids_ab[0]]);
        assert_eq!(ids(&db, "lra MISSING"), vec![ids_ab[1]]);
        // Cleared again.
        db.set_loudness(&a.path, 0, &Loudness::default())
            .expect("clear");
        let (_, t) = db.track_by_path(&a.path, 0).expect("lookup").expect("row");
        assert_eq!(Loudness::of(&t), Loudness::default());
        let mut c = b.clone();
        l.apply(&mut c);
        assert_eq!(Loudness::of(&c), l);
    }

    #[test]
    fn upsert_keeps_ids_and_added_and_clears_missing() {
        let mut db = mem();
        let a = track(r"C:\M\a.mp3", "A", "X", "Al", "Rock");
        let id = insert(&mut db, std::slice::from_ref(&a))[0];
        assert_eq!(db.mark_missing(&[id], NOW), Ok(1));
        assert!(ids(&db, "").is_empty());
        let changed = TrackInfo {
            path: r"c:\m\A.MP3".into(),
            title: "A2".into(),
            added: NOW,
            ..a.clone()
        };
        // `false` never takes a track out of the library.
        let again = db.upsert_tracks(&[changed], false).expect("upsert");
        assert_eq!(again, vec![id]);
        let (_, got) = db.track_by_path(&a.path, 0).expect("lookup").expect("row");
        assert_eq!(got.title, "A2");
        assert_eq!(got.added, a.added);
        assert_eq!(got.path, a.path, "the stored spelling stays");
        assert_eq!(ids(&db, ""), vec![id]);
        let before = unix_now();
        let fresh = TrackInfo {
            path: r"C:\M\b.mp3".into(),
            ..TrackInfo::default()
        };
        db.upsert_tracks(&[fresh], false).expect("upsert");
        let (_, got) = db
            .track_by_path(r"C:\M\b.mp3", 0)
            .expect("lookup")
            .expect("row");
        assert!(got.added >= before);
        assert_eq!(ids(&db, ""), vec![id], "not a library track");
        assert_eq!(db.upsert_tracks(&[], true), Ok(Vec::new()));
    }

    #[test]
    fn multi_values_are_split_and_replaced() {
        let mut db = mem();
        let mut t = track(
            r"C:\M\q.mp3",
            "Under Pressure",
            "Queen; David Bowie; Queen",
            "Hot Space",
            " Rock ;; Pop",
        );
        let id = insert(&mut db, std::slice::from_ref(&t))[0];
        assert_eq!(
            values(&db, id),
            pairs(&[
                ("artist", "David Bowie"),
                ("artist", "Queen"),
                ("genre", "Pop"),
                ("genre", "Rock")
            ])
        );
        assert_eq!(ids(&db, "artist IS \"david bowie\""), vec![id]);
        assert_eq!(ids(&db, "genre IS pop"), vec![id]);
        t.artist = "Queen".into();
        t.album_artist = "Queen".into();
        t.genre = String::new();
        insert(&mut db, &[t]);
        assert_eq!(
            values(&db, id),
            pairs(&[("album_artist", "Queen"), ("artist", "Queen")])
        );
        assert!(ids(&db, "artist IS \"david bowie\"").is_empty());
        assert!(ids(&db, "genre IS pop").is_empty());
    }

    #[test]
    fn helpers() {
        assert_eq!(year_of("1999-05-01"), Some(1999));
        assert_eq!(year_of("05/01/1999"), Some(1999));
        assert_eq!(year_of("19991231"), Some(1999));
        assert_eq!(year_of("c. 1965"), Some(1965));
        assert_eq!(year_of("81"), None);
        assert_eq!(year_of("0000"), None);
        assert_eq!(year_of(""), None);
        assert_eq!(split_values(" a ;b;; a ;"), vec!["a", "b"]);
        assert!(split_values(" ; ").is_empty());
        assert_eq!(normalize_path(r"C:/Music/Jazz/"), r"C:\Music\Jazz");
        assert_eq!(normalize_path(r"C:\"), r"C:\");
        assert_eq!(normalize_path(r"\\server\share\"), r"\\server\share");
        assert!(is_under(r"C:\Music\a.flac", r"C:\Music"));
        assert!(is_under(r"c:\MUSIC\sub\a.flac", r"C:\Music"));
        assert!(is_under(r"C:\Music\a.flac", r"C:\"));
        assert!(!is_under(r"C:\Music2\a.flac", r"C:\Music"));
        assert!(!is_under(r"C:\Music", r"C:\Music"));
        assert!(!is_under(r"C:\Musi", r"C:\Music"));
        assert!(!is_under(r"D:\Music\a.flac", r"C:\"));
    }

    #[test]
    fn folder_bounds_select_exactly_the_paths_below() {
        let mut db = mem();
        let paths = [
            r"C:\Music",
            r"C:\Music\a.flac",
            r"c:\MUSIC\Sub\b.flac",
            r"C:\Music\~\c.flac",
            r"C:\Music2\d.flac",
            r"C:\Music-x\e.flac",
            r"C:\Music]\f.flac",
            r"C:\Musicz\g.flac",
            r"C:\Mus\h.flac",
        ];
        let tracks: Vec<TrackInfo> = paths.iter().map(|p| track(p, "", "", "", "")).collect();
        insert(&mut db, &tracks);
        let mut below = Vec::new();
        db.rows_under(r"C:\Music", &mut |row| {
            below.push(row.path);
            Ok(())
        })
        .expect("rows");
        assert_eq!(
            below,
            vec![
                r"C:\Music\a.flac",
                r"c:\MUSIC\Sub\b.flac",
                r"C:\Music\~\c.flac"
            ]
        );
        let at_or_under: Vec<String> = db
            .rows_at_or_under(r"C:\music")
            .expect("rows")
            .into_iter()
            .map(|r| r.path)
            .collect();
        assert_eq!(at_or_under.len(), 4);
        assert_eq!(
            db.rows_at_or_under(r"C:\").expect("rows").len(),
            paths.len()
        );
    }

    #[test]
    fn play_counts_and_ratings() {
        let mut db = mem();
        let t = track(r"C:\M\a.flac", "A", "X", "Al", "Rock");
        let id = insert(&mut db, std::slice::from_ref(&t))[0];
        let key = t.key();
        assert_eq!(db.stats_for(std::slice::from_ref(&key)), Ok(HashMap::new()));
        let first = Stats {
            play_count: 1,
            first_played: NOW - 100,
            last_played: NOW - 100,
            rating: 0,
            skip_count: 0,
        };
        assert_eq!(db.record_play(&key, NOW - 100), Ok(first));
        let second = Stats {
            play_count: 2,
            last_played: NOW,
            ..first
        };
        assert_eq!(db.record_play(&key, NOW), Ok(second));
        db.set_rating(&key, 9).expect("rate");
        let stats = db.stats_for(std::slice::from_ref(&key)).expect("stats");
        assert_eq!(stats.get(&key).map(|s| s.rating), Some(5), "clamped");
        assert_eq!(ids(&db, "rating IS 5 AND playcount IS 2"), vec![id]);
        assert_eq!(ids(&db, "\"last played\" DURING LAST 1 DAY"), vec![id]);
        let (_, got) = db.track_by_path(&t.path, 0).expect("lookup").expect("row");
        assert_eq!((got.rating, got.play_count, got.last_played), (5, 2, NOW));
        db.set_rating(&key, 0).expect("clear");
        let stats = db.stats_for(std::slice::from_ref(&key)).expect("stats");
        assert_eq!(
            stats.get(&key),
            Some(&Stats {
                rating: 0,
                ..second
            })
        );
        assert_eq!(ids(&db, "rating MISSING"), vec![id]);
        // A rating without plays, then cleared: nothing is left behind.
        let other = r"C:\Elsewhere\b.flac#0".to_owned();
        db.set_rating(&other, 3).expect("rate");
        let stats = db.stats_for(std::slice::from_ref(&other)).expect("stats");
        assert_eq!(
            stats.get(&other),
            Some(&Stats {
                rating: 3,
                ..Stats::default()
            })
        );
        db.set_rating(&other, 0).expect("clear");
        assert_eq!(db.stats_for(&[other]), Ok(HashMap::new()));
        let rows: i64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM stats", [], |r| r.get(0))
            .expect("count");
        assert_eq!(rows, 1);
    }

    #[test]
    fn stats_keys_follow_the_stored_spelling() {
        let mut db = mem();
        let t = track(r"C:\Music\Song.flac", "Song", "X", "Al", "Rock");
        let id = insert(&mut db, std::slice::from_ref(&t))[0];
        let other_case = r"c:\MUSIC\song.FLAC#0".to_owned();
        db.record_play(&other_case, NOW).expect("play");
        assert_eq!(ids(&db, "playcount IS 1"), vec![id]);
        let stats = db.stats_for(&[other_case.clone(), t.key()]).expect("stats");
        assert_eq!(stats.get(&other_case).map(|s| s.play_count), Some(1));
        assert_eq!(stats.get(&t.key()).map(|s| s.play_count), Some(1));
        db.set_rating(&other_case, 2).expect("rate");
        assert_eq!(ids(&db, "rating IS 2"), vec![id]);
        // Keys of files outside the database are used as given.
        let loose = r"D:\loose.mp3#0".to_owned();
        db.record_play(&loose, NOW).expect("play");
        assert!(db.stats_for(&[loose]).expect("stats").len() == 1);
    }

    #[test]
    fn statistics_in_one_pass_match_the_queries() {
        let mut db = mem();
        let tracks: Vec<TrackInfo> = (0..40)
            .map(|i| {
                track(
                    &format!(r"C:\Music\Song {i}.flac"),
                    "Song",
                    "X",
                    "Al",
                    "Rock",
                )
            })
            .collect();
        insert(&mut db, &tracks);
        for (i, t) in tracks.iter().enumerate() {
            match i % 4 {
                0 => drop(db.record_play(&t.key(), NOW).expect("play")),
                // Statistics under another spelling of the path.
                1 => drop(db.record_play(&t.key().to_uppercase(), NOW).expect("play")),
                2 => db.set_rating(&t.key(), 4).expect("rate"),
                _ => {}
            }
        }
        db.record_play(r"D:\loose.mp3#0", NOW).expect("play");
        let mut keys: Vec<String> = tracks.iter().map(|t| t.key()).collect();
        keys.extend(tracks.iter().take(8).map(|t| t.key().to_lowercase()));
        keys.extend([
            r"D:\loose.mp3#0".to_owned(),
            r"d:\LOOSE.mp3#0".to_owned(),
            r"C:\Music\Song 1.flac#00".to_owned(),
            r"C:\Music\Song 1.flac".to_owned(),
            r"C:\Nowhere.flac#0".to_owned(),
            String::new(),
        ]);
        let one_by_one = db.stats_for(&keys).expect("stats");
        assert!(one_by_one.len() > 30, "{} found", one_by_one.len());
        assert_eq!(db.stats_for_many(&keys), Ok(one_by_one));
        assert_eq!(
            any_case_key(r"C:\A#B.flac#02").as_deref(),
            Some(r"c:\a#b.flac#2")
        );
        assert_eq!(any_case_key("no subsong"), None);
    }

    #[test]
    fn folders_add_update_watch_and_remove() {
        let mut db = mem();
        let music = db.add_folder(r"C:\Music\", true).expect("add");
        let audio = db.add_folder("D:/Audio", false).expect("add");
        assert_ne!(music, audio);
        assert_eq!(db.add_folder(r"c:\music", false), Ok(music));
        assert_eq!(
            db.folders(),
            Ok(vec![
                Folder {
                    id: music,
                    path: r"c:\music".into(),
                    watch: false
                },
                Folder {
                    id: audio,
                    path: r"D:\Audio".into(),
                    watch: false
                },
            ])
        );
        db.set_watch(r"C:\MUSIC\", true).expect("watch");
        assert!(db.folders().expect("folders")[0].watch);
        assert_eq!(
            db.set_watch(r"E:\Nope", true),
            Err("folder not found".into())
        );
        assert!(db.add_folder("", true).is_err());

        let a = track(r"C:\Music\a.flac", "", "", "", "");
        let b = track(r"C:\Music\Jazz\b.flac", "", "", "", "");
        let c = track(r"C:\Music2\c.flac", "", "", "", "");
        let id = insert(&mut db, &[a.clone(), b, c]);
        db.record_play(&a.key(), NOW).expect("play");
        db.add_folder(r"C:\Music\Jazz", true).expect("add");
        db.remove_folder(r"C:\MUSIC").expect("remove");
        assert_eq!(ids(&db, ""), vec![id[1], id[2]], "Jazz is still a root");
        db.remove_folder(r"C:\Music\Jazz\").expect("remove");
        assert_eq!(ids(&db, ""), vec![id[2]]);
        assert_eq!(db.folders().expect("folders").len(), 1);
        // Rows and statistics stay; adding the folder again brings the tracks back.
        assert!(db.track_by_path(&a.path, 0).expect("lookup").is_some());
        assert_eq!(db.stats_for(&[a.key()]).expect("stats").len(), 1);
        db.remove_folder(r"Z:\never added").expect("no-op");
        db.add_folder(r"C:\Music", true).expect("add");
        assert_eq!(ids(&db, ""), id);
    }

    #[test]
    fn purging_drops_old_missing_rows_but_not_their_stats() {
        let mut db = mem();
        let a = track(r"C:\M\a.flac", "Işık", "Mor ve Ötesi", "Dünya", "Rock");
        let b = track(r"C:\M\b.flac", "Other", "Someone", "Else", "Jazz");
        let id = insert(&mut db, &[a.clone(), b]);
        db.record_play(&a.key(), NOW).expect("play");
        assert_eq!(ids(&db, "isik"), vec![id[0]]);
        assert_eq!(db.mark_missing(&[id[0]], NOW - 40 * DAY), Ok(1));
        assert_eq!(
            db.mark_missing(&[id[0]], NOW),
            Ok(0),
            "keeps the first time"
        );
        assert!(ids(&db, "isik").is_empty());
        assert_eq!(db.counts(), Ok((1, 1)));
        assert_eq!(db.purge_missing(NOW, 50), Ok(0));
        assert_eq!(db.purge_missing(NOW, 30), Ok(1));
        assert_eq!(db.track_by_path(&a.path, 0), Ok(None));
        assert!(values(&db, id[0]).is_empty());
        assert_eq!(db.stats_for(&[a.key()]).expect("stats").len(), 1);
        let terms = fts_terms(&db);
        assert!(terms.iter().any(|t| t == "other"));
        assert!(
            !terms.iter().any(|t| t == "isik" || t == "mor"),
            "{terms:?}"
        );
        db.conn
            .execute(
                "INSERT INTO tracks_fts(tracks_fts, rank) VALUES ('integrity-check', 0)",
                [],
            )
            .expect("index is consistent");
        db.conn.execute("DELETE FROM tracks", []).expect("delete");
        assert!(fts_terms(&db).is_empty());
    }

    #[test]
    fn index_follows_tag_changes() {
        let mut db = mem();
        let mut t = track(r"C:\M\a.flac", "Gece", "Barış", "Yol", "Pop");
        let id = insert(&mut db, std::slice::from_ref(&t))[0];
        assert_eq!(ids(&db, "baris gece"), vec![id]);
        t.title = "Gündüz".into();
        insert(&mut db, std::slice::from_ref(&t));
        assert!(ids(&db, "gece").is_empty());
        assert_eq!(ids(&db, "gunduz"), vec![id]);
        assert!(!fts_terms(&db).iter().any(|term| term == "gece"));
    }

    #[test]
    fn renames_move_rows_and_stats() {
        let mut db = mem();
        let a = track(r"C:\Music\Old\a.flac", "", "", "", "");
        let b = track(r"C:\Music\Old\sub\b.flac", "", "", "", "");
        let c = track(r"C:\Music\Older\c.flac", "", "", "", "");
        let d = track(r"C:\Music\d.flac", "", "", "", "");
        let id = insert(&mut db, &[a.clone(), b.clone(), c.clone(), d.clone()]);
        db.record_play(&a.key(), NOW).expect("play");
        db.set_rating(&b.key(), 4).expect("rate");
        assert_eq!(db.mark_missing(&[id[0]], NOW), Ok(1));
        assert_eq!(db.rename_path(&a.path, r"C:\Music\Old\a2.flac"), Ok(1));
        assert_eq!(db.rename_path(r"c:\music\old", r"C:\Music\New"), Ok(2));
        let a2 = r"C:\Music\New\a2.flac";
        let b2 = r"C:\Music\New\sub\b.flac";
        assert_eq!(
            db.track_by_path(a2, 0).expect("a").map(|(i, _)| i),
            Some(id[0])
        );
        assert_eq!(
            db.track_by_path(b2, 0).expect("b").map(|(i, _)| i),
            Some(id[1])
        );
        assert_eq!(
            db.track_by_path(&c.path, 0).expect("c").map(|(i, _)| i),
            Some(id[2])
        );
        assert_eq!(db.track_by_path(&a.path, 0), Ok(None));
        let stats = db
            .stats_for(&[format!("{a2}#0"), format!("{b2}#0"), a.key(), b.key()])
            .expect("stats");
        assert_eq!(stats.len(), 2, "{stats:?}");
        assert_eq!(
            ids(&db, "playcount IS 1"),
            vec![id[0]],
            "moved rows are present"
        );
        assert_eq!(ids(&db, "rating IS 4"), vec![id[1]]);
        // A row already at the target is replaced.
        assert_eq!(db.rename_path(a2, &d.path), Ok(1));
        let (at_d, _) = db.track_by_path(&d.path, 0).expect("d").expect("row");
        assert_eq!(at_d, id[0]);
        assert_eq!(db.tracks_by_ids(&[id[3]]), Ok(Vec::new()));
        assert_eq!(db.rename_path(r"C:\Nothing", r"C:\Else"), Ok(0));
    }

    #[test]
    fn organizer_renames_keep_ids_and_statistics() {
        let mut db = mem();
        let a = track(r"C:\M\a.flac", "", "", "", "");
        let b = track(r"C:\M\b.flac", "", "", "", "");
        let img1 = TrackInfo {
            subsong: 1,
            ..track(r"C:\M\Image.flac", "", "", "", "")
        };
        let img2 = TrackInfo {
            subsong: 2,
            ..img1.clone()
        };
        let id = insert(&mut db, &[a.clone(), b.clone(), img1.clone(), img2.clone()]);
        db.record_play(&a.key(), NOW).expect("play");
        db.set_rating(&b.key(), 5).expect("rate");
        db.set_rating(&img2.key(), 3).expect("rate");
        // Statistics of a file without a row.
        db.set_rating(r"C:\M\gone.flac#0", 2).expect("rate");
        let tmp = r"C:\M\~lorem-t-1.tmp".to_owned();
        let album = r"C:\N\Şarkı Albüm.flac".to_owned();
        let steps = [
            // A swap through a temporary name.
            (a.path.clone(), tmp.clone()),
            (b.path.clone(), a.path.clone()),
            (tmp, b.path.clone()),
            // An image: every subsong.
            (img1.path.clone(), album.clone()),
            (r"C:\M\gone.flac".to_owned(), r"C:\N\gone.flac".to_owned()),
            (r"C:\M\nothing.flac".to_owned(), r"C:\N\x.flac".to_owned()),
        ];
        assert_eq!(db.rename_files(&steps), Ok(5));
        let row = |db: &Db, p: &str, n: u32| db.track_by_path(p, n).expect("row").map(|r| r.0);
        assert_eq!(row(&db, &b.path, 0), Some(id[0]));
        assert_eq!(row(&db, &a.path, 0), Some(id[1]));
        assert_eq!(row(&db, &album, 1), Some(id[2]));
        assert_eq!(row(&db, &album, 2), Some(id[3]));
        assert_eq!(row(&db, &img1.path, 1), None);
        let keys = [
            b.key(),
            a.key(),
            format!("{album}#2"),
            r"C:\N\gone.flac#0".to_owned(),
        ];
        let stats = db.stats_for(&keys).expect("stats");
        let get = |k: &str| stats.get(k).copied().unwrap_or_default();
        assert_eq!(get(&keys[0]).play_count, 1);
        assert_eq!(get(&keys[1]).rating, 5);
        assert_eq!(get(&keys[2]).rating, 3);
        assert_eq!(get(&keys[3]).rating, 2);
        // A case change; empty and unchanged steps do nothing.
        let upper = r"C:\M\A.FLAC".to_owned();
        let steps = [
            (a.path.clone(), upper.clone()),
            (String::new(), r"C:\x".to_owned()),
            (b.path.clone(), b.path.clone()),
        ];
        assert_eq!(db.rename_files(&steps), Ok(1));
        assert_eq!(
            db.track_by_path(&upper, 0)
                .expect("row")
                .map(|(i, t)| (i, t.path)),
            Some((id[1], upper.clone()))
        );
        let stats = db.stats_for(&[format!("{upper}#0")]).expect("stats");
        assert_eq!(stats.values().next().map(|s| s.rating), Some(5));
    }

    #[test]
    fn search_orders_and_reports_bad_fields() {
        let mut db = mem();
        let mut tracks = vec![
            track(r"C:\M\b\02.flac", "Zebra", "Beta", "Second", "Rock"),
            track(r"C:\M\a\01.flac", "Apple", "alpha", "First", "Jazz"),
            track(r"C:\M\b\01.flac", "Mango", "Beta", "Second", "Rock"),
            track(
                r"C:\M\c\01.flac",
                "Işık",
                "Barış Manço",
                "Yol",
                "Anadolu Rock",
            ),
        ];
        tracks[0].track_no = 2;
        tracks[2].track_no = 1;
        let id = insert(&mut db, &tracks);
        insert(&mut db, &tracks);
        let outside = track(r"C:\Other\x.flac", "Apple Pie", "alpha", "Other", "Jazz");
        db.upsert_tracks(&[outside], false).expect("upsert");
        db.set_rating(&tracks[3].key(), 5).expect("rate");
        let all = compile("", NOW).expect("compile");
        assert_eq!(
            db.search_ids(&all, None),
            Ok(vec![id[1], id[3], id[2], id[0]]),
            "album artist, album, track"
        );
        assert_eq!(
            db.search_ids(&all, Some(("title", false))),
            Ok(vec![id[1], id[3], id[2], id[0]])
        );
        assert_eq!(
            db.search_ids(&all, Some(("title", true))),
            Ok(vec![id[0], id[2], id[3], id[1]])
        );
        assert_eq!(
            db.search_ids(&all, Some(("nonsense", false))),
            Err("unknown sort field: nonsense".into())
        );
        assert_eq!(ids(&db, "apple"), vec![id[1]], "only library tracks");
        assert_eq!(ids(&db, "isik"), vec![id[3]]);
        assert_eq!(ids(&db, "IŞIK"), vec![id[3]]);
        assert_eq!(ids(&db, "baris manco"), vec![id[3]]);
        assert_eq!(ids(&db, "genre HAS rock"), vec![id[0], id[2], id[3]]);
        let q = compile("rating GREATER 4", NOW).expect("compile");
        let found = db.search(&q, None).expect("search");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, id[3]);
        assert_eq!((found[0].1.id, found[0].1.rating), (0, 5));
        assert_eq!(found[0].1.title, "Işık");
        let bad = Compiled {
            where_sql: "no_such_column = 1".into(),
            params: Vec::new(),
            uses_stats: false,
        };
        assert!(db.search_ids(&bad, None).is_err());
    }

    #[test]
    fn default_order_and_value_matches_use_indexes() {
        let mut db = mem();
        let plan = |db: &Db, sql: &str, params: &[SqlValue]| -> String {
            let mut stmt = db
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("plan");
            let rows: Vec<String> = stmt
                .query_map(params_from_iter(params.iter().map(sql_value)), |r| r.get(3))
                .expect("query")
                .collect::<rusqlite::Result<_>>()
                .expect("rows");
            rows.join(" | ")
        };
        let walks = |query: &str, order: Option<(&str, bool)>| -> bool {
            let q = compile(query, NOW).expect("compile");
            let p = plan(
                &db,
                &search_sql("t.id", &q, order).expect("sql").0,
                &q.params,
            );
            // Covering for ids in library order; sorted searches read the value too.
            let walk = p.contains("INDEX tracks_library");
            assert_eq!(walk, !p.contains("TEMP B-TREE"), "{query}: {p}");
            assert!(walk || !p.contains("tracks_library"), "{query}: {p}");
            walk
        };
        assert!(walks("", None));
        assert!(walks("gece ışık", None));
        assert!(walks("\"hey jude\" OR beatles", None));
        // Sorted searches walk the library order too and sort by the value outside
        // SQL; a random order is shuffled outside SQL.
        assert!(walks("", Some(("title", false))));
        assert!(walks("gece", Some(("artist", true))));
        assert!(walks("", Some(("random", false))));
        assert!(!walks("genre IS rock", None));
        assert!(!walks("year GREATER 2000", None));
        assert!(!walks("rating GREATER 3", None));
        let genre =
            "SELECT track_id FROM track_values v WHERE v.field = 'genre' AND lfold(v.value) = 'x'";
        let p = plan(&db, genre, &[]);
        assert!(p.contains("INDEX track_values_value"), "{p}");
        // And they are kept up to date.
        let mut t = track(r"C:\M\a.flac", "", "Queen", "A", "Rock");
        let id = insert(&mut db, std::slice::from_ref(&t))[0];
        assert_eq!(ids(&db, "genre IS rock"), vec![id]);
        t.genre = "Pop".into();
        insert(&mut db, &[t]);
        assert!(ids(&db, "genre IS rock").is_empty());
        assert_eq!(ids(&db, "genre IS pop"), vec![id]);
        let ok: String = db
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity");
        assert_eq!(ok, "ok");
    }

    #[test]
    fn tracks_by_ids_keeps_the_order() {
        let mut db = mem();
        let tracks: Vec<TrackInfo> = (0..1203)
            .map(|i| track(&format!(r"C:\M\{i:04}.flac"), &format!("T{i}"), "", "", ""))
            .collect();
        let id = insert(&mut db, &tracks);
        let mut wanted: Vec<i64> = id.iter().rev().copied().collect();
        wanted.insert(10, -5);
        wanted.insert(600, 999_999);
        wanted.push(id[7]);
        let got = db.tracks_by_ids(&wanted).expect("by ids");
        let mut expected: Vec<i64> = id.iter().rev().copied().collect();
        expected.push(id[7]);
        assert_eq!(got.iter().map(|(i, _)| *i).collect::<Vec<_>>(), expected);
        assert_eq!(got[0].1.title, "T1202");
        assert_eq!(got.last().map(|(_, t)| t.title.as_str()), Some("T7"));
        assert_eq!(db.tracks_by_ids(&[]), Ok(Vec::new()));
    }

    #[test]
    fn counts_library_tracks_and_albums() {
        let mut db = mem();
        let mut first = track(r"C:\M\1.flac", "", "Queen", "Album", "");
        first.album_artist = "QUEEN".into();
        let second = track(r"C:\M\2.flac", "", "queen", "album", "");
        let loose = track(r"C:\M\3.flac", "", "X", "", "");
        let other = track(r"C:\M\4.flac", "", "Y", "Other", "");
        let gone = track(r"C:\M\5.flac", "", "Z", "Gone", "");
        let id = insert(&mut db, &[first, second, loose, gone]);
        db.upsert_tracks(&[other], false).expect("upsert");
        db.mark_missing(&[id[3]], NOW).expect("missing");
        assert_eq!(db.counts(), Ok((3, 1)));
    }

    #[test]
    fn two_connections_share_a_file_under_wal() {
        let dir = temp_dir("wal");
        let path = dir.join("nested").join("library.db");
        // First opens race on a fresh file: one migrates, the others wait.
        let openers: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || Db::open(&path).map(|db| db.schema_version()))
            })
            .collect();
        for opener in openers {
            assert_eq!(opener.join().expect("thread"), Ok(Ok(SCHEMA_VERSION)));
        }
        let mut writer = Db::open(&path).expect("writer");
        let pragma = |name: &str| -> String {
            writer
                .conn
                .query_row(&format!("PRAGMA {name}"), [], |r| {
                    r.get::<_, rusqlite::types::Value>(0)
                })
                .map(|v| match v {
                    rusqlite::types::Value::Integer(n) => n.to_string(),
                    rusqlite::types::Value::Text(s) => s,
                    other => format!("{other:?}"),
                })
                .expect("pragma")
        };
        assert_eq!(pragma("journal_mode"), "wal");
        assert_eq!(pragma("cache_size"), "-2048");
        assert_eq!(pragma("temp_store"), "1");
        assert_eq!(pragma("mmap_size"), "0");
        let reader_path = path.clone();
        let reader = std::thread::spawn(move || -> Result<(usize, u64), String> {
            let reader = Db::open(&reader_path)?;
            let q = compile("track", NOW).map_err(|e| e.to_string())?;
            let mut seen = 0;
            let mut last = 0;
            for i in 0..100 {
                let n = reader.search_ids(&q, None)?.len();
                assert!(n >= seen, "committed rows never disappear");
                seen = n;
                last = reader.counts()?.0;
                reader.record_play(r"C:\Played.flac#0", NOW + i)?;
            }
            Ok((seen, last))
        });
        for batch in 0..20 {
            let tracks: Vec<TrackInfo> = (0..250)
                .map(|i| {
                    let n = batch * 250 + i;
                    track(
                        &format!(r"C:\Lib\{n:05}.flac"),
                        &format!("Track {n}"),
                        "A",
                        "B",
                        "C",
                    )
                })
                .collect();
            writer
                .upsert_tracks(&tracks, true)
                .expect("write while reading");
        }
        let (seen, counted) = reader.join().expect("reader").expect("reader ok");
        assert!(seen <= 5000 && counted <= 5000);
        assert_eq!(writer.counts(), Ok((5000, 1)));
        let plays = writer
            .stats_for(&[r"C:\Played.flac#0".to_owned()])
            .expect("stats");
        assert_eq!(plays.values().next().map(|s| s.play_count), Some(100));
        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_files_are_migrated_and_newer_versions_refused() {
        let dir = temp_dir("migrate");
        let path = dir.join("library.db");
        std::fs::write(&path, b"").expect("empty file");
        let db = Db::open(&path).expect("open");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        assert!(db.fts_available());
        drop(db);
        let db = Db::open(&path).expect("reopen");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        db.conn
            .pragma_update(None, "user_version", 99)
            .expect("set version");
        drop(db);
        let refused = Db::open(&path).err().unwrap_or_default();
        assert_eq!(refused, "unsupported library database version 99");
        // A version 1 file gains the CUE region columns and keeps its rows.
        let v1 = dir.join("v1.db");
        {
            let mut conn = Connection::open(&v1).expect("open v1");
            register_functions(&conn).expect("functions");
            let fts = fts5_compiled(&conn);
            let tx = conn.transaction().expect("tx");
            migrate_v1(&tx, fts).expect("schema v1");
            tx.pragma_update(None, "user_version", 1).expect("version");
            tx.execute(
                "INSERT INTO tracks(path, subsong, title, in_library) VALUES (?1, 0, 'Old', 1)",
                [r"C:\Music\image.flac"],
            )
            .expect("row");
            tx.commit().expect("commit");
        }
        let mut db = Db::open(&v1).expect("upgrade");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        let (_, old) = db
            .track_by_path(r"C:\Music\image.flac", 0)
            .expect("lookup")
            .expect("old row");
        assert_eq!(
            (old.title.as_str(), old.start_ms, old.end_ms),
            ("Old", 0, None)
        );
        let two = TrackInfo {
            path: r"C:\Music\image.flac".into(),
            subsong: 2,
            title: "Two".into(),
            start_ms: 296_000,
            end_ms: Some(517_493),
            ..TrackInfo::default()
        };
        let three = TrackInfo {
            subsong: 3,
            title: "Three".into(),
            start_ms: 517_493,
            end_ms: None,
            ..two.clone()
        };
        db.upsert_tracks(&[two, three], true).expect("upsert");
        let q = compile("", NOW).expect("compile");
        let mut regions: Vec<(u32, u64, Option<u64>)> = db
            .search(&q, Some(("path", false)))
            .expect("search")
            .into_iter()
            .map(|(_, t)| (t.subsong, t.start_ms, t.end_ms))
            .collect();
        regions.sort_unstable();
        assert_eq!(
            regions,
            [
                (0, 0, None),
                (2, 296_000, Some(517_493)),
                (3, 517_493, None)
            ]
        );
        // An update moves the region too.
        let moved = TrackInfo {
            path: r"C:\Music\image.flac".into(),
            subsong: 2,
            start_ms: 290_000,
            end_ms: Some(300_000),
            ..TrackInfo::default()
        };
        db.upsert_tracks(&[moved], true).expect("update");
        let (_, t) = db
            .track_by_path(r"C:\Music\image.flac", 2)
            .expect("lookup")
            .expect("row");
        assert_eq!((t.start_ms, t.end_ms), (290_000, Some(300_000)));
        drop(db);
        let junk = dir.join("junk.db");
        std::fs::write(&junk, vec![b'x'; 4096]).expect("junk file");
        assert!(Db::open(&junk).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_2_files_lose_the_path_index() {
        let dir = temp_dir("migrate-v3");
        let v2 = dir.join("v2.db");
        {
            let mut conn = Connection::open(&v2).expect("open v2");
            register_functions(&conn).expect("functions");
            let fts = fts5_compiled(&conn);
            let tx = conn.transaction().expect("tx");
            migrate_v1(&tx, fts).expect("schema v1");
            migrate_v2(&tx, fts).expect("schema v2");
            tx.pragma_update(None, "user_version", 2).expect("version");
            for (i, path) in [r"C:\Music\a.flac", r"C:\Music\Sub\b.flac", r"D:\c.flac"]
                .iter()
                .enumerate()
            {
                tx.execute(
                    "INSERT INTO tracks(path, subsong, title, in_library) VALUES (?1, 0, ?2, 1)",
                    params![path, format!("T{i}")],
                )
                .expect("row");
            }
            tx.commit().expect("commit");
            let has_index: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'tracks_path'",
                    [],
                    |r| r.get(0),
                )
                .expect("count");
            assert_eq!(has_index, 1, "version 2 has it");
        }
        let db = Db::open(&v2).expect("upgrade");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        let indexes: Vec<String> = {
            let mut stmt = db
                .conn
                .prepare(
                    "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'tracks'",
                )
                .expect("prepare");
            let rows = stmt.query_map([], |r| r.get(0)).expect("query");
            rows.collect::<rusqlite::Result<_>>().expect("rows")
        };
        assert!(!indexes.iter().any(|n| n == "tracks_path"), "{indexes:?}");
        assert!(indexes.iter().any(|n| n == "tracks_library"), "{indexes:?}");
        // The rows stay, and lookups and ranges by path (any case) use the UNIQUE index.
        let (_, t) = db
            .track_by_path(r"c:\music\SUB\B.FLAC", 0)
            .expect("lookup")
            .expect("row");
        assert_eq!(t.title, "T1");
        assert_eq!(db.rows_at_or_under(r"C:\MUSIC").expect("rows").len(), 2);
        let plan = |sql: &str| -> String {
            let mut stmt = db
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("plan");
            let rows: Vec<String> = stmt
                .query_map(params!["a", "b"], |r| r.get(3))
                .expect("query")
                .collect::<rusqlite::Result<_>>()
                .expect("rows");
            rows.join(" | ")
        };
        for sql in [
            "SELECT id FROM tracks WHERE path = ?1 AND subsong = 0 AND ?2 = ?2",
            "SELECT id FROM tracks WHERE path >= ?1 AND path < ?2 ORDER BY path, subsong",
            "SELECT id FROM tracks WHERE path = ?1 AND ?2 = ?2 ORDER BY subsong",
        ] {
            let p = plan(sql);
            assert!(p.contains("sqlite_autoindex_tracks_1"), "{sql}: {p}");
            assert!(!p.contains("TEMP B-TREE"), "{sql}: {p}");
        }
        let ok: String = db
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity");
        assert_eq!(ok, "ok");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_3_files_gain_the_listening_history() {
        let dir = temp_dir("migrate-v4");
        let v3 = dir.join("v3.db");
        let (a, b) = (
            r"C:\Music\a.flac#0".to_owned(),
            r"C:\Music\b.flac#0".to_owned(),
        );
        {
            let mut conn = Connection::open(&v3).expect("open v3");
            register_functions(&conn).expect("functions");
            let fts = fts5_compiled(&conn);
            let tx = conn.transaction().expect("tx");
            migrate_v1(&tx, fts).expect("schema v1");
            migrate_v2(&tx, fts).expect("schema v2");
            migrate_v3(&tx, fts).expect("schema v3");
            tx.pragma_update(None, "user_version", 3).expect("version");
            for (i, path) in [r"C:\Music\a.flac", r"C:\Music\b.flac", r"C:\Music\c.flac"]
                .iter()
                .enumerate()
            {
                tx.execute(
                    "INSERT INTO tracks(path, subsong, title, artist, in_library) \
                     VALUES (?1, 0, ?2, 'X', 1)",
                    params![path, format!("T{i}")],
                )
                .expect("row");
            }
            tx.execute(
                "INSERT INTO stats(key, play_count, first_played, last_played, rating) \
                 VALUES (?1, 7, ?2, ?3, 4)",
                params![a, NOW - 900, NOW - 100],
            )
            .expect("stats");
            tx.execute(
                "INSERT INTO stats(key, play_count, first_played, last_played, rating) \
                 VALUES (?1, NULL, NULL, NULL, 2)",
                [&b],
            )
            .expect("stats");
            tx.execute(
                "INSERT INTO lyrics_offsets(key, offset_ms) VALUES ('k', 250)",
                [],
            )
            .expect("offset");
            tx.commit().expect("commit");
        }
        let mut db = Db::open(&v3).expect("upgrade");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        // Tracks, statistics and the other tables keep their rows.
        let keys = [a.clone(), b.clone()];
        let stats = db.stats_for(&keys).expect("stats");
        assert_eq!(
            stats.get(&a),
            Some(&Stats {
                play_count: 7,
                first_played: NOW - 900,
                last_played: NOW - 100,
                rating: 4,
                skip_count: 0,
            })
        );
        assert_eq!(
            stats.get(&b),
            Some(&Stats {
                rating: 2,
                ..Stats::default()
            })
        );
        assert_eq!(db.lyrics_offset("k"), Ok(250));
        assert_eq!(ids(&db, "playcount IS 7 AND rating IS 4").len(), 1);
        assert_eq!(ids(&db, "artist IS X").len(), 3);
        // Old statistics have no skips; the history starts empty.
        let (skips, last): (i64, Option<i64>) = db
            .conn
            .query_row(
                "SELECT skip_count, last_skipped FROM stats WHERE key = ?1",
                [&a],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("row");
        assert_eq!((skips, last), (0, None));
        assert!(db.skip_stats(&keys).expect("skips").is_empty());
        assert_eq!(db.history_len(), Ok(0));
        // The history works on the upgraded file and follows a rename.
        db.record_listen(&Listen {
            key: a.clone(),
            started: NOW - 50,
            listened_ms: 30_000,
            duration_ms: 200_000,
            outcome: Outcome::Skipped,
        })
        .expect("listen");
        assert_eq!(
            db.skip_stats(&keys).expect("skips").get(&a),
            Some(&SkipStats {
                skip_count: 1,
                last_skipped: NOW - 20
            })
        );
        assert_eq!(
            db.stats_for(&keys[..1])
                .expect("stats")
                .get(&a)
                .map(|s| s.play_count),
            Some(7)
        );
        db.rename_path(r"C:\Music\a.flac", r"C:\Music\Moved\a.flac")
            .expect("rename");
        assert_eq!(
            db.listens_of(r"C:\Music\Moved\a.flac#0", 10)
                .expect("listens")
                .len(),
            1
        );
        assert!(db.listens_of(&a, 10).expect("listens").is_empty());
        let ok: String = db
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity");
        assert_eq!(ok, "ok");
        drop(db);
        // Opening again does not migrate again.
        let db = Db::open(&v3).expect("reopen");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        assert_eq!(db.history_len(), Ok(1));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- Library tree -----------------------------------------------------------------

    type Row3 = (Vec<String>, String, u32);

    /// A track from `path|artist|album artist|album|date|genre`.
    fn tagged(row: &str) -> TrackInfo {
        let fields: Vec<&str> = row.split('|').collect();
        let [path, artist, album_artist, album, date, genre] = fields[..] else {
            panic!("bad row {row}");
        };
        TrackInfo {
            album_artist: album_artist.into(),
            date: date.into(),
            ..track(path, "", artist, album, genre)
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).to_owned()).collect()
    }

    /// The entries of `view` as sorted `(path, detail, tracks)`.
    fn entries(db: &Db, view: View) -> Vec<Row3> {
        let mut got: Vec<Row3> = db
            .tree_entries(view)
            .expect("entries")
            .into_iter()
            .map(|e| (e.path, e.detail, e.tracks))
            .collect();
        got.sort();
        got
    }

    fn sorted(expected: &[(&[&str], &str, u32)]) -> Vec<Row3> {
        let mut rows: Vec<Row3> = expected
            .iter()
            .map(|(path, detail, tracks)| (strings(path), (*detail).to_owned(), *tracks))
            .collect();
        rows.sort();
        rows
    }

    fn group(view: View, values: &[&str]) -> Pick {
        Pick::Group(view, strings(values))
    }

    /// Paths of the tracks below a node, in the order returned.
    fn picked(db: &Db, pick: &Pick) -> Vec<String> {
        db.tracks_for(pick)
            .expect("tracks")
            .into_iter()
            .map(|(_, t)| t.path)
            .collect()
    }

    /// Fifteen library tracks with case variants, Turkish letters, unknown values, an
    /// album artist and a multi-value tag, plus one row outside the library and one
    /// missing row.
    fn tree_fixture() -> Db {
        const ROWS: [&str; 15] = [
            r"C:\M\Aster\01.flac|Aster Lane||Porch Light|2017|Folk",
            r"C:\M\Aster\02.flac|aster lane||porch light|2018-05-01|folk",
            r"C:\M\Aster\03.flac|Aster Lane||Porch Light ||Folk",
            r"C:\M\Small\01.flac|Guest Star|ASTER LANE|Small Hours|2020|Pop",
            r"C:\M\Kiyi\01.flac|İlkay Şahin||Kıyı|2018|Türk Sanat Müziği",
            r"C:\M\Kiyi\02.flac|ilkay şahin||KIYI|2018|türk sanat müziği",
            r"C:\M\Kiyi\03.flac|İlkay Şahin||Kıyı|2018|Türk Sanat Müziği",
            r"C:\M\Loose\a.flac|||||",
            r"C:\M\Loose\b.flac|||Loose|1999|",
            // A blank stored value is unknown too.
            r"C:\M\Loose\c.flac| ||Loose|1999|",
            r"C:\M\Mara\01.flac|Mara Velden|||2021|Dream Pop",
            r"C:\M\Queen\01.flac|Queen; David Bowie||Hot Space|1982|Rock; Pop",
            r"C:\M\Hits\01.flac|Sela Moor||Greatest Hits|2005|Pop",
            r"C:\M\Hits\02.flac|Odd Meridian||Greatest Hits|2005|Pop",
            r"C:\M\Hits\03.flac|Odd Meridian||greatest hits|2005|pop",
        ];
        let mut db = mem();
        insert(&mut db, &ROWS.map(tagged));
        let outside = tagged(r"C:\Other\x.flac|Aster Lane||Porch Light|2000|Folk");
        db.upsert_tracks(&[outside], false).expect("upsert");
        let gone = tagged(r"C:\M\Aster\00.flac|Aster Lane||Porch Light|1990|Folk");
        let gone = insert(&mut db, &[gone]);
        assert_eq!(db.mark_missing(&gone, NOW), Ok(1));
        db
    }

    #[test]
    fn tree_artist_album_entries() {
        let db = tree_fixture();
        assert_eq!(
            entries(&db, View::ArtistAlbum),
            sorted(&[
                // Spellings: "Aster Lane" ×2, "aster lane", "ASTER LANE" (album artist);
                // three album spellings once each, the first in byte order shows.
                (&["Aster Lane", "Porch Light"], "2017", 3),
                (&["Aster Lane", "Small Hours"], "2020", 1),
                (&["İlkay Şahin", "Kıyı"], "2018", 3),
                (&["", ""], "", 1),
                (&["", "Loose"], "1999", 2),
                (&["Mara Velden", ""], "2021", 1),
                (&["Queen; David Bowie", "Hot Space"], "1982", 1),
                (&["Sela Moor", "Greatest Hits"], "2005", 1),
                (&["Odd Meridian", "Greatest Hits"], "2005", 2),
            ])
        );
        assert_eq!(db.tree_entries(View::ArtistAlbum).map(|e| e.len()), Ok(9));
        assert_eq!(mem().tree_entries(View::ArtistAlbum), Ok(Vec::new()));
    }

    #[test]
    fn tree_genre_artist_album_entries() {
        let db = tree_fixture();
        assert_eq!(
            entries(&db, View::GenreArtistAlbum),
            sorted(&[
                (&["Folk", "Aster Lane", "Porch Light"], "2017", 3),
                // Within Pop the artist has only the album artist's spelling.
                (&["Pop", "ASTER LANE", "Small Hours"], "2020", 1),
                (&["Türk Sanat Müziği", "İlkay Şahin", "Kıyı"], "2018", 3),
                (&["", "", ""], "", 1),
                (&["", "", "Loose"], "1999", 2),
                (&["Dream Pop", "Mara Velden", ""], "2021", 1),
                (&["Rock; Pop", "Queen; David Bowie", "Hot Space"], "1982", 1),
                (&["Pop", "Sela Moor", "Greatest Hits"], "2005", 1),
                (&["Pop", "Odd Meridian", "Greatest Hits"], "2005", 2),
            ])
        );
    }

    #[test]
    fn tree_year_album_entries() {
        let db = tree_fixture();
        assert_eq!(
            entries(&db, View::YearAlbum),
            sorted(&[
                (&["2017", "Porch Light"], "Aster Lane", 1),
                (&["2018", "porch light"], "aster lane", 1),
                (&["", "Porch Light "], "Aster Lane", 1),
                (&["2020", "Small Hours"], "ASTER LANE", 1),
                (&["2018", "Kıyı"], "İlkay Şahin", 3),
                (&["", ""], "", 1),
                // An unknown artist leaves the detail empty.
                (&["1999", "Loose"], "", 2),
                (&["2021", ""], "Mara Velden", 1),
                (&["1982", "Hot Space"], "Queen; David Bowie", 1),
                // Two artists' albums of one name and year: the more frequent artist.
                (&["2005", "Greatest Hits"], "Odd Meridian", 3),
            ])
        );
    }

    #[test]
    fn tree_folder_entries() {
        let mut db = mem();
        db.add_folder(r"C:\Music\", true).expect("add");
        db.add_folder(r"C:\Music\Jazz", true).expect("add");
        db.add_folder(r"d:\", true).expect("add");
        let paths = [
            r"C:\Music\a.flac",
            r"C:\Music\Artist\Album\01.flac",
            r"C:\Music\Artist\Album\02.flac",
            r"c:\music\ARTIST\album\03.flac",
            r"C:\Music\Artist\b.flac",
            r"C:\Music\Jazz\x.flac",
            r"C:\Music\Jazz\Trio\y.flac",
            r"C:\Music2\c.flac",
            r"D:\d.flac",
            r"D:\Sub\Deeper\e.flac",
            r"E:\Elsewhere\f.flac",
        ];
        let tracks: Vec<TrackInfo> = paths.iter().map(|p| track(p, "", "", "", "")).collect();
        insert(&mut db, &tracks);
        let gone = insert(&mut db, &[track(r"C:\Music\Gone\g.flac", "", "", "", "")]);
        db.mark_missing(&gone, NOW).expect("missing");
        let outside = track(r"C:\Music\Other\h.flac", "", "", "", "");
        db.upsert_tracks(&[outside], false).expect("upsert");
        assert_eq!(
            entries(&db, View::Folder),
            sorted(&[
                (&[r"C:\Music"], "", 1),
                // Case variants of one directory merge; the most frequent spelling shows.
                (&[r"C:\Music", "Artist", "Album"], "", 3),
                (&[r"C:\Music", "Artist"], "", 1),
                // A nested library folder is a root of its own.
                (&[r"C:\Music\Jazz"], "", 1),
                (&[r"C:\Music\Jazz", "Trio"], "", 1),
                // Roots as stored; C:\Music2 and E: are outside every folder.
                (&[r"d:\"], "", 1),
                (&[r"d:\", "Sub", "Deeper"], "", 1),
            ])
        );
        assert_eq!(
            picked(&db, &group(View::Folder, &[r"C:\Music"])),
            strings(&[
                r"C:\Music\a.flac",
                r"C:\Music\Artist\Album\01.flac",
                r"C:\Music\Artist\Album\02.flac",
                r"c:\music\ARTIST\album\03.flac",
                r"C:\Music\Artist\b.flac",
                r"C:\Music\Jazz\Trio\y.flac",
                r"C:\Music\Jazz\x.flac",
            ]),
            "whole components (not C:\\Music2), nested folders included, library order"
        );
        assert_eq!(
            picked(&db, &group(View::Folder, &[r"C:\Music", "artist"])),
            strings(&[
                r"C:\Music\Artist\Album\01.flac",
                r"C:\Music\Artist\Album\02.flac",
                r"c:\music\ARTIST\album\03.flac",
                r"C:\Music\Artist\b.flac",
            ])
        );
        assert_eq!(
            picked(&db, &group(View::Folder, &[r"C:\Music", "Artist", "ALBUM"])).len(),
            3
        );
        assert_eq!(
            picked(&db, &group(View::Folder, &[r"d:\"])),
            strings(&[r"D:\d.flac", r"D:\Sub\Deeper\e.flac"])
        );
        assert_eq!(
            picked(&db, &group(View::Folder, &[r"d:\", "sub"])),
            strings(&[r"D:\Sub\Deeper\e.flac"])
        );
        assert!(picked(&db, &group(View::Folder, &[r"C:\Mus"])).is_empty());
        assert!(picked(&db, &group(View::Folder, &[""])).is_empty());
        assert_eq!(db.tracks_for(&Pick::All).map(|t| t.len()), Ok(paths.len()));
        let no_roots = mem();
        assert_eq!(no_roots.tree_entries(View::Folder), Ok(Vec::new()));
    }

    #[test]
    fn tracks_for_album_view_picks() {
        let db = tree_fixture();
        let aster = strings(&[
            r"C:\M\Aster\01.flac",
            r"C:\M\Aster\02.flac",
            r"C:\M\Aster\03.flac",
            r"C:\M\Small\01.flac",
        ]);
        // Artist only: every spelling, the album artist's included, in library order.
        assert_eq!(
            picked(&db, &group(View::ArtistAlbum, &["aster lane"])),
            aster
        );
        assert_eq!(
            picked(
                &db,
                &group(View::ArtistAlbum, &["Aster Lane", "PORCH LIGHT"])
            ),
            aster[..3]
        );
        // Spellings in different NOCASE classes (İ is not ASCII) are found too.
        assert_eq!(
            picked(&db, &group(View::ArtistAlbum, &["İLKAY ŞAHİN"])),
            strings(&[
                r"C:\M\Kiyi\02.flac",
                r"C:\M\Kiyi\01.flac",
                r"C:\M\Kiyi\03.flac"
            ])
        );
        // Unknown values: NULL, empty and blank alike.
        let loose = strings(&[
            r"C:\M\Loose\a.flac",
            r"C:\M\Loose\b.flac",
            r"C:\M\Loose\c.flac",
        ]);
        assert_eq!(picked(&db, &group(View::ArtistAlbum, &[""])), loose);
        assert_eq!(
            picked(&db, &group(View::ArtistAlbum, &["", " "])),
            strings(&[r"C:\M\Loose\a.flac"])
        );
        assert_eq!(
            picked(&db, &group(View::ArtistAlbum, &["Mara Velden", ""])),
            strings(&[r"C:\M\Mara\01.flac"])
        );
        // Multi-value tags count as one value.
        assert_eq!(
            picked(&db, &group(View::ArtistAlbum, &["queen; david bowie"])),
            strings(&[r"C:\M\Queen\01.flac"])
        );
        assert!(picked(&db, &group(View::ArtistAlbum, &["Queen"])).is_empty());
        assert!(picked(&db, &group(View::ArtistAlbum, &["Nobody"])).is_empty());
        assert!(picked(
            &db,
            &group(View::ArtistAlbum, &["Aster Lane", "Porch Light", "x"])
        )
        .is_empty());
        // Genres.
        assert_eq!(
            picked(&db, &group(View::GenreArtistAlbum, &["FOLK"])),
            aster[..3]
        );
        assert_eq!(
            picked(&db, &group(View::GenreArtistAlbum, &["pop"])),
            strings(&[
                r"C:\M\Small\01.flac",
                r"C:\M\Hits\02.flac",
                r"C:\M\Hits\03.flac",
                r"C:\M\Hits\01.flac",
            ])
        );
        assert_eq!(
            picked(
                &db,
                &group(
                    View::GenreArtistAlbum,
                    &["Pop", "odd meridian", "GREATEST HITS"]
                )
            ),
            strings(&[r"C:\M\Hits\02.flac", r"C:\M\Hits\03.flac"])
        );
        assert_eq!(picked(&db, &group(View::GenreArtistAlbum, &[""])), loose);
        assert_eq!(
            picked(&db, &group(View::GenreArtistAlbum, &["", "", "loose"])),
            loose[1..]
        );
        // Years compare as numbers; an unknown year is NULL.
        assert_eq!(
            picked(&db, &group(View::YearAlbum, &["2018"])),
            strings(&[
                r"C:\M\Aster\02.flac",
                r"C:\M\Kiyi\02.flac",
                r"C:\M\Kiyi\01.flac",
                r"C:\M\Kiyi\03.flac",
            ])
        );
        assert_eq!(
            picked(&db, &group(View::YearAlbum, &["2018", "kiyi"])).len(),
            3
        );
        assert_eq!(
            picked(&db, &group(View::YearAlbum, &[""])),
            strings(&[r"C:\M\Loose\a.flac", r"C:\M\Aster\03.flac"])
        );
        assert_eq!(
            picked(&db, &group(View::YearAlbum, &["", "porch light"])),
            strings(&[r"C:\M\Aster\03.flac"])
        );
        assert!(picked(&db, &group(View::YearAlbum, &["abc"])).is_empty());
        // Everything, and the Radio branch.
        let all = db
            .search(&compile("", NOW).expect("compile"), None)
            .expect("search");
        assert_eq!(all.len(), 15);
        assert_eq!(db.tracks_for(&Pick::All).as_ref(), Ok(&all));
        assert_eq!(
            db.tracks_for(&group(View::YearAlbum, &[])).as_ref(),
            Ok(&all)
        );
        assert_eq!(db.tracks_for(&Pick::Radio), Ok(Vec::new()));
        assert_eq!(db.tracks_for(&Pick::Station("uuid".into())), Ok(Vec::new()));
        assert_eq!(db.tracks_for(&Pick::Browse), Ok(Vec::new()));
    }

    #[test]
    fn tracks_for_matches_the_entry_counts() {
        let db = tree_fixture();
        for view in [View::ArtistAlbum, View::GenreArtistAlbum, View::YearAlbum] {
            let leaves = db.tree_entries(view).expect("entries");
            let mut branches: HashMap<Vec<String>, (Vec<String>, u32)> = HashMap::new();
            for leaf in &leaves {
                let got = db.tracks_for(&Pick::Group(view, leaf.path.clone()));
                assert_eq!(
                    got.map(|t| t.len() as u32),
                    Ok(leaf.tracks),
                    "{view:?} {leaf:?}"
                );
                for depth in 1..leaf.path.len() {
                    let key = leaf.path[..depth].iter().map(|v| group_key(v)).collect();
                    let branch = branches
                        .entry(key)
                        .or_insert_with(|| (leaf.path[..depth].to_vec(), 0));
                    branch.1 += leaf.tracks;
                }
            }
            for (values, tracks) in branches.into_values() {
                let got = db.tracks_for(&Pick::Group(view, values.clone()));
                assert_eq!(
                    got.map(|t| t.len() as u32),
                    Ok(tracks),
                    "{view:?} {values:?}"
                );
            }
        }
    }

    #[test]
    fn tree_queries_use_indexes() {
        let db = tree_fixture();
        let plan = |sql: &str, args: &[Value]| -> String {
            let mut stmt = db
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .expect("plan");
            let rows: Vec<String> = stmt
                .query_map(params_from_iter(args.iter()), |r| r.get(3))
                .expect("query")
                .collect::<rusqlite::Result<_>>()
                .expect("rows");
            rows.join(" | ")
        };
        // Spelling lists walk an index without sorting.
        for (sql, index) in [
            (ARTIST_SPELLINGS, "COVERING INDEX tracks_library"),
            (GENRE_SPELLINGS, "COVERING INDEX tracks_genre"),
        ] {
            let p = plan(sql, &[]);
            assert!(p.contains(index) && !p.contains("TEMP B-TREE"), "{p}");
        }
        let pick_plan = |view: View, values: &[&str]| -> String {
            let filter = pick_filter(&db.conn, view, &strings(values))
                .expect("filter")
                .expect("some");
            plan(&filter.sql(), &filter.args)
        };
        let p = pick_plan(View::ArtistAlbum, &["aster lane", "porch light"]);
        assert!(p.contains("SEARCH t USING INDEX tracks_library"), "{p}");
        let p = pick_plan(View::GenreArtistAlbum, &["pop", "odd meridian"]);
        assert!(p.contains("SEARCH t USING INDEX tracks_library"), "{p}");
        // Unknown artist with a blank spelling besides NULL: `IS NULL OR IN (…)`, an
        // ordered walk; with NULL alone (tags are trimmed when read) a search.
        let p = pick_plan(View::ArtistAlbum, &[""]);
        assert!(p.contains("SCAN t USING INDEX tracks_library"), "{p}");
        assert!(!p.contains("TEMP B-TREE"), "{p}");
        let mut bare = mem();
        insert(&mut bare, &[tagged(r"C:\M\x.flac|||X||")]);
        let filter = pick_filter(&bare.conn, View::ArtistAlbum, &strings(&["", "x"]))
            .expect("filter")
            .expect("some");
        assert_eq!(filter.conds[0], format!("{TREE_ARTIST} IS NULL"));
        // Planned on `db`, whose schema is the same.
        let p = plan(&filter.sql(), &filter.args);
        assert!(p.contains("SEARCH t USING INDEX tracks_library"), "{p}");
        let p = pick_plan(View::GenreArtistAlbum, &["pop"]);
        assert!(p.contains("SEARCH t USING INDEX tracks_genre"), "{p}");
        let p = pick_plan(View::YearAlbum, &["2018", "kiyi"]);
        assert!(p.contains("SEARCH t USING INDEX tracks_year"), "{p}");
        let p = pick_plan(View::YearAlbum, &[""]);
        assert!(p.contains("SEARCH t USING INDEX tracks_year"), "{p}");
        // Folders and everything walk the library index: no sort, however many rows.
        for (view, values) in [
            (View::Folder, &[r"C:\M", "Aster"][..]),
            (View::ArtistAlbum, &[][..]),
        ] {
            let p = pick_plan(view, values);
            assert!(p.contains("SCAN t USING INDEX tracks_library"), "{p}");
            assert!(!p.contains("TEMP B-TREE"), "{p}");
        }
        for view in [View::ArtistAlbum, View::GenreArtistAlbum, View::YearAlbum] {
            let p = plan(&album_sql(view).1, &[]);
            assert!(
                p.starts_with("SCAN t") && p.contains("TEMP B-TREE FOR GROUP BY"),
                "{p}"
            );
        }
    }

    #[test]
    fn group_keys_fold_trim_and_never_null() {
        let db = mem();
        let keys: (String, String, String) = db
            .conn
            .query_row(
                "SELECT lkey(' İstanbul '), lkey(NULL), lkey('ŞEHİR')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("lkey");
        assert_eq!(keys, ("istanbul".into(), String::new(), "şehir".into()));
        assert_eq!(group_key("\u{a0}IŞIK\t"), "işik");
        let mut s = Spellings::default();
        assert_eq!(s.best(false), "");
        s.add("b", 2);
        s.add("B", 1);
        s.add("a", 2);
        s.add(" ", 5);
        assert_eq!((s.best(false), s.best(true), s.tracks()), (" ", "a", 10));
        assert_eq!(
            folder_of(&strings(&[r"C:\", "Music", "Jazz"])).as_deref(),
            Some(r"C:\Music\Jazz")
        );
        assert_eq!(
            folder_of(&strings(&[r"C:\Music\"])).as_deref(),
            Some(r"C:\Music")
        );
        assert_eq!(folder_of(&[]), None);
        assert_eq!(path_below(r"C:\Music\A\B", r"c:\music"), Some(r"A\B"));
        assert_eq!(path_below(r"C:", r"C:\"), Some(""));
        assert_eq!(path_below(r"C:\Music2", r"C:\Music"), None);
    }

    /// README §7.5 tree at 150,000 tracks: release build, ≤ ~300 ms for the album views
    /// and ≤ 50 ms for one artist or album.
    #[test]
    #[ignore = "benchmark: cargo test --release --lib tree_benchmark -- --ignored --nocapture"]
    fn tree_benchmark_150k() {
        const ROWS: usize = 150_000;
        const GENRES: [&str; 20] = [
            "Rock",
            "Pop",
            "Jazz",
            "Folk",
            "Blues",
            "Soul",
            "Metal",
            "Punk",
            "Ambient",
            "Dance",
            "Hip-Hop",
            "Classical",
            "Country",
            "Reggae",
            "Electronic",
            "Hard Rock",
            "Arabesk",
            "Anadolu Rock",
            "Halk Müziği",
            "Türk Sanat Müziği",
        ];
        const WORDS: [&str; 16] = [
            "love", "night", "rain", "fire", "blue", "dream", "road", "home", "gece", "ışık",
            "aşk", "yol", "deniz", "güneş", "yıldız", "İzmir",
        ];
        // 5,000 artists × 3 albums × 10 tracks, one folder per album.
        let names = |i: usize| {
            let (album_no, artist_no) = (i / 10, i / 30);
            let main = format!("{} Artist {artist_no}", WORDS[artist_no % 16]);
            let album = format!("{} Album {album_no}", WORDS[album_no % 16]);
            let path = format!(r"C:\Music\{main}\{album}\{:02} t{i}.flac", i % 10 + 1);
            (main, album, path)
        };
        let dir = temp_dir("tree-bench");
        let mut db = Db::open(&dir.join("library.db")).expect("open");
        db.add_folder(r"C:\Music", true).expect("folder");
        let started = Instant::now();
        let mut batch = Vec::with_capacity(500);
        for i in 0..ROWS {
            let (album_no, artist_no) = (i / 10, i / 30);
            let (main, album, path) = names(i);
            let mut t = track(
                &path,
                &format!("Title {i}"),
                &main,
                &album,
                GENRES[artist_no % GENRES.len()],
            );
            t.track_no = (i % 10 + 1) as u32;
            if album_no % 50 != 7 {
                t.date = (1950 + album_no % 76).to_string();
            }
            if album_no % 4 == 1 {
                // A compilation-style album: guests in the artist tag.
                t.album_artist = main.clone();
                t.artist = format!("{main} feat. Guest {}", i % 100);
            }
            if i % 37 == 0 {
                t.artist = t.artist.to_uppercase();
            }
            if album_no % 100 == 99 {
                t.artist.clear();
                t.album_artist.clear();
                t.album.clear();
            }
            batch.push(t);
            if batch.len() == 500 {
                db.upsert_tracks(&batch, true).expect("upsert");
                batch.clear();
            }
        }
        println!(
            "wrote {ROWS} rows in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        for view in View::ALL {
            let mut best = Duration::MAX;
            let mut leaves = Vec::new();
            for _ in 0..3 {
                let started = Instant::now();
                leaves = db.tree_entries(view).expect("entries");
                best = best.min(started.elapsed());
            }
            let tracks: u64 = leaves.iter().map(|e| u64::from(e.tracks)).sum();
            assert_eq!(tracks, ROWS as u64, "{view:?}");
            println!(
                "{:>8.1} ms  tree_entries({view:?}): {} leaves",
                ms(best),
                leaves.len()
            );
        }
        // A compilation-style album (album artist set, guests in the artist tag).
        let (main, _, path) = names(77_777);
        let (_, t) = db.track_by_path(&path, 0).expect("lookup").expect("row");
        let artist = t.album_artist_or_artist().to_owned();
        assert_eq!(artist, main);
        let year = year_of(&t.date).map(|y| y.to_string()).unwrap_or_default();
        let picks = [
            ("artist", group(View::ArtistAlbum, &[&artist])),
            (
                "artist + album",
                group(View::ArtistAlbum, &[&artist, &t.album]),
            ),
            ("unknown artist", group(View::ArtistAlbum, &[""])),
            ("genre", group(View::GenreArtistAlbum, &[&t.genre])),
            (
                "genre + artist + album",
                group(View::GenreArtistAlbum, &[&t.genre, &artist, &t.album]),
            ),
            ("year", group(View::YearAlbum, &[&year])),
            ("year + album", group(View::YearAlbum, &[&year, &t.album])),
            (
                "folder of an artist",
                group(View::Folder, &[r"C:\Music", &main]),
            ),
            ("library folder", group(View::Folder, &[r"C:\Music"])),
            ("all", Pick::All),
        ];
        for (label, pick) in picks {
            let mut best = Duration::MAX;
            let mut n = 0;
            for _ in 0..3 {
                let started = Instant::now();
                n = db.tracks_for(&pick).expect("tracks").len();
                best = best.min(started.elapsed());
            }
            assert!(n > 0, "{label}");
            println!("{:>8.1} ms  tracks_for({label}): {n} tracks", ms(best));
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Version 6 (Faz 44): a version 5 file gains tempo and key. Its rows (tags
    /// version 1) read as stale; the next reading fills both and keeps the row's
    /// id, added time and statistics.
    #[test]
    fn version_5_files_gain_tempo_and_key() {
        let dir = temp_dir("migrate-v6");
        let v5 = dir.join("v5.db");
        let a = r"C:\Music\a.flac#0".to_owned();
        {
            let mut conn = Connection::open(&v5).expect("open v5");
            register_functions(&conn).expect("functions");
            let fts = fts5_compiled(&conn);
            let tx = conn.transaction().expect("tx");
            for step in &MIGRATIONS[..5] {
                step(&tx, fts).expect("schema");
            }
            tx.pragma_update(None, "user_version", 5).expect("version");
            for (i, path) in [r"C:\Music\a.flac", r"C:\Music\b.flac"].iter().enumerate() {
                tx.execute(
                    "INSERT INTO tracks(path, subsong, size, mtime, added, title, artist, \
                     in_library, tags_version) VALUES (?1, 0, 100, ?2, ?3, ?4, 'X', 1, 1)",
                    params![path, NOW - 500, NOW - 1000, format!("T{i}")],
                )
                .expect("row");
            }
            tx.execute(
                "INSERT INTO stats(key, play_count, first_played, last_played, rating) \
                 VALUES (?1, 3, ?2, ?3, 5)",
                params![a, NOW - 900, NOW - 100],
            )
            .expect("stats");
            tx.commit().expect("commit");
        }
        let mut db = Db::open(&v5).expect("upgrade");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        let rows = db.rows_at_or_under(r"C:\Music").expect("rows");
        assert!(rows.iter().all(|r| r.stale_tags), "{rows:?}");
        let (id, before) = db
            .track_by_path(r"C:\Music\a.flac", 0)
            .expect("lookup")
            .expect("row");
        assert_eq!((before.bpm, before.key.as_str()), (None, ""));
        assert!(ids(&db, "bpm PRESENT").is_empty());
        let fresh = TrackInfo {
            path: r"C:\Music\a.flac".into(),
            title: "T0".into(),
            artist: "X".into(),
            bpm: Some(127.6),
            key: "Am".into(),
            size: 100,
            mtime: NOW - 500,
            added: NOW,
            ..TrackInfo::default()
        };
        db.upsert_tracks(&[fresh], true).expect("upsert");
        let (id_after, after) = db
            .track_by_path(r"C:\Music\a.flac", 0)
            .expect("lookup")
            .expect("row");
        assert_eq!(id_after, id);
        assert_eq!((after.bpm, after.key.as_str()), (Some(127.6), "Am"));
        assert_eq!(after.added, NOW - 1000);
        assert_eq!((after.play_count, after.rating), (3, 5));
        assert_eq!(ids(&db, "bpm IS 128"), vec![id]);
        assert_eq!(ids(&db, "key IS \"A minor\""), vec![id]);
        assert_eq!(ids(&db, "key IS 8A"), vec![id]);
        assert!(ids(&db, "key IS 8B").is_empty());
        let ok: String = db
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity");
        assert_eq!(ok, "ok");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Version 5 (Faz 32c): a version 4 file gains the composer and the tags
    /// version. Its rows read as stale (the next scan reads their files again
    /// once); a new reading fills the composer and keeps the row's id, added
    /// time, statistics and listening history.
    #[test]
    fn version_4_files_gain_the_composer() {
        let dir = temp_dir("migrate-v5");
        let v4 = dir.join("v4.db");
        let a = r"C:\Music\a.flac#0".to_owned();
        {
            let mut conn = Connection::open(&v4).expect("open v4");
            register_functions(&conn).expect("functions");
            let fts = fts5_compiled(&conn);
            let tx = conn.transaction().expect("tx");
            migrate_v1(&tx, fts).expect("schema v1");
            migrate_v2(&tx, fts).expect("schema v2");
            migrate_v3(&tx, fts).expect("schema v3");
            migrate_v4(&tx, fts).expect("schema v4");
            tx.pragma_update(None, "user_version", 4).expect("version");
            for (i, path) in [r"C:\Music\a.flac", r"C:\Music\b.flac"].iter().enumerate() {
                tx.execute(
                    "INSERT INTO tracks(path, subsong, size, mtime, added, title, artist, \
                     in_library) VALUES (?1, 0, 100, ?2, ?3, ?4, 'X', 1)",
                    params![path, NOW - 500, NOW - 1000, format!("T{i}")],
                )
                .expect("row");
            }
            tx.execute(
                "INSERT INTO stats(key, play_count, first_played, last_played, rating) \
                 VALUES (?1, 7, ?2, ?3, 4)",
                params![a, NOW - 900, NOW - 100],
            )
            .expect("stats");
            tx.commit().expect("commit");
        }
        let mut db = Db::open(&v4).expect("upgrade");
        assert_eq!(db.schema_version(), Ok(SCHEMA_VERSION));
        const { assert!(SCHEMA_VERSION >= 5) };
        // The rows from before have no composer and an older tag reading.
        let rows = db.rows_at_or_under(r"C:\Music").expect("rows");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.stale_tags), "{rows:?}");
        let (id, before) = db
            .track_by_path(r"C:\Music\a.flac", 0)
            .expect("lookup")
            .expect("row");
        assert_eq!(before.composer, "");
        assert!(ids(&db, "composer IS bach").is_empty());
        db.record_listen(&Listen {
            key: a.clone(),
            started: NOW - 50,
            listened_ms: 30_000,
            duration_ms: 200_000,
            outcome: Outcome::Completed,
        })
        .expect("listen");
        // The scanner's reading of the unchanged file.
        let fresh = TrackInfo {
            path: r"C:\Music\a.flac".into(),
            title: "T0".into(),
            artist: "X".into(),
            composer: "Bach; Händel".into(),
            size: 100,
            mtime: NOW - 500,
            added: NOW,
            ..TrackInfo::default()
        };
        db.upsert_tracks(&[fresh], true).expect("upsert");
        let (id_after, after) = db
            .track_by_path(r"C:\Music\a.flac", 0)
            .expect("lookup")
            .expect("row");
        assert_eq!(id_after, id);
        assert_eq!(after.composer, "Bach; Händel");
        assert_eq!(after.added, NOW - 1000);
        assert_eq!((after.play_count, after.rating), (7, 4));
        assert_eq!(db.history_len(), Ok(1));
        assert_eq!(db.listens_of(&a, 10).expect("listens").len(), 1);
        let stale: Vec<(String, bool)> = db
            .rows_at_or_under(r"C:\Music")
            .expect("rows")
            .into_iter()
            .map(|r| (r.path, r.stale_tags))
            .collect();
        assert_eq!(
            stale,
            vec![
                (r"C:\Music\a.flac".to_owned(), false),
                (r"C:\Music\b.flac".to_owned(), true)
            ]
        );
        // Each composer is a value of its own for the query language.
        assert_eq!(ids(&db, "composer IS händel"), vec![id]);
        assert_eq!(ids(&db, "composer IS HANDEL").len(), 0);
        assert_eq!(ids(&db, "composer HAS bach"), vec![id]);
        let ok: String = db
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .expect("integrity");
        assert_eq!(ok, "ok");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
