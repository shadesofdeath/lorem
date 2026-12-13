//! Encoded test files (README §9 `xtask gen-fixtures`, §20.1 format tests): FLAC, ALAC,
//! AAC, HE-AAC, MP3 and WMA through the Media Foundation encoders, DSF / DSDIFF through
//! the sigma-delta modulator, all carrying one known signal. A machine without an
//! encoder gets the reason as an error, so that tests can skip with it (README §23
//! rule 6).

use super::decoder::dsd::{write_dff, write_dsf_with_id3, DffInfoText};
use super::dsp::analysis::sine;
use super::fixtures::{quantize, Pcm};
use crate::sys::mf::{encode, EncodeFormat, EncodeParams};
use std::f64::consts::PI;
use std::io;
use std::path::Path;

/// Frequency of the test tone.
pub const TONE_HZ: f32 = 1000.0;
/// Peak level of the test tone.
pub const TONE_AMP: f32 = 0.5;
/// Start of the marker (a Hann-windowed 2 → 8 kHz chirp added to the tone).
pub const MARKER_AT_SECS: f64 = 0.25;
/// Length of the marker.
pub const MARKER_SECS: f64 = 0.010;
const MARKER_AMP: f64 = 0.3;

/// The marker alone at frame `i`.
fn marker(i: usize, rate: u32) -> f64 {
    let k = i as f64 / f64::from(rate) - MARKER_AT_SECS;
    if !(0.0..MARKER_SECS).contains(&k) {
        return 0.0;
    }
    let (f0, f1) = (2000.0, 8000.0);
    let phase = 2.0 * PI * (f0 * k + (f1 - f0) * k * k / (2.0 * MARKER_SECS));
    let window = 0.5 - 0.5 * (2.0 * PI * k / MARKER_SECS).cos();
    MARKER_AMP * window * phase.sin()
}

/// The test signal: the 1 kHz tone at 0.5 plus the marker at 0.25 s, the same on every
/// channel, interleaved.
pub fn test_signal(rate: u32, channels: u16, frames: usize) -> Vec<f32> {
    let ch = usize::from(channels.max(1));
    let mut out = Vec::with_capacity(frames * ch);
    for i in 0..frames {
        let t = i as f64 / f64::from(rate);
        let tone = f64::from(TONE_AMP) * (2.0 * PI * f64::from(TONE_HZ) * t).sin();
        let v = (tone + marker(i, rate)) as f32;
        out.extend(std::iter::repeat_n(v, ch));
    }
    out
}

/// Offset in frames of the marker in `decoded` (interleaved; channel 0 is used) against
/// the test signal: positive when the decoded audio is late. Searched within ±`range`
/// frames; `None` when the audio is too short to hold the marker.
pub fn marker_offset(decoded: &[f32], channels: usize, rate: u32, range: i64) -> Option<i64> {
    let start = (MARKER_AT_SECS * f64::from(rate)) as i64;
    let len = (MARKER_SECS * f64::from(rate)).ceil() as usize;
    let reference: Vec<f64> = (0..len).map(|i| marker(start as usize + i, rate)).collect();
    let got: Vec<f32> = decoded.iter().step_by(channels.max(1)).copied().collect();
    let mut best: Option<(i64, f64)> = None;
    for lag in -range..=range {
        let at = start + lag;
        let Some(window) = usize::try_from(at)
            .ok()
            .and_then(|at| got.get(at..at + len))
        else {
            continue;
        };
        let dot: f64 = reference
            .iter()
            .zip(window)
            .map(|(a, &b)| a * f64::from(b))
            .sum();
        if best.is_none_or(|(_, d)| dot > d) {
            best = Some((lag, dot));
        }
    }
    best.map(|(lag, _)| lag)
}

/// Formats written through Media Foundation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoded {
    Flac,
    Alac,
    Aac,
    HeAac,
    Mp3,
    Wma,
}

impl Encoded {
    pub const ALL: [Encoded; 6] = [
        Encoded::Flac,
        Encoded::Alac,
        Encoded::Aac,
        Encoded::HeAac,
        Encoded::Mp3,
        Encoded::Wma,
    ];

