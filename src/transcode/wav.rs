//! WAV writer: PCM 16/24/32-bit and 32-bit float, `WAVE_FORMAT_EXTENSIBLE` where needed.
//!
//! * Mono and stereo 16-bit PCM get a plain `WAVE_FORMAT_PCM` header; everything else
//!   (more channels, 24/32-bit, float) `WAVE_FORMAT_EXTENSIBLE` with the stream's speaker
//!   mask (the default layout for the channel count when the mask does not fit).
//! * Float output carries a `fact` chunk (frame count), as required for non-PCM data.
//! * The data streams to disk; [`Encoder::finish`] fixes up the RIFF, `fact` and `data`
//!   sizes (and adds the pad byte after an odd-sized `data` chunk). RIFF sizes are 32-bit:
//!   writing past 4 GiB fails with [`TranscodeError::Unsupported`].

use super::quantize::Quantizer;
use super::{Encoder, PcmSpec, TranscodeError};
use crate::audio::dsp::channels::default_mask;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_PCM` / `_IEEE_FLOAT`: the format tag followed by the common GUID
/// tail `-0000-0010-8000-00AA00389B71`.
const GUID_TAIL: [u8; 14] = [
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
const SUBTYPE_PCM: u16 = 1;
const SUBTYPE_FLOAT: u16 = 3;

/// Sample format of a written file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavFormat {
    Pcm16,
    Pcm24,
    Pcm32,
    Float32,
}

impl WavFormat {
    /// Bits per stored sample.
    pub fn bits(self) -> u16 {
        match self {
            WavFormat::Pcm16 => 16,
            WavFormat::Pcm24 => 24,
            WavFormat::Pcm32 | WavFormat::Float32 => 32,
        }
    }

    fn bytes(self) -> usize {
        usize::from(self.bits() / 8)
    }
}

/// Streaming RIFF/WAVE writer.
pub struct WavWriter {
    out: BufWriter<File>,
    channels: usize,
    format: WavFormat,
    quantizer: Quantizer,
    /// Converted bytes of the current `write` call.
    buf: Vec<u8>,
    data_bytes: u64,
    /// Largest `data` size that keeps every RIFF size within 32 bits (whole frames).
    limit: u64,
    /// File offsets of the `fact` frame count and of the `data` chunk header.
    fact_pos: Option<u64>,
    data_pos: u64,
    block_align: u64,
}

impl WavWriter {
    /// Creates `path` and writes the header. `dither` adds TPDF dither when quantizing to
    /// 16/24/32-bit integers (float output ignores it). Any rate from 1 Hz and channel
    /// count from 1 is accepted as long as the header fields fit their 16/32 bits.
    pub fn create(
        path: &Path,
        spec: PcmSpec,
        format: WavFormat,
        dither: bool,
    ) -> Result<WavWriter, TranscodeError> {
        let channels = usize::from(spec.channels);
        let block_align = channels * format.bytes();
        if channels == 0 || spec.rate == 0 {
            return Err(TranscodeError::Unsupported(format!(
                "WAV needs at least one channel and a sample rate ({} Hz, {channels} channels)",
                spec.rate
            )));
        }
        let block = u16::try_from(block_align).map_err(|_| {
            TranscodeError::Unsupported(format!("WAV cannot hold {channels} channels"))
        })?;
        let byte_rate = spec.rate.checked_mul(u32::from(block)).ok_or_else(|| {
            TranscodeError::Unsupported(format!("WAV cannot hold {} Hz", spec.rate))
        })?;
        let header = header(spec, format, block, byte_rate);
        let mut out = BufWriter::with_capacity(1 << 16, File::create(path)?);
        out.write_all(&header.bytes)?;
        // RIFF size = everything after the size field: the header minus 8, the data and a
        // possible pad byte.
        let overhead = header.bytes.len() as u64 - 8;
        let room = u64::from(u32::MAX) - overhead - 1;
        let limit = room / block_align as u64 * block_align as u64;
        Ok(WavWriter {
            out,
            channels,
            format,
            quantizer: Quantizer::new(format.bits(), dither),
            buf: Vec::new(),
            data_bytes: 0,
            limit,
            fact_pos: header.fact_pos,
            data_pos: header.data_pos,
            block_align: block_align as u64,
        })
    }
}

/// A file header and the offsets that [`Encoder::finish`] fills in.
struct Header {
    bytes: Vec<u8>,
    fact_pos: Option<u64>,
    data_pos: u64,
}

fn header(spec: PcmSpec, format: WavFormat, block: u16, byte_rate: u32) -> Header {
    let channels = usize::from(spec.channels);
    let float = format == WavFormat::Float32;
    let extensible = channels > 2 || format != WavFormat::Pcm16;
    let mut h = Vec::with_capacity(80);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(b"WAVE");
    h.extend_from_slice(b"fmt ");
    h.extend_from_slice(&(if extensible { 40u32 } else { 16 }).to_le_bytes());
    let tag = if extensible {
        WAVE_FORMAT_EXTENSIBLE
    } else {
        WAVE_FORMAT_PCM
    };
    h.extend_from_slice(&tag.to_le_bytes());
    h.extend_from_slice(&spec.channels.to_le_bytes());
    h.extend_from_slice(&spec.rate.to_le_bytes());
    h.extend_from_slice(&byte_rate.to_le_bytes());
    h.extend_from_slice(&block.to_le_bytes());
    h.extend_from_slice(&format.bits().to_le_bytes());
    if extensible {
        let mask = if spec.mask.count_ones() as usize == channels {
            spec.mask
        } else {
            default_mask(channels)
        };
        h.extend_from_slice(&22u16.to_le_bytes());
        h.extend_from_slice(&format.bits().to_le_bytes()); // valid bits per sample
        h.extend_from_slice(&mask.to_le_bytes());
        let subtype = if float { SUBTYPE_FLOAT } else { SUBTYPE_PCM };
        h.extend_from_slice(&subtype.to_le_bytes());
        h.extend_from_slice(&GUID_TAIL);
    }
    let fact_pos = float.then(|| {
        let pos = h.len() as u64;
        h.extend_from_slice(b"fact");
        h.extend_from_slice(&4u32.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        pos
    });
    let data_pos = h.len() as u64;
    h.extend_from_slice(b"data");
    h.extend_from_slice(&0u32.to_le_bytes());
    Header {
        bytes: h,
        fact_pos,
        data_pos,
    }
}

impl Encoder for WavWriter {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError> {
        if !interleaved.len().is_multiple_of(self.channels) {
            return Err(TranscodeError::Encoder(format!(
                "{} samples are not whole {}-channel frames",
                interleaved.len(),
                self.channels
            )));
        }
        let bytes = (interleaved.len() * self.format.bytes()) as u64;
        if self.data_bytes + bytes > self.limit {
            return Err(TranscodeError::Unsupported(
                "WAV files cannot be larger than 4 GiB".into(),
            ));
        }
        self.buf.clear();
        match self.format {
            WavFormat::Pcm16 => {
                for &x in interleaved {
                    let v = self.quantizer.quantize(x) as i16;
                    self.buf.extend_from_slice(&v.to_le_bytes());
                }
            }
            WavFormat::Pcm24 => {
                for &x in interleaved {
                    let v = self.quantizer.quantize(x).to_le_bytes();
                    self.buf.extend_from_slice(&v[..3]);
                }
            }
            WavFormat::Pcm32 => {
                for &x in interleaved {
                    let v = self.quantizer.quantize(x);
                    self.buf.extend_from_slice(&v.to_le_bytes());
                }
            }
            WavFormat::Float32 => {
                for &x in interleaved {
                    let v = if x.is_nan() { 0.0f32 } else { x };
                    self.buf.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        self.out.write_all(&self.buf)?;
        self.data_bytes += bytes;
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<(), TranscodeError> {
        let mut out = self.out;
        let pad = self.data_bytes & 1;
        if pad == 1 {
            out.write_all(&[0])?;
        }
        let mut file = out.into_inner().map_err(|e| e.into_error())?;
        let riff = self.data_pos + 8 + self.data_bytes + pad - 8;
        let as_u32 = |v: u64| {
            u32::try_from(v).map_err(|_| {
                TranscodeError::Unsupported("WAV files cannot be larger than 4 GiB".into())
            })
        };
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&as_u32(riff)?.to_le_bytes())?;
        if let Some(pos) = self.fact_pos {
            file.seek(SeekFrom::Start(pos + 8))?;
            file.write_all(&as_u32(self.data_bytes / self.block_align)?.to_le_bytes())?;
        }
        file.seek(SeekFrom::Start(self.data_pos + 4))?;
        file.write_all(&as_u32(self.data_bytes)?.to_le_bytes())?;
        file.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::decoder;
    use std::path::PathBuf;

    /// A temporary folder removed again when the test ends.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Temp {
            let d = std::env::temp_dir()
                .join(format!("lorem-transcode-wav-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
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

    fn u16_at(b: &[u8], i: usize) -> u16 {
        u16::from_le_bytes([b[i], b[i + 1]])
    }

    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
    }

    #[test]
    fn headers_follow_the_format() {
        let t = Temp::new("headers");
        // (channels, format, mask) → (tag, fmt size, fact, mask written)
        let cases = [
            (2, WavFormat::Pcm16, 0, WAVE_FORMAT_PCM, 16, false, 0),
            (1, WavFormat::Pcm16, 0, WAVE_FORMAT_PCM, 16, false, 0),
            (
                1,
                WavFormat::Pcm24,
                0,
                WAVE_FORMAT_EXTENSIBLE,
                40,
                false,
                0x4,
            ),
            (
                2,
                WavFormat::Float32,
                0,
                WAVE_FORMAT_EXTENSIBLE,
                40,
                true,
                0x3,
            ),
            (
                6,
                WavFormat::Pcm16,
                0,
                WAVE_FORMAT_EXTENSIBLE,
                40,
                false,
                0x3F,
            ),
            (
                6,
                WavFormat::Pcm32,
                0x60F,
                WAVE_FORMAT_EXTENSIBLE,
                40,
                false,
                0x60F,
            ),
            // A mask that does not match the channel count falls back to the default.
            (
                4,
                WavFormat::Pcm24,
                0x7,
                WAVE_FORMAT_EXTENSIBLE,
                40,
                false,
                0x33,
            ),
        ];
        for (i, (ch, format, mask, tag, fmt_len, fact, mask_out)) in cases.into_iter().enumerate() {
            let p = t.path(&format!("{i}.wav"));
            let s = PcmSpec {
                rate: 44_100,
                channels: ch,
                mask,
            };
            let mut w: Box<dyn Encoder> =
                Box::new(WavWriter::create(&p, s, format, false).unwrap());
            w.write(&vec![0.25; usize::from(ch) * 3]).unwrap();
            w.finish().unwrap();
            let b = std::fs::read(&p).unwrap();
            assert_eq!(&b[..4], b"RIFF");
            assert_eq!(u32_at(&b, 4) as usize, b.len() - 8, "case {i}: RIFF size");
            assert_eq!(&b[8..16], b"WAVEfmt ");
            assert_eq!(u32_at(&b, 16), fmt_len, "case {i}");
            assert_eq!(u16_at(&b, 20), tag, "case {i}");
            assert_eq!(u16_at(&b, 22), ch);
            assert_eq!(u32_at(&b, 24), 44_100);
            let block = u32::from(ch) * u32::from(format.bits() / 8);
            assert_eq!(u32_at(&b, 28), 44_100 * block);
            assert_eq!(u32::from(u16_at(&b, 32)), block);
            assert_eq!(u16_at(&b, 34), format.bits());
            let mut pos = 20 + fmt_len as usize;
            if fmt_len == 40 {
                assert_eq!(u16_at(&b, 36), 22);
                assert_eq!(u16_at(&b, 38), format.bits());
                assert_eq!(u32_at(&b, 40), mask_out, "case {i}: mask");
                let sub = if format == WavFormat::Float32 { 3 } else { 1 };
                assert_eq!(u16_at(&b, 44), sub);
                assert_eq!(&b[46..60], &GUID_TAIL);
            }
            if fact {
                assert_eq!(&b[pos..pos + 8], b"fact\x04\0\0\0");
                assert_eq!(u32_at(&b, pos + 8), 3, "fact frame count");
                pos += 12;
            }
            assert_eq!(&b[pos..pos + 4], b"data");
            let data = u32_at(&b, pos + 4) as usize;
            assert_eq!(data, 3 * block as usize);
            // Odd data sizes are padded to an even chunk length.
            assert_eq!(b.len(), pos + 8 + data + (data & 1), "case {i}: file size");
        }
    }

    #[test]
    fn integer_formats_decode_bit_exactly() {
        let t = Temp::new("exact");
        let frames = 5_001;
        for (format, bits) in [
            (WavFormat::Pcm16, 16u16),
            (WavFormat::Pcm24, 24),
            (WavFormat::Pcm32, 32),
        ] {
            for ch in [1u16, 2, 3] {
                let p = t.path(&format!("{bits}-{ch}.wav"));
                // Input already on the target grid (an integer source of that depth),
                // including both extremes.
                let mut src = Quantizer::new(bits.min(24), false);
                let scale = f64::from(1u32 << (bits.min(24) - 1));
                let input: Vec<f32> = (0..frames * usize::from(ch))
                    .map(|i| {
                        let x = match i % 7 {
                            0 => 1.0,
                            1 => -1.0,
                            _ => ((i as f64 * 0.01).sin() * 0.9) as f32,
                        };
                        (f64::from(src.quantize(x)) / scale) as f32
                    })
                    .collect();
                let mut w = WavWriter::create(&p, spec(48_000, ch), format, false).unwrap();
                for chunk in input.chunks(999 * usize::from(ch)) {
                    w.write(chunk).unwrap();
                }
                Box::new(w).finish().unwrap();
                let mut d = decoder::open(&p).unwrap();
                assert_eq!(d.spec().rate, 48_000);
                assert_eq!(d.spec().channels, ch);
                assert_eq!(d.frames(), Some(frames as u64));
                let mut out = Vec::new();
                let mut buf = vec![0.0f32; 4096 * usize::from(ch)];
                loop {
                    let n = d.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    out.extend_from_slice(&buf[..n * usize::from(ch)]);
                }
                assert_eq!(out.len(), input.len(), "{bits}-bit {ch} ch");
                let mut q = Quantizer::new(bits, false);
                let full = if bits == 32 { 2_147_483_648.0 } else { scale };
                for (i, (a, b)) in input.iter().zip(&out).enumerate() {
                    let want = (f64::from(q.quantize(*a)) / full) as f32;
                    assert_eq!(*b, want, "{bits}-bit {ch} ch sample {i}");
                    if bits < 32 {
                        assert_eq!(*a, *b);
                    }
                }
            }
        }
    }

    #[test]
    fn float_round_trips_and_nan_becomes_silence() {
        let t = Temp::new("float");
        let p = t.path("f.wav");
        let mut input = crate::audio::dsp::analysis::white_noise(2 * 777, 0.9, 5);
        input[10] = f32::NAN;
        input[11] = 1.5; // floats keep overs
        let mut w = WavWriter::create(&p, spec(96_000, 2), WavFormat::Float32, true).unwrap();
        w.write(&input).unwrap();
        Box::new(w).finish().unwrap();
        let mut d = decoder::open(&p).unwrap();
        assert_eq!(d.frames(), Some(777));
        let mut out = vec![0.0f32; input.len() + 16];
        let mut n = 0;
        loop {
            let k = d.read(&mut out[n..]).unwrap();
            if k == 0 {
                break;
            }
            n += k * 2;
        }
        assert_eq!(n, input.len());
        input[10] = 0.0;
        assert_eq!(&out[..n], &input[..]);
    }

    #[test]
    fn dither_changes_low_bits_only() {
        let t = Temp::new("dither");
        let p = t.path("d.wav");
        let input = crate::audio::dsp::analysis::sine(440.0, 44_100, 0.1, 0.5, 2);
        let mut w = WavWriter::create(&p, spec(44_100, 2), WavFormat::Pcm16, true).unwrap();
        w.write(&input).unwrap();
        Box::new(w).finish().unwrap();
        let b = std::fs::read(&p).unwrap();
        let mut plain = Quantizer::new(16, false);
        let mut differ = 0;
        for (i, x) in input.iter().enumerate() {
            let v = i16::from_le_bytes([b[44 + 2 * i], b[45 + 2 * i]]);
            let d = i32::from(v) - plain.quantize(*x);
            assert!(d.abs() <= 1);
            differ += usize::from(d != 0);
        }
        assert!(differ > input.len() / 10, "dither active: {differ}");
    }

    #[test]
    fn rejects_bad_specs_partial_frames_and_oversized_data() {
        let t = Temp::new("limits");
        let p = t.path("x.wav");
        for s in [spec(0, 2), spec(44_100, 0)] {
            assert!(matches!(
                WavWriter::create(&p, s, WavFormat::Pcm16, false),
                Err(TranscodeError::Unsupported(_))
            ));
        }
        assert!(matches!(
            WavWriter::create(&p, spec(44_100, 20_000), WavFormat::Pcm32, false),
            Err(TranscodeError::Unsupported(_))
        ));
        assert!(matches!(
            WavWriter::create(&p, spec(u32::MAX, 2), WavFormat::Pcm16, false),
            Err(TranscodeError::Unsupported(_))
        ));
        let mut w = WavWriter::create(&p, spec(44_100, 2), WavFormat::Pcm16, false).unwrap();
        assert!(matches!(
            w.write(&[0.0; 3]),
            Err(TranscodeError::Encoder(_))
        ));
        // The real limit is just under 4 GiB; the same check with a small one.
        assert_eq!(w.limit, (u64::from(u32::MAX) - 36 - 1) / 4 * 4);
        w.limit = 40;
        w.write(&[0.1; 20]).unwrap();
        assert!(matches!(
            w.write(&[0.1; 2]),
            Err(TranscodeError::Unsupported(_))
        ));
        Box::new(w).finish().unwrap();
        let mut d = decoder::open(&p).unwrap();
        assert_eq!(d.frames(), Some(10));
        let mut buf = vec![0.0f32; 64];
        assert_eq!(d.read(&mut buf).unwrap(), 10);
    }
}
