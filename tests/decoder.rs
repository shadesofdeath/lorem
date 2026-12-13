//! Decoder tests (§20.1 "her decoder: fixture'dan çözme + süre + seek") for the
//! formats that can be written in pure Rust here: WAV (16/24-bit, float), AIFF, FLAC
//! (verbatim subframes) and silent MP3.

use lorem::audio::decoder::{self, Decoder};
use lorem::audio::fixtures::{
    quantize, sweep, write_aiff, write_flac, write_mp3_silent, write_wav, Pcm, MP3_FRAME_SAMPLES,
};
use std::path::PathBuf;

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-dec-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("temp dir");
    d
}

fn read_all(d: &mut dyn Decoder, chunk_frames: usize) -> Vec<f32> {
    let ch = d.spec().channels as usize;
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

fn assert_samples(got: &[f32], want: &[f32], pcm: Pcm) {
    assert_eq!(got.len(), want.len(), "sample count");
    for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        let q = quantize(*w, pcm);
        assert!((g - q).abs() < 1e-6, "sample {i}: {g} vs {q}");
    }
}

#[test]
fn wav_and_aiff_decode_exactly() {
    let dir = temp_dir("formats");
    let cases = [
        ("s16.wav", 44100, 2, Pcm::I16, false),
        ("s24.wav", 48000, 1, Pcm::I24, false),
        ("f32.wav", 96000, 2, Pcm::F32, false),
        ("s16.aiff", 44100, 2, Pcm::I16, true),
        ("s24.aif", 48000, 2, Pcm::I24, true),
    ];
    for (name, rate, ch, pcm, aiff) in cases {
        let frames = rate as usize * 3 / 2;
        let signal = sweep(rate, ch, frames, 0.8);
        let path = dir.join(name);
        if aiff {
            write_aiff(&path, rate, ch, pcm, &signal).expect("write");
        } else {
            write_wav(&path, rate, ch, pcm, &signal).expect("write");
        }
        let mut d = decoder::open(&path).expect(name);
        let spec = d.spec().clone();
        assert_eq!(spec.rate, rate, "{name}");
        assert_eq!(spec.channels, ch, "{name}");
        assert_eq!(spec.codec, "PCM", "{name}");
        assert!(spec.lossless);
        let bits = match pcm {
            Pcm::I16 => 16,
            Pcm::I24 => 24,
            Pcm::F32 => 32,
        };
        assert_eq!(spec.bits, bits, "{name}");
        assert_eq!(d.frames(), Some(frames as u64), "{name}");
        assert_eq!(d.duration_ms(), Some(1500), "{name}");
        // Odd chunk sizes cross packet boundaries.
        let got = read_all(d.as_mut(), 999);
        assert_samples(&got, &signal, pcm);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn seek_is_sample_exact() {
    let dir = temp_dir("seek");
    let (rate, ch) = (44100u32, 2u16);
    let frames = rate as usize * 3;
    let signal = sweep(rate, ch, frames, 0.8);
    let path = dir.join("seek.wav");
    write_wav(&path, rate, ch, Pcm::I16, &signal).expect("write");
    let mut d = decoder::open(&path).expect("open");
    for ms in [1234u64, 0, 2999, 500, 1500] {
        let at = d.seek(ms).expect("seek");
        let want = ms * u64::from(rate) / 1000;
        assert!(at.abs_diff(want) <= 1, "seek {ms} → frame {at}");
        let mut buf = vec![0.0f32; 256 * ch as usize];
        let n = d.read(&mut buf).expect("read");
        assert!(n > 0);
        let start = at as usize * ch as usize;
        let want: Vec<f32> = signal[start..start + n * ch as usize].to_vec();
        assert_samples(&buf[..n * ch as usize], &want, Pcm::I16);
    }
    // Past the end: nothing more to read.
    let _ = d.seek(10_000);
    let mut buf = vec![0.0f32; 64];
    assert_eq!(d.read(&mut buf).expect("read"), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn flac_decodes_exactly_and_seeks() {
    let dir = temp_dir("flac");
    let cases = [
        // The last block is partial.
        ("s16.flac", 44100u32, 2u16, Pcm::I16, 44100 * 3 / 2 + 77),
        ("s24.flac", 96000, 1, Pcm::I24, 48000),
    ];
    for (name, rate, ch, pcm, frames) in cases {
        let signal = sweep(rate, ch, frames, 0.8);
        let path = dir.join(name);
        write_flac(&path, rate, ch, pcm, &signal).expect("write");
        let mut d = decoder::open(&path).expect(name);
        let spec = d.spec().clone();
        assert_eq!((spec.rate, spec.channels), (rate, ch), "{name}");
        assert_eq!(spec.codec, "FLAC", "{name}");
        assert!(spec.lossless);
        let bits = if pcm == Pcm::I16 { 16 } else { 24 };
        assert_eq!(spec.bits, bits, "{name}");
        assert_eq!(d.frames(), Some(frames as u64), "{name}");
        let got = read_all(d.as_mut(), 999);
        assert_samples(&got, &signal, pcm);
        for ms in [250u64, 0, 400] {
            let at = d.seek(ms).expect("seek");
            let want = ms * u64::from(rate) / 1000;
            assert!(at.abs_diff(want) <= 1, "{name}: seek {ms} → frame {at}");
            let mut buf = vec![0.0f32; 256 * ch as usize];
            let n = d.read(&mut buf).expect("read");
            assert!(n > 0);
            let start = at as usize * ch as usize;
            let want = &signal[start..start + n * ch as usize];
            assert_samples(&buf[..n * ch as usize], want, pcm);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn silent_mp3_decodes_and_seeks() {
    let dir = temp_dir("mp3");
    let path = dir.join("silent.mp3");
    write_mp3_silent(&path, 2, 40).expect("write");
    let mut d = decoder::open(&path).expect("open");
    let spec = d.spec().clone();
    assert_eq!((spec.rate, spec.channels), (44100, 2));
    assert_eq!((spec.codec.as_str(), spec.bitrate_kbps), ("MP3", 128));
    assert!(!spec.lossless);
    let frames = 40 * MP3_FRAME_SAMPLES as u64;
    assert_eq!(d.frames(), Some(frames));
    let got = read_all(d.as_mut(), 1000);
    assert_eq!(got.len() as u64, frames * 2);
    assert!(got.iter().all(|s| *s == 0.0));
    let at = d.seek(500).expect("seek");
    assert!(at.abs_diff(22050) <= 1, "seek 500 → frame {at}");
    let mut buf = vec![1.0f32; 512];
    assert!(d.read(&mut buf).expect("read") > 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn errors_have_short_reasons() {
    let dir = temp_dir("errors");
    let missing = dir.join("missing.flac");
    let e = decoder::open(&missing).err().expect("error");
    assert_eq!(e.0, "file not found");
    let junk = dir.join("junk.mp3");
    std::fs::write(&junk, vec![0x5Au8; 4096]).expect("write");
    let e = decoder::open(&junk).err().expect("error");
    assert_eq!(e.0, "unsupported format");
    let _ = std::fs::remove_dir_all(&dir);
}
