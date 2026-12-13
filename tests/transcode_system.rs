//! Streaming system encoders (`transcode::system` over `sys::mf`, `sys::wavpack` and
//! `sys::ape`): every format is encoded from small chunks and decoded again through
//! `decoder::open`, the way the player opens files. Lossless output must be bit-exact;
//! lossy output must keep its tones, channels, length and timing. Media Foundation
//! formats this Windows lacks are skipped with a note.
//!
//! Measured on Windows 11 (26300) with the system encoders, 4 s of 44.1 kHz stereo:
//! AAC decodes with exact timing to the input length rounded up to whole 1024-frame
//! packets (+752 frames); MP3 to exactly the input length (gapless header); WMA with
//! exact timing, rounded up to whole 2048-frame packets (+1776); HE-AAC (decoded by
//! Media Foundation) 962 frames late and 3824 frames longer in all. ALAC is bit-exact
//! but padded with silence to whole 4096-frame packets, which the container does not
//! mark (Media Foundation's own decoder plays the padding too).

use lorem::audio::decoder::{self, Decoder};
use lorem::audio::dsp::analysis::{channel, tone_amplitude};
use lorem::audio::fixtures_mf::{marker_offset, test_signal};
use lorem::sys::ape;
use lorem::sys::mf::{self, EncodeFormat};
use lorem::sys::wavpack::{Compression, Hybrid, HybridRate};
use lorem::transcode::quantize::Quantizer;
use lorem::transcode::system::{
    plan_mf, ApeOptions, MfOptions, OutputPlan, SystemFormat, WavPackOptions,
};
use lorem::transcode::{Encoder, PcmSpec, TranscodeError};
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Instant;

/// Tests share it; the memory test holds it alone, so that no other test allocates
/// while it measures the process.
static GATE: RwLock<()> = RwLock::new(());

/// A temporary folder removed again when the test ends; holds the gate meanwhile.
struct Temp {
    dir: PathBuf,
    _shared: Option<RwLockReadGuard<'static, ()>>,
    _exclusive: Option<RwLockWriteGuard<'static, ()>>,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let shared = GATE.read().unwrap_or_else(|e| e.into_inner());
        Temp::create(name, Some(shared), None)
    }

    /// For a test that runs alone.
    fn exclusive(name: &str) -> Temp {
        let exclusive = GATE.write().unwrap_or_else(|e| e.into_inner());
        Temp::create(name, None, Some(exclusive))
    }

    fn create(
        name: &str,
        shared: Option<RwLockReadGuard<'static, ()>>,
        exclusive: Option<RwLockWriteGuard<'static, ()>>,
    ) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-tsys-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Temp {
            dir,
            _shared: shared,
            _exclusive: exclusive,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn spec(rate: u32, channels: u16) -> PcmSpec {
    PcmSpec {
        rate,
        channels,
        mask: 0,
    }
}

/// The tone of its own each channel carries on top of the common signal.
fn tone_hz(c: usize) -> f32 {
    2000.0 + 400.0 * c as f32
}

/// The fixture signal (1 kHz tone and a timing marker at 0.25 s, the same on every
/// channel) at 60 %, plus a tone of its own per channel (catches swapped channels).
fn signal(rate: u32, channels: u16, frames: usize) -> Vec<f32> {
    let ch = usize::from(channels);
    test_signal(rate, channels, frames)
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let t = (i / ch) as f64 / f64::from(rate);
            let own = 0.25 * (2.0 * std::f64::consts::PI * f64::from(tone_hz(i % ch)) * t).sin();
            (0.6 * f64::from(v) + own) as f32
        })
        .collect()
}

/// `samples` as an exact `bits`-bit source decodes: quantized and scaled back.
fn exact(samples: &[f32], bits: u16) -> Vec<f32> {
    let mut q = Quantizer::new(bits, false);
    let scale = f64::from(1u32 << (bits - 1));
    samples
        .iter()
        .map(|&x| (f64::from(q.quantize(x)) / scale) as f32)
        .collect()
}

/// Frame counts of the writes: odd sizes, single frames and larger blocks.
const CHUNKS: [usize; 6] = [1, 100, 1023, 4096, 333, 2];

