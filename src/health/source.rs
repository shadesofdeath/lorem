//! Decoding for the file checks, one interface over two paths:
//!
//! * Symphonia packet by packet, for what Symphonia decodes itself (FLAC, WAV, AIFF,
//!   MP3, Vorbis, …): every packet is seen, so damaged packets, FLAC frames the reader
//!   dropped for a bad checksum (a jump in the frame numbers) and read errors are
//!   reported with their positions. FLAC also hands out its original integers for the
//!   MD5 check. Gapless trimming is off: the check wants every decoded frame.
//! * The playback decoders of [`crate::audio::decoder`] for everything else (Opus,
//!   WavPack, APE, DSD, AAC / HE-AAC, Media Foundation formats): read errors and the
//!   length against the stated one.

use super::verify::{id3v2_len, DecodeCheck, IssueKind, IssueTracker};
use crate::audio::decoder::{self, dsd, opus, sym, DecodeError, Decoder};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use symphonia::core::audio::{AudioBufferRef, SampleBuffer, Signal};
use symphonia::core::codecs::{
    self, DecoderOptions, CODEC_TYPE_AAC, CODEC_TYPE_FLAC, CODEC_TYPE_MP1, CODEC_TYPE_MP2,
    CODEC_TYPE_MP3, CODEC_TYPE_NULL, CODEC_TYPE_PCM_F32BE, CODEC_TYPE_PCM_F32LE,
    CODEC_TYPE_PCM_F64BE, CODEC_TYPE_PCM_F64LE,
};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::TimeBase;

/// Frames read per call from a playback decoder.
const GENERIC_CHUNK: usize = 4096;

/// Frames per MPEG audio (Layer II / III) frame.
const MPEG_FRAME: u64 = 1152;

/// Properties of the stream being checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormatInfo {
    /// Display name: `FLAC`, `MP3`, `PCM`, `Opus`, `DSD64`, …
    pub codec: String,
    pub rate: u32,
    pub channels: u16,
    /// Bits per sample of a lossless source (0 for lossy codecs).
    pub bits: u16,
    pub lossless: bool,
    /// Length the file states, in frames.
    pub frames_expected: Option<u64>,
}

/// One decoded piece of audio.
pub(crate) struct Chunk<'a> {
    /// Interleaved samples, `v / 2^(bits−1)` for integer sources.
    pub samples: &'a [f32],
    /// The same samples as the source's integers (FLAC, when asked for).
    pub ints: Option<&'a [i32]>,
}

/// A decoder that records what goes wrong.
pub(crate) trait Source {
    fn info(&self) -> &FormatInfo;

    /// The next piece of audio; `None` at the end, also after an error that stops the
    /// decode (recorded for [`Source::finish`]).
    fn next_chunk(&mut self) -> Option<Chunk<'_>>;

    /// Frames decoded so far.
    fn frames_decoded(&self) -> u64;

    /// The decode test result.
    fn finish(self: Box<Self>) -> DecodeCheck;
}

/// Opens `path` for checking; `want_ints` asks FLAC for its integers. Fails like
/// [`decoder::open`] when nothing can decode the file.
pub(crate) fn open(path: &Path, want_ints: bool) -> Result<Box<dyn Source>, DecodeError> {
    if !playback_only(path) {
        if let Some(s) = SymSource::open(path, want_ints)? {
            return Ok(Box::new(s));
        }
    }
    let d = decoder::open(path)?;
    Ok(Box::new(GenericSource::new(d)))
}

/// Formats [`decoder::open`] gives to the vendored decoders or the DSD converter.
fn playback_only(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "wv" | "ape" => true,
        "opus" | "ogg" | "oga" if opus::is_opus(path) => true,
        _ => dsd::is_dsd_file(path),
    }
}

/// Frames at `rate` of a timestamp in `time_base` units.
fn ts_frames(time_base: Option<TimeBase>, rate: u32, ts: u64) -> u64 {
    match time_base {
        Some(tb) if !(tb.numer == 1 && tb.denom == rate) && tb.denom > 0 => {
            (u128::from(ts) * u128::from(tb.numer) * u128::from(rate) / u128::from(tb.denom)) as u64
        }
        _ => ts,
    }
}

/// Whether an MPEG audio file starts with a Xing / Info / VBRI header, whose frame count
/// makes the stated length exact (without one, Symphonia estimates it from the file
/// size, trailing tags included).
fn mpeg_states_length(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut head = [0u8; 10];
    if f.read_exact(&mut head).is_err() {
        return false;
    }
    if f.seek(SeekFrom::Start(id3v2_len(&head) as u64)).is_err() {
        return false;
    }
    let mut buf = vec![0u8; 4096];
    let Ok(n) = f.read(&mut buf) else {
        return false;
    };
    let buf = &buf[..n];
    let Some(sync) = buf
        .windows(2)
        .position(|w| w[0] == 0xFF && w[1] & 0xE0 == 0xE0)
    else {
        return false;
    };
    let frame = &buf[sync..(sync + 200).min(buf.len())];
    frame
        .windows(4)
        .any(|w| w == b"Xing" || w == b"Info" || w == b"VBRI")
}

