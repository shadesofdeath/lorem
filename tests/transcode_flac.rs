//! FLAC encoder (`transcode::flac`): files decode bit-exactly through `decoder::open`
//! (the way the player opens them) at every level, depth and channel count; an
//! independent walk over the frames checks every header and CRC; STREAMINFO (block and
//! frame sizes, length, MD5) and the seek table describe the frames that were written.

use lorem::audio::decoder;
use lorem::audio::dsp::analysis::{sine, white_noise};
use lorem::audio::fixtures::sweep;
use lorem::transcode::flac::{FlacEncoder, PADDING, SEEK_POINTS};
use lorem::transcode::quantize::Quantizer;
use lorem::transcode::{Encoder, PcmSpec, TranscodeError};
use std::path::{Path, PathBuf};

/// A temporary folder removed again when the test ends.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let d = std::env::temp_dir().join(format!(
            "lorem-transcode-flac-{}-{name}",
            std::process::id()
        ));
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

fn spec(rate: u32, channels: u16) -> PcmSpec {
    PcmSpec {
        rate,
        channels,
        mask: 0,
    }
}

/// The samples as `bits`-bit integers (no dither): what the file must hold.
fn ints(samples: &[f32], bits: u16) -> Vec<i32> {
    let mut out = Vec::new();
    Quantizer::new(bits, false).quantize_into(samples, &mut out);
    out
}

/// Values on the grid of `bits`-bit integers, as a decoder of such a source returns them.
fn on_grid(samples: &[f32], bits: u16) -> Vec<f32> {
    let scale = f64::from(1u32 << (bits - 1));
    ints(samples, bits)
        .iter()
        .map(|&v| (f64::from(v) / scale) as f32)
        .collect()
}

/// A deterministic music-like signal: decaying harmonic notes (four per second) over a
/// bass line, panned differently per channel, with low-frequency "ambience" noise and a
/// quiet white noise floor (about ±10 steps at 16 bits).
fn music(rate: u32, channels: usize, frames: usize) -> Vec<f32> {
    music_with_floor(rate, channels, frames, 1.0)
}

/// [`music`] with its noise (ambience and floor) scaled by `floor`.
fn music_with_floor(rate: u32, channels: usize, frames: usize, floor: f64) -> Vec<f32> {
    let notes = [220.0, 277.18, 329.63, 440.0, 554.37, 659.25, 164.81, 196.0];
    let white = white_noise(frames * channels, 1.0, 77);
    let r = f64::from(rate);
    let tau = 2.0 * std::f64::consts::PI;
    let mut ambience = vec![0.0f64; channels];
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let t = i as f64 / r;
        let beat = (t * 4.0) as usize;
        let since = t - beat as f64 / 4.0;
        let f = notes[(beat * 3) % notes.len()];
        let env = (-since * 5.0).exp();
        let mut lead = 0.0;
        for h in 1..=4 {
            lead += (tau * f * h as f64 * t).sin() / (h * h) as f64;
        }
        let bass = (tau * notes[(beat / 4) % notes.len()] / 4.0 * t).sin();
        for (c, amb) in ambience.iter_mut().enumerate() {
            let w = f64::from(white[i * channels + c]);
            *amb = 0.95 * *amb + 0.05 * w;
            let pan = 0.5 + 0.4 * ((c as f64 + 1.0) * 0.7 + t * 0.3).sin();
            let noise = floor * (0.05 * *amb + 0.0003 * w);
            let v = 0.4 * lead * env * pan + 0.3 * bass * (1.0 - 0.3 * pan) + noise;
            out.push(v as f32);
        }
    }
    out
}

fn encode(
    path: &Path,
    spec: PcmSpec,
    bits: u16,
    level: u8,
    samples: &[f32],
    chunk_frames: usize,
) -> Result<(), TranscodeError> {
    let mut enc: Box<dyn Encoder> = Box::new(FlacEncoder::create(path, spec, bits, level, false)?);
    let ch = usize::from(spec.channels);
    for chunk in samples.chunks(chunk_frames.max(1) * ch) {
        enc.write(chunk)?;
    }
    enc.finish()
}

