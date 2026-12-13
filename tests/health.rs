//! Library health checks (user request): FFT, dynamic range, transcode detection, the
//! decode test and FLAC MD5, the one-pass file analysis, duplicates and album
//! consistency (no network, no sound).

use lorem::audio::decoder;
use lorem::audio::dsp::analysis::{sine, white_noise};
use lorem::audio::fixtures::{quantize, write_flac, write_mp3_silent, write_wav, Pcm};
use lorem::audio::fixtures_mf::{write_encoded, Encoded};
use lorem::health::consistency::{
    check_consistency, ConsistencyOptions, ConsistencyReport, IssueKind, TagField,
};
use lorem::health::dr::{album_dr, to_db, DrMeter, DrResult};
use lorem::health::duplicates::{compare_quality, find_duplicates, DuplicateOptions, Strictness};
use lorem::health::fft::{hann, power_spectrum, Complex, Fft, RealFft};
use lorem::health::lossless::{
    classify, find_cutoff, InconclusiveReason, Spectrum, SpectrumAnalyzer, Verdict, FFT_SIZE,
};
use lorem::health::normalize::{album_key, artist_key, text_key, title_key};
use lorem::health::verify::{
    parse_streaminfo, read_streaminfo, IssueKind as DecodeIssueKind, Md5Check,
};
use lorem::health::{analyze, Checks, FileReport, HealthError, TrackRecord};
use lorem::library::track::TrackInfo;
use std::cmp::Ordering as CmpOrdering;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const RATE: u32 = 44_100;

/// A folder under %TEMP% unique to the test, removed when dropped.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lorem-health-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        Temp(d)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(path: &Path, checks: Checks) -> FileReport {
    analyze(path, checks, &AtomicBool::new(false), &mut |_| {}).expect("analyze")
}

fn interleave(left: &[f32], right: &[f32]) -> Vec<f32> {
    left.iter().zip(right).flat_map(|(&l, &r)| [l, r]).collect()
}

// ---------------------------------------------------------------------------------------
// FFT

/// Naive DFT in double precision.
fn dft(input: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let n = input.len();
    (0..n)
        .map(|k| {
            let (mut re, mut im) = (0.0, 0.0);
            for (j, &(xr, xi)) in input.iter().enumerate() {
                let (s, c) = (-2.0 * PI * ((j * k) % n) as f64 / n as f64).sin_cos();
                re += xr * c - xi * s;
                im += xr * s + xi * c;
            }
            (re, im)
        })
        .collect()
}

/// Largest error of `got` against `want`, relative to the largest magnitude of `want`.
fn relative_error(got: &[Complex], want: &[(f64, f64)]) -> f64 {
    let scale = want
        .iter()
        .map(|&(r, i)| (r * r + i * i).sqrt())
        .fold(1e-9, f64::max);
    got.iter()
        .zip(want)
        .map(|(g, &(r, i))| (f64::from(g.re) - r).hypot(f64::from(g.im) - i))
        .fold(0.0, f64::max)
        / scale
}

#[test]
fn fft_matches_a_naive_dft() {
    for n in [1usize, 2, 4, 8, 16, 32, 128, 512, 1024] {
        let fft = Fft::new(n).expect("power of two");
        assert_eq!(fft.size(), n);
        let re = white_noise(n, 1.0, 7 + n as u32);
        let im = white_noise(n, 1.0, 1000 + n as u32);
        let mut data: Vec<Complex> = re
            .iter()
            .zip(&im)
            .map(|(&r, &i)| Complex::new(r, i))
            .collect();
        let input: Vec<(f64, f64)> = data
            .iter()
            .map(|c| (f64::from(c.re), f64::from(c.im)))
            .collect();
        assert!(fft.forward(&mut data));
        let err = relative_error(&data, &dft(&input));
        assert!(err < 1e-5, "n = {n}: relative error {err}");
    }
}

#[test]
fn inverse_fft_restores_the_input() {
    let fft = Fft::new(256).expect("fft");
    let original: Vec<Complex> = white_noise(256, 1.0, 3)
        .iter()
        .map(|&r| Complex::new(r, -0.5 * r))
        .collect();
    let mut data = original.clone();
    assert!(fft.forward(&mut data));
    assert!(fft.inverse(&mut data));
    for (a, b) in data.iter().zip(&original) {
        assert!((a.re - b.re).abs() < 1e-5 && (a.im - b.im).abs() < 1e-5);
    }
}

#[test]
fn real_fft_matches_a_naive_dft() {
    for n in [2usize, 4, 8, 16, 64, 512, 2048] {
        let mut fft = RealFft::new(n).expect("power of two");
        assert_eq!((fft.size(), fft.bins()), (n, n / 2 + 1));
        let x = white_noise(n, 1.0, 11 + n as u32);
        let input: Vec<(f64, f64)> = x.iter().map(|&v| (f64::from(v), 0.0)).collect();
        let mut out = vec![Complex::ZERO; fft.bins()];
        assert!(fft.forward(&x, &mut out));
        let err = relative_error(&out, &dft(&input)[..n / 2 + 1]);
        assert!(err < 1e-5, "n = {n}: relative error {err}");
    }
}

#[test]
fn fft_sizes_are_checked() {
    assert!(Fft::new(0).is_none());
    assert!(Fft::new(12).is_none());
    assert!(RealFft::new(1).is_none());
    assert!(RealFft::new(6).is_none());
    let fft = Fft::new(8).expect("fft");
    assert!(!fft.forward(&mut [Complex::ZERO; 4]));
    let mut real = RealFft::new(8).expect("real fft");
    assert!(
        !real.forward(&[0.0; 8], &mut [Complex::ZERO; 4]),
        "needs 5 bins"
    );
    assert!(!real.forward(&[0.0; 7], &mut [Complex::ZERO; 5]));
}

#[test]
fn hann_window_is_periodic_and_adds_up_to_one_at_half_overlap() {
    let n = 64;
    let w = hann(n);
    assert_eq!(w.len(), n);
    assert!(w[0].abs() < 1e-7);
    assert!((w[n / 2] - 1.0).abs() < 1e-7);
    for j in 1..n / 2 {
        assert!((w[j] - w[n - j]).abs() < 1e-6, "symmetric");
        assert!((w[j] + w[j + n / 2] - 1.0).abs() < 1e-6, "overlap-add");
    }
}

#[test]
fn power_spectrum_puts_a_bin_centred_sine_into_its_bin() {
    let (n, k, amp) = (1024usize, 37usize, 0.5f32);
    let x: Vec<f32> = (0..n)
        .map(|j| amp * (2.0 * PI * (k * j) as f64 / n as f64).sin() as f32)
        .collect();
    let mut fft = RealFft::new(n).expect("fft");
    let mut bins = vec![Complex::ZERO; fft.bins()];
    assert!(fft.forward(&x, &mut bins));
    let mut power = vec![0.0f32; bins.len()];
    power_spectrum(&bins, &mut power);
    let expected = (amp * n as f32 / 2.0).powi(2);
    assert!(
        (power[k] - expected).abs() / expected < 1e-4,
        "{}",
        power[k]
    );
    let leak = power
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != k)
        .fold(0.0f32, |m, (_, &p)| m.max(p));
    assert!(leak < expected * 1e-8, "leakage {leak}");
}

// ---------------------------------------------------------------------------------------
// Dynamic range

/// Ten-block style test signal at 1 kHz (3,000 frames per 3 s block): per block a square
/// wave ±level, plus single-sample spikes `(index, value)`; both channels the same.
fn blocks_signal(levels: &[f32], spikes: &[(usize, f32)]) -> Vec<f32> {
    let mut mono = Vec::with_capacity(levels.len() * 3000);
    for &a in levels {
        mono.extend((0..3000).map(|i| if i % 2 == 0 { a } else { -a }));
    }
    for &(at, v) in spikes {
        mono[at] = v;
    }
    interleave(&mono, &mono)
}

/// Eight blocks at ±0.1 and two at ±0.2, spikes of 0.9 (block 3) and 0.8 (block 7).
fn dr9_signal() -> Vec<f32> {
    let levels = [0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.1, 0.2, 0.2];
    blocks_signal(&levels, &[(3 * 3000 + 100, 0.9), (7 * 3000 + 5, 0.8)])
}

