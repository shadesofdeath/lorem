//! Phase 10: the lyrics panel on the controller side (§13.4) — lookups handed to
//! the window, the active line following playback, offsets, wheel, click to
//! seek, the panel menu, View › Lyrics and the next track's prefetch.

use lorem::app::commands::Cmd;
use lorem::app::commands::KeyMap;
use lorem::app::controller::{Controller, LyricsJob, TIMER_LYRICS, TIMER_POSITION};
use lorem::app::fixture::LYRICS_HARBOUR_LIGHTS;
use lorem::app::menus::{self, MenuEnv};
use lorem::app::model::{Model, PlayStatus};
use lorem::app::player::Player;
use lorem::audio::engine::{Backend, Event, Source};
use lorem::config::settings::{LyricsAlign, LyricsFont, Settings};
use lorem::config::state::State;
use lorem::lyrics::lrc;
use lorem::lyrics::resolve::{Found, Outcome, Query, Resolution, Source as LyricsSource};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::lyrics::Content;
use lorem::ui::menu::Item;
use lorem::ui::state::{LayoutKind, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::cell::Cell;
use std::sync::{Arc, Mutex};

thread_local! {
    // Each test runs on its own thread: a clock per test.
    static NOW: Cell<u64> = const { Cell::new(50_000) };
}

fn fake_clock() -> u64 {
    NOW.with(|n| n.get())
}

fn advance(ms: u64) {
    NOW.with(|n| n.set(n.get() + ms));
}

fn setup(status: PlayStatus, layout: LayoutKind) -> (ComGuard, Gfx, Controller) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let m = Model::demo(status);
    let mut u = UiState::new(ThemeMode::Dark, SystemTheme::default());
    u.layout = layout;
    let mut c = Controller::new(m, u);
    c.clock = fake_clock;
    c.lyrics_enabled = true;
    c.layout(&gfx, 1280, 769);
    (com, gfx, c)
}

fn shows(jobs: &[LyricsJob]) -> Vec<(u64, String, bool)> {
    jobs.iter()
        .filter_map(|j| match j {
            LyricsJob::Show {
                seq, query, online, ..
            } => Some((*seq, query.title.clone(), *online)),
            _ => None,
        })
        .collect()
}

fn harbour_lights() -> Resolution {
    let lyrics = lrc::parse(LYRICS_HARBOUR_LIGHTS);
    Resolution {
        outcome: Outcome::Found(Found {
            source: LyricsSource::LrcFile,
            synced: true,
            lyrics,
            text: LYRICS_HARBOUR_LIGHTS.to_string(),
            path: None,
        }),
        retry_after_s: None,
        error: None,
    }
}

/// Plays the demo (Harbour Lights at 1:23) with its lyrics shown.
fn shown(layout: LayoutKind) -> (ComGuard, Gfx, Controller) {
    let (com, gfx, mut c) = setup(PlayStatus::Playing, layout);
    let fx = c.take_effects();
    let (seq, title, online) = shows(&fx.lyrics)[0].clone();
    assert_eq!((title.as_str(), online), ("Harbour Lights", true));
    let key = c.u.lyrics.key.clone();
    c.lyrics_shown(seq, &key, &harbour_lights(), 0);
    c.take_effects();
    (com, gfx, c)
}

fn line(c: &Controller, i: usize) -> &str {
    &c.u.lyrics.lyrics.lines[i].text
}

