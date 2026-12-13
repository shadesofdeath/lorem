//! Phase 12, controller side of internet radio (README §14.1–14.3): stations play
//! in the "Radio" playlist without touching the active one, "Add to current
//! playlist" appends a URL item, the favourites fill the tree's Radio branch and a
//! double click there plays them; HLS stations are refused. A fake backend stands in
//! for the audio engine (no sound, no network).

use lorem::app::controller::Controller;
use lorem::app::model::{Model, PlayStatus};
use lorem::app::player::Player;
use lorem::audio::engine::{Backend, Event, Source};
use lorem::library::tree::Pick;
use lorem::radio::browser::Station;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::Mods;
use lorem::ui::state::{LayoutKind, Pane, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::sync::{Arc, Mutex};

/// Records the paths the player asks to play.
struct Fake(Arc<Mutex<Vec<String>>>);

impl Backend for Fake {
    fn play(&mut self, _token: u64, src: Source, _start_ms: u64, _paused: bool) {
        if let Ok(mut v) = self.0.lock() {
            v.push(src.path.to_string_lossy().into_owned());
        }
    }
    fn set_next(&mut self, _next: Option<(u64, Source)>) {}
    fn seek(&mut self, _token: u64, _src: Source, _ms: u64) {}
    fn pause(&mut self, _paused: bool) {}
    fn stop(&mut self) {}
    fn set_volume_db(&mut self, _db: f32) {}
    fn position(&self) -> (u64, u64) {
        (0, 0)
    }
    fn poll(&mut self) -> Vec<Event> {
        Vec::new()
    }
}

fn setup() -> (ComGuard, Gfx, Controller, Arc<Mutex<Vec<String>>>) {
    setup_layout(LayoutKind::Classic)
}

fn setup_layout(layout: LayoutKind) -> (ComGuard, Gfx, Controller, Arc<Mutex<Vec<String>>>) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let m = Model::demo(PlayStatus::Stopped);
    let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
    u.layout = layout;
    let mut c = Controller::new(m, u);
    c.layout(&gfx, 1280, 769);
    let played = Arc::new(Mutex::new(Vec::new()));
    c.player = Player::new(Some(Box::new(Fake(Arc::clone(&played)))));
    c.take_effects();
    (com, gfx, c, played)
}

fn station(uuid: &str, name: &str, url: &str) -> Station {
    Station {
        uuid: uuid.into(),
        name: name.into(),
        url: url.into(),
        codec: "MP3".into(),
        bitrate: 128,
        ..Station::default()
    }
}

fn names(c: &Controller) -> Vec<String> {
    c.m.playlists.iter().map(|p| p.name.clone()).collect()
}

#[test]
fn stations_play_in_the_radio_playlist() {
    let (_com, gfx, mut c, played) = setup();
    let before = names(&c);
    let active_items = c.m.playlists[c.m.active].items.clone();
    let a = station("a", "Night Ferry FM", "http://a.example/live");
    assert!(c.play_station(&gfx, &a));
    let fx = c.take_effects();
    assert_eq!(fx.radio_played.as_ref().map(|s| s.uuid.as_str()), Some("a"));
    // A new "Radio" tab holds just the station and is shown; the old tab is untouched.
    assert_eq!(names(&c).len(), before.len() + 1);
    let radio = c.m.active;
    assert_eq!(c.m.playlists[radio].name, "Radio");
    assert_eq!(c.m.playlists[radio].len(), 1);
    assert_eq!(c.m.playlists[0].items, active_items);
    assert_eq!(c.m.status, PlayStatus::Playing);
    let now = c.m.now.as_ref().expect("now playing");
    assert_eq!(now.info.path, "http://a.example/live");
    assert_eq!(now.info.title, "Night Ferry FM");
    assert!(now.info.is_stream());
    assert_eq!(
        played.lock().expect("lock").last().map(String::as_str),
        Some("http://a.example/live")
    );
    // The next station replaces it in the same tab.
    let b = station("b", "Harbour Radio", "http://b.example/stream.mp3");
    assert!(c.play_station(&gfx, &b));
    assert_eq!(c.m.active, radio);
    assert_eq!(names(&c).len(), before.len() + 1);
    assert_eq!(c.m.playlists[radio].len(), 1);
    assert_eq!(
        c.m.now.as_ref().map(|n| n.info.title.clone()).as_deref(),
        Some("Harbour Radio")
    );
    // HLS stations are refused with a message.
    let mut h = station("h", "Live HLS", "http://h.example/live.m3u8");
    h.hls = true;
    c.take_effects();
    assert!(!c.play_station(&gfx, &h));
    assert!(c.take_effects().radio_played.is_none());
    assert_eq!(c.m.playlists[radio].len(), 1);
}