fn measure(rate: u32, channels: u16, samples: &[f32]) -> DrResult {
    let mut m = DrMeter::new(rate, channels);
    m.push(samples);
    m.finish()
}

#[test]
fn dr_follows_the_published_algorithm() {
    // The loudest 20 % of the ten blocks (two) have RMS 0.2·√2 (a square wave reads √2
    // times its amplitude with the meter's factor 2); the second-highest block peak is
    // 0.8. DR = 20·log10(0.8 / (0.2·√2)) = 20·log10(2·√2) = 30·log10(2) = 9.03 dB.
    let r = measure(1000, 2, &dr9_signal());
    let expected = 30.0 * 2f64.log10();
    assert_eq!((r.blocks, r.frames), (10, 30_000));
    assert_eq!(r.dr, Some(9));
    let precise = r.dr_precise.expect("value");
    assert!((precise - expected).abs() < 1e-4, "{precise}");
    for c in &r.channel_dr {
        assert!((c.expect("channel") - expected).abs() < 1e-4);
    }
    assert!((r.peak - 0.9).abs() < 1e-6);
    assert!((r.peak_dbfs() - 20.0 * 0.9f64.log10()).abs() < 1e-4);
    // Whole-track RMS: Σx² per channel = 6·3000·0.01 + (2999·0.01 + 0.81)
    // + (2999·0.01 + 0.64) + 2·3000·0.04 = 481.43 over 30,000 frames.
    let rms = (2.0 * 481.43 / 30_000.0f64).sqrt();
    assert!((r.rms - rms).abs() < 1e-6, "{} vs {rms}", r.rms);
    assert!((r.rms_dbfs() - to_db(rms)).abs() < 1e-4);
}

#[test]
fn dr_does_not_depend_on_chunks_or_block_order() {
    let signal = dr9_signal();
    let whole = measure(1000, 2, &signal);
    let mut pieces = DrMeter::new(1000, 2);
    let mut rest = &signal[..];
    for size in [2usize, 14, 5998, 6002, 4].iter().cycle() {
        if rest.is_empty() {
            break;
        }
        let (now, later) = rest.split_at((*size).min(rest.len()));
        pieces.push(now);
        rest = later;
    }
    let pieces = pieces.finish();
    assert_eq!(
        (pieces.blocks, pieces.frames, pieces.dr),
        (10, 30_000, Some(9))
    );
    let (a, b) = (pieces.dr_precise.expect("a"), whole.dr_precise.expect("b"));
    assert!((a - b).abs() < 1e-9);
    assert!((pieces.rms - whole.rms).abs() < 1e-12);
    assert_eq!(pieces.peak, whole.peak);
    // The loud blocks first and in the middle: the same value.
    let levels = [0.2, 0.1, 0.1, 0.1, 0.1, 0.2, 0.1, 0.1, 0.1, 0.1];
    let moved = blocks_signal(&levels, &[(2 * 3000 + 10, 0.9), (9 * 3000 + 10, 0.8)]);
    let r = measure(1000, 2, &moved);
    assert!((r.dr_precise.expect("value") - 30.0 * 2f64.log10()).abs() < 1e-4);
}

#[test]
fn sine_reads_dr0_and_square_wave_dr_minus_3() {
    let tone = sine(1000.0, RATE, 12.0, 0.5, 2);
    let r = measure(RATE, 2, &tone);
    assert_eq!((r.blocks, r.dr), (4, Some(0)));
    assert!(r.dr_precise.expect("value").abs() < 0.01);
    assert!(
        (r.rms - 0.5).abs() < 1e-4,
        "a sine reads its amplitude: {}",
        r.rms
    );
    // Square wave: RMS √2·a with the factor 2, peak a: 20·log10(1/√2) = −3.01 dB.
    let r = measure(1000, 2, &blocks_signal(&[0.5; 4], &[]));
    assert_eq!(r.dr, Some(-3));
    assert!((r.dr_precise.expect("value") + 3.0103).abs() < 1e-3);
}

#[test]
fn dr_needs_two_blocks() {
    // Exactly 3 s is one block: no second peak, no value; peak and RMS are measured.
    let tone = sine(1000.0, RATE, 3.0, 0.5, 2);
    let r = measure(RATE, 2, &tone);
    assert_eq!((r.blocks, r.dr, r.dr_precise), (1, None, None));
    assert_eq!(r.channel_dr, vec![None, None]);
    assert!((r.peak - 0.5).abs() < 1e-3);
    assert!((r.rms - 0.5).abs() < 1e-4);
    // One more frame makes a second block: top RMS 0.5, second peak 0.25 → −6.02 dB.
    let mut m = DrMeter::new(RATE, 2);
    m.push(&tone);
    m.push(&[0.25, 0.25]);
    let r = m.finish();
    assert_eq!((r.blocks, r.dr), (2, Some(-6)));
}

#[test]
fn silent_channels_are_left_out() {
    let left_only: Vec<f32> = dr9_signal()
        .chunks_exact(2)
        .flat_map(|f| [f[0], 0.0])
        .collect();
    let r = measure(1000, 2, &left_only);
    assert!(r.channel_dr[1].is_none());
    let left = r.channel_dr[0].expect("left");
    assert!((left - 30.0 * 2f64.log10()).abs() < 1e-4);
    assert_eq!(r.dr_precise, Some(left));
    let r = measure(1000, 2, &vec![0.0; 60_000]);
    assert_eq!((r.dr, r.peak), (None, 0.0));
    assert_eq!(r.peak_dbfs(), f64::NEG_INFINITY);
}

#[test]
fn album_dr_is_the_rounded_mean_of_rounded_track_values() {
    // 9.03, 10.6 and 11.4 round to 9, 11 and 11: mean 10.33, shown as DR10.
    let a = album_dr(&[9.03, 10.6, 11.4]).expect("album");
    assert_eq!((a.dr, a.tracks), (10, 3));
    assert!((a.precise - 31.03 / 3.0).abs() < 1e-9);
    // 10.5 and 11.5 round to 11 and 12; their mean 11.5 rounds to 12 (the precise mean
    // would give 11). NaN is skipped.
    let b = album_dr(&[10.5, 11.5, f64::NAN]).expect("album");
    assert_eq!((b.dr, b.tracks), (12, 2));
    assert_eq!(album_dr(&[]), None);
    assert_eq!(album_dr(&[f64::INFINITY]), None);
}

// ---------------------------------------------------------------------------------------
// Transcode detection

/// Digital Butterworth low-pass of even `order`: cascaded biquads (bilinear transform
/// pre-warped at `cutoff`), in double precision.
fn butterworth(samples: &[f32], cutoff: f64, order: usize) -> Vec<f32> {
    let w0 = 2.0 * PI * cutoff / f64::from(RATE);
    let (sin, cos) = w0.sin_cos();
    let mut out: Vec<f64> = samples.iter().map(|&x| f64::from(x)).collect();
    for k in 1..=order / 2 {
        let q = 1.0 / (2.0 * (PI * (2 * k - 1) as f64 / (2 * order) as f64).sin());
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let (b0, b1) = ((1.0 - cos) / 2.0 / a0, (1.0 - cos) / a0);
        let (a1, a2) = (-2.0 * cos / a0, (1.0 - alpha) / a0);
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for v in out.iter_mut() {
            let x = *v;
            let y = b0 * x + b1 * x1 + b0 * x2 - a1 * y1 - a2 * y2;
            (x2, x1, y2, y1) = (x1, x, y1, y);
            *v = y;
        }
    }
    out.into_iter().map(|v| v as f32).collect()
}

/// First-order low-pass (bilinear transform).
fn one_pole(samples: &[f32], cutoff: f64) -> Vec<f32> {
    let k = (PI * cutoff / f64::from(RATE)).tan();
    let (b, a1) = (k / (1.0 + k), (k - 1.0) / (k + 1.0));
    let (mut x1, mut y1) = (0.0, 0.0);
    samples
        .iter()
        .map(|&x| {
            let x = f64::from(x);
            let y = b * x + b * x1 - a1 * y1;
            (x1, y1) = (x, y);
            y as f32
        })
        .collect()
}