    /// File name `cargo xtask gen-fixtures` uses.
    pub fn file_name(self) -> &'static str {
        match self {
            Encoded::Flac => "tone.flac",
            Encoded::Alac => "tone-alac.m4a",
            Encoded::Aac => "tone-aac.m4a",
            Encoded::HeAac => "tone-he-aac.m4a",
            Encoded::Mp3 => "tone.mp3",
            Encoded::Wma => "tone.wma",
        }
    }

    pub fn is_lossless(self) -> bool {
        matches!(self, Encoded::Flac | Encoded::Alac)
    }

    /// Encoder and bit rate (kbps; 0 = lossless).
    fn encoder(self) -> (EncodeFormat, u32) {
        match self {
            Encoded::Flac => (EncodeFormat::Flac, 0),
            Encoded::Alac => (EncodeFormat::Alac, 0),
            Encoded::Aac => (EncodeFormat::Aac, 128),
            Encoded::HeAac => (EncodeFormat::HeAac, 64),
            Encoded::Mp3 => (EncodeFormat::Mp3, 128),
            Encoded::Wma => (EncodeFormat::Wma, 128),
        }
    }
}

/// Integer PCM bytes (little endian) of `samples`, rounded like [`quantize`].
fn to_pcm(samples: &[f32], pcm: Pcm) -> Vec<u8> {
    let (scale, width) = match pcm {
        Pcm::I24 => (8_388_608.0f32, 3),
        _ => (32_768.0, 2),
    };
    let mut out = Vec::with_capacity(samples.len() * width);
    for &s in samples {
        let v = (quantize(s, pcm) * scale) as i32;
        out.extend_from_slice(&v.to_le_bytes()[..width]);
    }
    out
}

/// Encodes `samples` (interleaved, every value in −1..1) to `path`. `pcm` is the depth
/// of a lossless file (`I16` or `I24`); the lossy encoders take 16-bit input. The error
/// says which encoder failed and why.
pub fn write_encoded(
    path: &Path,
    format: Encoded,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
) -> Result<(), String> {
    let pcm = if format.is_lossless() && pcm == Pcm::I24 {
        Pcm::I24
    } else {
        Pcm::I16
    };
    let (mf, kbps) = format.encoder();
    let params = EncodeParams {
        format: mf,
        rate,
        channels,
        bits: if pcm == Pcm::I24 { 24 } else { 16 },
        kbps,
    };
    encode(path, &params, &to_pcm(samples, pcm))
        .map_err(|e| format!("{format:?} encoder unavailable ({e})"))
}

/// The DSD test tone (1 kHz, 0.5, no marker) for `secs` at `dsd_rate`, per channel.
pub fn dsd_tone(dsd_rate: u32, channels: u16, secs: f32) -> Vec<Vec<f32>> {
    vec![sine(TONE_HZ, dsd_rate, secs, TONE_AMP, 1); usize::from(channels)]
}

/// Writes a DSF file of the DSD test tone with an optional raw ID3v2 tag.
pub fn write_dsf_tone(
    path: &Path,
    dsd_rate: u32,
    channels: u16,
    secs: f32,
    id3: Option<&[u8]>,
) -> io::Result<()> {
    let tone = dsd_tone(dsd_rate, channels, secs);
    std::fs::write(path, write_dsf_with_id3(&tone, dsd_rate, id3))
}

/// Writes a DSDIFF file of the DSD test tone with optional `DIIN` artist / title.
pub fn write_dff_tone(
    path: &Path,
    dsd_rate: u32,
    channels: u16,
    secs: f32,
    text: DffInfoText<'_>,
) -> io::Result<()> {
    let tone = dsd_tone(dsd_rate, channels, secs);
    std::fs::write(path, write_dff(&tone, dsd_rate, text, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_and_marker_offset() {
        let s = test_signal(44_100, 2, 22_050);
        assert_eq!(s.len(), 44_100);
        assert_eq!(s[0], s[1]);
        assert_eq!(marker_offset(&s, 2, 44_100, 500), Some(0));
        // Delayed by 37 frames, and early by 12.
        let late: Vec<f32> = [vec![0.0; 74], s.clone()].concat();
        assert_eq!(marker_offset(&late, 2, 44_100, 500), Some(37));
        assert_eq!(marker_offset(&s[24..], 2, 44_100, 500), Some(-12));
        assert_eq!(marker_offset(&s[..1000], 2, 44_100, 10), None);
    }

    #[test]
    fn pcm_bytes_round_like_quantize() {
        assert_eq!(
            to_pcm(&[0.5, -1.0, 1.0], Pcm::I16),
            [0, 0x40, 0, 0x80, 0xFF, 0x7F]
        );
        assert_eq!(to_pcm(&[0.5], Pcm::I24), [0, 0, 0x40]);
        assert_eq!(Encoded::ALL.len(), 6);
        assert!(Encoded::Alac.is_lossless() && !Encoded::Mp3.is_lossless());
    }
}
