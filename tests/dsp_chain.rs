//! Faz 33: the user-ordered DSP chain and the convolver in the engine, with the
//! lossless capture outputs (no audio device, no sound).

use lorem::audio::dsp::analysis::{max_abs_step, sine};
use lorem::audio::dsp::chain::Effect;
use lorem::audio::dsp::convert::SampleFormat;
use lorem::audio::dsp::convolver::{ConvolverSettings, ImpulseResponse};
use lorem::audio::dsp::crossfeed::CrossfeedPreset;
use lorem::audio::dsp::peq::{Band, BandKind, PeqSettings};
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{quantize, sweep, write_wav, Pcm};
use lorem::audio::output::{device_samples, OutFormat, OutputKind, SimDevice};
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

/// A convolver with `ir` (one path per entry, at `rate`), switched on, full wet,
/// not normalized.
fn convolver(rate: u32, ir: Vec<Vec<f32>>) -> ConvolverSettings {
    let ir = ImpulseResponse::new(PathBuf::from("ir.wav"), rate, ir).expect("ir");
    ConvolverSettings {
        enabled: true,
        ir: Some(Arc::new(ir)),
        normalize: false,
        ..ConvolverSettings::default()
    }
}

/// An impulse response that delays by `frames` (one path).
fn delay(frames: usize) -> Vec<Vec<f32>> {
    let mut h = vec![0.0; frames + 1];
    h[frames] = 1.0;
    vec![h]
}

