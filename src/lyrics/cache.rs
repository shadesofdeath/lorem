//! Lyrics cache entries and keys (README §10.1 `lyrics_cache` / `lyrics_offsets`,
//! §13.2 negative cache).
//!
//! Only LRCLIB answers are cached: a found record stays until the cache is
//! cleared (Preferences › Lyrics), "not found" expires after seven days.
//! Embedded and local lyrics are read again every time, so edits to tags and
//! files show up at once.

use super::lrclib::{LrclibRecord, NEGATIVE_CACHE_S};
use crate::library::db::Db;
use crate::util::text::fold;

/// `source` stored for LRCLIB answers.
pub const SOURCE_LRCLIB: &str = "LRCLIB";

/// Separates the parts of a [`key`] (cannot occur in tags typed by people).
const KEY_SEPARATOR: char = '\u{1f}';

/// Key of a track in `lyrics_cache` and `lyrics_offsets`: artist, title,
/// album and duration in whole seconds. Text parts are case folded
/// ([`fold`]: Unicode lowercase, Turkish `I İ ı i` all `i`), trimmed and their
/// inner whitespace runs collapsed to one space, so retagging that only changes
/// case or spacing keeps the cached lyrics and the offset.
pub fn key(artist: &str, title: &str, album: &str, duration_s: u32) -> String {
    let mut out = String::with_capacity(artist.len() + title.len() + album.len() + 16);
    for part in [artist, title, album] {
        push_normalized(&mut out, part);
        out.push(KEY_SEPARATOR);
    }
    out.push_str(&duration_s.to_string());
    out
}

fn push_normalized(out: &mut String, s: &str) {
    for (i, word) in fold(s).split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
}

/// One `lyrics_cache` row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CachedLyrics {
    /// Who answered: [`SOURCE_LRCLIB`].
    pub source: String,
    /// LRC text, when the answer had synced lyrics.
    pub synced: Option<String>,
    /// Plain text, when the answer had it.
    pub plain: Option<String>,
    pub instrumental: bool,
    /// Negative entry (expires, see [`CachedLyrics::is_expired`]).
    pub not_found: bool,
    /// Unix seconds.
    pub fetched_at: i64,
}

impl CachedLyrics {
    /// A negative entry: LRCLIB has nothing for the track.
    pub fn not_found(now_unix: i64) -> Self {
        Self {
            source: SOURCE_LRCLIB.to_string(),
            not_found: true,
            fetched_at: now_unix,
            ..Self::default()
        }
    }

    /// The entry for an LRCLIB record; a record without lyrics that is not
    /// instrumental becomes a negative entry.
    pub fn from_record(record: &LrclibRecord, now_unix: i64) -> Self {
        let text = |s: &Option<String>| s.clone().filter(|t| !t.trim().is_empty());
        let synced = text(&record.synced_lyrics);
        let plain = text(&record.plain_lyrics);
        let not_found = !record.instrumental && synced.is_none() && plain.is_none();
        Self {
            source: SOURCE_LRCLIB.to_string(),
            synced,
            plain,
            instrumental: record.instrumental,
            not_found,
            fetched_at: now_unix,
        }
    }

    /// Whether the entry must be ignored at `now_unix`: a negative entry older
    /// than seven days (README §13.2) or dated in the future (clock changed).
    /// Positive entries never expire.
    pub fn is_expired(&self, now_unix: i64) -> bool {
        self.not_found && !(0..NEGATIVE_CACHE_S).contains(&now_unix.saturating_sub(self.fetched_at))
    }
}

/// Storage used by [`super::resolve::resolve`]; implemented by [`Db`] (and by
/// test doubles).
pub trait LyricsCache {
    /// The entry for `key`, expired or not.
    fn get(&self, key: &str) -> Result<Option<CachedLyrics>, String>;
    /// Stores (replaces) the entry for `key`.
    fn put(&self, key: &str, entry: &CachedLyrics) -> Result<(), String>;
}

impl LyricsCache for Db {
    fn get(&self, key: &str) -> Result<Option<CachedLyrics>, String> {
        self.lyrics_cached(key)
    }

    fn put(&self, key: &str, entry: &CachedLyrics) -> Result<(), String> {
        self.put_lyrics(key, entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;

    #[test]
    fn keys_are_normalised() {
        let k = key("Barış  Işık", " Harbour   Lights ", "Low Tide Radio", 296);
        assert_eq!(
            k,
            "bariş işik\u{1f}harbour lights\u{1f}low tide radio\u{1f}296"
        );
        assert_eq!(
            k,
            key("BARIŞ IŞIK", "harbour lights", "LOW TIDE\tRADIO", 296)
        );
        assert_ne!(
            k,
            key("Barış Işık", "Harbour Lights", "Low Tide Radio", 297)
        );
        assert_ne!(key("a b", "c", "", 1), key("a", "b c", "", 1));
        assert_eq!(key("", "", "", 0), "\u{1f}\u{1f}\u{1f}0");
    }

    #[test]
    fn negative_entries_expire_after_seven_days() {
        let now = 1_800_000_000;
        let neg = CachedLyrics::not_found(now);
        assert!(neg.not_found);
        assert_eq!(neg.source, "LRCLIB");
        assert!(!neg.is_expired(now));
        assert!(!neg.is_expired(now + 7 * DAY - 1));
        assert!(neg.is_expired(now + 7 * DAY));
        assert!(neg.is_expired(now - 60), "dated in the future");
        let pos = CachedLyrics {
            plain: Some("x".into()),
            fetched_at: now,
            ..CachedLyrics::default()
        };
        assert!(!pos.is_expired(now + 365 * DAY));
        assert!(!pos.is_expired(i64::MIN));
    }

    #[test]
    fn entries_from_records() {
        let record = LrclibRecord {
            synced_lyrics: Some("[00:01.00]a".into()),
            plain_lyrics: Some("a".into()),
            ..LrclibRecord::default()
        };
        let e = CachedLyrics::from_record(&record, 5);
        assert_eq!(e.synced.as_deref(), Some("[00:01.00]a"));
        assert_eq!(e.plain.as_deref(), Some("a"));
        assert!(!e.not_found && !e.instrumental);
        assert_eq!(e.fetched_at, 5);
        let empty = CachedLyrics::from_record(&LrclibRecord::default(), 5);
        assert!(empty.not_found);
        let inst = CachedLyrics::from_record(
            &LrclibRecord {
                instrumental: true,
                plain_lyrics: Some(" ".into()),
                ..LrclibRecord::default()
            },
            5,
        );
        assert!(inst.instrumental && !inst.not_found && inst.plain.is_none());
    }
}
