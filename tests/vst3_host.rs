//! Faz 38: VST3 effect plugins as stages of the DSP chain, with the plugin host
//! thread, its scan cache, blacklist and state files. Only the Rust mock plugin
//! (`lorem::sys::vst3::mock`) is loaded, through the test loader: no real plugin
//! DLL, no real `%COMMONPROGRAMFILES%\VST3`, no audio device.

use lorem::audio::dsp::analysis::{max_abs_step, sine, white_noise};
use lorem::audio::dsp::chain::{Chain, Effect};
use lorem::audio::engine::Dsp;
use lorem::audio::vst3::scan::{arch_dir, MockLoader};
use lorem::audio::vst3::store::{Stage, Store};
use lorem::audio::vst3::{class_key, Bypass, Host, HostEvent, PluginRef, Status, Tuid};
use lorem::sys::vst3::mock::{MockConfig, Probe, CID_GAIN, PARAM_GAIN, PARAM_INVERT};
use lorem::sys::vst3::speaker;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;
const WAIT: Duration = Duration::from_secs(10);

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-vst3-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

/// A fake module file (never loaded as a DLL: the mock loader knows its path).
fn touch(path: &Path, bytes: usize) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    std::fs::write(path, vec![b'M'; bytes]).expect("write");
}

/// A temp folder with plugins, a host on it and its events.
struct Rig {
    root: PathBuf,
    data: PathBuf,
    plugins: PathBuf,
    loader: Arc<MockLoader>,
    host: Option<Host>,
    rx: Receiver<HostEvent>,
}

impl Rig {
    /// Plugins `(file name, configuration)` in the plugin folder; the host
    /// started (nothing is loaded yet).
    fn new(name: &str, plugins: &[(&str, MockConfig)]) -> Rig {
        let root = temp_dir(name);
        let dir = root.join("plugins");
        let loader = Arc::new(MockLoader::new());
        for (file, cfg) in plugins {
            let path = dir.join(file);
            touch(&path, 64);
            loader.add(&path, cfg.clone());
        }
        let mut rig = Rig {
            data: root.join("data"),
            plugins: dir,
            root,
            loader,
            host: None,
            rx: channel().1,
        };
        rig.start();
        rig
    }

    fn start(&mut self) {
        let (tx, rx) = channel();
        let loader: Arc<dyn lorem::audio::vst3::scan::Loader> = self.loader.clone();
        self.host = Host::start(
            self.data.clone(),
            loader,
            Box::new(move |e| {
                let _ = tx.send(e);
            }),
        );
        assert!(self.host.is_some(), "host thread");
        self.rx = rx;
    }

    fn host(&self) -> &Host {
        self.host.as_ref().expect("host")
    }

    fn restart(&mut self) {
        if let Some(mut h) = self.host.take() {
            h.shutdown();
        }
        self.start();
    }

