//! Playback extras (Faz 43): the A-B loop, the stop modes beyond "Stop after
//! current", intro scan and keeping the display on while playing.
//!
//! - **A-B loop** (Playback › A-B loop): Set A marks the position, Set B the
//!   end, and the engine repeats A..B in the decoder path ([`Backend::set_loop`])
//!   until Clear A-B loop, another track, Stop or a seek out of the loop.
//! - **Stop after** ▸ current track / current album / end of the queue: one-shot
//!   (like "Stop after current", README §8.1), one at a time; they switch off
//!   once they stopped playback. **Stop on error** is a setting
//!   (`playback.stop_on_error`): a track that cannot be opened stops playback
//!   instead of being skipped.
//! - **Intro scan**: each track plays for `playback.intro_scan_s` seconds, then
//!   the one a track end would pick follows (queue, order, stop modes).
//! - **Keep the display on while playing** (`playback.keep_display_awake`).
//!
//! [`Backend::set_loop`]: crate::audio::engine::Backend::set_loop

use super::model::{Model, PlayStatus};

/// The shortest loop Set B makes (the engine's minimum).
pub const MIN_LOOP_MS: u64 = crate::audio::engine::MIN_LOOP_MS;

/// The A-B loop of one play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AbLoop {
    /// [`Model::starts`] of the play it belongs to: another track (or the same
    /// one again) has none.
    pub play: u64,
    /// A, ms from the start of the track.
    pub a_ms: u64,
    /// B; `None` while only A is set.
    pub b_ms: Option<u64>,
}

/// Faz 43 state of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extras {
    pub ab: Option<AbLoop>,
    /// Stop after › Current album (one-shot, this session).
    pub stop_after_album: bool,
    /// Stop after › End of queue (one-shot, this session).
    pub stop_after_queue: bool,
    /// Stop after › Stop on error (`playback.stop_on_error`).
    pub stop_on_error: bool,
    /// Playback › Intro scan (this session).
    pub intro_scan: bool,
    /// `playback.intro_scan_s` in ms.
    pub intro_scan_ms: u64,
    /// The playing item started from the queue.
    pub from_queue: bool,
}

impl Default for Extras {
    fn default() -> Extras {
        Extras {
            ab: None,
            stop_after_album: false,
            stop_after_queue: false,
            stop_on_error: false,
            intro_scan: false,
            intro_scan_ms: 10_000,
            from_queue: false,
        }
    }
}

/// Why the A-B loop commands are unavailable: no file playing (stopped, a
/// stream) or a DoP track, whose bits the engine cannot cut or mix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbBlocked {
    NoTrack,
    Stream,
    Dop,
}

impl AbBlocked {
    /// The status bar text.
    pub fn text(self) -> &'static str {
        match self {
            AbBlocked::NoTrack => crate::t!("modes.ab_no_track"),
            AbBlocked::Stream => crate::t!("modes.ab_stream"),
            AbBlocked::Dop => crate::t!("modes.ab_dop"),
        }
    }
}

impl Model {
    /// The A-B loop of the playing track (A alone while B is not set yet).
    pub fn ab(&self) -> Option<AbLoop> {
        let l = self.extras.ab?;
        let live =
            l.play == self.starts && self.now.is_some() && self.status != PlayStatus::Stopped;
        live.then_some(l)
    }

    /// The loop the engine repeats: (A, B) once both are set.
    pub fn ab_span(&self) -> Option<(u64, u64)> {
        let l = self.ab()?;
        Some((l.a_ms, l.b_ms?))
    }

    /// Why Set A / Set B cannot be used now, if they cannot.
    pub fn ab_blocked(&self) -> Option<AbBlocked> {
        let n = match &self.now {
            Some(n) if self.status != PlayStatus::Stopped => n,
            _ => return Some(AbBlocked::NoTrack),
        };
        if n.info.is_stream() || n.duration_ms == 0 {
            return Some(AbBlocked::Stream);
        }
        if self.dsd.as_ref().is_some_and(|d| d.dop) {
            return Some(AbBlocked::Dop);
        }
        None
    }
}

