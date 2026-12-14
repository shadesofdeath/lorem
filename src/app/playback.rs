//! Playback state transitions (§6.3): what Play / Pause / Stop / Next / Previous /
//! Random do to the model. The audio engine executes the result; these functions
//! only decide *what* plays.

use super::model::{Model, NowPlaying, Order, PlayStatus};
use crate::playlist::smart_shuffle::{self, Candidate};

/// Small xorshift generator for Random / Shuffle (no external crates).
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform index in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

/// Longest Shuffle history kept for Previous.
const HISTORY_MAX: usize = 500;

/// Starts item `i` of playlist `pl` from the beginning.
pub fn play_item(m: &mut Model, pl: usize, i: usize) -> bool {
    if m.playlists.get(pl).and_then(|p| p.items.get(i)).is_none() {
        return false;
    }
    push_history(m);
    set_now(m, pl, i)
}

/// Remembers the playing item before another one starts.
fn push_history(m: &mut Model) {
    let Some(n) = m.now.as_ref() else {
        return;
    };
    let (Some(pl), Some(i)) = (n.playlist, n.item) else {
        return;
    };
    let e = (pl, i, n.track);
    if m.history.last() != Some(&e) {
        m.history.push(e);
        if m.history.len() > HISTORY_MAX {
            m.history.remove(0);
        }
    }
}

/// The most recent history entry that still exists and is not the playing item.
fn history_back(m: &mut Model) -> Option<(usize, usize)> {
    let cur = playing(m);
    while let Some((pl, i, id)) = m.history.pop() {
        if Some((pl, i)) != cur && m.playlists.get(pl).and_then(|p| p.items.get(i)) == Some(&id) {
            return Some((pl, i));
        }
    }
    None
}

fn set_now(m: &mut Model, pl: usize, i: usize) -> bool {
    let Some(&id) = m.playlists.get(pl).and_then(|p| p.items.get(i)) else {
        return false;
    };
    let Some(info) = m.store.get(id).cloned() else {
        return false;
    };
    m.starts += 1;
    m.now = Some(NowPlaying {
        playlist: Some(pl),
        item: Some(i),
        track: id,
        duration_ms: info.duration_ms,
        info,
        position_ms: 0,
        stream_title: None,
    });
    m.status = PlayStatus::Playing;
    // A queued entry that starts playing leaves the queue (Faz 43: Stop after ›
    // End of queue waits for the last one).
    m.extras.from_queue = m.queue.contains(&(pl, i));
    m.queue.retain(|&(qp, qi)| !(qp == pl && qi == i));
    if m.cursor_follows_playback {
        if let Some(p) = m.playlists.get_mut(pl) {
            p.click(i);
        }
    }
    true
}

/// Startup resume (§8.1): item `i` of playlist `pl` becomes the current track,
/// paused at `position_ms` (clamped to its duration).
pub fn resume_at(m: &mut Model, pl: usize, i: usize, position_ms: u64) -> bool {
    if !set_now(m, pl, i) {
        return false;
    }
    m.status = PlayStatus::Paused;
    if let Some(n) = m.now.as_mut() {
        n.position_ms = match n.duration_ms {
            0 => position_ms,
            d => position_ms.min(d),
        };
    }
    true
}

/// The row Play starts when nothing is paused: the focused row, else the first
/// selected row, else the first row of the active playlist (§6.3).
pub fn start_item(m: &Model) -> Option<(usize, usize)> {
    let p = m.active_playlist()?;
    if p.is_empty() {
        return None;
    }
    let i = p.focus.or_else(|| p.first_selected()).unwrap_or(0);
    Some((m.active, i.min(p.len() - 1)))
}

pub fn play(m: &mut Model) -> bool {
    if m.status == PlayStatus::Paused && m.now.is_some() {
        m.status = PlayStatus::Playing;
        return true;
    }
    match start_item(m) {
        Some((pl, i)) => play_item(m, pl, i),
        None => false,
    }
}

/// Pause toggles playing ⇄ paused (§6.3).
pub fn pause(m: &mut Model) -> bool {
    match m.status {
        PlayStatus::Playing => {
            m.status = PlayStatus::Paused;
            true
        }
        PlayStatus::Paused => {
            m.status = PlayStatus::Playing;
            true
        }
        PlayStatus::Stopped => false,
    }
}

