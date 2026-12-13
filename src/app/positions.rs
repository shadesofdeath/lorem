//! Resume points of long tracks (Faz 24): audiobooks, podcasts and long mixes
//! continue where they were left. A track of at least [`MIN_DURATION_MS`]
//! left more than [`EDGE_MS`] from both ends keeps its position; starting it
//! again from the beginning continues there. Leaving it near either end (or
//! letting it finish) forgets the position. The newest [`MAX_ENTRIES`] are
//! kept in `positions.tsv` in the data folder: one `position_ms`, `unix
//! seconds`, `key` line per track, tab separated (the key last: `path#subsong`).

use std::io;
use std::path::Path;

/// Shortest track that keeps a resume point.
pub const MIN_DURATION_MS: u64 = 20 * 60_000;
/// Positions this close to the start or the end are not kept.
pub const EDGE_MS: u64 = 30_000;
/// Resume points kept; the oldest go first.
pub const MAX_ENTRIES: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Positions {
    /// (folded key, position ms, unix seconds), oldest first.
    entries: Vec<(String, u64, i64)>,
    dirty: bool,
}

/// Keys compare without case, like Windows paths.
fn fold(key: &str) -> String {
    key.to_lowercase()
}

impl Positions {
    /// A track long enough to keep a resume point.
    pub fn long_enough(duration_ms: u64) -> bool {
        duration_ms >= MIN_DURATION_MS
    }

    /// Reads `positions.tsv` text; malformed lines are skipped.
    pub fn parse(text: &str) -> Positions {
        let mut p = Positions::default();
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(pos), Some(when), Some(key)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Ok(pos), Ok(when)) = (pos.trim().parse::<u64>(), when.trim().parse::<i64>())
            else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            let key = fold(key);
            p.entries.retain(|(k, ..)| *k != key);
            p.entries.push((key, pos, when));
        }
        p.trim();
        p.dirty = false;
        p
    }

    /// The file's resume points; none when it is missing or unreadable.
    pub fn load(path: &Path) -> Positions {
        match std::fs::read_to_string(path) {
            Ok(text) => Positions::parse(&text),
            Err(e) => {
                if e.kind() != io::ErrorKind::NotFound {
                    crate::log_error!("resume points: {e}");
                }
                Positions::default()
            }
        }
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        for (key, pos, when) in &self.entries {
            s.push_str(&format!("{pos}\t{when}\t{key}\n"));
        }
        s
    }

    /// Writes the file if something changed (through a temporary file, so a
    /// crash leaves the old one).
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tsv.tmp");
        std::fs::write(&tmp, self.to_text())?;
        std::fs::rename(&tmp, path)?;
        self.dirty = false;
        Ok(())
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Where `key` was left.
    pub fn get(&self, key: &str) -> Option<u64> {
        let key = fold(key);
        self.entries
            .iter()
            .find(|(k, ..)| *k == key)
            .map(|&(_, p, _)| p)
    }

    /// Track `key` (`duration_ms` long) was left at `pos_ms`: kept when the
    /// track is long and the position is away from both ends, else forgotten.
    pub fn left_at(&mut self, key: &str, duration_ms: u64, pos_ms: u64, now_unix: i64) {
        let key = fold(key);
        let keep = Positions::long_enough(duration_ms)
            && pos_ms >= EDGE_MS
            && pos_ms.saturating_add(EDGE_MS) <= duration_ms;
        let before = self.entries.len();
        let old = self
            .entries
            .iter()
            .position(|(k, ..)| *k == key)
            .map(|i| self.entries.remove(i));
        if keep {
            self.entries.push((key, pos_ms, now_unix));
            self.trim();
            if old.map(|(_, p, _)| p) != Some(pos_ms) {
                self.dirty = true;
            }
        } else if self.entries.len() != before {
            self.dirty = true;
        }
    }

    fn trim(&mut self) {
        if self.entries.len() > MAX_ENTRIES {
            let extra = self.entries.len() - MAX_ENTRIES;
            self.entries.drain(..extra);
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60_000;

    #[test]
    fn long_tracks_keep_their_place_away_from_the_ends() {
        let mut p = Positions::default();
        p.left_at(r"C:\Books\One.m4b#0", HOUR, 25 * 60_000, 100);
        assert!(p.is_dirty());
        assert_eq!(p.get(r"c:\books\one.M4B#0"), Some(25 * 60_000));
        // Near the end or the start: forgotten.
        p.left_at(r"C:\Books\One.m4b#0", HOUR, HOUR - 10_000, 101);
        assert_eq!(p.get(r"C:\Books\One.m4b#0"), None);
        p.left_at(r"C:\Books\One.m4b#0", HOUR, 10_000, 102);
        assert_eq!(p.get(r"C:\Books\One.m4b#0"), None);
        // Short tracks never keep one.
        p.left_at(r"C:\M\song.flac#0", 5 * 60_000, 2 * 60_000, 103);
        assert!(p.is_empty());
    }

    #[test]
    fn the_file_round_trips_and_keeps_the_newest() {
        let mut p = Positions::default();
        for i in 0..(MAX_ENTRIES as u64 + 5) {
            p.left_at(&format!("C:\\P\\{i}.mp3#0"), HOUR, 60_000 + i, i as i64);
        }
        assert_eq!(p.len(), MAX_ENTRIES);
        assert_eq!(p.get("C:\\P\\0.mp3#0"), None, "the oldest went first");
        assert_eq!(p.get("C:\\P\\504.mp3#0"), Some(60_504));
        let back = Positions::parse(&p.to_text());
        assert_eq!(back.len(), MAX_ENTRIES);
        assert_eq!(back.get("C:\\P\\504.mp3#0"), Some(60_504));
        assert!(!back.is_dirty());
        // Malformed lines are skipped; a key may hold tabs.
        let odd = Positions::parse("x\t1\tC:\\a#0\n5\t2\n70000\t3\tC:\\b\tc.mp3#0\n");
        assert_eq!(odd.len(), 1);
        assert_eq!(odd.get("C:\\b\tc.mp3#0"), Some(70_000));
    }

    #[test]
    fn saving_writes_only_changes() {
        let dir = std::env::temp_dir().join(format!("lorem-positions-{}", std::process::id()));
        let path = dir.join("positions.tsv");
        let mut p = Positions::default();
        p.left_at("C:\\a.m4b#0", HOUR, 120_000, 1);
        p.save(&path).expect("save");
        assert!(!p.is_dirty());
        assert_eq!(Positions::load(&path).get("C:\\a.m4b#0"), Some(120_000));
        std::fs::remove_file(&path).expect("remove");
        p.save(&path).expect("nothing to write");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(Positions::load(&path).is_empty());
    }
}