/// Decodes a file completely through `decoder::open`, as `bits`-bit integers.
fn decode(path: &Path, bits: u16) -> (decoder::Spec, Option<u64>, Vec<i32>) {
    let mut d = decoder::open(path).expect("open");
    let spec = d.spec().clone();
    let frames = d.frames();
    let ch = usize::from(spec.channels);
    let mut all = Vec::new();
    let mut buf = vec![0.0f32; 3000 * ch];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        all.extend_from_slice(&buf[..n * ch]);
    }
    (spec, frames, ints(&all, bits))
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16_update(mut crc: u16, b: u8) -> u16 {
    crc ^= u16::from(b) << 8;
    for _ in 0..8 {
        crc = if crc & 0x8000 != 0 {
            (crc << 1) ^ 0x8005
        } else {
            crc << 1
        };
    }
    crc
}

#[derive(Debug, Default)]
struct StreamInfo {
    min_block: u16,
    max_block: u16,
    min_frame: u32,
    max_frame: u32,
    rate: u32,
    channels: u32,
    bits: u32,
    total: u64,
    md5: [u8; 16],
}

#[derive(Debug)]
struct Frame {
    /// Offset from the first frame.
    offset: u64,
    number: u32,
    block: u32,
    len: usize,
    assignment: u8,
}

#[derive(Debug, Default)]
struct Parsed {
    info: StreamInfo,
    seek: Vec<(u64, u64, u16)>,
    placeholders: usize,
    padding: usize,
    vendor: String,
    comments: u32,
    frames: Vec<Frame>,
}

