//! Shared scrobbling rules (README §16 Last.fm / ListenBrainz, §10.5 play
//! statistics) and the offline queue payload (`scrobble_queue.payload`).

use serde::{Deserialize, Serialize};

/// Shortest track that may be scrobbled (README §16: ≥ 30 s).
pub const MIN_TRACK_MS: u64 = 30_000;
/// Playing this long always counts, whatever the track length (4 minutes).
pub const ALWAYS_COUNTS_MS: u64 = 240_000;
/// First retry delay of the offline queue.
pub const RETRY_BASE_S: u64 = 30;
/// Longest retry delay of the offline queue (6 h).
pub const RETRY_MAX_S: u64 = 6 * 60 * 60;

/// Last.fm / ListenBrainz rule (README §16): the track is at least 30 s long
/// and at least half of it, or 240 s, has been played.
pub fn should_scrobble(duration_ms: u64, played_ms: u64) -> bool {
    duration_ms >= MIN_TRACK_MS && counts_as_play(duration_ms, played_ms)
}

/// Play-count rule (README §10.5): 50 % or 240 s played, whichever comes
/// first. With an unknown duration (0) only the 240 s threshold applies.
pub fn counts_as_play(duration_ms: u64, played_ms: u64) -> bool {
    if played_ms == 0 {
        return false;
    }
    played_ms >= ALWAYS_COUNTS_MS || (duration_ms > 0 && played_ms.saturating_mul(2) >= duration_ms)
}

/// A finished (or now-playing) track as queued for a scrobbling service;
/// serialised as JSON into `scrobble_queue.payload`. Missing fields read as
/// defaults so older payloads stay readable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrobbleItem {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: Option<u32>,
    pub duration_s: u32,
    /// Unix time (seconds) at which playback started.
    pub timestamp: i64,
}

impl ScrobbleItem {
    /// JSON for the `scrobble_queue.payload` column.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads a `scrobble_queue.payload` value.
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

/// Delay before retrying a queued scrobble after `attempts` failed attempts:
/// 30 s, 60 s, 120 s, … doubling, capped at 6 h (0 attempts also gives 30 s).
pub fn retry_delay_s(attempts: u32) -> u64 {
    let doublings = attempts.saturating_sub(1);
    let factor = 1u64.checked_shl(doublings).unwrap_or(u64::MAX);
    RETRY_BASE_S.saturating_mul(factor).min(RETRY_MAX_S)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrobble_rule() {
        // Too short, however much was played.
        assert!(!should_scrobble(29_999, 29_999));
        // 30 s track: half is enough.
        assert!(should_scrobble(30_000, 15_000));
        assert!(!should_scrobble(30_000, 14_999));
        // Long track: 240 s is enough even below 50 %.
        assert!(should_scrobble(600_000, 240_000));
        assert!(!should_scrobble(600_000, 239_999));
        // Medium track: 50 % comes first.
        assert!(should_scrobble(296_000, 148_000));
        assert!(!should_scrobble(296_000, 147_999));
        // Unknown duration never scrobbles.
        assert!(!should_scrobble(0, 500_000));
        assert!(!should_scrobble(200_000, 0));
    }

    #[test]
    fn play_count_rule() {
        assert!(counts_as_play(10_000, 5_000));
        assert!(!counts_as_play(10_000, 4_999));
        assert!(counts_as_play(1_000_000, 240_000));
        assert!(!counts_as_play(1_000_000, 239_999));
        assert!(counts_as_play(0, 240_000));
        assert!(!counts_as_play(0, 239_999));
        assert!(!counts_as_play(0, 0));
        assert!(!counts_as_play(10_000, 0));
        assert!(counts_as_play(u64::MAX, u64::MAX / 2 + 1));
    }

    #[test]
    fn item_json_roundtrip() {
        let item = ScrobbleItem {
            artist: "Northern Static".into(),
            title: "Harbour Lights".into(),
            album: "Low Tide Radio".into(),
            album_artist: "Northern Static".into(),
            track_no: Some(1),
            duration_s: 296,
            timestamp: 1_765_000_000,
        };
        let json = item.to_json();
        assert_eq!(
            json,
            r#"{"artist":"Northern Static","title":"Harbour Lights","album":"Low Tide Radio","album_artist":"Northern Static","track_no":1,"duration_s":296,"timestamp":1765000000}"#
        );
        assert_eq!(ScrobbleItem::from_json(&json).unwrap(), item);
        let partial =
            ScrobbleItem::from_json(r#"{"artist":"A","title":"T","timestamp":5}"#).unwrap();
        assert_eq!(partial.track_no, None);
        assert_eq!(partial.album, "");
        assert_eq!(partial.timestamp, 5);
        assert!(ScrobbleItem::from_json("not json").is_err());
    }

    #[test]
    fn retry_delays_grow_exponentially_and_cap() {
        assert_eq!(retry_delay_s(0), 30);
        assert_eq!(retry_delay_s(1), 30);
        assert_eq!(retry_delay_s(2), 60);
        assert_eq!(retry_delay_s(3), 120);
        assert_eq!(retry_delay_s(10), 15_360);
        assert_eq!(retry_delay_s(11), RETRY_MAX_S);
        assert_eq!(retry_delay_s(64), RETRY_MAX_S);
        assert_eq!(retry_delay_s(u32::MAX), RETRY_MAX_S);
        let delays: Vec<u64> = (0..20).map(retry_delay_s).collect();
        assert!(delays.windows(2).all(|w| w[0] <= w[1]));
    }
}
