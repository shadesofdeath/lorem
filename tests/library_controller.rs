//! Phase 6, controller side of the library (§10.4, §10.5): play counts,
//! ratings, statistics from the database, autoplaylists and Library search's
//! send actions. A fake backend stands in for the audio engine (no sound).

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, SendMode, TIMER_POSITION};
use lorem::app::model::{Model, PlayStatus};
use lorem::app::player::Player;
use lorem::audio::engine::{Backend, Event, Source};
use lorem::library::db::Stats;
use lorem::library::track::TrackInfo;
use lorem::playlist::model::Kind;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::collections::HashMap;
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

/// Moves the fake position of play `token` to `ms` and lets the controller see it.
fn at(c: &mut Controller, gfx: &Gfx, pos: &Position, token: u64, ms: u64) {
    *pos.lock().expect("lock") = (token, ms);
    c.timer(gfx, TIMER_POSITION);
}

fn track(path: &str, title: &str) -> TrackInfo {
    TrackInfo {
        path: path.into(),
        title: title.into(),
        artist: "Library Artist".into(),
        album: "Library Album".into(),
        duration_ms: 200_000,
        ..Default::default()
    }
}

fn titles(c: &Controller, pl: usize) -> Vec<String> {
    c.m.playlists[pl]
        .items
        .iter()
        .filter_map(|&id| c.m.store.get(id).map(|t| t.title.clone()))
        .collect()
}

#[test]
fn seeking_past_the_threshold_is_not_listening() {
    let (_com, gfx, mut c, pos) = setup();
    c.exec(&gfx, Cmd::Play);
    let n = c.m.now.as_ref().expect("playing");
    let (track_id, dur) = (n.track, n.duration_ms);
    let need = (dur / 2).min(240_000);
    let before = c.m.store.get(track_id).map(|t| t.play_count).unwrap_or(0);
    c.take_effects();
    at(&mut c, &gfx, &pos, 1, 0);
    at(&mut c, &gfx, &pos, 1, 5_000);
    // A seek forward past the threshold.
    at(&mut c, &gfx, &pos, 1, need + 1_000);
    assert!(c.take_effects().played.is_empty(), "a seek is not a play");
    // Listening from there to the end is less than the threshold: no count.
    let mut ms = need + 1_000;
    while ms + 1_000 <= dur {
        ms += 1_000;
        at(&mut c, &gfx, &pos, 1, ms);
    }
    assert!(dur - (need + 1_000) < need);
    assert!(c.take_effects().played.is_empty());
    let after = c.m.store.get(track_id).map(|t| t.play_count).unwrap_or(0);
    assert_eq!(after, before);
}

#[test]
fn listening_from_the_start_counts_at_the_threshold() {
    let (_com, gfx, mut c, pos) = setup();
    c.exec(&gfx, Cmd::Play);
    let n = c.m.now.as_ref().expect("playing");
    let need = (n.duration_ms / 2).min(240_000);
    c.take_effects();
    at(&mut c, &gfx, &pos, 1, 0);
    let mut ms = 0;
    while ms + 1_000 < need {
        ms += 1_000;
        at(&mut c, &gfx, &pos, 1, ms);
        assert!(c.take_effects().played.is_empty(), "too early at {ms}");
    }
    let n = c.m.now.as_ref().expect("playing");
    let (track_id, key) = (n.track, n.info.key());
    let before = c.m.store.get(track_id).map(|t| t.play_count).unwrap_or(0);
    at(&mut c, &gfx, &pos, 1, need);
    let played = c.take_effects().played;
    assert_eq!(played.len(), 1);
    assert_eq!(played[0].0, key);
    assert!(played[0].1 > 1_600_000_000, "Unix time");
    let t = c.m.store.get(track_id).expect("track");
    assert_eq!(t.play_count, before + 1);
    assert!(t.last_played > 1_600_000_000);
    assert_eq!(
        c.m.now.as_ref().map(|n| n.info.play_count),
        Some(before + 1)
    );
    // Pausing and resuming does not count again.
    c.exec(&gfx, Cmd::Pause);
    c.exec(&gfx, Cmd::Play);
    at(&mut c, &gfx, &pos, 1, need + 1_000);
    assert!(c.take_effects().played.is_empty());
}

#[test]
fn ratings_go_to_the_library_and_the_store() {
    let (_com, gfx, mut c, _pos) = setup();
    // Select rows 0 and 1 of the active playlist.
    {
        let p = c.m.active_playlist_mut().expect("playlist");
        p.clear_selection();
        p.select_range(0, 1, true);
    }
    c.exec(&gfx, Cmd::Rate(4));
    let fx = c.take_effects();
    assert_eq!(fx.rated.len(), 1);
    let (keys, rating) = &fx.rated[0];
    assert_eq!(*rating, 4);
    assert_eq!(keys.len(), 2);
    let p = c.m.active_playlist().expect("playlist");
    for &id in &p.items[0..2] {
        assert_eq!(c.m.store.get(id).map(|t| t.rating), Some(4));
    }
    // Ctrl+0 clears.
    c.exec(&gfx, Cmd::Rate(0));
    let fx = c.take_effects();
    assert_eq!(fx.rated[0].1, 0);
}