/// Pink (1/f) noise: white noise through Paul Kellet's published filter.
fn pink_noise(len: usize, seed: u32) -> Vec<f32> {
    let mut b = [0.0f64; 7];
    white_noise(len, 1.0, seed)
        .iter()
        .map(|&w| {
            let w = f64::from(w);
            b[0] = 0.99886 * b[0] + w * 0.0555179;
            b[1] = 0.99332 * b[1] + w * 0.0750759;
            b[2] = 0.96900 * b[2] + w * 0.1538520;
            b[3] = 0.86650 * b[3] + w * 0.3104856;
            b[4] = 0.55000 * b[4] + w * 0.5329522;
            b[5] = -0.7616 * b[5] - w * 0.0168980;
            let pink = b.iter().sum::<f64>() + w * 0.5362;
            b[6] = w * 0.115926;
            (pink * 0.1) as f32
        })
        .collect()
}

fn spectrum_of(mono: &[f32], rate: u32) -> Spectrum {
    let mut a = SpectrumAnalyzer::new(rate, 1);
    a.push(mono);
    a.finish()
}

#[test]
fn white_and_pink_noise_are_genuine() {
    let s = spectrum_of(&white_noise(RATE as usize * 10, 0.5, 1), RATE);
    assert_eq!(s.db.len(), FFT_SIZE / 2 + 1);
    assert_eq!((s.windows, s.windows_total), (53, 53));
    assert_eq!(find_cutoff(&s), None);
    assert_eq!(classify(&s, true), Verdict::Genuine);
    let s = spectrum_of(&pink_noise(RATE as usize * 10, 2), RATE);
    assert!(
        s.level_at(1_000.0) - s.level_at(16_000.0) > 9.0,
        "pink falls 12 dB"
    );
    assert_eq!(find_cutoff(&s), None);
    assert_eq!(classify(&s, true), Verdict::Genuine);
}

#[test]
fn steep_low_pass_at_16_khz_is_a_transcode() {
    let cut = butterworth(&white_noise(RATE as usize * 10, 0.4, 3), 16_000.0, 24);
    let s = spectrum_of(&cut, RATE);
    let c = find_cutoff(&s).expect("cutoff");
    println!("24th-order low-pass at 16 kHz: {c:?}");
    assert!((15_600.0..16_600.0).contains(&c.hz), "{c:?}");
    assert!(c.drop_db >= 25.0 && c.steepness > 16.0, "{c:?}");
    match classify(&s, true) {
        Verdict::Transcoded {
            cutoff_hz,
            likely_source,
            confidence,
        } => {
            assert_eq!(cutoff_hz, c.hz);
            assert_eq!(likely_source, "MP3 ≤ 128 kbps");
            assert!((0.5..=1.0).contains(&confidence));
        }
        v => panic!("{v:?}"),
    }
}

#[test]
fn steep_low_pass_at_19_5_khz_is_suspicious() {
    let cut = butterworth(&white_noise(RATE as usize * 10, 0.4, 4), 19_500.0, 24);
    match classify(&spectrum_of(&cut, RATE), true) {
        Verdict::Suspicious {
            cutoff_hz,
            steepness,
        } => {
            assert!((19_000.0..20_500.0).contains(&cutoff_hz), "{cutoff_hz}");
            assert!(steepness > 16.0, "{steepness}");
        }
        v => panic!("{v:?}"),
    }
}

#[test]
fn gentle_roll_off_is_not_a_transcode() {
    let dark = one_pole(&white_noise(RATE as usize * 10, 0.4, 5), 6_000.0);
    let s = spectrum_of(&dark, RATE);
    // A first-order filter at 6 kHz takes some 17 dB off between 10 and 20 kHz, evenly.
    assert!(s.level_at(10_000.0) - s.level_at(20_000.0) > 12.0);
    let v = classify(&s, true);
    assert!(!matches!(v, Verdict::Transcoded { .. }), "{v:?}");
    assert_eq!(v, Verdict::Genuine);
}

#[test]
fn chunking_does_not_change_the_spectrum() {
    let stereo = interleave(
        &white_noise(RATE as usize * 3, 0.4, 8),
        &white_noise(RATE as usize * 3, 0.4, 9),
    );
    let mut whole = SpectrumAnalyzer::new(RATE, 2);
    whole.push(&stereo);
    let mut pieces = SpectrumAnalyzer::new(RATE, 2);
    for chunk in stereo.chunks(2 * 1001) {
        pieces.push(chunk);
    }
    assert_eq!(pieces.finish(), whole.finish());
}

#[test]
fn silence_short_and_unsuitable_audio_is_inconclusive() {
    let inconclusive = |reason| Verdict::Inconclusive { reason };
    let s = spectrum_of(&vec![0.0; RATE as usize * 5], RATE);
    assert!(s.windows_total >= 8 && s.windows == 0);
    assert_eq!(
        classify(&s, true),
        inconclusive(InconclusiveReason::TooQuiet)
    );
    let s = spectrum_of(&white_noise(RATE as usize, 0.5, 6), RATE);
    assert_eq!(
        classify(&s, true),
        inconclusive(InconclusiveReason::TooShort)
    );
    let noise = white_noise(RATE as usize * 3, 0.5, 7);
    let s = spectrum_of(&noise, RATE);
    assert_eq!(
        classify(&s, false),
        inconclusive(InconclusiveReason::LossySource)
    );
    let s = spectrum_of(&noise, 22_050);
    assert_eq!(
        classify(&s, true),
        inconclusive(InconclusiveReason::LowSampleRate)
    );
}

/// A synthetic averaged spectrum: `level` dB up to `wall` Hz, `floor` dB above.
fn stepped(rate: u32, wall: f32, level: f32, floor: f32) -> Spectrum {
    let bin = rate as f32 / FFT_SIZE as f32;
    let db = (0..=FFT_SIZE / 2)
        .map(|k| if k as f32 * bin <= wall { level } else { floor })
        .collect();
    Spectrum {
        rate,
        fft_size: FFT_SIZE,
        db,
        windows: 100,
        windows_total: 100,
    }
}

#[test]
fn verdicts_follow_the_sample_rate() {
    let verdict = |rate, wall| classify(&stepped(rate, wall, -40.0, -150.0), true);
    // Hi-res files: a CD or DAT band means upsampling, a lower one a lossy source.
    match verdict(96_000, 21_000.0) {
        Verdict::Transcoded {
            cutoff_hz,
            likely_source,
            confidence,
        } => {
            assert!((cutoff_hz - 21_000.0).abs() < 100.0, "{cutoff_hz}");
            assert_eq!(likely_source, "44.1 kHz source (upsampled)");
            assert_eq!(confidence, 1.0);
        }
        v => panic!("{v:?}"),
    }
    let source = |v: Verdict| match v {
        Verdict::Transcoded { likely_source, .. } => likely_source,
        v => panic!("{v:?}"),
    };
    assert_eq!(
        source(verdict(88_200, 23_000.0)),
        "48 kHz source (upsampled)"
    );
    assert_eq!(source(verdict(192_000, 16_000.0)), "MP3 ≤ 128 kbps");
    assert_eq!(verdict(96_000, 40_000.0), Verdict::Genuine);
    // 44.1 kHz: 20.8 kHz is a converter's filter, 20 kHz suspicious, 17 kHz lossy.
    assert_eq!(verdict(44_100, 20_800.0), Verdict::Genuine);
    assert!(matches!(
        verdict(44_100, 20_000.0),
        Verdict::Suspicious { .. }
    ));
    assert_eq!(source(verdict(44_100, 17_000.0)), "MP3 128–160 kbps");
    assert_eq!(source(verdict(44_100, 11_000.0)), "lossy ≤ 64 kbps");
    // 32 kHz: the band ends near Nyquist anyway (genuine from 0.93 × 16 kHz).
    assert_eq!(verdict(32_000, 15_200.0), Verdict::Genuine);
    // No step at all.
    let flat = stepped(96_000, 48_000.0, -40.0, -40.0);
    assert_eq!(classify(&flat, true), Verdict::Genuine);
}

#[test]
fn a_step_in_the_noise_floor_is_no_wall() {
    // Music up to 10 kHz, then a floor at −120 dB that drops to −200 dB at 15 kHz: the
    // 15 kHz step is 80 dB under the music and is skipped; the 10 kHz wall is found.
    let mut s = stepped(RATE, 15_000.0, -120.0, -200.0);
    let bin = RATE as f32 / FFT_SIZE as f32;
    for (k, v) in s.db.iter_mut().enumerate() {
        if (k as f32) * bin <= 10_000.0 {
            *v = -40.0;
        }
    }
    let c = find_cutoff(&s).expect("wall");
    assert!((c.hz - 10_000.0).abs() < 100.0, "{c:?}");
    // The same step under content at that level is a wall.
    let c = find_cutoff(&stepped(RATE, 15_000.0, -120.0, -200.0)).expect("wall");
    assert!((c.hz - 15_000.0).abs() < 100.0, "{c:?}");
}

