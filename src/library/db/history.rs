//! Listening history (Faz 29): one row per listen in `plays`, skips on `stats`.
//!
//! * `play_keys` holds each track key (`path#subsong`, the key of `stats`) once and
//!   `plays` rows refer to it by id: the key repeated in every listen would add
//!   ~80 MB at 500,000 listens and double what every statistic reads.
//! * `plays` is clustered by start time (`WITHOUT ROWID`, primary key
//!   `(started, kid)`): a period is one contiguous range of the table, and recording
//!   the same listen (same key, same start) again replaces it.
//! * Keys follow renames like statistics do: the `stats_key_au` trigger moves a
//!   key's listens whenever its `stats` row changes key ([`Db::rename_path`], moved
//!   files found by the scanner), merging them into the new key's listens. For that,
//!   every key with listens has a `stats` row: [`Db::record_listen`] creates one
//!   (play count 0) and clearing a rating keeps it.
//! * Retention: the newest [`HISTORY_MAX`] listens are kept. [`Db::trim_history`]
//!   drops older ones and the keys no listen refers to any more; the library writer
//!   runs it at startup, like [`Db::purge_missing`]. `stats` keeps its totals.
//! * The play count stays with [`Db::record_play`] (README §10.5: counted once half
//!   the track or 240 s was heard); [`Db::record_listen`] logs the listen when it
//!   ends and counts skips (`stats.skip_count`, `stats.last_skipped`).

use super::{any_case_key, data_version, open_side, to_i64, to_u32, Db, OrDbErr, STATS_BULK};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::collections::HashMap;

/// Listens kept by [`Db::trim_history`]: 50 a day for 27 years. The statistics'
/// speed targets are measured at this size.
pub const HISTORY_MAX: usize = 500_000;

/// Schema version 4 (see the module notes). `skip_count` is NOT NULL so that the
/// statistics need no `COALESCE`; `last_skipped` is NULL until the first skip, like
/// `last_played`.
pub(super) const SCHEMA_V4: &str = "
ALTER TABLE stats ADD COLUMN skip_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE stats ADD COLUMN last_skipped INTEGER;
CREATE TABLE play_keys(id INTEGER PRIMARY KEY, key TEXT NOT NULL UNIQUE);
CREATE TABLE plays(
  started INTEGER NOT NULL, kid INTEGER NOT NULL, listened_ms INTEGER NOT NULL,
  duration_ms INTEGER NOT NULL, outcome INTEGER NOT NULL,
  PRIMARY KEY(started, kid)) WITHOUT ROWID;
CREATE INDEX plays_kid ON plays(kid);
CREATE TRIGGER stats_key_au AFTER UPDATE OF key ON stats WHEN old.key IS NOT new.key
BEGIN
  UPDATE OR REPLACE plays SET kid = (SELECT id FROM play_keys WHERE key = new.key)
    WHERE kid = (SELECT id FROM play_keys WHERE key = old.key)
      AND EXISTS (SELECT 1 FROM play_keys WHERE key = new.key);
  DELETE FROM play_keys
    WHERE key = old.key AND EXISTS (SELECT 1 FROM play_keys WHERE key = new.key);
  UPDATE play_keys SET key = new.key WHERE key = old.key;
END;
";

/// How a listen ended (`plays.outcome`: 0 partial, 1 completed, 2 skipped). See
/// [`crate::library::stats::classify`] for the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// Heard for a while without counting as a play or being skipped: playback
    /// stopped, or the end was reached after seeking past most of the track.
    Partial,
    /// Counted as a play (README §10.5).
    Completed,
    /// The listener moved on to another track early.
    Skipped,
}

impl Outcome {
    /// The value stored in `plays.outcome`.
    pub fn code(self) -> i64 {
        match self {
            Outcome::Partial => 0,
            Outcome::Completed => 1,
            Outcome::Skipped => 2,
        }
    }

    /// The outcome of a stored value (unknown values read as partial).
    pub fn from_code(code: i64) -> Outcome {
        match code {
            1 => Outcome::Completed,
            2 => Outcome::Skipped,
            _ => Outcome::Partial,
        }
    }
}