fn feed(enc: &mut dyn Encoder, samples: &[f32], channels: usize) {
    let mut at = 0;
    for &frames in CHUNKS.iter().cycle() {
        if at >= samples.len() {
            break;
        }
        let n = (frames * channels).min(samples.len() - at);
        enc.write(&samples[at..at + n]).expect("write");
        at += n;
    }
}

/// Plans, encodes `samples` (interleaved, `spec`) in small chunks and finishes.
fn encode(
    format: &SystemFormat,
    path: &Path,
    spec: &PcmSpec,
    samples: &[f32],
) -> Result<OutputPlan, TranscodeError> {
    let plan = format.plan(spec)?;
    let mut enc = format.create(path, spec)?;
    feed(enc.as_mut(), samples, usize::from(spec.channels));
    enc.finish()?;
    Ok(plan)
}

struct Decoded {
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

impl Decoded {
    fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }
}

fn decode(path: &Path) -> Decoded {
    let mut d: Box<dyn Decoder> = decoder::open(path).expect("open");
    let rate = d.spec().rate;
    let channels = usize::from(d.spec().channels);
    let mut samples = Vec::new();
    let mut buf = vec![0.0f32; 4096 * channels];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        samples.extend_from_slice(&buf[..n * channels]);
    }
    Decoded {
        rate,
        channels,
        samples,
    }
}

/// Index and values of the first difference.
fn first_difference(a: &[f32], b: &[f32]) -> Option<(usize, f32, f32)> {
    a.iter()
        .zip(b)
        .enumerate()
        .find(|(_, (x, y))| x != y)
        .map(|(i, (x, y))| (i, *x, *y))
}

fn assert_bit_exact(what: &str, decoded: &Decoded, reference: &[f32]) {
    assert_eq!(
        decoded.samples.len(),
        reference.len(),
        "{what}: {} frames decoded, {} encoded",
        decoded.frames(),
        reference.len() / decoded.channels
    );
    if let Some((i, got, want)) = first_difference(&decoded.samples, reference) {
        panic!("{what}: sample {i} decoded as {got}, encoded {want}");
    }
}

fn db(ratio: f32) -> f32 {
    20.0 * ratio.max(1e-9).log10()
}

/// Every channel keeps its own tone (within `tolerance_db` of 0.25) and does not carry
/// the tone of another channel; measured over the middle of the decoded audio.
fn assert_tones(what: &str, decoded: &Decoded, tolerance_db: f32) {
    let frames = decoded.frames();
    let window = frames / 2..frames / 2 + (decoded.rate as usize / 2).min(frames / 3);
    for c in 0..decoded.channels {
        let ch = channel(&decoded.samples, decoded.channels, c);
        let part = &ch[window.clone()];
        let own = tone_amplitude(part, decoded.rate as f32, tone_hz(c));
        assert!(
            db(own / 0.25).abs() <= tolerance_db,
            "{what}: channel {c} tone at {:.1} dB",
            db(own / 0.25)
        );
        for other in (0..decoded.channels).filter(|&o| o != c) {
            let leak = tone_amplitude(part, decoded.rate as f32, tone_hz(other));
            assert!(
                db(leak / 0.25) < -30.0,
                "{what}: channel {c} carries the tone of channel {other} at {:.1} dB",
                db(leak / 0.25)
            );
        }
    }
}

fn mf_available(format: EncodeFormat) -> bool {
    let ok = mf::encoder_available(format);
    if !ok {
        println!("skipped: this Windows has no {} encoder", format.name());
    }
    ok
}

fn mf(format: EncodeFormat, kbps: u32, bits: u16) -> SystemFormat {
    SystemFormat::Mf(MfOptions {
        format,
        kbps,
        bits,
        dither: false,
    })
}

