//! Faz 33: the user-ordered DSP chain and the convolver in the engine, with the
//! lossless capture outputs (no audio device, no sound).

use lorem::audio::dsp::crossfeed::CrossfeedPreset;
use lorem::audio::dsp::peq::{Band, BandKind, PeqSettings};
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{sweep, write_wav, Pcm};
use lorem::audio::output::{OutFormat, OutputKind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-chain-{}-{name}", std::process::id()));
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

/// Polls until `done` matches an event (or panics after 30 s).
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
            start.elapsed() < Duration::from_secs(30),
            "timeout: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn taken(sink: &Arc<Mutex<Vec<f32>>>) -> Vec<f32> {
    std::mem::take(&mut *sink.lock().expect("sink"))
}

/// FNV-1a over the samples' bits.
fn fingerprint(samples: &[f32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for s in samples {
        for b in s.to_bits().to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    h
}

/// The equalizer, the parametric equalizer and the crossfeed all on, as an existing
/// configuration has them (before Faz 33 the chain was fixed in this order).
fn shaped() -> Dsp {
    let mut bands = [0.0f32; 10];
    bands[1] = 6.0;
    bands[6] = -4.5;
    bands[9] = 3.0;
    Dsp {
        eq_enabled: true,
        eq_preamp_db: -3.0,
        eq_bands_db: bands,
        peq: PeqSettings {
            enabled: true,
            preamp_db: -2.5,
            bands: vec![
                Band::new(BandKind::LowShelf, 105.0, 4.0, 0.7),
                Band::new(BandKind::Peak, 2950.0, -3.1, 2.25),
                Band::new(BandKind::HighShelf, 9000.0, 2.0, 0.7),
            ],
        },
        crossfeed: CrossfeedPreset::JanMeier.settings(),
        ..Dsp::default()
    }
}

/// Output of the fixed pre-Faz 33 chain (ReplayGain → EQ → PEQ → crossfeed →
/// resampler, 44.1 → 48 kHz) for a 3 s sweep, recorded with the code before the
/// chain became configurable. The default chain must reproduce it bit for bit.
const FIXED_CHAIN_FINGERPRINT: u64 = 0x4a25_df3a_4c8a_64c2;

#[test]
fn the_default_chain_is_sample_identical_to_the_fixed_order() {
    let dir = temp_dir("identical");
    let rate = 44100;
    let signal = sweep(rate, 2, rate as usize * 3, 0.6);
    let path = dir.join("sweep.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(48_000);
    e.set_dsp(shaped());
    let mut src = Source::file(&path);
    src.gain = 0.8;
    e.play(1, src, 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let out = taken(&sink);
    assert_eq!(out.len(), 48_000 * 3 * 2);
    assert_eq!(
        fingerprint(&out),
        FIXED_CHAIN_FINGERPRINT,
        "{:#x}",
        fingerprint(&out)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
