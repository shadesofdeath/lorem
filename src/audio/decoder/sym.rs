//! Symphonia-backed decoder (FLAC, MP3, AAC/M4A, ALAC, Vorbis, WAV, AIFF, PCM, ADPCM).
//!
//! * Gapless: the format reader runs with `enable_gapless`, so MP3 LAME/Xing encoder
//!   delay and padding are removed. Formats that mark trimming on packets without the
//!   codec applying it are trimmed here.
//! * Seeking is sample exact: Symphonia seeks to the packet before the target and the
//!   frames up to the requested timestamp are discarded after decoding.
//! * Corrupt packets are skipped (decode errors), I/O errors end the stream.

use super::{DecodeError, Decoder, Spec};
use std::fs::File;
use std::path::Path;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{self, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::{Error as SymError, SeekErrorKind};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::sample::SampleFormat;
use symphonia::core::units::{Time, TimeBase};

pub struct SymphoniaDecoder {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn codecs::Decoder>,
    track_id: u32,
    spec: Spec,
    frames: Option<u64>,
    time_base: Option<TimeBase>,
    buf: Option<SampleBuffer<f32>>,
    /// Consumed / valid samples of `buf`.
    pos: usize,
    len: usize,
    /// Frames still to discard after an accurate seek.
    skip: u64,
    /// Frames delivered so far (position in the stream).
    delivered: u64,
    /// Hard end for containers whose reader overestimates the data size (AIFF).
    limit: Option<u64>,
    eof: bool,
}

/// `numSampleFrames` of an AIFF/AIFC `COMM` chunk. Symphonia 0.5 counts the 8-byte
/// offset/blockSize header of `SSND` as audio (two frames too many for 16-bit stereo).
fn aiff_frames(path: &Path) -> Option<u64> {
    use std::io::Read;
    let mut head = [0u8; 4096];
    let mut f = File::open(path).ok()?;
    let n = f.read(&mut head).ok()?;
    let head = &head[..n];
    if head.len() < 12 || &head[..4] != b"FORM" {
        return None;
    }
    let mut i = 12;
    while i + 8 <= head.len() {
        let id = &head[i..i + 4];
        let len = u32::from_be_bytes([head[i + 4], head[i + 5], head[i + 6], head[i + 7]]) as usize;
        if id == b"COMM" {
            let b = head.get(i + 10..i + 14)?;
            return Some(u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]])));
        }
        i += 8 + len + (len & 1);
    }
    None
}

fn map_error(e: SymError) -> DecodeError {
    match e {
        SymError::IoError(io) => DecodeError::from_io(&io),
        SymError::Unsupported(_) => DecodeError::new("unsupported format"),
        SymError::LimitError(_) => DecodeError::new("stream too large"),
        SymError::DecodeError(_) => DecodeError::new("corrupt data"),
        SymError::SeekError(_) => DecodeError::new("cannot seek"),
        SymError::ResetRequired => DecodeError::new("stream changed"),
    }
}

/// Display name of a Symphonia codec and whether it is lossless.
fn codec_name(codec: codecs::CodecType) -> (String, bool) {
    let short = symphonia::default::get_codecs()
        .get_codec(codec)
        .map(|d| d.short_name)
        .unwrap_or("");
    match short {
        "flac" => ("FLAC".into(), true),
        "alac" => ("ALAC".into(), true),
        "mp3" => ("MP3".into(), false),
        "mp2" | "mp1" => (short.to_ascii_uppercase(), false),
        "aac" => ("AAC".into(), false),
        "vorbis" => ("Vorbis".into(), false),
        s if s.starts_with("pcm") => ("PCM".into(), true),
        s if s.starts_with("adpcm") => ("ADPCM".into(), false),
        "" => ("Unknown".into(), false),
        s => (s.to_ascii_uppercase(), false),
    }
}