// ---------------------------------------------------------------------------------------
// Decode test and FLAC MD5

/// Offset of the first audio frame of a FLAC file (after the metadata blocks).
fn flac_audio_start(data: &[u8]) -> usize {
    let mut at = 4;
    loop {
        let last = data[at] & 0x80 != 0;
        let len = u32::from_be_bytes([0, data[at + 1], data[at + 2], data[at + 3]]) as usize;
        at += 4 + len;
        if last {
            return at;
        }
    }
}

/// Bytes of a full frame of the 16-bit stereo fixture FLAC: header (6 bytes for frame
/// numbers below 128), two VERBATIM subframes of 1 + 4096·2 bytes, CRC-16.
const FRAME_BYTES: usize = 6 + 2 * (1 + 4096 * 2) + 2;

/// Start of frame `index` of a 16-bit stereo fixture FLAC.
fn fixture_frame(data: &[u8], index: usize) -> usize {
    let at = flac_audio_start(data) + index * FRAME_BYTES;
    assert_eq!(&data[at..at + 2], &[0xFF, 0xF8], "frame sync");
    at
}

/// CRC-16 of FLAC frames (polynomial 0x8005, initial value 0).
fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Writes `seconds` of 16-bit stereo noise as a fixture FLAC and stores the MD5 an
/// encoder would have computed (signed little-endian samples, interleaved).
fn flac_with_md5(path: &Path, seconds: usize) {
    let samples = white_noise(RATE as usize * seconds * 2, 0.5, 31);
    write_flac(path, RATE, 2, Pcm::I16, &samples).expect("write");
    let canonical: Vec<u8> = samples
        .iter()
        .flat_map(|&s| ((quantize(s, Pcm::I16) * 32768.0) as i16).to_le_bytes())
        .collect();
    let mut data = std::fs::read(path).expect("read");
    data[26..42].copy_from_slice(&lorem::sys::hash::md5(&canonical).expect("md5"));
    std::fs::write(path, &data).expect("patch");
}

const INTEGRITY: Checks = Checks {
    dynamic_range: false,
    spectrum: false,
    decode: true,
    flac_md5: true,
};

#[test]
fn intact_flac_decodes_completely_and_matches_its_md5() {
    let t = Temp::new("md5-ok");
    let path = t.file("ok.flac");
    flac_with_md5(&path, 5);
    let info = read_streaminfo(&path).expect("read").expect("flac");
    assert_eq!((info.rate, info.channels, info.bits), (RATE, 2, 16));
    assert_eq!(info.total_frames, Some(u64::from(RATE) * 5));
    assert!(info.md5.is_some());
    let r = run(&path, INTEGRITY);
    let d = r.decode.expect("decode");
    assert!(d.is_ok(), "{d:?}");
    assert_eq!(d.frames_decoded, u64::from(RATE) * 5);
    assert_eq!(d.frames_expected, Some(u64::from(RATE) * 5));
    assert_eq!(r.flac_md5, Some(Md5Check::Match));
    assert_eq!((r.dynamic_range, r.spectrum), (None, None));
}

#[test]
fn damaged_flac_frames_are_found_with_their_position() {
    let t = Temp::new("md5-bad");
    let path = t.file("bad.flac");
    flac_with_md5(&path, 5);
    let mut data = std::fs::read(&path).expect("read");
    // Flip bytes in the audio of frame 2: its CRC fails and the reader drops it.
    let at = fixture_frame(&data, 2) + 1000;
    for b in &mut data[at..at + 8] {
        *b ^= 0x5A;
    }
    std::fs::write(&path, &data).expect("write");
    let r = run(&path, Checks::ALL);
    let d = r.decode.expect("decode");
    let first = d.first_issue.clone().expect("issue");
    assert_eq!(first.frame, 2 * 4096);
    assert_eq!(first.kind, DecodeIssueKind::MissingFrames { frames: 4096 });
    assert_eq!(first.ms(RATE), 2 * 4096 * 1000 / 44_100);
    assert_eq!(d.frames_decoded, u64::from(RATE) * 5 - 4096);
    assert_eq!(
        d.issue_count, 1,
        "the lost frame is not reported as truncation too"
    );
    assert!(matches!(r.flac_md5, Some(Md5Check::Mismatch { .. })));
    assert!(r.dynamic_range.expect("dr").dr.is_some());
}

#[test]
fn md5_catches_damage_the_decoder_cannot_see() {
    let t = Temp::new("md5-silent");
    let path = t.file("silent.flac");
    flac_with_md5(&path, 5);
    let mut data = std::fs::read(&path).expect("read");
    // Change one sample of frame 5 and fix the frame's CRC: a valid stream whose audio
    // differs from what was encoded.
    let start = fixture_frame(&data, 5);
    let end = start + FRAME_BYTES;
    data[start + 100] ^= 0x01;
    let crc = crc16(&data[start..end - 2]);
    data[end - 2..end].copy_from_slice(&crc.to_be_bytes());
    std::fs::write(&path, &data).expect("write");
    let r = run(&path, INTEGRITY);
    assert!(r.decode.expect("decode").is_ok());
    match r.flac_md5 {
        Some(Md5Check::Mismatch { expected, actual }) => assert_ne!(expected, actual),
        other => panic!("{other:?}"),
    }
}

#[test]
fn truncated_flac_is_reported() {
    let t = Temp::new("truncated");
    let path = t.file("cut.flac");
    flac_with_md5(&path, 5);
    let data = std::fs::read(&path).expect("read");
    let cut = fixture_frame(&data, 30);
    std::fs::write(&path, &data[..cut]).expect("write");
    let r = run(&path, INTEGRITY);
    let d = r.decode.expect("decode");
    assert_eq!((d.frames_decoded, d.issue_count), (30 * 4096, 1));
    let first = d.first_issue.expect("issue");
    assert_eq!(first.frame, 30 * 4096);
    let missing = u64::from(RATE) * 5 - 30 * 4096;
    assert_eq!(first.kind, DecodeIssueKind::Truncated { missing });
    assert!(matches!(r.flac_md5, Some(Md5Check::Mismatch { .. })));
    // Cut inside a frame: the partial frame is lost too.
    std::fs::write(&path, &data[..cut + 5000]).expect("write");
    let d = run(&path, INTEGRITY).decode.expect("decode");
    assert_eq!(d.frames_decoded, 30 * 4096);
    assert_eq!(
        d.first_issue.expect("issue").kind,
        DecodeIssueKind::Truncated { missing }
    );
}

#[test]
fn md5_check_needs_a_native_flac_with_a_checksum() {
    let t = Temp::new("md5-kinds");
    let only_md5 = Checks {
        flac_md5: true,
        ..Checks::NONE
    };
    let wav = t.file("a.wav");
    let noise = white_noise(RATE as usize * 2, 0.3, 41);
    write_wav(&wav, RATE, 2, Pcm::I16, &noise).expect("wav");
    let r = run(&wav, only_md5);
    assert_eq!(r.flac_md5, Some(Md5Check::NotFlac));
    assert_eq!(r.frames_decoded, 0, "nothing needed decoding");
    let flac = t.file("zero.flac");
    write_flac(&flac, RATE, 2, Pcm::I16, &noise).expect("flac");
    let r = run(&flac, only_md5);
    assert_eq!(r.flac_md5, Some(Md5Check::Unavailable));
    assert_eq!(r.frames_decoded, 0);
    assert_eq!(r.format.codec, "FLAC");
}

