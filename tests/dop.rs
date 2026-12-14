//! DSD over PCM (DoP, Faz 27) end to end, without a DoP DAC and without sound: DSD
//! files play through simulated exclusive-mode devices whose bytes are captured, or
//! through the shared-mode capture; the device bytes are unpacked and compared with the
//! source bits. No real audio device is opened.
//!
//! The binary installs the counting allocator for the no-allocation check, whose
//! counters are process-wide; capture sinks allocate on the audio thread, so the
//! engine tests run one at a time ([`serial`]).

use lorem::audio::decoder::dsd::{write_dff_bits, write_dsf_bits, DffInfoText};
use lorem::audio::dop::{self, DopPacker, DsdOutput, DsdPath, RawDsdReader, IDLE};
use lorem::audio::dsp::chain::Effect;
use lorem::audio::dsp::convert::SampleFormat::{self, I24In32, I24Packed, I32};
use lorem::audio::dsp::convolver::{ConvolverSettings, ImpulseResponse};
use lorem::audio::dsp::crossfeed::CrossfeedPreset;
use lorem::audio::dsp::declick::DeclickSettings;
use lorem::audio::dsp::dehum::{DehumSettings, Mains};
use lorem::audio::dsp::eq::BAND_COUNT;
use lorem::audio::dsp::peq::{Band, BandKind, PeqSettings};
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{quantize, sweep, write_wav, Pcm};
use lorem::audio::output::{device_samples, DeviceFormat, OutFormat, OutputKind, SimDevice};
use lorem::sys::alloc::{zone_stats, Counting};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[global_allocator]
static ALLOC: Counting = Counting;

static SERIAL: Mutex<()> = Mutex::new(());

/// Runs engine tests one at a time.
fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

const DSD64: u32 = 2_822_400;

/// A unique temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lorem-dop-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        Temp(d)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn xorshift(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

/// `channels` streams of `len` pseudo-random DSD bytes (MSB first), different per
/// channel.
fn random_dsd(channels: usize, len: usize, seed: u32) -> Vec<Vec<u8>> {
    let mut state = seed | 1;
    (0..channels)
        .map(|_| (0..len).map(|_| xorshift(&mut state) as u8).collect())
        .collect()
}

fn dsf(dir: &Temp, name: &str, rate: u32, data: &[Vec<u8>]) -> PathBuf {
    let path = dir.path(name);
    let file = write_dsf_bits(data, data[0].len() as u64 * 8, rate, None);
    std::fs::write(&path, file).expect("write dsf");
    path
}

fn dff(dir: &Temp, name: &str, rate: u32, data: &[Vec<u8>]) -> PathBuf {
    let path = dir.path(name);
    let file = write_dff_bits(data, rate, DffInfoText::default(), None);
    std::fs::write(&path, file).expect("write dff");
    path
}

/// A capturing simulated exclusive-mode device taking `formats` (empty: everything).
fn sim(formats: Vec<(u32, SampleFormat)>) -> (OutputKind, Arc<Mutex<Vec<u8>>>) {
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::Simulated(SimDevice {
        format: OutFormat {
            rate: 48000,
            channels: 2,
            mask: 0x3,
        },
        formats,
        sink: Some(Arc::clone(&sink)),
    });
    (kind, sink)
}

fn engine(kind: OutputKind, mode: DsdOutput) -> Engine {
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_dsd_output(mode);
    e
}

/// Polls until `done` matches an event (or panics after 20 s); returns all events.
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
            start.elapsed() < Duration::from_secs(20),
            "timeout; events: {all:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn wait_position(e: &Engine, want: (u64, u64)) {
    let start = Instant::now();
    while e.position() != want {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "position {:?}, want {want:?}",
            e.position()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The `Event::Output`s: device formats and warnings.
fn outputs(events: &[Event]) -> Vec<(DeviceFormat, Option<String>)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            Event::Output { device, warning } => Some((*device, warning.clone())),
            _ => None,
        })
        .collect()
}

fn tokens(events: &[Event], f: impl Fn(&Event) -> Option<u64>) -> Vec<u64> {
    events.iter().filter_map(f).collect()
}

fn dop_device(rate: u32, channels: u16, sample: SampleFormat) -> DeviceFormat {
    DeviceFormat {
        rate,
        channels,
        sample,
        exclusive: true,
    }
}

