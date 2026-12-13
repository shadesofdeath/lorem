//! DSD audio (README §9, "DSD (DSF, DFF)"): DSF and DSDIFF container parsing, a block
//! reader that yields planar per-channel DSD bytes, a DSF writer for test fixtures
//! (with its own 1-bit sigma-delta modulator) and the DSD → PCM converter.
//!
//! Conversion: DSD64 and DSD128 become 88.2 kHz, DSD256 becomes 176.4 kHz (the rare
//! 48 kHz family maps to 96 / 192 kHz), with −6 dB gain and 64-bit float filtering
//! (24-bit quality). The decimator is multi-stage: an 8:1 FIR evaluated with per-byte
//! lookup tables (one 256-entry table per input byte of filter length, so each output
//! costs one table lookup per byte instead of eight multiply-adds), followed by 2:1 FIR
//! stages. Every filter is a Kaiser-windowed sinc low-pass designed for 120 dB rejection
//! of everything that would alias into the output band; the response is flat to
//! 0.34·fs_out (30 kHz at 88.2 kHz) and the last stage fully stops at fs_out/2, where
//! the shaped DSD noise has already risen steeply.
//!
//! [`DsdDecoder`] plays DSF / DSDIFF files through the [`Decoder`] interface. Native
//! DSD output (DoP: the DSD bits themselves in PCM frames) is `audio::dop`.

use super::{DecodeError, Decoder, Spec};
use std::error::Error;
use std::f64::consts::PI;
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// DSD64 sample rate (64 × 44.1 kHz).
pub const DSD64_RATE: u32 = 2_822_400;
/// DSD128 sample rate (128 × 44.1 kHz).
pub const DSD128_RATE: u32 = 5_644_800;
/// DSD256 sample rate (256 × 44.1 kHz).
pub const DSD256_RATE: u32 = 11_289_600;
/// DSF block size per channel used by the writer (and by virtually every DSF file).
pub const DSF_BLOCK_SIZE: usize = 4096;
/// Upper bound for an ID3v2 tag read from a DSD file.
pub const MAX_ID3_LEN: u64 = 64 << 20;
/// Linear output gain of the converter (−6 dB, README §9).
pub const OUTPUT_GAIN: f64 = 0.5;

const STAGE_ATTENUATION_DB: f64 = 120.0;
const PASSBAND_FRACTION: f64 = 0.34;
const MAX_HALF_STAGES: usize = 4;
const MAX_CHANNELS: u32 = 8;
/// Canonical (MSB-first) history fill: alternating bits, a tone at fs/2 that the
/// filters remove completely, so a fresh converter starts from silence.
const IDLE_BYTE: u8 = 0x55;

/// Container type of a DSD file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DsdContainer {
    /// Sony DSF (`.dsf`): little-endian, planar blocks per channel, usually LSB first.
    Dsf,
    /// Philips DSDIFF (`.dff`): big-endian IFF chunks, byte-interleaved, MSB first.
    Dff,
}

/// Stream description returned by [`parse_dsf`] / [`parse_dff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DsdInfo {
    pub container: DsdContainer,
    /// DSD sample (bit) rate per channel, e.g. 2 822 400.
    pub dsd_rate: u32,
    pub channels: u16,
    /// DSD samples (bits) per channel.
    pub samples_per_channel: u64,
    /// File offset of the first sound data byte.
    pub data_offset: u64,
    /// Length of the sound data in bytes (all channels, including DSF block padding),
    /// clamped to what the file actually contains.
    pub data_len: u64,
    /// DSF: bytes per channel per block (4096). DFF: 1 (byte-interleaved).
    pub block_size_per_channel: u32,
    /// True when the first sample in time is bit 0 of each byte (DSF with 1 bit per
    /// sample); false for MSB-first data (DFF, DSF with 8 bits per sample).
    pub lsb_first: bool,
    /// File offset of an ID3v2 tag (DSF metadata pointer, or a DFF `ID3 ` chunk).
    pub id3_offset: Option<u64>,
}

impl DsdInfo {
    /// Playing time in seconds.
    pub fn duration_secs(&self) -> f64 {
        if self.dsd_rate == 0 {
            0.0
        } else {
            self.samples_per_channel as f64 / f64::from(self.dsd_rate)
        }
    }

    /// Valid DSD bytes per channel (DSF padding and partial trailing blocks excluded).
    pub fn bytes_per_channel(&self) -> u64 {
        let ch = u64::from(self.channels.max(1));
        match self.container {
            DsdContainer::Dsf => {
                let bs = u64::from(self.block_size_per_channel.max(1));
                let full_blocks = self.data_len / (bs * ch);
                self.samples_per_channel.div_ceil(8).min(full_blocks * bs)
            }
            DsdContainer::Dff => self.data_len / ch,
        }
    }
}

/// Errors from DSD parsing and conversion.
#[derive(Debug)]
pub enum DsdError {
    /// Underlying I/O failure.
    Io(io::Error),
    /// The file ended inside a header.
    Truncated,
    /// Not a DSF file (missing `DSD ` signature).
    NotDsf,
    /// Not a DSDIFF file (missing `FRM8`/`DSD ` signature).
    NotDff,
    /// A header field is invalid.
    InvalidHeader(&'static str),
    /// Compressed DSD (DST) or another unsupported coding.
    UnsupportedCompression([u8; 4]),
    /// DSD rate not supported (by the container check or by the converter).
    UnsupportedRate(u32),
    /// Channel count of zero or above the supported maximum.
    UnsupportedChannels(u32),
    /// No sound data chunk was found.
    NoAudioData,
    /// An argument does not match the stream (e.g. too few output buffers).
    BadArgument(&'static str),
}

impl fmt::Display for DsdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DsdError::Io(e) => write!(f, "I/O error: {e}"),
            DsdError::Truncated => write!(f, "file is truncated"),
            DsdError::NotDsf => write!(f, "not a DSF file"),
            DsdError::NotDff => write!(f, "not a DSDIFF file"),
            DsdError::InvalidHeader(what) => write!(f, "invalid header: {what}"),
            DsdError::UnsupportedCompression(id) => {
                write!(
                    f,
                    "unsupported DSD compression '{}'",
                    String::from_utf8_lossy(id).trim_end()
                )
            }
            DsdError::UnsupportedRate(rate) => write!(f, "unsupported DSD rate {rate} Hz"),
            DsdError::UnsupportedChannels(n) => write!(f, "unsupported channel count {n}"),
            DsdError::NoAudioData => write!(f, "no DSD sound data"),
            DsdError::BadArgument(what) => write!(f, "bad argument: {what}"),
        }
    }
}

impl Error for DsdError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            DsdError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for DsdError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            DsdError::Truncated
        } else {
            DsdError::Io(e)
        }
    }
}

fn read_array<const N: usize, R: Read>(r: &mut R) -> Result<[u8; N], DsdError> {
    let mut b = [0u8; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn read_u16_be<R: Read>(r: &mut R) -> Result<u16, DsdError> {
    Ok(u16::from_be_bytes(read_array(r)?))
}

fn read_u32_le<R: Read>(r: &mut R) -> Result<u32, DsdError> {
    Ok(u32::from_le_bytes(read_array(r)?))
}

fn read_u32_be<R: Read>(r: &mut R) -> Result<u32, DsdError> {
    Ok(u32::from_be_bytes(read_array(r)?))
}

fn read_u64_le<R: Read>(r: &mut R) -> Result<u64, DsdError> {
    Ok(u64::from_le_bytes(read_array(r)?))
}

fn read_u64_be<R: Read>(r: &mut R) -> Result<u64, DsdError> {
    Ok(u64::from_be_bytes(read_array(r)?))
}

/// Reads until `buf` is full or the stream ends; returns the number of bytes read.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize, DsdError> {
    let mut filled = 0;
    while let Some(rest) = buf.get_mut(filled..) {
        if rest.is_empty() {
            break;
        }
        match r.read(rest) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(DsdError::Io(e)),
        }
    }
    Ok(filled)
}

/// True for a positive multiple of 64 × 44.1 kHz or 64 × 48 kHz.
fn is_dsd_rate(rate: u32) -> bool {
    rate > 0 && (rate.is_multiple_of(DSD64_RATE) || rate.is_multiple_of(3_072_000))
}

/// Display name of a DSD rate: `DSD64`, `DSD128`, `DSD256` (either rate family).
pub fn dsd_name(dsd_rate: u32) -> String {
    let base = if dsd_rate.is_multiple_of(44_100) {
        44_100
    } else {
        48_000
    };
    format!("DSD{}", dsd_rate / base)
}

/// PCM output rate [`DsdToPcm`] uses for `dsd_rate`, or `None` if unsupported:
/// DSD64/128 → 2 × base (88.2 / 96 kHz), DSD256 → 4 × base (176.4 / 192 kHz).
pub fn pcm_rate_for(dsd_rate: u32) -> Option<u32> {
    for base in [44_100u32, 48_000] {
        let unit = base * 64;
        if dsd_rate > 0 && dsd_rate.is_multiple_of(unit) {
            return match dsd_rate / unit {
                1 | 2 => Some(base * 2),
                4 => Some(base * 4),
                _ => None,
            };
        }
    }
    None
}