/// Parses the metadata blocks and walks the frames; every header CRC-8 and frame CRC-16
/// is checked (frame ends are found by the next sync code whose preceding CRC matches).
fn parse(data: &[u8]) -> Parsed {
    assert_eq!(&data[..4], b"fLaC");
    let mut p = Parsed::default();
    let mut pos = 4;
    let mut kinds = Vec::new();
    loop {
        let last = data[pos] & 0x80 != 0;
        let kind = data[pos] & 0x7F;
        let len = (usize::from(data[pos + 1]) << 16)
            | (usize::from(data[pos + 2]) << 8)
            | usize::from(data[pos + 3]);
        let body = &data[pos + 4..pos + 4 + len];
        kinds.push(kind);
        match kind {
            0 => {
                assert_eq!(len, 34);
                let packed = u64::from_be_bytes(body[10..18].try_into().unwrap());
                p.info = StreamInfo {
                    min_block: u16::from_be_bytes([body[0], body[1]]),
                    max_block: u16::from_be_bytes([body[2], body[3]]),
                    min_frame: u32::from_be_bytes([0, body[4], body[5], body[6]]),
                    max_frame: u32::from_be_bytes([0, body[7], body[8], body[9]]),
                    rate: (packed >> 44) as u32,
                    channels: ((packed >> 41) & 7) as u32 + 1,
                    bits: ((packed >> 36) & 31) as u32 + 1,
                    total: packed & 0xF_FFFF_FFFF,
                    md5: body[18..34].try_into().unwrap(),
                };
            }
            1 => p.padding = len,
            3 => {
                assert_eq!(len % 18, 0);
                for point in body.chunks(18) {
                    let sample = u64::from_be_bytes(point[..8].try_into().unwrap());
                    if sample == u64::MAX {
                        p.placeholders += 1;
                    } else {
                        assert_eq!(p.placeholders, 0, "placeholders come last");
                        let offset = u64::from_be_bytes(point[8..16].try_into().unwrap());
                        p.seek
                            .push((sample, offset, u16::from_be_bytes([point[16], point[17]])));
                    }
                }
            }
            4 => {
                let vlen = u32::from_le_bytes(body[..4].try_into().unwrap()) as usize;
                p.vendor = String::from_utf8(body[4..4 + vlen].to_vec()).unwrap();
                p.comments = u32::from_le_bytes(body[4 + vlen..8 + vlen].try_into().unwrap());
                assert_eq!(body.len(), 8 + vlen);
            }
            _ => panic!("unexpected metadata block {kind}"),
        }
        pos += 4 + len;
        if last {
            break;
        }
    }
    assert_eq!(
        kinds,
        [0, 3, 4, 1],
        "STREAMINFO, SEEKTABLE, VORBIS_COMMENT, PADDING"
    );
    let audio = pos;
    while pos < data.len() {
        assert_eq!(&data[pos..pos + 2], &[0xFF, 0xF8], "sync code at {pos}");
        let b2 = data[pos + 2];
        let b3 = data[pos + 3];
        assert_eq!(b3 & 1, 0, "reserved bit");
        let mut h = pos + 4;
        // Frame number (UTF-8 coded).
        let lead = data[h];
        let extra = lead.leading_ones() as usize;
        let mut number = if extra == 0 {
            u32::from(lead)
        } else {
            u32::from(lead & (0x7F >> extra))
        };
        for i in 1..extra.max(1) {
            assert_eq!(data[h + i] & 0xC0, 0x80);
            number = (number << 6) | u32::from(data[h + i] & 0x3F);
        }
        h += extra.max(1);
        let block = match b2 >> 4 {
            1 => 192,
            c @ 2..=5 => 576 << (c - 2),
            6 => {
                h += 1;
                u32::from(data[h - 1]) + 1
            }
            7 => {
                h += 2;
                u32::from(u16::from_be_bytes([data[h - 2], data[h - 1]])) + 1
            }
            c @ 8..=15 => 256 << (c - 8),
            c => panic!("block size code {c}"),
        };
        let rate = match b2 & 0x0F {
            0 => p.info.rate,
            1 => 88_200,
            2 => 176_400,
            3 => 192_000,
            4 => 8_000,
            5 => 16_000,
            6 => 22_050,
            7 => 24_000,
            8 => 32_000,
            9 => 44_100,
            10 => 48_000,
            11 => 96_000,
            12 => {
                h += 1;
                u32::from(data[h - 1]) * 1000
            }
            13 => {
                h += 2;
                u32::from(u16::from_be_bytes([data[h - 2], data[h - 1]]))
            }
            14 => {
                h += 2;
                u32::from(u16::from_be_bytes([data[h - 2], data[h - 1]])) * 10
            }
            c => panic!("rate code {c}"),
        };
        assert_eq!(rate, p.info.rate, "frame header rate");
        let bits = match (b3 >> 1) & 7 {
            4 => 16,
            6 => 24,
            c => panic!("bits code {c}"),
        };
        assert_eq!(bits, p.info.bits);
        let assignment = b3 >> 4;
        if p.info.channels == 2 {
            assert!(
                matches!(assignment, 1 | 8 | 9 | 10),
                "assignment {assignment}"
            );
        } else {
            assert_eq!(u32::from(assignment), p.info.channels - 1);
        }
        assert_eq!(
            crc8(&data[pos..h]),
            data[h],
            "header CRC-8 of frame {number}"
        );
        // Find the end: the first following sync code (or the end of the file) preceded
        // by the CRC-16 of everything before it.
        let mut crc = 0u16;
        let mut history = [0u16; 3]; // CRC after i − 2, i − 1, i bytes
        let mut end = None;
        for i in pos..=data.len() {
            if i >= h + 3 {
                let candidate = i == data.len() || data[i..].starts_with(&[0xFF, 0xF8]);
                if candidate && history[0] == u16::from_be_bytes([data[i - 2], data[i - 1]]) {
                    end = Some(i);
                    break;
                }
            }
            if i < data.len() {
                crc = crc16_update(crc, data[i]);
                history = [history[1], history[2], crc];
            }
        }
        let end = end.unwrap_or_else(|| panic!("no valid CRC-16 for frame {number}"));
        p.frames.push(Frame {
            offset: (pos - audio) as u64,
            number,
            block,
            len: end - pos,
            assignment,
        });
        pos = end;
    }
    p
}

