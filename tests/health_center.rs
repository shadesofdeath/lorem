//! Library health center (Faz 23): the file check on real files, its cache
//! across runs, and the window command.

use lorem::app::health::{self, CheckEvent, FileCheck, FileProblem, Results, SpectrumResult};
use lorem::audio::fixtures::{self, Pcm};
use lorem::library::track::TrackInfo;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("lorem-health-center-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Waits for the check to finish and returns its file results.
fn run(check: &FileCheck) -> (Results, bool) {
    let start = Instant::now();
    let mut out = Results::new();
    loop {
        for e in check.take() {
            match e {
                CheckEvent::File { key, result } => {
                    out.insert(key, result);
                }
                CheckEvent::Progress { done, total } => assert!(done <= total),
                CheckEvent::Done { stopped } => return (out, stopped),
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "the file check did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn track(path: &Path, title: &str, no: u32) -> TrackInfo {
    TrackInfo {
        path: path.to_string_lossy().into_owned(),
        title: title.into(),
        artist: "Northern Static".into(),
        album: "Low Tide Radio".into(),
        track_no: no,
        lossless: true,
        ..TrackInfo::default()
    }
}

#[test]
fn file_checks_find_broken_files_and_remember_the_rest() {
    let dir = scratch("check");
    let rate = 44_100;
    // Over 6 s: the dynamic range meter needs two 3 s blocks.
    let samples = fixtures::sweep(rate, 2, rate as usize * 7, 0.5);
    let good = dir.join("01 Harbour Lights.flac");
    fixtures::write_flac(&good, rate, 2, Pcm::I16, &samples).expect("flac");
    let wav = dir.join("02 Static Bloom.wav");
    fixtures::write_wav(&wav, rate, 2, Pcm::I16, &samples).expect("wav");
    // Cut in the middle of the audio: the reader runs out early.
    let cut = dir.join("03 Paper Boats.wav");
    let bytes = std::fs::read(&wav).expect("read wav");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).expect("write cut");
    let junk = dir.join("04 Undertow.flac");
    std::fs::write(&junk, b"not audio at all, just some text in a file").expect("junk");
    let tracks = vec![
        track(&good, "Harbour Lights", 1),
        track(&wav, "Static Bloom", 2),
        track(&cut, "Paper Boats", 3),
        track(&junk, "Undertow", 4),
    ];

    let paths = health::unchecked(&tracks, &Results::new());
    assert_eq!(paths.len(), 4);
    let cache = dir.join("cache").join("health.tsv");
    let check = FileCheck::start(paths, Results::new(), Some(cache.clone()), 2, None);
    let (results, stopped) = run(&check);
    drop(check);
    assert!(!stopped);
    assert_eq!(results.len(), 4);
    let get = |p: &Path| &results[&health::path_key(&p.to_string_lossy())];

    let g = get(&good);
    assert_eq!(g.problem, None, "{g:?}");
    assert!(g.dr.is_some(), "{g:?}");
    assert!(!g.md5_mismatch, "the fixture stores no checksum");
    assert_eq!(get(&wav).problem, None);
    assert!(
        matches!(get(&cut).problem, Some(FileProblem::Damaged { .. })),
        "{:?}",
        get(&cut)
    );
    assert!(
        matches!(get(&junk).problem, Some(FileProblem::Unreadable(_))),
        "{:?}",
        get(&junk)
    );
    assert_eq!(get(&junk).spectrum, SpectrumResult::NotChecked);

    // The findings: two broken files, one row each.
    let quick = health::quick_checks(&tracks, &mut |_, _| true);
    let all = health::findings(&tracks, &quick, &results);
    let broken: Vec<&Vec<usize>> = all
        .iter()
        .filter(|f| f.category == health::Category::Broken)
        .map(|f| &f.tracks)
        .collect();
    assert_eq!(broken, [&vec![2], &vec![3]]);

    // The next run reads the cache: nothing to check until a file changes.
    let known = health::load_cache(&cache, &mut |k| health::file_stamp(Path::new(k)));
    assert_eq!(known.len(), 4);
    assert!(health::unchecked(&tracks, &known).is_empty());
    std::fs::write(&junk, b"changed, and still not audio").expect("rewrite");
    let known = health::load_cache(&cache, &mut |k| health::file_stamp(Path::new(k)));
    assert_eq!(
        health::unchecked(&tracks, &known),
        [junk.to_string_lossy().into_owned()]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stopping_a_check_keeps_what_was_checked() {
    let dir = scratch("stop");
    let rate = 44_100;
    let samples = fixtures::sweep(rate, 2, rate as usize * 2, 0.5);
    let mut paths = Vec::new();
    for i in 0..12 {
        let p = dir.join(format!("{i:02}.flac"));
        fixtures::write_flac(&p, rate, 2, Pcm::I16, &samples).expect("flac");
        paths.push(p.to_string_lossy().into_owned());
    }
    let cache = dir.join("health.tsv");
    let check = FileCheck::start(paths, Results::new(), Some(cache.clone()), 1, None);
    check.stop();
    assert!(check.stopping());
    let (results, stopped) = run(&check);
    drop(check);
    assert!(stopped);
    assert!(results.len() < 12, "{}", results.len());
    // The cache holds exactly the files that were checked.
    let known = health::load_cache(&cache, &mut |k| health::file_stamp(Path::new(k)));
    assert_eq!(known, results);
    let _ = std::fs::remove_dir_all(&dir);
}

mod window {
    use lorem::app::commands::Cmd;
    use lorem::app::controller::Controller;
    use lorem::app::model::{Model, PlayStatus};
    use lorem::ui::state::UiState;
    use lorem::ui::theme::{SystemTheme, ThemeMode};

    #[test]
    fn the_health_center_is_a_window_command() {
        let com = lorem::sys::com::ComGuard::mta();
        let gfx = lorem::sys::d2d::Gfx::new().expect("gfx");
        let m = Model::demo(PlayStatus::Stopped);
        let u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(m, u);
        c.layout(&gfx, 1280, 769);
        c.take_effects();
        c.exec(&gfx, Cmd::HealthCenter);
        assert_eq!(c.take_effects().platform, vec![Cmd::HealthCenter]);
        assert_eq!(
            Cmd::from_id("library.health_center"),
            Some(Cmd::HealthCenter)
        );
        assert_eq!(Cmd::HealthCenter.id(), Some("library.health_center"));
        drop(com);
    }
}
