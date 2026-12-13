//! Media Foundation decoder (README §9): HE-AAC (SBR / PS) and every file Symphonia
//! cannot probe or decode (WMA, AC-3, …), decoded by the `IMFSourceReader` to `f32`.
//!
//! * Timeline: block timestamps (100 ns) are converted to frames relative to the first
//!   block; priming a source stamps before zero is dropped.
//! * Seeking: Media Foundation lands at or before the target (some sources at the very
//!   start). Decoding starts [`SEEK_PREROLL_MS`] early so overlapping codecs settle,
//!   whole blocks before the target are discarded and the block holding it is trimmed,
//!   so the position is exact wherever the source's timestamps are (MP4, ASF, FLAC).
//! * The output format is fixed at open: the first block is decoded there, so decoders
//!   that switch rate after the first frame (implicit SBR) are settled before `spec`.

use super::{aac, DecodeError, Decoder, Spec};
use crate::audio::dsp::channels::default_mask;
use crate::sys::mf::{MfCodec, NativeFormat, PcmFormat, SourceReader, HNS_PER_SEC};
use crate::sys::SysError;
use std::path::Path;

/// Decoding restarts this long before a seek target.
pub const SEEK_PREROLL_MS: u64 = 100;

/// Frames (rounded to nearest) of a signed 100 ns time.
fn hns_to_frames(hns: i64, rate: u32) -> i64 {
    let num = i128::from(hns) * i128::from(rate) + i128::from(HNS_PER_SEC / 2);
    i64::try_from(num.div_euclid(i128::from(HNS_PER_SEC))).unwrap_or(i64::MAX)
}

/// 100 ns time of a frame position (never negative).
fn frames_to_hns(frames: i64, rate: u32) -> u64 {
    let v = i128::from(frames.max(0)) * i128::from(HNS_PER_SEC) / i128::from(rate.max(1));
    u64::try_from(v).unwrap_or(u64::MAX)
}

/// Display name and losslessness of what the source holds.
fn codec_name(native: &NativeFormat, out_rate: u32) -> (String, bool) {
    let (name, lossless) = match native.codec {
        MfCodec::Aac => (aac_name(native, out_rate), false),
        MfCodec::Mp3 => ("MP3", false),
        MfCodec::Mpeg => ("MP2", false),
        MfCodec::Wma => ("WMA", false),
        MfCodec::WmaPro => ("WMA Pro", false),
        MfCodec::WmaLossless => ("WMA Lossless", true),
        MfCodec::WmaVoice => ("WMA Voice", false),
        MfCodec::Alac => ("ALAC", true),
        MfCodec::Flac => ("FLAC", true),
        MfCodec::Pcm => ("PCM", true),
        MfCodec::Ac3 => ("AC3", false),
        MfCodec::Eac3 => ("E-AC3", false),
        MfCodec::Dts => ("DTS", false),
        MfCodec::Opus => ("Opus", false),
        MfCodec::Vorbis => ("Vorbis", false),
        MfCodec::AmrNb => ("AMR-NB", false),
        MfCodec::AmrWb => ("AMR-WB", false),
        MfCodec::Other => ("Unknown", false),
    };
    (name.to_string(), lossless)
}

/// `AAC`, `HE-AAC` or `HE-AACv2`: from the AudioSpecificConfig after the 12-byte
/// `HEAACWAVEINFO` tail of the user data, else from the profile level, else from the
/// decoder doubling the stated rate (implicit SBR).
fn aac_name(native: &NativeFormat, out_rate: u32) -> &'static str {
    if let Some(info) = native.user_data.get(12..).and_then(aac::parse) {
        return info.codec_name(Some(out_rate));
    }
    match native.aac_profile_level {
        0x2C..=0x2F => "HE-AAC",
        0x30..=0x33 => "HE-AACv2",
        _ if native.rate > 0 && out_rate == 2 * native.rate => "HE-AAC",
        _ => "AAC",
    }
}

/// Bit depth of a lossless stream (ALAC: from the magic cookie when not stated).
fn lossless_bits(native: &NativeFormat) -> u16 {
    if native.bits > 0 {
        return native.bits;
    }
    match native.codec {
        // ALACSpecificConfig: frameLength (4), compatibleVersion (1), bitDepth (1), …
        MfCodec::Alac if native.user_data.len() >= 24 => {
            native.user_data.get(5).copied().map_or(0, u16::from)
        }
        _ => 0,
    }
}

