//! `external_tags` (Faz 47): tag values kept in the library for tracks whose
//! files cannot take them ([`crate::library::external`]). One row per track
//! and field: `value` holds the values separated by U+001F, `''` when the
//! field is cleared. Paths are stored normalised and compared without case
//! (`COLLATE NOCASE`, as `tracks.path`), so a key matches its track's row.
//!
//! The table is made by every connection that opens the file (`CREATE TABLE
//! IF NOT EXISTS`) rather than by a schema version step, so it sits beside
//! the numbered migrations without taking a version of its own. Stored
//! tracks have their overlay applied ([`super::upsert_all`]); renames carry
//! it ([`super::move_all`], [`super::Db::rename_files`]).

use super::{normalize_path, Db, OrDbErr};
use crate::library::external::{self, Entry, Overlay};
use rusqlite::{params, Connection, OptionalExtension};

pub(super) const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS external_tags (
    path TEXT NOT NULL COLLATE NOCASE,
    subsong INTEGER NOT NULL,
    field TEXT NOT NULL,
    value TEXT NOT NULL,
    updated INTEGER NOT NULL,
    PRIMARY KEY (path, subsong, field)
);";

/// Whether any track has external tags (upserts skip the lookups when none).
pub(super) fn any(conn: &Connection) -> rusqlite::Result<bool> {
    conn.prepare_cached("SELECT EXISTS (SELECT 1 FROM external_tags)")?
        .query_row([], |r| r.get(0))
}