/// What Set B did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetB {
    /// The loop is (A, B) now.
    Looping,
    /// B before A: the two points swapped.
    Swapped,
    /// Too close to A (under [`MIN_LOOP_MS`]): nothing changed.
    TooShort,
    /// A is not set: nothing changed.
    NoA,
}

/// Set A at the playing position. A running loop keeps going with the new
/// start while it stays at least [`MIN_LOOP_MS`] before B; otherwise B is
/// dropped and the loop waits for a new B. True when the engine's loop changed.
pub fn set_a(m: &mut Model) -> bool {
    if m.ab_blocked().is_some() {
        return false;
    }
    let Some(pos) = m.now.as_ref().map(|n| n.position_ms) else {
        return false;
    };
    let before = m.ab_span();
    let b_ms = before.map(|(_, b)| b).filter(|&b| pos + MIN_LOOP_MS <= b);
    m.extras.ab = Some(AbLoop {
        play: m.starts,
        a_ms: pos,
        b_ms,
    });
    m.ab_span() != before
}

/// Set B at the playing position: the loop A..B starts (B before A swaps
/// them). A loop also ends intro scan, which would leave the track.
pub fn set_b(m: &mut Model) -> SetB {
    if m.ab_blocked().is_some() {
        return SetB::NoA;
    }
    let (Some(l), Some(pos)) = (m.ab(), m.now.as_ref().map(|n| n.position_ms)) else {
        return SetB::NoA;
    };
    let (a_ms, b_ms, done) = if pos >= l.a_ms + MIN_LOOP_MS {
        (l.a_ms, pos, SetB::Looping)
    } else if pos + MIN_LOOP_MS <= l.a_ms {
        (pos, l.a_ms, SetB::Swapped)
    } else {
        return SetB::TooShort;
    };
    m.extras.ab = Some(AbLoop {
        play: m.starts,
        a_ms,
        b_ms: Some(b_ms),
    });
    m.extras.intro_scan = false;
    done
}

/// Clear A-B loop; true when there was a loop (or an A) to clear.
pub fn clear_ab(m: &mut Model) -> bool {
    let had = m.ab().is_some();
    m.extras.ab = None;
    had
}

/// A seek to `pos_ms`: out of the running loop (before A, at B or after it)
/// the loop ends; inside it keeps going. True when it ended. A lone A stays.
pub fn seek_out_of_loop(m: &mut Model, pos_ms: u64) -> bool {
    match m.ab_span() {
        Some((a, b)) if pos_ms < a || pos_ms >= b => {
            m.extras.ab = None;
            true
        }
        _ => false,
    }
}

/// Which one-shot stop mode is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopMode {
    Track,
    Album,
    Queue,
}

/// Switches one of the Stop after modes on or off; switching one on switches
/// the other two off.
pub fn toggle_stop(m: &mut Model, mode: StopMode) {
    let on = !match mode {
        StopMode::Track => m.stop_after_current,
        StopMode::Album => m.extras.stop_after_album,
        StopMode::Queue => m.extras.stop_after_queue,
    };
    if on {
        m.stop_after_current = false;
        m.extras.stop_after_album = false;
        m.extras.stop_after_queue = false;
    }
    match mode {
        StopMode::Track => m.stop_after_current = on,
        StopMode::Album => m.extras.stop_after_album = on,
        StopMode::Queue => m.extras.stop_after_queue = on,
    }
}

/// Stop after › End of queue makes sense: something is queued, or the playing
/// item came from the queue (or the mode is on and can be switched off).
pub fn queue_stop_available(m: &Model) -> bool {
    let playing_queued = m.extras.from_queue && m.status != PlayStatus::Stopped;
    m.extras.stop_after_queue || !m.queue.is_empty() || playing_queued
}

