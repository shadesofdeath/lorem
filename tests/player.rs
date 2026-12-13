//! Phase 4 wiring: transport commands of the controller reach the audio backend,
//! engine events come back as model / window changes. A recording fake backend
//! stands in for the engine (no audio).

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, TIMER_POSITION};
use lorem::app::loader::{load_now, AddMode};
use lorem::app::model::{Model, Order, PlayStatus};
use lorem::app::player::Player;
use lorem::audio::engine::{Backend, Event, Source};
use lorem::audio::fixtures::{sweep, write_wav, Pcm};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Play(u64, String, u64, bool),
    Next(Option<u64>),
    Seek(u64, u64),
    Pause(bool),
    Stop,
    Volume(f32),
}

#[derive(Default)]
struct Shared {
    calls: Vec<Call>,
    events: Vec<Event>,
    position: (u64, u64),
}

struct Fake(Arc<Mutex<Shared>>);

fn name(s: &Source) -> String {
    s.path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

impl Fake {
    fn push(&self, c: Call) {
        if let Ok(mut s) = self.0.lock() {
            s.calls.push(c);
        }
    }
}

impl Backend for Fake {
    fn play(&mut self, token: u64, src: Source, start_ms: u64, paused: bool) {
        self.push(Call::Play(token, name(&src), start_ms, paused));
    }
    fn set_next(&mut self, next: Option<(u64, Source)>) {
        self.push(Call::Next(next.map(|(t, _)| t)));
    }
    fn seek(&mut self, token: u64, _src: Source, ms: u64) {
        self.push(Call::Seek(token, ms));
    }
    fn pause(&mut self, paused: bool) {
        self.push(Call::Pause(paused));
    }
    fn stop(&mut self) {
        self.push(Call::Stop);
    }
    fn set_volume_db(&mut self, db: f32) {
        self.push(Call::Volume(db));
    }
    fn position(&self) -> (u64, u64) {
        self.0.lock().map(|s| s.position).unwrap_or_default()
    }
    fn poll(&mut self) -> Vec<Event> {
        self.0
            .lock()
            .map(|mut s| std::mem::take(&mut s.events))
            .unwrap_or_default()
    }
}

fn setup() -> (ComGuard, Gfx, Controller, Arc<Mutex<Shared>>) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let m = Model::demo(PlayStatus::Stopped);
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(&gfx, 1280, 769);
    let shared = Arc::new(Mutex::new(Shared::default()));
    c.player = Player::new(Some(Box::new(Fake(Arc::clone(&shared)))));
    c.take_effects();
    (com, gfx, c, shared)
}

/// Calls without volume updates (start sends the volume first).
fn calls(s: &Arc<Mutex<Shared>>) -> Vec<Call> {
    let mut g = s.lock().expect("lock");
    std::mem::take(&mut g.calls)
        .into_iter()
        .filter(|c| !matches!(c, Call::Volume(_)))
        .collect()
}

fn file(c: &Controller, i: usize) -> String {
    let id = c.m.playlists[0].items[i];
    let p =
        c.m.store
            .get(id)
            .map(|t| t.path.clone())
            .unwrap_or_default();
    p.rsplit(['\\', '/']).next().unwrap_or("").to_string()
}