#[test]
fn lookups_follow_the_shown_track() {
    let (_com, gfx, mut c) = setup(PlayStatus::Playing, LayoutKind::Advanced);
    let fx = c.take_effects();
    let jobs = shows(&fx.lyrics);
    assert_eq!(jobs.len(), 1);
    let (seq, title, online) = jobs[0].clone();
    assert_eq!(title, "Harbour Lights");
    assert!(online, "the playing track may ask LRCLIB");
    assert_eq!(c.u.lyrics.content, Content::Searching);
    // Nothing changed: no new lookup.
    assert!(shows(&c.take_effects().lyrics).is_empty());
    // A stale answer is dropped; the current one is shown.
    let key = c.u.lyrics.key.clone();
    c.lyrics_shown(seq - 1, &key, &harbour_lights(), 0);
    assert_eq!(c.u.lyrics.content, Content::Searching);
    c.lyrics_shown(seq, &key, &harbour_lights(), 0);
    assert_eq!(c.u.lyrics.content, Content::Text);
    assert_eq!(c.u.lyrics.label, "synced \u{b7} .lrc");
    let active = c.u.lyrics.active.expect("active line");
    assert_eq!(line(&c, active), "but the tide keeps finding me");
    // The next line starts at 1:24: one second (+5 ms) from 1:23.
    let fx = c.take_effects();
    assert!(
        fx.timers.contains(&(TIMER_LYRICS, Some(1005))),
        "{:?}",
        fx.timers
    );
    let b = c.f.b.expect("layout B");
    assert!(fx.dirty.iter().any(|r| r.intersects(&b.lyrics)));
    // Stopped: the focused track (Paper Boats) is shown, looked up offline.
    c.exec(&gfx, Cmd::Stop);
    let fx = c.take_effects();
    let jobs = shows(&fx.lyrics);
    assert_eq!(jobs.len(), 1);
    assert_eq!((jobs[0].1.as_str(), jobs[0].2), ("Paper Boats", false));
    assert!(fx.timers.contains(&(TIMER_LYRICS, None)));
    assert_eq!(c.u.lyrics.content, Content::Searching);
    c.lyrics_shown(
        jobs[0].0,
        &c.u.lyrics.key.clone(),
        &Resolution {
            outcome: Outcome::NotFound,
            retry_after_s: None,
            error: None,
        },
        0,
    );
    assert_eq!(c.u.lyrics.content, Content::NotFound);
}

#[test]
fn offsets_move_the_active_line_and_are_stored() {
    let (_com, gfx, mut c) = shown(LayoutKind::Advanced);
    let key = c.u.lyrics.key.clone();
    c.exec(&gfx, Cmd::LyricsOffsetUp);
    c.exec(&gfx, Cmd::LyricsOffsetUp);
    let fx = c.take_effects();
    assert_eq!(c.u.lyrics.offset_ms, 1000);
    assert!(fx.lyrics.contains(&LyricsJob::Offset {
        key: key.clone(),
        offset_ms: 1000
    }));
    // 1:23 + 1 s: the lyrics run a second early.
    assert_eq!(
        line(&c, c.u.lyrics.active.expect("active")),
        "Rope on the bollard, a gull on the rail"
    );
    c.exec(&gfx, Cmd::LyricsOffsetReset);
    assert_eq!(c.u.lyrics.offset_ms, 0);
    assert_eq!(
        line(&c, c.u.lyrics.active.expect("active")),
        "but the tide keeps finding me"
    );
    c.exec(&gfx, Cmd::LyricsOffsetDown);
    assert_eq!(c.u.lyrics.offset_ms, -500);
    let fx = c.take_effects();
    assert!(fx.lyrics.contains(&LyricsJob::Offset {
        key: key.clone(),
        offset_ms: 0
    }));
    assert!(fx.lyrics.contains(&LyricsJob::Offset {
        key: key.clone(),
        offset_ms: -500
    }));
    // Save as .lrc / Embed take the offset into `[offset:]` and reset it.
    let text = c.lyrics_export().expect("lyrics");
    assert!(text.contains("[offset:-500]"), "{text}");
    assert!(text.contains("[01:11.00]but the tide keeps finding me"));
    c.lyrics_offset_saved();
    assert_eq!((c.u.lyrics.offset_ms, c.u.lyrics.total_offset()), (0, -500));
    assert!(c
        .take_effects()
        .lyrics
        .contains(&LyricsJob::Offset { key, offset_ms: 0 }));
    // Copy: the lines without times.
    c.exec(&gfx, Cmd::LyricsCopy);
    let copied = c.take_effects().clipboard_text.expect("text");
    assert!(copied.starts_with("Salt on the window"), "{copied}");
    assert!(!copied.contains("[00:"));
}

