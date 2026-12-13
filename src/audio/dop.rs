//! DSD over PCM (DoP 1.1, Faz 27): native DSD sent to the DAC inside PCM frames,
//! bit-perfect through WASAPI exclusive mode.
//!
//! A DoP frame carries 16 DSD bits per channel in one 24-bit sample: a marker byte on
//! top (0x05 and 0xFA alternating frame by frame, the same on every channel of a
//! frame), below it the older DSD byte, then the newer one; within each byte the MSB is
//! the earliest bit. The output runs at the DSD rate / 16: DSD64 → 176.4 kHz, DSD128 →
//! 352.8 kHz, DSD256 → 705.6 kHz (192 / 384 / 768 kHz for the 48 kHz family), as 24
//! bits in a 32-bit container (left-justified, low byte zero), packed 24-bit or 32-bit
//! integer (the DoP word in the top 24 bits; [`FORMATS`]). Silence is the DSD idle
//! pattern 0x69 under markers, never PCM zeros, so the DAC stays locked.
//!
//! * [`RawDsdReader`]: uncompressed DSD from DSF / DSDIFF as bytes per channel in time
//!   order, MSB first (DSF's LSB-first bytes are reversed), with seek and a region.
//! * [`DopPacker`]: the framing. It keeps the marker phase, so the alternation runs on
//!   across buffers, silence and the gapless track changes of one stream.
//! * [`DopDecoder`]: a DSD file as a [`Decoder`] for the engine: one frame per 16 DSD
//!   bits at the DoP rate, each sample a *payload sample* ([`payload_sample`]) that the
//!   output packs under markers ([`DopPacker::pack_samples`]); 0.0, the engine's
//!   silence, becomes idle.
//! * [`unpack`]: the reverse, for tests and diagnostics.
//!
//! The engine plays a DSD file as DoP when [`DsdOutput::Dop`] is chosen, the output is
//! in exclusive mode and the device takes the DoP rate in one of [`FORMATS`] (exact
//! rate, the file's channels — a mono file may go out on two); otherwise it converts to
//! PCM as before and says why ([`DsdPath`]). While DoP plays every DSP stage is
//! bypassed: ReplayGain, equalizer, speed, resampling, crossfade, fades and the volume.
//! Volume changes cannot be applied to a DSD stream and are ignored (the DAC's or the
//! amplifier's volume control applies); mute (−∞ dB) sends idle instead of the music
//! while the track goes on. A pause keeps the device running on idle frames, so it
//! takes effect once the device buffer has played and never ramps.

use super::decoder::dsd::{self, parse_dff, parse_dsf, DsdError, DsdInfo, DsdReader};
use super::decoder::{DecodeError, Decoder, Spec};
use super::dsp::channels::default_mask;
use super::dsp::convert::SampleFormat;
use super::output::{Candidate, StreamHint};
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

/// Marker of the even frames (the first frame of a stream).
pub const MARKER_A: u8 = 0x05;
/// Marker of the odd frames.
pub const MARKER_B: u8 = 0xFA;
/// The DSD idle pattern: silence (balanced bits, zero mean).
pub const IDLE: u8 = 0x69;
/// The 16 DSD bits of a silent frame.
pub const IDLE_PAYLOAD: u16 = 0x6969;
/// DSD bytes per channel in one DoP frame.
pub const BYTES_PER_FRAME: u64 = 2;
/// Idle a DoP stream starts with (ms), so the DAC has locked when the music begins.
pub const PRIME_MS: u64 = 50;
/// Device sample formats that carry DoP, in preference order: 24 bits in a 32-bit
/// container, packed 24-bit, 32-bit integer (both 32-bit layouts are left-justified).
pub const FORMATS: [SampleFormat; 3] = [
    SampleFormat::I24In32,
    SampleFormat::I24Packed,
    SampleFormat::I32,
];
/// Prefix of the status message when a DSD track falls back to PCM conversion
/// (`DoP unavailable: <reason>`).
pub const DOP_UNAVAILABLE: &str = "DoP unavailable";
/// Fallback reason: the output is in shared mode.
pub const REASON_SHARED: &str = "shared mode";
/// Fallback reason: DoP is defined here for DSD64, DSD128 and DSD256 only.
pub const REASON_RATE: &str = "unsupported DSD rate";
/// Fallback reason: the device takes none of the DoP formats at the DoP rate (the
/// same words as WASAPI's own reason).
pub const REASON_FORMAT: &str = "no supported format";

/// Most channels a DSD file has (DSDIFF; DSF stops at 6).
const MAX_CHANNELS: usize = 8;
/// 2^50: a payload sample is (payload + 1) / 2^50.
const PAYLOAD_SCALE: f32 = (1u64 << 50) as f32;

/// The DSD output setting (engine command, persisted by the app).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DsdOutput {
    /// DSD is converted to PCM (88.2 / 176.4 kHz, −6 dB): plays on every output.
    #[default]
    Pcm,
    /// DSD goes out as DoP where possible (exclusive mode, the device takes the DoP
    /// rate), otherwise it is converted to PCM and the reason reported.
    Dop,
}

impl DsdOutput {
    /// Settings key: `pcm` or `dop`.
    pub fn key(self) -> &'static str {
        match self {
            DsdOutput::Pcm => "pcm",
            DsdOutput::Dop => "dop",
        }
    }

    /// The setting for a [`DsdOutput::key`] (case-insensitive).
    pub fn from_key(key: &str) -> Option<DsdOutput> {
        match key.trim().to_ascii_lowercase().as_str() {
            "pcm" => Some(DsdOutput::Pcm),
            "dop" => Some(DsdOutput::Dop),
            _ => None,
        }
    }
}

/// How a DSD track plays, as the engine reports it (`Backend::dsd_path`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsdPath {
    /// The play token of the track.
    pub token: u64,
    /// DSD rate per channel (2 822 400 for DSD64).
    pub dsd_rate: u32,
    pub channels: u16,
    /// DoP; otherwise the DSD is converted to PCM.
    pub dop: bool,
    /// Rate of the frames the engine renders: the DoP rate, or the PCM rate of the
    /// conversion (the device may still resample that in shared mode).
    pub rate: u32,
    /// Why the track is converted although DoP output is on (one of the `REASON_*`
    /// texts or an exclusive-mode reason); `None` when DoP plays or DoP is off.
    pub fallback: Option<&'static str>,
}

