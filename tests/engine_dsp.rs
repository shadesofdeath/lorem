//! Engine DSP chain with the lossless capture output (no audio device, no sound):
//! ReplayGain scale, untouched neutral chain, equalizer, parametric equalizer and
//! crossfeed (Faz 26), speed, crossfade and the pause/stop fades (README §8.1).

use lorem::audio::dsp::analysis::{channel, max_abs_step, sine, tone_amplitude};
use lorem::audio::dsp::crossfeed::{CrossfeedPreset, CrossfeedSettings};
use lorem::audio::dsp::peq::{Band, BandKind, PeqSettings};
use lorem::audio::engine::{Backend, Dsp, Engine, Event, Source};
use lorem::audio::fixtures::{write_wav, Pcm};
use lorem::audio::output::{OutFormat, OutputKind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-dsp-{}-{name}", std::process::id()));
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

/// Polls until `done` matches an event (or panics after 30 s); returns all events.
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

fn len(sink: &Arc<Mutex<Vec<f32>>>) -> usize {
    sink.lock().expect("sink").len()
}

/// Waits until the sink holds at least `n` samples.
fn wait_len(sink: &Arc<Mutex<Vec<f32>>>, n: usize) {
    let start = Instant::now();
    while len(sink) < n {
        assert!(start.elapsed() < Duration::from_secs(30), "sink stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits until the sink stops growing for 300 ms.
fn wait_still(sink: &Arc<Mutex<Vec<f32>>>) {
    let start = Instant::now();
    let mut last = len(sink);
    let mut since = Instant::now();
    while since.elapsed() < Duration::from_millis(300) {
        std::thread::sleep(Duration::from_millis(10));
        let n = len(sink);
        if n != last {
            last = n;
            since = Instant::now();
        }
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "sink never settled"
        );
    }
}

#[test]
fn neutral_chain_is_untouched_and_replaygain_scales() {
    let dir = temp_dir("rg");
    let rate = 44100;
    let signal = sine(1000.0, rate, 1.0, 0.5, 2);
    let path = dir.join("tone.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(taken(&sink), signal, "every stage neutral: bit-exact");
    let mut src = Source::file(&path);
    src.gain = 0.25;
    e.play(2, src, 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let got = taken(&sink);
    assert_eq!(got.len(), signal.len());
    assert!(got.iter().zip(&signal).all(|(g, s)| *g == s * 0.25));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn equalizer_flat_is_bit_identical_and_bands_shape_the_tone() {
    let dir = temp_dir("eq");
    let rate = 44100;
    // 62 Hz + 4 kHz, 2 s.
    let low = sine(62.0, rate, 2.0, 0.2, 2);
    let high = sine(4000.0, rate, 2.0, 0.2, 2);
    let signal: Vec<f32> = low.iter().zip(&high).map(|(a, b)| a + b).collect();
    let path = dir.join("mix.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    e.set_dsp(Dsp {
        eq_enabled: true,
        ..Dsp::default()
    });
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(taken(&sink), signal, "enabled but flat: bit-identical");
    let mut bands = [0.0f32; 10];
    bands[1] = 12.0; // 62 Hz
    e.set_dsp(Dsp {
        eq_enabled: true,
        eq_bands_db: bands,
        ..Dsp::default()
    });
    e.play(2, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let got = channel(&taken(&sink), 2, 0);
    assert_eq!(got.len(), signal.len() / 2);
    // Steady state (after the filter settles).
    let mid = &got[rate as usize / 2..rate as usize * 3 / 2];
    let a62 = tone_amplitude(mid, rate as f32, 62.0);
    let a4k = tone_amplitude(mid, rate as f32, 4000.0);
    assert!((a62 / 0.2 - 3.98).abs() < 0.4, "62 Hz gain {}", a62 / 0.2);
    assert!((a4k / 0.2 - 1.0).abs() < 0.08, "4 kHz gain {}", a4k / 0.2);
    // Disabled again: untouched.
    e.set_dsp(Dsp {
        eq_enabled: false,
        eq_bands_db: bands,
        ..Dsp::default()
    });
    e.play(3, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 3 }));
    assert_eq!(taken(&sink), signal);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Faz 26: the parametric equalizer runs in the chain; a tone through a band
/// changes level as `PeqSettings::response_db` predicts, and off or flat is
/// bit-identical.
#[test]
fn parametric_eq_shapes_the_tone_as_its_response_predicts() {
    let dir = temp_dir("peq");
    let rate = 44100;
    // 100 Hz + 3 kHz, 2 s.
    let low = sine(100.0, rate, 2.0, 0.2, 2);
    let high = sine(3000.0, rate, 2.0, 0.2, 2);
    let signal: Vec<f32> = low.iter().zip(&high).map(|(a, b)| a + b).collect();
    let path = dir.join("mix.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    // Enabled without bands: flat, bit-identical.
    e.set_dsp(Dsp {
        peq: PeqSettings {
            enabled: true,
            ..PeqSettings::default()
        },
        ..Dsp::default()
    });
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    assert_eq!(taken(&sink), signal, "enabled but flat: bit-identical");
    // A +9 dB peak at 100 Hz, a -4 dB high shelf at 2 kHz and -3 dB of preamp.
    let peq = PeqSettings {
        enabled: true,
        preamp_db: -3.0,
        bands: vec![
            Band::new(BandKind::Peak, 100.0, 9.0, 1.0),
            Band::new(BandKind::HighShelf, 2000.0, -4.0, 0.7),
        ],
    };
    e.set_dsp(Dsp {
        peq: peq.clone(),
        ..Dsp::default()
    });
    e.play(2, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let out = taken(&sink);
    assert_eq!(out.len(), signal.len());
    for ch in 0..2 {
        let got = channel(&out, 2, ch);
        // Steady state (after the filters settle).
        let mid = &got[rate as usize / 2..rate as usize * 3 / 2];
        for freq in [100.0f32, 3000.0] {
            let want = 10f64.powf(peq.response_db(f64::from(freq), rate) / 20.0);
            let gain = f64::from(tone_amplitude(mid, rate as f32, freq) / 0.2);
            assert!(
                (gain / want - 1.0).abs() < 0.03,
                "channel {ch}, {freq} Hz: gain {gain}, predicted {want}"
            );
        }
    }
    // Switched off again (bands kept): untouched.
    e.set_dsp(Dsp {
        peq: PeqSettings {
            enabled: false,
            ..peq
        },
        ..Dsp::default()
    });
    e.play(3, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 3 }));
    assert_eq!(taken(&sink), signal, "switched off: bit-identical");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Faz 26: the crossfeed feeds each channel into the other as its response
/// predicts on a stereo output, leaves other outputs alone, and is bit-identical
/// when off.
#[test]
fn crossfeed_mixes_the_channels_of_a_stereo_output_only() {
    let dir = temp_dir("crossfeed");
    let rate = 44100;
    // 300 Hz on the left only, 2 s.
    let left = sine(300.0, rate, 2.0, 0.3, 1);
    let signal: Vec<f32> = left.iter().flat_map(|&l| [l, 0.0]).collect();
    let path = dir.join("left.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    let settings = CrossfeedPreset::Default.settings();
    e.set_dsp(Dsp {
        crossfeed: settings,
        ..Dsp::default()
    });
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let out = taken(&sink);
    assert_eq!(out.len(), signal.len());
    let (direct_db, cross_db) = settings.response_db(300.0, rate);
    let span = rate as usize / 2..rate as usize * 3 / 2;
    let l = tone_amplitude(&channel(&out, 2, 0)[span.clone()], rate as f32, 300.0);
    let r = tone_amplitude(&channel(&out, 2, 1)[span], rate as f32, 300.0);
    let (want_l, want_r) = (10f64.powf(direct_db / 20.0), 10f64.powf(cross_db / 20.0));
    assert!(cross_db < -3.0, "the cross path is quieter: {cross_db} dB");
    assert!(
        (f64::from(l / 0.3) / want_l - 1.0).abs() < 0.03,
        "direct {} vs {want_l}",
        l / 0.3
    );
    assert!(
        (f64::from(r / 0.3) / want_r - 1.0).abs() < 0.03,
        "cross {} vs {want_r}",
        r / 0.3
    );
    // Off: untouched.
    e.set_dsp(Dsp::default());
    e.play(2, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert_eq!(taken(&sink), signal, "off: bit-identical");
    drop(e);

    // A mono output: the crossfeed does not apply (same samples as off).
    let mono = |crossfeed: CrossfeedSettings| {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let kind = OutputKind::Capture {
            format: OutFormat {
                rate,
                channels: 1,
                mask: 0x4,
            },
            sink: Arc::clone(&sink),
        };
        let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
        e.set_dsp(Dsp {
            crossfeed,
            ..Dsp::default()
        });
        e.play(1, Source::file(&path), 0, false);
        run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
        taken(&sink)
    };
    let off = mono(CrossfeedSettings::default());
    assert_eq!(off.len(), signal.len() / 2);
    assert_eq!(mono(settings), off, "mono output: no crossfeed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Faz 26: switched off during playback, the parametric equalizer and the
/// crossfeed fade out (no click), the run drops them and the output is the source
/// again, sample for sample. The paced capture drains in real time like a device,
/// so the switch lands in the middle of the track (the decode-ahead is 300 ms).
#[test]
fn parametric_eq_and_crossfeed_fade_out_when_switched_off() {
    let dir = temp_dir("peq-off");
    let rate = 44100;
    let signal = sine(440.0, rate, 2.0, 0.4, 2);
    let path = dir.join("tone.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let sink = Arc::new(Mutex::new(Vec::new()));
    let kind = OutputKind::PacedCapture {
        format: OutFormat {
            rate,
            channels: 2,
            mask: 0x3,
        },
        sink: Arc::clone(&sink),
    };
    let mut e = Engine::new(kind, Arc::new(|| {})).expect("engine");
    e.set_dsp(Dsp {
        peq: PeqSettings {
            enabled: true,
            preamp_db: -6.0,
            bands: vec![Band::new(BandKind::Peak, 440.0, 6.0, 2.0)],
        },
        crossfeed: CrossfeedPreset::JanMeier.settings(),
        ..Dsp::default()
    });
    e.play(1, Source::file(&path), 0, false);
    // Half a second of processed audio, then off.
    wait_len(&sink, rate as usize);
    e.set_dsp(Dsp::default());
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    e.stop();
    drop(e);
    let out = taken(&sink);
    // Underruns are padded with exact zeros: compare up to the last sound.
    let end = |v: &[f32]| v.iter().rposition(|&x| x != 0.0).map_or(0, |i| i + 1);
    let (out_end, sig_end) = (end(&out), end(&signal));
    let second = rate as usize * 2;
    assert!(out_end >= second * 3 / 2, "{out_end} samples");
    assert!(
        out[out_end - second..out_end] == signal[sig_end - second..sig_end],
        "the last second is the source again"
    );
    // Something was processed before.
    let k = out_end.min(sig_end);
    assert!(out[out_end - k..out_end - second] != signal[sig_end - k..sig_end - second]);
    // Fades, not jumps: no step much larger than the tone's own.
    let limit = max_abs_step(&signal, 2) * 2.0;
    let step = max_abs_step(&out[..out_end], 2);
    assert!(step <= limit, "click: {step} > {limit}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn speed_shortens_the_output_and_positions_stay_in_track_time() {
    let dir = temp_dir("speed");
    let rate = 44100;
    let signal = sine(440.0, rate, 2.0, 0.5, 2);
    let path = dir.join("tone.wav");
    write_wav(&path, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    e.set_dsp(Dsp {
        speed: 2.0,
        ..Dsp::default()
    });
    e.play(1, Source::file(&path), 0, false);
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 1 }));
    let got = channel(&taken(&sink), 2, 0);
    let frames = got.len() as f64;
    assert!(
        (frames - f64::from(rate)).abs() < f64::from(rate) * 0.02,
        "2 s at 2.00× = 1 s, got {frames} frames"
    );
    // The pitch stays: still a 440 Hz tone.
    let mid = &got[got.len() / 4..got.len() * 3 / 4];
    let a440 = tone_amplitude(mid, rate as f32, 440.0);
    let a880 = tone_amplitude(mid, rate as f32, 880.0);
    assert!(a440 > 0.35 && a880 < 0.05, "440 Hz {a440}, 880 Hz {a880}");
    // The last position is the end of the track (track time, not output time).
    let (token, ms) = e.position();
    assert_eq!(token, 1);
    assert!((1940..=2060).contains(&ms), "end position {ms} ms");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crossfade_overlaps_the_tracks_with_equal_power() {
    let dir = temp_dir("xfade");
    let rate = 44100;
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    write_wav(&a, rate, 2, Pcm::F32, &sine(440.0, rate, 3.0, 0.5, 2)).expect("write a");
    write_wav(&b, rate, 2, Pcm::F32, &sine(1000.0, rate, 3.0, 0.5, 2)).expect("write b");
    let (mut e, sink) = capture(rate);
    e.play(1, Source::file(&a), 0, false);
    let mut next = Source::file(&b);
    next.xfade_ms = 1000;
    e.set_next(Some((2, next)));
    let events = run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    assert!(events
        .iter()
        .any(|ev| matches!(ev, Event::TrackChanged { token: 2 })));
    let got = channel(&taken(&sink), 2, 0);
    let r = rate as usize;
    // 3 s + 3 s − ~1 s of overlap (started on a decode chunk boundary).
    let overlap = 6 * r - got.len();
    assert!(
        overlap > r - 4096 && overlap <= r,
        "overlap {overlap} frames"
    );
    let start = 3 * r - overlap;
    let tone = |from: usize, f: f32| tone_amplitude(&got[from..from + r / 10], rate as f32, f);
    // Before the fade: A alone; after it: B alone.
    assert!(tone(r, 440.0) > 0.45 && tone(r, 1000.0) < 0.02);
    assert!(tone(start + overlap + r / 2, 1000.0) > 0.45);
    assert!(tone(start + overlap + r / 2, 440.0) < 0.02);
    // Half way: both at cos(π/4) · 0.5 ≈ 0.354 (equal power).
    let mid = start + overlap / 2 - r / 20;
    let (a_mid, b_mid) = (tone(mid, 440.0), tone(mid, 1000.0));
    assert!((a_mid - 0.354).abs() < 0.04, "outgoing {a_mid}");
    assert!((b_mid - 0.354).abs() < 0.04, "incoming {b_mid}");
    // The end: B's last samples (nothing of B was lost).
    let want_tail = sine(1000.0, rate, 3.0, 0.5, 2);
    let want_tail = channel(&want_tail, 2, 0);
    let n = r / 2;
    assert_eq!(&got[got.len() - n..], &want_tail[want_tail.len() - n..]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn same_track_without_crossfade_stays_gapless() {
    let dir = temp_dir("gapless");
    let rate = 44100;
    let a = dir.join("a.wav");
    let signal = sine(440.0, rate, 1.0, 0.5, 2);
    write_wav(&a, rate, 2, Pcm::F32, &signal).expect("write");
    let (mut e, sink) = capture(rate);
    e.play(1, Source::file(&a), 0, false);
    e.set_next(Some((2, Source::file(&a))));
    run_until(&mut e, |ev| matches!(ev, Event::Ended { token: 2 }));
    let got = taken(&sink);
    let want: Vec<f32> = signal.iter().chain(&signal).copied().collect();
    assert_eq!(got, want);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pause_fades_out_and_resume_fades_back_in_stop_fades_out() {
    let dir = temp_dir("fade");
    let rate = 8000u32;
    let fade = (rate / 10) as usize; // 100 ms
    let dc = vec![0.5f32; rate as usize * 2 * 30];
    let path = dir.join("dc.wav");
    write_wav(&path, rate, 2, Pcm::F32, &dc).expect("write");
    let (mut e, sink) = capture(rate);
    e.set_dsp(Dsp {
        fade_ms: 100,
        ..Dsp::default()
    });
    e.play(1, Source::file(&path), 0, false);
    wait_len(&sink, rate as usize);
    e.pause(true);
    wait_still(&sink);
    let got = channel(&taken(&sink), 2, 0);
    // The fade's last write may end with exact zeros (the fader is silent).
    let end = got.iter().rposition(|v| *v != 0.0).map_or(0, |i| i + 1);
    assert!(end > fade + 10 && got.len() - end < fade);
    let tail = &got[end - fade..end];
    assert!(
        tail[fade - 1] < 0.01,
        "silent at the end: {}",
        tail[fade - 1]
    );
    assert!(got[end - fade - 5] > 0.499, "full level before the fade");
    assert!(tail.windows(2).all(|w| w[1] <= w[0] + 1e-6), "fades out");
    // Resume: from silence back to full level within the fade.
    e.pause(false);
    wait_len(&sink, rate as usize);
    let got = channel(&taken(&sink), 2, 0);
    assert!(got[0] < 0.01, "starts from silence: {}", got[0]);
    assert!(
        got[..fade].windows(2).all(|w| w[1] >= w[0] - 1e-6),
        "fades in"
    );
    assert!(got[fade + 10] > 0.49, "full level after the fade");
    // Stop: fades out what is buffered, then the device closes.
    e.stop();
    wait_still(&sink);
    let got = channel(&taken(&sink), 2, 0);
    if let Some(last) = got.last() {
        assert!(*last < 0.5, "faded at the stop: {last}");
        assert!(got.windows(2).all(|w| w[1] <= w[0] + 1e-6));
    }
    // A new track after the stop starts at full level.
    e.play(2, Source::file(&path), 0, false);
    wait_len(&sink, rate as usize);
    let got = taken(&sink);
    assert_eq!(got[0], 0.5);
    e.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
