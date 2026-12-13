//! The engine rendering through a simulated exclusive-mode device (README §8.1): no
//! audio device is opened and nothing is heard. The device bytes are captured and
//! compared with the source integers.

use lorem::audio::dsp::convert::SampleFormat;
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{quantize, sweep, write_wav, Pcm};
use lorem::audio::output::{device_samples, OutFormat, OutputKind, SimDevice};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-out-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

/// Polls until `done` matches an event (or panics after 20 s).
fn run_until(e: &mut Engine, done: impl Fn(&Event) -> bool) {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        let evs = e.poll();
        let hit = evs.iter().any(&done);
        all.extend(evs);
        if hit {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout; events: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Writes half a second of a quantized stereo sweep as a `pcm` WAV in `dir`.
fn tone(dir: &Path, rate: u32, pcm: Pcm) -> (PathBuf, Vec<f32>) {
    let signal: Vec<f32> = sweep(rate, 2, rate as usize / 2, 0.8)
        .into_iter()
        .map(|s| quantize(s, pcm))
        .collect();
    let path = dir.join("tone.wav");
    write_wav(&path, rate, 2, pcm, &signal).expect("write");
    (path, signal)
}

/// Plays a `pcm` WAV through a capturing simulated device that only takes 32-bit
/// integer samples (never dithered) and returns (source integers, device integers).
fn render(name: &str, pcm: Pcm, bits: u32) -> (Vec<i32>, Vec<i32>) {
    let dir = temp_dir(name);
    let rate = 44100u32;
    let (path, signal) = tone(&dir, rate, pcm);
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Simulated(SimDevice {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        formats: vec![(rate, SampleFormat::I32)],
        sink: Some(Arc::clone(&sink)),
    });
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let bytes = sink.lock().expect("sink").clone();
    let scale = f64::from(1u32 << (bits - 1));
    let source = signal
        .iter()
        .map(|&s| (f64::from(s) * scale).round() as i32)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    (source, device_samples(&bytes, SampleFormat::I32))
}

#[test]
fn sixteen_bit_file_reaches_a_32_bit_exclusive_device_bit_exact() {
    let (source, device) = render("i16", Pcm::I16, 16);
    assert_eq!(device.len(), source.len(), "no frame lost or added");
    let first_diff = source.iter().zip(&device).position(|(s, d)| s << 16 != *d);
    assert_eq!(first_diff, None);
}

#[test]
fn twenty_four_bit_file_reaches_a_32_bit_exclusive_device_bit_exact() {
    let (source, device) = render("i24", Pcm::I24, 24);
    assert_eq!(device.len(), source.len(), "no frame lost or added");
    let first_diff = source.iter().zip(&device).position(|(s, d)| s << 8 != *d);
    assert_eq!(first_diff, None);
}

/// The paced capture runs the engine against the wall clock like a real device
/// (underruns padded with silence) and still records what it plays. It waits for the
/// recording rather than `Event::Ended`: the engine does not end the last track on a
/// paced output yet (trailing silence counts as unheard audio).
#[test]
fn paced_capture_runs_the_engine_in_real_time() {
    let dir = temp_dir("paced");
    let rate = 44100u32;
    let (path, signal) = tone(&dir, rate, Pcm::I16);
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::PacedCapture {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    // Silence padding may sit anywhere, so compare the sounding samples; only the
    // second half, so a fade at the start would not matter.
    let sounding = |v: &[f32]| v.iter().copied().filter(|&s| s != 0.0).collect::<Vec<_>>();
    let want = sounding(&signal);
    let tail = &want[want.len() / 2..];
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    let start = Instant::now();
    e.play(1, Source::file(&path), 0, false);
    let recorded = loop {
        let _ = e.poll();
        let recorded = sink.lock().expect("sink").clone();
        let got = sounding(&recorded);
        if got.ends_with(tail) {
            break recorded;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout; {} of {} sounding samples recorded",
            got.len(),
            want.len()
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let elapsed = start.elapsed();
    // Half a second of audio through a 0.1 s device buffer takes at least 0.4 s.
    assert!(
        elapsed >= Duration::from_millis(300),
        "not paced: {elapsed:?}"
    );
    assert!(recorded.len() >= signal.len(), "every frame is recorded");
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Polls until `done` matches an event and returns every event seen (panics after 20 s).
fn events_until(e: &mut Engine, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let start = Instant::now();
    let mut all = Vec::new();
    loop {
        let evs = e.poll();
        let hit = evs.iter().any(&done);
        all.extend(evs);
        if hit {
            return all;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timeout; events: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A WAV of `secs` seconds holding `level` on every sample (mono).
fn dc(dir: &Path, name: &str, rate: u32, secs: f32, level: f32) -> PathBuf {
    let path = dir.join(name);
    let frames = (rate as f32 * secs) as usize;
    write_wav(&path, rate, 1, Pcm::F32, &vec![level; frames]).expect("write");
    path
}

#[test]
fn paced_output_ends_the_last_track() {
    let dir = temp_dir("paced-end");
    let rate = 44100u32;
    let (path, _) = tone(&dir, rate, Pcm::I16);
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::PacedCapture {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    let start = Instant::now();
    e.play(1, Source::file(&path), 0, false);
    // Silence queued behind the last frame is not audio still to come: the track
    // ends once its last frame has played, not never.
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(350), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Exclusive mode takes each file's own format (§8.1): a 16-bit 44.1 kHz file goes
/// out as 16-bit at 44.1 kHz, the following 24-bit 48 kHz file reopens the device at
/// 48 kHz (32-bit: the device has no 24-bit format), and both arrive bit-exact.
#[test]
fn exclusive_device_follows_each_file_bit_exact() {
    let dir = temp_dir("follow");
    let a: Vec<f32> = sweep(44100, 2, 44100 * 2 / 5, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let b: Vec<f32> = sweep(48000, 2, 48000 * 2 / 5, 0.7)
        .into_iter()
        .map(|s| quantize(s, Pcm::I24))
        .collect();
    let pa = dir.join("a.wav");
    let pb = dir.join("b.wav");
    write_wav(&pa, 44100, 2, Pcm::I16, &a).expect("write");
    write_wav(&pb, 48000, 2, Pcm::I24, &b).expect("write");
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Simulated(SimDevice {
        format: OutFormat {
            rate: 48000,
            channels: 2,
            mask: 0x3,
        },
        formats: vec![(44100, SampleFormat::I16), (48000, SampleFormat::I32)],
        sink: Some(Arc::clone(&sink)),
    });
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.play(1, Source::file(&pa), 0, false);
    e.set_next(Some((2, Source::file(&pb))));
    let events = events_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let opened: Vec<_> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::Output { device, warning } => Some((*device, warning.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(opened.len(), 2, "{events:?}");
    assert_eq!(
        (opened[0].0.rate, opened[0].0.sample, opened[0].0.exclusive),
        (44100, SampleFormat::I16, true)
    );
    assert_eq!(
        (opened[1].0.rate, opened[1].0.sample, opened[1].0.exclusive),
        (48000, SampleFormat::I32, true)
    );
    assert!(opened.iter().all(|(_, w)| w.is_none()));
    assert!(events
        .iter()
        .any(|ev| matches!(ev, Event::TrackChanged { token: 2 })));
    assert!(!events
        .iter()
        .any(|ev| matches!(ev, Event::Ended { token: 1 })));
    let bytes = sink.lock().expect("sink").clone();
    let split = a.len() * 2;
    assert_eq!(bytes.len(), split + b.len() * 4, "no frame lost or added");
    let got_a = device_samples(&bytes[..split], SampleFormat::I16);
    let got_b = device_samples(&bytes[split..], SampleFormat::I32);
    let want_a: Vec<i32> = a.iter().map(|&s| (s * 32768.0).round() as i32).collect();
    let want_b: Vec<i32> = b
        .iter()
        .map(|&s| ((f64::from(s) * 8_388_608.0).round() as i32) << 8)
        .collect();
    assert_eq!(got_a.iter().zip(&want_a).position(|(g, w)| g != w), None);
    assert_eq!(got_b.iter().zip(&want_b).position(|(g, w)| g != w), None);
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A manual skip on a real-time device (§8.1 "Elle atlamada 100 ms kısa fade"): the
/// old track fades out over 100 ms behind what the device already holds, then the
/// new one plays.
#[test]
fn manual_skip_fades_out_the_old_track() {
    let dir = temp_dir("skip-fade");
    let rate = 8000u32;
    let pa = dc(&dir, "a.wav", rate, 3.0, 0.5);
    let pb = dc(&dir, "b.wav", rate, 3.0, 0.25);
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::PacedCapture {
        format: OutFormat {
            rate,
            channels: 1,
            mask: 0x4,
        },
        sink: Arc::clone(&sink),
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_dsp(Dsp {
        fade_ms: 150,
        ..Dsp::default()
    });
    e.play(1, Source::file(&pa), 0, false);
    let count = |level: f32| {
        sink.lock()
            .expect("sink")
            .iter()
            .filter(|&&s| s == level)
            .count()
    };
    let start = Instant::now();
    while count(0.5) < 4000 {
        assert!(start.elapsed() < Duration::from_secs(10), "A did not play");
        std::thread::sleep(Duration::from_millis(5));
    }
    e.play(2, Source::file(&pb), 0, false);
    while count(0.25) < 2000 {
        assert!(start.elapsed() < Duration::from_secs(10), "B did not play");
        std::thread::sleep(Duration::from_millis(5));
    }
    e.stop();
    drop(e);
    let rec = sink.lock().expect("sink").clone();
    // B starts with a run of its level (the fade passes 0.25 on its way down).
    let first_b = rec
        .windows(16)
        .position(|w| w.iter().all(|&s| s == 0.25))
        .expect("B");
    let last_a = rec[..first_b].iter().rposition(|&s| s == 0.5).expect("A");
    // A plays untouched up to the fade (underruns are exact zeros).
    assert!(rec[..=last_a].iter().all(|&s| s == 0.5 || s == 0.0));
    // The fade only goes down, over about 100 ms (800 frames: smoothstep, so a few
    // frames at each end stay within 0.1% of the end levels), and reaches silence
    // before B starts.
    let fade: Vec<f32> = rec[last_a + 1..first_b]
        .iter()
        .copied()
        .filter(|&s| s != 0.0)
        .collect();
    assert!(fade.windows(2).all(|w| w[1] <= w[0]), "not monotonic");
    let ramp = fade.iter().filter(|&&s| s > 0.001 && s < 0.4995).count();
    assert!((700..=820).contains(&ramp), "fade of {ramp} frames");
    assert!(fade.last().is_some_and(|&s| s < 0.001), "{:?}", fade.last());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn switching_the_output_moves_playback_to_the_new_device() {
    let dir = temp_dir("switch");
    let rate = 44100u32;
    let (path, signal) = tone(&dir, rate, Pcm::I16);
    let format = OutFormat {
        rate,
        channels: 2,
        mask: 0x3,
    };
    let first = Arc::new(Mutex::new(Vec::new()));
    let second = Arc::new(Mutex::new(Vec::new()));
    let mut e = Engine::new(
        OutputKind::Capture {
            format,
            sink: Arc::clone(&first),
        },
        Arc::new(|| {}),
    )
    .expect("engine");
    e.play(1, Source::file(&path), 0, false);
    let mut events = events_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let before = first.lock().expect("sink").len();
    assert_eq!(before, signal.len());
    e.set_output(OutputKind::Capture {
        format,
        sink: Arc::clone(&second),
    });
    e.play(2, Source::file(&path), 0, false);
    events.extend(events_until(&mut e, |ev| {
        matches!(ev, Event::Ended { token: 2 })
    }));
    assert_eq!(
        first.lock().expect("sink").len(),
        before,
        "old device unused"
    );
    assert_eq!(*second.lock().expect("sink"), signal);
    let opened = events
        .iter()
        .filter(|ev| matches!(ev, Event::Output { .. }))
        .count();
    assert_eq!(opened, 2);
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}