/// Every structural property of a file holding `expected` (integers, interleaved).
fn check_structure(path: &Path, expected: &[i32], spec: PcmSpec, bits: u16, block: u16) -> Parsed {
    let data = std::fs::read(path).unwrap();
    let p = parse(&data);
    let ch = usize::from(spec.channels);
    let frames = (expected.len() / ch) as u64;
    let i = &p.info;
    assert_eq!((i.min_block, i.max_block), (block, block));
    assert_eq!(i.rate, spec.rate);
    assert_eq!(i.channels as usize, ch);
    assert_eq!(i.bits, u32::from(bits));
    assert_eq!(i.total, frames);
    assert_eq!(p.vendor, "Lorem");
    assert_eq!(p.comments, 0);
    assert_eq!(p.padding, PADDING);
    assert_eq!(p.seek.len() + p.placeholders, SEEK_POINTS);
    // Frames: consecutive numbers, full blocks but the last, sizes as STREAMINFO says.
    let mut sample = 0u64;
    for (k, f) in p.frames.iter().enumerate() {
        assert_eq!(f.number as usize, k);
        if k + 1 < p.frames.len() {
            assert_eq!(f.block, u32::from(block));
        } else {
            assert!(f.block <= u32::from(block) && f.block > 0);
        }
        sample += u64::from(f.block);
    }
    assert_eq!(sample, frames);
    if p.frames.is_empty() {
        assert_eq!((i.min_frame, i.max_frame), (0, 0));
    } else {
        let min = p.frames.iter().map(|f| f.len).min().unwrap() as u32;
        let max = p.frames.iter().map(|f| f.len).max().unwrap() as u32;
        assert_eq!((i.min_frame, i.max_frame), (min, max));
    }
    // Seek points name real frames: those holding a multiple of 10 s.
    let spacing = u64::from(spec.rate) * 10;
    let on_grid = |start: u64, n: u32| start.div_ceil(spacing) * spacing < start + u64::from(n);
    let want: Vec<usize> = (0..p.frames.len())
        .filter(|&k| on_grid(k as u64 * u64::from(block), p.frames[k].block))
        .collect();
    let got: Vec<usize> = p
        .seek
        .iter()
        .map(|&(sample, offset, n)| {
            let index = p
                .frames
                .iter()
                .position(|f| f.offset == offset)
                .expect("seek point at a frame");
            assert_eq!(sample, index as u64 * u64::from(block));
            assert_eq!(u32::from(n), p.frames[index].block);
            index
        })
        .collect();
    if want.len() <= SEEK_POINTS {
        assert_eq!(got, want, "seek points");
    } else {
        assert!(got.windows(2).all(|w| w[0] < w[1]) && got.first() == Some(&0));
    }
    // MD5 of the samples as little-endian integers of the stream's width.
    let width = usize::from(bits / 8);
    let bytes: Vec<u8> = expected
        .iter()
        .flat_map(|v| v.to_le_bytes()[..width].to_vec())
        .collect();
    assert_eq!(
        i.md5,
        lorem::sys::hash::md5(&bytes).unwrap(),
        "STREAMINFO MD5"
    );
    p
}

/// Encodes, decodes and checks everything; returns the file size and the parse.
fn round_trip(
    t: &Temp,
    name: &str,
    samples: &[f32],
    spec: PcmSpec,
    bits: u16,
    level: u8,
) -> (u64, Parsed) {
    let path = t.path(name);
    encode(&path, spec, bits, level, samples, 1000).unwrap();
    let expected = ints(samples, bits);
    let block = if level <= 2 { 1152 } else { 4096 };
    let parsed = check_structure(&path, &expected, spec, bits, block);
    let (dspec, frames, got) = decode(&path, bits);
    assert_eq!(dspec.rate, spec.rate, "{name}");
    assert_eq!(dspec.channels, spec.channels, "{name}");
    assert_eq!(u32::from(dspec.bits), u32::from(bits), "{name}");
    assert_eq!(dspec.codec, "FLAC");
    if !expected.is_empty() {
        assert_eq!(
            frames,
            Some((expected.len() / usize::from(spec.channels)) as u64)
        );
    }
    assert_eq!(got.len(), expected.len(), "{name}: length");
    if let Some(i) = got.iter().zip(&expected).position(|(a, b)| a != b) {
        panic!(
            "{name}: sample {i} decodes as {} instead of {}",
            got[i], expected[i]
        );
    }
    (std::fs::metadata(&path).unwrap().len(), parsed)
}

#[test]
fn every_level_round_trips_bit_exactly() {
    let t = Temp::new("levels");
    // Not a multiple of either block size; music-like stereo at 44.1 kHz.
    let frames = 4096 * 3 + 1234;
    let input = on_grid(&music(44_100, 2, frames), 16);
    // Audio bytes per level (the reserved metadata would dominate such a short file).
    let mut sizes = Vec::new();
    for level in 0..=8u8 {
        let (_, p) = round_trip(
            &t,
            &format!("l{level}.flac"),
            &input,
            spec(44_100, 2),
            16,
            level,
        );
        sizes.push(p.frames.iter().map(|f| f.len as u64).sum::<u64>());
        if level >= 2 {
            // Correlated channels: some frames use a side channel.
            assert!(p.frames.iter().any(|f| f.assignment != 1), "level {level}");
        }
    }
    // Stronger levels never lose much; the extremes differ clearly.
    assert!(sizes[8] < sizes[0], "{sizes:?}");
    assert!(sizes[5] < sizes[2], "{sizes:?}");
    assert!(sizes[8] <= sizes[5] + sizes[5] / 100, "{sizes:?}");
    let raw = (frames * 2 * 2) as u64;
    assert!(sizes[5] < raw * 6 / 10, "level 5: {} of {raw}", sizes[5]);
}