#[test]
fn statistics_from_the_database_update_tracks() {
    let (_com, _gfx, mut c, _pos) = setup();
    let id = c.m.playlists[0].items[0];
    let key = c.m.store.get(id).map(|t| t.key()).expect("track");
    let mut stats = HashMap::new();
    stats.insert(
        key,
        Stats {
            play_count: 7,
            first_played: 1_700_000_000,
            last_played: 1_750_000_000,
            rating: 5,
            skip_count: 2,
        },
    );
    stats.insert("C:\\not\\in\\store.flac#0".into(), Stats::default());
    c.apply_stats(&stats);
    let t = c.m.store.get(id).expect("track");
    assert_eq!(
        (t.play_count, t.rating, t.last_played, t.skip_count),
        (7, 5, 1_750_000_000, 2)
    );
}

#[test]
fn autoplaylists_are_created_read_only_and_filled_by_the_library() {
    let (_com, gfx, mut c, _pos) = setup();
    let tabs = c.m.playlists.len();
    c.create_autoplaylist(&gfx, "", "genre IS jazz", "year desc");
    assert_eq!(c.m.playlists.len(), tabs + 1);
    let pl = c.m.active;
    assert_eq!(pl, 1, "inserted after the active tab");
    let p = &c.m.playlists[pl];
    assert_eq!(p.label(), "genre IS jazz (auto)");
    assert!(p.is_read_only());
    assert_eq!(
        p.kind,
        Kind::Auto {
            query: "genre IS jazz".into(),
            sort: "year desc".into()
        }
    );
    let id = p.file_id;
    let fx = c.take_effects();
    assert_eq!(
        fx.auto_refresh,
        vec![(id, "genre IS jazz".to_string(), "year desc".to_string())]
    );

    // The library answers; contents are replaced, editing is refused.
    c.set_auto_contents(
        id,
        vec![track("C:\\m\\a.flac", "A"), track("C:\\m\\b.flac", "B")],
    );
    assert_eq!(titles(&c, pl), ["A", "B"]);
    c.m.playlists[pl].select_range(0, 0, true);
    c.exec(&gfx, Cmd::Remove);
    assert_eq!(titles(&c, pl), ["A", "B"], "read-only");
    // A later change keeps the selection on the same track.
    c.m.playlists[pl].clear_selection();
    c.m.playlists[pl].select_range(1, 1, true);
    c.set_auto_contents(
        id,
        vec![
            track("C:\\m\\c.flac", "C"),
            track("C:\\m\\a.flac", "A"),
            track("C:\\m\\b.flac", "B"),
        ],
    );
    assert_eq!(titles(&c, pl), ["C", "A", "B"]);
    assert_eq!(c.m.playlists[pl].selected(), vec![2]);
    // Library changes refresh every autoplaylist.
    c.take_effects();
    c.refresh_autoplaylists();
    assert_eq!(c.take_effects().auto_refresh.len(), 1);
    // Ordinary playlists ignore contents meant for autoplaylists.
    let normal = c.m.playlists[0].file_id;
    let before = c.m.playlists[0].items.clone();
    c.set_auto_contents(normal, vec![track("C:\\m\\x.flac", "X")]);
    assert_eq!(c.m.playlists[0].items, before);
}

#[test]
fn library_search_results_are_sent_added_or_opened_in_a_new_tab() {
    let (_com, gfx, mut c, _pos) = setup();
    let results = vec![track("C:\\m\\a.flac", "A"), track("C:\\m\\b.flac", "B")];
    // Add to playlist appends to the active playlist and selects the new rows.
    let len = c.m.playlists[0].len();
    c.send_tracks(&gfx, results.clone(), SendMode::Add);
    assert_eq!(c.m.playlists[0].len(), len + 2);
    assert_eq!(c.m.playlists[0].selected(), vec![len, len + 1]);
    let fx = c.take_effects();
    assert_eq!(
        fx.stats_wanted.len(),
        2,
        "statistics are read for new tracks"
    );
    // Send to playlist replaces the contents in one undo step.
    c.send_tracks(&gfx, results.clone(), SendMode::Send);
    assert_eq!(titles(&c, 0), ["A", "B"]);
    c.exec(&gfx, Cmd::Undo);
    assert_eq!(c.m.playlists[0].len(), len + 2);
    // New playlist opens a tab.
    let tabs = c.m.playlists.len();
    c.send_tracks(&gfx, results, SendMode::New);
    assert_eq!(c.m.playlists.len(), tabs + 1);
    assert_eq!(c.m.active, tabs);
    assert_eq!(c.m.playlists[tabs].name, "Library Search");
    assert_eq!(titles(&c, tabs), ["A", "B"]);
}

