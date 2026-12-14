//! README §19 and Faz 48: click and hum removal process without allocating or
//! freeing. This test binary installs the counting allocator and runs `process`
//! inside no-allocation zones (`lorem::sys::alloc::no_alloc_zone`): click removal
//! repairing clicks and crackle in odd block sizes on two and six channels, hum
//! removal listening, deciding and notching, and the chain crossfading as either
//! is switched on and off. Settings changes (`configure`, `maintain`) happen
//! between the zones, as on the decode thread. The zones only count in debug
//! builds (`cargo test`); in release builds the test checks nothing.

use lorem::audio::dsp::analysis::{music_like, sine};
use lorem::audio::dsp::chain::{Chain, Effect};
use lorem::audio::dsp::declick::{DeclickSettings, Declicker};
use lorem::audio::dsp::dehum::{DeHum, DehumSettings, Mains};
use lorem::audio::engine::Dsp;
use lorem::sys::alloc::{no_alloc_zone, zone_stats, Counting};

#[global_allocator]
static ALLOC: Counting = Counting;

/// Runs 24 blocks of odd sizes from `src` through `f` inside one zone.
fn zoned(src: &[f32], buf: &mut [f32], channels: usize, mut f: impl FnMut(&mut [f32])) {
    const SIZES: [usize; 6] = [1, 37, 512, 1000, 2048, 4093];
    let _zone = no_alloc_zone();
    let mut at = 0;
    for frames in SIZES.iter().cycle().take(24) {
        let n = frames * channels;
        if at + n > src.len() {
            at = 0;
        }
        buf[..n].copy_from_slice(&src[at..at + n]);
        f(&mut buf[..n]);
        at += n;
    }
}

/// `x` with a click every 1500 frames on every channel (1–60 frames long).
fn clicked(mut x: Vec<f32>, channels: usize) -> Vec<f32> {
    let frames = x.len() / channels;
    let mut k = 0usize;
    let mut at = 700;
    while at + 64 < frames {
        let len = 1 + (k * 13) % 60;
        for i in 0..len {
            for c in 0..channels {
                let sign = if (i + c + k).is_multiple_of(2) {
                    1.0
                } else {
                    -1.0
                };
                x[(at + i) * channels + c] += sign * 0.4;
            }
        }
        k += 1;
        at += 1500;
    }
    x
}

// One test only: the zone counters are shared by every thread of the binary.
#[test]
fn click_and_hum_removal_do_not_allocate() {
    if !cfg!(debug_assertions) {
        return;
    }
    let rate = 44_100;
    let music2 = clicked(music_like(rate, 2.0, 2, 5), 2);
    let music6 = clicked(music_like(rate, 1.0, 6, 6), 6);
    let mut hum = music_like(rate, 4.0, 2, 7);
    for (s, h) in hum.iter_mut().zip(sine(50.0, rate, 4.0, 0.05, 2)) {
        *s += h;
    }
    let mut buf = vec![0.0f32; 6 * 4096];
    let before = zone_stats();

    // Click removal alone: clicks, crackle, clicks only; six channels; reset.
    let on = DeclickSettings {
        enabled: true,
        ..DeclickSettings::default()
    };
    let mut d = Declicker::new(rate, 2, &on);
    zoned(&music2, &mut buf, 2, |b| d.process(b));
    assert!(d.clicks() > 0, "clicks were repaired");
    d.configure(&DeclickSettings {
        crackle: true,
        clicks_only: true,
        sensitivity: 90,
        ..on
    });
    zoned(&music2, &mut buf, 2, |b| d.process(b));
    let mut d6 = Declicker::new(rate, 6, &on);
    zoned(&music6, &mut buf, 6, |b| d6.process(b));
    {
        let _zone = no_alloc_zone();
        d6.reset();
    }
    zoned(&music6, &mut buf, 6, |b| d6.process(b));

    // Hum removal alone: listening, deciding (50 Hz), notching, settings changes.
    let mut h = DeHum::new(rate);
    let auto = DehumSettings {
        enabled: true,
        mains: Mains::Auto,
        ..DehumSettings::default()
    };
    h.configure(&auto);
    let mut decided = false;
    for _ in 0..6 {
        zoned(&hum, &mut buf, 2, |b| h.process(b, 2));
        decided |= h.mains().is_some();
    }
    assert!(decided, "auto detection decided");
    {
        let _zone = no_alloc_zone();
        h.configure(&DehumSettings {
            harmonics: 10,
            q: 80.0,
            rumble_hz: 45.0,
            ..auto
        });
        h.configure(&DehumSettings {
            mains: Mains::Hz60,
            ..auto
        });
    }
    zoned(&hum, &mut buf, 2, |b| h.process(b, 2));

    // The chain: both on, then each switched off and on (crossfades with the
    // look-ahead), moved, and a sensitivity change in place.
    let base = Dsp {
        declick: on,
        dehum: auto,
        chain: vec![Effect::DeClick, Effect::DeHum, Effect::Equalizer],
        ..Dsp::default()
    };
    let mut chain = Chain::new(rate, 2, &base, None);
    zoned(&music2, &mut buf, 2, |b| chain.process(b));
    let steps = [
        Dsp {
            declick: DeclickSettings {
                enabled: false,
                ..on
            },
            ..base.clone()
        },
        base.clone(),
        Dsp {
            chain: vec![Effect::DeHum, Effect::DeClick],
            ..base.clone()
        },
        Dsp {
            declick: DeclickSettings {
                sensitivity: 80,
                ..on
            },
            dehum: DehumSettings {
                enabled: false,
                ..auto
            },
            ..base.clone()
        },
    ];
    for dsp in steps {
        chain.configure(&dsp, None);
        zoned(&music2, &mut buf, 2, |b| chain.process(b));
        chain.maintain();
        if chain.wants_configure() {
            chain.configure(&dsp, None);
        }
        zoned(&music2, &mut buf, 2, |b| chain.process(b));
        chain.maintain();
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