#[test]
fn encoder_caps_describe_the_system_encoders() {
    for format in EncodeFormat::ALL {
        let Some(caps) = mf::encoder_caps(format) else {
            println!("{}: not available", format.name());
            continue;
        };
        println!(
            "{}: input bits {:?}, rates {:?}, channels {:?}, depths {:?}, 44.1 kHz stereo kbps {:?}",
            format.name(),
            caps.input_bits,
            caps.rates(),
            caps.channel_counts(),
            caps.depths(),
            caps.bitrates(44100, 2)
        );
        assert_eq!(caps.format, format);
        assert!(!caps.types.is_empty());
        assert!(caps.channel_counts().iter().all(|&c| c > 0));
        if format.is_lossless() {
            assert!(caps.depths().contains(&16) && caps.depths().contains(&24));
            assert!(caps.accepts(44100, 2, 16) && caps.accepts(96000, 2, 24));
            assert!(caps.bitrates(44100, 2).is_empty());
        } else {
            assert!(caps.depths().is_empty());
            assert!(caps.input_bits.contains(&16));
            assert!(caps.rates().iter().all(|&r| r <= 96000));
        }
    }
    if mf::encoder_available(EncodeFormat::Aac) {
        let caps = mf::encoder_caps(EncodeFormat::Aac).expect("caps");
        assert!(caps.accepts(44100, 2, 16) && !caps.accepts(44100, 2, 12));
        let kbps = caps.bitrates(44100, 2);
        assert!(kbps.contains(&128) && kbps.contains(&256), "{kbps:?}");
    }
    if mf::encoder_available(EncodeFormat::HeAac) {
        // HE-AAC types only: no 256 kbps configuration.
        let kbps = mf::encoder_caps(EncodeFormat::HeAac)
            .expect("caps")
            .bitrates(44100, 2);
        assert!(kbps.iter().all(|&k| k <= 128), "{kbps:?}");
    }
    if mf::encoder_available(EncodeFormat::Mp3) {
        let caps = mf::encoder_caps(EncodeFormat::Mp3).expect("caps");
        assert!(caps.channel_counts().iter().all(|&c| c <= 2));
    }
}

#[test]
fn mf_lossless_is_bit_exact() {
    let t = Temp::new("mf-lossless");
    for (format, bits, rate, channels) in [
        (EncodeFormat::Flac, 16, 44100, 2),
        (EncodeFormat::Flac, 24, 96000, 2),
        (EncodeFormat::Flac, 24, 48000, 6),
        (EncodeFormat::Alac, 16, 44100, 2),
        (EncodeFormat::Alac, 24, 48000, 2),
        (EncodeFormat::Alac, 16, 48000, 1),
    ] {
        if !mf_available(format) {
            continue;
        }
        let what = format!("{} {bits}-bit {rate} Hz {channels} ch", format.name());
        let input = exact(&signal(rate, channels, rate as usize * 2), bits);
        let path = t.path(&format!("{bits}-{rate}-{channels}.{}", format.extension()));
        let plan = encode(&mf(format, 0, bits), &path, &spec(rate, channels), &input)
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(
            (plan.rate, plan.channels, plan.bits),
            (rate, channels, bits)
        );
        let mut decoded = decode(&path);
        assert_eq!(decoded.rate, rate, "{what}");
        if format == EncodeFormat::Alac {
            // The system ALAC encoder pads the last packet to 4096 frames with silence
            // and the container does not mark it (Media Foundation's own decoder plays
            // it too).
            let frames = input.len() / usize::from(channels);
            assert_eq!(decoded.frames(), frames.div_ceil(4096) * 4096, "{what}");
            let padding = decoded.samples.split_off(input.len());
            assert!(
                padding.iter().all(|&x| x == 0.0),
                "{what}: padding is not silent"
            );
        }
        assert_bit_exact(&what, &decoded, &input);
    }
}