#[test]
fn md5_of_a_24_bit_flac() {
    let t = Temp::new("md5-24");
    let path = t.file("hi.flac");
    let samples = white_noise(48_000 * 2 * 2, 0.5, 51);
    write_flac(&path, 48_000, 2, Pcm::I24, &samples).expect("write");
    let canonical: Vec<u8> = samples
        .iter()
        .flat_map(|&s| {
            let b = ((quantize(s, Pcm::I24) * 8_388_608.0) as i32).to_le_bytes();
            [b[0], b[1], b[2]]
        })
        .collect();
    let mut data = std::fs::read(&path).expect("read");
    data[26..42].copy_from_slice(&lorem::sys::hash::md5(&canonical).expect("md5"));
    std::fs::write(&path, &data).expect("patch");
    let r = run(&path, Checks::ALL);
    assert_eq!((r.format.rate, r.format.bits), (48_000, 24));
    assert_eq!(r.flac_md5, Some(Md5Check::Match));
    assert!(r.decode.expect("decode").is_ok());
    assert_eq!(r.spectrum.expect("spectrum").verdict, Verdict::Genuine);
}

#[test]
fn streaminfo_is_found_behind_an_id3v2_tag() {
    let t = Temp::new("id3");
    let path = t.file("tagged.flac");
    write_flac(
        &path,
        RATE,
        1,
        Pcm::I16,
        &white_noise(RATE as usize, 0.3, 61),
    )
    .expect("write");
    let flac = std::fs::read(&path).expect("read");
    // An ID3v2.4 tag of 300 bytes (syncsafe size 2·128 + 44) in front.
    let mut tagged = vec![b'I', b'D', b'3', 4, 0, 0, 0, 0, 2, 44];
    tagged.resize(10 + 300, 0);
    tagged.extend_from_slice(&flac);
    let info = parse_streaminfo(&tagged).expect("streaminfo");
    assert_eq!(
        (
            info.rate,
            info.channels,
            info.bits,
            info.total_frames,
            info.md5
        ),
        (RATE, 1, 16, Some(u64::from(RATE)), None)
    );
    std::fs::write(&path, &tagged).expect("write");
    assert_eq!(read_streaminfo(&path).expect("read"), Some(info));
    assert_eq!(parse_streaminfo(b"RIFF\0\0\0\0WAVEfmt "), None);
    assert_eq!(parse_streaminfo(&flac[..20]), None);
}

#[test]
fn media_foundation_flac_passes_the_integrity_checks() {
    let t = Temp::new("mf-flac");
    let path = t.file("mf.flac");
    let samples = interleave(
        &white_noise(RATE as usize * 4, 0.4, 71),
        &white_noise(RATE as usize * 4, 0.4, 72),
    );
    if let Err(e) = write_encoded(&path, Encoded::Flac, RATE, 2, Pcm::I16, &samples) {
        println!("skipped: {e}");
        return;
    }
    let r = run(&path, Checks::ALL);
    let d = r.decode.expect("decode");
    assert!(d.is_ok(), "{d:?}");
    assert_eq!(d.frames_decoded, u64::from(RATE) * 4);
    let md5 = r.flac_md5.expect("md5");
    println!("Media Foundation FLAC: MD5 {md5:?}");
    assert!(
        matches!(md5, Md5Check::Match | Md5Check::Unavailable),
        "{md5:?}"
    );
    assert_eq!(r.spectrum.expect("spectrum").verdict, Verdict::Genuine);
}

#[test]
fn flac_made_from_an_mp3_is_a_transcode() {
    let t = Temp::new("mp3-flac");
    let mp3 = t.file("source.mp3");
    let samples = interleave(
        &pink_noise(RATE as usize * 10, 81),
        &pink_noise(RATE as usize * 10, 82),
    );
    if let Err(e) = write_encoded(&mp3, Encoded::Mp3, RATE, 2, Pcm::I16, &samples) {
        println!("skipped: {e}");
        return;
    }
    let mut d = decoder::open(&mp3).expect("open mp3");
    let mut decoded = Vec::new();
    let mut buf = vec![0.0f32; 4096 * 2];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        decoded.extend_from_slice(&buf[..n * 2]);
    }
    let flac = t.file("fake.flac");
    write_flac(&flac, RATE, 2, Pcm::I16, &decoded).expect("flac");
    let s = run(&flac, Checks::ALL).spectrum.expect("spectrum");
    println!("MP3 128 kbps as FLAC: {:?}, {:?}", s.verdict, s.cutoff);
    assert!(
        matches!(s.verdict, Verdict::Transcoded { cutoff_hz, .. } if cutoff_hz < 19_000.0),
        "{:?}",
        s.verdict
    );
    // The MP3 itself: lossy, no verdict; it decodes cleanly.
    let r = run(&mp3, Checks::ALL);
    let s = r.spectrum.expect("spectrum");
    assert_eq!(
        s.verdict,
        Verdict::Inconclusive {
            reason: InconclusiveReason::LossySource
        }
    );
    assert_eq!(s.spectrum, None);
    assert!(r.decode.expect("decode").is_ok());
    assert!(!r.format.lossless);
}

// ---------------------------------------------------------------------------------------
// One-pass analysis

#[test]
fn analyze_runs_every_check_in_one_pass() {
    let t = Temp::new("all");
    let path = t.file("cut.flac");
    let n = RATE as usize * 12;
    let stereo = interleave(
        &butterworth(&white_noise(n, 0.4, 21), 16_000.0, 24),
        &butterworth(&white_noise(n, 0.4, 22), 16_000.0, 24),
    );
    write_flac(&path, RATE, 2, Pcm::I16, &stereo).expect("write");
    let mut seen = Vec::new();
    let r = analyze(&path, Checks::ALL, &AtomicBool::new(false), &mut |p| {
        seen.push(p)
    })
    .expect("analyze");
    let f = &r.format;
    assert_eq!(
        (f.codec.as_str(), f.rate, f.channels, f.bits),
        ("FLAC", RATE, 2, 16)
    );
    assert!(f.lossless);
    assert_eq!(f.frames_expected, Some(n as u64));
    assert_eq!(r.frames_decoded, n as u64);
    assert!((r.decoded_seconds() - 12.0).abs() < 1e-9);
    let decode = r.decode.expect("decode");
    assert!(decode.is_ok(), "{decode:?}");
    assert_eq!(
        r.flac_md5,
        Some(Md5Check::Unavailable),
        "the fixture has no MD5"
    );
    let dr = r.dynamic_range.expect("dr");
    assert_eq!(dr.blocks, 4);
    assert!(dr.dr.is_some());
    let s = r.spectrum.expect("spectrum");
    assert!(
        matches!(
            s.verdict,
            Verdict::Transcoded {
                likely_source: "MP3 ≤ 128 kbps",
                ..
            }
        ),
        "{:?}",
        s.verdict
    );
    assert!(s.cutoff.is_some() && s.spectrum.is_some());
    assert_eq!(seen.last(), Some(&1.0));
    assert!(seen.windows(2).all(|w| w[0] <= w[1]));
    assert!(seen.len() >= 10, "{seen:?}");
}

#[test]
fn lossy_and_silent_files_skip_what_does_not_apply() {
    let t = Temp::new("lossy");
    let path = t.file("silent.mp3");
    write_mp3_silent(&path, 2, 200).expect("mp3");
    let r = run(&path, Checks::ALL);
    assert_eq!(r.format.codec, "MP3");
    assert!(!r.format.lossless);
    assert_eq!(r.flac_md5, Some(Md5Check::NotFlac));
    let s = r.spectrum.expect("spectrum");
    assert_eq!(
        s.verdict,
        Verdict::Inconclusive {
            reason: InconclusiveReason::LossySource
        }
    );
    let dr = r.dynamic_range.expect("dr");
    assert_eq!((dr.dr, dr.peak), (None, 0.0));
    let d = r.decode.expect("decode");
    assert!(d.is_ok(), "{d:?}");
    assert!(d.frames_decoded >= 199 * 1152, "{}", d.frames_decoded);
}