/// Parses a DSF header (`DSD `, `fmt ` and `data` chunks). The reader is left at an
/// unspecified position.
pub fn parse_dsf<R: Read + Seek>(r: &mut R) -> Result<DsdInfo, DsdError> {
    let file_len = r.seek(SeekFrom::End(0))?;
    r.rewind()?;
    if &read_array::<4, _>(r)? != b"DSD " {
        return Err(DsdError::NotDsf);
    }
    if read_u64_le(r)? != 28 {
        return Err(DsdError::InvalidHeader("DSD chunk size"));
    }
    let _total_size = read_u64_le(r)?;
    let metadata = read_u64_le(r)?;
    if &read_array::<4, _>(r)? != b"fmt " {
        return Err(DsdError::InvalidHeader("missing fmt chunk"));
    }
    let fmt_size = read_u64_le(r)?;
    if fmt_size < 52 {
        return Err(DsdError::InvalidHeader("fmt chunk size"));
    }
    let _version = read_u32_le(r)?;
    if read_u32_le(r)? != 0 {
        return Err(DsdError::UnsupportedCompression(*b"?   "));
    }
    let _channel_type = read_u32_le(r)?;
    let channels = read_u32_le(r)?;
    if channels == 0 || channels > 6 {
        return Err(DsdError::UnsupportedChannels(channels));
    }
    let rate = read_u32_le(r)?;
    if !is_dsd_rate(rate) {
        return Err(DsdError::UnsupportedRate(rate));
    }
    let lsb_first = match read_u32_le(r)? {
        1 => true,
        8 => false,
        _ => return Err(DsdError::InvalidHeader("bits per sample")),
    };
    let samples = read_u64_le(r)?;
    let block = read_u32_le(r)?;
    if block == 0 {
        return Err(DsdError::InvalidHeader("block size"));
    }
    let data_header = 28u64
        .checked_add(fmt_size)
        .ok_or(DsdError::InvalidHeader("fmt chunk size"))?;
    r.seek(SeekFrom::Start(data_header))?;
    if &read_array::<4, _>(r)? != b"data" {
        return Err(DsdError::InvalidHeader("missing data chunk"));
    }
    let data_size = read_u64_le(r)?;
    if data_size < 12 {
        return Err(DsdError::InvalidHeader("data chunk size"));
    }
    let data_offset = data_header + 12;
    let data_len = (data_size - 12).min(file_len.saturating_sub(data_offset));
    let id3_offset = (metadata != 0 && metadata < file_len).then_some(metadata);
    Ok(DsdInfo {
        container: DsdContainer::Dsf,
        dsd_rate: rate,
        channels: channels as u16,
        samples_per_channel: samples,
        data_offset,
        data_len,
        block_size_per_channel: block,
        lsb_first,
        id3_offset,
    })
}

/// Properties collected from a DSDIFF `PROP` chunk.
struct DffProps {
    rate: Option<u32>,
    channels: Option<u16>,
    compression: [u8; 4],
}

/// Parses a DSDIFF (`FRM8`/`DSD `) header: `PROP`/`SND ` → `FS  `, `CHNL`, `CMPR`
/// (`DSD ` only; DST is rejected) and the `DSD ` sound chunk; an `ID3 ` chunk is
/// reported in `id3_offset`. Unknown chunks are skipped (with IFF pad bytes).
pub fn parse_dff<R: Read + Seek>(r: &mut R) -> Result<DsdInfo, DsdError> {
    let file_len = r.seek(SeekFrom::End(0))?;
    r.rewind()?;
    if &read_array::<4, _>(r)? != b"FRM8" {
        return Err(DsdError::NotDff);
    }
    let form_size = read_u64_be(r)?;
    if &read_array::<4, _>(r)? != b"DSD " {
        return Err(DsdError::NotDff);
    }
    let end = 12u64.saturating_add(form_size).min(file_len);
    let mut props = DffProps {
        rate: None,
        channels: None,
        compression: *b"DSD ",
    };
    let mut sound: Option<(u64, u64)> = None;
    let mut id3 = None;
    let mut pos = 16u64;
    while pos.saturating_add(12) <= end {
        r.seek(SeekFrom::Start(pos))?;
        let id = read_array::<4, _>(r)?;
        let size = read_u64_be(r)?;
        let body = pos + 12;
        match &id {
            b"PROP" => parse_dff_prop(r, body, size.min(end - body), &mut props)?,
            b"DSD " => sound = Some((body, size)),
            b"DST " => return Err(DsdError::UnsupportedCompression(*b"DST ")),
            b"ID3 " => id3 = Some(body),
            _ => {}
        }
        let Some(next) = body.checked_add(size).and_then(|v| v.checked_add(size & 1)) else {
            break;
        };
        pos = next;
    }
    if &props.compression != b"DSD " {
        return Err(DsdError::UnsupportedCompression(props.compression));
    }
    let rate = props
        .rate
        .ok_or(DsdError::InvalidHeader("missing FS chunk"))?;
    if !is_dsd_rate(rate) {
        return Err(DsdError::UnsupportedRate(rate));
    }
    let channels = props
        .channels
        .ok_or(DsdError::InvalidHeader("missing CHNL chunk"))?;
    if channels == 0 || u32::from(channels) > MAX_CHANNELS {
        return Err(DsdError::UnsupportedChannels(channels.into()));
    }
    let (data_offset, size) = sound.ok_or(DsdError::NoAudioData)?;
    let data_len = size.min(file_len.saturating_sub(data_offset));
    Ok(DsdInfo {
        container: DsdContainer::Dff,
        dsd_rate: rate,
        channels,
        samples_per_channel: data_len / u64::from(channels) * 8,
        data_offset,
        data_len,
        block_size_per_channel: 1,
        lsb_first: false,
        id3_offset: id3,
    })
}

fn parse_dff_prop<R: Read + Seek>(
    r: &mut R,
    body: u64,
    size: u64,
    props: &mut DffProps,
) -> Result<(), DsdError> {
    if size < 4 {
        return Err(DsdError::InvalidHeader("PROP chunk size"));
    }
    r.seek(SeekFrom::Start(body))?;
    if &read_array::<4, _>(r)? != b"SND " {
        return Ok(());
    }
    let end = body + size;
    let mut pos = body + 4;
    while pos.saturating_add(12) <= end {
        r.seek(SeekFrom::Start(pos))?;
        let id = read_array::<4, _>(r)?;
        let len = read_u64_be(r)?;
        match &id {
            b"FS  " if len >= 4 => props.rate = Some(read_u32_be(r)?),
            b"CHNL" if len >= 2 => props.channels = Some(read_u16_be(r)?),
            b"CMPR" if len >= 4 => props.compression = read_array::<4, _>(r)?,
            b"FS  " | b"CHNL" | b"CMPR" => {
                return Err(DsdError::InvalidHeader("PROP sub-chunk size"))
            }
            _ => {}
        }
        let Some(next) = (pos + 12)
            .checked_add(len)
            .and_then(|v| v.checked_add(len & 1))
        else {
            break;
        };
        pos = next;
    }
    Ok(())
}

/// Reads the raw ID3v2 tag (header + frames, plus footer if flagged) at
/// `info.id3_offset`. Returns `None` when there is no offset or no valid ID3v2 header
/// there; the size is limited to the file and to [`MAX_ID3_LEN`].
pub fn read_dsf_id3<R: Read + Seek>(
    r: &mut R,
    info: &DsdInfo,
) -> Result<Option<Vec<u8>>, DsdError> {
    let Some(offset) = info.id3_offset else {
        return Ok(None);
    };
    let file_len = r.seek(SeekFrom::End(0))?;
    if offset >= file_len {
        return Ok(None);
    }
    r.seek(SeekFrom::Start(offset))?;
    let mut header = [0u8; 10];
    if read_full(r, &mut header)? < header.len() {
        return Ok(None);
    }
    let [i, d, three, _major, _minor, flags, s0, s1, s2, s3] = header;
    if [i, d, three] != *b"ID3" || [s0, s1, s2, s3].iter().any(|&b| b & 0x80 != 0) {
        return Ok(None);
    }
    let size = (u64::from(s0) << 21) | (u64::from(s1) << 14) | (u64::from(s2) << 7) | u64::from(s3);
    let footer = if flags & 0x10 != 0 { 10 } else { 0 };
    let total = (10 + size + footer).min(file_len - offset).min(MAX_ID3_LEN);
    let mut tag = vec![0u8; usize::try_from(total).unwrap_or(0)];
    for (dst, src) in tag.iter_mut().zip(header) {
        *dst = src;
    }
    let got = match tag.get_mut(10..) {
        Some(rest) => read_full(r, rest)?,
        None => 0,
    };
    tag.truncate(10 + got);
    Ok(Some(tag))
}

/// Splits byte-interleaved DSDIFF sound data (`c0 c1 … c0 c1 …`) into one vector per
/// channel. Each `out` vector is cleared first; a trailing partial frame is ignored and
/// channels without an output vector are dropped.
pub fn deinterleave_dff(bytes: &[u8], channels: usize, out: &mut [Vec<u8>]) {
    for o in out.iter_mut() {
        o.clear();
    }
    if channels == 0 {
        return;
    }
    for frame in bytes.chunks_exact(channels) {
        for (o, &b) in out.iter_mut().zip(frame) {
            o.push(b);
        }
    }
}