#[test]
fn mf_lossy_formats_keep_tones_length_and_timing() {
    let t = Temp::new("mf-lossy");
    let rate = 44100;
    let frames = rate as usize * 4;
    let input = signal(rate, 2, frames);
    // (format, kbps, extra frames allowed at the end, timing offset range)
    for (format, kbps, padding, timing) in [
        (EncodeFormat::Aac, 256, 1024, 0..=2),
        (EncodeFormat::Mp3, 320, 0, 0..=2),
        (EncodeFormat::Wma, 192, 2048, 0..=2),
        (EncodeFormat::HeAac, 64, 4096, 0..=2048),
    ] {
        if !mf_available(format) {
            continue;
        }
        let name = format.name();
        let path = t.path(&format!("lossy-{name}.{}", format.extension()));
        let plan = encode(&mf(format, kbps, 16), &path, &spec(rate, 2), &input)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((plan.rate, plan.channels, plan.kbps), (rate, 2, kbps));
        let decoded = decode(&path);
        let offset = marker_offset(&decoded.samples, 2, rate, 4096).expect("marker");
        println!(
            "{name} {kbps} kbps: {} frames in, {} out (+{}), marker at {offset:+}",
            frames,
            decoded.frames(),
            decoded.frames() as i64 - frames as i64
        );
        assert_eq!(decoded.rate, rate, "{name}");
        assert!(
            decoded.frames() >= frames && decoded.frames() <= frames + padding,
            "{name}: {} frames decoded from {frames}",
            decoded.frames()
        );
        assert!(timing.contains(&offset), "{name}: marker at {offset}");
        let tolerance = if format == EncodeFormat::HeAac {
            3.0
        } else {
            1.0
        };
        assert_tones(name, &decoded, tolerance);
    }
}

#[test]
fn mf_converts_unsupported_rates() {
    let t = Temp::new("mf-resample");
    if mf_available(EncodeFormat::Aac) {
        // 96 kHz → 48 kHz for AAC (lossy output stays at or below 48 kHz).
        let frames = 96000 * 3;
        let input = signal(96000, 2, frames);
        let path = t.path("hi.m4a");
        let plan = encode(
            &mf(EncodeFormat::Aac, 192, 16),
            &path,
            &spec(96000, 2),
            &input,
        )
        .expect("aac");
        assert_eq!((plan.rate, plan.kbps), (48000, 192));
        assert!(plan.resamples(&spec(96000, 2)));
        let decoded = decode(&path);
        assert_eq!(decoded.rate, 48000);
        let want = frames / 2;
        assert!(
            decoded.frames() >= want && decoded.frames() <= want + 1024,
            "{} frames decoded",
            decoded.frames()
        );
        let offset = marker_offset(&decoded.samples, 2, 48000, 4096).expect("marker");
        assert!((-2..=2).contains(&offset), "marker at {offset}");
        assert_tones("AAC from 96 kHz", &decoded, 1.0);
    }
    if mf_available(EncodeFormat::Flac) {
        // 32 kHz → 44.1 kHz for FLAC: the converted length is exact.
        let frames = 32000 * 2;
        let input = signal(32000, 2, frames);
        let path = t.path("lo.flac");
        let plan = encode(
            &mf(EncodeFormat::Flac, 0, 16),
            &path,
            &spec(32000, 2),
            &input,
        )
        .expect("flac");
        assert_eq!((plan.rate, plan.bits), (44100, 16));
        let decoded = decode(&path);
        assert_eq!(decoded.rate, 44100);
        assert_eq!(
            decoded.frames(),
            (frames as u64 * 44100).div_ceil(32000) as usize
        );
        assert_tones("FLAC from 32 kHz", &decoded, 0.5);
    }
}