impl DsdPath {
    /// `DSD64`, `DSD128`, `DSD256`.
    pub fn name(&self) -> String {
        dsd::dsd_name(self.dsd_rate)
    }

    /// `DSD64 · DoP` or `DSD64 · PCM 88.2 kHz`.
    pub fn label(&self) -> String {
        if self.dop {
            format!("{} · DoP", self.name())
        } else {
            format!("{} · PCM {} kHz", self.name(), khz(self.rate))
        }
    }

    /// `Ok` when the DSD bits reach the device untouched (DoP: no volume, ReplayGain,
    /// EQ, speed or crossfade applies), else the reason for `Bit-perfect: no (…)`.
    pub fn bit_perfect(&self) -> Result<(), &'static str> {
        if self.dop {
            Ok(())
        } else {
            Err("DSD is converted to PCM")
        }
    }

    /// `DoP unavailable: <reason>` for a fallback.
    pub fn notice(&self) -> Option<String> {
        self.fallback.map(|r| format!("{DOP_UNAVAILABLE}: {r}"))
    }
}

/// `88.2`, `176.4`, `96` (kHz with one optional decimal).
fn khz(rate: u32) -> String {
    let tenths = rate / 100;
    if tenths.is_multiple_of(10) {
        format!("{}", tenths / 10)
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

/// The DoP rate (DSD rate / 16) for DSD64, DSD128 and DSD256 of either rate family
/// (44.1 kHz: 176.4 / 352.8 / 705.6 kHz; 48 kHz: 192 / 384 / 768 kHz), else `None`.
pub fn dop_rate(dsd_rate: u32) -> Option<u32> {
    [44_100u32, 48_000].into_iter().find_map(|base| {
        let unit = base * 64;
        let multiple = dsd_rate > 0 && dsd_rate.is_multiple_of(unit);
        (multiple && matches!(dsd_rate / unit, 1 | 2 | 4)).then_some(dsd_rate / 16)
    })
}

/// The frame at `ms` in a stream of `rate` frames per second, rounded down: the
/// arithmetic the engine applies to positions and to a CUE track's `start_ms` /
/// `end_ms`.
pub fn frame_at_ms(ms: u64, rate: u32) -> u64 {
    ms.saturating_mul(u64::from(rate)) / 1000
}

/// The 24-bit DoP word: `marker` above the 16 DSD bits `payload` (older byte high).
pub fn word(marker: u8, payload: u16) -> u32 {
    (u32::from(marker) << 16) | u32::from(payload)
}

/// The engine sample that carries the 16 DSD bits `payload` of one channel in one DoP
/// frame: (payload + 1) · 2⁻⁵⁰, exact in `f32` and far below one step of any PCM
/// format, so a payload that reached a PCM device by mistake would be inaudible. 0.0
/// (silence anywhere in the engine) stands for the idle pattern.
pub fn payload_sample(payload: u16) -> f32 {
    (f32::from(payload) + 1.0) / PAYLOAD_SCALE
}

/// The payload of a payload sample: [`IDLE_PAYLOAD`] for 0.0 and for anything that is
/// not a payload sample (the engine never changes them; nothing else comes out).
pub fn sample_payload(sample: f32) -> u16 {
    let v = sample * PAYLOAD_SCALE;
    // Saturating cast (NaN → 0); the round trip checks it was a whole number.
    let n = v as u32;
    if (1..=0x1_0000).contains(&n) && n as f32 == v {
        u16::try_from(n - 1).unwrap_or(IDLE_PAYLOAD)
    } else {
        IDLE_PAYLOAD
    }
}

/// Writes DoP word `w` as one little-endian device sample of `format` into `dst` (one
/// sample wide): packed 24-bit as it is, 24-in-32 and 32-bit left-justified with a zero
/// low byte. Formats that cannot carry DoP get PCM silence.
fn put_word(w: u32, format: SampleFormat, dst: &mut [u8]) {
    let bytes = match format {
        SampleFormat::I24Packed => w.to_le_bytes(),
        SampleFormat::I24In32 | SampleFormat::I32 => (w << 8).to_le_bytes(),
        SampleFormat::I16 | SampleFormat::F32 => [0; 4],
    };
    for (d, s) in dst.iter_mut().zip(bytes) {
        *d = s;
    }
}

/// Serialises DoP words as device samples of `format` (see [`FORMATS`]); returns the
/// bytes written (whole samples that fit).
pub fn write_words(words: &[u32], format: SampleFormat, out: &mut [u8]) -> usize {
    let bps = format.bytes_per_sample();
    let mut written = 0;
    for (&w, dst) in words.iter().zip(out.chunks_exact_mut(bps)) {
        put_word(w, format, dst);
        written += bps;
    }
    written
}

/// The DoP words in device bytes of `format`; Err for a format that cannot carry DoP
/// or a 32-bit sample whose low byte is not zero.
pub fn read_words(bytes: &[u8], format: SampleFormat) -> Result<Vec<u32>, String> {
    match format {
        SampleFormat::I24Packed => Ok(bytes
            .chunks_exact(3)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], 0]))
            .collect()),
        SampleFormat::I24In32 | SampleFormat::I32 => bytes
            .chunks_exact(4)
            .enumerate()
            .map(|(i, b)| {
                if b[0] == 0 {
                    Ok(u32::from_le_bytes([b[1], b[2], b[3], 0]))
                } else {
                    Err(format!("sample {i}: low byte {:#04x}", b[0]))
                }
            })
            .collect(),
        SampleFormat::I16 | SampleFormat::F32 => Err(format!("{format:?} cannot carry DoP")),
    }
}