/// Symphonia, packet by packet.
struct SymSource {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn codecs::Decoder>,
    track_id: u32,
    info: FormatInfo,
    time_base: Option<TimeBase>,
    /// FLAC: packet timestamps come from the frame headers, so a jump is lost audio.
    check_gaps: bool,
    want_ints: bool,
    /// How far the decoded length may fall short of the stated one; `None` when the
    /// stated length is an estimate.
    tolerance: Option<u64>,
    buf: Option<SampleBuffer<f32>>,
    /// Valid samples in `buf`.
    len: usize,
    ints: Vec<i32>,
    /// Timestamp the next packet should have.
    next_ts: Option<u64>,
    tracker: IssueTracker,
    done: bool,
}

impl SymSource {
    /// `Ok(None)` when Symphonia should not handle the file (the playback decoders
    /// will); an error only when the file cannot be opened at all.
    fn open(path: &Path, want_ints: bool) -> Result<Option<SymSource>, DecodeError> {
        let file = File::open(path).map_err(|e| DecodeError::from_io(&e))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let opts = FormatOptions {
            enable_gapless: false,
            ..Default::default()
        };
        let Ok(probed) =
            symphonia::default::get_probe().format(&hint, mss, &opts, &MetadataOptions::default())
        else {
            return Ok(None);
        };
        let reader = probed.format;
        let Some(track) = reader
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| {
                reader
                    .tracks()
                    .iter()
                    .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            })
        else {
            return Ok(None);
        };
        let params = track.codec_params.clone();
        let track_id = track.id;
        // AAC may need Media Foundation (HE-AAC); MP4 leaves the layout to the codec.
        if params.codec == CODEC_TYPE_AAC {
            return Ok(None);
        }
        let (Some(rate), Some(layout)) = (params.sample_rate.filter(|&r| r > 0), params.channels)
        else {
            return Ok(None);
        };
        let Ok(decoder) =
            symphonia::default::get_codecs().make(&params, &DecoderOptions::default())
        else {
            return Ok(None);
        };
        let (codec, lossless) = sym::codec_name(params.codec);
        let bits = if lossless {
            params
                .bits_per_sample
                .or(params.bits_per_coded_sample)
                .or(match params.codec {
                    CODEC_TYPE_PCM_F32LE | CODEC_TYPE_PCM_F32BE => Some(32),
                    CODEC_TYPE_PCM_F64LE | CODEC_TYPE_PCM_F64BE => Some(64),
                    _ => None,
                })
                .unwrap_or(0) as u16
        } else {
            0
        };
        let frames_expected = params
            .n_frames
            .map(|n| ts_frames(params.time_base, rate, n))
            .filter(|&n| n > 0);
        let mpeg = matches!(
            params.codec,
            CODEC_TYPE_MP3 | CODEC_TYPE_MP2 | CODEC_TYPE_MP1
        );
        let tolerance = if lossless {
            Some(0)
        } else if mpeg && mpeg_states_length(path) {
            // The frame count may or may not include the header frame.
            Some(4 * MPEG_FRAME)
        } else {
            None
        };
        let flac = params.codec == CODEC_TYPE_FLAC;
        Ok(Some(SymSource {
            reader,
            decoder,
            track_id,
            info: FormatInfo {
                codec,
                rate,
                channels: layout.count() as u16,
                bits,
                lossless,
                frames_expected,
            },
            time_base: params.time_base,
            check_gaps: flac,
            want_ints: want_ints && flac,
            tolerance,
            buf: None,
            len: 0,
            ints: Vec::new(),
            // FLAC audio starts at frame 0: a damaged first frame is a gap too.
            next_ts: flac.then_some(0),
            tracker: IssueTracker::default(),
            done: false,
        }))
    }

    fn frames_of(&self, ts: u64) -> u64 {
        ts_frames(self.time_base, self.info.rate, ts)
    }

    /// Decodes the next packet with audio into `buf` (and `ints`); `false` at the end.
    fn decode_next(&mut self) -> bool {
        while !self.done {
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.done = true;
                    break;
                }
                // A new chained stream: not followed, like playback.
                Err(SymError::ResetRequired) => {
                    self.done = true;
                    break;
                }
                Err(e) => {
                    let at = self.tracker.frames;
                    self.tracker.record(
                        at,
                        IssueKind::ReadError {
                            reason: e.to_string(),
                        },
                    );
                    self.done = true;
                    break;
                }
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            if self.check_gaps {
                if let Some(next) = self.next_ts.filter(|&next| packet.ts > next) {
                    let (from, to) = (self.frames_of(next), self.frames_of(packet.ts));
                    self.tracker.lost += to - from;
                    self.tracker
                        .record(from, IssueKind::MissingFrames { frames: to - from });
                }
            }
            self.next_ts = Some(packet.ts.saturating_add(packet.dur));
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymError::DecodeError(reason)) => {
                    self.skipped(&packet, reason.to_string());
                    continue;
                }
                Err(SymError::IoError(e)) => {
                    self.skipped(&packet, e.to_string());
                    continue;
                }
                Err(e) => {
                    let at = self.frames_of(packet.ts);
                    self.tracker.record(
                        at,
                        IssueKind::ReadError {
                            reason: e.to_string(),
                        },
                    );
                    self.done = true;
                    break;
                }
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let ch = usize::from(self.info.channels);
            if decoded.spec().channels.count() != ch {
                let at = self.frames_of(packet.ts);
                self.tracker.record(
                    at,
                    IssueKind::ReadError {
                        reason: "channel layout changed".into(),
                    },
                );
                self.done = true;
                break;
            }
            self.ints.clear();
            if self.want_ints {
                if let AudioBufferRef::S32(b) = &decoded {
                    // FLAC output is left-justified to 32 bits.
                    let shift = 32 - u32::from(self.info.bits.clamp(1, 32));
                    let planes: Vec<&[i32]> = (0..ch).map(|c| b.chan(c)).collect();
                    self.ints.reserve(frames * ch);
                    for i in 0..frames {
                        for p in &planes {
                            self.ints.push(p.get(i).copied().unwrap_or(0) >> shift);
                        }
                    }
                }
            }
            let need = decoded.capacity();
            let fits = self.buf.as_ref().is_some_and(|b| b.capacity() >= need);
            if !fits {
                self.buf = Some(SampleBuffer::new(need as u64, *decoded.spec()));
            }
            let Some(buf) = self.buf.as_mut() else {
                continue;
            };
            buf.copy_interleaved_ref(decoded);
            self.len = frames * ch;
            self.tracker.frames += frames as u64;
            return true;
        }
        false
    }

    /// Records a packet that failed to decode.
    fn skipped(&mut self, packet: &symphonia::core::formats::Packet, reason: String) {
        let at = self.frames_of(packet.ts);
        let end = self.frames_of(packet.ts.saturating_add(packet.dur));
        self.tracker.lost += end.saturating_sub(at);
        self.tracker.record(at, IssueKind::CorruptPacket { reason });
    }
}