#[test]
fn depths_and_channel_counts() {
    let t = Temp::new("depths");
    let frames = 4096 + 777;
    for bits in [16u16, 24] {
        for ch in [1u16, 2, 6] {
            let input = on_grid(&sweep(48_000, ch, frames, 0.9), bits);
            for level in [0u8, 5] {
                round_trip(
                    &t,
                    &format!("{bits}-{ch}-{level}.flac"),
                    &input,
                    spec(48_000, ch),
                    bits,
                    level,
                );
            }
        }
    }
    // Eight channels, each its own signal.
    let noise = white_noise(frames * 8, 0.5, 3);
    let input: Vec<f32> = noise
        .chunks(8)
        .enumerate()
        .flat_map(|(i, n)| {
            (0..8).map(move |c| {
                let t = i as f32 / 48_000.0;
                0.4 * (std::f32::consts::TAU * (200.0 + 150.0 * c as f32) * t).sin() + n[c] * 0.05
            })
        })
        .collect();
    round_trip(&t, "8ch.flac", &on_grid(&input, 24), spec(48_000, 8), 24, 3);
}

#[test]
fn special_signals() {
    let t = Temp::new("special");
    let frames = 4096 * 2 + 100;
    let s2 = spec(44_100, 2);
    // Digital silence: constant subframes only, a few bytes per frame.
    let silence = vec![0.0f32; frames * 2];
    let (size, p) = round_trip(&t, "silence.flac", &silence, s2, 16, 5);
    assert!(p.frames.iter().all(|f| f.len < 20), "{:?}", p.frames);
    assert!(size < 8192 + 2000 + 100);
    // Full-scale square wave: both extremes of the 16- and 24-bit ranges.
    let square: Vec<f32> = (0..frames * 2)
        .map(|i| if (i / 2 / 50) % 2 == 0 { 1.0 } else { -1.0 })
        .collect();
    let (_, p) = round_trip(&t, "square16.flac", &square, s2, 16, 5);
    // Isolated jumps of 65 535 are expensive for Rice codes, yet far below raw size.
    assert!(
        p.frames.iter().all(|f| f.len < 4096 * 4 / 2),
        "{:?}",
        p.frames
    );
    round_trip(&t, "square24.flac", &square, s2, 24, 8);
    round_trip(&t, "square0.flac", &square, s2, 16, 0);
    // Full-scale white noise cannot be compressed: verbatim / escaped partitions keep
    // the size at the raw size plus a little.
    let noise = white_noise(frames * 2, 1.0, 11);
    let (size, _) = round_trip(&t, "noise.flac", &noise, s2, 16, 5);
    let raw = (frames * 4) as u64;
    assert!(size < raw + raw / 50 + 8192 + 2000, "{size} vs raw {raw}");
    round_trip(&t, "noise24.flac", &noise, s2, 24, 2);
    // Left/right identical, opposite, or one silent.
    let tone = sine(1000.0, 44_100, frames as f32 / 44_100.0, 0.7, 1);
    let same: Vec<f32> = tone.iter().flat_map(|&v| [v, v]).collect();
    let opposite: Vec<f32> = tone.iter().flat_map(|&v| [v, -v]).collect();
    let one_side: Vec<f32> = tone.iter().flat_map(|&v| [v, 0.0]).collect();
    for (name, input) in [
        ("same", same),
        ("opposite", opposite),
        ("oneside", one_side),
    ] {
        for level in [1u8, 4, 7] {
            round_trip(
                &t,
                &format!("{name}{level}.flac"),
                &on_grid(&input, 16),
                s2,
                16,
                level,
            );
        }
    }
    // A DC offset with a little noise, and a ramp (perfectly predicted by FIXED order 2).
    let dc: Vec<f32> = white_noise(frames, 0.001, 5)
        .iter()
        .map(|n| 0.3 + n)
        .collect();
    round_trip(&t, "dc.flac", &dc, spec(44_100, 1), 16, 6);
    let ramp: Vec<f32> = (0..frames)
        .map(|i| (i as f32 / frames as f32) * 1.8 - 0.9)
        .collect();
    round_trip(&t, "ramp.flac", &on_grid(&ramp, 24), spec(44_100, 1), 24, 3);
}