#[test]
fn mf_plans_explain_impossible_inputs() {
    let t = Temp::new("mf-unsupported");
    if mf_available(EncodeFormat::Mp3) {
        let mp3 = mf(EncodeFormat::Mp3, 320, 16);
        let path = t.path("six.mp3");
        let Err(TranscodeError::Unsupported(msg)) = mp3.create(&path, &spec(44100, 6)) else {
            panic!("MP3 took 6 channels");
        };
        assert!(msg.contains("MP3") && msg.contains('6'), "{msg}");
        assert!(!path.exists(), "a refused encode left a file");
        println!("MP3, 6 channels: {msg}");
        // Other rates and bitrates are mapped to what the encoder offers.
        let plan = plan_mf(&spec(22050, 1), &MfOptions::new(EncodeFormat::Mp3)).expect("plan");
        assert_eq!(plan.rate, 22050);
        assert!(plan.kbps > 0 && plan.kbps <= 160, "{plan:?}");
    }
    if mf_available(EncodeFormat::Aac) {
        let Err(TranscodeError::Unsupported(msg)) =
            mf(EncodeFormat::Aac, 256, 16).plan(&spec(44100, 3))
        else {
            panic!("AAC took 3 channels");
        };
        assert!(msg.contains("AAC") && msg.contains('3'), "{msg}");
        let plan = plan_mf(&spec(44100, 2), &MfOptions::new(EncodeFormat::Aac)).expect("plan");
        assert_eq!((plan.rate, plan.bits, plan.kbps), (44100, 16, 256));
        let plan = plan_mf(
            &spec(44100, 2),
            &MfOptions {
                kbps: 200,
                ..MfOptions::new(EncodeFormat::Aac)
            },
        )
        .expect("plan");
        assert_eq!(plan.kbps, 192);
    }
    if mf_available(EncodeFormat::Flac) {
        assert!(matches!(
            mf(EncodeFormat::Flac, 0, 16).plan(&spec(44100, 9)),
            Err(TranscodeError::Unsupported(_))
        ));
        // Depths go up to the next one the encoder stores, or its deepest.
        let flac = |bits| {
            plan_mf(
                &spec(44100, 2),
                &MfOptions {
                    bits,
                    ..MfOptions::new(EncodeFormat::Flac)
                },
            )
        };
        assert_eq!(flac(20).expect("plan").bits, 24);
        assert_eq!(flac(32).expect("plan").bits, 24);
    }
    assert!(matches!(
        SystemFormat::WavPack(WavPackOptions::default()).plan(&spec(0, 2)),
        Err(TranscodeError::Unsupported(_))
    ));
}

#[test]
fn wavpack_modes_round_trip() {
    let t = Temp::new("wavpack");
    let rate = 44100;
    let frames = rate as usize * 2;
    let lossless = |bits, compression, extra| {
        SystemFormat::WavPack(WavPackOptions {
            bits,
            float: false,
            compression,
            extra,
            hybrid: None,
            md5: true,
            dither: false,
        })
    };
    let input16 = exact(&signal(rate, 2, frames), 16);
    let mut sizes = Vec::new();
    for (compression, extra) in [
        (Compression::Fast, 0),
        (Compression::Normal, 0),
        (Compression::High, 0),
        (Compression::VeryHigh, 0),
        (Compression::Normal, 2),
    ] {
        let what = format!("WavPack {compression:?} x{extra}");
        let path = t.path(&format!("{compression:?}-{extra}.wv"));
        encode(
            &lossless(16, compression, extra),
            &path,
            &spec(rate, 2),
            &input16,
        )
        .unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_bit_exact(&what, &decode(&path), &input16);
        sizes.push(std::fs::metadata(&path).expect("size").len());
    }
    println!("WavPack fast/normal/high/very high/x2 sizes: {sizes:?}");
    // Six channels at 24 bits (stored with the standard speaker mask), and 20 bits in a
    // 24-bit container.
    for (bits, channels) in [(24, 6), (20, 2)] {
        let what = format!("WavPack {bits}-bit {channels} ch");
        let input = exact(&signal(48000, channels, 48000), bits);
        let path = t.path(&format!("{bits}-{channels}.wv"));
        encode(
            &lossless(bits, Compression::High, 0),
            &path,
            &spec(48000, channels),
            &input,
        )
        .unwrap_or_else(|e| panic!("{what}: {e}"));
        let decoded = decode(&path);
        assert_eq!(decoded.rate, 48000);
        assert_bit_exact(&what, &decoded, &input);
    }
    // Float samples are stored as they are.
    let float = SystemFormat::WavPack(WavPackOptions {
        float: true,
        ..WavPackOptions::default()
    });
    let input = signal(rate, 2, frames);
    let path = t.path("float.wv");
    let plan = encode(&float, &path, &spec(rate, 2), &input).expect("float");
    assert!(plan.float && plan.bits == 32);
    assert_bit_exact("WavPack float", &decode(&path), &input);
}