/// The DSD bytes per channel (MSB first, time order) in DoP device bytes of `format`,
/// checking the framing: the samples of a frame share their marker, markers are 0x05
/// or 0xFA and alternate from frame to frame (starting with either), 32-bit containers
/// have a zero low byte. Err says what is wrong at which frame.
pub fn unpack(bytes: &[u8], format: SampleFormat, channels: usize) -> Result<Vec<Vec<u8>>, String> {
    let ch = channels.max(1);
    let words = read_words(bytes, format)?;
    let mut out = vec![Vec::with_capacity(words.len() / ch * 2); ch];
    let mut prev = None;
    for (f, frame) in words.chunks(ch).enumerate() {
        if frame.len() < ch {
            return Err(format!("frame {f}: incomplete"));
        }
        let marker = frame.first().map_or(0, |w| (w >> 16) as u8);
        if marker != MARKER_A && marker != MARKER_B {
            return Err(format!("frame {f}: marker {marker:#04x}"));
        }
        if prev == Some(marker) {
            return Err(format!("frame {f}: marker {marker:#04x} repeated"));
        }
        for (c, (&w, dst)) in frame.iter().zip(out.iter_mut()).enumerate() {
            if (w >> 16) as u8 != marker {
                return Err(format!(
                    "frame {f}: channel {c} has marker {:#04x}",
                    w >> 16
                ));
            }
            dst.push((w >> 8) as u8);
            dst.push(w as u8);
        }
        prev = Some(marker);
    }
    Ok(out)
}

/// DoP 1.1 framing state: the marker of the next frame (frames alternate 0x05, 0xFA, …
/// from the first one, which is 0x05) and the channel within it. One packer serves one
/// device stream, so the alternation goes on across buffers, idle and track changes.
#[derive(Clone, Debug)]
pub struct DopPacker {
    channels: usize,
    /// Channel of the next sample within its frame ([`DopPacker::pack_samples`]).
    slot: usize,
    /// The next frame carries [`MARKER_B`].
    odd: bool,
    /// [`DopPacker::push`]: a byte per channel waiting for the next one (odd lengths).
    carry: Option<[u8; MAX_CHANNELS]>,
}

