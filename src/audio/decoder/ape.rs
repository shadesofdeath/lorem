//! Monkey's Audio / APE (README §9) through the Monkey's Audio SDK (`sys::ape`).
//!
//! * 8/16/24/32-bit integer and 32-bit float files, all compression levels and the
//!   file versions the SDK reads (before 3.99 through its legacy decoder).
//! * Seeking is sample exact (the SDK decodes from the frame start to the block).
//! * A damaged frame comes out as silence and playback goes on; a stream that yields
//!   nothing but errors fails.

use super::{DecodeError, Decoder, Spec};
use crate::sys::ape;
use std::fs::File;
use std::path::Path;

/// Blocks (frames) decoded per call into the scratch buffer.
const CHUNK: usize = 4096;

pub struct ApeDecoder {
    dec: ape::Decoder,
    spec: Spec,
    total: u64,
    bytes: usize,
    float: bool,
    buf: Vec<u8>,
    delivered: u64,
    eof: bool,
}

/// Opens an APE file.
pub fn open(path: &Path) -> Result<Box<dyn Decoder>, DecodeError> {
    Ok(Box::new(ApeDecoder::open(path)?))
}

impl ApeDecoder {
    pub fn open(path: &Path) -> Result<ApeDecoder, DecodeError> {
        let file = File::open(path).map_err(|e| DecodeError::from_io(&e))?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let dec = ape::Decoder::open(file).map_err(|e| DecodeError::new(e.reason()))?;
        let info = dec.info().clone();
        let bitrate_kbps = if info.bitrate_kbps > 0 {
            info.bitrate_kbps
        } else if info.total_blocks > 0 {
            let secs = info.total_blocks as f64 / f64::from(info.rate);
            (size as f64 * 8.0 / secs / 1000.0).round() as u32
        } else {
            0
        };
        let spec = Spec {
            rate: info.rate,
            channels: info.channels,
            mask: 0,
            bits: info.bits,
            codec: "APE".into(),
            bitrate_kbps,
            lossless: true,
        };
        Ok(ApeDecoder {
            dec,
            spec,
            total: info.total_blocks,
            bytes: usize::from(info.bits / 8),
            float: info.float,
            buf: vec![0; CHUNK * info.block_align],
            delivered: 0,
            eof: false,
        })
    }
}

/// Converts little-endian PCM as the SDK delivers it (8-bit unsigned, 16/24/32-bit
/// signed, 32-bit float) to `f32`.
fn convert(src: &[u8], bytes: usize, float: bool, out: &mut [f32]) {
    match (bytes, float) {
        (4, true) => {
            for (o, b) in out.iter_mut().zip(src.chunks_exact(4)) {
                *o = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
        }
        (1, _) => {
            for (o, &b) in out.iter_mut().zip(src) {
                *o = (f32::from(b) - 128.0) / 128.0;
            }
        }
        (2, _) => {
            for (o, b) in out.iter_mut().zip(src.chunks_exact(2)) {
                *o = f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0;
            }
        }
        (3, _) => {
            for (o, b) in out.iter_mut().zip(src.chunks_exact(3)) {
                let v = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
                *o = v as f32 / 8_388_608.0;
            }
        }
        _ => {
            for (o, b) in out.iter_mut().zip(src.chunks_exact(4)) {
                *o = i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0;
            }
        }
    }
}

impl Decoder for ApeDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        Some(self.total)
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let target = ms.saturating_mul(u64::from(self.spec.rate)) / 1000;
        if target >= self.total {
            self.eof = true;
            self.delivered = self.total;
            return Ok(self.total);
        }
        self.dec
            .seek(target)
            .map_err(|_| DecodeError::new("cannot seek"))?;
        self.eof = false;
        self.delivered = target;
        Ok(target)
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        if self.eof {
            return Ok(0);
        }
        let ch = usize::from(self.spec.channels);
        let left = usize::try_from(self.total.saturating_sub(self.delivered)).unwrap_or(usize::MAX);
        let blocks = (out.len() / ch).min(CHUNK).min(left);
        if blocks == 0 {
            self.eof = left == 0;
            return Ok(0);
        }
        let align = ch * self.bytes;
        let (n, err) = self.dec.read(&mut self.buf[..blocks * align]);
        if n == 0 {
            self.eof = true;
            return match err {
                Some(e) => Err(DecodeError::new(e.reason())),
                None => Ok(0),
            };
        }
        convert(
            &self.buf[..n * align],
            self.bytes,
            self.float,
            &mut out[..n * ch],
        );
        self.delivered += n as u64;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_conversion() {
        let mut out = [0.0f32; 2];
        convert(&[0, 255], 1, false, &mut out);
        assert_eq!(out, [-1.0, 127.0 / 128.0]);
        convert(&[0x00, 0x80, 0xFF, 0x7F], 2, false, &mut out);
        assert_eq!(out, [-1.0, 32_767.0 / 32_768.0]);
        convert(&[0x00, 0x00, 0x80, 0x01, 0x00, 0x00], 3, false, &mut out);
        assert_eq!(out, [-1.0, 1.0 / 8_388_608.0]);
        convert(&[0, 0, 0, 0x80, 0, 0, 0, 0x40], 4, false, &mut out);
        assert_eq!(out, [-1.0, 0.5]);
        let mut f = 0.25f32.to_le_bytes().to_vec();
        f.extend_from_slice(&(-0.75f32).to_le_bytes());
        convert(&f, 4, true, &mut out);
        assert_eq!(out, [0.25, -0.75]);
    }
}