/// Sequential reader of DSD sound data as planar per-channel bytes for
/// [`DsdToPcm::process`]. Handles DSF block layout (and its zero padding) and DFF byte
/// interleaving. Wrap files in a `BufReader`.
#[derive(Debug)]
pub struct DsdReader<R> {
    inner: R,
    info: DsdInfo,
    pos: u64,
    raw: Vec<u8>,
}

impl<R: Read + Seek> DsdReader<R> {
    /// A reader positioned at the start of the sound data.
    pub fn new(inner: R, info: DsdInfo) -> Self {
        Self {
            inner,
            info,
            pos: 0,
            raw: Vec::new(),
        }
    }

    /// The stream description.
    pub fn info(&self) -> &DsdInfo {
        &self.info
    }

    /// Gives back the underlying reader.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Index (per channel) of the next byte to be read.
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Moves to byte `index` of every channel (8 DSD samples per byte), clamped to the
    /// end. Reset the converter after seeking.
    pub fn seek(&mut self, index: u64) {
        self.pos = index.min(self.info.bytes_per_channel());
    }

    /// Reads up to `max_bytes` bytes per channel into `out` (one vector per channel,
    /// resized to the amount read). Returns the bytes read per channel; 0 at the end.
    /// A DSF read never crosses a block boundary.
    pub fn read(&mut self, out: &mut [Vec<u8>], max_bytes: usize) -> Result<usize, DsdError> {
        let ch = usize::from(self.info.channels);
        if ch == 0 || out.len() < ch {
            return Err(DsdError::BadArgument(
                "one output buffer per channel is required",
            ));
        }
        let remaining = self.info.bytes_per_channel().saturating_sub(self.pos);
        let mut n = remaining.min(max_bytes as u64);
        match self.info.container {
            DsdContainer::Dsf => {
                let bs = u64::from(self.info.block_size_per_channel.max(1));
                let block = self.pos / bs;
                let within = self.pos % bs;
                n = n.min(bs - within);
                let want = usize::try_from(n).unwrap_or(0);
                let mut got = want;
                for (c, o) in out.iter_mut().take(ch).enumerate() {
                    let offset = block
                        .checked_mul(ch as u64)
                        .and_then(|v| v.checked_add(c as u64))
                        .and_then(|v| v.checked_mul(bs))
                        .and_then(|v| v.checked_add(within))
                        .and_then(|v| v.checked_add(self.info.data_offset))
                        .ok_or(DsdError::Truncated)?;
                    self.inner.seek(SeekFrom::Start(offset))?;
                    o.resize(want, 0);
                    got = got.min(read_full(&mut self.inner, o)?);
                }
                for o in out.iter_mut().take(ch) {
                    o.truncate(got);
                }
                self.pos += got as u64;
                Ok(got)
            }
            DsdContainer::Dff => {
                let offset = self
                    .pos
                    .checked_mul(ch as u64)
                    .and_then(|v| v.checked_add(self.info.data_offset))
                    .ok_or(DsdError::Truncated)?;
                self.inner.seek(SeekFrom::Start(offset))?;
                self.raw.resize(usize::try_from(n).unwrap_or(0) * ch, 0);
                let got = read_full(&mut self.inner, &mut self.raw)? / ch;
                deinterleave_dff(self.raw.get(..got * ch).unwrap_or(&[]), ch, out);
                self.pos += got as u64;
                Ok(got)
            }
        }
    }
}