impl DopPacker {
    /// A packer for frames of `channels` channels (1–8).
    pub fn new(channels: usize) -> DopPacker {
        DopPacker {
            channels: channels.clamp(1, MAX_CHANNELS),
            slot: 0,
            odd: false,
            carry: None,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// The marker of the next frame.
    pub fn next_marker(&self) -> u8 {
        if self.odd {
            MARKER_B
        } else {
            MARKER_A
        }
    }

    /// The marker of a new frame; the one after it alternates.
    fn take_marker(&mut self) -> u8 {
        let m = self.next_marker();
        self.odd = !self.odd;
        m
    }

    /// Packs planar DSD bytes (one slice per channel, MSB first, in time order; the
    /// shortest slice sets the length, missing channels are idle) into DoP words
    /// appended to `out`, interleaved one per channel per frame. An odd trailing byte
    /// waits for the next call ([`DopPacker::finish`] ends a stream). Frame-aligned:
    /// do not mix with a [`DopPacker::pack_samples`] call that ended inside a frame.
    pub fn push(&mut self, channel_bytes: &[&[u8]], out: &mut Vec<u32>) {
        let ch = self.channels;
        let n = channel_bytes
            .iter()
            .take(ch)
            .map(|s| s.len())
            .min()
            .unwrap_or(0);
        let byte = |c: usize, i: usize| {
            channel_bytes
                .get(c)
                .and_then(|s| s.get(i))
                .copied()
                .unwrap_or(IDLE)
        };
        if n == 0 {
            return;
        }
        let mut i = 0;
        if let Some(carry) = self.carry.take() {
            let m = self.take_marker();
            for (c, &older) in carry.iter().enumerate().take(ch) {
                out.push(word(m, u16::from_be_bytes([older, byte(c, 0)])));
            }
            i = 1;
        }
        while i + 2 <= n {
            let m = self.take_marker();
            for c in 0..ch {
                out.push(word(m, u16::from_be_bytes([byte(c, i), byte(c, i + 1)])));
            }
            i += 2;
        }
        if i < n {
            let mut carry = [IDLE; MAX_CHANNELS];
            for (c, slot) in carry.iter_mut().enumerate().take(ch) {
                *slot = byte(c, i);
            }
            self.carry = Some(carry);
        }
    }

    /// Ends a stream: a byte left over by [`DopPacker::push`] goes out with an idle
    /// byte after it.
    pub fn finish(&mut self, out: &mut Vec<u32>) {
        if let Some(carry) = self.carry.take() {
            let m = self.take_marker();
            for &older in carry.iter().take(self.channels) {
                out.push(word(m, u16::from_be_bytes([older, IDLE])));
            }
        }
    }

    /// Appends `frames` idle frames (DoP silence) at the current frame boundary; a byte
    /// [`DopPacker::push`] holds back stays held for the next push.
    pub fn idle(&mut self, frames: usize, out: &mut Vec<u32>) {
        for _ in 0..frames {
            let m = self.take_marker();
            for _ in 0..self.channels {
                out.push(word(m, IDLE_PAYLOAD));
            }
        }
    }

    /// The engine path: interleaved payload samples ([`payload_sample`]; 0.0 and
    /// anything else is idle) become device samples of `format` under markers, written
    /// into `out`; returns the bytes written (whole samples that fit). Any split works:
    /// a call may end inside a frame and the next goes on from there.
    pub fn pack_samples(&mut self, samples: &[f32], format: SampleFormat, out: &mut [u8]) -> usize {
        let bps = format.bytes_per_sample();
        let mut written = 0;
        for (&s, dst) in samples.iter().zip(out.chunks_exact_mut(bps)) {
            put_word(word(self.next_marker(), sample_payload(s)), format, dst);
            self.slot += 1;
            if self.slot >= self.channels {
                self.slot = 0;
                self.odd = !self.odd;
            }
            written += bps;
        }
        written
    }
}

/// Uncompressed DSD of a DSF or DSDIFF stream as bytes per channel in time order, MSB
/// first (bit 7 is the earliest sample: DSF's LSB-first bytes are reversed, DSDIFF's
/// are kept), within a region (the whole stream unless [`RawDsdReader::set_range`] or
/// [`RawDsdReader::set_range_ms`] chose one). DST-compressed DSDIFF is rejected
/// ([`DsdError::UnsupportedCompression`]) like the PCM decoder does.
#[derive(Debug)]
pub struct RawDsdReader<R> {
    reader: DsdReader<R>,
    /// The region in bytes per channel: `start..end`.
    start: u64,
    end: u64,
}

impl RawDsdReader<BufReader<File>> {
    /// Opens a DSF or DSDIFF file (by its signature).
    pub fn open(path: &Path) -> Result<RawDsdReader<BufReader<File>>, DsdError> {
        RawDsdReader::new(BufReader::new(File::open(path)?))
    }
}

impl<R: Read + Seek> RawDsdReader<R> {
    /// Parses a DSF or DSDIFF stream (by its signature); reading starts at its first
    /// sound byte.
    pub fn new(mut r: R) -> Result<RawDsdReader<R>, DsdError> {
        r.rewind()?;
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)?;
        let info = match &magic {
            b"FRM8" => parse_dff(&mut r)?,
            _ => parse_dsf(&mut r)?,
        };
        let end = info.bytes_per_channel();
        Ok(RawDsdReader {
            reader: DsdReader::new(r, info),
            start: 0,
            end,
        })
    }

    /// The stream description.
    pub fn info(&self) -> &DsdInfo {
        self.reader.info()
    }

    /// DSD rate per channel.
    pub fn dsd_rate(&self) -> u32 {
        self.info().dsd_rate
    }

    pub fn channels(&self) -> u16 {
        self.info().channels
    }

    /// Bytes per channel in the region (DSF block padding excluded).
    pub fn len(&self) -> u64 {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Restricts reading to bytes `start..end` per channel (clamped to the stream; no
    /// end = to the end) and moves to its start.
    pub fn set_range(&mut self, start: u64, end: Option<u64>) {
        let total = self.info().bytes_per_channel();
        self.end = end.map_or(total, |e| e.min(total));
        self.start = start.min(self.end);
        self.reader.seek(self.start);
    }

    /// [`RawDsdReader::set_range`] for a region in milliseconds (a CUE track's
    /// `start_ms` / `end_ms`), on whole DoP frames: byte `2 ×` [`frame_at_ms`] at the
    /// DoP frame rate, the frames the engine plays for that region.
    pub fn set_range_ms(&mut self, start_ms: u64, end_ms: Option<u64>) {
        let rate = self.dsd_rate() / 16;
        let at = |ms| frame_at_ms(ms, rate).saturating_mul(BYTES_PER_FRAME);
        self.set_range(at(start_ms), end_ms.map(at));
    }

    /// Byte (per channel, from the region start) of the next read.
    pub fn position(&self) -> u64 {
        self.reader.position().saturating_sub(self.start)
    }

    /// Moves to byte `index` of every channel, counted from the region start (clamped
    /// to its end).
    pub fn seek(&mut self, index: u64) {
        self.reader
            .seek(self.start.saturating_add(index).min(self.end));
    }

    /// Reads up to `max_bytes` bytes per channel into `out` (one vector per channel,
    /// resized to the amount read), MSB first. Returns the bytes read per channel; 0 at
    /// the end of the region. A DSF read never crosses a block boundary.
    pub fn read(&mut self, out: &mut [Vec<u8>], max_bytes: usize) -> Result<usize, DsdError> {
        let left = self.end.saturating_sub(self.reader.position());
        let max = usize::try_from(left).unwrap_or(usize::MAX).min(max_bytes);
        let n = self.reader.read(out, max)?;
        if self.info().lsb_first {
            let ch = usize::from(self.channels());
            for o in out.iter_mut().take(ch) {
                for b in o.iter_mut() {
                    *b = b.reverse_bits();
                }
            }
        }
        Ok(n)
    }
}

/// What [`probe`] finds out about a DSD file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsdProbe {
    pub dsd_rate: u32,
    pub channels: u16,
}

/// Rate and channels of an uncompressed DSF / DSDIFF file; `None` for anything else
/// (other formats, DST, broken headers).
pub fn probe(path: &Path) -> Option<DsdProbe> {
    if !dsd::is_dsd_file(path) {
        return None;
    }
    let r = RawDsdReader::open(path).ok()?;
    Some(DsdProbe {
        dsd_rate: r.dsd_rate(),
        channels: r.channels(),
    })
}

/// The exclusive-mode formats a DoP stream may use for a source of `hint` (the DoP
/// rate, the file's channels), in preference order: the exact rate, the file's channel
/// layout (a mono file may also go out on the front pair, copied), each in [`FORMATS`].
/// Nothing else: resampling, remixing, float or 16 bits would destroy the DSD stream.
pub fn candidates(hint: &StreamHint) -> Vec<Candidate> {
    let channels = hint.channels.max(1);
    let mask = if hint.mask.count_ones() == u32::from(channels) {
        hint.mask
    } else {
        default_mask(usize::from(channels))
    };
    let mut layouts = vec![(channels, mask)];
    if channels == 1 {
        layouts.push((2, default_mask(2)));
    }
    layouts
        .into_iter()
        .flat_map(|(channels, mask)| {
            FORMATS.iter().map(move |&format| Candidate {
                rate: hint.rate,
                channels,
                mask,
                format,
            })
        })
        .collect()
}

/// DSD bytes per channel gathered per read call.
const READ_BYTES: usize = 4096;

/// A DSD file as DoP frames for the engine (README §9 formats, Faz 27): rate = DSD rate
/// / 16, one frame per 16 DSD bits, each sample a [`payload_sample`] (an odd last byte
/// gets an idle byte after it). Positions and seeks are exact to the frame, so CUE
/// regions (the engine's `start_ms` / `end_ms`) and gapless joins work as with PCM.
/// The spec says 24 bits (the DoP word) and names the DSD rate as the codec (`DSD64`).
pub struct DopDecoder<R = BufReader<File>> {
    reader: RawDsdReader<R>,
    spec: Spec,
    dsd_rate: u32,
    frames: u64,
    /// Next frame to deliver.
    position: u64,
    /// One read's bytes per channel.
    bufs: Vec<Vec<u8>>,
    /// Bytes per channel gathered for the frames of one `read`.
    stage: Vec<Vec<u8>>,
}

impl DopDecoder {
    /// Opens a DSF / DSDIFF file of a rate DoP supports ([`dop_rate`]).
    pub fn open(path: &Path) -> Result<DopDecoder, DecodeError> {
        let reader = RawDsdReader::open(path).map_err(dsd::decode_error)?;
        DopDecoder::new(reader)
    }
}

impl<R: Read + Seek> DopDecoder<R> {
    /// DoP frames of `reader` (from its region start).
    pub fn new(reader: RawDsdReader<R>) -> Result<DopDecoder<R>, DecodeError> {
        let info = reader.info();
        let dsd_rate = info.dsd_rate;
        let rate = dop_rate(dsd_rate).ok_or_else(|| DecodeError::new("unsupported format"))?;
        let channels = info.channels;
        let spec = Spec {
            rate,
            channels,
            mask: default_mask(channels.into()),
            bits: 24,
            codec: dsd::dsd_name(dsd_rate),
            bitrate_kbps: u32::try_from(u64::from(dsd_rate) * u64::from(channels) / 1000)
                .unwrap_or(u32::MAX),
            lossless: true,
        };
        let ch = usize::from(channels);
        Ok(DopDecoder {
            frames: reader.len().div_ceil(BYTES_PER_FRAME),
            position: 0,
            bufs: vec![Vec::with_capacity(READ_BYTES); ch],
            stage: vec![Vec::new(); ch],
            reader,
            spec,
            dsd_rate,
        })
    }

    /// DSD rate per channel.
    pub fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }
}

impl<R: Read + Seek + Send> Decoder for DopDecoder<R> {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        Some(self.frames)
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let target = frame_at_ms(ms, self.spec.rate).min(self.frames);
        self.reader.seek(target * BYTES_PER_FRAME);
        self.position = target;
        Ok(target)
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = usize::from(self.spec.channels.max(1));
        let left = usize::try_from(self.frames.saturating_sub(self.position)).unwrap_or(usize::MAX);
        let want = (out.len() / ch).min(left);
        if want == 0 {
            return Ok(0);
        }
        let need = want * 2;
        for s in self.stage.iter_mut() {
            s.clear();
        }
        // Gather `need` bytes per channel (DSF reads stop at block boundaries).
        loop {
            let have = self.stage.first().map_or(0, Vec::len);
            if have >= need {
                break;
            }
            let n = self
                .reader
                .read(&mut self.bufs, (need - have).min(READ_BYTES))
                .map_err(dsd::decode_error)?;
            if n == 0 {
                break;
            }
            for (s, b) in self.stage.iter_mut().zip(&self.bufs) {
                s.extend_from_slice(b.get(..n).unwrap_or(b));
            }
        }
        let got = self.stage.first().map_or(0, Vec::len);
        // Short only at the end of the data: an odd last byte is paired with idle.
        let frames = got.div_ceil(2).min(want);
        for (f, frame) in out.chunks_exact_mut(ch).take(frames).enumerate() {
            for (s, slot) in self.stage.iter().zip(frame.iter_mut()) {
                let older = s.get(2 * f).copied().unwrap_or(IDLE);
                let newer = s.get(2 * f + 1).copied().unwrap_or(IDLE);
                *slot = payload_sample(u16::from_be_bytes([older, newer]));
            }
        }
        self.position += frames as u64;
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::decoder::dsd::{write_dff_bits, write_dsf_bits, DffInfoText, DSD64_RATE};
    use std::io::Cursor;
    use SampleFormat::{I24In32, I24Packed, F32, I16, I32};

