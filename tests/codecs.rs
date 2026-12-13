//! Decoders for the vendored C codecs (§9, §20.1 "her decoder: fixture'dan çözme + süre +
//! seek"): Ogg Opus (libopus), WavPack (libwavpack) and APE (Monkey's Audio SDK), with
//! fixtures written by the same libraries' encoders. Everything goes through
//! `decoder::open`, the way the engine opens files.

use lorem::audio::decoder::{self, opus, Decoder};
use lorem::audio::dsp::analysis::{channel, rms, tone_amplitude};
use lorem::audio::dsp::channels::default_mask;
use lorem::audio::fixtures::{
    quantize, sweep, write_ape, write_opus, write_wav, write_wavpack, OpusFixture, Pcm,
    WavPackFixture,
};
use lorem::sys::ape::{LEVEL_EXTRA_HIGH, LEVEL_FAST, LEVEL_HIGH, LEVEL_INSANE, LEVEL_NORMAL};
use std::path::{Path, PathBuf};

/// A temporary folder removed again when the test ends.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lorem-codecs-{}-{name}", std::process::id()));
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

fn read_all(d: &mut dyn Decoder, chunk_frames: usize) -> Vec<f32> {
    let ch = usize::from(d.spec().channels);
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; chunk_frames * ch];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n * ch]);
    }
    out
}

fn read_frames(d: &mut dyn Decoder, frames: usize) -> Vec<f32> {
    let ch = usize::from(d.spec().channels);
    let mut out = vec![0.0f32; frames * ch];
    let mut done = 0;
    while done < frames {
        let n = d.read(&mut out[done * ch..]).expect("read");
        if n == 0 {
            break;
        }
        done += n;
    }
    out.truncate(done * ch);
    out
}

/// Opens and reads a (possibly damaged) file to the end; never panics on bad data.
fn drain(path: &Path) -> Result<usize, String> {
    let mut d = decoder::open(path).map_err(|e| e.0)?;
    let ch = usize::from(d.spec().channels.max(1));
    let mut buf = vec![0.0f32; 1024 * ch];
    let mut total = 0;
    for _ in 0..1_000_000 {
        match d.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => total += n,
            Err(e) => return Err(e.0),
        }
    }
    Err("never ends".into())
}

fn assert_short(reason: &str) {
    assert!(
        !reason.is_empty() && reason.len() <= 40 && !reason.contains('\n'),
        "not a short reason: {reason:?}"
    );
}

fn assert_samples(got: &[f32], want: &[f32], pcm: Pcm) {
    assert_eq!(got.len(), want.len(), "sample count");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        let q = quantize(*w, pcm);
        assert!((g - q).abs() < 1e-6, "sample {i}: {g} vs {q}");
    }
}

/// The lag (frames, within ±`max`) at which `got` best matches `reference[pos..]`, and
/// the normalised correlation there. Frames before `skip` are left out.
fn best_lag(reference: &[f32], pos: usize, got: &[f32], skip: usize, max: isize) -> (isize, f64) {
    let mut best = (0isize, f64::MIN);
    for lag in -max..=max {
        let (mut xy, mut xx, mut yy) = (0.0f64, 0.0f64, 0.0f64);
        for (i, &g) in got.iter().enumerate().skip(skip) {
            let j = pos as isize + i as isize + lag;
            let Some(&r) = usize::try_from(j).ok().and_then(|j| reference.get(j)) else {
                continue;
            };
            xy += f64::from(g) * f64::from(r);
            xx += f64::from(g) * f64::from(g);
            yy += f64::from(r) * f64::from(r);
        }
        let c = xy / (xx * yy).sqrt().max(1e-12);
        if c > best.1 {
            best = (lag, c);
        }
    }
    best
}

/// A 48 kHz test signal: the fixture sweep plus a little noise, so the correlation has a
/// sharp peak at the right lag.
fn opus_signal(channels: u16, frames: usize) -> Vec<f32> {
    let noise = lorem::audio::dsp::analysis::white_noise(frames * usize::from(channels), 0.05, 7);
    sweep(48_000, channels, frames, 0.5)
        .iter()
        .zip(noise)
        .map(|(s, n)| s + n)
        .collect()
}

