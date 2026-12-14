//! Faz 44: BPM and key analysis on synthesized signals — click tracks and drum
//! patterns at known tempos, chord progressions and melodies in known keys — and the
//! analysis job (progress, results, silence, cancelling).

use lorem::audio::bpmkey::{self, Analysis, ANALYSIS_RATE};
use lorem::audio::fixtures::{write_flac, write_wav, Pcm};
use lorem::audio::{keydetect, tempo};
use lorem::library::musickey::Key;
use std::f32::consts::TAU;
use std::path::PathBuf;

const RATE: u32 = 44_100;

/// Deterministic noise in −1…1.
struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

/// Adds `sound` into `out` at `at` seconds.
fn mix(out: &mut [f32], at: f64, sound: &[f32]) {
    let start = (at * f64::from(RATE)).round() as usize;
    for (o, s) in out.iter_mut().skip(start).zip(sound) {
        *o += s;
    }
}

fn click() -> Vec<f32> {
    let mut n = Noise(7);
    (0..(RATE / 50) as usize)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let env = (-t * 300.0).exp();
            0.6 * env * ((TAU * 1500.0 * t).sin() * 0.7 + n.next() * 0.3)
        })
        .collect()
}

fn kick() -> Vec<f32> {
    let mut phase = 0.0f32;
    (0..(RATE as f32 * 0.25) as usize)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let f = 45.0 + 100.0 * (-t * 30.0).exp();
            phase += TAU * f / RATE as f32;
            0.8 * (-t * 12.0).exp() * phase.sin()
        })
        .collect()
}

fn snare() -> Vec<f32> {
    let mut n = Noise(99);
    (0..(RATE as f32 * 0.15) as usize)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let env = (-t * 25.0).exp();
            env * (0.45 * n.next() + 0.25 * (TAU * 190.0 * t).sin())
        })
        .collect()
}

fn hihat() -> Vec<f32> {
    let mut n = Noise(1234);
    let mut prev = 0.0;
    (0..(RATE as f32 * 0.04) as usize)
        .map(|i| {
            let t = i as f32 / RATE as f32;
            let x = n.next();
            // First difference: a crude high-pass.
            let hp = x - prev;
            prev = x;
            0.12 * (-t * 90.0).exp() * hp
        })
        .collect()
}

fn click_track(bpm: f64, secs: f64) -> Vec<f32> {
    let mut out = vec![0.0; (secs * f64::from(RATE)) as usize];
    let c = click();
    let beat = 60.0 / bpm;
    let mut t = 0.1;
    let mut i = 0;
    while t < secs {
        // Accented downbeats, as a metronome plays them.
        let gain = if i % 4 == 0 { 1.0 } else { 0.6 };
        let s: Vec<f32> = c.iter().map(|v| v * gain).collect();
        mix(&mut out, t, &s);
        t += beat;
        i += 1;
    }
    out
}

/// Kick on 1 and 3, snare on 2 and 4, hi-hat on every eighth; `breakbeat` moves the
/// second kick to the "and" of 3 (a drum-and-bass figure).
fn drum_pattern(bpm: f64, secs: f64, breakbeat: bool) -> Vec<f32> {
    let mut out = vec![0.0; (secs * f64::from(RATE)) as usize];
    let (k, s, h) = (kick(), snare(), hihat());
    let beat = 60.0 / bpm;
    let mut bar = 0.05;
    while bar < secs {
        mix(&mut out, bar, &k);
        mix(&mut out, bar + beat, &s);
        mix(
            &mut out,
            bar + if breakbeat { 2.5 * beat } else { 2.0 * beat },
            &k,
        );
        mix(&mut out, bar + 3.0 * beat, &s);
        for e in 0..8 {
            mix(&mut out, bar + e as f64 * beat / 2.0, &h);
        }
        bar += 4.0 * beat;
    }
    out
}

