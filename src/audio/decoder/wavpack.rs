//! WavPack (README §9) through libwavpack (`sys::wavpack`).
//!
//! * Lossless, hybrid and float streams; a hybrid file's `.wvc` correction file next to
//!   it is used when present (then the result is lossless again).
//! * Integer samples are scaled by their container width (8–32 bits), floats pass
//!   through; DSD streams come out as PCM decimated by libwavpack.
//! * Seeking is sample exact (libwavpack seeks to the sample).
//! * Blocks that fail their checksum come out as silence; playback goes on.

use super::{DecodeError, Decoder, Spec};
use crate::sys::wavpack::{Info, Reader};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Samples per channel unpacked per call into the scratch buffer.
const CHUNK: usize = 4096;

pub struct WavPackDecoder {
    reader: Reader,
    info: Info,
    spec: Spec,
    /// 1 / full scale of the integer samples; 0 for float streams.
    scale: f32,
    buf: Vec<i32>,
    delivered: u64,
    eof: bool,
    /// A failed seek leaves libwavpack's state undefined: no more reads.
    broken: bool,
}

/// Opens a WavPack file (and its `.wvc` correction file, when there is one).
pub fn open(path: &Path) -> Result<Box<dyn Decoder>, DecodeError> {
    Ok(Box::new(WavPackDecoder::open(path)?))
}

/// The correction file of `path`: same name, extension `.wvc`.
pub fn correction_path(path: &Path) -> PathBuf {
    path.with_extension("wvc")
}

/// Whether the file holds a `wvpk` block header in its first 64 KiB.
fn has_block_header(path: &Path) -> bool {
    let mut head = vec![0u8; 64 * 1024];
    let n = File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    head[..n].windows(4).any(|w| w == b"wvpk")
}

fn open_error(path: &Path, msg: &str) -> DecodeError {
    if msg.contains("memory") {
        DecodeError::new("out of memory")
    } else if msg.contains("not compatible") || msg.contains("DSD") || msg.contains("legacy") {
        DecodeError::new("unsupported format")
    } else if has_block_header(path) {
        DecodeError::new("corrupt data")
    } else {
        DecodeError::new("unsupported format")
    }
}

impl WavPackDecoder {
    pub fn open(path: &Path) -> Result<WavPackDecoder, DecodeError> {
        let wv = File::open(path).map_err(|e| DecodeError::from_io(&e))?;
        let wvc = File::open(correction_path(path)).ok();
        let reader = Reader::open(wv, wvc).map_err(|m| open_error(path, &m))?;
        let info = reader.info();
        let ch = usize::from(info.channels);
        if info.rate == 0 || ch == 0 || !(1..=4).contains(&info.bytes_per_sample) {
            return Err(DecodeError::new("corrupt data"));
        }
        let scale = if info.float() {
            0.0
        } else {
            1.0 / (1u64 << (8 * u32::from(info.bytes_per_sample) - 1)) as f32
        };
        // Like the other decoders: a bit depth only for lossless streams.
        let bits = if !info.lossless() {
            0
        } else if info.float() {
            32
        } else if info.dsd {
            24
        } else {
            info.bits
        };
        let spec = Spec {
            rate: info.rate,
            channels: info.channels,
            mask: info.channel_mask,
            bits,
            codec: "WavPack".into(),
            bitrate_kbps: (info.bitrate / 1000.0).round().max(0.0) as u32,
            lossless: info.lossless(),
        };
        Ok(WavPackDecoder {
            reader,
            spec,
            scale,
            buf: vec![0; CHUNK * ch],
            info,
            delivered: 0,
            eof: false,
            broken: false,
        })
    }
}

impl Decoder for WavPackDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        self.info.samples
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        if self.broken {
            return Err(DecodeError::new("cannot seek"));
        }
        let target = ms.saturating_mul(u64::from(self.spec.rate)) / 1000;
        if let Some(total) = self.info.samples {
            if target >= total {
                self.eof = true;
                self.delivered = total;
                return Ok(total);
            }
        }
        if !self.reader.seek(target) {
            self.broken = true;
            return Err(DecodeError::new("cannot seek"));
        }
        self.eof = false;
        self.delivered = target;
        Ok(target)
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        if self.eof || self.broken {
            return Ok(0);
        }
        let ch = usize::from(self.spec.channels);
        let mut frames = (out.len() / ch).min(CHUNK);
        if let Some(total) = self.info.samples {
            frames = frames
                .min(usize::try_from(total.saturating_sub(self.delivered)).unwrap_or(usize::MAX));
        }
        if frames == 0 {
            self.eof = self.info.samples.is_some_and(|t| self.delivered >= t);
            return Ok(0);
        }
        let n = self.reader.unpack(&mut self.buf[..frames * ch]);
        if n == 0 {
            self.eof = true;
            return Ok(0);
        }
        let samples = &self.buf[..n * ch];
        if self.scale == 0.0 {
            for (o, &s) in out.iter_mut().zip(samples) {
                *o = f32::from_bits(s as u32);
            }
        } else {
            for (o, &s) in out.iter_mut().zip(samples) {
                *o = s as f32 * self.scale;
            }
        }
        self.delivered += n as u64;
        Ok(n)
    }
}