#[test]
fn sixteen_bit_audio_in_a_24_bit_file_costs_almost_nothing_extra() {
    // The low 8 bits are zero in every sample ("wasted bits"): shifted out, not coded.
    // (Mid/side frames keep one more bit: at 24 bits the mid channel's low bit is not
    // dropped.)
    let t = Temp::new("wasted");
    let input = on_grid(&music(44_100, 2, 4096 * 3), 16);
    let audio = |p: &Parsed| p.frames.iter().map(|f| f.len as u64).sum::<u64>();
    let (_, p16) = round_trip(&t, "a16.flac", &input, spec(44_100, 2), 16, 5);
    let (_, p24) = round_trip(&t, "a24.flac", &input, spec(44_100, 2), 24, 5);
    let (a16, a24) = (audio(&p16), audio(&p24));
    assert!(a24 < a16 + a16 / 50, "16-bit {a16}, 24-bit {a24}");
    let mono = on_grid(&music(44_100, 1, 4096 * 3), 16);
    let (_, p16) = round_trip(&t, "m16.flac", &mono, spec(44_100, 1), 16, 5);
    let (_, p24) = round_trip(&t, "m24.flac", &mono, spec(44_100, 1), 24, 5);
    // Mono: only the wasted-bits field of each subframe (1 byte per frame) differs.
    assert!(
        audio(&p24) <= audio(&p16) + 3 + 3,
        "{} {}",
        audio(&p16),
        audio(&p24)
    );
}

#[test]
fn very_short_files_and_odd_lengths() {
    let t = Temp::new("short");
    let input = on_grid(&sweep(44_100, 2, 9000, 0.8), 16);
    for frames in [
        1usize, 2, 3, 5, 15, 16, 17, 33, 1151, 1152, 1153, 4095, 4096, 4097, 8192,
    ] {
        for level in [0u8, 5] {
            round_trip(
                &t,
                &format!("{frames}-{level}.flac"),
                &input[..frames * 2],
                spec(44_100, 2),
                16,
                level,
            );
        }
    }
    // No samples at all: a valid file with headers only.
    let path = t.path("empty.flac");
    encode(&path, spec(44_100, 2), 16, 5, &[], 100).unwrap();
    let p = check_structure(&path, &[], spec(44_100, 2), 16, 4096);
    assert!(p.frames.is_empty() && p.seek.is_empty());
    assert_eq!(p.info.md5, lorem::sys::hash::md5(b"").unwrap());
    let (dspec, _, got) = decode(&path, 16);
    assert_eq!(dspec.channels, 2);
    assert!(got.is_empty());
}

#[test]
fn chunking_does_not_change_the_file() {
    let t = Temp::new("chunks");
    let input = on_grid(&music(32_000, 2, 9000), 16);
    let a = t.path("a.flac");
    let b = t.path("b.flac");
    encode(&a, spec(32_000, 2), 16, 6, &input, 100_000).unwrap();
    encode(&b, spec(32_000, 2), 16, 6, &input, 7).unwrap();
    assert!(std::fs::read(&a).unwrap() == std::fs::read(&b).unwrap());
}

#[test]
fn seek_table_points_every_ten_seconds() {
    // 25 s at a low rate keeps the test fast: points at 0, 10 and 20 s.
    let t = Temp::new("seek");
    let rate = 2_000;
    let input = on_grid(&sweep(rate, 1, rate as usize * 25 + 300, 0.5), 16);
    let (_, p) = round_trip(&t, "seek.flac", &input, spec(rate, 1), 16, 3);
    assert_eq!(p.seek.len(), 3);
    assert_eq!(p.seek[0], (0, 0, 4096));
    assert_eq!(p.placeholders, SEEK_POINTS - 3);
    // Decoder seeks land sample exactly on the right samples.
    let mut d = decoder::open(&t.path("seek.flac")).unwrap();
    for ms in [0u64, 9_999, 10_000, 21_234, 24_000] {
        let pos = d.seek(ms).unwrap() as usize;
        assert_eq!(pos, ms as usize * 2);
        let mut buf = [0.0f32; 16];
        let n = d.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], &input[pos..pos + n], "after seeking to {ms} ms");
    }
}