#[test]
fn wheel_holds_auto_scroll_and_clicks_seek() {
    let (_com, gfx, mut c) = shown(LayoutKind::Advanced);
    let view = c.lyrics_view().expect("panel");
    let auto = c.u.lyrics.scroll;
    let (x, y) = (view.x + 20, view.y + 30);
    c.wheel(&gfx, -120, x, y, Mods::NONE);
    assert_eq!(c.u.lyrics.scroll, auto + 3 * 22, "three lines down");
    // Held for 5 s: position updates do not scroll back…
    advance(1000);
    c.timer(&gfx, TIMER_LYRICS);
    assert_eq!(c.u.lyrics.scroll, auto + 3 * 22);
    // …and the timer comes back when the hold ends (no line changes on the way:
    // the position stays at 1:23 without a backend).
    let fx = c.take_effects();
    assert!(
        fx.timers.contains(&(TIMER_LYRICS, Some(1005))),
        "{:?}",
        fx.timers
    );
    advance(4100);
    c.timer(&gfx, TIMER_LYRICS);
    assert_eq!(c.u.lyrics.scroll, auto);
    // A click on "Harbour lights, harbour lights" (0:52) seeks there.
    let i = 4;
    assert_eq!(line(&c, i), "Harbour lights, harbour lights");
    let ly = view.y + i as i32 * 22 - c.u.lyrics.scroll + 11;
    c.mouse_down(&gfx, MouseButton::Left, x, ly, Mods::NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, x, ly, Mods::NONE);
    assert_eq!(c.m.now.as_ref().map(|n| n.position_ms), Some(52_000));
    assert_eq!(c.u.lyrics.active, Some(i));
}

fn env<'a>(c: &'a Controller, keys: &'a KeyMap) -> MenuEnv<'a> {
    MenuEnv {
        m: &c.m,
        u: &c.u,
        keys,
        always_on_top: false,
        exclusive: false,
        crossfeed: false,
        devices: &[],
        device: None,
        asio: &[],
        asio_device: None,
        can_undo: false,
        can_redo: false,
        lyrics_visible: true,
        sleep_left_ms: None,
        quick_tags: &[],
    }
}

fn enabled(menu: &lorem::ui::menu::Menu) -> Vec<(String, bool)> {
    menu.items
        .iter()
        .filter(|i: &&Item| !i.is_separator())
        .map(|i| (i.label.replace('&', ""), i.enabled))
        .collect()
}

#[test]
fn panel_menu_and_view_options() {
    let (_com, gfx, mut c) = shown(LayoutKind::Advanced);
    let keys = KeyMap::defaults();
    let items = enabled(&menus::lyrics_context(&env(&c, &keys)));
    let names: Vec<&str> = items.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "Offset +0.5 s",
            "Offset \u{2212}0.5 s",
            "Reset offset",
            "Search lyrics\u{2026}",
            "Edit lyrics\u{2026}",
            "Save as .lrc",
            "Embed in tags",
            "Copy",
            "Font size",
            "Alignment",
            "Reload",
        ]
    );
    let off: Vec<&str> = items
        .iter()
        .filter(|(_, e)| !e)
        .map(|(n, _)| n.as_str())
        .collect();
    // No offset to reset yet.
    assert_eq!(off, ["Reset offset"]);
    // Right click on the panel opens it.
    let view = c.lyrics_view().expect("panel");
    c.mouse_down(
        &gfx,
        MouseButton::Right,
        view.x + 5,
        view.bottom() - 5,
        Mods::NONE,
        false,
    );
    c.mouse_up(
        &gfx,
        MouseButton::Right,
        view.x + 5,
        view.bottom() - 5,
        Mods::NONE,
    );
    assert!(c.menu.is_some());
    c.close_menu();
    // Search and Edit open the application's dialogs for the panel's track.
    c.take_effects();
    c.exec(&gfx, Cmd::LyricsSearch);
    c.exec(&gfx, Cmd::LyricsEdit);
    assert_eq!(
        c.take_effects().platform,
        vec![Cmd::LyricsSearch, Cmd::LyricsEdit]
    );
    assert_eq!(
        c.lyrics_query().map(|q| q.title.as_str()),
        Some("Harbour Lights")
    );
    // Font size and alignment go to the settings.
    c.exec(&gfx, Cmd::LyricsFont(2));
    c.exec(&gfx, Cmd::LyricsAlign(1));
    assert!(c.take_effects().save_state);
    let s = c.settings_out(&Settings::default());
    assert_eq!(
        (s.display.lyrics_font, s.display.lyrics_align),
        (LyricsFont::Large, LyricsAlign::Center)
    );
    // Plain lyrics: no offsets.
    c.lyrics_shown(0, "", &harbour_lights(), 0); // stale: ignored
    let plain = Outcome::Found(Found {
        source: LyricsSource::TxtFile,
        synced: false,
        lyrics: lrc::parse("one\ntwo"),
        text: "one\ntwo".into(),
        path: None,
    });
    let key = c.u.lyrics.key.clone();
    c.lyrics_remembered(&key, &plain);
    assert_eq!(c.u.lyrics.label, ".txt");
    let items = enabled(&menus::lyrics_context(&env(&c, &keys)));
    assert!(!items[0].1 && !items[1].1, "offsets need synced lyrics");
    c.exec(&gfx, Cmd::LyricsOffsetUp);
    assert_eq!(c.u.lyrics.offset_ms, 0);
}