    fn xorshift(state: &mut u32) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        *state
    }

    /// `channels` streams of `len` pseudo-random DSD bytes (different per channel).
    fn random_dsd(channels: usize, len: usize, seed: u32) -> Vec<Vec<u8>> {
        let mut state = seed;
        (0..channels)
            .map(|_| (0..len).map(|_| xorshift(&mut state) as u8).collect())
            .collect()
    }

    /// Reference framing of `bytes` (planar, MSB first; an odd last byte gets an idle
    /// byte), the first frame marked 0xFA when `first_odd`.
    fn reference(bytes: &[Vec<u8>], first_odd: bool) -> Vec<u32> {
        let len = bytes[0].len();
        let mut out = Vec::new();
        for f in 0..len.div_ceil(2) {
            let m = if (f % 2 == 1) != first_odd {
                MARKER_B
            } else {
                MARKER_A
            };
            for b in bytes {
                let older = b[2 * f];
                let newer = b.get(2 * f + 1).copied().unwrap_or(IDLE);
                out.push(u32::from(m) << 16 | u32::from(older) << 8 | u32::from(newer));
            }
        }
        out
    }

    #[test]
    fn frames_carry_marker_older_byte_newer_byte_per_channel() {
        let left = [0x12u8, 0x34, 0x56, 0x78, 0x9A, 0xBC];
        let right = [0xA1u8, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6];
        let mut p = DopPacker::new(2);
        let mut words = Vec::new();
        p.push(&[&left, &right], &mut words);
        assert_eq!(
            words,
            vec![
                0x05_1234, 0x05_A1B2, // frame 0: marker 0x05 on both channels
                0xFA_5678, 0xFA_C3D4, // frame 1: 0xFA
                0x05_9ABC, 0x05_E5F6, // frame 2: 0x05 again
            ]
        );
        assert_eq!(p.next_marker(), MARKER_B, "the alternation goes on");
        // Device bytes, little-endian: packed 24-bit and the two 32-bit containers.
        let mut packed = [0u8; 6];
        assert_eq!(write_words(&words[..2], I24Packed, &mut packed), 6);
        assert_eq!(packed, [0x34, 0x12, 0x05, 0xB2, 0xA1, 0x05]);
        for f in [I24In32, I32] {
            let mut wide = [0xEEu8; 8];
            assert_eq!(write_words(&words[2..4], f, &mut wide), 8);
            assert_eq!(
                wide,
                [0x00, 0x78, 0x56, 0xFA, 0x00, 0xD4, 0xC3, 0xFA],
                "{f:?}"
            );
        }
        // Formats that cannot carry DoP get silence and are refused when read.
        let mut narrow = [0xEEu8; 4];
        assert_eq!(write_words(&words[..2], I16, &mut narrow), 4);
        assert_eq!(narrow, [0; 4]);
        assert!(read_words(&narrow, I16).is_err());
        assert!(read_words(&[0; 4], F32).is_err());
    }