#[test]
fn wavpack_md5_covers_the_audio() {
    let t = Temp::new("wavpack-md5");
    for bits in [8u16, 16, 20, 24] {
        let input = exact(&signal(44100, 2, 30000), bits);
        let path = t.path(&format!("md5-{bits}.wv"));
        let format = SystemFormat::WavPack(WavPackOptions {
            bits,
            ..WavPackOptions::default()
        });
        encode(&format, &path, &spec(44100, 2), &input).expect("encode");
        // The audio as a WAV file stores it: unsigned 8-bit, else signed little-endian
        // and left-justified in whole bytes.
        let width = usize::from(bits.div_ceil(8));
        let shift = u32::from(bits.div_ceil(8) * 8 - bits);
        let mut q = Quantizer::new(bits, false);
        let mut wav = Vec::new();
        for &x in &input {
            let v = q.quantize(x) << shift;
            if width == 1 {
                wav.push((v as u8) ^ 0x80);
            } else {
                wav.extend_from_slice(&v.to_le_bytes()[..width]);
            }
        }
        let md5 = lorem::sys::hash::md5(&wav).expect("md5");
        let file = std::fs::read(&path).expect("read");
        assert!(
            file.windows(16).any(|w| w == md5),
            "{bits}-bit: MD5 of the audio not stored"
        );
    }
}

#[test]
fn wavpack_hybrid_with_and_without_correction() {
    let t = Temp::new("wavpack-hybrid");
    let rate = 44100;
    let frames = rate as usize * 3;
    let input = exact(&signal(rate, 2, frames), 16);
    let hybrid = |rate, correction| {
        SystemFormat::WavPack(WavPackOptions {
            hybrid: Some(Hybrid { rate, correction }),
            ..WavPackOptions::default()
        })
    };
    // Lossy alone: close to the input, no correction file.
    let path = t.path("lossy.wv");
    encode(
        &hybrid(HybridRate::BitsPerSample(4.0), false),
        &path,
        &spec(rate, 2),
        &input,
    )
    .expect("hybrid");
    assert!(!t.path("lossy.wvc").exists());
    let decoded = decode(&path);
    assert_eq!(decoded.samples.len(), input.len());
    let noise: f64 = decoded
        .samples
        .iter()
        .zip(&input)
        .map(|(a, b)| f64::from(a - b).powi(2))
        .sum();
    let power: f64 = input.iter().map(|&x| f64::from(x).powi(2)).sum();
    let snr = 10.0 * (power / noise.max(1e-30)).log10();
    println!("WavPack hybrid 4 bits/sample: SNR {snr:.1} dB");
    assert!(snr > 30.0, "SNR {snr:.1} dB");
    // With the correction file the decoder is lossless again.
    let path = t.path("corrected.wv");
    encode(
        &hybrid(HybridRate::BitsPerSample(4.0), true),
        &path,
        &spec(rate, 2),
        &input,
    )
    .expect("hybrid + wvc");
    assert!(t.path("corrected.wvc").exists());
    assert_bit_exact("WavPack hybrid + correction", &decode(&path), &input);
    // A bitrate target lands near the requested size.
    let path = t.path("kbps.wv");
    encode(
        &hybrid(HybridRate::Kbps(256.0), false),
        &path,
        &spec(rate, 2),
        &input,
    )
    .expect("hybrid kbps");
    let kbps = std::fs::metadata(&path).expect("size").len() as f64 * 8.0 / 3.0 / 1000.0;
    println!("WavPack hybrid 256 kbps target: {kbps:.0} kbps");
    assert!((200.0..=300.0).contains(&kbps), "{kbps:.0} kbps");
}