    /// The first event matching `pred` within [`WAIT`].
    fn wait(&self, what: &str, pred: impl Fn(&HostEvent) -> bool) -> HostEvent {
        let end = Instant::now() + WAIT;
        let mut seen = Vec::new();
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.rx.recv_timeout(left) {
                Ok(e) if pred(&e) => return e,
                Ok(e) => seen.push(e),
                Err(_) => break,
            }
        }
        panic!("no {what} event; seen {seen:?}");
    }

    fn scan(&self) -> lorem::audio::vst3::scan::ScanReport {
        self.host().scan(vec![self.plugins.clone()]);
        match self.wait("Scanned", |e| matches!(e, HostEvent::Scanned(_))) {
            HostEvent::Scanned(r) => r,
            _ => unreachable!(),
        }
    }

    fn path(&self, file: &str) -> PathBuf {
        self.plugins.join(file)
    }

    fn probe(&self, file: &str) -> Probe {
        self.loader.probe(&self.path(file)).expect("loaded")
    }

    /// The engine's DSP settings with `ids` in the chain (switched on).
    fn dsp(&self, ids: &[Tuid]) -> Dsp {
        let h = self.host();
        let mut chain = Dsp::default().chain;
        chain.extend(ids.iter().map(|id| Effect::Vst3(*id)));
        h.keep(ids.to_vec());
        Dsp {
            chain,
            plugins: ids
                .iter()
                .map(|id| PluginRef {
                    id: *id,
                    on: true,
                    slot: h.slot(*id),
                })
                .collect(),
            ..Dsp::default()
        }
    }

    /// A chain like a run's start: it waits for its plugins.
    fn chain(&self, ids: &[Tuid], rate: u32, channels: usize) -> Chain {
        let mut c = Chain::new(rate, channels, &self.dsp(ids), None);
        c.start_plugins(WAIT);
        c
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(mut h) = self.host.take() {
            h.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs `src` through `chain` in odd block sizes (with `maintain` between
/// blocks, as the decode thread does) and returns the output.
fn run(chain: &mut Chain, src: &[f32], channels: usize) -> Vec<f32> {
    const SIZES: [usize; 7] = [1, 37, 512, 1000, 2048, 2049, 4093];
    let mut out = src.to_vec();
    let frames = src.len() / channels;
    let mut at = 0;
    for n in SIZES.iter().cycle() {
        if at >= frames {
            break;
        }
        let n = (*n).min(frames - at);
        chain.process(&mut out[at * channels..(at + n) * channels]);
        chain.maintain();
        at += n;
    }
    out
}

fn gain_cfg() -> MockConfig {
    MockConfig::default()
}

/// A second plugin of its own class.
fn other_cfg(n: u32, name: &str) -> MockConfig {
    MockConfig {
        cid: Tuid::new(0x4C6F_7265, 0x6D54_6573, 0x7400_0000, n),
        controller_cid: Tuid::new(0x4C6F_7265, 0x6D54_6573, 0x7400_0001, n),
        name: name.into(),
        ..MockConfig::default()
    }
}

fn status_of(rig: &Rig, id: Tuid, want: impl Fn(&Status) -> bool) -> Status {
    let end = Instant::now() + WAIT;
    loop {
        let s = rig.host().status(&id);
        if want(&s) || Instant::now() > end {
            return s;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_scan_lists_the_effects_and_a_plugin_at_unity_is_bit_exact() {
    let arch = arch_dir();
    let bundle = format!("Wide.vst3/Contents/{arch}/Wide.vst3");
    let rig = Rig::new(
        "unity",
        &[
            ("Gain.vst3", gain_cfg()),
            (&bundle, other_cfg(1, "Wide Tester")),
        ],
    );
    // Nothing is loaded before a scan, the catalog is empty.
    assert!(rig.host().catalog().plugins.is_empty());
    assert_eq!(rig.loader.loads(&rig.path("Gain.vst3")), 0);
    let r = rig.scan();
    assert_eq!((r.loaded, r.failed, r.cached, r.skipped), (2, 0, 0, 0));
    let cat = rig.host().catalog();
    let names: Vec<(&str, &str)> = cat
        .plugins
        .iter()
        .map(|p| (p.name.as_str(), p.vendor.as_str()))
        .collect();
    // Effects only (the mock's instrument class is not listed), by name.
    assert_eq!(
        names,
        [("Mock Gain", "Lorem Tests"), ("Wide Tester", "Lorem Tests")]
    );
    assert_eq!(rig.host().status(&CID_GAIN), Status::Idle);
    // A second scan reads the cache: nothing is loaded again.
    let r = rig.scan();
    assert_eq!((r.loaded, r.cached), (0, 2));

    let src = white_noise(2 * 30_000, 0.7, 5);
    let mut chain = rig.chain(&[CID_GAIN], RATE, 2);
    assert!(chain.processed(), "the plugin is in the chain");
    let out = run(&mut chain, &src, 2);
    let probe = rig.probe("Gain.vst3");
    assert!(probe.process_calls() > 0);
    let diff = src
        .iter()
        .zip(&out)
        .filter(|(a, b)| a.to_bits() != b.to_bits())
        .count();
    assert_eq!(diff, 0, "unity gain is bit-exact");
    assert_eq!(rig.host().status(&CID_GAIN), Status::Ready { latency: 0 });
    // The plugin was set up once: 32-bit, real time, 2048 frames, 48 kHz.
    let log = probe.log();
    assert!(
        log.iter()
            .any(|l| l == "processor.setupProcessing(0,0,2048,48000)"),
        "{log:?}"
    );
    assert!(log
        .iter()
        .any(|l| l.starts_with("processor.setBusArrangements([3],[3])=true")));
}

#[test]
fn edits_reach_processing_and_the_state_comes_back_after_a_restart() {
    let mut rig = Rig::new("state", &[("Gain.vst3", gain_cfg())]);
    rig.scan();
    let src = white_noise(2 * 8192, 0.5, 9);
    {
        let mut chain = rig.chain(&[CID_GAIN], RATE, 2);
        let out = run(&mut chain, &src, 2);
        assert_eq!(out, src);
        // The plugin's editor turns gain down: ×0.5 (exact in binary).
        // (Through the component handler: the value reaches the engine's
        // parameter table at once, the processor with the next block.)
        let probe = rig.probe("Gain.vst3");
        assert!(probe.user_edit(PARAM_GAIN, 0.25), "the host set a handler");
        let out = run(&mut chain, &src, 2);
        let half: Vec<f32> = src.iter().map(|x| x * 0.5).collect();
        assert_eq!(out, half, "the edit is heard from the next block");
        assert!(probe.param_blocks() > 0);
    }
    // The engine is gone: the host saves the state when it stops.
    rig.restart();
    let state = rig.data.join(format!("{}.state", CID_GAIN.to_hex()));
    assert!(state.is_file(), "{state:?}");
    // A new host knows the plugin from its cache and restores the state.
    assert_eq!(rig.host().catalog().plugins.len(), 1);
    let mut chain = rig.chain(&[CID_GAIN], RATE, 2);
    let out = run(&mut chain, &src, 2);
    let half: Vec<f32> = src.iter().map(|x| x * 0.5).collect();
    assert_eq!(out, half, "the saved gain is back");
    let log = rig.probe("Gain.vst3").log();
    assert!(
        log.iter().any(|l| l.starts_with("component.setState(")),
        "{log:?}"
    );
    assert!(log
        .iter()
        .any(|l| l.starts_with("controller.setComponentState(")));
}

#[test]
fn buses_are_negotiated_stereo_first_and_an_odd_layout_is_bypassed() {
    let surround = MockConfig {
        arrangements: vec![speaker::K51],
        ..other_cfg(2, "Surround Only")
    };
    let latent = MockConfig {
        latency: 256,
        ..other_cfg(3, "Lookahead")
    };
    let rig = Rig::new(
        "buses",
        &[
            ("Gain.vst3", gain_cfg()),
            ("Surround.vst3", surround.clone()),
            ("Lookahead.vst3", latent.clone()),
        ],
    );
    rig.scan();
    // A mono stream into the stereo plugin: both sides, the mean back.
    let mono = white_noise(9000, 0.5, 2);
    let mut chain = rig.chain(&[CID_GAIN], RATE, 1);
    assert_eq!(run(&mut chain, &mono, 1), mono);
    // 5.1 into the stereo-only gain: the first two channels through it.
    let six = white_noise(6 * 6000, 0.5, 3);
    let mut chain = rig.chain(&[CID_GAIN], RATE, 6);
    assert_eq!(run(&mut chain, &six, 6), six);
    let log = rig.probe("Gain.vst3").log();
    assert!(log
        .iter()
        .any(|l| l.starts_with("processor.setBusArrangements([3F],[3F])=false")));
    // A plugin that takes 5.1 only, on a stereo stream: bypassed, recorded, and
    // the audio passes.
    let stereo = white_noise(2 * 6000, 0.5, 4);
    let mut chain = rig.chain(&[surround.cid], RATE, 2);
    assert!(!chain.processed());
    assert_eq!(run(&mut chain, &stereo, 2), stereo);
    let s = status_of(&rig, surround.cid, |s| matches!(s, Status::Bypassed(_)));
    assert_eq!(s, Status::Bypassed(Bypass::Layout(2)));
    // Latency is reported (not compensated).
    let mut chain = rig.chain(&[latent.cid], RATE, 2);
    assert_eq!(chain.plugin_latency(), 256);
    assert_eq!(
        rig.host().status(&latent.cid),
        Status::Ready { latency: 256 }
    );
    assert_eq!(run(&mut chain, &stereo, 2), stereo);
}

#[test]
fn failing_plugins_are_reported_and_the_audio_goes_on() {
    let setup = MockConfig {
        fail_setup: true,
        ..other_cfg(4, "Bad Setup")
    };
    let init = MockConfig {
        fail_initialize: true,
        ..other_cfg(5, "Bad Init")
    };
    let process = MockConfig {
        fail_process_after: Some(6),
        ..other_cfg(6, "Bad Process")
    };
    let rig = Rig::new(
        "failures",
        &[
            ("Setup.vst3", setup.clone()),
            ("Init.vst3", init.clone()),
            ("Process.vst3", process.clone()),
        ],
    );
    rig.scan();
    let src = white_noise(2 * 20_000, 0.5, 6);
    for (cfg, step) in [(&setup, "setupProcessing"), (&init, "initialize")] {
        let mut chain = rig.chain(&[cfg.cid], RATE, 2);
        let ev = rig.wait("Failed", |e| matches!(e, HostEvent::Failed { .. }));
        let HostEvent::Failed { id, name, reason } = ev else {
            unreachable!()
        };
        assert_eq!((id, name.as_str()), (cfg.cid, cfg.name.as_str()));
        assert!(reason.contains(step), "{reason}");
        assert!(matches!(rig.host().status(&cfg.cid), Status::Failed(_)));
        assert_eq!(run(&mut chain, &src, 2), src, "dry");
    }
    // Processing fails after a few blocks: the stage goes dry at once (no gap,
    // no repeat), the host reports it.
    let mut chain = rig.chain(&[process.cid], RATE, 2);
    let out = run(&mut chain, &src, 2);
    assert_eq!(out, src);
    let ev = rig.wait("Failed", |e| matches!(e, HostEvent::Failed { .. }));
    let HostEvent::Failed { id, reason, .. } = ev else {
        unreachable!()
    };
    assert_eq!(id, process.cid);
    assert!(reason.starts_with("process: "), "{reason}");
    // A failure is not a crash: nothing is blacklisted.
    assert!(rig.host().catalog().blacklist.is_empty());
}

#[test]
fn a_crash_marker_blacklists_the_plugin_until_it_is_re_enabled() {
    let wide = other_cfg(7, "Crashy");
    let mut rig = Rig::new(
        "crash",
        &[("Gain.vst3", gain_cfg()), ("Crashy.vst3", wide.clone())],
    );
    rig.scan();
    // What a crash while processing leaves: the marker written before the
    // first block (the host removes it after a good one).
    let store = Store::new(rig.data.clone());
    let path = rig.path("Gain.vst3");
    assert!(store
        .mark(&class_key(&CID_GAIN), "Mock Gain", &path, Stage::Process, 1)
        .is_some());
    // …and a crash while loading another module.
    let crashy = rig.path("Crashy.vst3");
    assert!(store
        .mark(
            &lorem::audio::vst3::store::module_key(&crashy),
            "Crashy.vst3",
            &crashy,
            Stage::Load,
            0
        )
        .is_some());
    let loads = rig.loader.loads(&path);
    rig.restart();
    let cat = rig.host().catalog();
    assert_eq!(cat.blacklist.len(), 2, "{:?}", cat.blacklist);
    let mut fresh = cat.fresh.clone();
    fresh.sort();
    assert_eq!(fresh, ["Crashy.vst3", "Mock Gain"]);
    assert_eq!(rig.host().status(&CID_GAIN), Status::Blocked);
    // Blocked: never loaded, the audio passes.
    let src = white_noise(2 * 5000, 0.5, 7);
    let mut chain = rig.chain(&[CID_GAIN], RATE, 2);
    assert_eq!(run(&mut chain, &src, 2), src);
    assert_eq!(rig.loader.loads(&path), loads);
    // A scan skips the blacklisted module.
    let crashy_loads = rig.loader.loads(&crashy);
    let r = rig.scan();
    assert_eq!(r.skipped, 1);
    assert_eq!(rig.loader.loads(&crashy), crashy_loads);
    // Re-enable: off the list (and kept off after a restart).
    rig.host().unblock(class_key(&CID_GAIN));
    let s = status_of(&rig, CID_GAIN, |s| *s != Status::Blocked);
    assert_eq!(s, Status::Idle);
    rig.restart();
    let cat = rig.host().catalog();
    assert_eq!(cat.blacklist.len(), 1);
    assert!(cat.fresh.is_empty());
    let mut chain = rig.chain(&[CID_GAIN], RATE, 2);
    assert!(chain.processed());
    assert_eq!(run(&mut chain, &src, 2), src);
    // Its markers are gone after the first good block: a restart blocks nothing.
    drop(chain);
    std::thread::sleep(Duration::from_millis(300));
    rig.restart();
    assert_eq!(rig.host().catalog().blacklist.len(), 1);
}

#[test]
fn adding_and_removing_a_plugin_fades_without_a_click() {
    let rig = Rig::new("fade", &[("Gain.vst3", gain_cfg())]);
    rig.scan();
    // An inverting plugin: switching it abruptly would jump by twice the level.
    {
        let mut c = rig.chain(&[CID_GAIN], RATE, 2);
        assert!(rig.probe("Gain.vst3").user_edit(PARAM_INVERT, 1.0));
        let tone = sine(440.0, RATE, 0.1, 0.5, 2);
        let out = run(&mut c, &tone, 2);
        let tail = &out[out.len() - 200..];
        let want: Vec<f32> = tone[tone.len() - 200..].iter().map(|x| -x).collect();
        assert_eq!(tail, &want[..], "inverted");
    }
    let tone = sine(440.0, RATE, 1.5, 0.5, 2);
    let limit = max_abs_step(&tone, 2) + 0.01;
    let without = Dsp::default();
    let with = rig.dsp(&[CID_GAIN]);
    let mut chain = Chain::new(RATE, 2, &without, None);
    let mut out = tone.clone();
    let block = 512;
    let blocks = tone.len() / 2 / block;
    for (i, piece) in out.chunks_mut(block * 2).enumerate().take(blocks) {
        if i == 10 {
            chain.configure(&with, None);
        }
        if i == blocks / 2 {
            assert!(chain.processed(), "the plugin came in");
            chain.configure(&without, None);
        }
        chain.process(piece);
        chain.maintain();
    }
    let step = max_abs_step(&out, 2);
    assert!(step < limit, "click: step {step} > {limit}");
    // In, then out again: the end is the dry tone.
    assert!(!chain.processed());
    let n = blocks * block * 2;
    assert_eq!(&out[n - 400..n], &tone[n - 400..n]);
    // Inverted in the middle.
    let mid = (blocks / 2 - 2) * block * 2;
    assert_eq!(out[mid], -tone[mid]);
}

#[test]
fn a_new_sample_rate_sets_the_plugin_up_again() {
    let rig = Rig::new("rates", &[("Gain.vst3", gain_cfg())]);
    rig.scan();
    let src = white_noise(2 * 4000, 0.5, 8);
    let mut a = rig.chain(&[CID_GAIN], 48_000, 2);
    assert_eq!(run(&mut a, &src, 2), src);
    drop(a);
    let mut b = rig.chain(&[CID_GAIN], 44_100, 2);
    assert!(b.processed());
    assert_eq!(run(&mut b, &src, 2), src);
    let log = rig.probe("Gain.vst3").log();
    let setups: Vec<&String> = log
        .iter()
        .filter(|l| l.starts_with("processor.setupProcessing("))
        .collect();
    assert!(setups.iter().any(|l| l.ends_with(",48000)")), "{setups:?}");
    assert!(setups.iter().any(|l| l.ends_with(",44100)")), "{setups:?}");
    // Each setup with the component inactive (setActive(false) first).
    let mut active = false;
    for l in &log {
        match l.as_str() {
            "component.setActive(true)" => active = true,
            "component.setActive(false)" => active = false,
            s if s.starts_with("processor.setupProcessing(") => assert!(!active, "{log:?}"),
            _ => {}
        }
    }
}

/// Polls the engine until `done` matches an event (or panics after 30 s).
fn run_until(
    e: &mut lorem::audio::engine::Engine,
    done: impl Fn(&lorem::audio::engine::Event) -> bool,
) {
    use lorem::audio::engine::Backend;
    let start = Instant::now();
    loop {
        if e.poll().iter().any(&done) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "timeout");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The engine (decode thread, capture output, no device) plays through the
/// plugin from the first sample: a run waits for its instance.
#[test]
fn the_engine_plays_through_the_plugin_from_the_first_sample() {
    use lorem::audio::engine::{Backend, Engine, Event, Source};
    use lorem::audio::fixtures::{sweep, write_wav, Pcm};
    use lorem::audio::output::{OutFormat, OutputKind};
    use std::sync::Mutex;
    let rig = Rig::new("engine", &[("Gain.vst3", gain_cfg())]);
    rig.scan();
    // Gain down to ×0.5 through the plugin's editor, then the instance idles.
    {
        let _c = rig.chain(&[CID_GAIN], RATE, 2);
        assert!(rig.probe("Gain.vst3").user_edit(PARAM_GAIN, 0.25));
    }
    let signal = sweep(RATE, 2, RATE as usize, 0.6);
    let path = rig.root.join("sweep.wav");
    write_wav(&path, RATE, 2, Pcm::F32, &signal).expect("write");
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Capture {
        format: OutFormat {
            rate: RATE,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_dsp(rig.dsp(&[CID_GAIN]));
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    drop(e);
    let out = std::mem::take(&mut *sink.lock().expect("sink"));
    assert_eq!(out.len(), signal.len());
    let worst = out
        .iter()
        .zip(&signal)
        .map(|(o, s)| (o - s * 0.5).abs())
        .fold(0.0f32, f32::max);
    assert!(worst < 1e-6, "off by {worst}");
}