#[test]
fn view_lyrics_toggles_the_b_panel_and_the_a_window() {
    let (_com, gfx, mut c) = shown(LayoutKind::Advanced);
    c.exec(&gfx, Cmd::Lyrics);
    let b = c.f.b.expect("layout B");
    assert!(!c.u.b.lyrics_visible);
    assert_eq!(
        (b.lyrics_header.h, b.art.h),
        (0, b.right.h),
        "the art fills the pane"
    );
    assert_eq!(c.lyrics_view(), None);
    assert!(c.take_effects().timers.contains(&(TIMER_LYRICS, None)));
    assert!(!c.state_out(&State::default()).view.lyrics_panel);
    c.exec(&gfx, Cmd::Lyrics);
    assert!(c.u.b.lyrics_visible && c.lyrics_view().is_some());
    // Layout A: View › Lyrics opens the window (the window layer follows the flag).
    c.set_layout(&gfx, LayoutKind::Classic);
    assert_eq!(c.lyrics_view(), None);
    c.exec(&gfx, Cmd::Lyrics);
    assert!(c.env.lyrics_visible);
    assert!(c.state_out(&State::default()).view.lyrics_visible);
    let r = lorem::geom::Rect::new(10, 8, 340, 504);
    c.set_lyrics_window(Some(r));
    assert_eq!(c.lyrics_view(), Some(r));
    let fx = c.take_effects();
    assert!(fx
        .timers
        .iter()
        .any(|t| t.0 == TIMER_LYRICS && t.1.is_some()));
    c.exec(&gfx, Cmd::LyricsOffsetUp);
    assert!(c.take_effects().lyrics_window, "the window repaints");
}

// ----- prefetch (needs a backend that reports positions) ------------------------

#[derive(Default)]
struct Shared {
    position: (u64, u64),
}

struct Fake(Arc<Mutex<Shared>>);

impl Backend for Fake {
    fn play(&mut self, _token: u64, _src: Source, _start_ms: u64, _paused: bool) {}
    fn set_next(&mut self, _next: Option<(u64, Source)>) {}
    fn seek(&mut self, _token: u64, _src: Source, _ms: u64) {}
    fn pause(&mut self, _paused: bool) {}
    fn stop(&mut self) {}
    fn set_volume_db(&mut self, _db: f32) {}
    fn position(&self) -> (u64, u64) {
        self.0.lock().map(|s| s.position).unwrap_or_default()
    }
    fn poll(&mut self) -> Vec<Event> {
        Vec::new()
    }
}

#[test]
fn the_next_track_is_prefetched_ten_seconds_before_the_end() {
    let (_com, gfx, mut c) = setup(PlayStatus::Stopped, LayoutKind::Advanced);
    let shared = Arc::new(Mutex::new(Shared::default()));
    c.player = Player::new(Some(Box::new(Fake(Arc::clone(&shared)))));
    c.exec(&gfx, Cmd::Play); // the focused row: Paper Boats (4:12), then Undertow
    c.take_effects();
    let duration = c.m.now.as_ref().map(|n| n.duration_ms).expect("playing");
    let prefetches = |c: &mut Controller| -> Vec<String> {
        c.take_effects()
            .lyrics
            .into_iter()
            .filter_map(|j| match j {
                LyricsJob::Prefetch { query } => Some(query.title),
                _ => None,
            })
            .collect()
    };
    shared.lock().expect("lock").position = (1, duration - 20_000);
    c.timer(&gfx, TIMER_POSITION);
    assert!(prefetches(&mut c).is_empty(), "20 s before the end");
    shared.lock().expect("lock").position = (1, duration - 9_000);
    c.timer(&gfx, TIMER_POSITION);
    assert_eq!(prefetches(&mut c), ["Undertow"]);
    shared.lock().expect("lock").position = (1, duration - 8_000);
    c.timer(&gfx, TIMER_POSITION);
    assert!(prefetches(&mut c).is_empty(), "once per track");
    let q = Query::default();
    assert_eq!(q.duration_s(), 0);
}