pub fn play_pause(m: &mut Model) -> bool {
    match m.status {
        PlayStatus::Stopped => play(m),
        _ => pause(m),
    }
}

pub fn stop(m: &mut Model) -> bool {
    if m.status == PlayStatus::Stopped && m.now.is_none() {
        return false;
    }
    m.status = PlayStatus::Stopped;
    m.now = None;
    true
}

/// Playlist and item the transport buttons work relative to.
fn current(m: &Model) -> Option<(usize, usize)> {
    match &m.now {
        Some(NowPlaying {
            playlist: Some(pl),
            item: Some(i),
            ..
        }) => Some((*pl, *i)),
        _ => start_item(m),
    }
}

/// Next item for the Next button (queue first, then the order mode).
pub fn next_target(m: &Model, rng: &mut Rng) -> Option<(usize, usize)> {
    if let Some(&q) = m.queue.first() {
        return Some(q);
    }
    let (pl, i) = current(m)?;
    let n = m.playlists.get(pl)?.len();
    if n == 0 {
        return None;
    }
    if m.now.is_none() {
        return Some((pl, i));
    }
    match m.order {
        Order::Shuffle => Some((pl, random_other(n, i, rng))),
        Order::SmartShuffle => smart_pick(m, pl, i, rng, |_| true).map(|k| (pl, k)),
        Order::RepeatPlaylist => Some((pl, (i + 1) % n)),
        Order::Default | Order::RepeatTrack => (i + 1 < n).then_some((pl, i + 1)),
    }
}

/// Previous item for the Previous button.
pub fn prev_target(m: &Model, rng: &mut Rng) -> Option<(usize, usize)> {
    let (pl, i) = current(m)?;
    let n = m.playlists.get(pl)?.len();
    if n == 0 {
        return None;
    }
    if m.now.is_none() {
        return Some((pl, i));
    }
    let _ = rng;
    match m.order {
        // Shuffle walks back through the history (see `previous`); without history
        // the playing track restarts.
        Order::Shuffle | Order::SmartShuffle => Some((pl, i)),
        Order::RepeatPlaylist => Some((pl, (i + n - 1) % n)),
        Order::Default | Order::RepeatTrack => Some((pl, i.saturating_sub(1))),
    }
}

/// The playing item, if it is still in its playlist.
pub fn playing(m: &Model) -> Option<(usize, usize)> {
    let n = m.now.as_ref()?;
    Some((n.playlist?, n.item?))
}

/// Target of an automatic transition at the end of a track: the queue first, then the
/// order mode (§8.1 — Repeat track repeats only here; Default stops after the last row).
/// Items in `skip` (failed to open) are passed over.
pub fn auto_next_target(
    m: &Model,
    rng: &mut Rng,
    skip: &[(usize, usize)],
) -> Option<(usize, usize)> {
    if let Some(&q) = m.queue.iter().find(|q| !skip.contains(q)) {
        return Some(q);
    }
    let (pl, i) = playing(m)?;
    let n = m.playlists.get(pl)?.len();
    if n == 0 {
        return None;
    }
    let ok = |k: usize| !skip.contains(&(pl, k));
    let k = match m.order {
        Order::RepeatTrack if i < n && ok(i) => Some(i),
        Order::Default | Order::RepeatTrack => (i + 1..n).find(|&k| ok(k)),
        Order::RepeatPlaylist => (1..=n).map(|d| (i + d) % n).find(|&k| ok(k)),
        Order::Shuffle => shuffle_pick(n, i, rng, ok),
        Order::SmartShuffle => smart_pick(m, pl, i, rng, ok),
    };
    k.map(|k| (pl, k))
}

