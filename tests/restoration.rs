//! Faz 48: click and hum removal in the engine, with the lossless capture output
//! (no audio device, no sound): click removal's look-ahead is invisible (the
//! timeline, gapless joins and the length stay exact) and hum removal finds the
//! mains frequency by itself.

use lorem::audio::dsp::analysis::{channel, music_like, sine, tone_amplitude};
use lorem::audio::dsp::chain::Effect;
use lorem::audio::dsp::declick::DeclickSettings;
use lorem::audio::dsp::dehum::{self, DehumSettings, Mains};
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{quantize, write_wav, Pcm};
use lorem::audio::output::{OutFormat, OutputKind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-vinyl-{}-{name}", std::process::id()));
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

/// Click removal on, at the front of the default chain.
fn declick() -> Dsp {
    let mut d = Dsp {
        declick: DeclickSettings {
            enabled: true,
            ..DeclickSettings::default()
        },
        ..Dsp::default()
    };
    d.chain.insert(0, Effect::DeClick);
    d
}

/// A clean recording passes click removal untouched: split into two files at an
/// odd frame it joins gaplessly, bit for bit, with no frame lost or added (the
/// look-ahead is skipped at the start and flushed at the end); from a start
/// position the output begins exactly there.
#[test]
fn click_removal_keeps_the_timeline_gapless_joins_and_the_length() {
    let dir = temp_dir("declick");
    let rate = 44_100u32;
    let signal: Vec<f32> = music_like(rate, 2.3, 2, 11)
        .into_iter()
        .map(|s| quantize(s, Pcm::I16))
        .collect();
    let cut = 44_101usize;
    let (a, b, whole) = (dir.join("a.wav"), dir.join("b.wav"), dir.join("w.wav"));
    write_wav(&a, rate, 2, Pcm::I16, &signal[..cut * 2]).expect("write a");
    write_wav(&b, rate, 2, Pcm::I16, &signal[cut * 2..]).expect("write b");
    write_wav(&whole, rate, 2, Pcm::I16, &signal).expect("write whole");

    let (mut e, sink) = capture(rate);
    e.set_dsp(declick());
    e.play(1, Source::file(&a), 0, false);
    e.set_next(Some((2, Source::file(&b))));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let changed: Vec<u64> = events
        .iter()
        .filter_map(|ev| match ev {
            Event::TrackChanged { token } => Some(*token),
            _ => None,
        })
        .collect();
    assert_eq!(changed, vec![1, 2], "{events:?}");
    let got = taken(&sink);
    assert_eq!(got.len(), signal.len(), "no frame lost or added");
    let first_diff = got.iter().zip(&signal).position(|(g, s)| g != s);
    assert_eq!(first_diff, None, "output differs from the source");
    let (tok, ms) = e.position();
    assert_eq!(tok, 2);
    let len_b = (signal.len() / 2 - cut) as u64 * 1000 / u64::from(rate);
    assert!(ms.abs_diff(len_b) <= 2, "position {ms} vs {len_b}");
    drop(e);

    // From 500 ms on.
    let (mut e, sink) = capture(rate);
    e.set_dsp(declick());
    e.play(3, Source::file(&whole), 500, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 3 }));
    let got = taken(&sink);
    let from = rate as usize / 2 * 2;
    assert_eq!(got.len(), signal.len() - from);
    assert!(got == signal[from..], "the output starts at the position");
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 60 Hz hum and its harmonics under a 1 kHz tone, hum removal on Auto: it finds
/// 60 Hz, the hum drops by more than 40 dB and the tone stays within 0.1 dB.
#[test]
fn hum_removal_finds_the_mains_and_takes_the_hum_out() {
    let dir = temp_dir("dehum");
    let rate = 48_000u32;
    let secs = 5.0;
    let tone = sine(1000.0, rate, secs, 0.25, 2);
    let mut x = tone.clone();
    for (k, amp) in [(1, 0.05f32), (2, 0.02), (3, 0.03), (5, 0.01)] {
        for (s, h) in x.iter_mut().zip(sine(60.0 * k as f32, rate, secs, amp, 2)) {
            *s += h;
        }
    }
    let path = dir.join("hum.wav");
    write_wav(&path, rate, 2, Pcm::F32, &x).expect("write");
    let (mut e, sink) = capture(rate);
    let mut dsp = Dsp {
        dehum: DehumSettings {
            enabled: true,
            mains: Mains::Auto,
            ..DehumSettings::default()
        },
        ..Dsp::default()
    };
    dsp.chain.insert(0, Effect::DeHum);
    e.set_dsp(dsp);
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let got = taken(&sink);
    assert_eq!(got.len(), x.len(), "no delay, no frame lost");
    assert_eq!(dehum::last_detected(), Some(60));
    // The last second: long after the decision (2 s) and the filters' settling.
    let late = |v: &[f32]| channel(&v[v.len() - 2 * rate as usize..], 2, 0);
    let (got, src) = (late(&got), late(&x));
    for k in [1, 2, 3, 5] {
        let f = 60.0 * k as f32;
        let down = 20.0
            * (tone_amplitude(&src, rate as f32, f) / tone_amplitude(&got, rate as f32, f)).log10();
        assert!(down >= 40.0, "{f} Hz down {down:.1} dB");
    }
    let tone_db = 20.0
        * (tone_amplitude(&got, rate as f32, 1000.0) / tone_amplitude(&src, rate as f32, 1000.0))
            .log10();
    assert!(tone_db.abs() < 0.1, "1 kHz changed by {tone_db:.3} dB");
    drop(e);
    let _ = std::fs::remove_dir_all(&dir);
}