/// The stream's speaker mask, or the standard one when Media Foundation gives none.
fn mask_of(f: &PcmFormat) -> u32 {
    if f.mask.count_ones() == u32::from(f.channels) {
        f.mask
    } else {
        default_mask(usize::from(f.channels))
    }
}

fn open_error(e: &SysError) -> DecodeError {
    DecodeError::new(match e.code as u32 {
        0x8007_0002 | 0x8007_0003 => "file not found",
        0x8007_0005 => "access denied",
        _ => "unsupported format",
    })
}

pub struct MfDecoder {
    reader: SourceReader,
    spec: Spec,
    frames: Option<u64>,
    /// Decoded samples of the current block; `pos` is the next one to deliver.
    buf: Vec<f32>,
    pos: usize,
    /// Timestamp frame of the first frame of the track.
    origin: i64,
    /// Timestamp frame right after the last block (for blocks without a time).
    next_ts: i64,
    /// Frames delivered so far (stream position).
    position: u64,
    eof: bool,
}

impl MfDecoder {
    pub fn open(path: &Path) -> Result<MfDecoder, DecodeError> {
        let reader = SourceReader::open(path).map_err(|e| open_error(&e))?;
        let out = reader.format();
        let native = reader.native().clone();
        let (codec, lossless) = codec_name(&native, out.rate);
        let frames = reader
            .duration_hns()
            .map(|d| hns_to_frames(i64::try_from(d).unwrap_or(i64::MAX), out.rate).max(0) as u64);
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let measured = match frames {
            Some(f) if f > 0 && size > 0 => {
                let secs = f as f64 / f64::from(out.rate.max(1));
                (size as f64 * 8.0 / secs / 1000.0).round() as u32
            }
            _ => 0,
        };
        let bitrate_kbps = if !lossless && native.avg_bytes_per_sec > 0 {
            (f64::from(native.avg_bytes_per_sec) * 8.0 / 1000.0).round() as u32
        } else {
            measured
        };
        let mut d = MfDecoder {
            reader,
            spec: Spec {
                rate: out.rate,
                channels: out.channels,
                mask: mask_of(&out),
                bits: if lossless { lossless_bits(&native) } else { 0 },
                codec,
                bitrate_kbps,
                lossless,
            },
            frames,
            buf: Vec::new(),
            pos: 0,
            origin: 0,
            next_ts: 0,
            position: 0,
            eof: false,
        };
        if let Some(start) = d.next_block(true)? {
            d.origin = start.max(0);
            d.cut_before(start, d.origin);
        }
        Ok(d)
    }

    /// Decodes the next block into `buf` (replacing it); returns its timestamp frame.
    /// While `opening`, a changed output format is adopted instead of refused.
    fn next_block(&mut self, opening: bool) -> Result<Option<i64>, DecodeError> {
        self.buf.clear();
        self.pos = 0;
        let block = self
            .reader
            .read(&mut self.buf)
            .map_err(|_| DecodeError::new("corrupt data"))?;
        let Some(block) = block else {
            self.eof = true;
            return Ok(None);
        };
        if block.format_changed {
            let f = self.reader.format();
            if opening {
                if f.rate != self.spec.rate {
                    let (old, new) = (u64::from(self.spec.rate.max(1)), u64::from(f.rate));
                    self.frames = self.frames.map(|n| n * new / old);
                }
                self.spec.rate = f.rate;
                self.spec.channels = f.channels;
                self.spec.mask = mask_of(&f);
            } else if f.rate != self.spec.rate || f.channels != self.spec.channels {
                return Err(DecodeError::new("stream changed"));
            }
        }
        let start = block
            .time_hns
            .map_or(self.next_ts, |t| hns_to_frames(t, self.spec.rate));
        self.next_ts = start + block.frames as i64;
        Ok(Some(start))
    }

