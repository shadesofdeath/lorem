//! ReplayGain scanner (README §8.1, §19): EBU Tech 3341 reference level, album values,
//! the scan job and the tag round trip in every writable family (no network, no sound);
//! Faz 46: true peak (EBU Tech 3341 inter-sample peaks) and loudness range (EBU Tech
//! 3342), checked against `ebur128` itself.

use lorem::app::rgscan::{album_groups, RgEvent, RgScan, ScanFile};
use lorem::audio::dsp::analysis::sine;
use lorem::audio::fixtures::{
    write_flac, write_m4a_stub, write_mp3_silent, write_opus_silent, write_wav, Pcm,
};
use lorem::audio::replaygain::{album, measure, to_db, REFERENCE_LUFS};
use lorem::library::track::TrackInfo;
use lorem::tags::write::{write, Edit};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-rg-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

/// Peak amplitude of a sine at `dbfs`.
fn amp(dbfs: f32) -> f32 {
    10f32.powf(dbfs / 20.0)
}

#[test]
fn ebu_3341_reference_tone_reads_minus_23_lufs() {
    let dir = temp_dir("ebu");
    let path = dir.join("tone.wav");
    // EBU Tech 3341 case 1: stereo 1 kHz sine, −23 dBFS on both channels, 20 s.
    let tone = sine(1000.0, 48000, 20.0, amp(-23.0), 2);
    write_wav(&path, 48000, 2, Pcm::F32, &tone).expect("write");
    let m = measure(&path, 0, None, &AtomicBool::new(false)).expect("measure");
    assert!((m.loudness - -23.0).abs() <= 0.1, "{} LUFS", m.loudness);
    assert!(
        (m.sample_peak - f64::from(amp(-23.0))).abs() < 0.002,
        "peak {}",
        m.sample_peak
    );
    // 1 kHz at 48 kHz: barely any inter-sample overshoot.
    assert!(m.true_peak >= m.sample_peak && m.true_peak < m.sample_peak * 1.01);
    // A steady tone has no loudness range.
    assert!(m.lra < 0.1, "{} LU", m.lra);
    let v = m.values();
    assert!((v.gain_db - (REFERENCE_LUFS + 23.0)).abs() <= 0.1);
    let text = v.texts(false).0;
    let stored: f64 = text.trim_end_matches(" dB").parse().expect("gain text");
    assert!((stored - 5.0).abs() <= 0.1, "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn album_values_join_the_tracks_and_take_the_highest_peak() {
    let dir = temp_dir("album");
    let loud = dir.join("loud.wav");
    let quiet = dir.join("quiet.wav");
    write_wav(
        &loud,
        44100,
        2,
        Pcm::F32,
        &sine(1000.0, 44100, 10.0, amp(-13.0), 2),
    )
    .expect("w");
    write_wav(
        &quiet,
        44100,
        2,
        Pcm::F32,
        &sine(1000.0, 44100, 10.0, amp(-33.0), 2),
    )
    .expect("w");
    let no = AtomicBool::new(false);
    let a = measure(&loud, 0, None, &no).expect("loud");
    let b = measure(&quiet, 0, None, &no).expect("quiet");
    assert!((a.loudness - -13.0).abs() < 0.15 && (b.loudness - -33.0).abs() < 0.15);
    let v = album(&[&a, &b]).expect("album");
    // Joint gating: the quiet track lies more than 10 LU below the album's ungated
    // loudness (≈ −16 LUFS), so the relative gate leaves the loud one: −13 LUFS.
    assert!(
        (v.gain_db - (REFERENCE_LUFS + 13.0)).abs() < 0.15,
        "{}",
        v.gain_db
    );
    assert!((v.sample_peak - a.sample_peak).abs() < 1e-9);
    assert!((v.true_peak - a.true_peak).abs() < 1e-9);
    assert!(album(&[]).is_none());
    // A region of a file is measured on its own.
    let first = measure(&loud, 0, Some(2000), &no).expect("region");
    assert!((first.loudness - a.loudness).abs() < 0.2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn scan_job_reports_progress_and_skips_silence() {
    let dir = temp_dir("job");
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    let silent = dir.join("silent.wav");
    write_wav(&a, 44100, 2, Pcm::F32, &sine(440.0, 44100, 3.0, 0.3, 2)).expect("w");
    write_wav(&b, 44100, 2, Pcm::F32, &sine(440.0, 44100, 3.0, 0.1, 2)).expect("w");
    write_wav(&silent, 44100, 2, Pcm::F32, &vec![0.0; 44100 * 2]).expect("w");
    let file = |p: &PathBuf, group| ScanFile {
        path: p.to_string_lossy().into_owned(),
        start_ms: 0,
        end_ms: None,
        group,
    };
    let scan = RgScan::start(
        vec![file(&a, Some(0)), file(&b, Some(0)), file(&silent, None)],
        None,
    );
    let start = Instant::now();
    let mut progress = Vec::new();
    let mut finished = Vec::new();
    let results = loop {
        let mut done = None;
        for e in scan.take() {
            match e {
                RgEvent::Progress { done, total, last } => {
                    progress.push((done, total));
                    finished.extend(last.map(|(i, r)| (i, r.is_ok())));
                }
                RgEvent::Done { results } => done = Some(results),
            }
        }
        if let Some(r) = done {
            break r;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "scan timed out");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(progress.first(), Some(&(0, 3)));
    assert_eq!(progress.last(), Some(&(3, 3)));
    // Every file's values arrive as it is done (the results window fills in).
    finished.sort_unstable();
    assert_eq!(finished, vec![(0, true), (1, true), (2, false)]);
    assert_eq!(results.len(), 3);
    let edit = |i: usize| match results[i].edit(false) {
        Some(Edit::ReplayGain { track, album }) => (track, album),
        other => panic!("{other:?}"),
    };
    let (ta, aa) = edit(0);
    let (tb, ab) = edit(1);
    // Same album: one album value; track values differ by the 9.54 dB level step.
    assert_eq!(aa, ab);
    assert!(aa.is_some());
    let gain = |t: &Option<(String, String)>| -> f64 {
        let s = &t.as_ref().expect("track").0;
        s.trim_end_matches(" dB").parse().expect("gain")
    };
    assert!((gain(&tb) - gain(&ta) - 9.54).abs() < 0.1, "{ta:?} {tb:?}");
    assert!(matches!(&results[2].track, Err(e) if e == "silence"));
    assert!(results[2].edit(false).is_none() && results[2].album.is_none());
    assert_eq!(results[0].path, a.to_string_lossy());
    assert!(
        scan.finished() || {
            std::thread::sleep(Duration::from_millis(100));
            scan.finished()
        }
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn album_groups_follow_album_and_album_artist() {
    let t = |album: &str, aa: &str, artist: &str| TrackInfo {
        album: album.into(),
        album_artist: aa.into(),
        artist: artist.into(),
        ..Default::default()
    };
    let tracks = [
        t("Night Ferry", "", "Low Tide"),
        t("night ferry", "", "LOW TIDE"),
        t("Night Ferry", "Various", "Someone"),
        t("", "", "Low Tide"),
    ];
    let refs: Vec<&TrackInfo> = tracks.iter().collect();
    assert_eq!(album_groups(&refs), vec![Some(0), Some(0), Some(1), None]);
}

#[test]
fn replaygain_tags_round_trip_and_can_be_removed() {
    let dir = temp_dir("tags");
    let tone = sine(440.0, 44100, 1.0, 0.25, 2);
    let flac = dir.join("a.flac");
    write_flac(&flac, 44100, 2, Pcm::I16, &tone).expect("flac");
    let mp3 = dir.join("b.mp3");
    write_mp3_silent(&mp3, 2, 1152 * 20).expect("mp3");
    let m4a = dir.join("c.m4a");
    write_m4a_stub(&m4a, 44100, 2, 44100).expect("m4a");
    let opus = dir.join("d.opus");
    write_opus_silent(&opus, 2, 50).expect("opus");
    let wav = dir.join("e.wav");
    write_wav(&wav, 44100, 2, Pcm::I16, &tone).expect("wav");
    for path in [&flac, &mp3, &m4a, &opus, &wav] {
        let edit = Edit::ReplayGain {
            track: Some(("-6.53 dB".into(), "0.988123".into())),
            album: Some(("-7.10 dB".into(), "1.012000".into())),
        };
        write(path, &[edit]).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let t = lorem::tags::read::read(path).expect("read");
        let name = path.display();
        assert_eq!(t.rg_track_gain, Some(-6.53), "{name}");
        assert_eq!(t.rg_track_peak, Some(0.988123), "{name}");
        assert_eq!(t.rg_album_gain, Some(-7.10), "{name}");
        assert_eq!(t.rg_album_peak, Some(1.012), "{name}");
        // A track-only scan keeps the album pair.
        let edit = Edit::ReplayGain {
            track: Some(("1.00 dB".into(), "0.500000".into())),
            album: None,
        };
        write(path, &[edit]).expect("track only");
        let t = lorem::tags::read::read(path).expect("read");
        assert_eq!(
            (t.rg_track_gain, t.rg_album_gain),
            (Some(1.0), Some(-7.10)),
            "{name}"
        );
        write(path, &[Edit::RemoveReplayGain]).expect("remove");
        let t = lorem::tags::read::read(path).expect("read");
        assert_eq!(
            (
                t.rg_track_gain,
                t.rg_track_peak,
                t.rg_album_gain,
                t.rg_album_peak
            ),
            (None, None, None, None),
            "{name}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stereo frames: every channel the same.
fn stereo(mono: &[f32]) -> Vec<f32> {
    mono.iter().flat_map(|&s| [s, s]).collect()
}

/// `ebur128` over the same samples: (sample peak, true peak, LRA, integrated).
fn reference(rate: u32, samples: &[f32]) -> (f64, f64, f64, f64) {
    use ebur128::{EbuR128, Mode};
    let mut e = EbuR128::new(2, rate, Mode::I | Mode::TRUE_PEAK | Mode::LRA).expect("ebur128");
    e.add_frames_f32(samples).expect("frames");
    let sp = e
        .sample_peak(0)
        .expect("sp")
        .max(e.sample_peak(1).expect("sp"));
    let tp = e.true_peak(0).expect("tp").max(e.true_peak(1).expect("tp"));
    (
        sp,
        tp,
        e.loudness_range().expect("lra"),
        e.loudness_global().expect("i"),
    )
}

/// Faz 46: a full-scale sine at a quarter of the sample rate, 45° out of phase with
/// the samples: every sample reads ±1.0 (0 dBFS), the waveform between them peaks at
/// √2 (+3.01 dBTP). EBU Tech 3341 allows +0.2 / −0.4 dB for true peak meters.
#[test]
fn inter_sample_peaks_read_above_full_scale() {
    let dir = temp_dir("truepeak");
    let path = dir.join("isp.wav");
    let rate = 48000;
    let mono: Vec<f32> = (0..rate as usize * 5)
        .map(|n| {
            let phase = std::f64::consts::FRAC_PI_4 + n as f64 * std::f64::consts::FRAC_PI_2;
            (std::f64::consts::SQRT_2 * phase.sin()) as f32
        })
        .collect();
    let samples = stereo(&mono);
    write_wav(&path, rate, 2, Pcm::F32, &samples).expect("write");
    let m = measure(&path, 0, None, &AtomicBool::new(false)).expect("measure");
    let (sp, tp) = (to_db(m.sample_peak), to_db(m.true_peak));
    assert!(sp.abs() < 0.01, "sample peak {sp:.3} dBFS");
    assert!(tp > 0.0 && tp > sp + 2.5, "true peak {tp:.3} dBTP");
    assert!((tp - 3.01).abs() <= 0.4, "true peak {tp:.3} dBTP");
    let v = m.values();
    assert_eq!(v.true_peak_db(), tp);
    // The peak tags take the sample peak unless the option says otherwise.
    assert_eq!(v.texts(false).1, format!("{:.6}", m.sample_peak));
    assert_eq!(v.texts(true).1, format!("{:.6}", m.true_peak));
    assert!(m.true_peak > 1.0);
    // The values are ebur128's own.
    let (rsp, rtp, _, ri) = reference(rate, &samples);
    assert!((m.sample_peak - rsp).abs() < 1e-6 && (m.true_peak - rtp).abs() < 1e-6);
    assert!((m.loudness - ri).abs() < 1e-6);
    let _ = std::fs::remove_dir_all(&dir);
}

/// EBU Tech 3342 cases 1–3: 20 s of a 1 kHz sine at one level, then 20 s at another;
/// the loudness range is the step (10, 5 and 20 LU, ±1 LU).
#[test]
fn loudness_range_follows_ebu_3342() {
    let dir = temp_dir("lra");
    let rate = 48000;
    let no = AtomicBool::new(false);
    for (case, first, second, want) in [
        (1, -20.0, -30.0, 10.0),
        (2, -20.0, -15.0, 5.0),
        (3, -40.0, -20.0, 20.0),
    ] {
        let mut samples = sine(1000.0, rate, 20.0, amp(first), 2);
        samples.extend(sine(1000.0, rate, 20.0, amp(second), 2));
        let path = dir.join(format!("case{case}.wav"));
        write_wav(&path, rate, 2, Pcm::F32, &samples).expect("write");
        let m = measure(&path, 0, None, &no).expect("measure");
        assert!((m.lra - want).abs() <= 1.0, "case {case}: {} LU", m.lra);
        let (_, _, rlra, _) = reference(rate, &samples);
        assert!((m.lra - rlra).abs() < 1e-6, "case {case}");
        assert_eq!(m.values().lra, m.lra);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Faz 46: an album's range covers all its tracks' short-term loudness together; its
/// true peak is the highest of the tracks.
#[test]
fn album_range_and_true_peak_join_the_tracks() {
    let dir = temp_dir("album-lra");
    let rate = 48000;
    let no = AtomicBool::new(false);
    let loud = dir.join("loud.wav");
    let quiet = dir.join("quiet.wav");
    write_wav(
        &loud,
        rate,
        2,
        Pcm::F32,
        &sine(1000.0, rate, 20.0, amp(-20.0), 2),
    )
    .expect("w");
    write_wav(
        &quiet,
        rate,
        2,
        Pcm::F32,
        &sine(1000.0, rate, 20.0, amp(-30.0), 2),
    )
    .expect("w");
    let a = measure(&loud, 0, None, &no).expect("loud");
    let b = measure(&quiet, 0, None, &no).expect("quiet");
    assert!(a.lra < 0.5 && b.lra < 0.5, "{} {}", a.lra, b.lra);
    let v = album(&[&a, &b]).expect("album");
    assert!((v.lra - 10.0).abs() <= 1.0, "album {} LU", v.lra);
    assert_eq!(v.true_peak, a.true_peak.max(b.true_peak));
    assert_eq!(v.sample_peak, a.sample_peak.max(b.sample_peak));
    let _ = std::fs::remove_dir_all(&dir);
}