// ---------------------------------------------------------------------------------------
// Opus

#[test]
fn opus_stereo_drops_pre_skip_and_trims_the_end() {
    let tmp = Temp::new("opus-stereo");
    let path = tmp.path("a.opus");
    let frames = 72_000; // 1.5 s
    let signal = opus_signal(2, frames);
    let pre_skip = write_opus(&path, &signal, &OpusFixture::default()).expect("write");
    assert!(pre_skip > 0);
    let mut d = decoder::open(&path).expect("open");
    let spec = d.spec().clone();
    assert_eq!(
        (
            spec.rate,
            spec.channels,
            spec.bits,
            spec.codec.as_str(),
            spec.lossless
        ),
        (48_000, 2, 0, "Opus", false)
    );
    assert_eq!(spec.mask, default_mask(2));
    assert!(
        (40..=250).contains(&spec.bitrate_kbps),
        "{} kbps",
        spec.bitrate_kbps
    );
    assert_eq!(d.frames(), Some(frames as u64));
    assert_eq!(d.duration_ms(), Some(1500));
    let got = read_all(d.as_mut(), 1000);
    assert_eq!(got.len(), frames * 2, "exactly the encoded frames come out");
    // Aligned with the input: a missing pre-skip would show up as a 312-sample lag.
    for c in 0..2 {
        let (lag, corr) = best_lag(&channel(&signal, 2, c), 0, &channel(&got, 2, c), 4800, 400);
        assert_eq!(lag, 0, "channel {c} (correlation {corr})");
        assert!(corr > 0.95, "channel {c}: correlation {corr}");
    }
    // The chunk size makes no difference; reading past the end keeps returning 0.
    let mut d = decoder::open(&path).expect("open");
    assert_eq!(read_all(d.as_mut(), 333), got);
    let mut buf = [0.0f32; 64];
    assert_eq!(d.read(&mut buf).expect("read"), 0);
    assert_eq!(d.read(&mut buf).expect("read"), 0);
}

#[test]
fn opus_tone_keeps_its_level_and_output_gain_is_applied() {
    let tmp = Temp::new("opus-gain");
    let tone = lorem::audio::dsp::analysis::sine(1000.0, 48_000, 1.0, 0.5, 1);
    let plain = tmp.path("plain.opus");
    let quiet = tmp.path("quiet.opus");
    let mono = OpusFixture {
        channels: 1,
        bitrate: 96_000,
        ..OpusFixture::default()
    };
    write_opus(&plain, &tone, &mono).expect("write");
    write_opus(
        &quiet,
        &tone,
        &OpusFixture {
            gain_q8: -1541, // −6.02 dB
            ..mono.clone()
        },
    )
    .expect("write");
    let level = |path: &Path| {
        let mut d = decoder::open(path).expect("open");
        assert_eq!((d.spec().channels, d.spec().mask), (1, default_mask(1)));
        let got = read_all(d.as_mut(), 4096);
        assert_eq!(got.len(), 48_000);
        tone_amplitude(&got[4_800..43_200], 48_000.0, 1000.0)
    };
    let a = level(&plain);
    let b = level(&quiet);
    assert!((a - 0.5).abs() < 0.025, "1 kHz tone level {a}");
    assert!((b / a - 0.5).abs() < 0.01, "gain ratio {}", b / a);
}