/// Idle bytes per channel a fresh DoP stream at `rate` starts with.
fn prime_bytes(rate: u32) -> usize {
    (u64::from(rate) * dop::PRIME_MS / 1000) as usize * 2
}

/// The source bits per channel behind the priming idle, as the device must get them.
fn primed(rate: u32, data: &[Vec<u8>]) -> Vec<Vec<u8>> {
    data.iter()
        .map(|d| {
            let mut v = vec![IDLE; prime_bytes(rate)];
            v.extend_from_slice(d);
            v
        })
        .collect()
}

fn take(sink: &Arc<Mutex<Vec<u8>>>) -> Vec<u8> {
    std::mem::take(&mut *sink.lock().expect("sink"))
}

#[test]
fn dop_reaches_the_device_bit_perfect_whatever_the_dsp() {
    let _serial = serial();
    let dir = Temp::new("bitperfect");
    let data = random_dsd(2, 88_200, 1); // 0.25 s of DSD64
    let path = dsf(&dir, "a.dsf", DSD64, &data);
    let (kind, sink) = sim(vec![(176_400, I24In32), (88_200, I24In32)]);
    let mut e = engine(kind, DsdOutput::Dop);
    // Volume, ReplayGain, both equalizers, crossfeed, the convolver, click and hum
    // removal, the chain's order, speed and fades do not apply to DoP.
    e.set_volume_db(-12.0);
    let ir =
        ImpulseResponse::new(PathBuf::from("ir.wav"), 44_100, vec![vec![0.5, 0.25]]).expect("ir");
    e.set_dsp(Dsp {
        eq_enabled: true,
        eq_preamp_db: -3.0,
        eq_bands_db: [6.0; BAND_COUNT],
        peq: PeqSettings {
            enabled: true,
            preamp_db: -4.0,
            bands: vec![Band::new(BandKind::LowShelf, 105.0, 6.0, 0.7)],
        },
        crossfeed: CrossfeedPreset::JanMeier.settings(),
        convolver: ConvolverSettings {
            enabled: true,
            ir: Some(Arc::new(ir)),
            ..ConvolverSettings::default()
        },
        declick: DeclickSettings {
            enabled: true,
            ..DeclickSettings::default()
        },
        dehum: DehumSettings {
            enabled: true,
            mains: Mains::Hz50,
            ..DehumSettings::default()
        },
        chain: vec![
            Effect::DeClick,
            Effect::Convolver,
            Effect::Crossfeed,
            Effect::DeHum,
            Effect::Equalizer,
            Effect::ParametricEq,
        ],
        plugins: Vec::new(),
        speed: 1.5,
        fade_ms: 150,
    });
    let src = Source {
        gain: 0.5,
        ..Source::file(&path)
    };
    e.play(1, src, 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(
        outputs(&events),
        vec![(dop_device(176_400, 2, I24In32), None)]
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        Event::Opened { token: 1, spec, duration_ms: Some(250) }
            if spec.rate == 176_400 && spec.codec == "DSD64" && spec.lossless
    )));
    let path = e.dsd_path(1).expect("DSD path");
    assert_eq!(
        path,
        DsdPath {
            token: 1,
            dsd_rate: DSD64,
            channels: 2,
            dop: true,
            rate: 176_400,
            fallback: None,
        }
    );
    assert_eq!(path.label(), "DSD64 · DoP");
    assert_eq!(path.bit_perfect(), Ok(()));
    assert_eq!(e.dsd_path(2), None);
    let bytes = take(&sink);
    // The first frame: idle under marker 0x05, 24 bits left-justified in 32.
    assert_eq!(bytes[..8], [0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);
    let got = dop::unpack(&bytes, I24In32, 2).expect("DoP framing");
    assert_eq!(got, primed(176_400, &data), "idle, then the source bits");
    let (token, ms) = e.position();
    assert_eq!(token, 1);
    assert!(ms.abs_diff(250) <= 1, "position {ms}");
}