/// Kick on every beat, snare (clap) on 2 and 4, hi-hat on the off-beats.
fn four_on_the_floor(bpm: f64, secs: f64) -> Vec<f32> {
    let mut out = vec![0.0; (secs * f64::from(RATE)) as usize];
    let (k, s, h) = (kick(), snare(), hihat());
    let beat = 60.0 / bpm;
    let mut t = 0.05;
    let mut i = 0;
    while t < secs {
        mix(&mut out, t, &k);
        if i % 2 == 1 {
            mix(&mut out, t, &s);
        }
        mix(&mut out, t + beat / 2.0, &h);
        t += beat;
        i += 1;
    }
    out
}

fn assert_bpm(found: Option<f64>, want: f64, what: &str) {
    let found = found.unwrap_or_else(|| panic!("{what}: no tempo"));
    assert!(
        (found - want).abs() <= 1.0,
        "{what}: found {found} BPM, want {want}"
    );
}

#[test]
fn click_tracks_at_known_tempos() {
    for bpm in [90.0, 120.0, 128.0, 174.0] {
        let a = bpmkey::analyze(&click_track(bpm, 30.0), RATE);
        assert_bpm(a.bpm, bpm, &format!("click {bpm}"));
    }
}

#[test]
fn drum_patterns_at_known_tempos() {
    for bpm in [90.0, 120.0, 128.0, 174.0] {
        let a = bpmkey::analyze(&drum_pattern(bpm, 30.0, false), RATE);
        assert_bpm(a.bpm, bpm, &format!("drums {bpm}"));
    }
    for bpm in [124.0, 128.0, 140.0] {
        let a = bpmkey::analyze(&four_on_the_floor(bpm, 30.0), RATE);
        assert_bpm(a.bpm, bpm, &format!("four on the floor {bpm}"));
    }
    let a = bpmkey::analyze(&drum_pattern(174.0, 30.0, true), RATE);
    assert_bpm(a.bpm, 174.0, "breakbeat 174");
    // Fractional tempos keep their decimal.
    let a = bpmkey::analyze(&drum_pattern(124.5, 40.0, false), RATE);
    assert_bpm(a.bpm, 124.5, "drums 124.5");
    let bpm = a.bpm.expect("bpm");
    assert!((bpm - 124.5).abs() <= 0.3, "{bpm}");
}

/// A tone with partials 1, ½, ⅓, ¼ and a soft attack and release.
fn tone(out: &mut [f32], at: f64, dur: f64, midi: f64, amp: f32) {
    let f = 440.0 * 2f64.powf((midi - 69.0) / 12.0);
    let start = (at * f64::from(RATE)) as usize;
    let len = (dur * f64::from(RATE)) as usize;
    for i in 0..len {
        let Some(o) = out.get_mut(start + i) else {
            break;
        };
        let t = i as f64 / f64::from(RATE);
        let env = (t / 0.02).min(1.0) * ((dur - t) / 0.05).clamp(0.0, 1.0);
        let mut v = 0.0;
        for h in 1..=4 {
            v += (TAU as f64 * f * h as f64 * t).sin() / h as f64;
        }
        *o += amp * (env * v) as f32;
    }
}

/// Chords (MIDI notes) one after another, `secs` each, repeated to fill `total`.
fn progression(chords: &[&[i32]], secs: f64, total: f64) -> Vec<f32> {
    let mut out = vec![0.0; (total * f64::from(RATE)) as usize];
    let mut t = 0.0;
    let mut i = 0;
    while t + secs <= total {
        for &n in chords[i % chords.len()] {
            tone(&mut out, t, secs, f64::from(n), 0.12);
        }
        t += secs;
        i += 1;
    }
    out
}

/// Triad on `root` (MIDI) with the bass an octave below.
fn triad(root: i32, minor: bool) -> Vec<i32> {
    let third = if minor { 3 } else { 4 };
    vec![root - 12, root, root + third, root + 7]
}

fn key_of(samples: &[f32]) -> Key {
    bpmkey::analyze(samples, RATE).key.expect("key")
}