#[test]
fn sample_rates_and_header_codes() {
    let t = Temp::new("rates");
    for rate in [
        1u32, 8_000, 11_025, 22_050, 44_100, 88_200, 96_000, 192_000, 352_800, 384_000, 100_001,
        655_350,
    ] {
        let input = on_grid(&sweep(rate.max(1000), 1, 3000, 0.6), 16);
        round_trip(&t, &format!("{rate}.flac"), &input, spec(rate, 1), 16, 3);
    }
}

#[test]
fn symphonia_verifies_the_md5() {
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    let t = Temp::new("verify");
    for (bits, ch) in [(16u16, 2u16), (24, 1), (24, 6)] {
        let path = t.path(&format!("{bits}-{ch}.flac"));
        let input = on_grid(&sweep(48_000, ch, 10_000, 0.7), bits);
        encode(&path, spec(48_000, ch), bits, 4, &input, 4000).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut probed = symphonia::default::get_probe()
            .format(
                &Hint::new(),
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .unwrap();
        let track = probed.format.default_track().unwrap().clone();
        let mut dec = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions { verify: true })
            .unwrap();
        let mut frames = 0;
        while let Ok(packet) = probed.format.next_packet() {
            frames += dec.decode(&packet).unwrap().frames();
        }
        assert_eq!(frames, 10_000);
        assert_eq!(dec.finalize().verify_ok, Some(true), "{bits}-bit {ch} ch");
    }
}

#[test]
fn dither_stays_within_one_step() {
    let t = Temp::new("dither");
    let path = t.path("d.flac");
    let input = sine(440.0, 44_100, 0.3, 0.5, 2);
    let mut enc = FlacEncoder::create(&path, spec(44_100, 2), 16, 5, true).unwrap();
    enc.write(&input).unwrap();
    Box::new(enc).finish().unwrap();
    let (_, _, got) = decode(&path, 16);
    let plain = ints(&input, 16);
    assert_eq!(got.len(), plain.len());
    assert!(got.iter().zip(&plain).all(|(a, b)| (a - b).abs() <= 1));
    assert!(got.iter().zip(&plain).filter(|(a, b)| a != b).count() > plain.len() / 10);
}

#[test]
fn rejects_unsupported_input() {
    let t = Temp::new("reject");
    let p = t.path("x.flac");
    let bad = [
        (spec(44_100, 2), 8u16),
        (spec(44_100, 2), 20),
        (spec(44_100, 2), 32),
        (spec(44_100, 0), 16),
        (spec(44_100, 9), 16),
        (spec(0, 2), 16),
        (spec(655_351, 2), 16),
    ];
    for (s, bits) in bad {
        assert!(
            matches!(
                FlacEncoder::create(&p, s, bits, 5, false),
                Err(TranscodeError::Unsupported(_))
            ),
            "{s:?} {bits}"
        );
    }
    let mut enc = FlacEncoder::create(&p, spec(44_100, 2), 16, 99, false).unwrap();
    assert!(matches!(
        enc.write(&[0.0; 3]),
        Err(TranscodeError::Encoder(_))
    ));
    enc.write(&[0.1; 4]).unwrap();
    Box::new(enc).finish().unwrap();
    let (_, _, got) = decode(&p, 16);
    assert_eq!(got.len(), 4);
}

/// Compression and speed figures (release build:
/// `cargo test --release --test transcode_flac -- --ignored --nocapture`).
#[test]
#[ignore]
fn report_compression_and_speed() {
    let t = Temp::new("report");
    let secs = 60;
    // The full noise floor carries about 7.4 bits of randomness per sample, which no
    // predictor removes; at a tenth of it the tonal part (where predictors differ) counts.
    for floor in [1.0, 0.1] {
        let input = on_grid(&music_with_floor(44_100, 2, 44_100 * secs, floor), 16);
        let raw = (input.len() * 2) as f64;
        for level in 0..=8u8 {
            let path = t.path(&format!("r{level}.flac"));
            let start = std::time::Instant::now();
            encode(&path, spec(44_100, 2), 16, level, &input, 4096).unwrap();
            let elapsed = start.elapsed().as_secs_f64();
            let size = std::fs::metadata(&path).unwrap().len() as f64;
            println!(
                "noise floor {floor}, level {level}: {:.2} % of raw, {:.0}x realtime",
                100.0 * size / raw,
                secs as f64 / elapsed
            );
        }
    }
}