#[test]
fn scan_progress_shows_in_the_status_bar() {
    let (_com, _gfx, mut c, _pos) = setup();
    c.set_progress(Some("Scanning library\u{2026} 12 / 150".into()));
    assert_eq!(
        c.u.progress.as_deref(),
        Some("Scanning library\u{2026} 12 / 150")
    );
    assert!(!c.take_effects().dirty.is_empty());
    c.set_progress(None);
    assert_eq!(c.u.progress, None);
}

/// Faz 29: every listen ends in the listening history as completed, partial or
/// skipped; a glance shorter than the grace time is not recorded, and a skip
/// counts on the track at once.
#[test]
fn listens_go_to_the_history_with_how_they_ended() {
    use lorem::library::db::Outcome;
    let (_com, gfx, mut c, pos) = setup();
    let listen = |c: &mut Controller, upto_ms: u64| {
        let token = c.player.serial();
        let mut ms = 0;
        at(c, &gfx, &pos, token, 0);
        while ms < upto_ms {
            ms = (ms + 1_000).min(upto_ms);
            at(c, &gfx, &pos, token, ms);
        }
    };
    c.exec(&gfx, Cmd::Play);
    let first =
        c.m.now
            .as_ref()
            .map(|n| (n.track, n.info.key()))
            .expect("playing");
    let skips = c.m.store.get(first.0).map(|t| t.skip_count).unwrap_or(0);
    listen(&mut c, 10_000);
    assert!(c.take_effects().listened.is_empty(), "still listening");
    // Next after ten seconds: a skip.
    c.exec(&gfx, Cmd::Next);
    let fx = c.take_effects();
    assert_eq!(fx.listened.len(), 1);
    let l = &fx.listened[0];
    assert_eq!(
        (l.key.as_str(), l.outcome),
        (first.1.as_str(), Outcome::Skipped)
    );
    assert_eq!(l.listened_ms, 10_000);
    assert!(l.started > 1_600_000_000, "Unix time");
    assert_eq!(
        c.m.store.get(first.0).map(|t| t.skip_count),
        Some(skips + 1)
    );
    // A glance of a second: nothing.
    listen(&mut c, 1_000);
    c.exec(&gfx, Cmd::Next);
    assert!(c.take_effects().listened.is_empty());
    // Heard past the play threshold, then stopped: completed.
    let need =
        c.m.now
            .as_ref()
            .map(|n| (n.duration_ms / 2).min(240_000))
            .expect("playing");
    listen(&mut c, need + 2_000);
    c.exec(&gfx, Cmd::Stop);
    let fx = c.take_effects();
    assert_eq!(fx.listened.len(), 1);
    assert_eq!(fx.listened[0].outcome, Outcome::Completed);
    // Closing while a track plays: the listen so far, as partial.
    c.exec(&gfx, Cmd::Play);
    listen(&mut c, 30_000);
    let left = c.end_listen_at_exit();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].outcome, Outcome::Partial);
    assert_eq!(left[0].listened_ms, 30_000);
}

/// Faz 29: Artist radio asks the window for a radio of the playing track (or
/// of the selection from the row menu); the built radio opens as a new
/// playlist that starts playing.
#[test]
fn artist_radio_is_asked_for_and_opens_as_a_playing_playlist() {
    use lorem::app::artist_radio::{Radio, Source};
    let (_com, gfx, mut c, _pos) = setup();
    c.m.playlists[0].click(3);
    let selected = c.m.playlists[0].items[3];
    c.exec(&gfx, Cmd::ArtistRadioSelection);
    let seed = c.take_effects().artist_radio.expect("asked for");
    assert_eq!(Some(seed.key()), c.m.store.get(selected).map(|t| t.key()));
    // From the Playback menu: the playing track.
    c.exec(&gfx, Cmd::Play);
    let playing = c.m.now.as_ref().map(|n| n.info.key()).expect("playing");
    c.take_effects();
    c.exec(&gfx, Cmd::ArtistRadio);
    let seed = c.take_effects().artist_radio.expect("asked for");
    assert_eq!(seed.key(), playing);
    // Nothing found: a message, no playlist.
    let tabs = c.m.playlists.len();
    c.artist_radio_ready(
        &gfx,
        Radio {
            artist: "Library Artist".into(),
            tracks: Vec::new(),
            source: Source::Library,
            error: None,
        },
    );
    assert_eq!(c.m.playlists.len(), tabs);
    // Found: "Radio: artist" opens and plays its first track.
    let tracks = vec![
        track(r"C:\Radio\a.flac", "Radio A"),
        track(r"C:\Radio\b.flac", "Radio B"),
    ];
    c.artist_radio_ready(
        &gfx,
        Radio {
            artist: "Library Artist".into(),
            tracks,
            source: Source::LastFm,
            error: None,
        },
    );
    assert_eq!(c.m.playlists.len(), tabs + 1);
    let p = c.m.active_playlist().expect("active");
    assert_eq!(p.name, "Radio: Library Artist");
    assert_eq!(p.len(), 2);
    assert_eq!(
        c.m.now.as_ref().map(|n| n.info.title.as_str()),
        Some("Radio A")
    );
    assert_eq!(c.m.status, PlayStatus::Playing);
}