#[test]
fn opus_seek_is_sample_exact() {
    let tmp = Temp::new("opus-seek");
    let path = tmp.path("seek.opus");
    let frames = 144_000; // 3 s
    let signal = opus_signal(2, frames);
    write_opus(&path, &signal, &OpusFixture::default()).expect("write");
    let mut d = decoder::open(&path).expect("open");
    let full = read_all(d.as_mut(), 4096);
    assert_eq!(full.len(), frames * 2);
    let reference = channel(&full, 2, 0);
    for ms in [2_000u64, 7, 250, 1_000, 1_999, 2_900, 0] {
        let pos = d.seek(ms).expect("seek");
        assert_eq!(pos, ms * 48, "seek to {ms} ms");
        let got = read_frames(d.as_mut(), 4_800);
        let want = (frames - pos as usize).min(4_800);
        assert_eq!(got.len(), want * 2, "{ms} ms");
        let (lag, corr) = best_lag(&reference, pos as usize, &channel(&got, 2, 0), 960, 8);
        assert_eq!(lag, 0, "{ms} ms (correlation {corr})");
        assert!(corr > 0.99, "{ms} ms: correlation {corr}");
        if ms == 0 {
            // From the very start the decoder state is fresh: identical samples.
            assert_eq!(got, full[..got.len()]);
        }
    }
    // Past the end: position = length, nothing more to read; then back again.
    assert_eq!(d.seek(10_000).expect("seek"), frames as u64);
    assert!(read_frames(d.as_mut(), 100).is_empty());
    assert_eq!(d.seek(1_500).expect("seek"), 72_000);
    assert_eq!(read_frames(d.as_mut(), 100).len(), 200);
}

#[test]
fn opus_single_page_stream_decodes_exactly() {
    // All packets on one page: the end trimming must not be taken for a start delay.
    let tmp = Temp::new("opus-short");
    let path = tmp.path("short.opus");
    let signal = opus_signal(2, 7_000);
    write_opus(
        &path,
        &signal,
        &OpusFixture {
            packets_per_page: 50,
            ..OpusFixture::default()
        },
    )
    .expect("write");
    let mut d = decoder::open(&path).expect("open");
    assert_eq!(d.frames(), Some(7_000));
    let got = read_all(d.as_mut(), 512);
    assert_eq!(got.len(), 14_000);
    let (lag, corr) = best_lag(&channel(&signal, 2, 0), 0, &channel(&got, 2, 0), 960, 400);
    assert_eq!(lag, 0, "correlation {corr}");
    assert_eq!(d.seek(100).expect("seek"), 4_800);
    let tail = read_all(d.as_mut(), 512);
    assert_eq!(tail.len(), 2 * 2_200);
    let (lag, _) = best_lag(&channel(&got, 2, 0), 4_800, &channel(&tail, 2, 0), 0, 8);
    assert_eq!(lag, 0);
}

#[test]
fn opus_surround_comes_out_in_wave_order() {
    let tmp = Temp::new("opus-surround");
    for ch in [3usize, 6, 8] {
        // A different tone per WAVE-order channel; the LFE gets a low one.
        let freqs: Vec<f32> = (0..ch)
            .map(|c| {
                if ch >= 6 && c == 3 {
                    60.0
                } else {
                    400.0 + 230.0 * c as f32
                }
            })
            .collect();
        let frames = 48_000;
        let mut signal = vec![0.0f32; frames * ch];
        for (i, frame) in signal.chunks_exact_mut(ch).enumerate() {
            let t = i as f32 / 48_000.0;
            for (c, s) in frame.iter_mut().enumerate() {
                *s = 0.3 * (2.0 * std::f32::consts::PI * freqs[c] * t).sin();
            }
        }
        let path = tmp.path(&format!("surround-{ch}.opus"));
        write_opus(
            &path,
            &signal,
            &OpusFixture {
                channels: ch as u8,
                bitrate: 64_000 * ch as i32,
                ..OpusFixture::default()
            },
        )
        .expect("write");
        let mut d = decoder::open(&path).expect("open");
        assert_eq!(usize::from(d.spec().channels), ch);
        assert_eq!(d.spec().mask, default_mask(ch));
        let got = read_all(d.as_mut(), 4096);
        assert_eq!(got.len(), frames * ch);
        for c in 0..ch {
            let x = channel(&got, ch, c);
            let x = &x[4_800..43_200];
            let own = tone_amplitude(x, 48_000.0, freqs[c]);
            assert!(
                own > 0.2,
                "{ch} ch: channel {c} lost its {} Hz tone ({own})",
                freqs[c]
            );
            for (k, &f) in freqs.iter().enumerate() {
                if k != c {
                    let other = tone_amplitude(x, 48_000.0, f);
                    assert!(
                        other < 0.05,
                        "{ch} ch: {f} Hz leaked into channel {c} ({other})"
                    );
                }
            }
        }
    }
}

