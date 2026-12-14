//! Listening statistics window (Faz 29): its worker on a real database file (its
//! own connection, off the UI thread), the window command and Play from the
//! window.

use lorem::app::statistics::{Answer, Choice, Group, Job, Request, Worker};
use lorem::library::db::{Db, Listen, Outcome};
use lorem::library::stats::{By, Clock, Date};
use lorem::library::track::TrackInfo;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lorem-listening-stats-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn track(no: u32, title: &str, artist: &str, album: &str) -> TrackInfo {
    TrackInfo {
        path: format!(r"C:\Music\{artist}\{album}\{no:02} {title}.flac"),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        genre: "Indie Rock".into(),
        track_no: no,
        duration_ms: 200_000,
        added: 1_700_000_000,
        ..TrackInfo::default()
    }
}

/// 14 December 2026, 12:00 in UTC+3.
fn clock() -> Clock {
    let offset = 3 * 3600;
    Clock::new(
        Date::new(2026, 12, 14).day_number() * 86_400 + 12 * 3600 - i64::from(offset),
        offset,
    )
}

/// The worker's answers, waited for until `done` says they are all there.
fn wait(w: &Worker, done: impl Fn(&[Answer]) -> bool) -> Vec<Answer> {
    let start = Instant::now();
    let mut out = Vec::new();
    while !done(&out) {
        out.extend(w.take());
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "the worker did not answer: {out:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    out
}

fn has_report(a: &[Answer], want: u64) -> bool {
    a.iter()
        .any(|a| matches!(a, Answer::Report { seq, .. } if *seq == want))
}

fn has_tracks(a: &[Answer], want: u64) -> bool {
    a.iter()
        .any(|a| matches!(a, Answer::Tracks { seq, .. } if *seq == want))
}

#[test]
fn the_worker_reads_reports_and_tracks_from_the_database_file() {
    let dir = scratch("worker");
    let path = dir.join("library.db");
    let c = clock();
    let tracks = vec![
        track(1, "Harbour Lights", "Northern Static", "Low Tide Radio"),
        track(2, "Static Bloom", "Northern Static", "Low Tide Radio"),
        track(1, "Orchard Gate", "Mara Velden", "Glass Orchard"),
    ];
    {
        let mut db = Db::open(&path).expect("db");
        db.upsert_tracks(&tracks, true).expect("tracks");
        // Harbour Lights three times (once only partly), Orchard Gate once, a
        // skip of Static Bloom; one listen of Orchard Gate a month ago.
        let rows = [
            (0, Outcome::Completed, 1),
            (0, Outcome::Completed, 2),
            (0, Outcome::Partial, 3),
            (2, Outcome::Completed, 4),
            (1, Outcome::Skipped, 5),
            (2, Outcome::Completed, 31),
        ];
        for (i, outcome, days) in rows {
            let listened_ms = match outcome {
                Outcome::Completed => 200_000,
                Outcome::Partial => 80_000,
                Outcome::Skipped => 5_000,
            };
            let l = Listen {
                key: tracks[i].key(),
                started: c.now - days * 86_400,
                listened_ms,
                duration_ms: 200_000,
                outcome,
            };
            db.record_listen(&l).expect("listen");
            if outcome == Outcome::Completed {
                db.record_play(&l.key, l.started).expect("play");
            }
        }
    }

    let w = Worker::start(Some(path.clone()), None, 1);
    // Two reports asked for at once: the newer one is answered for sure.
    for (seq, choice) in [(1, Choice::AllTime), (2, Choice::Week)] {
        w.send(Job::Report(Request {
            seq,
            choice,
            by: By::Listens,
            clock: c,
        }));
    }
    w.send(Job::Tracks {
        seq: 9,
        group: Group::Artist("northern static".into()),
        name: "Northern Static".into(),
        now: c.now,
    });
    let answers = wait(&w, |a| has_report(a, 2) && has_tracks(a, 9));
    for a in answers {
        match a {
            Answer::Report { seq: 2, result } => {
                let r = result.expect("report");
                assert_eq!(r.history, 6);
                assert_eq!(r.choice, Choice::Week);
                let s = r.summary;
                assert_eq!((s.totals.listens, s.totals.skips), (4, 1));
                assert_eq!((s.tracks, s.artists, s.albums, s.active_days), (2, 2, 2, 4));
                assert_eq!(s.totals.listened_ms, 3 * 200_000 + 80_000 + 5_000);
                let names: Vec<&str> = r.artists.iter().map(|a| a.name.as_str()).collect();
                assert_eq!(names, ["Northern Static", "Mara Velden"]);
                assert_eq!(r.tracks[0].name, "Harbour Lights");
                assert_eq!(
                    r.track_rows[0].as_ref().map(|t| t.title.as_str()),
                    Some("Harbour Lights")
                );
                assert_eq!(r.skipped[0].name, "Static Bloom");
                assert_eq!(r.timeline.len(), 7);
                assert_eq!(r.timeline.iter().map(|b| b.totals.listens).sum::<u64>(), 4);
                assert_eq!(r.weekdays.iter().map(|t| t.listens).sum::<u64>(), 4);
                assert_eq!(r.hours.iter().map(|t| t.skips).sum::<u64>(), 1);
                assert!(r.forgotten.is_empty());
            }
            Answer::Report { seq: 1, result } => {
                let r = result.expect("all time");
                assert_eq!(r.summary.totals.listens, 5);
            }
            Answer::Tracks {
                seq: 9,
                name,
                result,
            } => {
                assert_eq!(name, "Northern Static");
                let titles: Vec<String> = result
                    .expect("tracks")
                    .into_iter()
                    .map(|t| t.title)
                    .collect();
                assert_eq!(titles, ["Harbour Lights", "Static Bloom"]);
            }
            other => panic!("unexpected answer {other:?}"),
        }
    }
    // Closing the window drops the worker: its thread ends.
    drop(w);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_a_library_or_a_readable_database_the_report_says_so() {
    let c = clock();
    let ask = |w: &Worker| {
        w.send(Job::Report(Request {
            seq: 1,
            choice: Choice::Month,
            by: By::Time,
            clock: c,
        }));
    };
    // No library: an empty database in memory, so the window's empty state.
    let w = Worker::start(None, None, 1);
    ask(&w);
    match wait(&w, |a| has_report(a, 1)).pop() {
        Some(Answer::Report { result, .. }) => {
            let r = result.expect("empty report");
            assert_eq!(r.history, 0);
            assert!(r.is_empty() && r.recent.is_empty());
        }
        other => panic!("unexpected answer {other:?}"),
    }
    drop(w);
    // A database that cannot be opened (its folder is a file): an error.
    let dir = scratch("unreadable");
    let file = dir.join("not a folder");
    std::fs::write(&file, b"x").expect("file");
    let w = Worker::start(Some(file.join("library.db")), None, 1);
    ask(&w);
    match wait(&w, |a| has_report(a, 1)).pop() {
        Some(Answer::Report { result, .. }) => assert!(result.is_err()),
        other => panic!("unexpected answer {other:?}"),
    }
    drop(w);
    let _ = std::fs::remove_dir_all(&dir);
}

mod window {
    use lorem::app::commands::Cmd;
    use lorem::app::controller::{Controller, LIBRARY_SELECTION};
    use lorem::app::model::{Model, PlayStatus};
    use lorem::library::track::TrackInfo;
    use lorem::sys::com::ComGuard;
    use lorem::sys::d2d::Gfx;
    use lorem::ui::state::UiState;
    use lorem::ui::theme::{SystemTheme, ThemeMode};

    fn controller(gfx: &Gfx) -> Controller {
        let m = Model::demo(PlayStatus::Stopped);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(gfx, 1280, 769);
        c.take_effects();
        c
    }

    #[test]
    fn listening_statistics_is_a_window_command() {
        let com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        c.exec(&gfx, Cmd::ListeningStats);
        assert_eq!(c.take_effects().platform, vec![Cmd::ListeningStats]);
        assert_eq!(
            Cmd::from_id("library.statistics"),
            Some(Cmd::ListeningStats)
        );
        assert_eq!(Cmd::ListeningStats.id(), Some("library.statistics"));
        drop(com);
    }

    #[test]
    fn play_fills_library_selection_and_starts_at_the_chosen_track() {
        let com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let mut c = controller(&gfx);
        let tracks: Vec<TrackInfo> =
            c.m.store
                .iter()
                .filter(|t| t.album == "Glass Orchard")
                .map(|t| (**t).clone())
                .collect();
        assert!(tracks.len() > 3);
        let tabs = c.m.playlists.len();
        c.play_tracks(&gfx, tracks.clone(), 2);
        assert_eq!(c.m.playlists.len(), tabs + 1);
        let active = c.m.active_playlist().expect("active playlist");
        assert_eq!(active.name, LIBRARY_SELECTION);
        assert_eq!(active.len(), tracks.len());
        let now = c.m.now.as_ref().expect("playing");
        assert_eq!(now.item, Some(2));
        assert_eq!(now.info.title, tracks[2].title);
        // Again, starting past the end: the same playlist, its last track.
        c.play_tracks(&gfx, tracks.clone(), 99);
        assert_eq!(c.m.playlists.len(), tabs + 1);
        assert_eq!(
            c.m.now.as_ref().and_then(|n| n.item),
            Some(tracks.len() - 1)
        );
        // Nothing to play changes nothing.
        c.play_tracks(&gfx, Vec::new(), 0);
        assert_eq!(c.m.active_playlist().map(|p| p.len()), Some(tracks.len()));
        drop(com);
    }
}
