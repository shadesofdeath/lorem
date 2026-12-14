//! README §19: "no allocation on the audio thread" while playing. The engine runs the
//! audio thread's render cycle and its wait inside a no-allocation zone
//! (`lorem::sys::alloc::no_alloc_zone`); this test binary installs the counting
//! allocator, which counts every allocation call made inside a zone. A FLAC fixture
//! plays through the real-time null output (the output of `LOREM_NULL_OUTPUT=1`: no
//! device, no sound) and through the simulated exclusive-mode device (null runs with
//! exclusive mode on: sample conversion); after a warm-up, steady playback with a
//! volume change, a pause and a resume must not allocate there, nor with the
//! parametric equalizer and the crossfeed (Faz 26) switched off and on while playing.
//! The zones only count in debug builds (`cargo test`); in release builds the test
//! checks nothing.

use lorem::audio::dsp::crossfeed::CrossfeedPreset;
use lorem::audio::dsp::peq::{Band, BandKind, PeqSettings};
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{quantize, sweep, write_flac, Pcm};
use lorem::audio::output::{OutFormat, OutputKind, SimDevice};
use lorem::sys::alloc::{zone_stats, Counting, ZoneStats};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[global_allocator]
static ALLOC: Counting = Counting;

/// A 6 s 44.1 kHz stereo FLAC sweep (resampled to the output's 48 kHz on the decode
/// thread, not on the audio thread).
fn fixture(name: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("lorem-noalloc-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let rate = 44100;
    let samples: Vec<f32> = sweep(rate, 2, rate as usize * 6, 0.5)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let path = dir.join("sweep.flac");
    write_flac(&path, rate, 2, Pcm::I16, &samples).expect("write flac");
    (dir, path)
}

/// Keeps polling the engine (as the UI thread does) for `d`; panics on an error.
fn run_for(e: &mut Engine, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end {
        for ev in e.poll() {
            if let Event::Error { reason, .. } | Event::DeviceError { reason } = ev {
                panic!("playback failed: {reason}");
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn zone_delta(before: ZoneStats) -> ZoneStats {
    let after = zone_stats();
    ZoneStats {
        allocs: after.allocs - before.allocs,
        frees: after.frees - before.frees,
        entries: after.entries - before.entries,
    }
}

/// `dsp`: DSP settings to play with, switched off after the steady second and on
/// again with the resume.
fn plays_without_allocating(kind: OutputKind, name: &str, dsp: Option<Dsp>) {
    if !cfg!(debug_assertions) {
        return;
    }
    let (dir, path) = fixture(name);
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    if let Some(d) = &dsp {
        e.set_dsp(d.clone());
    }
    // A visualization panel is shown (Faz 32): every write is also copied into
    // the tap, still without allocating.
    e.tap().expect("tap").enable(true);
    e.play(1, Source::file(&path), 0, false);
    // Warm-up: the device opens, the ring fills and the track becomes audible.
    let start = Instant::now();
    while e.position().1 < 300 {
        run_for(&mut e, Duration::from_millis(10));
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "playback did not start"
        );
    }
    let before = zone_stats();
    run_for(&mut e, Duration::from_millis(1000));
    let steady = zone_delta(before);
    e.set_volume_db(-6.0);
    if dsp.is_some() {
        e.set_dsp(Dsp::default());
    }
    run_for(&mut e, Duration::from_millis(300));
    e.pause(true);
    run_for(&mut e, Duration::from_millis(300));
    e.pause(false);
    if let Some(d) = dsp {
        e.set_dsp(d);
    }
    run_for(&mut e, Duration::from_millis(300));
    let all = zone_delta(before);
    let (token, ms) = e.position();
    e.stop();
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(token, 1);
    assert!(ms >= 1500, "playback went on (position {ms} ms)");
    // The audio thread cycles every few milliseconds: the zones were entered.
    assert!(
        steady.entries >= 50,
        "render cycles in a second: {steady:?}"
    );
    assert_eq!(
        steady.allocs, 0,
        "allocations in steady playback: {steady:?}"
    );
    assert_eq!(
        all.allocs, 0,
        "allocations with volume / pause / resume: {all:?}"
    );
}

#[test]
fn null_output_playback_does_not_allocate_on_the_audio_thread() {
    plays_without_allocating(OutputKind::null(), "null", None);
}

/// Faz 26: both run on the decode thread; the audio thread only copies.
#[test]
fn parametric_eq_and_crossfeed_playback_does_not_allocate_on_the_audio_thread() {
    let dsp = Dsp {
        peq: PeqSettings {
            enabled: true,
            preamp_db: -6.0,
            bands: vec![
                Band::new(BandKind::LowShelf, 105.0, 6.0, 0.7),
                Band::new(BandKind::Peak, 3000.0, -3.0, 2.0),
            ],
        },
        crossfeed: CrossfeedPreset::Default.settings(),
        ..Dsp::default()
    };
    plays_without_allocating(OutputKind::null(), "peq", Some(dsp));
}

#[test]
fn simulated_exclusive_playback_does_not_allocate_on_the_audio_thread() {
    let kind = OutputKind::Simulated(SimDevice {
        format: OutFormat {
            rate: 48000,
            channels: 2,
            mask: 0x3,
        },
        formats: Vec::new(),
        sink: None,
    });
    plays_without_allocating(kind, "exclusive", None);
}