#[test]
fn ogg_extensions_are_sniffed() {
    let tmp = Temp::new("opus-ogg");
    let opus_path = tmp.path("a.opus");
    write_opus(&opus_path, &opus_signal(2, 9_600), &OpusFixture::default()).expect("write");
    for name in ["b.ogg", "c.oga", "D.OPUS"] {
        let p = tmp.path(name);
        std::fs::copy(&opus_path, &p).expect("copy");
        assert!(opus::is_opus(&p), "{name}");
        let mut d = decoder::open(&p).expect(name);
        assert_eq!(d.spec().codec, "Opus", "{name}");
        assert_eq!(read_all(d.as_mut(), 4096).len(), 9_600 * 2, "{name}");
    }
    // A Vorbis identification header is not Opus (Symphonia keeps it).
    let wav = tmp.path("x.wav");
    write_wav(&wav, 8_000, 1, Pcm::I16, &[0.0; 80]).expect("wav");
    assert!(!opus::is_opus(&wav));
    let mut vorbis = std::fs::read(&opus_path).expect("read");
    let head = vorbis
        .windows(8)
        .position(|w| w == b"OpusHead")
        .expect("head");
    vorbis[head..head + 8].copy_from_slice(b"\x01vorbis\0");
    let fake = tmp.path("fake.ogg");
    std::fs::write(&fake, &vorbis).expect("write");
    assert!(!opus::is_opus(&fake));
}

#[test]
fn damaged_opus_files_fail_cleanly() {
    let tmp = Temp::new("opus-bad");
    let good = tmp.path("good.opus");
    write_opus(&good, &opus_signal(2, 96_000), &OpusFixture::default()).expect("write");
    let bytes = std::fs::read(&good).expect("read");

    let missing = decoder::open(&tmp.path("missing.opus"))
        .err()
        .expect("missing");
    assert_eq!(missing.0, "file not found");

    let junk = tmp.path("junk.opus");
    std::fs::write(&junk, vec![0x5Au8; 5000]).expect("write");
    assert_short(&drain(&junk).expect_err("junk"));

    let empty = tmp.path("empty.opus");
    std::fs::write(&empty, b"").expect("write");
    assert_short(&drain(&empty).expect_err("empty"));

    // Headers only, no audio pages.
    let audio = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"OggS")
        .nth(2)
        .map(|(i, _)| i)
        .expect("third page");
    let headers = tmp.path("headers.opus");
    std::fs::write(&headers, &bytes[..audio]).expect("write");
    match drain(&headers) {
        Ok(n) => assert_eq!(n, 0),
        Err(e) => assert_short(&e),
    }

    // Truncated in the middle: plays what is there.
    let cut = tmp.path("cut.opus");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).expect("write");
    match drain(&cut) {
        Ok(n) => assert!(n < 96_000, "{n}"),
        Err(e) => assert_short(&e),
    }

    // Damaged pages in the middle are skipped (bad CRC); no panic.
    let mut broken = bytes.clone();
    for i in (bytes.len() / 3..bytes.len() / 3 + 400).step_by(7) {
        broken[i] ^= 0xA5;
    }
    let damaged = tmp.path("damaged.opus");
    std::fs::write(&damaged, &broken).expect("write");
    match drain(&damaged) {
        Ok(n) => assert!(n > 0 && n <= 96_000, "{n}"),
        Err(e) => assert_short(&e),
    }

    // Reserved channel mapping family.
    let mut reserved = bytes.clone();
    let head = reserved
        .windows(8)
        .position(|w| w == b"OpusHead")
        .expect("head");
    reserved[head + 18] = 255;
    let family = tmp.path("family.opus");
    std::fs::write(&family, &reserved).expect("write");
    assert_eq!(
        drain(&family).expect_err("family 255"),
        "unsupported format"
    );
}

