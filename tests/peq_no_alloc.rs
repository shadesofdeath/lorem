//! README §19: no allocation while playing. The parametric equalizer and the
//! crossfeed run in the decode chain, so their `configure` and `process` must not
//! allocate. This test binary installs the counting allocator and drives both inside
//! a no-allocation zone (`lorem::sys::alloc::no_alloc_zone`): parameter changes and
//! the fades they start, changes queued during a fade, switching on and off, other
//! channel counts, NaN input, reset and a sample-rate change. The zones only count in
//! debug builds (`cargo test`); in release builds the test checks nothing.

use lorem::audio::dsp::analysis::white_noise;
use lorem::audio::dsp::crossfeed::{Crossfeed, CrossfeedPreset, CrossfeedSettings};
use lorem::audio::dsp::peq::{Band, BandKind, ParametricEq, PeqSettings, MAX_BANDS};
use lorem::sys::alloc::{no_alloc_zone, zone_stats, Counting};

#[global_allocator]
static ALLOC: Counting = Counting;

fn bands(gain: f32) -> Vec<Band> {
    let kinds = [
        BandKind::Peak,
        BandKind::LowShelf,
        BandKind::HighShelf,
        BandKind::LowPass,
        BandKind::HighPass,
        BandKind::BandPass,
        BandKind::Notch,
    ];
    (0..MAX_BANDS)
        .map(|i| {
            let kind = if i < 9 {
                BandKind::Peak
            } else {
                kinds[i % kinds.len()]
            };
            Band::new(
                kind,
                40.0 * 1.5f32.powi(i as i32),
                gain,
                0.5 + 0.3 * i as f32,
            )
        })
        .collect()
}

// One test only: the zone counters are shared by every thread of the binary.
#[test]
fn equalizer_and_crossfeed_do_not_allocate() {
    if !cfg!(debug_assertions) {
        return;
    }
    // Everything that allocates happens before the zone.
    let a = PeqSettings {
        enabled: true,
        preamp_db: -6.0,
        bands: bands(4.0),
    };
    let b = PeqSettings {
        enabled: true,
        preamp_db: -2.0,
        bands: bands(-3.0),
    };
    let off = PeqSettings {
        enabled: false,
        ..a.clone()
    };
    let few = bands(2.0);
    let stereo_src = white_noise(2 * 1024, 0.5, 1);
    let six_src = white_noise(6 * 333, 0.5, 2);
    let mut stereo = stereo_src.clone();
    let mut six = six_src.clone();
    let mut mono = white_noise(777, 0.5, 3);
    let mut nan = vec![0.25f32; 2 * 256];
    nan[17] = f32::NAN;
    let presets = [
        CrossfeedPreset::Default.settings(),
        CrossfeedPreset::ChuMoy.settings(),
        CrossfeedPreset::JanMeier.settings(),
        CrossfeedSettings::default(),
    ];
    let mut eq = ParametricEq::new(44_100);
    let mut cf = Crossfeed::new(44_100);

    let before = zone_stats();
    {
        let _zone = no_alloc_zone();
        for i in 0..240 {
            match i % 60 {
                0 => eq.configure(&a),
                3 => eq.configure(&b),
                // Queued behind the running fade.
                4 => eq.set_preamp_db(-9.0),
                20 => eq.set_bands(&few[..5]),
                30 => eq.configure(&off),
                40 => eq.set_enabled(true),
                _ => {}
            }
            if i % 20 == 5 {
                cf.configure(&presets[(i / 20) % presets.len()]);
            }
            stereo.copy_from_slice(&stereo_src);
            eq.process(&mut stereo, 2);
            cf.process(&mut stereo, 2);
        }
        six.copy_from_slice(&six_src);
        eq.process(&mut six, 6);
        cf.process(&mut six, 6);
        eq.process(&mut mono, 1);
        cf.process(&mut mono, 1);
        cf.set_enabled(true);
        eq.process(&mut nan, 2);
        cf.process(&mut nan, 2);
        eq.reset();
        cf.reset();
        eq.set_sample_rate(96_000);
        cf.set_sample_rate(96_000);
        stereo.copy_from_slice(&stereo_src);
        eq.process(&mut stereo, 2);
        cf.process(&mut stereo, 2);
    }
    let after = zone_stats();
    assert!(after.entries > before.entries, "the zone was not entered");
    assert_eq!(after.allocs - before.allocs, 0, "allocations in the zone");
    assert_eq!(after.frees - before.frees, 0, "deallocations in the zone");
    assert!(stereo.iter().all(|s| s.is_finite()));
    assert!(eq.is_active() && cf.is_active());
    // The counter works: an allocation inside a zone is seen.
    let probe = zone_stats();
    {
        let _zone = no_alloc_zone();
        std::hint::black_box(vec![1u8; 16]);
    }
    assert!(zone_stats().allocs > probe.allocs);
}
