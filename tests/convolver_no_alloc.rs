//! README §19 and Faz 33: the convolver and the DSP chain process without
//! allocating or freeing. This test binary installs the counting allocator and runs
//! `process` inside no-allocation zones (`lorem::sys::alloc::no_alloc_zone`) through
//! every state: the kernel fading in, steady convolution in odd block sizes, mix and
//! trim ramps, a crossfade to a new kernel, fading out, true stereo on six channels,
//! and the chain crossfading between orders. Settings changes (`configure`,
//! `maintain`, which may drop a kernel or a stage list) and kernel preparation happen
//! between the zones, as on the decode thread. The zones only count in debug builds
//! (`cargo test`); in release builds the test checks nothing.

use lorem::audio::dsp::analysis::white_noise;
use lorem::audio::dsp::chain::{Chain, Effect};
use lorem::audio::dsp::convolver::{
    prepare, ConvolverSettings, ConvolverStage, ImpulseResponse, Kernel,
};
use lorem::audio::dsp::crossfeed::CrossfeedPreset;
use lorem::audio::engine::Dsp;
use lorem::sys::alloc::{no_alloc_zone, zone_stats, Counting};
use std::path::PathBuf;
use std::sync::Arc;

#[global_allocator]
static ALLOC: Counting = Counting;

/// A room-like response and its kernel.
fn kernel(
    paths: usize,
    frames: usize,
    seed: u32,
    rate: u32,
) -> (Arc<ImpulseResponse>, Arc<Kernel>) {
    let data = (0..paths)
        .map(|p| {
            let mut h = white_noise(frames, 0.3, seed + p as u32);
            // A decaying tail like a room's.
            for (i, v) in h.iter_mut().enumerate() {
                *v *= (-(i as f32) / (frames as f32 / 5.0)).exp();
            }
            h
        })
        .collect();
    let ir = ImpulseResponse::new(PathBuf::from("ir.wav"), rate, data).expect("ir");
    let k = Arc::new(prepare(&ir, rate, false).expect("kernel"));
    (Arc::new(ir), k)
}

/// The convolver switched on with `ir`.
fn settings(ir: &Arc<ImpulseResponse>, mix: f32, gain_db: f32) -> ConvolverSettings {
    ConvolverSettings {
        enabled: true,
        ir: Some(Arc::clone(ir)),
        normalize: true,
        gain_db,
        mix,
        align: false,
    }
}

/// Runs 24 blocks of odd sizes from `src` through `f` inside one zone.
fn zoned(src: &[f32], buf: &mut [f32], channels: usize, mut f: impl FnMut(&mut [f32])) {
    const SIZES: [usize; 6] = [1, 37, 512, 1000, 2048, 4093];
    let _zone = no_alloc_zone();
    let mut at = 0;
    for (i, frames) in SIZES.iter().cycle().take(24).enumerate() {
        let n = frames * channels;
        let start = (at + i * 7) % (src.len() - n);
        buf[..n].copy_from_slice(&src[start..start + n]);
        f(&mut buf[..n]);
        at += n;
    }
}

// One test only: the zone counters are shared by every thread of the binary.
#[test]
fn the_convolver_and_the_chain_do_not_allocate() {
    if !cfg!(debug_assertions) {
        return;
    }
    let rate = 48_000;
    // Everything that allocates happens outside the zones.
    let (ir_a, a) = kernel(2, rate as usize / 2, 1, rate);
    let (ir_b, b) = kernel(2, rate as usize / 3, 7, rate);
    let (ir_t, tsk) = kernel(4, rate as usize / 4, 11, rate);
    let src2 = white_noise(2 * 20_000, 0.5, 3);
    let src6 = white_noise(6 * 20_000, 0.5, 4);
    let mut buf = vec![0.0f32; 6 * 4096];
    let before = zone_stats();

    // The stage on its own: fade in, steady, ramps, a new kernel, fade out.
    let mut st = ConvolverStage::new(rate, 2);
    st.configure(&settings(&ir_a, 1.0, 0.0), Some(&a));
    zoned(&src2, &mut buf, 2, |d| st.process(d));
    assert!(st.is_active(), "the stage convolves");
    st.configure(&settings(&ir_a, 0.4, -6.0), Some(&a));
    zoned(&src2, &mut buf, 2, |d| st.process(d));
    st.configure(&settings(&ir_b, 0.4, -6.0), Some(&b));
    zoned(&src2, &mut buf, 2, |d| st.process(d));
    st.maintain();
    assert!(st.kernel().is_some_and(|k| Arc::ptr_eq(k, &b)));
    zoned(&src2, &mut buf, 2, |d| st.process(d));
    st.configure(
        &ConvolverSettings {
            enabled: false,
            ..settings(&ir_b, 0.4, -6.0)
        },
        Some(&b),
    );
    zoned(&src2, &mut buf, 2, |d| st.process(d));
    st.maintain();
    assert!(!st.is_active());

    // True stereo on a six-channel stream (the others pass through), then reset.
    let mut st6 = ConvolverStage::new(rate, 6);
    st6.configure(&settings(&ir_t, 1.0, 0.0), Some(&tsk));
    zoned(&src6, &mut buf, 6, |d| st6.process(d));
    assert!(st6.is_active());
    {
        let _zone = no_alloc_zone();
        st6.reset();
    }
    zoned(&src6, &mut buf, 6, |d| st6.process(d));

    // The chain: steady, then crossfading between orders with the convolver in it.
    let ir = ImpulseResponse::new(
        PathBuf::from("ir.wav"),
        rate,
        vec![white_noise(4800, 0.3, 21)],
    )
    .expect("ir");
    let ir = Arc::new(ir);
    let k = Arc::new(prepare(&ir, rate, false).expect("kernel"));
    let mut bands = [0.0f32; 10];
    bands[2] = 5.0;
    let base = Dsp {
        eq_enabled: true,
        eq_bands_db: bands,
        crossfeed: CrossfeedPreset::ChuMoy.settings(),
        convolver: ConvolverSettings {
            enabled: true,
            ir: Some(Arc::clone(&ir)),
            ..ConvolverSettings::default()
        },
        chain: vec![Effect::Equalizer, Effect::Convolver, Effect::Crossfeed],
        ..Dsp::default()
    };
    let mut chain = Chain::new(rate, 2, &base, Some(&k));
    assert!(chain.kernel().is_some(), "the chain convolves");
    zoned(&src2, &mut buf, 2, |d| chain.process(d));
    for order in [
        vec![Effect::Crossfeed, Effect::Convolver, Effect::Equalizer],
        vec![Effect::Convolver],
        Vec::new(),
        vec![Effect::Equalizer, Effect::Crossfeed],
    ] {
        chain.configure(
            &Dsp {
                chain: order,
                ..base.clone()
            },
            Some(&k),
        );
        zoned(&src2, &mut buf, 2, |d| chain.process(d));
        chain.maintain();
        zoned(&src2, &mut buf, 2, |d| chain.process(d));
    }

    let after = zone_stats();
    assert!(after.entries > before.entries, "the zones were not entered");
    assert_eq!(after.allocs - before.allocs, 0, "allocations in the zones");
    assert_eq!(after.frees - before.frees, 0, "deallocations in the zones");
    assert!(buf.iter().all(|s| s.is_finite()));
    // The counter works: an allocation inside a zone is seen.
    let probe = zone_stats();
    {
        let _zone = no_alloc_zone();
        std::hint::black_box(vec![1u8; 16]);
    }
    assert!(zone_stats().allocs > probe.allocs);
}