// ---------------------------------------------------------------------------------------
// WavPack

#[test]
fn wavpack_lossless_is_bit_exact() {
    let tmp = Temp::new("wv-lossless");
    let cases = [
        ("s16.wv", 44_100, 2, Pcm::I16),
        ("s24.wv", 96_000, 2, Pcm::I24),
        ("mono.wv", 48_000, 1, Pcm::I16),
        ("six.wv", 44_100, 6, Pcm::I24),
        ("float.wv", 48_000, 2, Pcm::F32),
    ];
    for (name, rate, ch, pcm) in cases {
        let frames = rate as usize * 3 / 2;
        let signal = sweep(rate, ch, frames, 0.8);
        let path = tmp.path(name);
        let fixture = WavPackFixture {
            rate,
            channels: ch,
            pcm,
            hybrid_bits: None,
            correction: false,
        };
        write_wavpack(&path, &signal, &fixture).expect("write");
        let mut d = decoder::open(&path).expect(name);
        let spec = d.spec().clone();
        let bits = match pcm {
            Pcm::I16 => 16,
            Pcm::I24 => 24,
            Pcm::F32 => 32,
        };
        assert_eq!(
            (
                spec.rate,
                spec.channels,
                spec.bits,
                spec.codec.as_str(),
                spec.lossless
            ),
            (rate, ch, bits, "WavPack", true),
            "{name}"
        );
        assert_eq!(spec.mask, default_mask(usize::from(ch)), "{name}");
        assert!(spec.bitrate_kbps > 0, "{name}");
        assert_eq!(d.frames(), Some(frames as u64), "{name}");
        assert_eq!(d.duration_ms(), Some(1500), "{name}");
        let got = read_all(d.as_mut(), 1000);
        assert_samples(&got, &signal, pcm);
    }
}

#[test]
fn wavpack_hybrid_uses_the_correction_file() {
    let tmp = Temp::new("wv-hybrid");
    for pcm in [Pcm::I16, Pcm::I24] {
        let signal = sweep(44_100, 2, 66_150, 0.8);
        let path = tmp.path(&format!("hybrid-{}.wv", pcm as u8));
        let fixture = WavPackFixture {
            rate: 44_100,
            channels: 2,
            pcm,
            hybrid_bits: Some(3.0),
            correction: true,
        };
        write_wavpack(&path, &signal, &fixture).expect("write");
        let wvc = path.with_extension("wvc");
        assert!(wvc.exists(), "correction file written");
        // With the correction file: lossless again, bit exact.
        let mut d = decoder::open(&path).expect("open");
        assert!(d.spec().lossless);
        let exact = read_all(d.as_mut(), 4096);
        assert_samples(&exact, &signal, pcm);
        // Without it: lossy, same length, close to the original.
        std::fs::remove_file(&wvc).expect("remove wvc");
        let mut d = decoder::open(&path).expect("open");
        let spec = d.spec().clone();
        assert!(!spec.lossless, "hybrid without .wvc is lossy");
        assert_eq!(spec.bits, 0, "no bit depth for lossy streams");
        assert_eq!(d.frames(), Some(66_150));
        let lossy = read_all(d.as_mut(), 4096);
        assert_eq!(lossy.len(), signal.len());
        let diff: Vec<f32> = lossy.iter().zip(&signal).map(|(a, b)| a - b).collect();
        let err = rms(&diff);
        assert!(
            err > 0.0 && err < 0.02 * rms(&signal) + 0.01,
            "error rms {err}"
        );
    }
    // A hybrid file written without any correction file.
    let path = tmp.path("plain-hybrid.wv");
    let fixture = WavPackFixture {
        rate: 48_000,
        channels: 1,
        pcm: Pcm::I16,
        hybrid_bits: Some(2.5),
        correction: false,
    };
    write_wavpack(&path, &sweep(48_000, 1, 24_000, 0.5), &fixture).expect("write");
    assert!(!path.with_extension("wvc").exists());
    assert!(!decoder::open(&path).expect("open").spec().lossless);
}

