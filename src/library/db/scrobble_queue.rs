//! `scrobble_queue` (README §10.1, §16): scrobbles waiting for Last.fm or
//! ListenBrainz. Every scrobble is stored here before it is sent and removed once
//! the service has taken it, so nothing is lost offline or across restarts.

use super::{Db, OrDbErr};
use rusqlite::{params, params_from_iter};

/// One waiting scrobble.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedScrobble {
    pub id: i64,
    /// `"lastfm"` or `"listenbrainz"`.
    pub service: String,
    /// [`crate::integrations::scrobble::ScrobbleItem`] as JSON.
    pub payload: String,
    /// Unix time it was queued.
    pub created: i64,
    /// Failed attempts so far.
    pub attempts: u32,
}

impl Db {
    /// Queues a scrobble for `service`; returns its id.
    pub fn queue_scrobble(
        &self,
        service: &str,
        payload: &str,
        created: i64,
    ) -> Result<i64, String> {
        self.conn
            .prepare_cached(
                "INSERT INTO scrobble_queue(service, payload, created, attempts) \
                 VALUES (?1, ?2, ?3, 0)",
            )
            .db()?
            .execute(params![service, payload, created])
            .db()?;
        Ok(self.conn.last_insert_rowid())
    }

    /// The oldest `limit` scrobbles of `service`, oldest first.
    pub fn queued_scrobbles(
        &self,
        service: &str,
        limit: usize,
    ) -> Result<Vec<QueuedScrobble>, String> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.conn
            .prepare_cached(
                "SELECT id, service, payload, created, attempts FROM scrobble_queue \
                 WHERE service = ?1 ORDER BY id LIMIT ?2",
            )
            .db()?
            .query_map(params![service, limit], |r| {
                Ok(QueuedScrobble {
                    id: r.get(0)?,
                    service: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    payload: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    created: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    attempts: r
                        .get::<_, Option<i64>>(4)?
                        .map_or(0, |a| u32::try_from(a.max(0)).unwrap_or(u32::MAX)),
                })
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()
    }

    /// Number of scrobbles waiting for `service`.
    pub fn queued_scrobble_count(&self, service: &str) -> Result<u64, String> {
        self.conn
            .prepare_cached("SELECT COUNT(*) FROM scrobble_queue WHERE service = ?1")
            .db()?
            .query_row([service], |r| r.get::<_, i64>(0))
            .db()
            .map(|n| u64::try_from(n).unwrap_or(0))
    }

    /// Removes the scrobbles `ids` (sent, or dropped for good); returns how many.
    pub fn remove_scrobbles(&self, ids: &[i64]) -> Result<usize, String> {
        self.for_ids("DELETE FROM scrobble_queue WHERE id IN", ids)
    }

    /// Counts one more failed attempt for the scrobbles `ids`.
    pub fn bump_scrobble_attempts(&self, ids: &[i64]) -> Result<usize, String> {
        self.for_ids(
            "UPDATE scrobble_queue SET attempts = COALESCE(attempts, 0) + 1 WHERE id IN",
            ids,
        )
    }

    /// Runs `sql (?, ?, …)` for `ids` in chunks; returns the rows changed.
    fn for_ids(&self, sql: &str, ids: &[i64]) -> Result<usize, String> {
        let mut changed = 0;
        for chunk in ids.chunks(super::ID_CHUNK) {
            let marks = vec!["?"; chunk.len()].join(", ");
            changed += self
                .conn
                .execute(&format!("{sql} ({marks})"), params_from_iter(chunk))
                .db()?;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A fresh folder under `%TEMP%`, removed on drop.
    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn queue_keeps_order_counts_attempts_and_survives_reopening() {
        let dir =
            TempDir(std::env::temp_dir().join(format!("lorem-db-scrobble-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&dir.0);
        let path = dir.0.join("library.db");
        let db = Db::open(&path).unwrap();
        let ids: Vec<i64> = (0..5)
            .map(|i| {
                db.queue_scrobble("lastfm", &format!("{{\"n\":{i}}}"), 100 + i)
                    .unwrap()
            })
            .collect();
        db.queue_scrobble("listenbrainz", "{}", 200).unwrap();
        assert_eq!(db.queued_scrobble_count("lastfm").unwrap(), 5);
        assert_eq!(db.queued_scrobble_count("listenbrainz").unwrap(), 1);
        assert_eq!(db.queued_scrobble_count("other").unwrap(), 0);

        let first = db.queued_scrobbles("lastfm", 3).unwrap();
        assert_eq!(first.iter().map(|q| q.id).collect::<Vec<_>>(), ids[..3]);
        assert_eq!(first[0].payload, "{\"n\":0}");
        assert_eq!((first[0].created, first[0].attempts), (100, 0));
        assert_eq!(first[0].service, "lastfm");

        assert_eq!(db.bump_scrobble_attempts(&ids[..2]).unwrap(), 2);
        assert_eq!(db.bump_scrobble_attempts(&ids[..1]).unwrap(), 1);
        assert_eq!(db.remove_scrobbles(&ids[3..]).unwrap(), 2);
        assert_eq!(db.remove_scrobbles(&[]).unwrap(), 0);
        drop(db);

        // Another connection (a restart) sees the same queue.
        let db = Db::open(&path).unwrap();
        let rest = db.queued_scrobbles("lastfm", 50).unwrap();
        assert_eq!(
            rest.iter().map(|q| (q.id, q.attempts)).collect::<Vec<_>>(),
            [(ids[0], 2), (ids[1], 1), (ids[2], 0)]
        );
        assert_eq!(db.queued_scrobbles("listenbrainz", 50).unwrap().len(), 1);
    }

    #[test]
    fn many_ids_are_chunked() {
        let db = Db::open_in_memory().unwrap();
        let ids: Vec<i64> = (0..1_200)
            .map(|i| db.queue_scrobble("lastfm", "{}", i).unwrap())
            .collect();
        assert_eq!(db.bump_scrobble_attempts(&ids).unwrap(), 1_200);
        assert_eq!(db.queued_scrobbles("lastfm", 50).unwrap().len(), 50);
        assert_eq!(db.remove_scrobbles(&ids).unwrap(), 1_200);
        assert_eq!(db.queued_scrobble_count("lastfm").unwrap(), 0);
    }
}
