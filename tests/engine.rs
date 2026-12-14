//! Engine tests with the lossless capture output (no audio device, no sound):
//! gapless joins (§20.1), seek, volume, errors and the replacement of a failed next.

use lorem::audio::dsp::resample::Resampler;
use lorem::audio::engine::{Backend, Engine, Event, Source};
use lorem::audio::fixtures::{quantize, sweep, write_wav, Pcm};
use lorem::audio::output::{OutFormat, OutputKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-eng-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

fn capture(rate: u32) -> (Engine, Arc<Mutex<Vec<f32>>>) {
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Capture {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    (e, sink)
}

/// Polls until `done` matches an event (or panics after 20 s); returns all events.
fn run_until(e: &mut Engine, done: impl Fn(&Event) -> bool) -> Vec<Event> {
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

/// One sweep split into two files at an odd frame.
fn split_files(dir: &Path, rate: u32) -> (Vec<f32>, PathBuf, PathBuf) {
    let frames = (rate as f64 * 2.3) as usize;
    let cut = 44_101usize;
    let signal: Vec<f32> = sweep(rate, 2, frames, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    write_wav(&a, rate, 2, Pcm::I16, &signal[..cut * 2]).expect("write a");
    write_wav(&b, rate, 2, Pcm::I16, &signal[cut * 2..]).expect("write b");
    (signal, a, b)
}

fn tokens(events: &[Event], f: impl Fn(&Event) -> Option<u64>) -> Vec<u64> {
    events.iter().filter_map(f).collect()
}

#[test]
fn gapless_join_is_bit_exact_at_the_source_rate() {
    let dir = temp_dir("gapless");
    let (signal, a, b) = split_files(&dir, 44100);
    let (mut e, sink) = capture(44100);
    e.play(1, Source::file(&a), 0, false);
    e.set_next(Some((2, Source::file(&b))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let changed = tokens(&events, |ev| match ev {
        Event::TrackChanged { token } => Some(*token),
        _ => None,
    });
    assert_eq!(changed, vec![1, 2], "{events:?}");
    let opened = tokens(&events, |ev| match ev {
        Event::Opened { token, .. } => Some(*token),
        _ => None,
    });
    assert_eq!(opened, vec![1, 2]);
    let got = sink.lock().expect("sink").clone();
    assert_eq!(got.len(), signal.len(), "no frame lost or added");
    let first_diff = got.iter().zip(signal.iter()).position(|(g, s)| g != s);
    assert_eq!(
        first_diff, None,
        "output differs from the continuous signal"
    );
    // The position of the last track ends at its length.
    let (tok, ms) = e.position();
    assert_eq!(tok, 2);
    let len_b = (signal.len() / 2 - 44_101) as u64 * 1000 / 44100;
    assert!(ms.abs_diff(len_b) <= 2, "position {ms} vs {len_b}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gapless_join_with_resampling_equals_one_continuous_run() {
    let dir = temp_dir("gapless-rs");
    let (signal, a, b) = split_files(&dir, 44100);
    let (mut e, sink) = capture(48000);
    e.play(1, Source::file(&a), 0, false);
    e.set_next(Some((2, Source::file(&b))));
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let got = sink.lock().expect("sink").clone();
    let mut r = Resampler::new(44100, 48000, 2).expect("resampler");
    let mut want = Vec::new();
    r.process(&signal, &mut want);
    r.finish(&mut want);
    assert_eq!(got.len(), want.len());
    let worst = got
        .iter()
        .zip(want.iter())
        .map(|(g, w)| (g - w).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "max deviation {worst}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn start_position_volume_and_errors() {
    let dir = temp_dir("misc");
    let rate = 44100u32;
    let signal: Vec<f32> = sweep(rate, 2, rate as usize * 2, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let path = dir.join("one.wav");
    write_wav(&path, rate, 2, Pcm::I16, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    // −6.0206 dB = half amplitude; set before playing, so no ramp.
    e.set_volume_db(-6.0206);
    e.play(7, Source::file(&path), 1000, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 7 }));
    assert!(events.iter().any(|ev| matches!(
        ev,
        Event::Opened { token: 7, spec, duration_ms: Some(2000) } if spec.rate == rate
    )));
    let got = sink.lock().expect("sink").clone();
    let tail = &signal[rate as usize * 2..];
    assert_eq!(got.len(), tail.len(), "starts exactly at 1.000 s");
    for (g, s) in got.iter().zip(tail.iter()) {
        assert!((g - s * 0.5).abs() < 1e-4, "{g} vs {}", s * 0.5);
    }
    // A missing file reports a short reason.
    e.play(8, Source::file(dir.join("missing.flac")), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { token: 8, .. }));
    assert!(events
        .iter()
        .any(|ev| matches!(ev, Event::Error { token: 8, reason } if reason == "file not found")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_next_is_replaced_without_a_gap() {
    let dir = temp_dir("replace");
    let (signal, a, b) = split_files(&dir, 44100);
    let (mut e, sink) = capture(44100);
    e.play(1, Source::file(&a), 0, false);
    e.set_next(Some((2, Source::file(dir.join("gone.wav")))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Error { token: 2, .. }));
    assert!(!events.iter().any(|ev| matches!(ev, Event::Ended { .. })));
    // The UI names the following track; playback continues gaplessly with it.
    e.set_next(Some((3, Source::file(&b))));
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 3 }));
    let got = sink.lock().expect("sink").clone();
    assert_eq!(got.len(), signal.len());
    assert!(got.iter().zip(signal.iter()).all(|(g, s)| g == s));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn seek_restarts_output_at_the_target() {
    let dir = temp_dir("seek");
    let rate = 44100u32;
    let signal: Vec<f32> = sweep(rate, 2, rate as usize * 3, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let path = dir.join("long.wav");
    write_wav(&path, rate, 2, Pcm::I16, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    // Start paused so nothing is consumed before the seek.
    e.play(1, Source::file(&path), 0, true);
    run_until(&mut e, |ev| matches!(ev, Event::TrackChanged { token: 1 }));
    e.seek(1, Source::file(&path), 2500);
    let start = Instant::now();
    while e.position() != (1, 2500) {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            e.position()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        sink.lock().expect("sink").is_empty(),
        "paused: nothing rendered"
    );
    e.pause(false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let got = sink.lock().expect("sink").clone();
    let tail = &signal[(rate as usize * 5 / 2) * 2..];
    assert_eq!(got.len(), tail.len());
    assert!(got.iter().zip(tail.iter()).all(|(g, s)| g == s));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Faz 32: the visualization tap holds exactly what the device received (after
/// DSP and volume): its newest frames equal the capture's last frames, and its
/// frame count is the capture's length.
#[test]
fn the_tap_copies_what_the_device_receives() {
    let dir = temp_dir("tap");
    let rate = 44100;
    let frames = rate as usize; // 1 s
    let signal: Vec<f32> = sweep(rate, 2, frames, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let a = dir.join("a.wav");
    write_wav(&a, rate, 2, Pcm::I16, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    let tap = e.tap().expect("tap");
    tap.enable(true);
    e.set_volume_db(-6.0);
    e.play(1, Source::file(&a), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let got = sink.lock().expect("sink").clone();
    let st = tap.status().expect("device open");
    assert_eq!(st.written as usize * 2, got.len());
    assert_eq!((st.rate, st.channels, st.dop), (rate, 2, false));
    let n = 4096;
    let mut buf = vec![0.0f32; n * 2];
    assert_eq!(tap.read(&st, st.written, &mut buf), n);
    assert_eq!(&buf[..], &got[got.len() - n * 2..]);
    // The volume is in the copy: quieter than the file.
    let peak = buf.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!(peak > 0.1 && peak < 0.5, "{peak}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Faz 32: with the silent null output the frame being heard advances with the
/// wall clock, behind what was written.
#[test]
fn the_tap_follows_the_null_output() {
    let dir = temp_dir("tap-null");
    let rate = 48000;
    let signal: Vec<f32> = sweep(rate, 2, rate as usize * 3, 0.5)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let a = dir.join("a.wav");
    write_wav(&a, rate, 2, Pcm::I16, &signal).expect("write");
    let kind = OutputKind::Null {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    let tap = e.tap().expect("tap");
    tap.enable(true);
    e.play(1, Source::file(&a), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::TrackChanged { token: 1 }));
    std::thread::sleep(Duration::from_millis(400));
    let a1 = tap.status().expect("status");
    std::thread::sleep(Duration::from_millis(300));
    let a2 = tap.status().expect("status");
    assert!(a1.running && a2.running);
    assert!(a1.heard <= a1.written && a2.heard <= a2.written);
    assert!(a2.heard > a1.heard, "{a1:?} {a2:?}");
    // About 300 ms of frames later (generous bounds for a busy machine).
    let moved = a2.heard - a1.heard;
    assert!(moved > 4_800 && moved < 48_000, "{moved}");
    // The window that ends at the heard frame is real audio.
    let mut buf = vec![0.0f32; 2048 * 2];
    assert_eq!(tap.read(&a2, a2.heard, &mut buf), 2048);
    assert!(buf.iter().any(|s| s.abs() > 0.01));
    e.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Opens the default device in shared mode and fills its buffer with silence without
/// ever starting the stream: checks the WASAPI path without producing any sound.
#[test]
#[ignore = "touches the real audio device (initialisation only, never started)"]
fn wasapi_initialises_without_starting() {
    let _com = lorem::sys::com::ComGuard::mta();
    let mut s = lorem::sys::wasapi::SharedStream::open_default(100).expect("default device");
    let f = s.format();
    assert!(f.rate >= 8000 && f.channels >= 1, "{f:?}");
    let frames = s.buffer_frames();
    assert!(frames > 0);
    s.write_silence(frames).expect("silence");
    // Writing more than fits must not overflow the device buffer.
    let pad = s.padding().expect("padding");
    assert!(pad <= frames);
    eprintln!("mix format {f:?}, buffer {frames} frames, padding {pad}");
}