#[test]
fn wavpack_seek_is_sample_exact() {
    let tmp = Temp::new("wv-seek");
    let path = tmp.path("seek.wv");
    let frames = 132_300; // 3 s
    let signal = sweep(44_100, 2, frames, 0.7);
    let fixture = WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I16,
        hybrid_bits: None,
        correction: false,
    };
    write_wavpack(&path, &signal, &fixture).expect("write");
    let mut d = decoder::open(&path).expect("open");
    for ms in [1_234u64, 0, 7, 2_999, 500] {
        let pos = d.seek(ms).expect("seek") as usize;
        assert_eq!(pos, ms as usize * 44_100 / 1000);
        let got = read_frames(d.as_mut(), 2_000);
        let n = (frames - pos).min(2_000);
        assert_samples(&got, &signal[pos * 2..(pos + n) * 2], Pcm::I16);
    }
    assert_eq!(d.seek(4_000).expect("seek"), frames as u64);
    assert!(read_frames(d.as_mut(), 10).is_empty());
    assert_eq!(d.seek(1_000).expect("seek"), 44_100);
    let got = read_frames(d.as_mut(), 10);
    assert_samples(&got, &signal[88_200..88_220], Pcm::I16);
}

#[test]
fn damaged_wavpack_files_fail_cleanly() {
    let tmp = Temp::new("wv-bad");
    let good = tmp.path("good.wv");
    let signal = sweep(44_100, 2, 88_200, 0.7);
    let fixture = WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I16,
        hybrid_bits: None,
        correction: false,
    };
    write_wavpack(&good, &signal, &fixture).expect("write");
    let bytes = std::fs::read(&good).expect("read");

    assert_eq!(
        decoder::open(&tmp.path("missing.wv"))
            .err()
            .expect("missing")
            .0,
        "file not found"
    );
    let junk = tmp.path("junk.wv");
    std::fs::write(&junk, vec![0x33u8; 4000]).expect("write");
    assert_eq!(drain(&junk).expect_err("junk"), "unsupported format");
    let empty = tmp.path("empty.wv");
    std::fs::write(&empty, b"").expect("write");
    assert_short(&drain(&empty).expect_err("empty"));
    let header = tmp.path("header.wv");
    std::fs::write(&header, &bytes[..40]).expect("write");
    if let Err(e) = drain(&header) {
        assert_short(&e);
    }
    let cut = tmp.path("cut.wv");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).expect("write");
    match drain(&cut) {
        Ok(n) => assert!(n < 88_200, "{n}"),
        Err(e) => assert_short(&e),
    }
    let mut broken = bytes.clone();
    for i in (bytes.len() / 3..bytes.len() / 3 + 300).step_by(5) {
        broken[i] ^= 0x5A;
    }
    let damaged = tmp.path("damaged.wv");
    std::fs::write(&damaged, &broken).expect("write");
    if let Err(e) = drain(&damaged) {
        assert_short(&e);
    }
}

// ---------------------------------------------------------------------------------------
// APE