    #[test]
    fn odd_buffer_sizes_continue_across_calls() {
        for channels in [1usize, 2, 3, 6, 8] {
            let data = random_dsd(channels, 1001, 0xC0FF_EE00 + channels as u32);
            let mut whole = Vec::new();
            let mut p = DopPacker::new(channels);
            let slices: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
            p.push(&slices, &mut whole);
            p.finish(&mut whole);
            assert_eq!(whole, reference(&data, false), "{channels} channels");
            // The same bytes in odd pieces: carries and markers continue.
            let mut pieces = Vec::new();
            let mut q = DopPacker::new(channels);
            let mut at = 0;
            for size in [1usize, 3, 0, 5, 2, 7, 1, 1, 13, 4096].iter().cycle() {
                if at >= 1001 {
                    break;
                }
                let end = (at + size).min(1001);
                let part: Vec<&[u8]> = data.iter().map(|d| &d[at..end]).collect();
                q.push(&part, &mut pieces);
                at = end;
            }
            q.finish(&mut pieces);
            assert_eq!(pieces, whole, "{channels} channels in pieces");
            // An odd stream ends with an idle byte after the last one.
            let last = whole[whole.len() - channels..].to_vec();
            assert!(last.iter().all(|w| w & 0xFF == u32::from(IDLE)));
        }
        // Missing channels are idle; empty pushes change nothing.
        let mut p = DopPacker::new(2);
        let mut words = Vec::new();
        p.push(&[&[0x11, 0x22]], &mut words);
        assert_eq!(words, vec![0x05_1122, 0x05_6969]);
        p.push(&[], &mut words);
        p.push(&[&[], &[]], &mut words);
        p.finish(&mut words);
        assert_eq!(words.len(), 2);
        assert_eq!(p.next_marker(), MARKER_B);
    }

    #[test]
    fn idle_frames_keep_the_alternation() {
        let mut p = DopPacker::new(2);
        let mut words = Vec::new();
        p.push(&[&[0xAA, 0xBB, 0xCC], &[0x01, 0x02, 0x03]], &mut words);
        // The carried byte waits; idle frames in between are their own frames.
        p.idle(3, &mut words);
        p.push(&[&[0xDD], &[0x04]], &mut words);
        assert_eq!(
            words,
            vec![
                0x05_AABB, 0x05_0102, 0xFA_6969, 0xFA_6969, 0x05_6969, 0x05_6969, 0xFA_6969,
                0xFA_6969, 0x05_CCDD, 0x05_0304,
            ]
        );
    }

    #[test]
    fn payload_samples_round_trip_and_stay_inaudible() {
        for p in 0..=u16::MAX {
            let s = payload_sample(p);
            assert_eq!(sample_payload(s), p);
            assert!(s > 0.0 && s < 1.0 / (1u64 << 33) as f32, "{p}: {s}");
        }
        // Silence and anything that is not a payload sample are idle.
        for s in [
            0.0f32,
            -0.0,
            0.5,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            1e-20,
            3.3e-16,
        ] {
            assert_eq!(sample_payload(s), IDLE_PAYLOAD, "{s}");
        }
        // Scaled payloads are other payloads or nothing: the engine never scales them.
        assert_eq!(sample_payload(payload_sample(7) * 0.5), 3);
        assert_eq!(sample_payload(payload_sample(7) * 0.3), IDLE_PAYLOAD);
    }

    #[test]
    fn sample_packing_matches_byte_packing_for_any_split() {
        let data = random_dsd(2, 2000, 99);
        let slices: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
        let mut words = Vec::new();
        DopPacker::new(2).push(&slices, &mut words);
        let samples: Vec<f32> = (0..1000)
            .flat_map(|f| {
                data.iter()
                    .map(move |d| payload_sample(u16::from_be_bytes([d[2 * f], d[2 * f + 1]])))
            })
            .collect();
        for format in FORMATS {
            let bps = format.bytes_per_sample();
            let mut want = vec![0u8; words.len() * bps];
            write_words(&words, format, &mut want);
            // Splits inside frames (odd sample counts) and across calls.
            let mut p = DopPacker::new(2);
            let mut got = vec![0u8; samples.len() * bps];
            let mut at = 0;
            for size in [1usize, 2, 3, 333, 7, 1024].iter().cycle() {
                if at >= samples.len() {
                    break;
                }
                let end = (at + size).min(samples.len());
                let n = p.pack_samples(&samples[at..end], format, &mut got[at * bps..]);
                assert_eq!(n, (end - at) * bps);
                at = end;
            }
            assert_eq!(got, want, "{format:?}");
            assert_eq!(unpack(&got, format, 2).expect("unpack"), data, "{format:?}");
        }
        // Silence (0.0) packs as idle under the running markers.
        let mut p = DopPacker::new(2);
        let mut bytes = [0u8; 16];
        p.pack_samples(&[0.0; 4], I24In32, &mut bytes);
        assert_eq!(
            read_words(&bytes, I24In32).expect("words"),
            vec![0x05_6969, 0x05_6969, 0xFA_6969, 0xFA_6969]
        );
        // The output buffer limits the samples written.
        assert_eq!(p.pack_samples(&[0.0; 4], I24Packed, &mut [0u8; 7]), 6);
    }