impl Source for SymSource {
    fn info(&self) -> &FormatInfo {
        &self.info
    }

    fn next_chunk(&mut self) -> Option<Chunk<'_>> {
        if !self.decode_next() {
            return None;
        }
        let samples = self.buf.as_ref()?.samples().get(..self.len)?;
        let ints = (self.want_ints && !self.ints.is_empty()).then_some(self.ints.as_slice());
        Some(Chunk { samples, ints })
    }

    fn frames_decoded(&self) -> u64 {
        self.tracker.frames
    }

    fn finish(self: Box<Self>) -> DecodeCheck {
        let SymSource {
            tracker,
            info,
            tolerance,
            ..
        } = *self;
        tracker.finish(info.rate, info.frames_expected, tolerance)
    }
}

/// A playback decoder.
struct GenericSource {
    decoder: Box<dyn Decoder>,
    info: FormatInfo,
    buf: Vec<f32>,
    len: usize,
    tracker: IssueTracker,
    done: bool,
}

impl GenericSource {
    fn new(decoder: Box<dyn Decoder>) -> GenericSource {
        let spec = decoder.spec().clone();
        let channels = spec.channels.max(1);
        let info = FormatInfo {
            codec: spec.codec,
            rate: spec.rate,
            channels,
            bits: spec.bits,
            lossless: spec.lossless,
            frames_expected: decoder.frames().filter(|&n| n > 0),
        };
        GenericSource {
            decoder,
            info,
            buf: vec![0.0; GENERIC_CHUNK * usize::from(channels)],
            len: 0,
            tracker: IssueTracker::default(),
            done: false,
        }
    }
}

impl Source for GenericSource {
    fn info(&self) -> &FormatInfo {
        &self.info
    }

    fn next_chunk(&mut self) -> Option<Chunk<'_>> {
        if self.done {
            return None;
        }
        match self.decoder.read(&mut self.buf) {
            Ok(0) => {
                self.done = true;
                None
            }
            Ok(n) => {
                self.len = (n * usize::from(self.info.channels)).min(self.buf.len());
                self.tracker.frames += n as u64;
                Some(Chunk {
                    samples: &self.buf[..self.len],
                    ints: None,
                })
            }
            Err(e) => {
                let at = self.tracker.frames;
                self.tracker
                    .record(at, IssueKind::ReadError { reason: e.0 });
                self.done = true;
                None
            }
        }
    }

    fn frames_decoded(&self) -> u64 {
        self.tracker.frames
    }

    fn finish(self: Box<Self>) -> DecodeCheck {
        let GenericSource { tracker, info, .. } = *self;
        // Container lengths are converted from time units here, and lossy decoders may
        // trim priming differently: allow 10 ms (lossless) or 0.5 s / 0.5 % (lossy).
        let tolerance = info.frames_expected.map(|e| {
            if info.lossless {
                u64::from(info.rate / 100)
            } else {
                u64::from(info.rate / 2).max(e / 200)
            }
        });
        tracker.finish(info.rate, info.frames_expected, tolerance)
    }
}
