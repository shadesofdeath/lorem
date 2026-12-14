//! Faz 48: the restoration effects' CPU cost, as a share of one core (processing
//! time over audio time). Not part of the normal run; measure in release:
//!
//! ```text
//! cargo test --release --test declick_bench -- --ignored --nocapture
//! ```
//!
//! The budget for click removal is 3 % of one core for stereo at 44.1 kHz and 8 %
//! at 192 kHz; hum removal should not show. Measured on music-like material with
//! 20 clicks a second per channel (0.02–2.3 ms, the long ones the costly case), on
//! clean material, with crackle on at the highest sensitivity, and in the decode
//! thread's block sizes.

use lorem::audio::dsp::analysis::{music_like, white_noise};
use lorem::audio::dsp::declick::{DeclickSettings, Declicker};
use lorem::audio::dsp::dehum::{DeHum, DehumSettings, Mains};
use std::time::Instant;

/// `seconds` of stereo music at `rate`, with `per_second` clicks per channel.
fn material(rate: u32, seconds: f32, per_second: usize) -> Vec<f32> {
    let mut x = music_like(rate, seconds, 2, 21);
    let frames = x.len() / 2;
    let count = (seconds as usize).max(1) * per_second;
    let scale = (rate as f32 / 44_100.0).max(1.0);
    for k in 0..count {
        let c = k % 2;
        let at = (k * frames) / count.max(1) + 100;
        let len = ([1.0f32, 3.0, 8.0, 20.0, 45.0, 100.0][k % 6] * scale) as usize;
        let amp = [0.05f32, 0.12, 0.3, 0.5][k % 4];
        let noise = white_noise(len, 1.0, k as u32 + 7);
        for (j, z) in noise.iter().enumerate() {
            let t = j as f32 / len as f32;
            if let Some(s) = x.get_mut((at + j) * 2 + c) {
                *s += if j == 0 {
                    amp
                } else {
                    amp * z * (-3.0 * t).exp()
                };
            }
        }
    }
    x
}

/// Share of one core (%) for `f` over `src` in blocks of `block` frames.
fn share(rate: u32, src: &[f32], block: usize, mut f: impl FnMut(&mut [f32])) -> f64 {
    let mut buf = src.to_vec();
    let t = Instant::now();
    for piece in buf.chunks_mut(block * 2) {
        f(piece);
    }
    let busy = t.elapsed().as_secs_f64();
    assert!(buf.iter().all(|s| s.is_finite()));
    busy / (src.len() as f64 / 2.0 / f64::from(rate)) * 100.0
}

fn declick(sensitivity: u32, crackle: bool) -> DeclickSettings {
    DeclickSettings {
        enabled: true,
        sensitivity,
        crackle,
        clicks_only: false,
    }
}

#[test]
#[ignore]
fn restoration_cpu_share_of_one_core() {
    let mut worst = [0.0f64; 2];
    for (i, rate) in [44_100u32, 192_000].into_iter().enumerate() {
        let clicky = material(rate, 20.0, 20);
        let clean = material(rate, 20.0, 0);
        for (name, src, settings) in [
            ("20 clicks/s", &clicky, declick(50, false)),
            ("clean", &clean, declick(50, false)),
            (
                "20 clicks/s, crackle, sensitivity 100",
                &clicky,
                declick(100, true),
            ),
        ] {
            for block in [512usize, 2048, 4096] {
                let mut d = Declicker::new(rate, 2, &settings);
                let s = share(rate, src, block, |p| d.process(p));
                worst[i] = worst[i].max(s);
                println!(
                    "declick stereo {rate} Hz, {name}, {block}-frame blocks: {s:.2} % of one core ({} clicks)",
                    d.clicks()
                );
            }
        }
        let mut h = DeHum::with_settings(
            rate,
            &DehumSettings {
                enabled: true,
                mains: Mains::Hz50,
                harmonics: 10,
                ..DehumSettings::default()
            },
        );
        let s = share(rate, &clean, 2048, |p| h.process(p, 2));
        println!("dehum stereo {rate} Hz, 10 harmonics + rumble: {s:.2} % of one core");
        let mut h = DeHum::with_settings(
            rate,
            &DehumSettings {
                enabled: true,
                ..DehumSettings::default()
            },
        );
        let s = share(rate, &clean, 2048, |p| h.process(p, 2));
        println!("dehum stereo {rate} Hz, listening for the mains: {s:.2} % of one core");
    }
    if !cfg!(debug_assertions) {
        assert!(worst[0] <= 3.0, "44.1 kHz: {:.2} % of one core", worst[0]);
        assert!(worst[1] <= 8.0, "192 kHz: {:.2} % of one core", worst[1]);
    }
}