    #[test]
    fn unpack_checks_the_framing() {
        let data = random_dsd(2, 8, 5);
        let slices: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
        let mut words = Vec::new();
        DopPacker::new(2).push(&slices, &mut words);
        let bytes = |w: &[u32]| {
            let mut b = vec![0u8; w.len() * 4];
            write_words(w, I24In32, &mut b);
            b
        };
        assert_eq!(unpack(&bytes(&words), I24In32, 2).expect("ok"), data);
        // A stream may start on either marker.
        assert!(unpack(&bytes(&words[2..]), I24In32, 2).is_ok());
        let mut repeated = words.clone();
        repeated[2] = words[0];
        repeated[3] = words[1];
        assert!(unpack(&bytes(&repeated), I24In32, 2)
            .expect_err("repeated")
            .contains("repeated"));
        let mut split = words.clone();
        split[1] ^= 0xFF_0000;
        assert!(unpack(&bytes(&split), I24In32, 2)
            .expect_err("channel")
            .contains("channel 1"));
        let mut pcm = words.clone();
        pcm[0] = 0x12_3456;
        assert!(unpack(&bytes(&pcm), I24In32, 2).is_err());
        let mut low = bytes(&words);
        low[4] = 1;
        assert!(unpack(&low, I24In32, 2)
            .expect_err("low")
            .contains("low byte"));
        assert!(
            unpack(&bytes(&words[..3]), I24In32, 2).is_err(),
            "incomplete frame"
        );
    }

    #[test]
    fn dop_rates_cover_dsd64_to_dsd256_of_both_families() {
        assert_eq!(dop_rate(2_822_400), Some(176_400));
        assert_eq!(dop_rate(5_644_800), Some(352_800));
        assert_eq!(dop_rate(11_289_600), Some(705_600));
        assert_eq!(dop_rate(3_072_000), Some(192_000));
        assert_eq!(dop_rate(6_144_000), Some(384_000));
        assert_eq!(dop_rate(12_288_000), Some(768_000));
        for rate in [0u32, 44_100, 22_579_200, 2_822_400 * 3, 1_411_200] {
            assert_eq!(dop_rate(rate), None, "{rate}");
        }
        assert_eq!(frame_at_ms(1000, 176_400), 176_400);
        assert_eq!(frame_at_ms(7, 176_400), 1234);
        assert_eq!(DsdOutput::default(), DsdOutput::Pcm);
        for m in [DsdOutput::Pcm, DsdOutput::Dop] {
            assert_eq!(DsdOutput::from_key(m.key()), Some(m));
        }
        assert_eq!(DsdOutput::from_key(" DoP "), Some(DsdOutput::Dop));
        assert_eq!(DsdOutput::from_key("native"), None);
    }

    #[test]
    fn paths_are_labelled_for_the_ui() {
        let mut p = DsdPath {
            token: 3,
            dsd_rate: 2_822_400,
            channels: 2,
            dop: true,
            rate: 176_400,
            fallback: None,
        };
        assert_eq!(p.label(), "DSD64 · DoP");
        assert_eq!(p.bit_perfect(), Ok(()));
        assert_eq!(p.notice(), None);
        p.dop = false;
        p.rate = 88_200;
        p.fallback = Some(REASON_SHARED);
        assert_eq!(p.label(), "DSD64 · PCM 88.2 kHz");
        assert_eq!(p.bit_perfect(), Err("DSD is converted to PCM"));
        assert_eq!(p.notice().as_deref(), Some("DoP unavailable: shared mode"));
        p.dsd_rate = 6_144_000;
        p.rate = 96_000;
        assert_eq!(p.label(), "DSD128 · PCM 96 kHz");
    }

    #[test]
    fn candidates_are_the_exact_rate_and_layout_in_24_bit_formats() {
        let stereo = StreamHint {
            rate: 176_400,
            channels: 2,
            mask: 0x3,
            bits: 24,
        };
        let c = candidates(&stereo);
        assert_eq!(
            c.iter().map(|c| c.format).collect::<Vec<_>>(),
            FORMATS.to_vec()
        );
        assert!(c
            .iter()
            .all(|c| (c.rate, c.channels, c.mask) == (176_400, 2, 0x3)));
        // Mono may go out on the front pair; a bad mask becomes the standard one.
        let mono = candidates(&StreamHint {
            rate: 352_800,
            channels: 1,
            mask: 0x3,
            bits: 24,
        });
        assert_eq!(
            mono.iter()
                .map(|c| (c.channels, c.mask))
                .collect::<Vec<_>>(),
            vec![(1, 0x4), (1, 0x4), (1, 0x4), (2, 0x3), (2, 0x3), (2, 0x3)]
        );
    }

    /// Reads everything through `r` in reads of `size` bytes.
    fn read_all<R: Read + Seek>(r: &mut RawDsdReader<R>, size: usize) -> Vec<Vec<u8>> {
        let ch = usize::from(r.channels());
        let mut all = vec![Vec::new(); ch];
        let mut bufs = vec![Vec::new(); ch];
        loop {
            let n = r.read(&mut bufs, size).expect("read");
            if n == 0 {
                break;
            }
            for (a, b) in all.iter_mut().zip(&bufs) {
                assert_eq!(b.len(), n);
                a.extend_from_slice(b);
            }
        }
        all
    }

