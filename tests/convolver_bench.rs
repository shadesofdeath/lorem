//! Faz 33: the convolver's CPU cost, as a share of one core (processing time over
//! audio time). Not part of the normal run; measure in release:
//!
//! ```text
//! cargo test --release --test convolver_bench -- --ignored --nocapture
//! ```
//!
//! The budget is 2–3 % of one core for stereo at 48 kHz with a 2 s impulse
//! response. Also shown: true stereo (four paths), a 10 s response at 192 kHz, the
//! decode thread's other block sizes, and how long preparing a kernel takes.

use lorem::audio::dsp::analysis::white_noise;
use lorem::audio::dsp::convolver::{prepare, ConvolverSettings, ConvolverStage, ImpulseResponse};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

fn response(paths: usize, rate: u32, seconds: f32) -> ImpulseResponse {
    let frames = (rate as f32 * seconds) as usize;
    let data = (0..paths)
        .map(|p| {
            let mut h = white_noise(frames, 0.3, 5 + p as u32);
            for (i, v) in h.iter_mut().enumerate() {
                *v *= (-(i as f32) / (frames as f32 / 6.0)).exp();
            }
            h
        })
        .collect();
    ImpulseResponse::new(PathBuf::from("bench.wav"), rate, data).expect("ir")
}

/// (share of one core in %, kernel preparation in ms).
fn measure(paths: usize, rate: u32, seconds: f32, block: usize, audio_s: f32) -> (f64, f64) {
    let ir = response(paths, rate, seconds);
    let t = Instant::now();
    let k = Arc::new(prepare(&ir, rate, false).expect("kernel"));
    let prep_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mut st = ConvolverStage::new(rate, 2);
    st.configure(
        &ConvolverSettings {
            enabled: true,
            ir: Some(Arc::new(ir)),
            ..ConvolverSettings::default()
        },
        Some(&k),
    );
    let src = white_noise(2 * block * 64, 0.5, 9);
    let mut buf = vec![0.0f32; 2 * block];
    // Warm up past the fade-in and the first long partitions.
    let warm = (rate as f32 * (seconds + 0.5)) as usize / block + 1;
    let blocks = (rate as f32 * audio_s) as usize / block;
    let mut at = 0;
    let mut run = |st: &mut ConvolverStage, n: usize| {
        for _ in 0..n {
            let start = (at % 63) * 2 * block;
            buf.copy_from_slice(&src[start..start + 2 * block]);
            st.process(&mut buf);
            at += 1;
        }
    };
    run(&mut st, warm);
    assert!(st.is_active(), "the stage convolves");
    let t = Instant::now();
    run(&mut st, blocks);
    let busy = t.elapsed().as_secs_f64();
    let audio = (blocks * block) as f64 / f64::from(rate);
    assert!(buf.iter().all(|s| s.is_finite()));
    (busy / audio * 100.0, prep_ms)
}

#[test]
#[ignore]
fn convolver_cpu_share_of_one_core() {
    let cases: [(&str, usize, u32, f32, usize); 7] = [
        (
            "stereo 48 kHz, 2 s, 2048-frame blocks",
            2,
            48_000,
            2.0,
            2048,
        ),
        ("stereo 48 kHz, 2 s, 512-frame blocks", 2, 48_000, 2.0, 512),
        (
            "stereo 48 kHz, 2 s, 4096-frame blocks",
            2,
            48_000,
            2.0,
            4096,
        ),
        (
            "true stereo 48 kHz, 2 s, 2048-frame blocks",
            4,
            48_000,
            2.0,
            2048,
        ),
        (
            "stereo 44.1 kHz, 0.5 s, 2048-frame blocks",
            2,
            44_100,
            0.5,
            2048,
        ),
        (
            "stereo 192 kHz, 10 s, 2048-frame blocks",
            2,
            192_000,
            10.0,
            2048,
        ),
        (
            "true stereo 192 kHz, 10 s, 2048-frame blocks",
            4,
            192_000,
            10.0,
            2048,
        ),
    ];
    for (name, paths, rate, seconds, block) in cases {
        let (share, prep) = measure(paths, rate, seconds, block, 20.0);
        println!("{name}: {share:.2} % of one core, kernel prepared in {prep:.0} ms");
    }
    let (share, _) = measure(2, 48_000, 2.0, 2048, 20.0);
    if !cfg!(debug_assertions) {
        assert!(share <= 3.0, "{share:.2} % of one core");
    }
}
