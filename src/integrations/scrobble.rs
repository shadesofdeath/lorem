//! Shared scrobbling rules (README §16 Last.fm / ListenBrainz, §10.5 play
//! statistics), the offline queue payload (`scrobble_queue.payload`) and the
//! listening-time tracker that decides when a play is announced and scrobbled.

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

/// A message for the scrobbling services, sent by the player side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrobbleEvent {
    /// A play started (`track.updateNowPlaying`, ListenBrainz `playing_now`).
    NowPlaying(ScrobbleItem),
    /// A play reached [`should_scrobble`]; `timestamp` is its start time.
    Scrobble(ScrobbleItem),
}

/// Longest position step between two samples that counts as listening; a
/// longer jump is a seek (the same rule as the play statistics, §10.5).
pub const MAX_STEP_MS: u64 = 3_000;

/// The player as seen by one [`PlayTracker::sample`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// The track (its store id).
    pub track: u32,
    /// The play (the player's token): changes whenever playback (re)starts.
    pub serial: u64,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// Playing, not paused.
    pub playing: bool,
}

/// What a sample asks the caller to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tracked {
    /// The play started playing: announce it ("now playing").
    NowPlaying,
    /// The play reached [`should_scrobble`]: scrobble it with its start time.
    Scrobble { started_at: i64 },
}

/// Listening time of the current play. Time counts only while playing, from
/// position steps of at most [`MAX_STEP_MS`], so a seek never adds the span it
/// jumps over and a pause adds nothing. A play is announced at its first playing
/// sample and scrobbled once, when [`should_scrobble`] first holds. Starting the
/// track again (replay, Previous, Repeat track) is a new play.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayTracker {
    play: Option<Play>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Play {
    track: u32,
    serial: u64,
    last_pos: u64,
    listened_ms: u64,
    /// Unix time of the first playing sample (valid once `announced`).
    started_at: i64,
    announced: bool,
    scrobbled: bool,
}

impl PlayTracker {
    /// Nothing plays any more (stopped, or a track that is not scrobbled).
    pub fn reset(&mut self) {
        self.play = None;
    }

    /// Listening time of the current play so far.
    pub fn listened_ms(&self) -> u64 {
        self.play.map_or(0, |p| p.listened_ms)
    }

    /// Feeds the player state; `now_unix` is the wall-clock time of the sample.
    pub fn sample(&mut self, s: Sample, now_unix: i64) -> Option<Tracked> {
        let same = self
            .play
            .is_some_and(|p| p.track == s.track && (p.serial == s.serial || continues(&p, &s)));
        let p = match (&mut self.play, same) {
            (Some(p), true) => p,
            (slot, _) => slot.insert(Play {
                track: s.track,
                serial: s.serial,
                last_pos: s.position_ms,
                listened_ms: 0,
                started_at: 0,
                announced: false,
                scrobbled: false,
            }),
        };
        p.serial = s.serial;
        let step = s.position_ms.saturating_sub(p.last_pos);
        if s.playing && step > 0 && step <= MAX_STEP_MS {
            p.listened_ms += step;
        }
        p.last_pos = s.position_ms;
        if !s.playing {
            return None;
        }
        if !p.announced {
            p.announced = true;
            p.started_at = now_unix;
            return Some(Tracked::NowPlaying);
        }
        if !p.scrobbled && should_scrobble(s.duration_ms, p.listened_ms) {
            p.scrobbled = true;
            return Some(Tracked::Scrobble {
                started_at: p.started_at,
            });
        }
        None
    }
}