/// Smart shuffle (Faz 29): the next row of playlist `pl` after row `cur`, drawn
/// by [`smart_shuffle::pick_next`] — weighted by rating, plays, skips and how
/// recently the track was heard, the artists and albums just played kept apart,
/// rows heard lately (the Previous history) not repeated while others are left.
/// Only rows `ok` accepts; the only row of a one-row list repeats.
fn smart_pick(
    m: &Model,
    pl: usize,
    cur: usize,
    rng: &mut Rng,
    ok: impl Fn(usize) -> bool,
) -> Option<usize> {
    let p = m.playlists.get(pl)?;
    match p.len() {
        0 => return None,
        1 => return ok(0).then_some(0),
        _ => {}
    }
    let cands: Vec<Candidate> = p
        .items
        .iter()
        .enumerate()
        .map(|(k, id)| match m.store.get(*id) {
            Some(t) => Candidate::from_track(k as i64, t, t.skip_count),
            None => Candidate {
                id: k as i64,
                ..Candidate::default()
            },
        })
        .collect();
    let mut recent: Vec<usize> = m
        .history
        .iter()
        .filter(|(hp, i, id)| *hp == pl && p.items.get(*i) == Some(id))
        .map(|(_, i, _)| *i)
        .collect();
    if recent.last() != Some(&cur) {
        recent.push(cur);
    }
    let opts = smart_shuffle::Options {
        now: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        ..smart_shuffle::Options::default()
    };
    smart_shuffle::pick_next(&cands, &recent, &opts, rng.next_u64(), |k| {
        k != cur && ok(k)
    })
}

/// A random row other than `cur` that passes `ok` (the only row of a one-row list
/// repeats).
fn shuffle_pick(n: usize, cur: usize, rng: &mut Rng, ok: impl Fn(usize) -> bool) -> Option<usize> {
    if n == 1 {
        return ok(0).then_some(0);
    }
    let count = (0..n).filter(|&k| k != cur && ok(k)).count();
    if count == 0 {
        return None;
    }
    let pick = rng.below(count);
    (0..n).filter(|&k| k != cur && ok(k)).nth(pick)
}

/// Random: a random row of the active playlist (not the playing one).
pub fn random_target(m: &Model, rng: &mut Rng) -> Option<(usize, usize)> {
    let p = m.active_playlist()?;
    if p.is_empty() {
        return None;
    }
    let cur = m
        .now
        .as_ref()
        .filter(|n| n.playlist == Some(m.active))
        .and_then(|n| n.item)
        .unwrap_or(usize::MAX);
    let i = if cur < p.len() {
        random_other(p.len(), cur, rng)
    } else {
        rng.below(p.len())
    };
    Some((m.active, i))
}

fn random_other(n: usize, cur: usize, rng: &mut Rng) -> usize {
    if n <= 1 {
        return 0;
    }
    let k = rng.below(n - 1);
    if k >= cur {
        k + 1
    } else {
        k
    }
}

pub fn next(m: &mut Model, rng: &mut Rng) -> bool {
    match next_target(m, rng) {
        Some((pl, i)) => play_item(m, pl, i),
        None => stop(m),
    }
}

pub fn previous(m: &mut Model, rng: &mut Rng) -> bool {
    if m.order.is_shuffle() && m.now.is_some() {
        if let Some((pl, i)) = history_back(m) {
            return set_now(m, pl, i);
        }
    }
    match prev_target(m, rng) {
        Some((pl, i)) => play_item(m, pl, i),
        None => false,
    }
}

/// Random: a random row of the active playlist.
pub fn random(m: &mut Model, rng: &mut Rng) -> bool {
    match random_target(m, rng) {
        Some((pl, i)) => play_item(m, pl, i),
        None => false,
    }
}

/// Can the playing item be seeked (not stopped, not a stream, known length)?
pub fn can_seek(m: &Model) -> bool {
    m.status != PlayStatus::Stopped
        && m.now
            .as_ref()
            .is_some_and(|n| n.duration_ms > 0 && !n.info.is_stream())
}

/// Seeks to a fraction of the playing item.
pub fn seek_frac(m: &mut Model, frac: f32) -> bool {
    if !can_seek(m) {
        return false;
    }
    if let Some(n) = m.now.as_mut() {
        n.position_ms = (n.duration_ms as f64 * frac.clamp(0.0, 1.0) as f64) as u64;
    }
    true
}

/// Seeks relative to the current position (Back / Forward 5 s).
pub fn seek_by(m: &mut Model, delta_ms: i64) -> bool {
    if !can_seek(m) {
        return false;
    }
    if let Some(n) = m.now.as_mut() {
        let p = n.position_ms as i64 + delta_ms;
        n.position_ms = p.clamp(0, n.duration_ms as i64) as u64;
    }
    true
}