#[test]
fn chord_progressions_in_known_keys() {
    // I–IV–V–I in C major.
    let c = triad(60, false);
    let f = triad(65, false);
    let g = triad(67, false);
    let samples = progression(&[&c, &f, &g, &c], 1.0, 16.0);
    assert_eq!(key_of(&samples), Key::parse("C").expect("key"));
    // i–iv–V–i in A minor (the dominant has G♯).
    let am = triad(57, true);
    let dm = triad(62, true);
    let e = triad(64, false);
    let samples = progression(&[&am, &dm, &e, &am], 1.0, 16.0);
    assert_eq!(key_of(&samples), Key::parse("Am").expect("key"));
    // The same progressions transposed through other keys.
    for shift in [2, 5, 7, -3, 6] {
        let major: Vec<Vec<i32>> = [0, 5, 7, 0]
            .iter()
            .map(|d| triad(60 + shift + d, false))
            .collect();
        let refs: Vec<&[i32]> = major.iter().map(Vec::as_slice).collect();
        let want = Key::new(shift.rem_euclid(12) as u8, false);
        assert_eq!(
            key_of(&progression(&refs, 1.0, 16.0)),
            want,
            "{}",
            want.short()
        );
        let minor: Vec<Vec<i32>> = [(0, true), (5, true), (7, false), (0, true)]
            .iter()
            .map(|(d, m)| triad(57 + shift + d, *m))
            .collect();
        let refs: Vec<&[i32]> = minor.iter().map(Vec::as_slice).collect();
        let want = Key::new((9 + shift).rem_euclid(12) as u8, true);
        assert_eq!(
            key_of(&progression(&refs, 1.0, 16.0)),
            want,
            "{}",
            want.short()
        );
    }
}

/// Drums alone, clicks without pitch and noise have no key to report.
#[test]
fn unpitched_audio_has_no_key() {
    assert_eq!(
        keydetect::estimate(&drum_pattern(128.0, 30.0, false), RATE),
        None
    );
    assert_eq!(
        keydetect::estimate(&four_on_the_floor(124.0, 30.0), RATE),
        None
    );
    let mut n = Noise(12345);
    let noise: Vec<f32> = (0..RATE as usize * 20).map(|_| n.next() * 0.3).collect();
    assert_eq!(keydetect::estimate(&noise, RATE), None);
}

#[test]
fn melody_and_drums_together() {
    // A G major scale melody over G–C–D–G chords, with drums at 128 BPM.
    let mut samples = drum_pattern(128.0, 24.0, false);
    let chords = progression(
        &[
            &triad(55, false),
            &triad(60, false),
            &triad(62, false),
            &triad(55, false),
        ],
        1.875,
        24.0,
    );
    for (s, c) in samples.iter_mut().zip(&chords) {
        *s += c;
    }
    let scale = [67, 69, 71, 72, 74, 76, 78, 79];
    let mut t = 0.0;
    let mut i = 0;
    while t < 23.0 {
        tone(&mut samples, t, 0.45, f64::from(scale[i % 8]), 0.1);
        t += 0.46875;
        i += 1;
    }
    let a = bpmkey::analyze(&samples, RATE);
    assert_bpm(a.bpm, 128.0, "melody 128");
    assert_eq!(a.key, Key::parse("G"));
}