/// A new player token for the same track that carries on where the last sample
/// was is still the same play: switching the output device (or losing it)
/// reopens the stream at its position. A restart from the beginning is not.
fn continues(p: &Play, s: &Sample) -> bool {
    s.position_ms > MAX_STEP_MS
        && s.position_ms.saturating_add(MAX_STEP_MS) >= p.last_pos
        && s.position_ms <= p.last_pos.saturating_add(MAX_STEP_MS)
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

    /// Plays `track` (token `serial`) from `from_ms` to `to_ms` in 1 s samples,
    /// starting at unix time `t0` (one second per sample); returns the events.
    fn play(
        tr: &mut PlayTracker,
        track: u32,
        serial: u64,
        duration_ms: u64,
        (from_ms, to_ms): (u64, u64),
        t0: i64,
    ) -> Vec<(u64, Tracked)> {
        let mut out = Vec::new();
        let mut pos = from_ms;
        let mut t = t0;
        loop {
            let s = Sample {
                track,
                serial,
                position_ms: pos,
                duration_ms,
                playing: true,
            };
            if let Some(e) = tr.sample(s, t) {
                out.push((pos, e));
            }
            if pos >= to_ms {
                return out;
            }
            pos = (pos + 1000).min(to_ms);
            t += 1;
        }
    }

    fn scrobbled_at(events: &[(u64, Tracked)]) -> Vec<u64> {
        events
            .iter()
            .filter(|(_, e)| matches!(e, Tracked::Scrobble { .. }))
            .map(|&(pos, _)| pos)
            .collect()
    }

    #[test]
    fn a_play_is_announced_then_scrobbled_once_at_the_threshold() {
        let mut tr = PlayTracker::default();
        let ev = play(&mut tr, 7, 1, 300_000, (0, 300_000), 1_000);
        // Announced at the first playing sample, scrobbled at 50 % with the
        // start time, and only once.
        assert_eq!(ev[0], (0, Tracked::NowPlaying));
        assert_eq!(ev[1], (150_000, Tracked::Scrobble { started_at: 1_000 }));
        assert_eq!(ev.len(), 2);
        assert_eq!(tr.listened_ms(), 300_000);
    }

    #[test]
    fn thresholds_thirty_seconds_half_or_four_minutes() {
        // Shorter than 30 s: never, even when played to the end.
        let mut tr = PlayTracker::default();
        let ev = play(&mut tr, 1, 1, 29_000, (0, 29_000), 0);
        assert_eq!(ev, vec![(0, Tracked::NowPlaying)]);
        // Exactly 30 s: half of it.
        let mut tr = PlayTracker::default();
        assert_eq!(
            scrobbled_at(&play(&mut tr, 1, 1, 30_000, (0, 30_000), 0)),
            [15_000]
        );
        // Long track: 240 s comes before 50 %.
        let mut tr = PlayTracker::default();
        assert_eq!(
            scrobbled_at(&play(&mut tr, 1, 1, 1_200_000, (0, 600_000), 0)),
            [240_000]
        );
        // Unknown duration: announced, never scrobbled.
        let mut tr = PlayTracker::default();
        let ev = play(&mut tr, 1, 1, 0, (0, 600_000), 0);
        assert_eq!(ev, vec![(0, Tracked::NowPlaying)]);
    }

    #[test]
    fn seeking_does_not_add_the_jumped_span() {
        let mut tr = PlayTracker::default();
        // 10 s listened, then a seek to 200 s of a 300 s track.
        let mut ev = play(&mut tr, 3, 1, 300_000, (0, 10_000), 0);
        ev.extend(play(&mut tr, 3, 1, 300_000, (200_000, 300_000), 100));
        // 10 s + 100 s < 150 s: no scrobble.
        assert_eq!(tr.listened_ms(), 110_000);
        assert!(scrobbled_at(&ev).is_empty());
        // Seeking back and listening on reaches the threshold (40 s more).
        let ev = play(&mut tr, 3, 1, 300_000, (0, 60_000), 300);
        assert_eq!(scrobbled_at(&ev), [40_000]);
        // A step just over the limit is a seek too.
        let mut tr = PlayTracker::default();
        play(&mut tr, 4, 1, 300_000, (0, 5_000), 0);
        let s = |pos| Sample {
            track: 4,
            serial: 1,
            position_ms: pos,
            duration_ms: 300_000,
            playing: true,
        };
        tr.sample(s(5_000 + MAX_STEP_MS + 1), 9);
        assert_eq!(tr.listened_ms(), 5_000);
        tr.sample(s(5_000 + 2 * MAX_STEP_MS + 1), 10);
        assert_eq!(tr.listened_ms(), 5_000 + MAX_STEP_MS);
    }

    #[test]
    fn paused_time_does_not_count_and_announcing_waits_for_play() {
        let mut tr = PlayTracker::default();
        let paused = |pos| Sample {
            track: 9,
            serial: 4,
            position_ms: pos,
            duration_ms: 200_000,
            playing: false,
        };
        // Resumed paused at 1:00 (startup resume): nothing yet.
        assert_eq!(tr.sample(paused(60_000), 0), None);
        assert_eq!(tr.sample(paused(61_000), 1), None);
        assert_eq!(tr.listened_ms(), 0);
        // Playback starts: announced now, with this start time.
        let ev = play(&mut tr, 9, 4, 200_000, (61_000, 161_000), 50);
        assert_eq!(ev[0], (61_000, Tracked::NowPlaying));
        assert_eq!(ev[1], (161_000, Tracked::Scrobble { started_at: 50 }));
        // Pausing again sends nothing.
        assert_eq!(tr.sample(paused(170_000), 300), None);
    }

    #[test]
    fn a_replay_is_a_new_play() {
        let mut tr = PlayTracker::default();
        let first = play(&mut tr, 5, 1, 60_000, (0, 60_000), 0);
        assert_eq!(scrobbled_at(&first), [30_000]);
        // The same track again (new token, from the start): announced and
        // scrobbled again with the new start time.
        let again = play(&mut tr, 5, 2, 60_000, (0, 60_000), 100);
        assert_eq!(again[0], (0, Tracked::NowPlaying));
        assert_eq!(again[1], (30_000, Tracked::Scrobble { started_at: 100 }));
        // Another track is a new play too.
        let other = play(&mut tr, 6, 3, 60_000, (0, 1_000), 200);
        assert_eq!(other, vec![(0, Tracked::NowPlaying)]);
        assert_eq!(tr.listened_ms(), 1_000);
        tr.reset();
        assert_eq!(tr.listened_ms(), 0);
    }

    #[test]
    fn a_device_switch_continues_the_play() {
        let mut tr = PlayTracker::default();
        let mut ev = play(&mut tr, 8, 1, 120_000, (0, 40_000), 0);
        // The output device changes: a new token, the same position.
        ev.extend(play(&mut tr, 8, 2, 120_000, (41_000, 120_000), 41));
        assert_eq!(
            ev.iter().filter(|(_, e)| *e == Tracked::NowPlaying).count(),
            1
        );
        assert_eq!(scrobbled_at(&ev), [60_000]);
        assert_eq!(
            ev[1].1,
            Tracked::Scrobble { started_at: 0 },
            "the start time of the play is kept"
        );
        // Restarted near the beginning: a replay, not a continuation.
        let ev = play(&mut tr, 8, 3, 120_000, (0, 2_000), 200);
        assert_eq!(ev[0], (0, Tracked::NowPlaying));
    }
}
