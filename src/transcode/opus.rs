//! Ogg Opus writer (RFC 7845) on top of the vendored libopus encoder.
//!
//! * Input at 8–768 kHz is resampled to 48 kHz with [`Resampler`], which keeps the timing
//!   and produces exactly `round(frames · 48000 / rate)` frames.
//! * Mono and stereo use channel mapping family 0, 3–8 channels family 1 with the
//!   encoder's stream/coupled counts and mapping; the WAVE-order input is reordered to the
//!   Vorbis order family 1 prescribes (the decoder reorders it back).
//! * OpusHead carries the encoder's lookahead as pre-skip, the original input rate and no
//!   output gain; OpusTags only the vendor string "Lorem" (tags are added later by
//!   `crate::tags`).
//! * 20 ms packets. After the input, pre-skip samples of silence (rounded up to a whole
//!   packet) push the last input samples out of the encoder, and the granule position of
//!   the final page, pre-skip + length, trims that padding: a decoder outputs exactly the
//!   48 kHz length.
//! * NaN samples become silence and samples are limited to ±2.0 (+6 dBFS): Opus keeps
//!   some headroom above full scale, but infinite or huge values would upset its analysis.

use super::ogg::{stream_serial, OggWriter};
use super::{Encoder, PcmSpec, TranscodeError};
use crate::audio::decoder::opus::wave_order;
use crate::audio::dsp::resample::Resampler;
use crate::sys::opus::{MsEncoder, OpusError};
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

/// The rate Opus is encoded at.
const RATE: u32 = 48_000;
/// Samples per channel of one 20 ms packet.
const FRAME: usize = 960;
/// Input rates accepted (resampled to 48 kHz when different).
const MIN_RATE: u32 = 8_000;
const MAX_RATE: u32 = 768_000;
/// Output buffer per channel: a 20 ms frame of one stream is at most 1275 bytes, plus
/// the self-delimiting length of multistream packets.
const PACKET_BYTES_PER_CHANNEL: usize = 1500;
const VENDOR: &[u8] = b"Lorem";
/// Largest sample magnitude passed to the encoder.
const LIMIT: f32 = 2.0;

fn opus_error(what: &str, e: OpusError) -> TranscodeError {
    TranscodeError::Encoder(format!("Opus {what}: {e}"))
}

/// Streaming Ogg Opus encoder.
pub struct OpusFileEncoder {
    ogg: OggWriter<BufWriter<File>>,
    enc: MsEncoder,
    channels: usize,
    /// Vorbis-order position of each WAVE-order input channel (mapping family 1).
    order: Option<&'static [usize]>,
    resampler: Option<Resampler>,
    resampled: Vec<f32>,
    /// The 20 ms frame being collected (encoder channel order) and its filled length.
    frame: Vec<f32>,
    filled: usize,
    packet: Vec<u8>,
    packets: u64,
    pre_skip: u64,
    /// 48 kHz frames of input passed to the encoder (padding not counted).
    fed: u64,
}