/// The album and queue modes stop playback after the playing track instead of
/// letting `next` (playlist, item) follow it: the next track is from another
/// album (album and album artist; untagged albums never match), or the queue
/// ran out with the track it played last.
pub fn stops_before(m: &Model, next: (usize, usize)) -> bool {
    let e = &m.extras;
    if e.stop_after_queue && e.from_queue && m.queue.is_empty() {
        return true;
    }
    if e.stop_after_album {
        let next_info = m
            .playlists
            .get(next.0)
            .and_then(|p| p.items.get(next.1))
            .and_then(|id| m.store.get(*id));
        return match (m.now.as_ref(), next_info) {
            (Some(n), Some(t)) => !super::player::same_album(&n.info, t),
            _ => true,
        };
    }
    false
}

/// A track end that stopped playback: the one-shot album and queue modes
/// switch off (true when one was on).
pub fn stopped_at_track_end(m: &mut Model) -> bool {
    let was = m.extras.stop_after_album || m.extras.stop_after_queue;
    m.extras.stop_after_album = false;
    m.extras.stop_after_queue = false;
    was
}

/// Intro scan: the playing file has played its intro and the next track
/// should start (tracks shorter than the intro end by themselves; streams
/// play on).
pub fn intro_over(m: &Model) -> bool {
    if !m.extras.intro_scan || m.status != PlayStatus::Playing {
        return false;
    }
    m.now
        .as_ref()
        .is_some_and(|n| !n.info.is_stream() && n.position_ms >= m.extras.intro_scan_ms)
}

/// Turns intro scan on or off; on, it ends an A-B loop (which would keep the
/// track). Returns the new state.
pub fn toggle_intro_scan(m: &mut Model) -> bool {
    m.extras.intro_scan = !m.extras.intro_scan;
    if m.extras.intro_scan {
        m.extras.ab = None;
    }
    m.extras.intro_scan
}

/// The status bar's mode marks while playing or paused: `A-B` for a running
/// loop, `Intro scan`.
pub fn status_marks(m: &Model) -> Vec<&'static str> {
    let mut marks = Vec::new();
    if m.ab_span().is_some() {
        marks.push(crate::t!("modes.status_ab"));
    }
    if m.extras.intro_scan {
        marks.push(crate::t!("modes.status_intro"));
    }
    marks
}

/// Seekbar marks of the A-B loop: A and B (B `None` while only A is set) as
/// fractions of the track.
pub fn ab_fracs(m: &Model) -> Option<(f32, Option<f32>)> {
    let l = m.ab()?;
    let d = m.now.as_ref()?.duration_ms;
    if d == 0 {
        return None;
    }
    let f = |ms: u64| (ms as f64 / d as f64).clamp(0.0, 1.0) as f32;
    Some((f(l.a_ms), l.b_ms.map(f)))
}

/// Whatever asks Windows to keep the display on: [`SystemDisplay`] in the
/// app, a fake in tests. `set` returns false when the request was refused.
pub trait DisplayRequest {
    fn set(&mut self, on: bool) -> bool;
}

/// The real request (`SetThreadExecutionState` on the calling thread).
pub struct SystemDisplay;

impl DisplayRequest for SystemDisplay {
    fn set(&mut self, on: bool) -> bool {
        crate::sys::power::keep_display_on(on)
    }
}

/// No request at all (the silent demo fixture).
pub struct NoDisplay;

impl DisplayRequest for NoDisplay {
    fn set(&mut self, _on: bool) -> bool {
        true
    }
}

impl DisplayRequest for Box<dyn DisplayRequest> {
    fn set(&mut self, on: bool) -> bool {
        (**self).set(on)
    }
}

/// Keep the display on while playing: holds the request while it is wanted
/// and gives it back otherwise (pause, stop, setting off, exit); Windows is
/// asked only when that changes (a refused request is asked again at the next
/// [`KeepAwake::sync`]).
pub struct KeepAwake<R: DisplayRequest> {
    req: R,
    on: bool,
}