impl SymphoniaDecoder {
    pub fn open(path: &Path) -> Result<SymphoniaDecoder, DecodeError> {
        let file = File::open(path).map_err(|e| DecodeError::from_io(&e))?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &opts, &MetadataOptions::default())
            .map_err(map_error)?;
        let reader = probed.format;
        let track = reader
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| {
                reader
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
            .ok_or_else(|| DecodeError::new("no audio track"))?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(map_error)?;
        let rate = params
            .sample_rate
            .ok_or_else(|| DecodeError::new("unknown sample rate"))?;
        let (channels, mask) = match params.channels {
            Some(c) => (c.count() as u16, c.bits()),
            None => (0, 0),
        };
        if channels == 0 {
            return Err(DecodeError::new("unknown channel layout"));
        }
        let (codec, lossless) = codec_name(params.codec);
        let bits = if lossless {
            params
                .bits_per_sample
                .or(params.bits_per_coded_sample)
                .or(match params.sample_format {
                    Some(SampleFormat::F32) => Some(32),
                    Some(SampleFormat::F64) => Some(64),
                    _ => None,
                })
                .or(match params.codec {
                    codecs::CODEC_TYPE_PCM_F32LE | codecs::CODEC_TYPE_PCM_F32BE => Some(32),
                    codecs::CODEC_TYPE_PCM_F64LE | codecs::CODEC_TYPE_PCM_F64BE => Some(64),
                    _ => None,
                })
                .unwrap_or(0) as u16
        } else {
            0
        };
        let is_aiff = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "aif" | "aiff" | "aifc"));
        let limit = if is_aiff { aiff_frames(path) } else { None };
        let frames = limit.or(params.n_frames);
        let bitrate_kbps = match frames {
            Some(f) if f > 0 && size > 0 => {
                let secs = f as f64 / f64::from(rate);
                (size as f64 * 8.0 / secs / 1000.0).round() as u32
            }
            _ => 0,
        };
        Ok(SymphoniaDecoder {
            reader,
            decoder,
            track_id,
            spec: Spec {
                rate,
                channels,
                mask,
                bits,
                codec,
                bitrate_kbps,
                lossless,
            },
            frames,
            time_base: params.time_base,
            buf: None,
            pos: 0,
            len: 0,
            skip: 0,
            delivered: 0,
            limit,
            eof: false,
        })
    }

    fn ts_to_frames(&self, ts: u64) -> u64 {
        match self.time_base {
            Some(tb) if !(tb.numer == 1 && tb.denom == self.spec.rate) && tb.denom > 0 => {
                (u128::from(ts) * u128::from(tb.numer) * u128::from(self.spec.rate)
                    / u128::from(tb.denom)) as u64
            }
            _ => ts,
        }
    }

    /// Decodes the next packet of our track into `buf`; sets `eof` at the end.
    fn decode_next(&mut self) -> Result<(), DecodeError> {
        let ch = self.spec.channels as usize;
        loop {
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(());
                }
                Err(SymError::ResetRequired) => {
                    // Chained streams are not followed: treat as the end.
                    self.eof = true;
                    return Ok(());
                }
                Err(e) => return Err(map_error(e)),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(_)) => continue,
                Err(SymError::IoError(_)) => {
                    self.eof = true;
                    return Ok(());
                }
                Err(e) => return Err(map_error(e)),
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let spec = *decoded.spec();
            if spec.channels.count() != ch {
                return Err(DecodeError::new("channel layout changed"));
            }
            let need = decoded.capacity();
            let fits = self.buf.as_ref().is_some_and(|b| b.capacity() >= need);
            if !fits {
                self.buf = Some(SampleBuffer::new(need as u64, spec));
            }
            let Some(buf) = self.buf.as_mut() else {
                continue;
            };
            buf.copy_interleaved_ref(decoded);
            let mut start = 0usize;
            let mut end = frames;
            let (ts, te) = (packet.trim_start as usize, packet.trim_end as usize);
            if (ts > 0 || te > 0) && frames == packet.dur as usize + ts + te {
                start = ts;
                end = frames - te;
            }
            if self.skip > 0 {
                let k = (self.skip as usize).min(end.saturating_sub(start));
                start += k;
                self.skip -= k as u64;
            }
            if start >= end {
                continue;
            }
            self.pos = start * ch;
            self.len = end * ch;
            return Ok(());
        }
    }
}

impl Decoder for SymphoniaDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        self.frames
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let time = Time::new(ms / 1000, (ms % 1000) as f64 / 1000.0);
        self.pos = 0;
        self.len = 0;
        self.skip = 0;
        self.eof = false;
        match self.reader.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(self.track_id),
            },
        ) {
            Ok(to) => {
                self.decoder.reset();
                self.skip = self.ts_to_frames(to.required_ts.saturating_sub(to.actual_ts));
                self.delivered = self.ts_to_frames(to.required_ts);
                Ok(self.delivered)
            }
            Err(SymError::SeekError(SeekErrorKind::OutOfRange)) => {
                self.eof = true;
                self.delivered = self
                    .frames
                    .unwrap_or_else(|| ms * u64::from(self.spec.rate) / 1000);
                Ok(self.delivered)
            }
            Err(e) => Err(map_error(e)),
        }
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = self.spec.channels as usize;
        let mut want = out.len() / ch * ch;
        if let Some(limit) = self.limit {
            let left = limit.saturating_sub(self.delivered) as usize;
            want = want.min(left.saturating_mul(ch));
        }
        let mut written = 0;
        while written < want {
            if self.pos < self.len {
                if let Some(buf) = self.buf.as_ref() {
                    let n = (self.len - self.pos).min(want - written);
                    out[written..written + n]
                        .copy_from_slice(&buf.samples()[self.pos..self.pos + n]);
                    self.pos += n;
                    written += n;
                    continue;
                }
            }
            if self.eof {
                break;
            }
            self.decode_next()?;
        }
        self.delivered += (written / ch) as u64;
        Ok(written / ch)
    }
}