impl OpusFileEncoder {
    /// Creates `path` and writes the OpusHead and OpusTags pages. `kbps` is the target
    /// bitrate of the whole stream (libopus limits it to its supported range), complexity
    /// 0–10 (clamped). 1–8 channels at 8–768 kHz.
    pub fn create(
        path: &Path,
        spec: PcmSpec,
        kbps: u32,
        complexity: i32,
    ) -> Result<OpusFileEncoder, TranscodeError> {
        let channels = usize::from(spec.channels);
        if !(1..=8).contains(&channels) {
            return Err(TranscodeError::Unsupported(format!(
                "Opus holds 1 to 8 channels, not {channels}"
            )));
        }
        if !(MIN_RATE..=MAX_RATE).contains(&spec.rate) {
            return Err(TranscodeError::Unsupported(format!(
                "Opus input must be 8 to 768 kHz, not {} Hz",
                spec.rate
            )));
        }
        if kbps == 0 {
            return Err(TranscodeError::Unsupported("Opus needs a bitrate".into()));
        }
        let mut enc =
            MsEncoder::new(RATE, spec.channels as u8).map_err(|e| opus_error("encoder", e))?;
        let bitrate = i32::try_from(u64::from(kbps) * 1000).unwrap_or(i32::MAX);
        enc.set_bitrate(bitrate)
            .map_err(|e| opus_error("bitrate", e))?;
        enc.set_complexity(complexity.clamp(0, 10))
            .map_err(|e| opus_error("complexity", e))?;
        let pre_skip = enc.lookahead().map_err(|e| opus_error("lookahead", e))?;
        let pre_skip16 = u16::try_from(pre_skip)
            .map_err(|_| TranscodeError::Encoder(format!("Opus pre-skip {pre_skip}")))?;
        let resampler = if spec.rate == RATE {
            None
        } else {
            Some(
                Resampler::new(spec.rate, RATE, channels)
                    .map_err(|e| TranscodeError::Unsupported(format!("resampler: {e}")))?,
            )
        };

        let mut head = Vec::with_capacity(21 + channels);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(spec.channels as u8);
        head.extend_from_slice(&pre_skip16.to_le_bytes());
        head.extend_from_slice(&spec.rate.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        if channels > 2 {
            head.push(1);
            head.push(enc.streams());
            head.push(enc.coupled());
            head.extend_from_slice(enc.mapping());
        } else {
            head.push(0);
        }
        let mut tags = Vec::with_capacity(16 + VENDOR.len());
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
        tags.extend_from_slice(VENDOR);
        tags.extend_from_slice(&0u32.to_le_bytes()); // no comments

        let file = BufWriter::with_capacity(1 << 16, File::create(path)?);
        let mut ogg = OggWriter::new(file, stream_serial(path.as_os_str().as_encoded_bytes()));
        // At most one second of audio per page keeps seeking fine at low bitrates.
        ogg.set_max_span(u64::from(RATE));
        // OpusHead alone on the first page, OpusTags on the next; audio on fresh pages.
        ogg.write_packet(&head, 0)?;
        ogg.flush_page()?;
        ogg.write_packet(&tags, 0)?;
        ogg.flush_page()?;
        Ok(OpusFileEncoder {
            ogg,
            enc,
            channels,
            order: if channels > 2 {
                wave_order(channels)
            } else {
                None
            },
            resampler,
            resampled: Vec::new(),
            frame: vec![0.0; FRAME * channels],
            filled: 0,
            packet: vec![0; PACKET_BYTES_PER_CHANNEL * channels],
            packets: 0,
            pre_skip: u64::from(pre_skip),
            fed: 0,
        })
    }

    /// Passes 48 kHz frames (WAVE order) to the encoder, a packet per 20 ms.
    fn feed(&mut self, samples: &[f32]) -> Result<(), TranscodeError> {
        let ch = self.channels;
        for src in samples.chunks_exact(ch) {
            let dst = &mut self.frame[self.filled * ch..(self.filled + 1) * ch];
            match self.order {
                Some(order) => {
                    for (&to, &s) in order.iter().zip(src) {
                        dst[to] = s;
                    }
                }
                None => dst.copy_from_slice(src),
            }
            for v in dst.iter_mut() {
                *v = if v.is_nan() {
                    0.0
                } else {
                    v.clamp(-LIMIT, LIMIT)
                };
            }
            self.filled += 1;
            if self.filled == FRAME {
                self.encode(None)?;
            }
        }
        self.fed += (samples.len() / ch) as u64;
        Ok(())
    }

    /// Encodes the collected frame, padded with silence; the packet ends at granule
    /// position `end`, or at the packet count times 20 ms.
    fn encode(&mut self, end: Option<u64>) -> Result<(), TranscodeError> {
        self.frame[self.filled * self.channels..].fill(0.0);
        let n = self
            .enc
            .encode(&self.frame, &mut self.packet)
            .map_err(|e| opus_error("encode", e))?;
        self.packets += 1;
        let granule = end.unwrap_or(self.packets * FRAME as u64);
        self.ogg.write_packet(&self.packet[..n], granule)?;
        self.filled = 0;
        Ok(())
    }
}

impl Encoder for OpusFileEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError> {
        if !interleaved.len().is_multiple_of(self.channels) {
            return Err(TranscodeError::Encoder(format!(
                "{} samples are not whole {}-channel frames",
                interleaved.len(),
                self.channels
            )));
        }
        match self.resampler.as_mut() {
            Some(r) => {
                let mut out = std::mem::take(&mut self.resampled);
                out.clear();
                r.process(interleaved, &mut out);
                let result = self.feed(&out);
                self.resampled = out;
                result
            }
            None => self.feed(interleaved),
        }
    }

    fn finish(self: Box<Self>) -> Result<(), TranscodeError> {
        let mut this = *self;
        if let Some(mut r) = this.resampler.take() {
            let mut out = std::mem::take(&mut this.resampled);
            out.clear();
            r.finish(&mut out);
            this.feed(&out)?;
        }
        // The decoder drops pre-skip samples from the start: encode as many more, then let
        // the last granule position cut the stream at pre-skip + length.
        let end = this.pre_skip + this.fed;
        let packets = end.div_ceil(FRAME as u64).max(1);
        while this.packets < packets {
            let last = this.packets + 1 == packets;
            this.encode(last.then_some(end))?;
        }
        this.ogg.finish()?;
        Ok(())
    }
}