#[test]
fn dop_formats_rates_and_containers() {
    let _serial = serial();
    let dir = Temp::new("formats");
    struct Case {
        dsd_rate: u32,
        channels: usize,
        dff: bool,
        device: Vec<(u32, SampleFormat)>,
        want: DeviceFormat,
    }
    let cases = [
        // Packed 24-bit when that is all the device takes at 176.4 kHz.
        Case {
            dsd_rate: DSD64,
            channels: 2,
            dff: false,
            device: vec![(176_400, I24Packed), (88_200, I24In32)],
            want: dop_device(176_400, 2, I24Packed),
        },
        // DSD128 mono from DSDIFF on a 32-bit device.
        Case {
            dsd_rate: 5_644_800,
            channels: 1,
            dff: true,
            device: vec![(352_800, I32)],
            want: dop_device(352_800, 1, I32),
        },
        // DSD256 at 705.6 kHz on a device taking anything: 24 bits in 32 first.
        Case {
            dsd_rate: 11_289_600,
            channels: 2,
            dff: false,
            device: vec![],
            want: dop_device(705_600, 2, I24In32),
        },
        // The 48 kHz family: DSD64 at 3.072 MHz → 192 kHz.
        Case {
            dsd_rate: 3_072_000,
            channels: 2,
            dff: true,
            device: vec![(192_000, I24In32)],
            want: dop_device(192_000, 2, I24In32),
        },
    ];
    for (i, c) in cases.iter().enumerate() {
        // 0.1 s of DSD.
        let len = (c.dsd_rate / 80) as usize;
        let data = random_dsd(c.channels, len, 100 + i as u32);
        let path = if c.dff {
            dff(&dir, &format!("{i}.dff"), c.dsd_rate, &data)
        } else {
            dsf(&dir, &format!("{i}.dsf"), c.dsd_rate, &data)
        };
        let (kind, sink) = sim(c.device.clone());
        let mut e = engine(kind, DsdOutput::Dop);
        e.play(1, Source::file(&path), 0, false);
        let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
        assert_eq!(outputs(&events), vec![(c.want, None)], "case {i}");
        let path = e.dsd_path(1).expect("DSD path");
        assert!(path.dop, "case {i}: {path:?}");
        assert_eq!(path.rate, c.want.rate);
        let bytes = take(&sink);
        let got = dop::unpack(&bytes, c.want.sample, c.channels).expect("framing");
        assert_eq!(got, primed(c.want.rate, &data), "case {i}");
    }
}