#[test]
fn add_to_current_playlist_appends_a_url_item() {
    let (_com, gfx, mut c, _played) = setup();
    let pl = c.m.active;
    let n = c.m.playlists[pl].len();
    c.add_station(
        &gfx,
        &station("a", "Night Ferry FM", "http://a.example/live"),
    );
    assert_eq!(c.m.playlists[pl].len(), n + 1);
    let id = c.m.playlists[pl].items[n];
    let t = c.m.track(id).expect("track");
    assert_eq!(t.path, "http://a.example/live");
    assert_eq!(t.title, "Night Ferry FM");
    assert_eq!(c.m.status, PlayStatus::Stopped, "adding does not play");
    // Starting it from the playlist reports the stream (counted by URL), not a
    // browser start.
    c.take_effects();
    c.key_down(&gfx, 0x0D, Mods::NONE, false);
    assert_eq!(
        c.m.now.as_ref().map(|n| n.info.path.clone()).as_deref(),
        Some("http://a.example/live")
    );
    let fx = c.take_effects();
    assert_eq!(fx.stream_started.as_deref(), Some("http://a.example/live"));
    assert!(fx.radio_played.is_none());
}

#[test]
fn favourites_fill_the_tree_and_play_from_it() {
    let (_com, gfx, mut c, _played) = setup_layout(LayoutKind::Advanced);
    c.set_radio_favorites(vec![
        station("a", "Night Ferry FM", "http://a.example/live"),
        station("b", "Harbour Radio", "http://b.example/live"),
    ]);
    let rows: Vec<Option<Pick>> = (0..c.u.tree.row_count())
        .map(|i| c.u.tree.row_pick(i))
        .collect();
    let radio = rows
        .iter()
        .position(|p| *p == Some(Pick::Radio))
        .expect("Radio node");
    // Open the Radio branch: favourites, then Browse….
    c.u.tree.toggle_row(radio);
    let picks: Vec<Option<Pick>> = (radio + 1..c.u.tree.row_count())
        .map(|i| c.u.tree.row_pick(i))
        .collect();
    assert_eq!(
        picks,
        [
            Some(Pick::Station("a".into())),
            Some(Pick::Station("b".into())),
            Some(Pick::Browse)
        ]
    );
    // Enter on a favourite plays it.
    c.u.pane = Pane::Tree;
    c.u.tree.select_row(radio + 2);
    c.key_down(&gfx, 0x0D, Mods::NONE, false);
    assert_eq!(
        c.m.now.as_ref().map(|n| n.info.path.clone()).as_deref(),
        Some("http://b.example/live")
    );
    assert_eq!(c.m.playlists[c.m.active].name, "Radio");
    // Removing a favourite updates the branch and keeps the tree usable.
    c.set_radio_favorites(vec![station(
        "a",
        "Night Ferry FM",
        "http://a.example/live",
    )]);
    let picks: Vec<Option<Pick>> = (radio + 1..c.u.tree.row_count())
        .map(|i| c.u.tree.row_pick(i))
        .collect();
    assert_eq!(picks, [Some(Pick::Station("a".into())), Some(Pick::Browse)]);
}
