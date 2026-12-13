//! Parametric equalizer, crossfeed and AutoEQ profiles together, through the public
//! API, and an ignored benchmark of the processing cost (run it in release:
//! `cargo test --release --test peq -- --ignored --nocapture`).

use lorem::audio::dsp::analysis::{channel, goertzel_power, sine, white_noise};
use lorem::audio::dsp::crossfeed::{Crossfeed, CrossfeedPreset};
use lorem::audio::dsp::peq::{Band, BandKind, ParametricEq, PeqSettings, MAX_BANDS};
use lorem::config::autoeq;
use std::hint::black_box;
use std::time::Instant;

/// oratory1990's Sennheiser HD 650 result, as AutoEQ publishes it.
const HD650: &str = "Preamp: -6.1 dB
Filter 1: ON LSC Fc 105 Hz Gain 6.4 dB Q 0.70
Filter 2: ON PK Fc 8800 Hz Gain 5.1 dB Q 1.42
Filter 3: ON PK Fc 118 Hz Gain -3.1 dB Q 0.50
Filter 4: ON PK Fc 37 Hz Gain 0.7 dB Q 3.96
Filter 5: ON PK Fc 3169 Hz Gain -1.7 dB Q 3.89
Filter 6: ON HSC Fc 10000 Hz Gain -2.1 dB Q 0.70
Filter 7: ON PK Fc 1227 Hz Gain -1.2 dB Q 2.53
Filter 8: ON PK Fc 2055 Hz Gain 1.2 dB Q 3.23
Filter 9: ON PK Fc 587 Hz Gain 0.4 dB Q 1.19
Filter 10: ON PK Fc 5332 Hz Gain -1.1 dB Q 5.75
";

#[test]
fn autoeq_profile_drives_the_equalizer() {
    let profile = autoeq::parse(HD650);
    assert!(profile.warnings.is_empty());
    let settings = profile.to_settings();
    // AutoEQ's preamp makes room for the curve's highest boost; ours agrees.
    let recommended = settings.recommended_preamp_db();
    assert!((recommended - -6.1).abs() <= 0.3, "{recommended}");
    assert!((settings.max_boost_db() + recommended).abs() < 0.1);
    // With that preamp the curve stays at or below 0 dB.
    let peak = (0..=600)
        .map(|i| 20.0 * 1000f64.powf(f64::from(i) / 600.0))
        .map(|f| settings.response_db(f, 48_000))
        .fold(f64::MIN, f64::max);
    assert!(peak <= 0.0 + 1e-9, "{peak}");
    // The processed signal follows the curve.
    let rate = 48_000;
    let mut eq = ParametricEq::with_settings(rate, &settings);
    for f in [30.0f32, 105.0, 1000.0, 3169.0, 8800.0, 15_000.0] {
        eq.reset();
        let src = sine(f, rate, 0.5, 0.25, 2);
        let mut out = src.clone();
        eq.process(&mut out, 2);
        let skip = rate as usize / 5;
        let power = |x: &[f32]| goertzel_power(&channel(x, 2, 1)[skip..], rate as f32, f);
        let measured = 10.0 * f64::from(power(&out) / power(&src)).log10();
        let want = settings.response_db(f64::from(f), rate);
        assert!(
            (measured - want).abs() < 0.05,
            "{f} Hz: {measured} vs {want}"
        );
    }
    // Written back, the profile reads the same.
    let again = autoeq::parse(&profile.to_text());
    assert_eq!(again, profile);
}

#[test]
fn equalizer_then_crossfeed_on_a_stereo_stream() {
    let rate = 44_100;
    let profile = autoeq::parse(HD650).to_settings();
    let mut eq = ParametricEq::new(rate);
    let mut cf = Crossfeed::new(rate);
    let src = white_noise(2 * rate as usize * 2, 0.25, 11);
    let mut out = Vec::with_capacity(src.len());
    for (i, block) in src.chunks(2 * 512).enumerate() {
        match i {
            5 => eq.configure(&profile),
            9 => cf.configure(&CrossfeedPreset::JanMeier.settings()),
            60 => cf.configure(&CrossfeedPreset::Default.settings()),
            120 => eq.set_enabled(false),
            140 => cf.set_enabled(false),
            _ => {}
        }
        let mut b = block.to_vec();
        eq.process(&mut b, 2);
        cf.process(&mut b, 2);
        out.extend_from_slice(&b);
    }
    assert!(out.iter().all(|s| s.is_finite() && s.abs() < 1.0));
    // Both switched off again: the tail is the input, bit for bit.
    assert!(!eq.is_active() && !cf.is_active());
    let tail = out.len() - 2 * 4096;
    assert_eq!(out[tail..], src[tail..]);
}

/// Mean time per call of `run` over `reps` calls after one warm-up call.
fn time_ns(reps: u32, mut run: impl FnMut()) -> f64 {
    run();
    let start = Instant::now();
    for _ in 0..reps {
        run();
    }
    start.elapsed().as_nanos() as f64 / f64::from(reps)
}

#[test]
#[ignore = "benchmark: cargo test --release --test peq -- --ignored --nocapture"]
fn benchmark_processing_cost() {
    let rate = 48_000;
    let frames = 1024;
    let src = white_noise(2 * frames, 0.25, 5);
    let mut buf = src.clone();
    let reps = 2000;
    println!(
        "{} build, 48 kHz stereo, blocks of {frames} frames",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );
    let all: Vec<Band> = (0..MAX_BANDS)
        .map(|i| Band::new(BandKind::Peak, 30.0 * 1.5f32.powi(i as i32), 3.0, 1.4))
        .collect();
    for n in [1usize, 4, 10, 16] {
        let settings = PeqSettings {
            enabled: true,
            preamp_db: -6.0,
            bands: all[..n].to_vec(),
        };
        let mut eq = ParametricEq::with_settings(rate, &settings);
        let steady = time_ns(reps, || {
            buf.copy_from_slice(&src);
            eq.process(black_box(&mut buf), 2);
        });
        // Every band crossfading all the time (the worst case while dragging).
        let other = PeqSettings {
            preamp_db: -5.0,
            bands: all[..n]
                .iter()
                .map(|b| Band {
                    gain_db: -b.gain_db,
                    ..*b
                })
                .collect(),
            ..settings.clone()
        };
        let mut flip = false;
        let fading = time_ns(reps, || {
            flip = !flip;
            eq.configure(if flip { &other } else { &settings });
            buf.copy_from_slice(&src);
            eq.process(black_box(&mut buf), 2);
        });
        let samples = (2 * frames) as f64;
        println!(
            "PEQ {n:2} bands: {:6.2} ns/sample ({:5.2} ns/sample/band); fading {:6.2} ns/sample",
            steady / samples,
            steady / samples / n as f64,
            fading / samples
        );
    }
    let copy = time_ns(reps, || {
        buf.copy_from_slice(&src);
        black_box(&mut buf);
    });
    println!(
        "buffer copy alone: {:.2} ns/sample",
        copy / (2 * frames) as f64
    );
    let mut cf = Crossfeed::with_settings(rate, &CrossfeedPreset::Default.settings());
    let crossfeed = time_ns(reps, || {
        buf.copy_from_slice(&src);
        cf.process(black_box(&mut buf), 2);
    });
    println!(
        "crossfeed: {:.2} ns/sample",
        crossfeed / (2 * frames) as f64
    );
}