#[test]
fn ape_is_bit_exact() {
    let tmp = Temp::new("ape");
    let cases = [
        ("s16.ape", 44_100, 2, Pcm::I16, LEVEL_NORMAL),
        ("fast.ape", 48_000, 1, Pcm::I16, LEVEL_FAST),
        ("s24.ape", 96_000, 2, Pcm::I24, LEVEL_EXTRA_HIGH),
        ("six.ape", 44_100, 6, Pcm::I24, LEVEL_HIGH),
        ("insane.ape", 44_100, 2, Pcm::I16, LEVEL_INSANE),
        ("float.ape", 48_000, 2, Pcm::F32, LEVEL_NORMAL),
    ];
    for (name, rate, ch, pcm, level) in cases {
        let frames = rate as usize * 3 / 2;
        let signal = sweep(rate, ch, frames, 0.8);
        let path = tmp.path(name);
        write_ape(&path, rate, ch, pcm, &signal, level).expect(name);
        let mut d = decoder::open(&path).expect(name);
        let spec = d.spec().clone();
        let bits = match pcm {
            Pcm::I16 => 16,
            Pcm::I24 => 24,
            Pcm::F32 => 32,
        };
        assert_eq!(
            (
                spec.rate,
                spec.channels,
                spec.bits,
                spec.codec.as_str(),
                spec.lossless
            ),
            (rate, ch, bits, "APE", true),
            "{name}"
        );
        assert!(spec.bitrate_kbps > 0, "{name}");
        assert_eq!(d.frames(), Some(frames as u64), "{name}");
        assert_eq!(d.duration_ms(), Some(1500), "{name}");
        let got = read_all(d.as_mut(), 1000);
        assert_samples(&got, &signal, pcm);
    }
}

#[test]
fn ape_seek_is_sample_exact() {
    let tmp = Temp::new("ape-seek");
    let path = tmp.path("seek.ape");
    let frames = 144_000; // 3 s
    let signal = sweep(48_000, 2, frames, 0.7);
    write_ape(&path, 48_000, 2, Pcm::I16, &signal, LEVEL_HIGH).expect("write");
    let mut d = decoder::open(&path).expect("open");
    for ms in [2_222u64, 0, 1, 1_536, 2_999] {
        let pos = d.seek(ms).expect("seek") as usize;
        assert_eq!(pos, ms as usize * 48);
        let got = read_frames(d.as_mut(), 3_000);
        let n = (frames - pos).min(3_000);
        assert_samples(&got, &signal[pos * 2..(pos + n) * 2], Pcm::I16);
    }
    assert_eq!(d.seek(3_000).expect("seek"), frames as u64);
    assert!(read_frames(d.as_mut(), 10).is_empty());
    assert_eq!(d.seek(500).expect("seek"), 24_000);
    let got = read_frames(d.as_mut(), 10);
    assert_samples(&got, &signal[48_000..48_020], Pcm::I16);
}

#[test]
fn damaged_ape_files_fail_cleanly() {
    let tmp = Temp::new("ape-bad");
    let good = tmp.path("good.ape");
    let signal = sweep(44_100, 2, 441_000, 0.7); // 10 s: several frames
    write_ape(&good, 44_100, 2, Pcm::I16, &signal, LEVEL_FAST).expect("write");
    let bytes = std::fs::read(&good).expect("read");

    assert_eq!(
        decoder::open(&tmp.path("missing.ape"))
            .err()
            .expect("missing")
            .0,
        "file not found"
    );
    for (name, data) in [
        ("junk.ape", vec![0x44u8; 6000]),
        ("empty.ape", Vec::new()),
        ("header.ape", bytes[..60].to_vec()),
    ] {
        let p = tmp.path(name);
        std::fs::write(&p, &data).expect("write");
        assert_short(&drain(&p).expect_err(name));
    }
    let cut = tmp.path("cut.ape");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).expect("write");
    match drain(&cut) {
        Ok(n) => assert!(n <= 441_000, "{n}"),
        Err(e) => assert_short(&e),
    }
    // A damaged frame decodes as silence and playback goes on.
    let mut broken = bytes.clone();
    for i in (bytes.len() / 2..bytes.len() / 2 + 2_000).step_by(3) {
        broken[i] ^= 0xC3;
    }
    let damaged = tmp.path("damaged.ape");
    std::fs::write(&damaged, &broken).expect("write");
    match drain(&damaged) {
        Ok(n) => assert_eq!(n, 441_000),
        Err(e) => assert_short(&e),
    }
}

// ---------------------------------------------------------------------------------------
// All three