#[test]
fn ape_levels_and_depths_round_trip() {
    let t = Temp::new("ape");
    let rate = 44100;
    let input16 = exact(&signal(rate, 2, rate as usize * 2), 16);
    for level in ape::LEVELS {
        let what = format!("APE level {level}");
        let path = t.path(&format!("level-{level}.ape"));
        let format = SystemFormat::Ape(ApeOptions {
            level,
            ..ApeOptions::default()
        });
        encode(&format, &path, &spec(rate, 2), &input16).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_bit_exact(&what, &decode(&path), &input16);
    }
    for (bits, float, channels) in [(8, false, 2), (24, false, 6), (32, false, 1), (32, true, 2)] {
        let what = format!("APE {bits}-bit float={float} {channels} ch");
        let raw = signal(48000, channels, 48000);
        let input = if float { raw } else { exact(&raw, bits) };
        let path = t.path(&format!("{bits}-{float}-{channels}.ape"));
        let format = SystemFormat::Ape(ApeOptions {
            bits,
            float,
            level: ape::LEVEL_HIGH,
            ..ApeOptions::default()
        });
        encode(&format, &path, &spec(48000, channels), &input)
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        let decoded = decode(&path);
        assert_eq!(decoded.rate, 48000);
        assert_bit_exact(&what, &decoded, &input);
    }
}

#[test]
fn ape_seek_table_follows_the_length_hint() {
    let t = Temp::new("ape-sized");
    let frames = 44100 * 2;
    let input = exact(&signal(44100, 2, frames), 16);
    let sized = |max_frames| {
        SystemFormat::Ape(ApeOptions {
            max_frames,
            ..ApeOptions::default()
        })
    };
    let unknown = t.path("unknown.ape");
    let known = t.path("known.ape");
    encode(&sized(None), &unknown, &spec(44100, 2), &input).expect("unknown length");
    encode(&sized(Some(frames as u64)), &known, &spec(44100, 2), &input).expect("known length");
    let a = std::fs::metadata(&unknown).expect("size").len();
    let b = std::fs::metadata(&known).expect("size").len();
    println!("APE seek table: {a} bytes with unknown length, {b} with the length known");
    assert!(a - b > 200_000, "{a} vs {b}");
    assert_bit_exact("APE unknown length", &decode(&unknown), &input);
    assert_bit_exact("APE known length", &decode(&known), &input);
    // More audio than announced fails, and the file is removed.
    let short = t.path("short.ape");
    let mut enc = sized(Some(1000))
        .create(&short, &spec(44100, 2))
        .expect("create");
    let result = (|| {
        for chunk in input.chunks(2 * 4096) {
            enc.write(chunk)?;
        }
        enc.finish()
    })();
    let Err(e) = result else {
        panic!("more audio than announced was accepted");
    };
    println!("APE over the hint: {e}");
    assert!(!short.exists());
}

#[test]
fn output_does_not_depend_on_chunking() {
    let t = Temp::new("chunking");
    let input = exact(&signal(44100, 2, 44100 * 2), 16);
    let mut formats = vec![
        SystemFormat::WavPack(WavPackOptions::default()),
        SystemFormat::Ape(ApeOptions::default()),
    ];
    if mf::encoder_available(EncodeFormat::Flac) {
        formats.push(mf(EncodeFormat::Flac, 0, 16));
    }
    for format in formats {
        let name = format.name();
        let small = t.path(&format!("small.{}", format.extension()));
        let whole = t.path(&format!("whole.{}", format.extension()));
        encode(&format, &small, &spec(44100, 2), &input).expect("small chunks");
        let mut enc = format.create(&whole, &spec(44100, 2)).expect("create");
        enc.write(&input).expect("write");
        enc.finish().expect("finish");
        let a = std::fs::read(&small).expect("read");
        let b = std::fs::read(&whole).expect("read");
        assert!(a == b, "{name}: output depends on the chunk sizes");
    }
}

