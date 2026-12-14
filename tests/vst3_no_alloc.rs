//! Faz 38: a VST3 plugin stage processes without allocating or freeing (README
//! §19). This test binary installs the counting allocator and runs the chain with
//! the mock plugin (through the test loader; no real plugin DLL) inside
//! no-allocation zones: steady processing in odd block sizes (longer than the
//! plugin's 2048-frame block, so in pieces), parameter edits arriving from the
//! plugin's editor, fading in after a chain change and out again, a mono stream
//! into the stereo plugin, 5.1 through its first two channels, and a failing
//! `process`. Leasing and giving back (`maintain`), the host thread's work and the
//! edits happen outside the zones, as on the decode thread. The zones only count in
//! debug builds (`cargo test`); in release builds the test checks nothing.

use lorem::audio::dsp::analysis::white_noise;
use lorem::audio::dsp::chain::{Chain, Effect};
use lorem::audio::engine::Dsp;
use lorem::audio::vst3::scan::{Loader, MockLoader};
use lorem::audio::vst3::{Host, HostEvent, PluginRef, Tuid};
use lorem::sys::alloc::{no_alloc_zone, zone_stats, Counting};
use lorem::sys::vst3::mock::{MockConfig, CID_GAIN, PARAM_GAIN};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Duration;

#[global_allocator]
static ALLOC: Counting = Counting;

const WAIT: Duration = Duration::from_secs(10);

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

fn dsp(host: &Host, ids: &[Tuid]) -> Dsp {
    let mut chain = Dsp::default().chain;
    chain.extend(ids.iter().map(|id| Effect::Vst3(*id)));
    host.keep(ids.to_vec());
    Dsp {
        chain,
        plugins: ids
            .iter()
            .map(|id| PluginRef {
                id: *id,
                on: true,
                slot: host.slot(*id),
            })
            .collect(),
        ..Dsp::default()
    }
}

fn chain(host: &Host, ids: &[Tuid], channels: usize) -> Chain {
    let mut c = Chain::new(48_000, channels, &dsp(host, ids), None);
    c.start_plugins(WAIT);
    assert!(c.processed(), "the plugin is in the chain");
    c
}

// One test only: the zone counters are shared by every thread of the binary.
#[test]
fn a_plugin_stage_does_not_allocate() {
    if !cfg!(debug_assertions) {
        return;
    }
    let root = std::env::temp_dir().join(format!("lorem-vst3-noalloc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let plugins = root.join("plugins");
    std::fs::create_dir_all(&plugins).expect("dir");
    let gain = plugins.join("Gain.vst3");
    let bad = plugins.join("Bad.vst3");
    std::fs::write(&gain, b"mock").expect("write");
    std::fs::write(&bad, b"mock").expect("write");
    let bad_id = Tuid::new(0x4C6F_7265, 0x6D42_6164, 0, 1);
    let loader = Arc::new(MockLoader::new());
    loader.add(&gain, MockConfig::default());
    loader.add(
        &bad,
        MockConfig {
            cid: bad_id,
            controller_cid: Tuid::new(0x4C6F_7265, 0x6D42_6164, 0, 2),
            name: "Bad".into(),
            fail_process_after: Some(40),
            ..MockConfig::default()
        },
    );
    let (tx, rx) = channel();
    let l: Arc<dyn Loader> = loader.clone();
    let mut host = Host::start(
        root.join("data"),
        l,
        Box::new(move |e| {
            let _ = tx.send(e);
        }),
    )
    .expect("host");
    host.scan(vec![PathBuf::from(&plugins)]);
    loop {
        match rx.recv_timeout(WAIT).expect("scan") {
            HostEvent::Scanned(_) => break,
            _ => continue,
        }
    }
    let src2 = white_noise(2 * 20_000, 0.5, 3);
    let src1 = white_noise(20_000, 0.5, 4);
    let src6 = white_noise(6 * 20_000, 0.5, 5);
    let mut buf = vec![0.0f32; 6 * 4096];
    // Steady, then edits from the plugin's editor (made outside the zones).
    let mut c = chain(&host, &[CID_GAIN], 2);
    // The module the chain's instance came from (the scan's was unloaded).
    let probe = loader.probe(&gain).expect("loaded");
    let before = zone_stats();
    zoned(&src2, &mut buf, 2, |d| c.process(d));
    for v in [0.25, 0.4, 0.5] {
        assert!(probe.user_edit(PARAM_GAIN, v));
        zoned(&src2, &mut buf, 2, |d| c.process(d));
        c.maintain();
    }
    assert!(probe.param_blocks() >= 3, "the edits reached the plugin");

    // Out of the chain and in again: fading, with `maintain` between zones.
    let none = Dsp::default();
    let with = dsp(&host, &[CID_GAIN]);
    for d in [&none, &with, &none, &with] {
        c.configure(d, None);
        for _ in 0..4 {
            zoned(&src2, &mut buf, 2, |x| c.process(x));
            c.maintain();
        }
    }
    assert!(c.processed());
    drop(c);

    // Mono into the stereo plugin, 5.1 through its first two channels.
    let mut c = chain(&host, &[CID_GAIN], 1);
    zoned(&src1, &mut buf, 1, |d| c.process(d));
    drop(c);
    let mut c = chain(&host, &[CID_GAIN], 6);
    zoned(&src6, &mut buf, 6, |d| c.process(d));
    drop(c);

    // A plugin whose `process` fails: the stage goes dry without allocating.
    let mut c = chain(&host, &[bad_id], 2);
    for _ in 0..4 {
        zoned(&src2, &mut buf, 2, |d| c.process(d));
        c.maintain();
    }
    drop(c);

    let after = zone_stats();
    assert!(after.entries > before.entries, "the zones were not entered");
    assert_eq!(after.allocs - before.allocs, 0, "allocations in the zones");
    assert_eq!(after.frees - before.frees, 0, "deallocations in the zones");
    assert!(buf.iter().all(|s| s.is_finite()));
    // The host reports the failure on its next round (any events before it).
    let end = std::time::Instant::now() + WAIT;
    let mut failed = false;
    while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(HostEvent::Failed { id, .. }) if id == bad_id => {
                failed = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(failed, "the failure was reported");
    host.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