#[test]
fn transport_commands_drive_the_backend() {
    let (_com, gfx, mut c, s) = setup();
    // Play starts the focused row (index 2) and names its follow-up.
    c.exec(&gfx, Cmd::Play);
    assert_eq!(
        calls(&s),
        vec![Call::Play(1, file(&c, 2), 0, false), Call::Next(Some(2))]
    );
    let fx = c.take_effects();
    assert!(fx.title);
    assert!(fx
        .timers
        .iter()
        .any(|t| t.0 == TIMER_POSITION && t.1.is_some()));
    // Pause / resume do not restart the track.
    c.exec(&gfx, Cmd::Pause);
    assert_eq!(calls(&s), vec![Call::Pause(true)]);
    let fx = c.take_effects();
    assert!(
        fx.timers.contains(&(TIMER_POSITION, None)),
        "no timer while paused"
    );
    c.exec(&gfx, Cmd::Play);
    assert_eq!(calls(&s), vec![Call::Pause(false)]);
    // Next starts the following row with a new token.
    c.exec(&gfx, Cmd::Next);
    assert_eq!(
        calls(&s),
        vec![Call::Play(3, file(&c, 3), 0, false), Call::Next(Some(4))]
    );
    // Seeking by keyboard (Alt+Right = +5 s).
    c.exec(&gfx, Cmd::SeekForward);
    assert_eq!(calls(&s), vec![Call::Seek(3, 5000)]);
    // Volume.
    c.exec(&gfx, Cmd::VolumeDown);
    let vol: Vec<Call> = s.lock().expect("lock").calls.drain(..).collect();
    assert!(matches!(vol.as_slice(), [Call::Volume(v)] if (*v - c.m.volume_db).abs() < 1e-6));
    // Order change and stop after current update the follow-up.
    c.exec(&gfx, Cmd::SetOrder(Order::RepeatTrack));
    assert_eq!(calls(&s), vec![Call::Next(Some(5))]);
    c.exec(&gfx, Cmd::StopAfterCurrent);
    assert_eq!(calls(&s), vec![Call::Next(None)]);
    c.exec(&gfx, Cmd::Stop);
    assert_eq!(calls(&s), vec![Call::Stop]);
    assert_eq!(c.m.status, PlayStatus::Stopped);
}

#[test]
fn engine_events_update_model_and_window() {
    let (_com, gfx, mut c, s) = setup();
    c.exec(&gfx, Cmd::Play);
    calls(&s);
    c.take_effects();
    // Position ticks at most once per second; the timer re-arms for the next second.
    s.lock().expect("lock").position = (1, 1500);
    c.timer(&gfx, TIMER_POSITION);
    assert_eq!(c.m.now.as_ref().map(|n| n.position_ms), Some(1500));
    let fx = c.take_effects();
    assert!(fx.timers.contains(&(TIMER_POSITION, Some(515))));
    assert!(!fx.dirty.is_empty());
    // Gapless transition to the follow-up.
    s.lock()
        .expect("lock")
        .events
        .push(Event::TrackChanged { token: 2 });
    c.audio_wake(&gfx);
    assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(3));
    let fx = c.take_effects();
    assert!(fx.title && fx.art);
    // A decoder error shows the message and moves on.
    s.lock().expect("lock").events.push(Event::Error {
        token: 2,
        reason: "file not found".into(),
    });
    c.audio_wake(&gfx);
    assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(4));
    let msg =
        c.u.message
            .as_ref()
            .map(|m| m.0.clone())
            .unwrap_or_default();
    assert_eq!(
        msg,
        format!("Cannot play: {} (file not found)", file(&c, 3))
    );
    // Losing the device pauses; the platform layer moves to another device or
    // shows a message box (§8.1, §23.7).
    s.lock().expect("lock").events.push(Event::DeviceError {
        reason: "device removed".into(),
    });
    c.audio_wake(&gfx);
    assert_eq!(c.m.status, PlayStatus::Paused);
    assert_eq!(
        c.take_effects().device_error.as_deref(),
        Some("device removed")
    );
}

#[test]
fn command_line_files_are_added_and_the_first_plays() {
    let (_com, gfx, mut c, s) = setup();
    let dir = std::env::temp_dir().join(format!("lorem-open-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    for p in [&a, &b] {
        write_wav(p, 44100, 2, Pcm::I16, &sweep(44100, 2, 4410, 0.5)).expect("wav");
    }
    let before = c.m.playlists[0].len();
    let loaded = load_now(&[a, b, dir.join("missing.wav")], AddMode::Open);
    assert_eq!(loaded.tracks.len(), 2);
    c.add_loaded(&gfx, loaded);
    assert_eq!(c.m.playlists[0].len(), before + 2);
    assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(before));
    assert_eq!(c.m.status, PlayStatus::Playing);
    let first = calls(&s);
    assert!(matches!(first.first(), Some(Call::Play(_, n, 0, false)) if n == "a.wav"));
    assert_eq!(
        c.u.message.as_ref().map(|m| m.0.as_str()),
        Some("Cannot play: missing.wav (file not found)")
    );
    // Enqueue puts the new rows in the queue.
    let more = load_now(&[dir.join("b.wav")], AddMode::Enqueue);
    c.add_loaded(&gfx, more);
    assert_eq!(c.m.queue, vec![(0, before + 2)]);
    let _ = std::fs::remove_dir_all(&dir);
}