/// One listen of the history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listen {
    /// `path#subsong` ([`crate::library::track::TrackInfo::key`]).
    pub key: String,
    /// When the listen started, Unix seconds.
    pub started: i64,
    /// Time actually listened, seeks excluded, in ms.
    pub listened_ms: u64,
    /// Duration of the track in ms; 0 = unknown.
    pub duration_ms: u64,
    pub outcome: Outcome,
}

/// Skips of one track key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkipStats {
    pub skip_count: u32,
    /// Unix seconds of the last skip; 0 = never skipped.
    pub last_skipped: i64,
}

impl Db {
    /// Records one finished listen. A skip also counts on the key's statistics
    /// (`skip_count + 1`, `last_skipped` = start + time listened); the play count is
    /// [`Db::record_play`]'s. Recording a listen with the same key and start again
    /// replaces it (a skip is not counted twice). Stream addresses are not tracks
    /// and are ignored, as are empty keys. The key takes the stored spelling of its
    /// track's path, as in [`Db::record_play`].
    pub fn record_listen(&self, listen: &Listen) -> Result<(), String> {
        if listen.key.is_empty() || is_stream_key(&listen.key) {
            return Ok(());
        }
        let key = self
            .canonical_key(&listen.key)?
            .unwrap_or_else(|| listen.key.clone());
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        tx.prepare_cached(
            "INSERT INTO stats(key, play_count) VALUES (?1, 0) ON CONFLICT(key) DO NOTHING",
        )
        .db()?
        .execute([&key])
        .db()?;
        tx.prepare_cached("INSERT INTO play_keys(key) VALUES (?1) ON CONFLICT(key) DO NOTHING")
            .db()?
            .execute([&key])
            .db()?;
        let kid: i64 = tx
            .prepare_cached("SELECT id FROM play_keys WHERE key = ?1")
            .db()?
            .query_row([&key], |r| r.get(0))
            .db()?;
        let before: Option<i64> = tx
            .prepare_cached("SELECT outcome FROM plays WHERE started = ?1 AND kid = ?2")
            .db()?
            .query_row(params![listen.started, kid], |r| r.get(0))
            .optional()
            .db()?;
        tx.prepare_cached(
            "INSERT OR REPLACE INTO plays(started, kid, listened_ms, duration_ms, outcome)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .db()?
        .execute(params![
            listen.started,
            kid,
            to_i64(listen.listened_ms),
            to_i64(listen.duration_ms),
            listen.outcome.code()
        ])
        .db()?;
        let was_skip = before == Some(Outcome::Skipped.code());
        let is_skip = listen.outcome == Outcome::Skipped;
        if is_skip && !was_skip {
            let at = listen
                .started
                .saturating_add(to_i64(listen.listened_ms / 1000));
            tx.prepare_cached(
                "UPDATE stats SET skip_count = skip_count + 1,
                   last_skipped = MAX(COALESCE(last_skipped, 0), ?2) WHERE key = ?1",
            )
            .db()?
            .execute(params![key, at])
            .db()?;
        } else if was_skip && !is_skip {
            tx.prepare_cached(
                "UPDATE stats SET skip_count = MAX(skip_count - 1, 0) WHERE key = ?1",
            )
            .db()?
            .execute([&key])
            .db()?;
        }
        tx.commit().db()
    }

    /// Keeps the newest `keep` listens (by start time) and deletes older ones, with
    /// the keys no listen refers to any more; statistics stay. Returns the number of
    /// listens deleted. At [`HISTORY_MAX`] listens it takes ~7 ms when nothing goes
    /// and ~30 ms when listens go (the keys left without any are then looked for).
    pub fn trim_history(&self, keep: usize) -> Result<usize, String> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate).db()?;
        let deleted = if keep == 0 {
            tx.execute("DELETE FROM plays", []).db()?
        } else {
            let offset = i64::try_from(keep - 1).unwrap_or(i64::MAX);
            let oldest_kept: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT started, kid FROM plays ORDER BY started DESC, kid DESC \
                     LIMIT 1 OFFSET ?1",
                    [offset],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .db()?;
            match oldest_kept {
                Some((started, kid)) => tx
                    .execute(
                        "DELETE FROM plays WHERE started < ?1 OR (started = ?1 AND kid < ?2)",
                        params![started, kid],
                    )
                    .db()?,
                None => 0,
            }
        };
        if deleted > 0 {
            tx.execute(
                "DELETE FROM play_keys WHERE NOT EXISTS \
                 (SELECT 1 FROM plays WHERE plays.kid = play_keys.id)",
                [],
            )
            .db()?;
        }
        tx.commit().db()?;
        Ok(deleted)
    }

    /// Deletes the whole listening history (Preferences "clear history"); play
    /// counts, skip counts and ratings stay. Returns the number of listens deleted.
    pub fn clear_history(&self) -> Result<usize, String> {
        self.trim_history(0)
    }

    /// Number of listens in the history.
    pub fn history_len(&self) -> Result<u64, String> {
        self.conn
            .prepare_cached("SELECT COUNT(*) FROM plays")
            .db()?
            .query_row([], |r| r.get::<_, i64>(0))
            .db()
            .map(|n| u64::try_from(n).unwrap_or(0))
    }

    /// The newest `limit` listens, newest first (same start: higher key id first).
    pub fn recent_listens(&self, limit: usize) -> Result<Vec<Listen>, String> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT k.key, p.started, p.listened_ms, p.duration_ms, p.outcome \
                 FROM plays p JOIN play_keys k ON k.id = p.kid \
                 ORDER BY p.started DESC, p.kid DESC LIMIT ?1",
            )
            .db()?;
        let rows = stmt.query_map([limit], listen_from_row).db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    /// The newest `limit` listens of one track key, newest first (a key differing
    /// only in case from a stored track finds that track's listens).
    pub fn listens_of(&self, key: &str, limit: usize) -> Result<Vec<Listen>, String> {
        let key = self.canonical_key(key)?.unwrap_or_else(|| key.to_owned());
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT k.key, p.started, p.listened_ms, p.duration_ms, p.outcome \
                 FROM play_keys k JOIN plays p ON p.kid = k.id WHERE k.key = ?1 \
                 ORDER BY p.started DESC LIMIT ?2",
            )
            .db()?;
        let rows = stmt.query_map(params![key, limit], listen_from_row).db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()
    }

    /// Skip statistics of the given keys; keys never skipped are absent. As with
    /// [`Db::stats_for`], a key differing only in case from a stored one finds it;
    /// from [`STATS_BULK`] keys on, the skipped rows are read in one pass.
    pub fn skip_stats(&self, keys: &[String]) -> Result<HashMap<String, SkipStats>, String> {
        let mut out = HashMap::new();
        if keys.len() >= STATS_BULK {
            let mut skipped: HashMap<String, SkipStats> = HashMap::new();
            let mut stmt = self
                .conn
                .prepare_cached(
                    "SELECT key, skip_count, last_skipped FROM stats WHERE skip_count > 0",
                )
                .db()?;
            let mut rows = stmt.query([]).db()?;
            while let Some(r) = rows.next().db()? {
                let Some(key) = r.get::<_, Option<String>>(0).db()? else {
                    continue;
                };
                let stats = skip_from_row(r, 1).db()?;
                if let Some(probe) = any_case_key(&key) {
                    skipped.entry(probe).or_insert(stats);
                }
            }
            for key in keys {
                if let Some(stats) = any_case_key(key).and_then(|k| skipped.get(&k)) {
                    out.insert(key.clone(), *stats);
                }
            }
            return Ok(out);
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT skip_count, last_skipped FROM stats WHERE key = ?1")
            .db()?;
        for key in keys {
            let mut found = stmt
                .query_row([key], |r| skip_from_row(r, 0))
                .optional()
                .db()?;
            if found.is_none() {
                if let Some(canonical) = self.canonical_key(key)? {
                    found = stmt
                        .query_row([&canonical], |r| skip_from_row(r, 0))
                        .optional()
                        .db()?;
                }
            }
            if let Some(stats) = found.filter(|s| s.skip_count > 0) {
                out.insert(key.clone(), stats);
            }
        }
        Ok(out)
    }

    /// The connection, for the read-only queries of [`crate::library::stats`]. Writes
    /// go through `Db` methods (the SQL functions and triggers rely on that).
    pub(crate) fn stats_conn(&self) -> &Connection {
        &self.conn
    }

    /// Runs `side` on the side connection (read only, opened on first use; see
    /// [`Db::search_ids`]) while `main` runs on this one, for statistics that read
    /// two long passes. `None` (both results dropped) when there is no side
    /// connection (a database in memory, an open transaction, a failed open or
    /// read) or when another connection committed meanwhile (`PRAGMA
    /// data_version`), so that the two may have read different states: the caller
    /// then reads on its own, in one transaction. Errors are `main`'s.
    pub(crate) fn read_beside<A, B: Send>(
        &self,
        main: impl FnOnce(&Connection) -> Result<A, String>,
        side: impl FnOnce(&Connection) -> Result<B, String> + Send,
    ) -> Result<Option<(A, B)>, String> {
        let Some(path) = self.path.as_deref() else {
            return Ok(None);
        };
        if !self.conn.is_autocommit() {
            return Ok(None);
        }
        let before = data_version(&self.conn).db()?;
        let slot = &self.side;
        let (main, side) = std::thread::scope(|s| {
            let reading = s.spawn(move || {
                let mut conn = slot.lock().ok()?;
                if conn.is_none() {
                    *conn = open_side(path).ok();
                }
                side(conn.as_ref()?).ok()
            });
            (main(&self.conn), reading.join().ok().flatten())
        });
        let main = main?;
        match side {
            Some(side) if data_version(&self.conn).db()? == before => Ok(Some((main, side))),
            _ => Ok(None),
        }
    }
}