    #[test]
    fn dsf_bytes_come_out_msb_first_in_time_order() {
        // 2.5 blocks of 4096 bytes per channel, an odd length.
        let data = random_dsd(3, 10_241, 0x5EED);
        let file = write_dsf_bits(&data, 10_241 * 8, DSD64_RATE, None);
        let info = parse_dsf(&mut Cursor::new(&file)).expect("parse");
        assert!(info.lsb_first);
        // On disk: blocks of 4096 bytes per channel, LSB first.
        let at = |block: usize, c: usize, i: usize| {
            file[info.data_offset as usize + (block * 3 + c) * 4096 + i]
        };
        assert_eq!(at(0, 0, 0), data[0][0].reverse_bits());
        assert_eq!(at(0, 2, 5), data[2][5].reverse_bits());
        assert_eq!(at(2, 1, 2048), data[1][10_240].reverse_bits());
        assert_eq!(at(2, 1, 2049), 0, "block padding");
        let mut r = RawDsdReader::new(Cursor::new(&file)).expect("reader");
        assert_eq!(
            (r.dsd_rate(), r.channels(), r.len()),
            (DSD64_RATE, 3, 10_241)
        );
        for size in [1usize, 333, 4096, 5000] {
            r.seek(0);
            assert_eq!(read_all(&mut r, size), data, "reads of {size}");
        }
        // Seek to any byte, then read to the end.
        for byte in [0u64, 1, 4095, 4096, 4097, 10_240, 10_241, 99_999] {
            r.seek(byte);
            let start = (byte as usize).min(10_241);
            assert_eq!(r.position(), start as u64);
            let rest = read_all(&mut r, 777);
            let want: Vec<Vec<u8>> = data.iter().map(|d| d[start..].to_vec()).collect();
            assert_eq!(rest, want, "seek to {byte}");
        }
        // A DSF already stored MSB first (8 bits per sample) is kept as it is.
        let mut msb = write_dsf_bits(&data[..1], 64, DSD64_RATE, None);
        msb[60..64].copy_from_slice(&8u32.to_le_bytes());
        let mut r = RawDsdReader::new(Cursor::new(&msb)).expect("msb");
        assert!(!r.info().lsb_first);
        let first = read_all(&mut r, 4096);
        assert_eq!(
            first[0][..8],
            data[0][..8]
                .iter()
                .map(|b| b.reverse_bits())
                .collect::<Vec<_>>()[..]
        );
    }

    #[test]
    fn dff_bytes_are_deinterleaved_in_time_order() {
        let data = random_dsd(2, 3001, 0xD5D);
        let file = write_dff_bits(&data, DSD64_RATE, DffInfoText::default(), None);
        let mut r = RawDsdReader::new(Cursor::new(&file)).expect("reader");
        assert!(!r.info().lsb_first);
        assert_eq!(r.len(), 3001);
        assert_eq!(read_all(&mut r, 1000), data);
        r.seek(3000);
        assert_eq!(
            read_all(&mut r, 10),
            vec![vec![data[0][3000]], vec![data[1][3000]]]
        );
        // DST stays unsupported, as for the PCM decoder.
        let mut dst = file.clone();
        let pos = dst.windows(4).position(|w| w == b"CMPR").expect("CMPR") + 12;
        dst[pos..pos + 4].copy_from_slice(b"DST ");
        assert!(matches!(
            RawDsdReader::new(Cursor::new(&dst)),
            Err(DsdError::UnsupportedCompression(_))
        ));
        assert!(RawDsdReader::new(Cursor::new(b"RIFF....WAVE")).is_err());
    }

    #[test]
    fn regions_select_whole_dop_frames() {
        let data = random_dsd(2, 352_800, 77); // one second of DSD64
        let file = write_dsf_bits(&data, 352_800 * 8, DSD64_RATE, None);
        let mut r = RawDsdReader::new(Cursor::new(&file)).expect("reader");
        // 7 ms → frame 1234 → byte 2468; 503 ms → frame 88 729 → byte 177 458.
        r.set_range_ms(7, Some(503));
        assert_eq!((r.position(), r.len()), (0, 177_458 - 2468));
        let region = read_all(&mut r, 4096);
        assert_eq!(region[1], data[1][2468..177_458]);
        r.seek(10);
        assert_eq!(read_all(&mut r, 3)[0], data[0][2478..177_458]);
        // Byte ranges are clamped; no end = to the end.
        r.set_range(352_000, Some(9_999_999));
        assert_eq!(r.len(), 800);
        r.set_range(500_000, None);
        assert!(r.is_empty());
        assert_eq!(read_all(&mut r, 10), vec![Vec::<u8>::new(); 2]);
    }

    fn dop_decoder(data: &[Vec<u8>]) -> DopDecoder<Cursor<Vec<u8>>> {
        let file = write_dsf_bits(data, data[0].len() as u64 * 8, DSD64_RATE, None);
        DopDecoder::new(RawDsdReader::new(Cursor::new(file)).expect("reader")).expect("decoder")
    }

    fn decode_all<D: Decoder>(d: &mut D, chunk: usize) -> Vec<f32> {
        let ch = usize::from(d.spec().channels);
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; chunk * ch];
        loop {
            let n = d.read(&mut buf).expect("read");
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n * ch]);
        }
    }

    #[test]
    fn dop_decoder_frames_seek_and_round_trip() {
        let data = random_dsd(2, 9_001, 4242);
        let mut d = dop_decoder(&data);
        assert_eq!(
            d.spec(),
            &Spec {
                rate: 176_400,
                channels: 2,
                mask: 0x3,
                bits: 24,
                codec: "DSD64".into(),
                bitrate_kbps: 5644,
                lossless: true,
            }
        );
        assert_eq!(d.frames(), Some(4501), "an odd byte count rounds up");
        assert_eq!(d.duration_ms(), Some(25));
        let all = decode_all(&mut d, 1000);
        assert_eq!(all.len(), 2 * 4501);
        // DSD → DoP → device bytes → DSD: the source bits, then one idle byte.
        for format in FORMATS {
            let mut bytes = vec![0u8; all.len() * format.bytes_per_sample()];
            DopPacker::new(2).pack_samples(&all, format, &mut bytes);
            let back = unpack(&bytes, format, 2).expect("framing");
            for (b, src) in back.iter().zip(&data) {
                assert_eq!(&b[..9_001], &src[..], "{format:?}");
                assert_eq!(b[9_001], IDLE);
            }
        }
        // Seeks are exact to the frame.
        for ms in [0u64, 1, 13, 25, 99] {
            let at = d.seek(ms).expect("seek");
            assert_eq!(at, frame_at_ms(ms, 176_400).min(4501));
            assert_eq!(decode_all(&mut d, 333), all[2 * at as usize..], "{ms} ms");
        }
        // DSD512 has no DoP rate here.
        let big = write_dsf_bits(&data, 64, 22_579_200, None);
        let r = RawDsdReader::new(Cursor::new(big)).expect("reader");
        assert_eq!(
            DopDecoder::new(r).err().map(|e| e.0),
            Some("unsupported format".into())
        );
    }
}