#[test]
fn unfinished_and_empty_encodes_leave_no_files() {
    let t = Temp::new("cleanup");
    let input = signal(44100, 2, 20000);
    let mut formats = vec![
        SystemFormat::WavPack(WavPackOptions {
            hybrid: Some(Hybrid {
                rate: HybridRate::BitsPerSample(3.0),
                correction: true,
            }),
            ..WavPackOptions::default()
        }),
        SystemFormat::Ape(ApeOptions::default()),
    ];
    for format in [EncodeFormat::Aac, EncodeFormat::Flac] {
        if mf::encoder_available(format) {
            formats.push(mf(format, 0, 16));
        }
    }
    for format in formats {
        let name = format.name();
        let path = t.path(&format!("dropped.{}", format.extension()));
        let wvc = path.with_extension("wvc");
        let mut enc = format.create(&path, &spec(44100, 2)).expect("create");
        enc.write(&input).expect("write");
        assert!(path.exists(), "{name}: no file while writing");
        drop(enc);
        assert!(
            !path.exists() && !wvc.exists(),
            "{name}: dropped encoder left a file"
        );
        let enc = format.create(&path, &spec(44100, 2)).expect("create");
        let Err(e) = enc.finish() else {
            panic!("{name}: empty encode succeeded");
        };
        println!("{name}, no audio: {e}");
        assert!(
            !path.exists() && !wvc.exists(),
            "{name}: empty encode left a file"
        );
    }
}

#[test]
fn encoders_run_on_other_threads() {
    let t = Temp::new("threads");
    let mut formats = vec![
        SystemFormat::WavPack(WavPackOptions::default()),
        SystemFormat::Ape(ApeOptions::default()),
    ];
    if mf::encoder_available(EncodeFormat::Aac) {
        formats.push(mf(EncodeFormat::Aac, 128, 16));
    }
    let input = signal(44100, 2, 44100);
    // Created here, fed and finished on a worker thread (as the converter does).
    std::thread::scope(|s| {
        for format in &formats {
            let path = t.path(&format!("thread.{}", format.extension()));
            let mut enc = format.create(&path, &spec(44100, 2)).expect("create");
            let input = &input;
            s.spawn(move || {
                enc.write(input).expect("write");
                enc.finish().expect("finish");
                assert!(decode(&path).frames() >= 44100);
            });
        }
    });
}

/// Ten minutes of audio through each streaming encoder: the process memory must stop
/// growing once the encoder runs (anything that kept the audio, or let the Sink Writer
/// queue it, would grow with the length: 106 MB for the whole input).
#[test]
fn ten_minutes_stream_in_constant_memory() {
    let t = Temp::exclusive("long");
    let mib = |bytes: u64| bytes / (1024 * 1024);
    let rate = 44100;
    let second = signal(rate, 2, rate as usize);
    let mut formats = vec![
        SystemFormat::WavPack(WavPackOptions {
            compression: Compression::Fast,
            md5: false,
            ..WavPackOptions::default()
        }),
        SystemFormat::Ape(ApeOptions {
            level: ape::LEVEL_FAST,
            ..ApeOptions::default()
        }),
    ];
    for format in [EncodeFormat::Flac, EncodeFormat::Aac] {
        if mf::encoder_available(format) {
            formats.push(mf(format, 0, 16));
        }
    }
    for format in formats {
        let name = format.name();
        let path = t.path(&format!("long.{}", format.extension()));
        let before = lorem::sys::process::memory_info().private_bytes;
        // Private bytes every 10 s of audio.
        let mut readings = Vec::new();
        let started = Instant::now();
        let mut enc = format.create(&path, &spec(rate, 2)).expect("create");
        for s in 1..=600 {
            enc.write(&second).expect("write");
            if s % 10 == 0 {
                readings.push(lorem::sys::process::memory_info().private_bytes);
            }
        }
        enc.finish().expect("finish");
        let elapsed = started.elapsed();
        let peak = readings.iter().copied().max().unwrap_or(before);
        let settled = readings[readings.len() / 3];
        let late_peak = readings[readings.len() / 3..]
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let growth = mib(peak.saturating_sub(before));
        let late = mib(late_peak.saturating_sub(settled));
        let size = mib(std::fs::metadata(&path).expect("size").len());
        println!(
            "{name}: 10 min in {:.1} s ({:.0}x real time), {size} MB, memory +{growth} MB \
             (+{late} MB after the first 200 s)",
            elapsed.as_secs_f64(),
            600.0 / elapsed.as_secs_f64()
        );
        assert!(growth < 64, "{name}: memory grew by {growth} MB");
        assert!(
            late < 8,
            "{name}: memory kept growing ({late} MB in the last 400 s)"
        );
        std::fs::remove_file(&path).expect("remove");
    }
}