#[test]
fn analysis_can_be_cancelled() {
    let t = Temp::new("cancel");
    let path = t.file("long.wav");
    write_wav(
        &path,
        RATE,
        2,
        Pcm::I16,
        &white_noise(RATE as usize * 12, 0.3, 91),
    )
    .expect("wav");
    let cancel = AtomicBool::new(true);
    let r = analyze(&path, Checks::ALL, &cancel, &mut |_| {});
    assert_eq!(r, Err(HealthError::Cancelled));
    // Cancelled while running, from the progress callback at 30 %.
    let cancel = AtomicBool::new(false);
    let mut last = 0.0;
    let r = analyze(&path, Checks::ALL, &cancel, &mut |p| {
        last = p;
        if p >= 0.3 {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert_eq!(r, Err(HealthError::Cancelled));
    assert!((0.3..0.5).contains(&last), "{last}");
}

#[test]
fn missing_and_undecodable_files_are_errors() {
    let t = Temp::new("broken");
    let never = AtomicBool::new(false);
    let r = analyze(&t.file("nope.flac"), Checks::ALL, &never, &mut |_| {});
    assert!(
        matches!(&r, Err(HealthError::Decode(e)) if e.0 == "file not found"),
        "{r:?}"
    );
    let r = analyze(&t.file("nope.mp3"), Checks::NONE, &never, &mut |_| {});
    assert!(
        matches!(&r, Err(HealthError::Decode(e)) if e.0 == "file not found"),
        "{r:?}"
    );
    let garbage = t.file("garbage.flac");
    std::fs::write(&garbage, vec![0x55u8; 10_000]).expect("write");
    let r = analyze(&garbage, Checks::ALL, &never, &mut |_| {});
    assert!(matches!(r, Err(HealthError::Decode(_))), "{r:?}");
}

/// Release benchmark: `cargo test --release --test health -- --ignored --nocapture`.
#[test]
#[ignore]
fn benchmark_analysis_speed() {
    let t = Temp::new("bench");
    let secs = 120;
    let stereo = interleave(
        &pink_noise(RATE as usize * secs, 101),
        &pink_noise(RATE as usize * secs, 102),
    );
    let mut files = Vec::new();
    let mf = t.file("mf.flac");
    match write_encoded(&mf, Encoded::Flac, RATE, 2, Pcm::I16, &stereo) {
        Ok(()) => files.push(("FLAC, Media Foundation encoder", mf)),
        Err(e) => println!("Media Foundation FLAC skipped: {e}"),
    }
    let verbatim = t.file("verbatim.flac");
    write_flac(&verbatim, RATE, 2, Pcm::I16, &stereo).expect("write");
    files.push(("FLAC, verbatim fixture", verbatim));
    let checks = [
        ("all checks", Checks::ALL),
        (
            "decode test only",
            Checks {
                decode: true,
                ..Checks::NONE
            },
        ),
        ("decode + MD5", INTEGRITY),
        (
            "dynamic range",
            Checks {
                dynamic_range: true,
                ..Checks::NONE
            },
        ),
        (
            "spectrum",
            Checks {
                spectrum: true,
                ..Checks::NONE
            },
        ),
    ];
    for (name, path) in &files {
        for (label, c) in checks {
            let start = Instant::now();
            let r = run(path, c);
            let elapsed = start.elapsed().as_secs_f64();
            println!(
                "{name}, {label}: {:.0} s of 44.1 kHz stereo in {elapsed:.3} s = {:.0}x realtime (MD5 {:?})",
                r.decoded_seconds(),
                r.decoded_seconds() / elapsed,
                r.flac_md5
            );
        }
    }
}

// ---------------------------------------------------------------------------------------
// Duplicates

fn rec<'a>(
    path: &'a str,
    artist: &'a str,
    title: &'a str,
    album: &'a str,
    secs: f64,
) -> TrackRecord<'a> {
    TrackRecord {
        path,
        artist,
        title,
        album,
        duration_ms: (secs * 1000.0) as u64,
        ..TrackRecord::default()
    }
}

/// Duplicate groups as sorted member lists, sorted.
fn groups(records: &[TrackRecord<'_>], strictness: Strictness) -> Vec<Vec<usize>> {
    let options = DuplicateOptions {
        strictness,
        ignore_featuring: true,
    };
    let mut g: Vec<Vec<usize>> = find_duplicates(records, options)
        .into_iter()
        .map(|g| {
            let mut m = g.members;
            m.sort_unstable();
            m
        })
        .collect();
    g.sort();
    g
}

#[test]
fn duplicates_ignore_case_diacritics_punctuation_and_turkish_i() {
    let r = [
        rec(
            "C:\\a\\1.flac",
            "Sezen Aksu",
            "Işık Doğudan Yükselir",
            "X",
            200.0,
        ),
        rec(
            "C:\\b\\1.mp3",
            "SEZEN AKSU",
            "ışık doğudan yükselir",
            "Y",
            201.5,
        ),
        rec(
            "C:\\c\\1.mp3",
            "Sezen  Aksu",
            "IŞIK DOĞUDAN YÜKSELİR!",
            "",
            199.0,
        ),
        rec(
            "C:\\d\\1.mp3",
            "Sezen Aksu",
            "Isik Dogudan Yukselir",
            "",
            200.0,
        ),
        rec("C:\\e\\1.mp3", "AC/DC", "Back in Black", "", 255.0),
        rec("C:\\f\\1.mp3", "ACDC", "Back In Black", "", 256.0),
        rec("C:\\g\\1.mp3", "Beyoncé", "Halo", "", 261.0),
        rec("C:\\h\\1.mp3", "Beyonce\u{301}", "Halo", "", 262.0),
        rec("C:\\i\\1.mp3", "Other", "Halo", "", 261.0),
    ];
    assert_eq!(
        groups(&r, Strictness::Normal),
        vec![vec![0, 1, 2, 3], vec![4, 5], vec![6, 7]]
    );
    assert_eq!(groups(&r, Strictness::Loose)[2], vec![6, 7, 8]);
    assert_eq!(text_key("İSTANBUL'da Şarkı"), text_key("istanbulda sarki"));
    assert_eq!(text_key("Straße & Œuvre"), "strasseandoeuvre");
    assert_eq!(text_key("Ærøskøbing Đorđe Łódź"), "aeroskobingdordelodz");
}

#[test]
fn versions_stay_apart_but_remasters_join() {
    let r = [
        rec(
            "C:\\1.flac",
            "Queen",
            "Bohemian Rhapsody",
            "A Night at the Opera",
            355.0,
        ),
        rec(
            "C:\\2.flac",
            "Queen",
            "Bohemian Rhapsody (Remastered 2011)",
            "A Night at the Opera (2011 Remaster)",
            355.5,
        ),
        rec(
            "C:\\3.flac",
            "Queen",
            "Bohemian Rhapsody - 2011 Remaster",
            "Greatest Hits",
            354.0,
        ),
        rec(
            "C:\\4.flac",
            "Queen",
            "Bohemian Rhapsody (Live)",
            "Live Killers",
            356.0,
        ),
        rec(
            "C:\\5.flac",
            "Queen",
            "Bohemian Rhapsody [Live at Wembley '86]",
            "",
            355.0,
        ),
        rec(
            "C:\\6.flac",
            "Queen",
            "Bohemian Rhapsody (Remix)",
            "",
            355.0,
        ),
        rec(
            "C:\\7.flac",
            "Queen",
            "Bohemian Rhapsody (Acoustic)",
            "",
            355.0,
        ),
        rec("C:\\8.flac", "Queen", "Bohemian Rhapsody (Demo)", "", 355.0),
        rec(
            "C:\\9.flac",
            "Queen",
            "Bohemian Rhapsody (Instrumental)",
            "",
            355.0,
        ),
        rec(
            "C:\\10.flac",
            "Queen",
            "Bohemian Rhapsody (Live Version)",
            "",
            356.5,
        ),
    ];
    // Normal: the remasters join the original, "(Live Version)" joins "(Live)".
    assert_eq!(
        groups(&r, Strictness::Normal),
        vec![vec![0, 1, 2], vec![3, 9]]
    );
    // Strict also wants the album; "(2011 Remaster)" is the same album.
    assert_eq!(groups(&r, Strictness::Strict), vec![vec![0, 1]]);
    // Loose: the title only, versions ignored.
    assert_eq!(
        groups(&r, Strictness::Loose),
        vec![(0..10).collect::<Vec<_>>()]
    );
    assert_eq!(album_key("Album (Deluxe Edition)"), album_key("ALBUM"));
    assert_ne!(album_key("Album (Live)"), album_key("Album"));
    assert_eq!(
        title_key("(Don't Fear) The Reaper", true, true),
        title_key("Don't Fear the Reaper", true, true)
    );
    assert_eq!(
        title_key("Song (Live, 2011 Remaster)", true, true),
        title_key("Song - Live", true, true)
    );
}

#[test]
fn featuring_parts_can_be_ignored() {
    let r = [
        rec("C:\\1.mp3", "Artist feat. Guest", "Song", "", 180.0),
        rec("C:\\2.mp3", "Artist", "Song (feat. Guest)", "", 181.0),
        rec("C:\\3.mp3", "Artist ft Guest", "Song", "", 180.5),
        rec("C:\\4.mp3", "Artist", "Song featuring Guest", "", 179.5),
        rec("C:\\5.mp3", "Artist", "Song (with Guest)", "", 180.0),
    ];
    let find = |ignore_featuring| {
        find_duplicates(
            &r,
            DuplicateOptions {
                strictness: Strictness::Normal,
                ignore_featuring,
            },
        )
    };
    let g = find(true);
    assert_eq!(g.len(), 1);
    assert_eq!(g[0].members.len(), 5);
    assert!(find(false).is_empty());
    assert_eq!(title_key("Ft. Lauderdale", true, true), "ftlauderdale");
    assert_eq!(
        artist_key("The Beatles", true),
        artist_key("Beatles, The", true)
    );
    assert_eq!(artist_key("The Beatles", true), "beatles");
}

#[test]
fn durations_must_be_close() {
    let r = [
        rec("C:\\1.mp3", "A", "Song", "Album", 200.0),
        rec("C:\\2.mp3", "A", "Song", "Album", 202.5),
        rec("C:\\3.mp3", "A", "Song", "Album", 206.0),
        rec("C:\\4.mp3", "A", "Song", "Album", 200.8),
        rec("C:\\5.mp3", "A", "Song", "Album", 0.0),
    ];
    assert_eq!(groups(&r, Strictness::Normal), vec![vec![0, 1, 3]]);
    assert_eq!(groups(&r, Strictness::Strict), vec![vec![0, 3]]);
}

#[test]
fn keeper_is_the_best_copy() {
    let base = rec("C:\\x.mp3", "A", "Song", "", 200.0);
    let mp3_128 = TrackRecord {
        path: "C:\\128.mp3",
        bitrate_kbps: 128,
        sample_rate: 44_100,
        tag_count: 9,
        play_count: 50,
        rating: 5,
        ..base
    };
    let mp3_320 = TrackRecord {
        path: "C:\\320.mp3",
        bitrate_kbps: 320,
        sample_rate: 44_100,
        ..base
    };
    let flac_16 = TrackRecord {
        path: "C:\\16.flac",
        lossless: true,
        bits: 16,
        sample_rate: 44_100,
        bitrate_kbps: 900,
        ..base
    };
    let flac_24 = TrackRecord {
        path: "C:\\24.flac",
        lossless: true,
        bits: 24,
        sample_rate: 44_100,
        bitrate_kbps: 1400,
        ..base
    };
    let flac_24_96 = TrackRecord {
        path: "C:\\24-96.flac",
        lossless: true,
        bits: 24,
        sample_rate: 96_000,
        ..base
    };
    let records = [mp3_128, flac_16, mp3_320, flac_24_96, flac_24];
    let g = find_duplicates(&records, DuplicateOptions::default());
    assert_eq!(g.len(), 1);
    assert_eq!(
        (g[0].keeper, g[0].members.clone()),
        (3, vec![3, 4, 1, 2, 0])
    );
    // Same format: more tags, then more plays, then the rating decide.
    let tagged = TrackRecord {
        tag_count: 10,
        ..mp3_320
    };
    let played = TrackRecord {
        play_count: 3,
        ..mp3_320
    };
    let rated = TrackRecord {
        rating: 4,
        ..mp3_320
    };
    assert_eq!(compare_quality(&tagged, &played), CmpOrdering::Greater);
    assert_eq!(compare_quality(&played, &rated), CmpOrdering::Greater);
    assert_eq!(compare_quality(&rated, &mp3_320), CmpOrdering::Greater);
    assert_eq!(compare_quality(&mp3_320, &mp3_320), CmpOrdering::Equal);
    // Ties keep the input order.
    let twins = [
        mp3_320,
        TrackRecord {
            path: "C:\\b.mp3",
            ..mp3_320
        },
    ];
    assert_eq!(
        find_duplicates(&twins, DuplicateOptions::default())[0].members,
        vec![0, 1]
    );
}

#[test]
fn one_file_twice_and_untitled_tracks_are_no_duplicates() {
    let r = [
        rec("C:\\Music\\a.flac", "A", "Song", "", 200.0),
        rec("c:\\music\\A.FLAC", "A", "Song", "", 200.0),
        rec("C:\\1.mp3", "A", "", "", 200.0),
        rec("C:\\2.mp3", "A", "", "", 200.0),
        rec("C:\\3.mp3", "", "Other", "", 100.0),
        TrackRecord {
            album_artist: "B",
            ..rec("C:\\4.mp3", "", "Other", "", 100.0)
        },
        rec("C:\\5.mp3", "B", "Other", "", 100.0),
    ];
    // The artist falls back to the album artist.
    assert_eq!(groups(&r, Strictness::Normal), vec![vec![5, 6]]);
}

#[test]
fn library_wide_checks_scale_to_150000_tracks() {
    const N: usize = 150_000;
    let artists: Vec<String> = (0..N)
        .map(|i| format!("Artist {}", (i / 2) % 5_000))
        .collect();
    let titles: Vec<String> = (0..N)
        .map(|i| format!("Song Number {} (Remastered {})", i / 2, 2000 + i % 20))
        .collect();
    let albums: Vec<String> = (0..N).map(|i| format!("Album {}", i / 12)).collect();
    let paths: Vec<String> = (0..N)
        .map(|i| {
            format!(
                "C:\\Music\\Artist\\Album {}\\{:02} Track.flac",
                i / 12,
                i % 12 + 1
            )
        })
        .collect();
    let records: Vec<TrackRecord<'_>> = (0..N)
        .map(|i| TrackRecord {
            path: &paths[i],
            artist: &artists[i],
            album_artist: &artists[i],
            title: &titles[i],
            album: &albums[i],
            date: "2001",
            genre: "Rock",
            track_no: (i % 12) as u32 + 1,
            duration_ms: 180_000 + (i as u64 % 7) * 100,
            has_cover: true,
            ..TrackRecord::default()
        })
        .collect();
    let start = Instant::now();
    let dupes = find_duplicates(&records, DuplicateOptions::default());
    let t_dupes = start.elapsed();
    let start = Instant::now();
    let report = check_consistency(&records, &ConsistencyOptions::default());
    let t_consistency = start.elapsed();
    println!(
        "{N} tracks: duplicates {t_dupes:?} ({} groups), consistency {t_consistency:?} ({} albums, {} issues)",
        dupes.len(),
        report.albums.len(),
        report.issues.len()
    );
    assert_eq!(dupes.len(), N / 2);
    assert_eq!(report.albums.len(), N / 12);
    // Every album has two album artists (track pairs share one): one issue per album.
    assert_eq!(report.issues.len(), N / 12);
    // Hash grouping, no pairwise comparison: well within a second in release builds.
    let limit = if cfg!(debug_assertions) { 30.0 } else { 1.0 };
    assert!(t_dupes.as_secs_f64() < limit, "{t_dupes:?}");
    assert!(t_consistency.as_secs_f64() < limit, "{t_consistency:?}");
}

// ---------------------------------------------------------------------------------------
// Album consistency

/// A well-tagged track of album `album` in the folder of `path`.
fn track<'a>(path: &'a str, album: &'a str, no: u32) -> TrackRecord<'a> {
    TrackRecord {
        path,
        album,
        track_no: no,
        title: "Title",
        artist: "Artist",
        album_artist: "Artist",
        date: "2001",
        genre: "Rock",
        duration_ms: 1000,
        has_cover: true,
        ..TrackRecord::default()
    }
}

fn kinds(report: &ConsistencyReport) -> Vec<IssueKind> {
    report.issues.iter().map(|i| i.kind.clone()).collect()
}

const DIR: &str = "C:\\Music\\Artist\\Album\\track.flac";

#[test]
fn a_complete_album_has_no_issues() {
    let records: Vec<TrackRecord<'_>> = (1..=10)
        .map(|n| TrackRecord {
            track_total: 10,
            ..track(DIR, "Album", n)
        })
        .collect();
    let r = check_consistency(&records, &ConsistencyOptions::default());
    assert_eq!(r.albums.len(), 1);
    let a = &r.albums[0];
    assert_eq!(
        (a.album.as_str(), a.artist.as_str(), a.folder.as_str()),
        ("Album", "Artist", "C:\\Music\\Artist\\Album")
    );
    assert_eq!(a.tracks, (0..10).collect::<Vec<_>>());
    assert!(r.issues.is_empty(), "{:?}", r.issues);
}

#[test]
fn track_numbers_are_checked() {
    let with_total = |no, total| TrackRecord {
        track_total: total,
        ..track(DIR, "Album", no)
    };
    // 1, 2, 4, 4, 5 of 12.
    let r = [
        with_total(1, 12),
        with_total(2, 12),
        with_total(4, 12),
        with_total(4, 12),
        with_total(5, 12),
    ];
    let report = check_consistency(&r, &ConsistencyOptions::default());
    assert_eq!(
        kinds(&report),
        vec![
            IssueKind::TrackNumberGaps {
                disc: 1,
                missing: vec![3, 6, 7, 8, 9, 10, 11, 12]
            },
            IssueKind::DuplicateTrackNumber {
                disc: 1,
                track_no: 4
            },
        ]
    );
    assert_eq!(report.issues[1].tracks, vec![2, 3]);
    assert_eq!(report.issues[1].album, Some(0));
    // Totals that disagree, and numbers beyond the total.
    let r = [with_total(1, 3), with_total(2, 3), with_total(3, 4)];
    assert_eq!(
        kinds(&check_consistency(&r, &ConsistencyOptions::default())),
        vec![IssueKind::InconsistentTrackTotal {
            disc: 1,
            totals: vec![3, 4]
        }]
    );
    let r = [with_total(1, 2), with_total(2, 2), with_total(3, 2)];
    let report = check_consistency(&r, &ConsistencyOptions::default());
    assert_eq!(
        kinds(&report),
        vec![IssueKind::TrackBeyondTotal {
            disc: 1,
            track_no: 3,
            total: 2
        }]
    );
    assert_eq!(report.issues[0].tracks, vec![2]);
    // A single track kept from an album is no gap.
    let r = [with_total(7, 12)];
    assert!(check_consistency(&r, &ConsistencyOptions::default())
        .issues
        .is_empty());
}

#[test]
fn discs_are_numbered_on_their_own_or_continuously() {
    let on_disc = |path, disc, no| TrackRecord {
        disc_no: disc,
        ..track(path, "Album", no)
    };
    let (cd1, cd2) = ("C:\\M\\Album\\CD1\\x.flac", "C:\\M\\Album\\CD 2\\x.flac");
    // Disc folders belong to their album; each disc counts from 1.
    let r = [
        on_disc(cd1, 1, 1),
        on_disc(cd1, 1, 2),
        on_disc(cd1, 1, 3),
        on_disc(cd2, 2, 1),
        on_disc(cd2, 2, 2),
    ];
    let report = check_consistency(&r, &ConsistencyOptions::default());
    assert_eq!(report.albums.len(), 1);
    assert_eq!(report.albums[0].folder, "C:\\M\\Album");
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    // Disc 2 going on from disc 1 (3, 4) is fine, and a missing disc number is disc 1;
    // disc 2 starting at 4 without going on is not.
    let r = [
        on_disc(cd1, 1, 1),
        on_disc(cd1, 0, 2),
        on_disc(cd2, 2, 3),
        on_disc(cd2, 2, 4),
    ];
    assert!(check_consistency(&r, &ConsistencyOptions::default())
        .issues
        .is_empty());
    let r = [on_disc(cd1, 1, 1), on_disc(cd1, 1, 2), on_disc(cd2, 2, 4)];
    assert_eq!(
        kinds(&check_consistency(&r, &ConsistencyOptions::default())),
        vec![IssueKind::TrackNumberGaps {
            disc: 2,
            missing: vec![1, 2, 3]
        }]
    );
}

#[test]
fn album_tags_must_agree() {
    let r = [
        track(DIR, "Album", 1),
        TrackRecord {
            album_artist: "Artist feat. Guest",
            date: "2003-04-05",
            ..track(DIR, "Album", 2)
        },
        TrackRecord {
            album_artist: "",
            ..track(DIR, "ALBUM", 3)
        },
    ];
    let report = check_consistency(&r, &ConsistencyOptions::default());
    assert_eq!(report.albums.len(), 1, "album titles fold");
    assert_eq!(
        kinds(&report),
        vec![
            IssueKind::InconsistentAlbumArtist {
                values: vec!["".into(), "Artist".into(), "Artist feat. Guest".into()]
            },
            IssueKind::MixedYears {
                years: vec![2001, 2003]
            },
        ]
    );
    // One year, two spellings.
    let r = [
        track(DIR, "Album", 1),
        TrackRecord {
            date: "2001-05-01",
            ..track(DIR, "Album", 2)
        },
    ];
    assert_eq!(
        kinds(&check_consistency(&r, &ConsistencyOptions::default())),
        vec![IssueKind::MixedDates {
            dates: vec!["2001".into(), "2001-05-01".into()]
        }]
    );
}

#[test]
fn missing_cover_and_missing_tags() {
    let r = [
        TrackRecord {
            has_cover: false,
            ..track(DIR, "Album", 1)
        },
        TrackRecord {
            has_cover: false,
            genre: "",
            date: " ",
            ..track(DIR, "Album", 2)
        },
        TrackRecord {
            album: "",
            ..track("C:\\Loose\\x.mp3", "", 1)
        },
    ];
    let report = check_consistency(&r, &ConsistencyOptions::default());
    assert_eq!(
        kinds(&report),
        vec![
            IssueKind::MissingCover,
            IssueKind::MissingTags {
                fields: vec![TagField::Date, TagField::Genre]
            },
            IssueKind::MissingTags {
                fields: vec![TagField::Album]
            },
        ]
    );
    assert_eq!(report.issues[1].album, Some(0));
    assert_eq!(
        (report.issues[2].album, report.issues[2].tracks.clone()),
        (None, vec![2])
    );
    // Other fields on request; cover check off.
    let options = ConsistencyOptions {
        required: vec![TagField::TrackTotal, TagField::DiscNumber],
        min_tracks_for_gaps: 2,
        check_cover: false,
    };
    let report = check_consistency(&r[..1], &options);
    assert_eq!(
        kinds(&report),
        vec![IssueKind::MissingTags {
            fields: vec![TagField::TrackTotal, TagField::DiscNumber]
        }]
    );
}

#[test]
fn several_albums_in_one_folder_are_reported() {
    let dir = "C:\\Music\\Downloads\\x.mp3";
    let r = [
        track(dir, "One", 1),
        track(dir, "Two", 1),
        track(dir, "One", 2),
        track("C:\\Music\\Other\\x.mp3", "Three", 1),
    ];
    let report = check_consistency(&r, &ConsistencyOptions::default());
    assert_eq!(report.albums.len(), 3);
    assert_eq!(
        kinds(&report),
        vec![IssueKind::MixedAlbumsInFolder {
            folder: "C:\\Music\\Downloads".into(),
            albums: vec!["One".into(), "Two".into()]
        }]
    );
    assert_eq!(report.issues[0].tracks, vec![0, 1, 2]);
    assert_eq!(report.issues[0].album, None);
}

#[test]
fn records_borrow_library_rows() {
    let t = TrackInfo {
        path: "C:\\Music\\A\\B\\01.flac".into(),
        title: "Song".into(),
        artist: "A".into(),
        album: "B".into(),
        date: "2001".into(),
        track_no: 1,
        track_total: 10,
        duration_ms: 200_000,
        codec: "FLAC".into(),
        bitrate: 900,
        samplerate: 44_100,
        bits: 16,
        lossless: true,
        rating: 4,
        play_count: 7,
        has_art: true,
        rg_track_gain: Some(-6.5),
        ..TrackInfo::default()
    };
    let r = TrackRecord::from_track(&t);
    assert_eq!((r.title, r.artist, r.album), ("Song", "A", "B"));
    assert_eq!(r.folder(), "C:\\Music\\A\\B");
    assert_eq!(
        (r.bits, r.sample_rate, r.bitrate_kbps, r.lossless),
        (16, 44_100, 900, true)
    );
    assert_eq!((r.rating, r.play_count, r.has_cover), (4, 7, true));
    // Title, artist, album, date, track number and total, track gain, cover art.
    assert_eq!(r.tag_count, 8);
}