#[test]
fn refused_dop_falls_back_to_pcm_and_says_why() {
    let _serial = serial();
    let dir = Temp::new("refused");
    let a = random_dsd(2, 88_200, 7);
    let b = random_dsd(2, 88_200, 8);
    let pa = dsf(&dir, "a.dsf", DSD64, &a);
    let pb = dsf(&dir, "b.dsf", DSD64, &b);
    // The device takes 88.2 kHz but not the DoP rate.
    let (kind, sink) = sim(vec![(88_200, I24In32)]);
    let mut e = engine(kind, DsdOutput::Dop);
    e.play(1, Source::file(&pa), 0, false);
    e.set_next(Some((2, Source::file(&pb))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let pcm = dop_device(88_200, 2, I24In32);
    // Opened in PCM, then the reason, once: the next track is not tried again and
    // joins gaplessly on the same device.
    assert_eq!(
        outputs(&events),
        vec![
            (pcm, None),
            (
                pcm,
                Some("DoP unavailable: no supported format".to_string())
            )
        ]
    );
    assert_eq!(
        tokens(&events, |ev| match ev {
            Event::TrackChanged { token } => Some(*token),
            _ => None,
        }),
        vec![1, 2]
    );
    for token in [1, 2] {
        let path = e.dsd_path(token).expect("DSD path");
        assert_eq!(
            path,
            DsdPath {
                token,
                dsd_rate: DSD64,
                channels: 2,
                dop: false,
                rate: 88_200,
                fallback: Some(dop::REASON_FORMAT),
            }
        );
        assert_eq!(path.label(), "DSD64 · PCM 88.2 kHz");
        assert!(path.bit_perfect().is_err());
    }
    // PCM conversion: 22 050 frames per track at 88.2 kHz, no DoP framing.
    let bytes = take(&sink);
    assert_eq!(bytes.len(), 2 * 22_050 * 2 * 4);
    assert!(dop::unpack(&bytes, I24In32, 2).is_err());
    assert!(device_samples(&bytes, I24In32)
        .iter()
        .any(|&v| v.abs() > 1 << 16));
}

#[test]
fn shared_mode_and_dop_off_convert_to_pcm() {
    let _serial = serial();
    let dir = Temp::new("pcm");
    let data = random_dsd(2, 88_200, 9);
    let path = dsf(&dir, "a.dsf", DSD64, &data);
    // Shared mode: DoP needs exclusive mode.
    let floats = Arc::new(Mutex::new(Vec::new()));
    let shared = OutputKind::Capture {
        format: OutFormat {
            rate: 88_200,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&floats),
    };
    let mut e = engine(shared, DsdOutput::Dop);
    e.play(1, Source::file(&path), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let warnings: Vec<_> = outputs(&events).into_iter().filter_map(|o| o.1).collect();
    assert_eq!(warnings, vec!["DoP unavailable: shared mode".to_string()]);
    let p = e.dsd_path(1).expect("DSD path");
    assert_eq!(
        (p.dop, p.rate, p.fallback),
        (false, 88_200, Some(dop::REASON_SHARED))
    );
    let pcm = floats.lock().expect("floats").clone();
    assert_eq!(pcm.len(), 22_050 * 2);
    assert!(pcm.iter().any(|s| s.abs() > 1e-3), "PCM, not DoP payloads");
    drop(e);
    // DoP off (the default) on an exclusive device: PCM conversion, nothing to report.
    let (kind, sink) = sim(vec![]);
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.play(1, Source::file(&path), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let outs = outputs(&events);
    assert_eq!(outs.len(), 1);
    assert_eq!(
        (outs[0].0.rate, outs[0].0.exclusive, &outs[0].1),
        (88_200, true, &None)
    );
    let p = e.dsd_path(1).expect("DSD path");
    assert_eq!((p.dop, p.fallback), (false, None));
    assert_eq!(p.label(), "DSD64 · PCM 88.2 kHz");
    assert!(!take(&sink).is_empty());
    // Switching DoP on applies to the tracks opened afterwards.
    e.set_dsd_output(DsdOutput::Dop);
    e.play(2, Source::file(&path), 0, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert_eq!(
        outputs(&events),
        vec![(dop_device(176_400, 2, I24In32), None)]
    );
    assert!(e.dsd_path(2).expect("DSD path").dop);
    let got = dop::unpack(&take(&sink), I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &data));
}

#[test]
fn dop_tracks_join_gaplessly_with_running_markers() {
    let _serial = serial();
    let dir = Temp::new("gapless");
    let a = random_dsd(2, 70_560, 11); // 0.2 s
    let b = random_dsd(2, 52_920, 12); // 0.15 s
    let pa = dsf(&dir, "a.dsf", DSD64, &a);
    let pb = dff(&dir, "b.dff", DSD64, &b);
    let (kind, sink) = sim(vec![(176_400, I24In32)]);
    let mut e = engine(kind, DsdOutput::Dop);
    e.play(1, Source::file(&pa), 0, false);
    e.set_next(Some((2, Source::file(&pb))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    // One device for both: no reopen, no second priming.
    assert_eq!(
        outputs(&events),
        vec![(dop_device(176_400, 2, I24In32), None)]
    );
    let changed = tokens(&events, |ev| match ev {
        Event::TrackChanged { token } => Some(*token),
        _ => None,
    });
    assert_eq!(changed, vec![1, 2]);
    assert!(e.dsd_path(2).expect("DSD path").dop);
    let joined: Vec<Vec<u8>> = a
        .iter()
        .zip(&b)
        .map(|(x, y)| [x.as_slice(), y.as_slice()].concat())
        .collect();
    // `unpack` checks that the markers alternate across the join.
    let got = dop::unpack(&take(&sink), I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &joined));
    let (token, ms) = e.position();
    assert_eq!(token, 2);
    assert!(ms.abs_diff(150) <= 1, "position {ms}");
}

#[test]
fn dop_and_pcm_tracks_reopen_the_device() {
    let _serial = serial();
    let dir = Temp::new("reopen");
    let dsd = random_dsd(2, 35_280, 13); // 0.1 s
    let pd = dsf(&dir, "a.dsf", DSD64, &dsd);
    let rate = 44_100u32;
    let wav: Vec<f32> = sweep(rate, 2, 4410, 0.8)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let pw = dir.path("b.wav");
    write_wav(&pw, rate, 2, Pcm::I16, &wav).expect("write wav");
    let pcm24: Vec<i32> = wav
        .iter()
        .map(|&s| ((f64::from(s) * 32768.0).round() as i32) << 8)
        .collect();
    let (kind, sink) = sim(vec![(176_400, I24In32), (rate, I24In32)]);
    let mut e = engine(kind, DsdOutput::Dop);
    let dop_part = (prime_bytes(176_400) + 35_280) / 2 * 2 * 4;
    // DoP → PCM: the DoP stream plays out, then the device reopens for PCM.
    e.play(1, Source::file(&pd), 0, false);
    e.set_next(Some((2, Source::file(&pw))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert_eq!(
        outputs(&events),
        vec![
            (dop_device(176_400, 2, I24In32), None),
            (dop_device(rate, 2, I24In32), None)
        ]
    );
    let bytes = take(&sink);
    assert_eq!(bytes.len(), dop_part + wav.len() * 4);
    let got = dop::unpack(&bytes[..dop_part], I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &dsd));
    assert_eq!(device_samples(&bytes[dop_part..], I24In32), pcm24);
    // PCM → DoP: a fresh DoP stream (primed again) after the PCM track.
    e.play(3, Source::file(&pw), 0, false);
    e.set_next(Some((4, Source::file(&pd))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 4 }));
    assert_eq!(
        outputs(&events),
        vec![
            (dop_device(rate, 2, I24In32), None),
            (dop_device(176_400, 2, I24In32), None)
        ]
    );
    let bytes = take(&sink);
    let split = wav.len() * 4;
    assert_eq!(bytes.len(), split + dop_part);
    assert_eq!(device_samples(&bytes[..split], I24In32), pcm24);
    let got = dop::unpack(&bytes[split..], I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &dsd));
    assert_eq!(e.dsd_path(3), None, "not a DSD track");
    assert!(e.dsd_path(4).expect("DSD path").dop);
}

#[test]
fn seeks_and_cue_regions_land_on_exact_dop_frames() {
    let _serial = serial();
    let dir = Temp::new("seek");
    let data = random_dsd(2, 352_800, 14); // 1 s
    let path = dsf(&dir, "long.dsf", DSD64, &data);
    let (kind, sink) = sim(vec![(176_400, I24In32)]);
    let mut e = engine(kind, DsdOutput::Dop);
    // Paused, so nothing is consumed before the seek.
    e.play(1, Source::file(&path), 0, true);
    run_until(&mut e, |ev| matches!(ev, Event::TrackChanged { token: 1 }));
    e.seek(1, Source::file(&path), 500);
    wait_position(&e, (1, 500));
    assert!(
        sink.lock().expect("sink").is_empty(),
        "paused: nothing sent"
    );
    e.pause(false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    // 500 ms = DoP frame 88 200 = byte 176 400 of each channel.
    let tail: Vec<Vec<u8>> = data.iter().map(|d| d[176_400..].to_vec()).collect();
    let got = dop::unpack(&take(&sink), I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &tail));
    // A CUE track (100–300 ms) started 50 ms in: frames 26 460..52 920.
    let region = Source {
        start_ms: 100,
        end_ms: Some(300),
        ..Source::file(&path)
    };
    e.play(2, region, 50, false);
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert!(events.iter().any(|ev| matches!(
        ev,
        Event::Opened {
            token: 2,
            duration_ms: Some(200),
            ..
        }
    )));
    let part: Vec<Vec<u8>> = data.iter().map(|d| d[52_920..105_840].to_vec()).collect();
    let got = dop::unpack(&take(&sink), I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &part));
    assert_eq!(e.position(), (2, 200));
    // The raw reader selects the same bytes for that region.
    let mut r = RawDsdReader::open(&path).expect("reader");
    r.set_range_ms(150, Some(300));
    let mut bufs = vec![Vec::new(); 2];
    let n = r.read(&mut bufs, usize::MAX).expect("read");
    assert_eq!(n, 4096 - 52_920 % 4096, "DSF reads stop at block ends");
    assert_eq!(bufs[1][..], part[1][..n]);
}

#[test]
fn mute_sends_idle_and_pause_never_ramps() {
    let _serial = serial();
    let dir = Temp::new("mute");
    let data = random_dsd(2, 105_840, 15); // 0.3 s
    let path = dsf(&dir, "a.dsf", DSD64, &data);
    let (kind, sink) = sim(vec![(176_400, I24In32)]);
    let mut e = engine(kind, DsdOutput::Dop);
    // Muted: idle in place of the music, which still plays to its end.
    e.set_volume_db(f32::NEG_INFINITY);
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let got = dop::unpack(&take(&sink), I24In32, 2).expect("framing");
    for g in &got {
        assert_eq!(g.len(), prime_bytes(176_400) + 105_840);
        assert!(g.iter().all(|&b| b == IDLE));
    }
    assert_eq!(e.position().0, 1);
    // Any other volume does not apply; pausing and resuming (with a fade set) neither
    // ramps nor drops nor adds anything.
    e.set_volume_db(-20.0);
    e.set_dsp(Dsp {
        fade_ms: 300,
        ..Dsp::default()
    });
    e.play(2, Source::file(&path), 0, true);
    run_until(&mut e, |ev| matches!(ev, Event::TrackChanged { token: 2 }));
    for _ in 0..3 {
        e.pause(false);
        std::thread::sleep(Duration::from_millis(3));
        e.pause(true);
        std::thread::sleep(Duration::from_millis(10));
    }
    e.pause(false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let got = dop::unpack(&take(&sink), I24In32, 2).expect("framing");
    assert_eq!(got, primed(176_400, &data));
}

#[test]
fn files_unpack_to_their_bits_through_the_packer() {
    let dir = Temp::new("files");
    let data = random_dsd(3, 10_001, 16);
    let files = [
        dsf(&dir, "a.dsf", DSD64, &data),
        dff(&dir, "a.dff", DSD64, &data),
    ];
    for f in files {
        let mut r = RawDsdReader::open(&f).expect("open");
        assert_eq!((r.channels(), r.len()), (3, 10_001));
        let mut packer = DopPacker::new(3);
        let mut words = Vec::new();
        let mut bufs = vec![Vec::new(); 3];
        loop {
            let n = r.read(&mut bufs, 777).expect("read");
            if n == 0 {
                break;
            }
            let slices: Vec<&[u8]> = bufs.iter().map(Vec::as_slice).collect();
            packer.push(&slices, &mut words);
        }
        packer.finish(&mut words);
        let mut bytes = vec![0u8; words.len() * 3];
        dop::write_words(&words, I24Packed, &mut bytes);
        let back = dop::unpack(&bytes, I24Packed, 3).expect("framing");
        for (b, d) in back.iter().zip(&data) {
            assert_eq!(&b[..10_001], &d[..], "{}", f.display());
            assert_eq!(b[10_001], IDLE, "odd length: idle byte after the last");
        }
        assert_eq!(
            dop::probe(&f),
            Some(dop::DsdProbe {
                dsd_rate: DSD64,
                channels: 3
            })
        );
    }
    assert_eq!(dop::probe(Path::new("missing.dsf")), None);
}

/// README §19 for DoP: the audio thread's DoP render cycle (priming, packing, pause on
/// idle, mute, seek) does not allocate. Real-time simulated device, nothing captured.
#[test]
fn dop_playback_does_not_allocate_on_the_audio_thread() {
    if !cfg!(debug_assertions) {
        return;
    }
    let _serial = serial();
    let dir = Temp::new("noalloc");
    let data = random_dsd(2, 352_800 * 3, 17); // 3 s
    let path = dsf(&dir, "a.dsf", DSD64, &data);
    let kind = OutputKind::Simulated(SimDevice {
        format: OutFormat {
            rate: 48000,
            channels: 2,
            mask: 0x3,
        },
        formats: Vec::new(),
        sink: None,
    });
    let mut e = engine(kind, DsdOutput::Dop);
    let run_for = |e: &mut Engine, ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            for ev in e.poll() {
                if let Event::Error { reason, .. } | Event::DeviceError { reason } = ev {
                    panic!("playback failed: {reason}");
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    e.play(1, Source::file(&path), 0, false);
    let start = Instant::now();
    while e.position().1 < 300 {
        run_for(&mut e, 10);
        assert!(start.elapsed() < Duration::from_secs(10), "no playback");
    }
    assert!(e.dsd_path(1).expect("DSD path").dop);
    let before = zone_stats();
    run_for(&mut e, 600);
    e.set_volume_db(-6.0);
    run_for(&mut e, 200);
    e.set_volume_db(f32::NEG_INFINITY);
    run_for(&mut e, 200);
    e.set_volume_db(0.0);
    e.pause(true);
    run_for(&mut e, 300);
    e.pause(false);
    run_for(&mut e, 200);
    e.seek(1, Source::file(&path), 2000);
    run_for(&mut e, 300);
    let after = zone_stats();
    let (token, ms) = e.position();
    e.stop();
    drop(e);
    assert_eq!(token, 1);
    assert!(
        ms >= 2100,
        "playback went on after the seek (position {ms} ms)"
    );
    assert!(after.entries - before.entries >= 50, "render cycles ran");
    assert_eq!(
        after.allocs - before.allocs,
        0,
        "allocations while playing DoP"
    );
}
