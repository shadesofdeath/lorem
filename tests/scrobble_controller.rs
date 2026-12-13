//! Phase 14, controller side of scrobbling (§16): the playing track is
//! announced when it starts and scrobbled once when the rule holds (≥ 30 s
//! track, half of it or 240 s listened); seeks and pauses add no listening
//! time and playing the track again is a new play. A fake backend stands in
//! for the audio engine (no sound).

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, TIMER_POSITION};
use lorem::app::model::{Model, PlayStatus};
use lorem::app::player::Player;
use lorem::audio::engine::{Backend, Event, Source, TOKEN_MASK};
use lorem::integrations::scrobble::ScrobbleEvent;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::sync::{Arc, Mutex};

/// Reports the position set by the test; everything else is ignored.
struct Fake(Arc<Mutex<(u64, u64)>>);

impl Backend for Fake {
    fn play(&mut self, _token: u64, _src: Source, _start_ms: u64, _paused: bool) {}
    fn set_next(&mut self, _next: Option<(u64, Source)>) {}
    fn seek(&mut self, _token: u64, _src: Source, _ms: u64) {}
    fn pause(&mut self, _paused: bool) {}
    fn stop(&mut self) {}
    fn set_volume_db(&mut self, _db: f32) {}
    fn position(&self) -> (u64, u64) {
        self.0.lock().map(|p| *p).unwrap_or_default()
    }
    fn poll(&mut self) -> Vec<Event> {
        Vec::new()
    }
}

/// The fake engine's (play token, position ms).
type Position = Arc<Mutex<(u64, u64)>>;

fn setup() -> (ComGuard, Gfx, Controller, Position) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let m = Model::demo(PlayStatus::Stopped);
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(&gfx, 1280, 769);
    let pos = Arc::new(Mutex::new((0, 0)));
    c.player = Player::new(Some(Box::new(Fake(Arc::clone(&pos)))));
    c.take_effects();
    (com, gfx, c, pos)
}

/// Moves the fake position of play `token` to `ms`; returns the scrobble events.
fn at(c: &mut Controller, gfx: &Gfx, pos: &Position, token: u64, ms: u64) -> Vec<ScrobbleEvent> {
    *pos.lock().expect("lock") = (token, ms);
    c.timer(gfx, TIMER_POSITION);
    c.take_effects().scrobble
}

/// Plays from `from` to `to` (ms) in 1 s steps; returns the events with the
/// position they came at.
fn listen(
    c: &mut Controller,
    gfx: &Gfx,
    pos: &Position,
    token: u64,
    (from, to): (u64, u64),
) -> Vec<(u64, ScrobbleEvent)> {
    let mut out = Vec::new();
    let mut ms = from;
    loop {
        out.extend(at(c, gfx, pos, token, ms).into_iter().map(|e| (ms, e)));
        if ms >= to {
            return out;
        }
        ms = (ms + 1_000).min(to);
    }
}

/// Runs `cmd`; returns the scrobble events.
fn run(c: &mut Controller, gfx: &Gfx, cmd: Cmd) -> Vec<ScrobbleEvent> {
    c.exec(gfx, cmd);
    c.take_effects().scrobble
}

/// (duration, rule threshold) of the playing track.
fn playing(c: &Controller) -> (u64, u64) {
    let n = c.m.now.as_ref().expect("playing");
    (n.duration_ms, (n.duration_ms / 2).min(240_000))
}

#[test]
fn a_track_is_announced_then_scrobbled_once() {
    let (_com, gfx, mut c, pos) = setup();
    let started = run(&mut c, &gfx, Cmd::Play);
    let (dur, need) = playing(&c);
    assert!(dur >= 30_000, "the demo track can be scrobbled");
    let info = c.m.now.as_ref().map(|n| n.info.clone()).expect("info");
    // Announced as playback starts.
    let [ScrobbleEvent::NowPlaying(now)] = started.as_slice() else {
        panic!("announced at the start: {started:?}");
    };
    assert_eq!(now.title, info.title);
    assert_eq!(now.artist, info.artist);
    assert_eq!(now.album, info.album);
    assert_eq!(u64::from(now.duration_s), (dur + 500) / 1000);
    assert!(now.timestamp > 1_600_000_000, "Unix time");
    // Scrobbled once, at the threshold, with the start time.
    let ev = listen(&mut c, &gfx, &pos, 1, (0, dur));
    assert_eq!(ev.len(), 1, "{ev:?}");
    let (at_ms, ScrobbleEvent::Scrobble(item)) = &ev[0] else {
        panic!("scrobbled: {ev:?}");
    };
    assert_eq!(*at_ms, need);
    assert_eq!(item.timestamp, now.timestamp, "the start time of the play");
    assert_eq!(item.title, info.title);
    assert_eq!(item.track_no, (info.track_no > 0).then_some(info.track_no));
}

#[test]
fn seeking_and_pausing_add_no_listening_time() {
    let (_com, gfx, mut c, pos) = setup();
    assert_eq!(run(&mut c, &gfx, Cmd::Play).len(), 1);
    let (dur, need) = playing(&c);
    let mut ev = listen(&mut c, &gfx, &pos, 1, (0, 5_000));
    // A seek forward past the threshold, then on to the end: 5 s + need / 2.
    let from = dur - need / 2;
    assert!(from > need);
    ev.extend(listen(&mut c, &gfx, &pos, 1, (from, dur)));
    assert!(ev.is_empty(), "never scrobbled: {ev:?}");
    // Paused: nothing is sent.
    assert!(run(&mut c, &gfx, Cmd::Pause).is_empty());
    assert!(at(&mut c, &gfx, &pos, 1, dur).is_empty());
}

#[test]
fn playing_the_track_again_is_a_new_play() {
    let (_com, gfx, mut c, pos) = setup();
    assert_eq!(run(&mut c, &gfx, Cmd::Play).len(), 1);
    let (_, need) = playing(&c);
    let first = listen(&mut c, &gfx, &pos, 1, (0, need));
    assert!(matches!(first.as_slice(), [(ms, ScrobbleEvent::Scrobble(_))] if *ms == need));
    // Pausing and resuming is the same play: nothing new.
    assert!(run(&mut c, &gfx, Cmd::Pause).is_empty());
    assert!(run(&mut c, &gfx, Cmd::Play).is_empty());
    assert!(listen(&mut c, &gfx, &pos, 1, (need, need + 3_000)).is_empty());
    // The focused (playing) row again: a new play token, a new play.
    let again = run(&mut c, &gfx, Cmd::PlayFocused);
    assert!(
        matches!(again.as_slice(), [ScrobbleEvent::NowPlaying(_)]),
        "{again:?}"
    );
    let token = c.player.serial() & TOKEN_MASK;
    assert_ne!(token, 1);
    let again = listen(&mut c, &gfx, &pos, token, (0, need));
    assert!(matches!(again.as_slice(), [(ms, ScrobbleEvent::Scrobble(_))] if *ms == need));
    // Stopping forgets the play.
    assert!(run(&mut c, &gfx, Cmd::Stop).is_empty());
}