fn bessel_i0(x: f64) -> f64 {
    let half = x / 2.0;
    let mut sum = 1.0;
    let mut term = 1.0;
    for k in 1..500 {
        let f = half / f64::from(k);
        term *= f * f;
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// Kaiser window design: (number of taps, beta) for `atten_db` rejection over a
/// transition band of `transition` (as a fraction of the sample rate).
fn kaiser_design(atten_db: f64, transition: f64) -> (usize, f64) {
    let beta = if atten_db > 50.0 {
        0.1102 * (atten_db - 8.7)
    } else if atten_db >= 21.0 {
        0.5842 * (atten_db - 21.0).powf(0.4) + 0.07886 * (atten_db - 21.0)
    } else {
        0.0
    };
    let taps = ((atten_db - 7.95) / (14.36 * transition.max(1e-4))).ceil() as usize + 1;
    (taps.max(3), beta)
}

/// Symmetric Kaiser-windowed sinc low-pass with cutoff `cutoff` (fraction of the
/// sample rate) and unity DC gain.
fn kaiser_lowpass(taps: usize, cutoff: f64, beta: f64) -> Vec<f64> {
    let m = taps.saturating_sub(1).max(1) as f64;
    let norm = bessel_i0(beta);
    let mut h: Vec<f64> = (0..taps)
        .map(|i| {
            let t = i as f64 - m / 2.0;
            let sinc = if t.abs() < 1e-9 {
                2.0 * cutoff
            } else {
                (2.0 * PI * cutoff * t).sin() / (PI * t)
            };
            let r = 2.0 * i as f64 / m - 1.0;
            sinc * bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / norm
        })
        .collect();
    let sum: f64 = h.iter().sum();
    if sum.abs() > 1e-12 {
        for v in h.iter_mut() {
            *v /= sum;
        }
    }
    h
}

/// Per-channel filter state.
#[derive(Clone, Debug)]
struct ChannelState {
    /// Mirrored ring of the last `k` input bytes (canonical MSB-first), `2k` long.
    bytes: Vec<u8>,
    byte_pos: usize,
    /// Mirrored ring per 2:1 stage, `2 · taps` long.
    stages: Vec<Vec<f64>>,
    stage_pos: [usize; MAX_HALF_STAGES],
}

/// DSD → PCM converter (multi-stage FIR decimator, −6 dB, `f32` output).
#[derive(Clone, Debug)]
pub struct DsdToPcm {
    dsd_rate: u32,
    out_rate: u32,
    channels: usize,
    /// First stage: `k` tables, table `j` holds the contribution of byte `m - j`.
    lut: Vec<[f64; 256]>,
    /// 2:1 stages (symmetric taps).
    stages: Vec<Vec<f64>>,
    /// Inputs pending in each 2:1 stage (0 or 1), shared by all channels.
    phases: [u8; MAX_HALF_STAGES],
    state: Vec<ChannelState>,
    /// False until the first bytes after `new`/`reset` have primed the history.
    primed: bool,
}

impl DsdToPcm {
    /// A converter for `channels` (1..=8) channels at `dsd_rate` (DSD64/128/256, either
    /// rate family). Designs the filters, so call it outside the real-time path.
    pub fn new(dsd_rate: u32, channels: usize) -> Result<Self, DsdError> {
        if channels == 0 || channels > MAX_CHANNELS as usize {
            return Err(DsdError::UnsupportedChannels(
                u32::try_from(channels).unwrap_or(u32::MAX),
            ));
        }
        let out_rate = pcm_rate_for(dsd_rate).ok_or(DsdError::UnsupportedRate(dsd_rate))?;
        let half_stages = ((dsd_rate / out_rate) / 8).trailing_zeros() as usize;
        let f_pass = PASSBAND_FRACTION * f64::from(out_rate);
        let f_stop = 0.5 * f64::from(out_rate);

        // 8:1 stage at the DSD rate: protect everything that folds into [0, f_stop].
        let fs0 = f64::from(dsd_rate);
        let stop0 = fs0 / 8.0 - f_stop;
        let (taps0, beta0) = kaiser_design(STAGE_ATTENUATION_DB, (stop0 - f_pass) / fs0);
        let k = taps0.div_ceil(8).max(2);
        let h0 = kaiser_lowpass(8 * k, (f_pass + stop0) / 2.0 / fs0, beta0);
        let lut = h0
            .chunks_exact(8)
            .map(|taps| {
                let mut table = [0.0f64; 256];
                for (byte, slot) in table.iter_mut().enumerate() {
                    *slot = taps
                        .iter()
                        .enumerate()
                        .map(|(bit, &h)| if (byte >> bit) & 1 == 1 { h } else { -h })
                        .sum();
                }
                table
            })
            .collect();

        // 2:1 stages; the last one stops at the output Nyquist frequency.
        let mut rate = fs0 / 8.0;
        let mut stages = Vec::with_capacity(half_stages);
        for s in 0..half_stages {
            let out = rate / 2.0;
            let stop = if s + 1 == half_stages {
                f_stop
            } else {
                out - f_stop
            };
            let (taps, beta) = kaiser_design(STAGE_ATTENUATION_DB, (stop - f_pass) / rate);
            stages.push(kaiser_lowpass(taps | 1, (f_pass + stop) / 2.0 / rate, beta));
            rate = out;
        }
        let state = (0..channels)
            .map(|_| ChannelState {
                bytes: vec![IDLE_BYTE; 2 * k],
                byte_pos: 0,
                stages: stages.iter().map(|h| vec![0.0; 2 * h.len()]).collect(),
                stage_pos: [0; MAX_HALF_STAGES],
            })
            .collect();
        Ok(Self {
            dsd_rate,
            out_rate,
            channels,
            lut,
            stages,
            phases: [0; MAX_HALF_STAGES],
            state,
            primed: false,
        })
    }

    /// PCM output sample rate (88 200 for DSD64/128, 176 400 for DSD256).
    pub fn output_rate(&self) -> u32 {
        self.out_rate
    }

    /// DSD input rate.
    pub fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }

    /// Channel count.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// DSD bytes per channel consumed for each output frame.
    pub fn bytes_per_frame(&self) -> u64 {
        u64::from(self.dsd_rate / self.out_rate.max(1) / 8).max(1)
    }

    /// Output frames after which the output no longer depends on what came before (the
    /// span of all filter stages): starting [`DsdToPcm::reset`] at a frame boundary this
    /// many frames early reproduces continuous decoding exactly.
    pub fn history_frames(&self) -> u64 {
        let mut bytes = self.lut.len() as u64;
        for (s, taps) in self.stages.iter().enumerate() {
            // Stage `s` takes one input per 2^s DSD bytes.
            bytes += (taps.len() as u64) << s;
        }
        bytes.div_ceil(self.bytes_per_frame()) + 1
    }

    /// Converts one slice of planar DSD bytes per channel (all slices the same length;
    /// extra bytes of longer slices are ignored, missing channels yield silence) and
    /// appends interleaved `f32` frames at [`DsdToPcm::output_rate`] to `out`. With
    /// `lsb_first` the first sample of each byte is bit 0 (DSF), otherwise bit 7.
    /// Does not allocate except to grow `out`.
    pub fn process(&mut self, channel_bytes: &[&[u8]], lsb_first: bool, out: &mut Vec<f32>) {
        let nch = self.channels;
        let n_bytes = channel_bytes
            .iter()
            .take(nch)
            .map(|s| s.len())
            .min()
            .unwrap_or(0);
        if n_bytes == 0 {
            return;
        }
        let mut end_phases = self.phases;
        let mut n_out = n_bytes;
        for p in end_phases.iter_mut().take(self.stages.len()) {
            let pending = usize::from(*p) + n_out;
            n_out = pending / 2;
            *p = (pending % 2) as u8;
        }
        let base = out.len();
        out.resize(base + n_out * nch, 0.0);
        if !self.primed {
            // A stream that starts with a zero-mean idle pattern (e.g. 0x69 silence)
            // gets that pattern as its past, so the filters start in steady state
            // instead of producing an onset transient.
            for (st, bytes) in self.state.iter_mut().zip(channel_bytes) {
                if let Some(&first) = bytes.first() {
                    let first = if lsb_first {
                        first.reverse_bits()
                    } else {
                        first
                    };
                    if first.count_ones() == 4 {
                        st.bytes.fill(first);
                    }
                }
            }
            self.primed = true;
        }
        let k = self.lut.len();
        for (c, bytes) in channel_bytes.iter().take(nch).enumerate() {
            let Some(st) = self.state.get_mut(c) else {
                continue;
            };
            let mut phases = self.phases;
            let mut idx = 0usize;
            for &raw in bytes.iter().take(n_bytes) {
                let byte = if lsb_first { raw.reverse_bits() } else { raw };
                // 8:1 stage via the byte tables.
                if let Some(slot) = st.bytes.get_mut(st.byte_pos) {
                    *slot = byte;
                }
                if let Some(slot) = st.bytes.get_mut(st.byte_pos + k) {
                    *slot = byte;
                }
                st.byte_pos = (st.byte_pos + 1) % k;
                let mut v: f64 = match st.bytes.get(st.byte_pos..st.byte_pos + k) {
                    Some(window) => self
                        .lut
                        .iter()
                        .zip(window.iter().rev())
                        .map(|(table, &b)| table.get(usize::from(b)).copied().unwrap_or(0.0))
                        .sum(),
                    None => 0.0,
                };
                // 2:1 stages.
                let mut ready = true;
                for (((taps, ring), pos), phase) in self
                    .stages
                    .iter()
                    .zip(st.stages.iter_mut())
                    .zip(st.stage_pos.iter_mut())
                    .zip(phases.iter_mut())
                {
                    let len = taps.len();
                    if let Some(slot) = ring.get_mut(*pos) {
                        *slot = v;
                    }
                    if let Some(slot) = ring.get_mut(*pos + len) {
                        *slot = v;
                    }
                    *pos = (*pos + 1) % len;
                    *phase += 1;
                    if *phase < 2 {
                        ready = false;
                        break;
                    }
                    *phase = 0;
                    v = ring
                        .get(*pos..*pos + len)
                        .map_or(0.0, |w| w.iter().zip(taps).map(|(a, b)| a * b).sum());
                }
                if ready {
                    if let Some(o) = out.get_mut(base + idx * nch + c) {
                        *o = (v * OUTPUT_GAIN) as f32;
                    }
                    idx += 1;
                }
            }
        }
        self.phases = end_phases;
    }

    /// Clears the filter history (use after seeking).
    pub fn reset(&mut self) {
        for st in self.state.iter_mut() {
            st.bytes.fill(IDLE_BYTE);
            st.byte_pos = 0;
            for ring in st.stages.iter_mut() {
                ring.fill(0.0);
            }
            st.stage_pos = [0; MAX_HALF_STAGES];
        }
        self.phases = [0; MAX_HALF_STAGES];
        self.primed = false;
    }
}

/// Second-order 1-bit sigma-delta modulator (NTF = (1 − z⁻¹)², STF = z⁻¹) for test
/// fixtures. `pcm` is mono audio already at the DSD rate; the result is packed MSB
/// first (the first sample is bit 7 of byte 0), padded to whole bytes by modulating
/// silence. Input is clamped to ±1 (stable up to about ±0.8; DSD's 0 dB reference is
/// 0.5).
pub fn sigma_delta_modulate(pcm: &[f32]) -> Vec<u8> {
    let n_bytes = pcm.len().div_ceil(8);
    let mut out = Vec::with_capacity(n_bytes);
    let (mut i1, mut i2) = (0.0f64, 0.0f64);
    let mut samples = pcm.iter();
    for _ in 0..n_bytes {
        let mut byte = 0u8;
        for _ in 0..8 {
            let x = samples.next().map_or(0.0, |&v| {
                if v.is_nan() {
                    0.0
                } else {
                    f64::from(v).clamp(-1.0, 1.0)
                }
            });
            let bit = i2 >= 0.0;
            let y = if bit { 1.0 } else { -1.0 };
            i1 = (i1 + x - y).clamp(-16.0, 16.0);
            i2 = (i2 + i1 - y).clamp(-64.0, 64.0);
            byte = (byte << 1) | u8::from(bit);
        }
        out.push(byte);
    }
    out
}

/// DSF writer for test fixtures: modulates each channel (mono PCM at `dsd_rate`) with
/// [`sigma_delta_modulate`] and writes a DSF file with 1 bit per sample (LSB first),
/// 4096-byte blocks and zero padding. Shorter channels are padded with silence.
pub fn write_dsf(channels_pcm_at_dsd_rate: &[Vec<f32>], dsd_rate: u32) -> Vec<u8> {
    write_dsf_with_id3(channels_pcm_at_dsd_rate, dsd_rate, None)
}

/// [`write_dsf`] with an optional raw ID3v2 tag appended and referenced by the
/// metadata pointer.
pub fn write_dsf_with_id3(
    channels_pcm_at_dsd_rate: &[Vec<f32>],
    dsd_rate: u32,
    id3: Option<&[u8]>,
) -> Vec<u8> {
    let samples = channels_pcm_at_dsd_rate
        .iter()
        .map(Vec::len)
        .max()
        .unwrap_or(0);
    let streams: Vec<Vec<u8>> = channels_pcm_at_dsd_rate
        .iter()
        .map(|pcm| {
            let mut padded = pcm.clone();
            padded.resize(samples, 0.0);
            sigma_delta_modulate(&padded)
        })
        .collect();
    write_dsf_bits(&streams, samples as u64, dsd_rate, id3)
}

/// DSF writer for exact DSD data (test fixtures): each channel's bytes MSB first (bit 7
/// of byte 0 is the earliest sample), stored LSB first (1 bit per sample) in 4096-byte
/// blocks with zero padding, `samples_per_channel` in the header, an optional raw
/// ID3v2 tag at the metadata pointer. Shorter channels are padded with zero bytes.
pub fn write_dsf_bits(
    channels_msb: &[Vec<u8>],
    samples_per_channel: u64,
    dsd_rate: u32,
    id3: Option<&[u8]>,
) -> Vec<u8> {
    let ch = channels_msb.len();
    let bytes_per_channel = channels_msb.iter().map(Vec::len).max().unwrap_or(0);
    let blocks = bytes_per_channel.div_ceil(DSF_BLOCK_SIZE);
    let data_len = blocks * DSF_BLOCK_SIZE * ch;
    let streams: Vec<Vec<u8>> = channels_msb
        .iter()
        .map(|bytes| bytes.iter().map(|b| b.reverse_bits()).collect())
        .collect();
    let meta = id3.unwrap_or(&[]);
    let header_len = 28 + 52 + 12;
    let total = (header_len + data_len + meta.len()) as u64;
    let metadata_offset = if id3.is_some() {
        (header_len + data_len) as u64
    } else {
        0
    };
    let channel_type: u32 = match ch {
        5 => 6,
        6 => 7,
        n => n as u32,
    };
    let mut out = Vec::with_capacity(header_len + data_len + meta.len());
    out.extend_from_slice(b"DSD ");
    out.extend_from_slice(&28u64.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&metadata_offset.to_le_bytes());
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&52u64.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // format version
    out.extend_from_slice(&0u32.to_le_bytes()); // DSD raw
    out.extend_from_slice(&channel_type.to_le_bytes());
    out.extend_from_slice(&(ch as u32).to_le_bytes());
    out.extend_from_slice(&dsd_rate.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // bits per sample: LSB first
    out.extend_from_slice(&samples_per_channel.to_le_bytes());
    out.extend_from_slice(&(DSF_BLOCK_SIZE as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // reserved
    out.extend_from_slice(b"data");
    out.extend_from_slice(&((12 + data_len) as u64).to_le_bytes());
    for b in 0..blocks {
        for stream in &streams {
            let start = (b * DSF_BLOCK_SIZE).min(stream.len());
            let end = (start + DSF_BLOCK_SIZE).min(stream.len());
            let chunk = stream.get(start..end).unwrap_or(&[]);
            out.extend_from_slice(chunk);
            out.extend(std::iter::repeat_n(0u8, DSF_BLOCK_SIZE - chunk.len()));
        }
    }
    out.extend_from_slice(meta);
    out
}

/// Text fields of a DSDIFF `DIIN` chunk written by [`write_dff`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DffInfoText<'a> {
    /// `DIAR` (artist).
    pub artist: Option<&'a str>,
    /// `DITI` (title).
    pub title: Option<&'a str>,
}

/// DSDIFF writer for test fixtures: modulates each channel (mono PCM at `dsd_rate`)
/// with [`sigma_delta_modulate`] and writes an uncompressed (`DSD `) file, byte
/// interleaved, MSB first, with an optional `DIIN` chunk and an optional raw ID3v2 tag
/// in an `ID3 ` chunk at the end. Shorter channels are padded with silence.
pub fn write_dff(
    channels_pcm_at_dsd_rate: &[Vec<f32>],
    dsd_rate: u32,
    text: DffInfoText<'_>,
    id3: Option<&[u8]>,
) -> Vec<u8> {
    let streams: Vec<Vec<u8>> = channels_pcm_at_dsd_rate
        .iter()
        .map(|pcm| sigma_delta_modulate(pcm))
        .collect();
    write_dff_bits(&streams, dsd_rate, text, id3)
}

/// DSDIFF writer for exact DSD data (test fixtures): each channel's bytes MSB first,
/// written byte-interleaved into an uncompressed (`DSD `) sound chunk, with the same
/// optional `DIIN` and `ID3 ` chunks as [`write_dff`]. Shorter channels are padded with
/// the idle pattern.
pub fn write_dff_bits(
    channels_msb: &[Vec<u8>],
    dsd_rate: u32,
    text: DffInfoText<'_>,
    id3: Option<&[u8]>,
) -> Vec<u8> {
    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(13 + body.len());
        v.extend_from_slice(id);
        v.extend_from_slice(&(body.len() as u64).to_be_bytes());
        v.extend_from_slice(body);
        if body.len() % 2 == 1 {
            v.push(0);
        }
        v
    }
    let streams = channels_msb;
    let n = streams.iter().map(Vec::len).max().unwrap_or(0);
    let mut audio = Vec::with_capacity(n * streams.len());
    for i in 0..n {
        for s in streams {
            audio.push(s.get(i).copied().unwrap_or(IDLE_BYTE));
        }
    }
    let ch = streams.len();
    let mut prop = b"SND ".to_vec();
    prop.extend(chunk(b"FS  ", &dsd_rate.to_be_bytes()));
    let mut chnl = (ch as u16).to_be_bytes().to_vec();
    for i in 0..ch {
        let id: [u8; 4] = match (ch, i) {
            (2, 0) => *b"SLFT",
            (2, 1) => *b"SRGT",
            _ => {
                let d = |n: usize| b'0' + (n % 10) as u8;
                [b'C', d(i / 100), d(i / 10), d(i)]
            }
        };
        chnl.extend_from_slice(&id);
    }
    prop.extend(chunk(b"CHNL", &chnl));
    let mut cmpr = b"DSD ".to_vec();
    cmpr.push(14);
    cmpr.extend_from_slice(b"not compressed");
    cmpr.push(0); // pstring pad to an even length
    prop.extend(chunk(b"CMPR", &cmpr));
    let mut body = b"DSD ".to_vec();
    body.extend(chunk(b"FVER", &0x0105_0000u32.to_be_bytes()));
    body.extend(chunk(b"PROP", &prop));
    let mut diin = Vec::new();
    for (id, value) in [(b"DIAR", text.artist), (b"DITI", text.title)] {
        if let Some(value) = value {
            let mut field = (value.len() as u32).to_be_bytes().to_vec();
            field.extend_from_slice(value.as_bytes());
            diin.extend(chunk(id, &field));
        }
    }
    if !diin.is_empty() {
        body.extend(chunk(b"DIIN", &diin));
    }
    body.extend(chunk(b"DSD ", &audio));
    if let Some(tag) = id3 {
        body.extend(chunk(b"ID3 ", tag));
    }
    let mut file = b"FRM8".to_vec();
    file.extend_from_slice(&(body.len() as u64).to_be_bytes());
    file.extend(body);
    file
}

/// True when `path` starts like a DSF (`DSD `) or DSDIFF (`FRM8` … `DSD `) file.
pub fn is_dsd_file(path: &Path) -> bool {
    let mut head = [0u8; 16];
    File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_ok()
        && (head.starts_with(b"DSD ") || (head.starts_with(b"FRM8") && &head[12..] == b"DSD "))
}

/// The short [`DecodeError`] for a DSD parse or read failure.
pub(crate) fn decode_error(e: DsdError) -> DecodeError {
    match e {
        DsdError::Io(e) => DecodeError::from_io(&e),
        DsdError::Truncated => DecodeError::new("unexpected end of file"),
        DsdError::InvalidHeader(_) | DsdError::BadArgument(_) => DecodeError::new("corrupt data"),
        DsdError::NoAudioData => DecodeError::new("no audio track"),
        DsdError::NotDsf
        | DsdError::NotDff
        | DsdError::UnsupportedCompression(_)
        | DsdError::UnsupportedRate(_)
        | DsdError::UnsupportedChannels(_) => DecodeError::new("unsupported format"),
    }
}

/// DSD bytes per channel converted per refill.
const READ_BYTES: usize = 4096;

/// DSF / DSDIFF playback (README §9): DSD64 and DSD128 → 88.2 kHz, DSD256 → 176.4 kHz
/// (the 48 kHz family → 96 / 192 kHz), 24-bit quality, −6 dB. Seeking is sample exact
/// and restarts the converter [`DsdToPcm::history_frames`] early, so the frames after a
/// seek are identical to those of continuous decoding.
pub struct DsdDecoder {
    reader: DsdReader<BufReader<File>>,
    conv: DsdToPcm,
    spec: Spec,
    frames: u64,
    lsb_first: bool,
    bufs: Vec<Vec<u8>>,
    pcm: Vec<f32>,
    pos: usize,
    /// Frames delivered so far (stream position).
    position: u64,
    /// Converted frames still to drop (pre-roll after a seek).
    discard: u64,
}

impl DsdDecoder {
    pub fn open(path: &Path) -> Result<DsdDecoder, DecodeError> {
        let file = File::open(path).map_err(|e| DecodeError::from_io(&e))?;
        let mut r = BufReader::new(file);
        let mut magic = [0u8; 4];
        r.read_exact(&mut magic)
            .map_err(|_| DecodeError::new("unsupported format"))?;
        let info = match &magic {
            b"FRM8" => parse_dff(&mut r),
            _ => parse_dsf(&mut r),
        }
        .map_err(decode_error)?;
        let conv = DsdToPcm::new(info.dsd_rate, info.channels.into()).map_err(decode_error)?;
        let per_frame = conv.bytes_per_frame();
        let frames = info
            .samples_per_channel
            .min(info.bytes_per_channel().saturating_mul(8))
            / (8 * per_frame);
        let spec = Spec {
            rate: conv.output_rate(),
            channels: info.channels,
            mask: crate::audio::dsp::channels::default_mask(info.channels.into()),
            bits: 24,
            codec: dsd_name(info.dsd_rate),
            bitrate_kbps: u32::try_from(u64::from(info.dsd_rate) * u64::from(info.channels) / 1000)
                .unwrap_or(u32::MAX),
            lossless: true,
        };
        Ok(DsdDecoder {
            lsb_first: info.lsb_first,
            bufs: vec![Vec::with_capacity(READ_BYTES); usize::from(info.channels)],
            reader: DsdReader::new(r, info),
            conv,
            spec,
            frames,
            pcm: Vec::new(),
            pos: 0,
            position: 0,
            discard: 0,
        })
    }
}

impl Decoder for DsdDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        Some(self.frames)
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let target = (ms * u64::from(self.spec.rate) / 1000).min(self.frames);
        let preroll = self.conv.history_frames().min(target);
        self.reader
            .seek((target - preroll) * self.conv.bytes_per_frame());
        self.conv.reset();
        self.pcm.clear();
        self.pos = 0;
        self.discard = preroll;
        self.position = target;
        Ok(target)
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = usize::from(self.spec.channels.max(1));
        let left = usize::try_from(self.frames.saturating_sub(self.position)).unwrap_or(usize::MAX);
        let want = (out.len() / ch).min(left) * ch;
        let mut written = 0;
        while written < want {
            if self.pos < self.pcm.len() {
                let n = (self.pcm.len() - self.pos).min(want - written);
                out[written..written + n].copy_from_slice(&self.pcm[self.pos..self.pos + n]);
                self.pos += n;
                written += n;
                continue;
            }
            self.pcm.clear();
            self.pos = 0;
            if self
                .reader
                .read(&mut self.bufs, READ_BYTES)
                .map_err(decode_error)?
                == 0
            {
                break;
            }
            let mut slices: [&[u8]; MAX_CHANNELS as usize] = [&[]; MAX_CHANNELS as usize];
            for (slot, b) in slices.iter_mut().zip(&self.bufs) {
                *slot = b;
            }
            self.conv.process(
                &slices[..ch.min(slices.len())],
                self.lsb_first,
                &mut self.pcm,
            );
            if self.discard > 0 {
                let drop = usize::try_from(self.discard)
                    .unwrap_or(usize::MAX)
                    .min(self.pcm.len() / ch);
                self.pos = drop * ch;
                self.discard -= drop as u64;
            }
        }
        self.position += (written / ch) as u64;
        Ok(written / ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{channel, goertzel_power, rms, sine};
    use std::io::Cursor;

    fn db(power_ratio: f32) -> f32 {
        10.0 * power_ratio.log10()
    }

    /// Converts a whole DSD stream through `DsdReader` + `DsdToPcm` in small reads.
    fn decode_all(file: &[u8], info: &DsdInfo, read_size: usize) -> (Vec<f32>, u32) {
        let mut conv = DsdToPcm::new(info.dsd_rate, info.channels.into()).unwrap();
        let mut reader = DsdReader::new(Cursor::new(file), info.clone());
        let mut bufs = vec![Vec::new(); info.channels.into()];
        let mut pcm = Vec::new();
        loop {
            let n = reader.read(&mut bufs, read_size).unwrap();
            if n == 0 {
                break;
            }
            let slices: Vec<&[u8]> = bufs.iter().map(Vec::as_slice).collect();
            conv.process(&slices, info.lsb_first, &mut pcm);
        }
        (pcm, conv.output_rate())
    }

    fn check_tone(pcm: &[f32], rate: u32, expected_amp: f32) {
        let skip = rate as usize / 50; // 20 ms of filter start-up
        let x = &pcm[skip..];
        let p1 = goertzel_power(x, rate as f32, 1000.0);
        let level_db = db(p1 / (expected_amp * expected_amp / 2.0));
        assert!(level_db.abs() < 1.0, "1 kHz level off by {level_db} dB");
        for f in [3000.0, 5000.0, 2000.0, 500.0] {
            let p = goertzel_power(x, rate as f32, f);
            assert!(
                db(p / p1) < -70.0,
                "{f} Hz only {} dB below the tone",
                db(p / p1)
            );
        }
        // Everything that is not the tone (noise + distortion) is far below it.
        let residual = rms(x).powi(2) - p1;
        assert!(
            db(residual.max(1e-12) / p1) < -50.0,
            "residual {} dB",
            db(residual / p1)
        );
    }

    #[test]
    fn dsd64_dsf_round_trip_1khz() {
        let pcm = sine(1000.0, DSD64_RATE, 0.25, 0.5, 1);
        let file = write_dsf(&[pcm.clone(), pcm], DSD64_RATE);
        let info = parse_dsf(&mut Cursor::new(&file)).unwrap();
        assert_eq!(info.container, DsdContainer::Dsf);
        assert_eq!(info.dsd_rate, DSD64_RATE);
        assert_eq!(info.channels, 2);
        assert_eq!(info.samples_per_channel, 705_600);
        assert_eq!(info.block_size_per_channel, 4096);
        assert_eq!(info.data_offset, 92);
        assert!(info.lsb_first);
        assert_eq!(info.id3_offset, None);
        assert_eq!(info.bytes_per_channel(), 88_200);
        assert!((info.duration_secs() - 0.25).abs() < 1e-9);
        let (out, rate) = decode_all(&file, &info, 4096);
        assert_eq!(rate, 88_200);
        assert_eq!(out.len(), 2 * 88_200 / 4);
        let l = channel(&out, 2, 0);
        let r = channel(&out, 2, 1);
        // −6 dB: a 0.5 sine comes out at 0.25.
        check_tone(&l, rate, 0.25);
        check_tone(&r, rate, 0.25);
    }

    #[test]
    fn channels_are_independent() {
        let tone = sine(1000.0, DSD64_RATE, 0.1, 0.5, 1);
        let silence = vec![0.0f32; tone.len()];
        let file = write_dsf(&[tone, silence], DSD64_RATE);
        let info = parse_dsf(&mut Cursor::new(&file)).unwrap();
        let (out, rate) = decode_all(&file, &info, 1000);
        let skip = rate as usize / 50;
        let l = channel(&out, 2, 0);
        let r = channel(&out, 2, 1);
        assert!(rms(&l[skip..]) > 0.15);
        assert!(
            rms(&r[skip..]) < 1e-3,
            "silent channel rms {}",
            rms(&r[skip..])
        );
        assert!(goertzel_power(&r[skip..], rate as f32, 1000.0) < 1e-10);
    }

    #[test]
    fn dsd128_and_dsd256_rates_and_levels() {
        for (dsd_rate, pcm_rate) in [(DSD128_RATE, 88_200u32), (DSD256_RATE, 176_400)] {
            let conv = DsdToPcm::new(dsd_rate, 2).unwrap();
            assert_eq!(conv.output_rate(), pcm_rate);
            let pcm = sine(1000.0, dsd_rate, 0.06, 0.5, 1);
            let file = write_dsf(&[pcm], dsd_rate);
            let info = parse_dsf(&mut Cursor::new(&file)).unwrap();
            assert_eq!(info.dsd_rate, dsd_rate);
            let (out, rate) = decode_all(&file, &info, 4096);
            assert_eq!(rate, pcm_rate);
            assert_eq!(
                out.len() as u64,
                info.bytes_per_channel() * 8 * u64::from(pcm_rate) / u64::from(dsd_rate)
            );
            check_tone(&out, rate, 0.25);
        }
        assert_eq!(DsdToPcm::new(DSD64_RATE, 1).unwrap().output_rate(), 88_200);
        assert_eq!(DsdToPcm::new(3_072_000, 1).unwrap().output_rate(), 96_000);
        assert_eq!(DsdToPcm::new(12_288_000, 1).unwrap().output_rate(), 192_000);
        assert_eq!(pcm_rate_for(DSD128_RATE), Some(88_200));
    }

    #[test]
    fn unsupported_rates_and_channels() {
        assert!(matches!(
            DsdToPcm::new(44_100, 2),
            Err(DsdError::UnsupportedRate(44_100))
        ));
        assert!(matches!(
            DsdToPcm::new(DSD64_RATE * 8, 2),
            Err(DsdError::UnsupportedRate(_))
        ));
        assert!(matches!(
            DsdToPcm::new(0, 2),
            Err(DsdError::UnsupportedRate(0))
        ));
        assert!(matches!(
            DsdToPcm::new(DSD64_RATE, 0),
            Err(DsdError::UnsupportedChannels(0))
        ));
        assert!(matches!(
            DsdToPcm::new(DSD64_RATE, 9),
            Err(DsdError::UnsupportedChannels(9))
        ));
    }

    #[test]
    fn idle_pattern_decodes_to_silence() {
        let mut conv = DsdToPcm::new(DSD64_RATE, 1).unwrap();
        let idle = vec![0x69u8; 20_000];
        let mut out = Vec::new();
        conv.process(&[&idle], false, &mut out);
        assert_eq!(out.len(), 20_000 / 4);
        assert!(
            out.iter().all(|s| s.abs() < 1e-4),
            "max {}",
            out.iter().fold(0.0f32, |m, s| m.max(s.abs()))
        );
        // Constant ones are full-scale DC: +1 · −6 dB once the filters have filled.
        conv.reset();
        out.clear();
        conv.process(&[&[0xFF; 4000]], false, &mut out);
        assert!((out[out.len() - 1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn chunking_and_bit_order_do_not_change_output() {
        let pcm = sine(700.0, DSD64_RATE, 0.02, 0.4, 1);
        let msb = sigma_delta_modulate(&pcm);
        let lsb: Vec<u8> = msb.iter().map(|b| b.reverse_bits()).collect();
        let mut a = DsdToPcm::new(DSD64_RATE, 1).unwrap();
        let mut whole = Vec::new();
        a.process(&[&msb], false, &mut whole);
        let mut b = DsdToPcm::new(DSD64_RATE, 1).unwrap();
        let mut chunked = Vec::new();
        for c in lsb.chunks(13) {
            b.process(&[c], true, &mut chunked);
        }
        assert_eq!(whole, chunked);
        // After reset the converter behaves like a new one.
        b.reset();
        let mut again = Vec::new();
        b.process(&[&msb], false, &mut again);
        assert_eq!(whole, again);
    }

    #[test]
    fn process_handles_ragged_input() {
        let mut conv = DsdToPcm::new(DSD64_RATE, 2).unwrap();
        let mut out = Vec::new();
        conv.process(&[], false, &mut out);
        assert!(out.is_empty());
        // Unequal lengths: the shorter one wins (6 bytes = 1 frame at 32:1, 2 channels).
        conv.process(&[&[0x69; 10], &[0x69; 6]], false, &mut out);
        assert_eq!(out.len(), 2);
        // A missing channel produces silence but keeps the frame layout.
        out.clear();
        conv.process(&[&[0xFF; 400]], false, &mut out);
        assert_eq!(out.len(), 2 * 100);
        assert!(out.iter().skip(1).step_by(2).all(|&s| s == 0.0));
    }

    #[test]
    fn sigma_delta_basics() {
        assert!(sigma_delta_modulate(&[]).is_empty());
        let bits = sigma_delta_modulate(&[0.0; 9]);
        assert_eq!(bits.len(), 2);
        // Silence modulates to a balanced pattern.
        let silent = sigma_delta_modulate(&vec![0.0; 8000]);
        let ones: u32 = silent.iter().map(|b| b.count_ones()).sum();
        assert!((3990..=4010).contains(&ones), "{ones}");
        // DC +0.5 gives 75 % ones.
        let dc = sigma_delta_modulate(&vec![0.5; 80_000]);
        let ones: u32 = dc.iter().map(|b| b.count_ones()).sum();
        assert!((ones as f32 / 80_000.0 - 0.75).abs() < 0.001);
    }

    fn id3_tag() -> Vec<u8> {
        let mut frame = b"TIT2".to_vec();
        let text = b"\x03Harbour Lights";
        frame.extend_from_slice(&(text.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(text);
        let mut tag = b"ID3\x04\x00\x00".to_vec();
        let size = frame.len() as u32;
        tag.extend_from_slice(&[
            (size >> 21) as u8 & 0x7F,
            (size >> 14) as u8 & 0x7F,
            (size >> 7) as u8 & 0x7F,
            size as u8 & 0x7F,
        ]);
        tag.extend_from_slice(&frame);
        tag
    }

    #[test]
    fn dsf_id3_is_found_and_read() {
        let tag = id3_tag();
        let pcm = vec![0.0f32; 1000];
        let file = write_dsf_with_id3(&[pcm.clone(), pcm], DSD64_RATE, Some(&tag));
        let mut cur = Cursor::new(&file);
        let info = parse_dsf(&mut cur).unwrap();
        assert_eq!(info.id3_offset, Some((92 + 2 * 4096) as u64));
        assert_eq!(read_dsf_id3(&mut cur, &info).unwrap(), Some(tag));
        // Audio stops before the tag.
        assert_eq!(info.data_len, 2 * 4096);
        assert_eq!(info.bytes_per_channel(), 125);
        // No pointer → no tag; a pointer to garbage → no tag.
        let plain = write_dsf(&[vec![0.0; 100]], DSD64_RATE);
        let info = parse_dsf(&mut Cursor::new(&plain)).unwrap();
        assert_eq!(read_dsf_id3(&mut Cursor::new(&plain), &info).unwrap(), None);
        let bogus = DsdInfo {
            id3_offset: Some(0),
            ..info
        };
        assert_eq!(
            read_dsf_id3(&mut Cursor::new(&plain), &bogus).unwrap(),
            None
        );
    }

    #[test]
    fn dsf_header_errors() {
        let good = write_dsf(&[vec![0.1; 64]], DSD64_RATE);
        assert!(matches!(
            parse_dsf(&mut Cursor::new(b"RIFF....")),
            Err(DsdError::NotDsf)
        ));
        assert!(matches!(
            parse_dsf(&mut Cursor::new(&good[..40])),
            Err(DsdError::Truncated)
        ));
        let mut bad_rate = good.clone();
        bad_rate[56..60].copy_from_slice(&44_100u32.to_le_bytes());
        assert!(matches!(
            parse_dsf(&mut Cursor::new(&bad_rate)),
            Err(DsdError::UnsupportedRate(44_100))
        ));
        let mut bad_channels = good.clone();
        bad_channels[52..56].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            parse_dsf(&mut Cursor::new(&bad_channels)),
            Err(DsdError::UnsupportedChannels(0))
        ));
        let mut bad_bits = good.clone();
        bad_bits[60..64].copy_from_slice(&4u32.to_le_bytes());
        assert!(matches!(
            parse_dsf(&mut Cursor::new(&bad_bits)),
            Err(DsdError::InvalidHeader(_))
        ));
        let mut msb = good.clone();
        msb[60..64].copy_from_slice(&8u32.to_le_bytes());
        assert!(!parse_dsf(&mut Cursor::new(&msb)).unwrap().lsb_first);
        let mut no_data = good.clone();
        no_data[80..84].copy_from_slice(b"junk");
        assert!(matches!(
            parse_dsf(&mut Cursor::new(&no_data)),
            Err(DsdError::InvalidHeader(_))
        ));
        // Truncated sound data is clamped to what exists.
        let info = parse_dsf(&mut Cursor::new(&good[..92 + 100])).unwrap();
        assert_eq!(info.data_len, 100);
        assert_eq!(info.bytes_per_channel(), 0);
        assert!(!DsdError::NotDsf.to_string().is_empty());
        assert!(DsdError::Io(io::Error::other("x")).source().is_some());
    }

    fn dff_chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend_from_slice(&(body.len() as u64).to_be_bytes());
        v.extend_from_slice(body);
        if body.len() % 2 == 1 {
            v.push(0);
        }
        v
    }

    fn build_dff(
        rate: u32,
        channels: u16,
        compression: &[u8; 4],
        audio: &[u8],
        id3: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut prop = b"SND ".to_vec();
        prop.extend(dff_chunk(b"FS  ", &rate.to_be_bytes()));
        let mut chnl = channels.to_be_bytes().to_vec();
        for id in [b"SLFT", b"SRGT", b"C   ", b"LFE "]
            .iter()
            .cycle()
            .take(channels.into())
        {
            chnl.extend_from_slice(*id);
        }
        prop.extend(dff_chunk(b"CHNL", &chnl));
        let mut cmpr = compression.to_vec();
        let name: &[u8] = if compression == b"DSD " {
            b"not compressed"
        } else {
            b"DST Encoded"
        };
        cmpr.push(name.len() as u8);
        cmpr.extend_from_slice(name);
        prop.extend(dff_chunk(b"CMPR", &cmpr));
        prop.extend(dff_chunk(b"ABSS", &[0, 0, 0, 0, 0, 0, 0, 0]));
        let mut body = b"DSD ".to_vec();
        body.extend(dff_chunk(b"FVER", &0x0105_0000u32.to_be_bytes()));
        body.extend(dff_chunk(b"PROP", &prop));
        body.extend(dff_chunk(b"COMT", &[0, 1, 2])); // odd size → pad byte
        body.extend(dff_chunk(b"DSD ", audio));
        if let Some(tag) = id3 {
            body.extend(dff_chunk(b"ID3 ", tag));
        }
        let mut file = b"FRM8".to_vec();
        file.extend_from_slice(&(body.len() as u64).to_be_bytes());
        file.extend(body);
        file
    }

    #[test]
    fn dff_header_parsing() {
        let audio: Vec<u8> = (0..=255u8).cycle().take(2 * 1001).collect();
        let tag = id3_tag();
        let file = build_dff(DSD64_RATE, 2, b"DSD ", &audio, Some(&tag));
        let mut cur = Cursor::new(&file);
        let info = parse_dff(&mut cur).unwrap();
        assert_eq!(info.container, DsdContainer::Dff);
        assert_eq!(info.dsd_rate, DSD64_RATE);
        assert_eq!(info.channels, 2);
        assert_eq!(info.data_len, 2002);
        assert_eq!(info.samples_per_channel, 1001 * 8);
        assert_eq!(info.block_size_per_channel, 1);
        assert!(!info.lsb_first);
        assert_eq!(&file[info.data_offset as usize..][..4], &audio[..4]);
        assert_eq!(read_dsf_id3(&mut cur, &info).unwrap(), Some(tag));
        // Planar reads de-interleave the bytes.
        let mut reader = DsdReader::new(Cursor::new(&file), info.clone());
        let mut bufs = vec![Vec::new(), Vec::new()];
        assert_eq!(reader.read(&mut bufs, 600).unwrap(), 600);
        assert_eq!(bufs[0][..3], [0, 2, 4]);
        assert_eq!(bufs[1][..3], [1, 3, 5]);
        assert_eq!(reader.read(&mut bufs, 600).unwrap(), 401);
        assert_eq!(reader.read(&mut bufs, 600).unwrap(), 0);
        reader.seek(1000);
        assert_eq!(reader.read(&mut bufs, 10).unwrap(), 1);
        assert_eq!(bufs[0], [audio[2000]]);
        assert!(reader.read(&mut [Vec::new()], 10).is_err());
    }

    #[test]
    fn dff_errors() {
        let audio = [0x69u8; 64];
        let dst = build_dff(DSD64_RATE, 2, b"DST ", &audio, None);
        assert!(
            matches!(parse_dff(&mut Cursor::new(&dst)), Err(DsdError::UnsupportedCompression(c)) if &c == b"DST ")
        );
        let bad_rate = build_dff(48_000, 2, b"DSD ", &audio, None);
        assert!(matches!(
            parse_dff(&mut Cursor::new(&bad_rate)),
            Err(DsdError::UnsupportedRate(48_000))
        ));
        let no_channels = build_dff(DSD64_RATE, 0, b"DSD ", &audio, None);
        assert!(matches!(
            parse_dff(&mut Cursor::new(&no_channels)),
            Err(DsdError::UnsupportedChannels(0))
        ));
        assert!(matches!(
            parse_dff(&mut Cursor::new(b"FORM\0\0\0\0AIFF")),
            Err(DsdError::NotDff)
        ));
        let good = build_dff(DSD64_RATE, 2, b"DSD ", &audio, None);
        assert!(matches!(
            parse_dff(&mut Cursor::new(&good[..10])),
            Err(DsdError::Truncated)
        ));
        // Cut before the sound chunk: no audio.
        let prop_end = good.len() - (12 + audio.len());
        assert!(matches!(
            parse_dff(&mut Cursor::new(&good[..prop_end])),
            Err(DsdError::NoAudioData)
        ));
        // A DST sound chunk is rejected even without CMPR.
        let mut dst_chunk = good.clone();
        dst_chunk[prop_end..prop_end + 4].copy_from_slice(b"DST ");
        assert!(matches!(
            parse_dff(&mut Cursor::new(&dst_chunk)),
            Err(DsdError::UnsupportedCompression(_))
        ));
    }

    #[test]
    fn dff_end_to_end_1khz() {
        let pcm = sine(1000.0, DSD64_RATE, 0.12, 0.5, 1);
        let left = sigma_delta_modulate(&pcm);
        let right = sigma_delta_modulate(&pcm.iter().map(|v| -v).collect::<Vec<_>>());
        let interleaved: Vec<u8> = left
            .iter()
            .zip(&right)
            .flat_map(|(&l, &r)| [l, r])
            .collect();
        let file = build_dff(DSD64_RATE, 2, b"DSD ", &interleaved, None);
        let info = parse_dff(&mut Cursor::new(&file)).unwrap();
        let (out, rate) = decode_all(&file, &info, 777);
        assert_eq!(rate, 88_200);
        let l = channel(&out, 2, 0);
        let r = channel(&out, 2, 1);
        check_tone(&l, rate, 0.25);
        check_tone(&r, rate, 0.25);
        // The right channel is the inverted left one.
        let skip = rate as usize / 50;
        let corr: f32 = l[skip..].iter().zip(&r[skip..]).map(|(a, b)| a * b).sum();
        assert!(corr < 0.0);
    }

    #[test]
    fn deinterleave_helper() {
        let mut out = vec![vec![9u8; 3], Vec::new(), Vec::new()];
        deinterleave_dff(&[1, 2, 3, 4, 5, 6, 7], 3, &mut out);
        assert_eq!(out, vec![vec![1, 4], vec![2, 5], vec![3, 6]]);
        let mut two = vec![Vec::new(), Vec::new()];
        deinterleave_dff(&[1, 2, 3, 4], 0, &mut two);
        assert!(two.iter().all(Vec::is_empty));
    }

    /// A file in its own temporary folder (one per file name, so tests running
    /// in parallel never share one), removed with the folder on drop.
    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> TempFile {
            let dir = std::env::temp_dir()
                .join(format!("lorem-dsd-decoder-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            TempFile(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(dir) = self.0.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    fn read_to_end(d: &mut DsdDecoder, chunk: usize) -> Vec<f32> {
        let ch = usize::from(d.spec().channels);
        let mut out = Vec::new();
        let mut buf = vec![0.0; chunk * ch];
        loop {
            let n = d.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n * ch]);
        }
        out
    }

    #[test]
    fn decoder_spec_length_and_sample_exact_seek() {
        let tone = sine(1000.0, DSD64_RATE, 0.2, 0.5, 1);
        let f = TempFile::new(
            "exact-seek.dsf",
            &write_dsf(&[tone.clone(), tone], DSD64_RATE),
        );
        assert!(is_dsd_file(&f.0));
        let mut d = DsdDecoder::open(&f.0).unwrap();
        assert_eq!(
            d.spec(),
            &Spec {
                rate: 88_200,
                channels: 2,
                mask: 3,
                bits: 24,
                codec: "DSD64".into(),
                bitrate_kbps: 5644,
                lossless: true,
            }
        );
        assert_eq!(d.frames(), Some(17_640));
        assert_eq!(d.duration_ms(), Some(200));
        let all = read_to_end(&mut d, 1000);
        assert_eq!(all.len(), 2 * 17_640);
        check_tone(&channel(&all, 2, 0), 88_200, 0.25);
        // Restarting the converter `history_frames` early reproduces the continuous
        // output bit for bit, near the start, in the middle and at the end.
        let span = DsdToPcm::new(DSD64_RATE, 2).unwrap().history_frames();
        assert!((10..1000).contains(&span), "history {span} frames");
        for ms in [100, 7, 0, 199, 1] {
            let at = d.seek(ms).unwrap();
            assert_eq!(at, ms * 88_200 / 1000);
            let rest = read_to_end(&mut d, 333);
            assert!(
                rest == all[2 * at as usize..],
                "seek to {ms} ms is not exact"
            );
        }
        assert_eq!(d.seek(10_000).unwrap(), 17_640);
        assert!(read_to_end(&mut d, 100).is_empty());
    }

    #[test]
    fn decoder_names_rates_and_reads_dff() {
        for (dsd_rate, name, out_rate) in [
            (DSD64_RATE, "DSD64", 88_200),
            (DSD128_RATE, "DSD128", 88_200),
            (DSD256_RATE, "DSD256", 176_400),
            (3_072_000, "DSD64", 96_000),
            (6_144_000, "DSD128", 96_000),
        ] {
            let pcm = vec![0.0f32; dsd_rate as usize / 100];
            let name_ = format!("names-{dsd_rate}.dsf");
            let f = TempFile::new(&name_, &write_dsf(&[pcm], dsd_rate));
            let d = DsdDecoder::open(&f.0).unwrap();
            assert_eq!((d.spec().codec.as_str(), d.spec().rate), (name, out_rate));
            assert_eq!(d.spec().mask, 4, "mono = front centre");
            assert_eq!(d.duration_ms(), Some(10), "{name}");
        }
        let tone = sine(1000.0, DSD64_RATE, 0.1, 0.5, 1);
        let dff = write_dff(
            &[tone.clone(), tone],
            DSD64_RATE,
            DffInfoText::default(),
            None,
        );
        let f = TempFile::new("names-tone.dff", &dff);
        assert!(is_dsd_file(&f.0));
        let mut d = DsdDecoder::open(&f.0).unwrap();
        assert_eq!((d.spec().channels, d.frames()), (2, Some(8_820)));
        let all = read_to_end(&mut d, 4096);
        check_tone(&channel(&all, 2, 1), 88_200, 0.25);
    }

    #[test]
    fn decoder_errors_are_short() {
        let missing = std::env::temp_dir().join("lorem-no-such-file.dsf");
        assert_eq!(
            DsdDecoder::open(&missing).err().unwrap().0,
            "file not found"
        );
        let good = write_dsf(&[vec![0.1; 6400]], DSD64_RATE);
        for (name, bytes) in [
            ("err-empty.dsf", Vec::new()),
            ("err-short.dsf", good[..40].to_vec()),
            ("err-rate.dsf", {
                let mut b = good.clone();
                b[56..60].copy_from_slice(&12_345u32.to_le_bytes()); // sampling frequency
                b
            }),
            (
                "err-text.dsf",
                b"DSD not really a file at all, just text".to_vec(),
            ),
        ] {
            let f = TempFile::new(name, &bytes);
            let e = DsdDecoder::open(&f.0).err().unwrap();
            assert!(!e.0.is_empty() && e.0.len() < 40, "{name}: {e}");
        }
        assert!(!is_dsd_file(&missing));
        // Data cut short: the whole blocks that are there play (4096 bytes = 1024 frames).
        let two_blocks = write_dsf(&[vec![0.1; 8 * 6400]], DSD64_RATE);
        let f = TempFile::new("err-cut.dsf", &two_blocks[..two_blocks.len() - 1000]);
        let mut d = DsdDecoder::open(&f.0).unwrap();
        assert_eq!(d.frames(), Some(1024));
        assert_eq!(read_to_end(&mut d, 512).len(), 1024);
    }
}