    /// Skips the frames of the current block (starting at timestamp frame `start`) that
    /// lie before `from`; returns the timestamp frame of the first frame kept.
    fn cut_before(&mut self, start: i64, from: i64) -> i64 {
        let ch = usize::from(self.spec.channels.max(1));
        let have = (self.buf.len() / ch) as i64;
        let cut = (from - start).clamp(0, have);
        self.pos = cut as usize * ch;
        start + cut
    }
}

impl Decoder for MfDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        self.frames
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let rate = self.spec.rate;
        let target = ms * u64::from(rate) / 1000;
        if let Some(end) = self.frames.filter(|&end| target >= end) {
            // At or past the end: nothing left to play.
            self.buf.clear();
            self.pos = 0;
            self.eof = true;
            self.position = end;
            return Ok(end);
        }
        let early = target.saturating_sub(SEEK_PREROLL_MS * u64::from(rate) / 1000);
        let from = i64::try_from(early)
            .unwrap_or(i64::MAX)
            .saturating_add(self.origin);
        self.reader
            .seek(frames_to_hns(from, rate))
            .map_err(|_| DecodeError::new("cannot seek"))?;
        self.eof = false;
        self.next_ts = from;
        let goal = i64::try_from(target)
            .unwrap_or(i64::MAX)
            .saturating_add(self.origin);
        let ch = i64::from(self.spec.channels.max(1));
        loop {
            let Some(start) = self.next_block(false)? else {
                self.position = target;
                return Ok(target);
            };
            if start + self.buf.len() as i64 / ch <= goal {
                continue;
            }
            let kept = self.cut_before(start, goal);
            self.position = u64::try_from(kept - self.origin).unwrap_or(0);
            return Ok(self.position);
        }
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = usize::from(self.spec.channels.max(1));
        let want = out.len() / ch * ch;
        let mut written = 0;
        while written < want {
            if self.pos < self.buf.len() {
                let n = (self.buf.len() - self.pos).min(want - written);
                out[written..written + n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                written += n;
                continue;
            }
            if self.eof {
                break;
            }
            self.next_block(false)?;
        }
        self.position += (written / ch) as u64;
        Ok(written / ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_conversion_rounds() {
        assert_eq!(hns_to_frames(10_000_000, 44_100), 44_100);
        assert_eq!(hns_to_frames(226, 44_100), 1); // 0.9967 frames
        assert_eq!(hns_to_frames(-226, 44_100), -1);
        assert_eq!(hns_to_frames(0, 48_000), 0);
        assert_eq!(frames_to_hns(44_100, 44_100), 10_000_000);
        assert_eq!(frames_to_hns(-5, 44_100), 0);
    }

    #[test]
    fn codec_names() {
        let mut n = NativeFormat {
            codec: MfCodec::Aac,
            rate: 44_100,
            ..NativeFormat::default()
        };
        assert_eq!(codec_name(&n, 44_100), ("AAC".to_string(), false));
        // HEAACWAVEINFO tail + AudioSpecificConfig with explicit SBR.
        n.user_data = [vec![0; 12], vec![0x2B, 0x92, 0x08, 0x00]].concat();
        n.rate = 22_050;
        assert_eq!(codec_name(&n, 44_100).0, "HE-AAC");
        n.user_data.clear();
        assert_eq!(codec_name(&n, 44_100).0, "HE-AAC"); // implicit: decoder doubled
        n.aac_profile_level = 0x30;
        assert_eq!(codec_name(&n, 22_050).0, "HE-AACv2");
        n.codec = MfCodec::WmaLossless;
        assert_eq!(codec_name(&n, 44_100), ("WMA Lossless".to_string(), true));
        n.codec = MfCodec::Wma;
        assert_eq!(codec_name(&n, 44_100), ("WMA".to_string(), false));
        let alac = NativeFormat {
            codec: MfCodec::Alac,
            user_data: vec![
                0, 0, 16, 0, 0, 24, 40, 10, 14, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 172, 68,
            ],
            ..NativeFormat::default()
        };
        assert_eq!(lossless_bits(&alac), 24);
        assert_eq!(
            open_error(&SysError::new(0x8007_0002_u32 as i32, "x")).0,
            "file not found"
        );
        assert_eq!(open_error(&SysError::new(-1, "x")).0, "unsupported format");
    }
}