#[test]
fn analysis_of_files_and_regions() {
    let dir = std::env::temp_dir().join(format!("lorem-bpmkey-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    // Stereo FLAC: resampled and downmixed.
    let mono = {
        let mut s = drum_pattern(120.0, 20.0, false);
        let c = progression(
            &[
                &triad(57, true),
                &triad(62, true),
                &triad(64, false),
                &triad(57, true),
            ],
            1.0,
            20.0,
        );
        for (a, b) in s.iter_mut().zip(&c) {
            *a += b;
        }
        s
    };
    let stereo: Vec<f32> = mono.iter().flat_map(|&v| [v * 0.5, v * 0.5]).collect();
    let flac = dir.join("a.flac");
    write_flac(&flac, RATE, 2, Pcm::I16, &stereo).expect("flac");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let a = bpmkey::analyze_file(&flac, 0, None, &cancel).expect("analysis");
    assert_bpm(a.bpm, 120.0, "flac");
    assert_eq!(a.key, Key::parse("Am"));
    // A region: the second half only.
    let a = bpmkey::analyze_file(&flac, 10_000, Some(20_000), &cancel).expect("region");
    assert_bpm(a.bpm, 120.0, "region");
    // Silence is an error; so is a cancelled analysis.
    let quiet = dir.join("quiet.wav");
    write_wav(&quiet, ANALYSIS_RATE, 1, Pcm::I16, &vec![0.0; 11025 * 5]).expect("wav");
    assert!(bpmkey::analyze_file(&quiet, 0, None, &cancel).is_err());
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(bpmkey::analyze_file(&flac, 0, None, &cancel).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn analyzers_take_any_block_size() {
    let samples = drum_pattern(90.0, 20.0, false);
    let whole = bpmkey::analyze(&samples, RATE);
    let mut out = Vec::new();
    let mut rs =
        lorem::audio::dsp::resample::Resampler::new(RATE, ANALYSIS_RATE, 1).expect("resampler");
    rs.process(&samples, &mut out);
    rs.finish(&mut out);
    let mut a = bpmkey::Analyzer::new();
    for chunk in out.chunks(777) {
        a.push(chunk);
    }
    assert_eq!(a.finish(), whole);
    assert_eq!(
        tempo::estimate(&out, ANALYSIS_RATE),
        whole.bpm,
        "tempo alone"
    );
    assert_eq!(
        keydetect::estimate(&out, ANALYSIS_RATE).map(|(k, _)| k),
        whole.key
    );
    let _: Analysis = whole;
}

/// Speed in a release build: `cargo test --release --test bpmkey -- --ignored
/// --nocapture`.
#[test]
#[ignore]
fn speed_per_track_minute() {
    let dir = std::env::temp_dir().join(format!("lorem-bpmkey-speed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let secs = 180.0;
    let mono = drum_pattern(128.0, secs, false);
    let stereo: Vec<f32> = mono.iter().flat_map(|&v| [v * 0.5, v * 0.5]).collect();
    let paths: Vec<PathBuf> = vec![dir.join("s.flac"), dir.join("s.wav")];
    write_flac(&paths[0], RATE, 2, Pcm::I16, &stereo).expect("flac");
    write_wav(&paths[1], RATE, 2, Pcm::I16, &stereo).expect("wav");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for p in &paths {
        let t = std::time::Instant::now();
        let a = bpmkey::analyze_file(p, 0, None, &cancel).expect("analysis");
        let el = t.elapsed().as_secs_f64();
        println!(
            "{}: {:.3} s for {:.0} s of audio = {:.3} s per track-minute ({:?})",
            p.display(),
            el,
            secs,
            el / (secs / 60.0),
            a
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The analysis results go to the tags the brief names: `TBPM` and `TKEY` in
/// ID3v2, `BPM` and `INITIALKEY` in Vorbis comments, the iTunes freeform atoms in
/// MP4; the reading puts them back into the library's fields.
#[test]
fn tempo_and_key_tags_round_trip() {
    use lofty::file::AudioFile;
    use lofty::tag::TagExt;
    use lorem::audio::fixtures;
    use lorem::tags::read::read;
    use lorem::tags::write::{self, Edit};
    let dir = std::env::temp_dir().join(format!("lorem-bpmkey-tags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let mp3 = dir.join("a.mp3");
    fixtures::write_mp3_silent(&mp3, 2, 10).expect("mp3");
    let flac = dir.join("b.flac");
    write_flac(&flac, 44_100, 2, Pcm::I16, &[0.0; 8820]).expect("flac");
    let opus = dir.join("c.opus");
    fixtures::write_opus_silent(&opus, 2, 10).expect("opus");
    let m4a = dir.join("d.m4a");
    fixtures::write_m4a_stub(&m4a, 44_100, 2, 43).expect("m4a");
    let key = Key::parse("F#m").expect("key");
    for (path, notation) in [
        (&mp3, lorem::config::settings::KeyNotation::Standard),
        (&flac, lorem::config::settings::KeyNotation::Camelot),
        (&opus, lorem::config::settings::KeyNotation::OpenKey),
        (&m4a, lorem::config::settings::KeyNotation::Standard),
    ] {
        let edits = [
            Edit::Set {
                name: "BPM".into(),
                values: vec![bpmkey::bpm_tag_text(127.6, path)],
            },
            Edit::Set {
                name: "INITIALKEY".into(),
                values: vec![key.tag_text(notation)],
            },
        ];
        write::write(path, &edits).expect("write");
        let t = read(path).expect("read");
        let want = if path == &flac || path == &opus {
            127.6
        } else {
            128.0
        };
        assert_eq!(t.bpm, Some(want), "{}", path.display());
        // Whatever the notation written, the library keeps the standard form.
        assert_eq!(t.key, "F#m", "{}", path.display());
    }
    // The frames and comments themselves.
    let f = lofty::mpeg::MpegFile::read_from(
        &mut std::fs::File::open(&mp3).expect("open"),
        lofty::config::ParseOptions::new(),
    )
    .expect("parse mp3");
    let id3 = f.id3v2().expect("id3v2");
    let frame = |id: &'static str| {
        id3.get_text(&lofty::id3::v2::FrameId::Valid(std::borrow::Cow::Borrowed(
            id,
        )))
        .map(str::to_string)
    };
    assert_eq!(frame("TBPM").as_deref(), Some("128"));
    assert_eq!(frame("TKEY").as_deref(), Some("F#m"));
    assert!(!id3.is_empty());
    let f = lofty::flac::FlacFile::read_from(
        &mut std::fs::File::open(&flac).expect("open"),
        lofty::config::ParseOptions::new(),
    )
    .expect("parse flac");
    let vc = f.vorbis_comments().expect("comments");
    assert_eq!(vc.get("BPM"), Some("127.6"));
    assert_eq!(vc.get("INITIALKEY"), Some("11A"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The job (Faz 44): every file's result in order, progress up to the total, a
/// silent file and a missing file skipped with their reason; a dropped job stops.
#[test]
fn analysis_job_reports_progress_and_results() {
    use lorem::app::bpmscan::{BpmEvent, BpmFile, BpmScan};
    use std::time::{Duration, Instant};
    let dir = std::env::temp_dir().join(format!("lorem-bpmkey-job-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let drums = dir.join("drums.wav");
    write_wav(&drums, RATE, 1, Pcm::I16, &four_on_the_floor(128.0, 20.0)).expect("wav");
    let silent = dir.join("silent.wav");
    write_wav(&silent, RATE, 1, Pcm::I16, &vec![0.0; RATE as usize * 5]).expect("wav");
    let file = |p: &PathBuf| BpmFile {
        path: p.to_string_lossy().into_owned(),
        start_ms: 0,
        end_ms: None,
    };
    let missing = BpmFile {
        path: dir.join("gone.flac").to_string_lossy().into_owned(),
        start_ms: 0,
        end_ms: None,
    };
    let scan = BpmScan::start(vec![file(&drums), file(&silent), missing], None);
    let start = Instant::now();
    let mut progress = Vec::new();
    let mut seen = Vec::new();
    let results = loop {
        let mut done = None;
        for e in scan.take() {
            match e {
                BpmEvent::Progress { done, total, last } => {
                    progress.push((done, total));
                    seen.extend(last.map(|(i, _)| i));
                }
                BpmEvent::Done { results } => done = Some(results),
            }
        }
        if let Some(r) = done {
            break r;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "analysis timed out"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(progress.first(), Some(&(0, 3)));
    assert_eq!(progress.last(), Some(&(3, 3)));
    seen.sort_unstable();
    assert_eq!(seen, [0, 1, 2]);
    assert_eq!(results.len(), 3);
    assert_bpm(results[0].as_ref().expect("drums").bpm, 128.0, "job");
    assert!(
        matches!(&results[1], Err(e) if e == "silence"),
        "{:?}",
        results[1]
    );
    assert!(results[2].is_err(), "{:?}", results[2]);
    // A job dropped while it runs stops (the drop waits for its threads).
    let long = dir.join("long.wav");
    write_wav(&long, RATE, 1, Pcm::I16, &four_on_the_floor(128.0, 120.0)).expect("wav");
    let scan = BpmScan::start((0..8).map(|_| file(&long)).collect(), None);
    let t = Instant::now();
    drop(scan);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}
