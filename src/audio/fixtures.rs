//! Test signal files written in pure Rust (README §9 `xtask gen-fixtures`: WAV/AIFF).
//! Used by the decoder / engine tests and by `cargo xtask gen-fixtures`.

use std::io::{self, Write};
use std::path::Path;

/// Sample encoding of a written file.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Pcm {
    I16,
    I24,
    F32,
}

impl Pcm {
    fn bytes(self) -> usize {
        match self {
            Pcm::I16 => 2,
            Pcm::I24 => 3,
            Pcm::F32 => 4,
        }
    }

    fn bits(self) -> u16 {
        (self.bytes() * 8) as u16
    }
}

/// The value a sample takes after a round trip through `pcm` (what a decoder returns).
pub fn quantize(s: f32, pcm: Pcm) -> f32 {
    match pcm {
        Pcm::I16 => int_value(s, 16) as f32 / 32768.0,
        Pcm::I24 => int_value(s, 24) as f32 / 8_388_608.0,
        Pcm::F32 => s,
    }
}

fn int_value(s: f32, bits: u32) -> i32 {
    let max = (1i64 << (bits - 1)) as f64;
    (f64::from(s) * max).round().clamp(-max, max - 1.0) as i32
}

fn encode(samples: &[f32], pcm: Pcm, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * pcm.bytes());
    for &s in samples {
        match pcm {
            Pcm::I16 => {
                let v = int_value(s, 16) as i16;
                if big_endian {
                    out.extend_from_slice(&v.to_be_bytes());
                } else {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            Pcm::I24 => {
                let b = int_value(s, 24).to_le_bytes();
                if big_endian {
                    out.extend_from_slice(&[b[2], b[1], b[0]]);
                } else {
                    out.extend_from_slice(&b[..3]);
                }
            }
            Pcm::F32 => out.extend_from_slice(&s.to_le_bytes()),
        }
    }
    out
}

/// Writes a RIFF/WAVE file (PCM or IEEE float).
pub fn write_wav(
    path: &Path,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
) -> io::Result<()> {
    let data = encode(samples, pcm, false);
    let block = channels * pcm.bytes() as u16;
    let tag: u16 = if pcm == Pcm::F32 { 3 } else { 1 };
    let mut f = Vec::with_capacity(data.len() + 44);
    f.extend_from_slice(b"RIFF");
    f.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    f.extend_from_slice(b"WAVEfmt ");
    f.extend_from_slice(&16u32.to_le_bytes());
    f.extend_from_slice(&tag.to_le_bytes());
    f.extend_from_slice(&channels.to_le_bytes());
    f.extend_from_slice(&rate.to_le_bytes());
    f.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    f.extend_from_slice(&block.to_le_bytes());
    f.extend_from_slice(&pcm.bits().to_le_bytes());
    f.extend_from_slice(b"data");
    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.extend_from_slice(&data);
    std::fs::File::create(path)?.write_all(&f)
}

/// 80-bit IEEE extended encoding of a sample rate (AIFF `COMM`).
fn extended(rate: u32) -> [u8; 10] {
    let mut out = [0u8; 10];
    if rate == 0 {
        return out;
    }
    let exp = 31 - rate.leading_zeros();
    let mantissa = u64::from(rate) << (63 - exp);
    out[..2].copy_from_slice(&((16383 + exp) as u16).to_be_bytes());
    out[2..].copy_from_slice(&mantissa.to_be_bytes());
    out
}

/// Writes an AIFF file (big-endian integer PCM; `F32` is not supported by AIFF).
pub fn write_aiff(
    path: &Path,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
) -> io::Result<()> {
    if pcm == Pcm::F32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "AIFF is integer PCM",
        ));
    }
    let data = encode(samples, pcm, true);
    let frames = samples.len() / channels.max(1) as usize;
    let mut f = Vec::with_capacity(data.len() + 54);
    f.extend_from_slice(b"FORM");
    f.extend_from_slice(&(4 + 26 + 16 + data.len() as u32).to_be_bytes());
    f.extend_from_slice(b"AIFFCOMM");
    f.extend_from_slice(&18u32.to_be_bytes());
    f.extend_from_slice(&channels.to_be_bytes());
    f.extend_from_slice(&(frames as u32).to_be_bytes());
    f.extend_from_slice(&pcm.bits().to_be_bytes());
    f.extend_from_slice(&extended(rate));
    f.extend_from_slice(b"SSND");
    f.extend_from_slice(&(8 + data.len() as u32).to_be_bytes());
    f.extend_from_slice(&0u32.to_be_bytes());
    f.extend_from_slice(&0u32.to_be_bytes());
    f.extend_from_slice(&data);
    std::fs::File::create(path)?.write_all(&f)
}

/// A non-periodic test signal: a slow logarithmic sweep plus a quieter second tone, so
/// any dropped, repeated or shifted samples show up when compared sample by sample.
pub fn sweep(rate: u32, channels: u16, frames: usize, amp: f32) -> Vec<f32> {
    let ch = channels.max(1) as usize;
    let mut out = Vec::with_capacity(frames * ch);
    let r = f64::from(rate);
    let (f0, f1) = (110.0f64, 2_000.0f64);
    let dur = frames.max(1) as f64 / r;
    let k = (f1 / f0).ln() / dur;
    for i in 0..frames {
        let t = i as f64 / r;
        let phase = 2.0 * std::f64::consts::PI * f0 * ((k * t).exp() - 1.0) / k;
        for c in 0..ch {
            let second = (2.0 * std::f64::consts::PI * (330.0 + 110.0 * c as f64) * t).sin();
            let v = 0.75 * phase.sin() + 0.25 * second;
            out.push((v * f64::from(amp)) as f32);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_encodes_common_rates() {
        // 44100 Hz = 0x400E AC44 0000 0000 0000
        assert_eq!(extended(44100), [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        assert_eq!(extended(48000)[..4], [0x40, 0x0E, 0xBB, 0x80]);
    }

    #[test]
    fn quantize_matches_encoding() {
        assert_eq!(quantize(0.5, Pcm::I16), 16384.0 / 32768.0);
        assert_eq!(quantize(1.0, Pcm::I16), 32767.0 / 32768.0);
        assert_eq!(quantize(-1.0, Pcm::I24), -1.0);
    }
}