/// Volume in dB, clamped to −60…0 (−inf = muted).
pub fn set_volume_db(m: &mut Model, db: f32) -> bool {
    let v = if db == f32::NEG_INFINITY {
        db
    } else if db.is_nan() {
        return false;
    } else {
        db.clamp(-60.0, 0.0)
    };
    if v == m.volume_db {
        return false;
    }
    m.volume_db = v;
    true
}

/// `Ctrl+Up/Down`: ±1 dB (from mute, up starts at −60 dB).
pub fn volume_step(m: &mut Model, delta: f32) -> bool {
    let cur = if m.volume_db == f32::NEG_INFINITY {
        if delta < 0.0 {
            return false;
        }
        -61.0
    } else {
        m.volume_db
    };
    set_volume_db(m, ((cur + delta) * 10.0).round() / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo(status: PlayStatus) -> Model {
        Model::demo(status)
    }

    #[test]
    fn play_pause_stop_rules() {
        let mut m = demo(PlayStatus::Stopped);
        assert!(m.now.is_none());
        // Play starts the focused row (Paper Boats, index 2).
        assert!(play(&mut m));
        assert_eq!(m.status, PlayStatus::Playing);
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(2));
        assert!(pause(&mut m));
        assert_eq!(m.status, PlayStatus::Paused);
        // Play resumes when paused.
        assert!(play(&mut m));
        assert_eq!(m.status, PlayStatus::Playing);
        assert_eq!(m.now.as_ref().map(|n| n.position_ms), Some(0));
        assert!(stop(&mut m));
        assert!(m.now.is_none());
        assert!(!pause(&mut m));
        assert!(play_pause(&mut m));
        assert_eq!(m.status, PlayStatus::Playing);
    }

    #[test]
    fn next_previous_and_orders() {
        let mut rng = Rng::new(7);
        let mut m = demo(PlayStatus::Playing);
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(0));
        assert!(next(&mut m, &mut rng));
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(1));
        assert!(previous(&mut m, &mut rng));
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(0));
        // Default order stops after the last row; repeat playlist wraps.
        let last = m.playlists[0].len() - 1;
        play_item(&mut m, 0, last);
        assert!(next(&mut m, &mut rng));
        assert_eq!(m.status, PlayStatus::Stopped);
        play_item(&mut m, 0, last);
        m.order = Order::RepeatPlaylist;
        next(&mut m, &mut rng);
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(0));
        previous(&mut m, &mut rng);
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(last));
        // The queue wins over the order.
        m.queue.push((0, 5));
        next(&mut m, &mut rng);
        assert_eq!(m.now.as_ref().and_then(|n| n.item), Some(5));
        assert!(m.queue.is_empty());
        // Shuffle: Previous walks back through what played.
        m.order = Order::Shuffle;
        let mut played = vec![m.now.as_ref().and_then(|n| n.item)];
        for _ in 0..5 {
            next(&mut m, &mut rng);
            played.push(m.now.as_ref().and_then(|n| n.item));
        }
        for k in (0..5).rev() {
            assert!(previous(&mut m, &mut rng));
            assert_eq!(m.now.as_ref().and_then(|n| n.item), played[k]);
        }
        // Without history, Previous restarts the playing row.
        m.history.clear();
        let before = m.now.as_ref().and_then(|n| n.item);
        assert!(previous(&mut m, &mut rng));
        assert_eq!(m.now.as_ref().and_then(|n| n.item), before);
        // Shuffle / Random never repeat the current row.
        for _ in 0..50 {
            let before = m.now.as_ref().and_then(|n| n.item);
            next(&mut m, &mut rng);
            assert_ne!(m.now.as_ref().and_then(|n| n.item), before);
            let before = m.now.as_ref().and_then(|n| n.item);
            random(&mut m, &mut rng);
            assert_ne!(m.now.as_ref().and_then(|n| n.item), before);
        }
    }

    /// Faz 29: Smart shuffle never repeats the playing row, keeps one artist's
    /// tracks apart, passes over failed rows and walks back like Shuffle.
    #[test]
    fn smart_shuffle_spaces_artists_and_walks_back() {
        let mut rng = Rng::new(11);
        let mut m = demo(PlayStatus::Playing);
        let ids = m.playlists[0].items.clone();
        for (k, id) in ids.iter().enumerate() {
            let mut t = crate::library::track::TrackInfo::clone(m.store.get(*id).expect("track"));
            t.artist = format!("Artist {}", k % 4);
            t.album_artist.clear();
            t.album = format!("Album {}", k % 8);
            m.store.upsert(t);
        }
        assert_eq!(Order::parse("smart_shuffle"), Some(Order::SmartShuffle));
        assert!(Order::SmartShuffle.is_shuffle());
        m.order = Order::SmartShuffle;
        let artist = |m: &Model| {
            m.now
                .as_ref()
                .map(|n| n.info.artist.clone())
                .unwrap_or_default()
        };
        let mut played = vec![m.now.as_ref().and_then(|n| n.item)];
        let mut last = artist(&m);
        for _ in 0..30 {
            let before = m.now.as_ref().and_then(|n| n.item);
            assert!(next(&mut m, &mut rng));
            assert_ne!(m.now.as_ref().and_then(|n| n.item), before);
            let now = artist(&m);
            assert_ne!(now, last, "one artist twice in a row");
            last = now;
            played.push(m.now.as_ref().and_then(|n| n.item));
        }
        for k in (25..30).rev() {
            assert!(previous(&mut m, &mut rng));
            assert_eq!(m.now.as_ref().and_then(|n| n.item), played[k]);
        }
        let cur = m.now.as_ref().and_then(|n| n.item).expect("row");
        let n = m.playlists[0].len();
        let failed: Vec<(usize, usize)> = (0..n).filter(|&k| k % 2 == 0).map(|k| (0, k)).collect();
        for _ in 0..20 {
            let t = auto_next_target(&m, &mut rng, &failed);
            assert!(t.is_some_and(|(p, k)| p == 0 && k % 2 == 1 && k != cur));
        }
    }

    #[test]
    fn automatic_transitions_follow_the_order() {
        let mut rng = Rng::new(3);
        let mut m = demo(PlayStatus::Playing);
        let last = m.playlists[0].len() - 1;
        assert_eq!(auto_next_target(&m, &mut rng, &[]), Some((0, 1)));
        // Failed rows are skipped.
        assert_eq!(
            auto_next_target(&m, &mut rng, &[(0, 1), (0, 2)]),
            Some((0, 3))
        );
        m.order = Order::RepeatTrack;
        assert_eq!(auto_next_target(&m, &mut rng, &[]), Some((0, 0)));
        // Next still moves on in Repeat track.
        assert_eq!(next_target(&m, &mut rng), Some((0, 1)));
        play_item(&mut m, 0, last);
        m.order = Order::Default;
        assert_eq!(auto_next_target(&m, &mut rng, &[]), None);
        m.order = Order::RepeatPlaylist;
        assert_eq!(auto_next_target(&m, &mut rng, &[]), Some((0, 0)));
        let all: Vec<(usize, usize)> = (0..=last).map(|k| (0, k)).collect();
        assert_eq!(auto_next_target(&m, &mut rng, &all), None);
        m.queue.push((1, 2));
        assert_eq!(auto_next_target(&m, &mut rng, &[]), Some((1, 2)));
        m.queue.clear();
        m.order = Order::Shuffle;
        for _ in 0..100 {
            let t = auto_next_target(&m, &mut rng, &[(0, 3)]);
            assert!(t.is_some_and(|(p, k)| p == 0 && k != last && k != 3));
        }
    }

    #[test]
    fn seeking_and_volume() {
        let mut m = demo(PlayStatus::Playing);
        assert!(seek_frac(&mut m, 0.5));
        assert_eq!(m.now.as_ref().map(|n| n.position_ms), Some(148_000));
        assert!(seek_by(&mut m, -200_000));
        assert_eq!(m.now.as_ref().map(|n| n.position_ms), Some(0));
        let mut s = demo(PlayStatus::Stopped);
        assert!(!seek_frac(&mut s, 0.5));
        assert!(volume_step(&mut m, 1.0));
        assert!((m.volume_db - -1.9).abs() < 1e-4);
        set_volume_db(&mut m, 0.0);
        assert!(!volume_step(&mut m, 1.0));
        set_volume_db(&mut m, f32::NEG_INFINITY);
        assert!(volume_step(&mut m, 1.0));
        assert!((m.volume_db - -60.0).abs() < 1e-4);
    }
}