/// Whether a key is a stream address (`http://…#0`), as `TrackInfo::is_stream` tells.
fn is_stream_key(key: &str) -> bool {
    let b = key.as_bytes();
    let starts = |prefix: &[u8]| {
        b.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    starts(b"http://") || starts(b"https://")
}

fn listen_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Listen> {
    let int = |i: usize| -> rusqlite::Result<i64> { Ok(r.get::<_, Option<i64>>(i)?.unwrap_or(0)) };
    Ok(Listen {
        key: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
        started: int(1)?,
        listened_ms: int(2)?.max(0) as u64,
        duration_ms: int(3)?.max(0) as u64,
        outcome: Outcome::from_code(int(4)?),
    })
}

/// `skip_count, last_skipped` from column `at` on.
fn skip_from_row(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<SkipStats> {
    Ok(SkipStats {
        skip_count: to_u32(r.get::<_, Option<i64>>(at)?.unwrap_or(0)),
        last_skipped: r.get::<_, Option<i64>>(at + 1)?.unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_read_beside_and_memory_does_not() {
        let dir = std::env::temp_dir().join(format!("lorem-history-side-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let db = Db::open(&dir.join("library.db")).expect("file db");
        let count = |conn: &Connection| -> Result<i64, String> {
            conn.query_row("SELECT COUNT(*) FROM plays", [], |r| r.get(0))
                .map_err(|e| e.to_string())
        };
        assert_eq!(db.read_beside(count, count), Ok(Some((0, 0))));
        // A failing side read gives `None`; a failing main read is the error.
        let fail = |_: &Connection| -> Result<i64, String> { Err("no".into()) };
        assert_eq!(db.read_beside(count, fail), Ok(None));
        assert_eq!(db.read_beside(fail, count), Err("no".into()));
        drop(db);
        let memory = Db::open_in_memory().expect("memory db");
        assert_eq!(memory.read_beside(count, count), Ok(None));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