/// The overlay of `path#subsong`, if it has one.
pub(super) fn overlay_for(
    conn: &Connection,
    path: &str,
    subsong: u32,
) -> rusqlite::Result<Option<Overlay>> {
    let mut stmt = conn.prepare_cached(
        "SELECT field, value FROM external_tags WHERE path = ?1 AND subsong = ?2",
    )?;
    let rows = stmt.query_map(params![normalize_path(path), subsong], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut o = Overlay::new();
    for row in rows {
        let (field, value) = row?;
        o.insert(field, external::decode(&value));
    }
    Ok((!o.is_empty()).then_some(o))
}

/// The rows of `old` (one subsong, or all with `None`) take the path `new`;
/// a row already there is replaced.
pub(super) fn move_path(
    conn: &Connection,
    old: &str,
    new: &str,
    subsong: Option<u32>,
) -> rusqlite::Result<usize> {
    match subsong {
        Some(s) => conn
            .prepare_cached(
                "UPDATE OR REPLACE external_tags SET path = ?2 WHERE path = ?1 AND subsong = ?3",
            )?
            .execute(params![old, new, s]),
        None => conn
            .prepare_cached("UPDATE OR REPLACE external_tags SET path = ?2 WHERE path = ?1")?
            .execute(params![old, new]),
    }
}

impl Db {
    /// Every track's external tags (the window keeps them, Faz 47).
    pub fn external_tags(&self) -> Result<Vec<Entry>, String> {
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT path, subsong, field, value FROM external_tags ORDER BY path, subsong",
            )
            .db()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .db()?;
        let mut out: Vec<Entry> = Vec::new();
        for row in rows {
            let (path, subsong, field, value) = row.db()?;
            let subsong = subsong.clamp(0, i64::from(u32::MAX)) as u32;
            let same = out
                .last()
                .is_some_and(|(p, s, _)| *s == subsong && p.eq_ignore_ascii_case(&path));
            if !same {
                out.push((path, subsong, Overlay::new()));
            }
            if let Some((_, _, o)) = out.last_mut() {
                o.insert(field, external::decode(&value));
            }
        }
        Ok(out)
    }

    /// The external tags of `path#subsong`.
    pub fn external_for(&self, path: &str, subsong: u32) -> Result<Option<Overlay>, String> {
        overlay_for(&self.conn, path, subsong).db()
    }

    /// Replaces the external tags of `path#subsong` with `o` (an empty
    /// overlay removes them), in one transaction.
    pub fn set_external(
        &mut self,
        path: &str,
        subsong: u32,
        o: &Overlay,
        now: i64,
    ) -> Result<(), String> {
        let path = normalize_path(path);
        let tx = self.conn.transaction().db()?;
        tx.prepare_cached("DELETE FROM external_tags WHERE path = ?1 AND subsong = ?2")
            .db()?
            .execute(params![path, subsong])
            .db()?;
        {
            let mut add = tx
                .prepare_cached(
                    "INSERT INTO external_tags(path, subsong, field, value, updated)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )
                .db()?;
            for (field, values) in o {
                add.execute(params![path, subsong, field, external::encode(values), now])
                    .db()?;
            }
        }
        tx.commit().db()
    }

    /// The stored row of `path#subsong` without its statistics, for applying
    /// a changed overlay (`None`: the track has no row).
    pub fn external_row(
        &self,
        path: &str,
        subsong: u32,
    ) -> Result<Option<crate::library::track::TrackInfo>, String> {
        Ok(self.track_by_path(path, subsong)?.map(|(_, t)| t))
    }

    /// How many tracks have external tags.
    pub fn external_count(&self) -> Result<usize, String> {
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM (SELECT 1 FROM external_tags GROUP BY path, subsong)",
            )
            .db()?
            .query_row([], |r| r.get(0))
            .optional()
            .db()?
            .unwrap_or(0);
        Ok(n.max(0) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::query::compile;
    use crate::library::track::TrackInfo;

    const NOW: i64 = 1_700_000_000;

    fn track(path: &str, subsong: u32, title: &str, genre: &str) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            subsong,
            title: title.into(),
            artist: "Mara Velden".into(),
            album: "Glass Orchard".into(),
            genre: genre.into(),
            duration_ms: 1000,
            size: 10,
            mtime: 5,
            ..Default::default()
        }
    }

    fn o(pairs: &[(&str, &[&str])]) -> Overlay {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    fn found(db: &Db, query: &str) -> Vec<String> {
        let q = compile(query, NOW).expect("compile");
        let mut titles: Vec<String> = db
            .search(&q, None)
            .expect("search")
            .into_iter()
            .map(|(_, t)| t.title)
            .collect();
        titles.sort();
        titles
    }

    /// The overlay wins over the file's tags in the stored row, in queries
    /// and in the tree, and stays across rescans (every upsert of the file's
    /// tags applies it again); CUE tracks have their own keys.
    #[test]
    fn overlays_lie_over_stored_tracks_and_survive_rescans() {
        let mut db = Db::open_in_memory().expect("db");
        db.upsert_tracks(
            &[
                track("C:\\M\\a.wav", 0, "A", "Rock"),
                track("C:\\M\\image.flac", 1, "One", "Rock"),
                track("C:\\M\\image.flac", 2, "Two", "Rock"),
            ],
            true,
        )
        .expect("upsert");
        db.set_external(
            "c:/m/A.WAV",
            0,
            &o(&[("Genre", &["Jazz"]), ("Title", &["A (library)"])]),
            NOW,
        )
        .expect("set");
        db.set_external("C:\\M\\image.flac", 2, &o(&[("Genre", &["Ambient"])]), NOW)
            .expect("set");
        // Nothing stored changed yet: the next upsert of each file applies it,
        // as a rescan does (the window's library service upserts at once).
        db.upsert_tracks(
            &[
                track("C:\\M\\a.wav", 0, "A", "Rock"),
                track("C:\\M\\image.flac", 1, "One", "Rock"),
                track("C:\\M\\image.flac", 2, "Two", "Rock"),
            ],
            true,
        )
        .expect("rescan");
        assert_eq!(found(&db, "genre IS jazz"), ["A (library)"]);
        assert_eq!(found(&db, "genre IS ambient"), ["Two"]);
        assert_eq!(found(&db, "genre IS rock"), ["One"]);
        assert_eq!(found(&db, "library"), ["A (library)"], "word search");
        let (_, row) = db
            .track_by_path("C:\\M\\a.wav", 0)
            .expect("row")
            .expect("present");
        assert_eq!(row.genre, "Jazz");
        // The overlays read back by key, and as a whole.
        assert_eq!(
            db.external_for("C:\\m\\a.wav", 0).expect("get"),
            Some(o(&[("Genre", &["Jazz"]), ("Title", &["A (library)"])]))
        );
        assert_eq!(db.external_for("C:\\M\\image.flac", 1).expect("get"), None);
        let all = db.external_tags().expect("all");
        assert_eq!(all.len(), 2);
        assert_eq!(db.external_count().expect("count"), 2);
        // Removed: the next upsert stores the file's tags again.
        db.set_external("C:\\M\\a.wav", 0, &Overlay::new(), NOW)
            .expect("clear");
        db.upsert_tracks(&[track("C:\\M\\a.wav", 0, "A", "Rock")], true)
            .expect("rescan");
        assert_eq!(found(&db, "genre IS jazz"), Vec::<String>::new());
        assert_eq!(db.external_count().expect("count"), 1);
    }

    /// Renames (the organizer's, the watcher's) carry the overlay with the
    /// row; files without a row carry theirs too.
    #[test]
    fn renames_carry_external_tags() {
        let mut db = Db::open_in_memory().expect("db");
        db.upsert_tracks(&[track("C:\\M\\a.wav", 0, "A", "Rock")], true)
            .expect("upsert");
        db.set_external("C:\\M\\a.wav", 0, &o(&[("Genre", &["Jazz"])]), NOW)
            .expect("set");
        db.set_external("C:\\M\\loose.wav", 0, &o(&[("Title", &["Loose"])]), NOW)
            .expect("set");
        db.rename_files(&[
            ("C:\\M\\a.wav".into(), "D:\\N\\b.wav".into()),
            ("C:\\M\\loose.wav".into(), "D:\\N\\loose.wav".into()),
        ])
        .expect("rename");
        assert_eq!(db.external_for("C:\\M\\a.wav", 0).expect("get"), None);
        assert_eq!(
            db.external_for("d:\\n\\B.wav", 0).expect("get"),
            Some(o(&[("Genre", &["Jazz"])]))
        );
        assert!(db
            .external_for("D:\\N\\loose.wav", 0)
            .expect("get")
            .is_some());
        // A folder renamed under the watcher.
        db.rename_path("D:\\N", "E:\\Moved").expect("rename");
        assert!(db
            .external_for("E:\\Moved\\b.wav", 0)
            .expect("get")
            .is_some());
        // The table is made again (and kept) when the file is opened again.
        assert!(any(&db.conn).expect("any"));
    }
}