#[test]
fn unicode_paths_open() {
    let tmp = Temp::new("ünïcödé-şarkı-日本");
    let signal = sweep(44_100, 2, 22_050, 0.5);
    let wv = tmp.path("Şarkı ğüış 日本語.wv");
    let fixture = WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I16,
        hybrid_bits: Some(3.0),
        correction: true,
    };
    write_wavpack(&wv, &signal, &fixture).expect("wv");
    let mut d = decoder::open(&wv).expect("wv");
    assert!(d.spec().lossless, ".wvc next to a Unicode name is found");
    assert_samples(&read_all(d.as_mut(), 4096), &signal, Pcm::I16);

    let ape = tmp.path("Ölçü ½ ♫.ape");
    write_ape(&ape, 44_100, 2, Pcm::I16, &signal, LEVEL_NORMAL).expect("ape");
    let mut d = decoder::open(&ape).expect("ape");
    assert_samples(&read_all(d.as_mut(), 4096), &signal, Pcm::I16);

    let op = tmp.path("Çalğı — 歌.opus");
    write_opus(&op, &opus_signal(2, 9_600), &OpusFixture::default()).expect("opus");
    let mut d = decoder::open(&op).expect("opus");
    assert_eq!(read_all(d.as_mut(), 4096).len(), 9_600 * 2);
}

#[test]
fn tags_report_codec_properties() {
    use lorem::tags::read::read;
    let tmp = Temp::new("tags");

    let op = tmp.path("a.opus");
    write_opus(
        &op,
        &opus_signal(2, 96_000),
        &OpusFixture {
            input_rate: 44_100,
            ..OpusFixture::default()
        },
    )
    .expect("opus");
    let t = read(&op).expect("read");
    assert_eq!(
        (
            t.codec.as_str(),
            t.lossless,
            t.bits,
            t.samplerate,
            t.channels
        ),
        ("Opus", false, 0, 48_000, 2)
    );
    assert!(t.duration_ms.abs_diff(2_000) <= 1, "{}", t.duration_ms);
    assert!((40..=250).contains(&t.bitrate), "{} kbps", t.bitrate);

    let signal = sweep(44_100, 2, 88_200, 0.6);
    let wv = tmp.path("b.wv");
    let lossless = WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I24,
        hybrid_bits: None,
        correction: false,
    };
    write_wavpack(&wv, &signal, &lossless).expect("wv");
    let t = read(&wv).expect("read");
    assert_eq!(
        (
            t.codec.as_str(),
            t.lossless,
            t.bits,
            t.samplerate,
            t.channels
        ),
        ("WavPack", true, 24, 44_100, 2)
    );
    assert!(t.duration_ms.abs_diff(2_000) <= 1, "{}", t.duration_ms);
    assert!(t.bitrate > 0);

    let hy = tmp.path("c.wv");
    let hybrid = WavPackFixture {
        pcm: Pcm::I16,
        hybrid_bits: Some(3.0),
        correction: true,
        ..lossless.clone()
    };
    write_wavpack(&hy, &signal, &hybrid).expect("hybrid");
    let t = read(&hy).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.lossless, t.bits),
        ("WavPack", true, 16)
    );
    std::fs::remove_file(hy.with_extension("wvc")).expect("remove wvc");
    let t = read(&hy).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.lossless, t.bits),
        ("WavPack", false, 0)
    );
    assert!(t.duration_ms.abs_diff(2_000) <= 1, "{}", t.duration_ms);

    let fl = tmp.path("d.wv");
    let float = WavPackFixture {
        pcm: Pcm::F32,
        ..lossless.clone()
    };
    write_wavpack(&fl, &signal, &float).expect("float");
    let t = read(&fl).expect("read");
    assert_eq!((t.lossless, t.bits), (true, 32));

    let ape = tmp.path("e.ape");
    write_ape(&ape, 44_100, 2, Pcm::I16, &signal, LEVEL_NORMAL).expect("ape");
    let t = read(&ape).expect("read");
    assert_eq!(
        (
            t.codec.as_str(),
            t.lossless,
            t.bits,
            t.samplerate,
            t.channels
        ),
        ("APE", true, 16, 44_100, 2)
    );
    assert!(t.duration_ms.abs_diff(2_000) <= 1, "{}", t.duration_ms);
    assert!(t.bitrate > 0);
}