impl<R: DisplayRequest> KeepAwake<R> {
    pub fn new(req: R) -> KeepAwake<R> {
        KeepAwake { req, on: false }
    }

    pub fn sync(&mut self, want: bool) {
        if want == self.on {
            return;
        }
        if self.req.set(want) || !want {
            self.on = want;
        }
    }

    /// The request is held.
    pub fn is_on(&self) -> bool {
        self.on
    }
}

impl<R: DisplayRequest> Drop for KeepAwake<R> {
    /// Gives a held request back.
    fn drop(&mut self) {
        self.sync(false);
    }
}

/// The display should stay on: the setting is on and playback plays.
pub fn wants_display(setting: bool, m: &Model) -> bool {
    setting && m.status == PlayStatus::Playing && m.now.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::playback;

    fn playing_at(ms: u64) -> Model {
        let mut m = Model::demo(PlayStatus::Playing);
        if let Some(n) = m.now.as_mut() {
            n.position_ms = ms;
        }
        m
    }

    fn at(m: &mut Model, ms: u64) {
        if let Some(n) = m.now.as_mut() {
            n.position_ms = ms;
        }
    }

    #[test]
    fn set_a_then_b_makes_the_loop() {
        let mut m = playing_at(10_000);
        assert!(!set_a(&mut m), "A alone: no engine loop yet");
        assert_eq!(m.ab().map(|l| (l.a_ms, l.b_ms)), Some((10_000, None)));
        assert_eq!(m.ab_span(), None);
        at(&mut m, 25_000);
        assert_eq!(set_b(&mut m), SetB::Looping);
        assert_eq!(m.ab_span(), Some((10_000, 25_000)));
        // Set A inside the loop moves its start and keeps B.
        at(&mut m, 12_000);
        assert!(set_a(&mut m));
        assert_eq!(m.ab_span(), Some((12_000, 25_000)));
        // Set A at (or too close to) B starts over: B is dropped.
        at(&mut m, 24_950);
        assert!(set_a(&mut m));
        assert_eq!(m.ab().map(|l| (l.a_ms, l.b_ms)), Some((24_950, None)));
    }

    #[test]
    fn set_b_before_a_swaps_and_too_short_is_refused() {
        let mut m = playing_at(30_000);
        assert_eq!(set_b(&mut m), SetB::NoA);
        set_a(&mut m);
        at(&mut m, 30_050);
        assert_eq!(set_b(&mut m), SetB::TooShort);
        assert_eq!(m.ab_span(), None);
        at(&mut m, 20_000);
        assert_eq!(set_b(&mut m), SetB::Swapped);
        assert_eq!(m.ab_span(), Some((20_000, 30_000)));
    }

    #[test]
    fn the_loop_belongs_to_one_play() {
        let mut m = playing_at(1_000);
        set_a(&mut m);
        at(&mut m, 5_000);
        set_b(&mut m);
        assert!(m.ab_span().is_some());
        // Another track (or the same one again) starts: no loop.
        assert!(playback::play_item(&mut m, 0, 2));
        assert_eq!(m.ab(), None);
        assert!(m.extras.ab.is_some(), "kept, but no longer live");
        // Stopped: none either.
        let mut m = playing_at(1_000);
        set_a(&mut m);
        at(&mut m, 5_000);
        set_b(&mut m);
        playback::stop(&mut m);
        assert_eq!(m.ab(), None);
        assert!(!clear_ab(&mut m));
    }

    #[test]
    fn seeking_out_of_the_loop_ends_it() {
        let mut m = playing_at(10_000);
        set_a(&mut m);
        at(&mut m, 20_000);
        set_b(&mut m);
        assert!(!seek_out_of_loop(&mut m, 15_000), "inside");
        assert!(!seek_out_of_loop(&mut m, 10_000), "at A");
        assert!(seek_out_of_loop(&mut m, 20_000), "at B");
        assert_eq!(m.ab(), None);
        let mut m = playing_at(10_000);
        set_a(&mut m);
        at(&mut m, 20_000);
        set_b(&mut m);
        assert!(seek_out_of_loop(&mut m, 9_999), "before A");
        // A lone A stays whatever the seek.
        let mut m = playing_at(10_000);
        set_a(&mut m);
        assert!(!seek_out_of_loop(&mut m, 1_000));
        assert!(m.ab().is_some());
        assert!(clear_ab(&mut m));
        assert_eq!(m.ab(), None);
    }

    #[test]
    fn streams_dop_and_stopped_block_the_loop() {
        let m = Model::demo(PlayStatus::Stopped);
        assert_eq!(m.ab_blocked(), Some(AbBlocked::NoTrack));
        let mut m = playing_at(1_000);
        assert_eq!(m.ab_blocked(), None);
        m.dsd = Some(crate::audio::dop::DsdPath {
            token: 1,
            dsd_rate: 2_822_400,
            channels: 2,
            dop: true,
            rate: 176_400,
            fallback: None,
        });
        assert_eq!(m.ab_blocked(), Some(AbBlocked::Dop));
        assert!(!set_a(&mut m));
        assert_eq!(m.ab(), None);
        if let Some(d) = m.dsd.as_mut() {
            d.dop = false;
        }
        assert_eq!(m.ab_blocked(), None, "DSD converted to PCM loops");
        if let Some(n) = m.now.as_mut() {
            n.duration_ms = 0;
        }
        assert_eq!(m.ab_blocked(), Some(AbBlocked::Stream));
    }

    #[test]
    fn stop_modes_are_one_at_a_time() {
        let mut m = playing_at(0);
        toggle_stop(&mut m, StopMode::Album);
        assert!(m.extras.stop_after_album);
        toggle_stop(&mut m, StopMode::Queue);
        assert!(m.extras.stop_after_queue && !m.extras.stop_after_album);
        toggle_stop(&mut m, StopMode::Track);
        assert!(m.stop_after_current && !m.extras.stop_after_queue);
        toggle_stop(&mut m, StopMode::Track);
        assert!(!m.stop_after_current);
        m.extras.stop_after_album = true;
        assert!(stopped_at_track_end(&mut m));
        assert!(!m.extras.stop_after_album);
        assert!(!stopped_at_track_end(&mut m));
    }

    #[test]
    fn album_mode_stops_where_the_album_changes() {
        let mut m = playing_at(0);
        let (pl, i) = playback::playing(&m).expect("playing");
        let now = m.now.as_ref().map(|n| n.info.clone()).expect("now");
        let p = &m.playlists[pl];
        let same = (0..p.items.len())
            .find(|&k| {
                k != i
                    && m.store
                        .get(p.items[k])
                        .is_some_and(|t| super::super::player::same_album(&now, t))
            })
            .expect("a track of the same album");
        let other = (0..p.items.len())
            .find(|&k| {
                m.store
                    .get(p.items[k])
                    .is_some_and(|t| !super::super::player::same_album(&now, t))
            })
            .expect("a track of another album");
        assert!(!stops_before(&m, (pl, same)), "mode off");
        assert!(!stops_before(&m, (pl, other)), "mode off");
        m.extras.stop_after_album = true;
        assert!(!stops_before(&m, (pl, same)));
        assert!(stops_before(&m, (pl, other)));
    }

    #[test]
    fn queue_mode_stops_when_the_queue_ran_out() {
        let mut m = Model::demo(PlayStatus::Stopped);
        assert!(!queue_stop_available(&m));
        m.queue = vec![(0, 5), (0, 2)];
        assert!(queue_stop_available(&m));
        m.extras.stop_after_queue = true;
        assert!(playback::play_item(&mut m, 0, 5));
        assert!(m.extras.from_queue);
        // One queued entry left: it follows.
        assert!(!stops_before(&m, (0, 2)));
        assert!(playback::play_item(&mut m, 0, 2));
        assert!(m.extras.from_queue && m.queue.is_empty());
        assert!(stops_before(&m, (0, 3)), "the queue ran out");
        assert!(queue_stop_available(&m));
        // A track that did not come from the queue: nothing to wait for.
        assert!(playback::play_item(&mut m, 0, 3));
        assert!(!m.extras.from_queue);
        assert!(!stops_before(&m, (0, 4)));
        m.extras.stop_after_queue = false;
        assert!(!queue_stop_available(&m));
    }

    #[test]
    fn intro_scan_waits_for_its_length() {
        let mut m = playing_at(9_999);
        assert!(!intro_over(&m), "off");
        assert!(toggle_intro_scan(&mut m));
        assert!(!intro_over(&m));
        at(&mut m, 10_000);
        assert!(intro_over(&m));
        m.status = PlayStatus::Paused;
        assert!(!intro_over(&m), "paused");
        m.status = PlayStatus::Playing;
        m.extras.intro_scan_ms = 30_000;
        assert!(!intro_over(&m));
        // A loop and intro scan exclude each other.
        set_a(&mut m);
        at(&mut m, 20_000);
        set_b(&mut m);
        assert!(!m.extras.intro_scan, "Set B ends intro scan");
        assert!(toggle_intro_scan(&mut m));
        assert_eq!(m.ab(), None, "intro scan ends the loop");
        assert!(!toggle_intro_scan(&mut m));
    }

    #[test]
    fn status_marks_and_seekbar_fractions() {
        let mut m = playing_at(74_000);
        assert!(status_marks(&m).is_empty());
        assert_eq!(ab_fracs(&m), None);
        let d = m.now.as_ref().map(|n| n.duration_ms).expect("now");
        set_a(&mut m);
        let (a, b) = ab_fracs(&m).expect("A");
        assert!((a - 74_000.0 / d as f32).abs() < 1e-6 && b.is_none());
        assert!(status_marks(&m).is_empty(), "A alone is no loop yet");
        at(&mut m, 148_000);
        set_b(&mut m);
        assert_eq!(status_marks(&m), vec!["A-B"]);
        m.extras.intro_scan = true;
        assert_eq!(status_marks(&m), vec!["A-B", "Intro scan"]);
    }

    struct Fake {
        calls: Vec<bool>,
        refuse: bool,
    }

    impl DisplayRequest for &mut Fake {
        fn set(&mut self, on: bool) -> bool {
            self.calls.push(on);
            !self.refuse
        }
    }

    #[test]
    fn keep_awake_asks_only_on_changes() {
        let mut fake = Fake {
            calls: Vec::new(),
            refuse: false,
        };
        {
            let mut k = KeepAwake::new(&mut fake);
            let mut m = Model::demo(PlayStatus::Playing);
            k.sync(wants_display(false, &m));
            assert!(!k.is_on());
            k.sync(wants_display(true, &m));
            k.sync(wants_display(true, &m));
            assert!(k.is_on());
            m.status = PlayStatus::Paused;
            k.sync(wants_display(true, &m));
            m.status = PlayStatus::Playing;
            k.sync(wants_display(true, &m));
            playback::stop(&mut m);
            k.sync(wants_display(true, &m));
            assert!(!k.is_on());
            // Exit.
            k.sync(false);
        }
        assert_eq!(fake.calls, vec![true, false, true, false]);
        // A refused request is asked again next time; giving it back always
        // counts as done.
        fake.refuse = true;
        fake.calls.clear();
        {
            let mut k = KeepAwake::new(&mut fake);
            k.sync(true);
            assert!(!k.is_on());
            k.sync(true);
            k.sync(false);
        }
        assert_eq!(fake.calls, vec![true, true]);
    }
}