/// Plays a 16-bit sweep at 44.1 kHz through a simulated exclusive device that takes
/// 16-bit samples: unprocessed audio arrives undithered. Returns (source, device)
/// integers.
fn render_i16(name: &str, dsp: Dsp) -> (Vec<i32>, Vec<i32>) {
    let dir = temp_dir(name);
    let rate = 44100u32;
    let signal: Vec<f32> = sweep(rate, 2, rate as usize / 2, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let path = dir.join("tone.wav");
    write_wav(&path, rate, 2, Pcm::I16, &signal).expect("write");
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Simulated(SimDevice {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        formats: vec![(rate, SampleFormat::I16)],
        sink: Some(Arc::clone(&sink)),
    });
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_dsp(dsp);
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let bytes = sink.lock().expect("sink").clone();
    let source = signal
        .iter()
        .map(|&s| (f64::from(s) * 32768.0).round() as i32)
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    (source, device_samples(&bytes, SampleFormat::I16))
}

/// An empty chain, a chain of switched-off effects and a chain whose effects are
/// on but neutral (flat equalizers, a convolver without an impulse response) leave
/// the samples alone: they reach a 16-bit device bit for bit, undithered. A chain
/// that shapes the sound is processed (the control).
#[test]
fn an_empty_or_neutral_chain_keeps_playback_bit_perfect() {
    let all = Effect::ALL.to_vec();
    let empty = Dsp {
        chain: Vec::new(),
        convolver: convolver(44100, vec![vec![0.5, 0.25]]),
        ..shaped()
    };
    let off = Dsp {
        eq_enabled: false,
        peq: PeqSettings {
            enabled: false,
            ..shaped().peq
        },
        crossfeed: lorem::audio::dsp::crossfeed::CrossfeedSettings {
            enabled: false,
            ..shaped().crossfeed
        },
        convolver: ConvolverSettings {
            enabled: false,
            ..convolver(44100, vec![vec![0.5, 0.25]])
        },
        chain: all.clone(),
        ..shaped()
    };
    let neutral = Dsp {
        eq_enabled: true,
        peq: PeqSettings {
            enabled: true,
            preamp_db: 0.0,
            bands: Vec::new(),
        },
        convolver: ConvolverSettings {
            enabled: true,
            ..ConvolverSettings::default()
        },
        chain: all,
        ..Dsp::default()
    };
    for (name, dsp) in [("empty", empty), ("off", off), ("neutral", neutral)] {
        let (source, device) = render_i16(name, dsp);
        assert_eq!(device.len(), source.len(), "{name}: no frame lost or added");
        let first_diff = source.iter().zip(&device).position(|(s, d)| s != d);
        assert_eq!(first_diff, None, "{name}");
    }
    let (source, device) = render_i16("shaped", shaped());
    assert_eq!(device.len(), source.len());
    assert!(source != device, "a shaping chain is processed");
}

/// Waits until the sink holds `n` samples (or panics after 30 s).
fn wait_len(sink: &Arc<Mutex<Vec<f32>>>, n: usize) {
    let start = Instant::now();
    while sink.lock().expect("sink").len() < n {
        assert!(start.elapsed() < Duration::from_secs(30), "sink stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Reordering, removing and adding effects while a track plays on a device-paced
/// output: the sound changes without a gap (no run of silence inside the track)
/// and without a click (no step much larger than the tone's own), and no frame is
/// lost or added.
#[test]
fn the_chain_changes_live_without_a_gap_or_a_click() {
    let dir = temp_dir("live");
    let rate = 44100;
    let signal = sine(440.0, rate, 3.0, 0.4, 2);
    let path = dir.join("tone.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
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
    // Three shaping effects on; the convolver (a short echo) waits outside.
    let echo = convolver(
        rate,
        vec![{
            let mut h = vec![0.0; 2205];
            h[0] = 0.7;
            h[2204] = 0.3;
            h
        }],
    );
    let base = Dsp {
        convolver: echo,
        chain: vec![Effect::Equalizer, Effect::ParametricEq, Effect::Crossfeed],
        ..shaped()
    };
    e.set_dsp(base.clone());
    e.play(1, Source::file(&path), 0, false);
    let steps = [
        vec![Effect::Crossfeed, Effect::ParametricEq, Effect::Equalizer],
        vec![Effect::Crossfeed, Effect::Convolver],
        vec![Effect::Convolver, Effect::Crossfeed, Effect::Equalizer],
        Vec::new(),
    ];
    for (i, chain) in steps.into_iter().enumerate() {
        // About 0.45 s apart (the decode-ahead is 300 ms).
        wait_len(&sink, rate as usize * 2 * (i + 1) * 9 / 20);
        e.set_dsp(Dsp {
            chain,
            ..base.clone()
        });
    }
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    e.stop();
    drop(e);
    let out = taken(&sink);
    // The paced output pads underruns with exact zeros: the track is the part
    // between the first and the last sound, and nothing inside it is silent.
    let first = out.iter().position(|&x| x != 0.0).unwrap_or(0) / 2;
    let last = out.iter().rposition(|&x| x != 0.0).map_or(0, |i| i / 2 + 1);
    let frames = &out[first * 2..last * 2];
    let mut silent = 0usize;
    let mut longest = 0usize;
    for f in frames.chunks_exact(2) {
        silent = if f[0] == 0.0 && f[1] == 0.0 {
            silent + 1
        } else {
            0
        };
        longest = longest.max(silent);
    }
    assert!(longest < 4, "a gap of {longest} silent frames");
    let len = signal.len() / 2;
    assert!(
        (last - first).abs_diff(len) <= 2205,
        "{} frames for {len}",
        last - first
    );
    // The last stretch is the source again (the chain ended empty).
    let tail = rate as usize / 2 * 2;
    assert!(
        out[last * 2 - tail..last * 2] == signal[signal.len() - tail..],
        "the end is the source again"
    );
    let limit = max_abs_step(&signal, 2) * 2.5;
    let step = max_abs_step(frames, 2);
    assert!(step <= limit, "click: {step} > {limit}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The lag (in frames, `0..max`) at which `wet` best matches `dry` (channel 0 of
/// interleaved stereo, over `range` of `dry`).
fn best_lag(dry: &[f32], wet: &[f32], range: std::ops::Range<usize>, max: usize) -> usize {
    let mut best = (0usize, f64::MIN);
    for lag in 0..max {
        let mut sum = 0.0f64;
        for n in range.clone() {
            sum += f64::from(dry[n * 2]) * f64::from(wet[(n + lag) * 2]);
        }
        if sum > best.1 {
            best = (lag, sum);
        }
    }
    best.0
}

/// The convolver runs in the chain at the stream's rate: its impulse response (a
/// 10 ms delay recorded at 48 kHz) is resampled for a 44.1 kHz track and again for
/// the 96 kHz track that follows, so both come out 10 ms late (480 frames at the
/// 48 kHz output) with their level kept.
#[test]
fn the_convolver_follows_the_stream_rate() {
    let dir = temp_dir("rates");
    let mut files = Vec::new();
    for rate in [44100u32, 96000] {
        let signal = sweep(rate, 2, rate as usize, 0.5);
        let path = dir.join(format!("sweep-{rate}.wav"));
        write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
        files.push(path);
    }
    let render = |dsp: Dsp| -> Vec<Vec<f32>> {
        let (mut e, sink) = capture(48_000);
        e.set_dsp(dsp);
        let mut outs = Vec::new();
        for (i, path) in files.iter().enumerate() {
            let token = i as u64 + 1;
            e.play(token, Source::file(path), 0, false);
            run_until(
                &mut e,
                |ev| matches!(ev, Event::Ended { token: t } if *t == token),
            );
            outs.push(taken(&sink));
        }
        outs
    };
    let dry = render(Dsp::default());
    let wet = render(Dsp {
        convolver: convolver(48_000, delay(480)),
        chain: vec![Effect::Convolver],
        ..Dsp::default()
    });
    for (d, w) in dry.iter().zip(&wet) {
        assert_eq!(d.len(), w.len(), "no frame lost or added");
        let lag = best_lag(d, w, 8_000..20_000, 700);
        assert!(lag.abs_diff(480) <= 1, "lag {lag}");
        // The level is kept: the delayed output matches the dry one.
        let mut err = 0.0f32;
        for n in 8_000..40_000 {
            err = err.max((d[n * 2] - w[(n + lag) * 2]).abs());
        }
        assert!(err < 0.005, "error {err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
