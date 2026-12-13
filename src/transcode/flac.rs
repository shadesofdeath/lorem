//! FLAC encoder (own implementation): fixed and LPC prediction, Rice coding, STREAMINFO with MD5, seek table.
//!
//! Written from the format specification (RFC 9639):
//! * Levels 0–8 trade speed for size: blocks of 1152 frames and fixed predictors only at
//!   0–2; blocks of 4096 frames and LPC up to order 8 at 3–5, up to order 12 at 6–8. LPC
//!   coefficients come from a Levinson–Durbin recursion on the autocorrelation of the
//!   Tukey(0.5)-windowed block (7–8 also try windows over each half of the block and more
//!   orders, 8 also more coefficient precisions); they are quantized with error feedback.
//! * Every subframe is the smallest of CONSTANT, VERBATIM, FIXED (orders 0–4) and LPC by
//!   estimated size; residuals are Rice coded with the partition order and per-partition
//!   parameters chosen by estimated size (escape-coded partitions where cheaper, 5-bit
//!   parameters when needed). Low bits that are zero in every sample ("wasted bits", e.g.
//!   16-bit audio in a 24-bit file) are shifted out first.
//! * Stereo frames are coded as independent channels, left/side, right/side or mid/side,
//!   whichever is smaller (levels 0–4 choose from a fixed-predictor estimate, 5–8 code all
//!   four channel variants and keep the best pair).
//! * The header reserves STREAMINFO, a SEEKTABLE of [`SEEK_POINTS`] placeholder points,
//!   VORBIS_COMMENT (vendor "Lorem", no comments) and [`PADDING`] bytes of padding, so tags
//!   can be written later without moving the audio. [`Encoder::finish`] rewrites
//!   STREAMINFO (frame sizes, length, MD5 of the samples) and the seek table: one point per
//!   10 s, spaced wider when the file is longer than [`SEEK_POINTS`] × 10 s.
//! * Memory use is constant: one block of samples and per-channel scratch buffers.

use super::quantize::Quantizer;
use super::{Encoder, PcmSpec, TranscodeError};
use crate::sys::hash::Md5;
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// Seek points reserved in the SEEKTABLE block.
pub const SEEK_POINTS: usize = 100;
/// Bytes of the PADDING block left for tags written later.
pub const PADDING: usize = 8192;
/// Vendor string of the VORBIS_COMMENT block.
const VENDOR: &[u8] = b"Lorem";
/// Highest sample rate a frame header can state (and the format allows).
const MAX_RATE: u32 = 655_350;
/// STREAMINFO counts samples in 36 bits.
const MAX_SAMPLES: u64 = (1 << 36) - 1;
/// Seconds between seek points while the reserved points last.
const SEEK_SPACING_SECS: u64 = 10;
/// File offsets of the STREAMINFO and SEEKTABLE block bodies.
const STREAMINFO_POS: u64 = 4 + 4;
const SEEKTABLE_POS: u64 = STREAMINFO_POS + 34 + 4;
/// Highest LPC order used (FLAC allows 32; the levels stop at 12).
const MAX_LPC_ORDER: usize = 12;
/// Most analysis windows a level uses.
const MAX_WINDOWS: usize = 3;
/// Highest Rice partition order (FLAC subset limit).
const MAX_PARTITION_ORDER: u32 = 8;
const MAX_PARTITIONS: usize = 1 << MAX_PARTITION_ORDER;
/// Marks an escape-coded partition in [`RicePlan::params`].
const ESCAPE: u8 = 0xFF;
/// Predictors whose residual reaches this magnitude are rejected (zigzag values must fit
/// 32 bits; decoders keep residuals in 32-bit integers).
const RESIDUAL_LIMIT: u64 = 1 << 30;

/// An LPC analysis window.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Window {
    /// Tukey window with taper fraction `alpha` over the whole block.
    Tukey(f64),
    /// Tukey(0.5) over the part `start..end` of the block (fractions), zero elsewhere.
    Partial(f64, f64),
}

const TUKEY: &[Window] = &[Window::Tukey(0.5)];
const TUKEY_HALVES: &[Window] = &[
    Window::Tukey(0.5),
    Window::Partial(0.0, 0.5),
    Window::Partial(0.5, 1.0),
];

/// Encoder settings of one compression level.
#[derive(Clone, Copy, Debug)]
struct Settings {
    block: usize,
    max_lpc_order: usize,
    max_partition_order: u32,
    /// Stereo: code all four channel variants and keep the smallest pair; otherwise the
    /// pair is chosen from a fixed-predictor estimate and only it is coded.
    exhaustive_stereo: bool,
    /// Fixed orders coded and compared exactly (the best ones by residual sum).
    fixed_candidates: usize,
    /// LPC predictors (window and order) coded and compared exactly: the best ones by
    /// estimated size; 0 = all of them.
    lpc_candidates: usize,
    windows: &'static [Window],
    /// Also try the winning predictor with one bit less and more coefficient precision.
    precision_search: bool,
}

fn settings(level: u8) -> Settings {
    let fixed = |max_partition_order, exhaustive_stereo, fixed_candidates| Settings {
        block: 1152,
        max_lpc_order: 0,
        max_partition_order,
        exhaustive_stereo,
        fixed_candidates,
        lpc_candidates: 0,
        windows: &[],
        precision_search: false,
    };
    let lpc =
        |max_lpc_order, max_partition_order, exhaustive_stereo, lpc_candidates, windows| Settings {
            block: 4096,
            max_lpc_order,
            max_partition_order,
            exhaustive_stereo,
            fixed_candidates: 1,
            lpc_candidates,
            windows,
            precision_search: false,
        };
    match level {
        0 => fixed(3, false, 1),
        1 => fixed(4, false, 2),
        2 => fixed(4, true, 5),
        3 => lpc(8, 4, false, 1, TUKEY),
        4 => lpc(8, 5, false, 2, TUKEY),
        5 => lpc(8, 5, true, 2, TUKEY),
        6 => lpc(12, 6, true, 3, TUKEY),
        7 => lpc(12, 6, true, 6, TUKEY_HALVES),
        _ => Settings {
            fixed_candidates: 2,
            precision_search: true,
            ..lpc(12, 6, true, 12, TUKEY_HALVES)
        },
    }
}

/// Streaming FLAC encoder (16 or 24 bits, 1–8 channels).
pub struct FlacEncoder {
    out: BufWriter<File>,
    rate: u32,
    channels: usize,
    bits: u32,
    settings: Settings,
    quantizer: Quantizer,
    /// Interleaved samples of the block being collected.
    block: Vec<i32>,
    /// One coder per channel; stereo has four (left, right, mid, side).
    coders: Vec<Channel>,
    /// Analysis windows for blocks of `window_len` frames, with their energy.
    windows: Vec<(Vec<f64>, f64)>,
    window_len: usize,
    frame: BitWriter,
    md5: Md5,
    md5_buf: Vec<u8>,
    /// Frames (samples per channel) written so far.
    samples: u64,
    frame_number: u32,
    /// Bytes of audio frames written so far (seek point offsets count from the first).
    audio_bytes: u64,
    min_frame: u32,
    max_frame: u32,
    seek: SeekPoints,
}

impl FlacEncoder {
    /// Creates `path` and writes the metadata blocks. `bits` is 16 or 24, `level` 0–8
    /// (higher is clamped to 8); `dither` adds TPDF dither when quantizing (for lossy or
    /// higher-resolution sources). 1–8 channels, 1–655 350 Hz.
    pub fn create(
        path: &Path,
        spec: PcmSpec,
        bits: u16,
        level: u8,
        dither: bool,
    ) -> Result<FlacEncoder, TranscodeError> {
        if bits != 16 && bits != 24 {
            return Err(TranscodeError::Unsupported(format!(
                "FLAC output is 16 or 24 bits, not {bits}"
            )));
        }
        if !(1..=8).contains(&spec.channels) {
            return Err(TranscodeError::Unsupported(format!(
                "FLAC holds 1 to 8 channels, not {}",
                spec.channels
            )));
        }
        if spec.rate == 0 || spec.rate > MAX_RATE {
            return Err(TranscodeError::Unsupported(format!(
                "FLAC cannot hold {} Hz",
                spec.rate
            )));
        }
        let settings = settings(level.min(8));
        let channels = usize::from(spec.channels);
        let md5 = Md5::new().map_err(|e| TranscodeError::Encoder(e.to_string()))?;
        let mut out = BufWriter::with_capacity(1 << 16, File::create(path)?);
        out.write_all(&header_blocks(
            &settings,
            spec.rate,
            channels,
            u32::from(bits),
        ))?;
        let coders = (0..if channels == 2 { 4 } else { channels })
            .map(|_| Channel::new(settings.block))
            .collect();
        Ok(FlacEncoder {
            out,
            rate: spec.rate,
            channels,
            bits: u32::from(bits),
            settings,
            quantizer: Quantizer::new(bits, dither),
            block: Vec::with_capacity(settings.block * channels),
            coders,
            windows: settings.windows.iter().map(|_| (Vec::new(), 0.0)).collect(),
            window_len: 0,
            frame: BitWriter::default(),
            md5,
            md5_buf: Vec::new(),
            samples: 0,
            frame_number: 0,
            audio_bytes: 0,
            min_frame: 0,
            max_frame: 0,
            seek: SeekPoints::new(spec.rate),
        })
    }

    /// Encodes and writes the collected block (whole frames).
    fn encode_block(&mut self) -> Result<(), TranscodeError> {
        let ch = self.channels;
        let n = self.block.len() / ch;
        if n == 0 {
            return Ok(());
        }
        self.update_md5()?;
        for (c, coder) in self.coders.iter_mut().take(ch).enumerate() {
            coder.input.clear();
            coder.input.extend(self.block.iter().skip(c).step_by(ch));
        }
        self.prepare_windows(n);
        let bps = self.bits;
        let s = &self.settings;
        let windows = &self.windows[..];
        // Frame header channel assignment and the coders of its subframes.
        let (assignment, order): (u8, &[usize]) = if ch == 2 {
            let (lr, ms) = self.coders.split_at_mut(2);
            let (mid, side) = ms.split_at_mut(1);
            mid[0].input.clear();
            side[0].input.clear();
            for (&l, &r) in lr[0].input.iter().zip(&lr[1].input) {
                mid[0].input.push((l + r) >> 1);
                side[0].input.push(l - r);
            }
            let widths = [bps, bps, bps, bps + 1];
            let pick = if s.exhaustive_stereo || n <= 4 {
                for (coder, &w) in self.coders.iter_mut().zip(&widths) {
                    coder.analyze(n, w, s, windows);
                }
                let b: [u64; 4] = std::array::from_fn(|i| self.coders[i].best.bits);
                best_pair([b[0] + b[1], b[0] + b[3], b[3] + b[1], b[2] + b[3]])
            } else {
                let e: [u64; 4] =
                    std::array::from_fn(|i| estimate_bits(&self.coders[i].input[..n]));
                let pick = best_pair([e[0] + e[1], e[0] + e[3], e[3] + e[1], e[2] + e[3]]);
                for &i in STEREO[pick].1 {
                    self.coders[i].analyze(n, widths[i], s, windows);
                }
                pick
            };
            STEREO[pick]
        } else {
            for coder in self.coders.iter_mut() {
                coder.analyze(n, bps, s, windows);
            }
            (ch as u8 - 1, &INDEPENDENT[..ch])
        };
        self.frame.clear();
        let header = frame_header(n, self.rate, assignment, bps, self.frame_number);
        self.frame.buf.extend_from_slice(&header);
        for &i in order {
            self.coders[i].write(&mut self.frame, n);
        }
        self.frame.align();
        let crc = crc16(&self.frame.buf);
        self.frame.buf.extend_from_slice(&crc.to_be_bytes());
        self.write_frame(n)?;
        self.block.clear();
        Ok(())
    }

    fn update_md5(&mut self) -> Result<(), TranscodeError> {
        let width = (self.bits / 8) as usize;
        self.md5_buf.clear();
        for &v in &self.block {
            self.md5_buf.extend_from_slice(&v.to_le_bytes()[..width]);
        }
        self.md5
            .update(&self.md5_buf)
            .map_err(|e| TranscodeError::Encoder(e.to_string()))
    }

    fn prepare_windows(&mut self, n: usize) {
        if self.window_len == n {
            return;
        }
        for ((buf, energy), &w) in self.windows.iter_mut().zip(self.settings.windows) {
            fill_window(w, n, buf);
            *energy = buf.iter().map(|v| v * v).sum();
        }
        self.window_len = n;
    }

    fn write_frame(&mut self, n: usize) -> Result<(), TranscodeError> {
        let bytes = &self.frame.buf;
        self.seek.record(self.samples, self.audio_bytes, n as u16);
        self.out.write_all(bytes)?;
        let len = bytes.len() as u32;
        self.min_frame = if self.frame_number == 0 {
            len
        } else {
            self.min_frame.min(len)
        };
        self.max_frame = self.max_frame.max(len);
        self.audio_bytes += bytes.len() as u64;
        self.samples += n as u64;
        self.frame_number += 1;
        Ok(())
    }
}

impl Encoder for FlacEncoder {
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError> {
        let ch = self.channels;
        if !interleaved.len().is_multiple_of(ch) {
            return Err(TranscodeError::Encoder(format!(
                "{} samples are not whole {ch}-channel frames",
                interleaved.len()
            )));
        }
        let total = self.samples + ((self.block.len() + interleaved.len()) / ch) as u64;
        if total > MAX_SAMPLES {
            return Err(TranscodeError::Unsupported(
                "FLAC cannot hold more than 2^36 samples".into(),
            ));
        }
        let block_len = self.settings.block * ch;
        let mut rest = interleaved;
        while !rest.is_empty() {
            let take = (block_len - self.block.len()).min(rest.len());
            for &x in &rest[..take] {
                self.block.push(self.quantizer.quantize(x));
            }
            rest = &rest[take..];
            if self.block.len() == block_len {
                self.encode_block()?;
            }
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<(), TranscodeError> {
        let mut this = *self;
        this.encode_block()?;
        let md5 = this
            .md5
            .finish()
            .map_err(|e| TranscodeError::Encoder(e.to_string()))?;
        let info = streaminfo(
            this.settings.block as u16,
            this.min_frame,
            this.max_frame,
            this.rate,
            this.channels,
            this.bits,
            this.samples,
            &md5,
        );
        let table = this.seek.table();
        let mut file = this.out.into_inner().map_err(|e| e.into_error())?;
        file.seek(SeekFrom::Start(STREAMINFO_POS))?;
        file.write_all(&info)?;
        file.seek(SeekFrom::Start(SEEKTABLE_POS))?;
        file.write_all(&table)?;
        file.flush()?;
        Ok(())
    }
}

/// Stereo channel assignments: frame header code and the coders (0 left, 1 right, 2 mid,
/// 3 side) of the two subframes, in the order of the candidates of [`best_pair`].
const STEREO: [(u8, &[usize]); 4] = [(1, &[0, 1]), (8, &[0, 3]), (9, &[3, 1]), (10, &[2, 3])];
const INDEPENDENT: [usize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

/// Index of the smallest of independent, left/side, right/side, mid/side (ties keep the
/// earlier one).
fn best_pair(bits: [u64; 4]) -> usize {
    let mut best = 0;
    for i in 1..4 {
        if bits[i] < bits[best] {
            best = i;
        }
    }
    best
}

/// Rough size of a channel coded with its best fixed predictor (for choosing the stereo
/// assignment without coding every variant).
fn estimate_bits(x: &[i32]) -> u64 {
    if x.len() <= 4 {
        return 0;
    }
    let sums = fixed_sums(x);
    let best = sums.iter().copied().min().unwrap_or(0);
    best_rice((x.len() - 4) as u64, best.saturating_mul(2)).1
}

/// The metadata blocks written before the audio: STREAMINFO (completed by `finish`),
/// SEEKTABLE (placeholders), VORBIS_COMMENT and PADDING.
fn header_blocks(s: &Settings, rate: u32, channels: usize, bits: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(64 + 18 * SEEK_POINTS + PADDING);
    h.extend_from_slice(b"fLaC");
    h.extend_from_slice(&block_header(0, false, 34));
    h.extend_from_slice(&streaminfo(
        s.block as u16,
        0,
        0,
        rate,
        channels,
        bits,
        0,
        &[0; 16],
    ));
    h.extend_from_slice(&block_header(3, false, 18 * SEEK_POINTS));
    h.extend_from_slice(&SeekPoints::new(rate).table());
    let mut comment = Vec::new();
    comment.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    comment.extend_from_slice(VENDOR);
    comment.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&block_header(4, false, comment.len()));
    h.extend_from_slice(&comment);
    h.extend_from_slice(&block_header(1, true, PADDING));
    h.resize(h.len() + PADDING, 0);
    h
}

/// Metadata block header: last-block flag, type, 24-bit length.
fn block_header(kind: u8, last: bool, len: usize) -> [u8; 4] {
    let l = (len as u32).to_be_bytes();
    [kind | if last { 0x80 } else { 0 }, l[1], l[2], l[3]]
}

#[allow(clippy::too_many_arguments)]
fn streaminfo(
    block: u16,
    min_frame: u32,
    max_frame: u32,
    rate: u32,
    channels: usize,
    bits: u32,
    samples: u64,
    md5: &[u8; 16],
) -> [u8; 34] {
    let mut b = [0u8; 34];
    b[0..2].copy_from_slice(&block.to_be_bytes());
    b[2..4].copy_from_slice(&block.to_be_bytes());
    b[4..7].copy_from_slice(&min_frame.to_be_bytes()[1..]);
    b[7..10].copy_from_slice(&max_frame.to_be_bytes()[1..]);
    let packed = (u64::from(rate) << 44)
        | ((channels as u64 - 1) << 41)
        | (u64::from(bits - 1) << 36)
        | (samples & MAX_SAMPLES);
    b[10..18].copy_from_slice(&packed.to_be_bytes());
    b[18..34].copy_from_slice(md5);
    b
}

/// A seek table entry: first sample of a frame, its byte offset from the first frame and
/// its length in samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SeekPoint {
    sample: u64,
    offset: u64,
    frames: u16,
}

/// Seek points collected while encoding, at most [`SEEK_POINTS`]: the frames containing a
/// multiple of `spacing` samples. When they would overflow, the spacing doubles and the
/// points no longer on the coarser grid are dropped.
struct SeekPoints {
    points: Vec<SeekPoint>,
    spacing: u64,
}

impl SeekPoints {
    fn new(rate: u32) -> SeekPoints {
        SeekPoints {
            points: Vec::with_capacity(SEEK_POINTS + 1),
            spacing: (u64::from(rate) * SEEK_SPACING_SECS).max(1),
        }
    }

    fn on_grid(spacing: u64, p: &SeekPoint) -> bool {
        p.sample.div_ceil(spacing) * spacing < p.sample + u64::from(p.frames)
    }

    fn record(&mut self, sample: u64, offset: u64, frames: u16) {
        let p = SeekPoint {
            sample,
            offset,
            frames,
        };
        if !Self::on_grid(self.spacing, &p) {
            return;
        }
        self.points.push(p);
        while self.points.len() > SEEK_POINTS {
            self.spacing *= 2;
            let spacing = self.spacing;
            self.points.retain(|p| Self::on_grid(spacing, p));
        }
    }

    /// The SEEKTABLE body: the points, then placeholders.
    fn table(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(18 * SEEK_POINTS);
        for p in &self.points {
            b.extend_from_slice(&p.sample.to_be_bytes());
            b.extend_from_slice(&p.offset.to_be_bytes());
            b.extend_from_slice(&p.frames.to_be_bytes());
        }
        for _ in self.points.len()..SEEK_POINTS {
            b.extend_from_slice(&u64::MAX.to_be_bytes());
            b.extend_from_slice(&[0; 10]);
        }
        b
    }
}

/// Frame header of a block of `n` frames, including its CRC-8. `channels` is the
/// channel assignment code: channel count − 1, or 8–10 for left/side, right/side and
/// mid/side stereo.
fn frame_header(n: usize, rate: u32, channels: u8, bits: u32, number: u32) -> Vec<u8> {
    let mut h = Vec::with_capacity(16);
    h.extend_from_slice(&[0xFF, 0xF8]); // sync code, fixed block size
    let size_code: u8 = match n {
        192 => 1,
        576 => 2,
        1152 => 3,
        2304 => 4,
        4608 => 5,
        256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768 => n.trailing_zeros() as u8,
        1..=256 => 6,
        _ => 7,
    };
    let rate_code: u8 = match rate {
        88_200 => 1,
        176_400 => 2,
        192_000 => 3,
        8_000 => 4,
        16_000 => 5,
        22_050 => 6,
        24_000 => 7,
        32_000 => 8,
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        r if r % 1000 == 0 && r / 1000 <= 255 => 12,
        r if r <= 65_535 => 13,
        r if r % 10 == 0 && r / 10 <= 65_535 => 14,
        _ => 0, // from STREAMINFO
    };
    h.push((size_code << 4) | rate_code);
    let bits_code: u8 = if bits == 16 { 0b100 } else { 0b110 };
    h.push((channels << 4) | (bits_code << 1));
    utf8_number(number, &mut h);
    match size_code {
        6 => h.push((n - 1) as u8),
        7 => h.extend_from_slice(&((n - 1) as u16).to_be_bytes()),
        _ => {}
    }
    match rate_code {
        12 => h.push((rate / 1000) as u8),
        13 => h.extend_from_slice(&(rate as u16).to_be_bytes()),
        14 => h.extend_from_slice(&((rate / 10) as u16).to_be_bytes()),
        _ => {}
    }
    h.push(crc8(&h));
    h
}

/// Frame number in FLAC's UTF-8-like variable-length coding (up to 31 bits).
fn utf8_number(n: u32, out: &mut Vec<u8>) {
    if n < 0x80 {
        out.push(n as u8);
        return;
    }
    let len = match n {
        0..=0x7FF => 2,
        0x800..=0xFFFF => 3,
        0x1_0000..=0x1F_FFFF => 4,
        0x20_0000..=0x3FF_FFFF => 5,
        _ => 6,
    };
    let lead = (0xFF00u16 >> len) as u8; // `len` one bits, then a zero
    out.push(lead | (n >> (6 * (len - 1))) as u8);
    for i in (0..len - 1).rev() {
        out.push(0x80 | ((n >> (6 * i)) & 0x3F) as u8);
    }
}

const CRC8_TABLE: [u8; 256] = crc8_table();
const CRC16_TABLE: [u16; 256] = crc16_table();

const fn crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// CRC-8 of a frame header (polynomial 0x07, initial value 0).
fn crc8(data: &[u8]) -> u8 {
    data.iter()
        .fold(0u8, |crc, &b| CRC8_TABLE[usize::from(crc ^ b)])
}

/// CRC-16 of a frame (polynomial 0x8005, initial value 0).
fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |crc, &b| {
        (crc << 8) ^ CRC16_TABLE[usize::from((crc >> 8) as u8 ^ b)]
    })
}

/// MSB-first bit writer for frames.
#[derive(Default)]
struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    /// Bits waiting in the low end of `acc` (fewer than 32 between calls).
    pending: u32,
}

impl BitWriter {
    fn clear(&mut self) {
        self.buf.clear();
        self.acc = 0;
        self.pending = 0;
    }

    /// Appends the low `bits` (0–32) bits of `value`.
    #[inline]
    fn put(&mut self, value: u32, bits: u32) {
        debug_assert!(bits <= 32);
        let v = u64::from(value) & ((1u64 << bits) - 1);
        self.acc = (self.acc << bits) | v;
        self.pending += bits;
        if self.pending >= 32 {
            self.pending -= 32;
            let word = (self.acc >> self.pending) as u32;
            self.buf.extend_from_slice(&word.to_be_bytes());
        }
    }

    /// Rice code of `u` with parameter `k` (0–30): `u >> k` zeros, a one, the low `k` bits.
    #[inline]
    fn put_rice(&mut self, u: u32, k: u32) {
        let q = u >> k;
        let low = u & ((1u32 << k) - 1);
        if q <= 31 - k {
            self.put((1 << k) | low, q + 1 + k);
        } else {
            let mut zeros = q;
            while zeros >= 32 {
                self.put(0, 32);
                zeros -= 32;
            }
            self.put(1, zeros + 1);
            self.put(low, k);
        }
    }

    /// Pads with zero bits to a byte boundary and moves everything into `buf`.
    fn align(&mut self) {
        self.put(0, (8 - self.pending % 8) % 8);
        while self.pending >= 8 {
            self.pending -= 8;
            self.buf.push((self.acc >> self.pending) as u8);
        }
    }
}

/// How a subframe codes its samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Constant(i32),
    Verbatim,
    Fixed(usize),
    Lpc {
        order: usize,
        precision: u32,
        shift: u32,
        coefs: [i32; MAX_LPC_ORDER],
    },
}

/// Partitioned Rice coding of a residual.
#[derive(Clone, Copy, Debug)]
struct RicePlan {
    /// Partition order: 2^order partitions.
    order: u32,
    /// 5-bit parameters (some parameter above 14).
    rice2: bool,
    /// Rice parameter of each partition, [`ESCAPE`] for escape-coded ones.
    params: [u8; MAX_PARTITIONS],
    /// Bits per sample of escape-coded partitions.
    widths: [u8; MAX_PARTITIONS],
    /// Estimated size including the method and order fields.
    bits: u64,
}

impl Default for RicePlan {
    fn default() -> RicePlan {
        RicePlan {
            order: 0,
            rice2: false,
            params: [0; MAX_PARTITIONS],
            widths: [0; MAX_PARTITIONS],
            bits: u64::MAX,
        }
    }
}

/// The chosen coding of one subframe.
#[derive(Clone, Copy, Debug)]
struct Plan {
    kind: Kind,
    /// Wasted bits shifted out of every sample.
    wasted: u32,
    /// Bits per sample after removing the wasted bits.
    bps: u32,
    /// Estimated subframe size.
    bits: u64,
    rice: RicePlan,
}

/// Input and scratch buffers for coding one channel of a block.
struct Channel {
    input: Vec<i32>,
    /// Samples with the wasted bits shifted out.
    work: Vec<i32>,
    /// Residual of the candidate being evaluated and of the best one so far.
    res: Vec<i32>,
    best_res: Vec<i32>,
    windowed: Vec<f64>,
    trial: RicePlan,
    best: Plan,
}

impl Channel {
    fn new(block: usize) -> Channel {
        Channel {
            input: Vec::with_capacity(block),
            work: Vec::with_capacity(block),
            res: vec![0; block],
            best_res: vec![0; block],
            windowed: vec![0.0; block],
            trial: RicePlan::default(),
            best: Plan {
                kind: Kind::Verbatim,
                wasted: 0,
                bps: 0,
                bits: u64::MAX,
                rice: RicePlan::default(),
            },
        }
    }

    /// Finds the smallest coding of `input[..n]` (samples of `bps` bits) into `best`.
    fn analyze(&mut self, n: usize, bps: u32, s: &Settings, windows: &[(Vec<f64>, f64)]) {
        let x = &self.input[..n];
        let first = x[0];
        if x.iter().all(|&v| v == first) {
            self.best = Plan {
                kind: Kind::Constant(first),
                wasted: 0,
                bps,
                bits: 8 + u64::from(bps),
                rice: self.best.rice,
            };
            return;
        }
        let or = x.iter().fold(0i32, |a, &v| a | v);
        let wasted = or.trailing_zeros().min(bps - 1);
        self.work.clear();
        self.work.extend(x.iter().map(|&v| v >> wasted));
        let wbps = bps - wasted;
        let head = 8 + u64::from(wasted);
        self.best = Plan {
            kind: Kind::Verbatim,
            wasted,
            bps: wbps,
            bits: head + n as u64 * u64::from(wbps),
            rice: self.best.rice,
        };
        self.try_fixed(n, wasted, wbps, head, s);
        if s.max_lpc_order > 0 && n >= 32 && self.best.bits > head + 64 {
            self.try_lpc(n, wasted, wbps, head, s, windows);
        }
    }

    fn try_fixed(&mut self, n: usize, wasted: u32, wbps: u32, head: u64, s: &Settings) {
        let max_order = 4.min(n - 1);
        let mut orders = [0usize, 1, 2, 3, 4];
        let count = if n > 4 {
            let sums = fixed_sums(&self.work[..n]);
            orders.sort_by_key(|&o| (sums[o], o));
            s.fixed_candidates.clamp(1, 5)
        } else {
            max_order + 1
        };
        for &order in &orders[..count] {
            fixed_residual(&self.work[..n], order, &mut self.res[..n]);
            plan_rice(
                &self.res[..n],
                order,
                s.max_partition_order,
                &mut self.trial,
            );
            let bits = head + (order as u64) * u64::from(wbps) + self.trial.bits;
            if bits < self.best.bits {
                self.best = Plan {
                    kind: Kind::Fixed(order),
                    wasted,
                    bps: wbps,
                    bits,
                    rice: self.trial,
                };
                std::mem::swap(&mut self.res, &mut self.best_res);
            }
        }
    }

    fn try_lpc(
        &mut self,
        n: usize,
        wasted: u32,
        wbps: u32,
        head: u64,
        s: &Settings,
        windows: &[(Vec<f64>, f64)],
    ) {
        let max_order = s.max_lpc_order.min(n - 1).min(MAX_LPC_ORDER);
        let base = default_precision(wbps, n);
        let mut r = [0.0f64; MAX_LPC_ORDER + 1];
        let mut err = [0.0f64; MAX_LPC_ORDER];
        let mut lp = [[[0.0f64; MAX_LPC_ORDER]; MAX_LPC_ORDER]; MAX_WINDOWS];
        // (estimated bits, window, order) of every predictor found.
        let mut found = [(0.0f64, 0usize, 0usize); MAX_WINDOWS * MAX_LPC_ORDER];
        let mut count = 0;
        for (wi, (window, energy)) in windows.iter().enumerate().take(MAX_WINDOWS) {
            if window.len() != n || *energy <= 0.0 {
                continue;
            }
            for ((d, &x), &w) in self.windowed.iter_mut().zip(&self.work[..n]).zip(window) {
                *d = f64::from(x) * w;
            }
            autocorrelation(&self.windowed[..n], max_order, &mut r);
            if r[0] <= 0.0 || !r[0].is_finite() {
                continue;
            }
            let orders = levinson(&r, max_order, &mut lp[wi], &mut err);
            // Expected size: residual bits from the prediction error (per-sample variance
            // in the window's span), plus warm-up samples and coefficients.
            for (p, &e) in err.iter().enumerate().take(orders).map(|(i, e)| (i + 1, e)) {
                let variance = (e / energy).max(1e-9);
                let per_sample = (0.5 * variance.log2() + 1.0).max(1.0);
                let overhead = f64::from(p as u32 * (base + wbps));
                found[count] = (per_sample * (n - p) as f64 + overhead, wi, p);
                count += 1;
            }
        }
        let found = &mut found[..count];
        found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let take = if s.lpc_candidates == 0 {
            count
        } else {
            s.lpc_candidates.min(count)
        };
        let mut winner = None;
        for &(_, wi, p) in &found[..take] {
            if self.try_predictor(n, &lp[wi][p - 1][..p], base, wasted, wbps, head, s) {
                winner = Some((wi, p));
            }
        }
        if let (true, Some((wi, p))) = (s.precision_search, winner) {
            for precision in [base - 1, base + 1] {
                if (5..=15).contains(&precision) {
                    self.try_predictor(n, &lp[wi][p - 1][..p], precision, wasted, wbps, head, s);
                }
            }
        }
    }

    /// Codes the predictor `lp` quantized to `precision` bits; keeps it if it beats the
    /// best coding so far (returns whether it did).
    #[allow(clippy::too_many_arguments)]
    fn try_predictor(
        &mut self,
        n: usize,
        lp: &[f64],
        precision: u32,
        wasted: u32,
        wbps: u32,
        head: u64,
        s: &Settings,
    ) -> bool {
        let p = lp.len();
        let mut q = [0i32; MAX_LPC_ORDER];
        let Some(shift) = quantize_coefs(lp, precision, &mut q[..p]) else {
            return false;
        };
        if !lpc_residual(&self.work[..n], &q[..p], shift, &mut self.res[..n]) {
            return false;
        }
        plan_rice(&self.res[..n], p, s.max_partition_order, &mut self.trial);
        // Warm-up samples, precision (4 bits), shift (5 bits), coefficients, residual.
        let bits = head + (p as u64) * u64::from(wbps + precision) + 4 + 5 + self.trial.bits;
        if bits >= self.best.bits {
            return false;
        }
        self.best = Plan {
            kind: Kind::Lpc {
                order: p,
                precision,
                shift,
                coefs: q,
            },
            wasted,
            bps: wbps,
            bits,
            rice: self.trial,
        };
        std::mem::swap(&mut self.res, &mut self.best_res);
        true
    }

    /// Writes the subframe chosen by [`Channel::analyze`].
    fn write(&self, w: &mut BitWriter, n: usize) {
        let plan = &self.best;
        let kind = match plan.kind {
            Kind::Constant(_) => 0,
            Kind::Verbatim => 1,
            Kind::Fixed(order) => 8 | order as u32,
            Kind::Lpc { order, .. } => 32 | (order as u32 - 1),
        };
        // Zero padding bit, 6-bit type, wasted-bits flag (then k − 1 zeros and a one).
        w.put((kind << 1) | u32::from(plan.wasted > 0), 8);
        if plan.wasted > 0 {
            w.put(1, plan.wasted);
        }
        match plan.kind {
            Kind::Constant(v) => w.put(v as u32, plan.bps),
            Kind::Verbatim => {
                for &v in &self.work[..n] {
                    w.put(v as u32, plan.bps);
                }
            }
            Kind::Fixed(order) => {
                for &v in &self.work[..order] {
                    w.put(v as u32, plan.bps);
                }
                write_residual(w, &self.best_res[..n], order, &plan.rice);
            }
            Kind::Lpc {
                order,
                precision,
                shift,
                coefs,
            } => {
                for &v in &self.work[..order] {
                    w.put(v as u32, plan.bps);
                }
                w.put(precision - 1, 4);
                w.put(shift, 5);
                for &c in &coefs[..order] {
                    w.put(c as u32, precision);
                }
                write_residual(w, &self.best_res[..n], order, &plan.rice);
            }
        }
    }
}

/// Default quantized coefficient precision for a block of `n` frames of samples with
/// `bps` significant bits (up to 17: 16-bit audio, including its side channel).
fn default_precision(bps: u32, n: usize) -> u32 {
    if bps <= 17 {
        match n {
            0..=192 => 7,
            193..=384 => 8,
            385..=576 => 9,
            577..=1152 => 10,
            1153..=2304 => 11,
            2305..=4608 => 12,
            _ => 13,
        }
    } else {
        match n {
            0..=384 => 13,
            385..=1152 => 14,
            _ => 15,
        }
    }
}

/// Sums of |residual| of the fixed predictors of orders 0–4 over samples 4.. (needs more
/// than four samples).
fn fixed_sums(x: &[i32]) -> [u64; 5] {
    let mut sums = [0u64; 5];
    if x.len() <= 4 {
        return sums;
    }
    let v = |i: usize| i64::from(x[i]);
    // Residuals of each order at the previous sample.
    let mut d0 = v(3);
    let mut d1 = v(3) - v(2);
    let mut d2 = d1 - (v(2) - v(1));
    let mut d3 = d2 - ((v(2) - v(1)) - (v(1) - v(0)));
    for &s in &x[4..] {
        let e0 = i64::from(s);
        let e1 = e0 - d0;
        let e2 = e1 - d1;
        let e3 = e2 - d2;
        let e4 = e3 - d3;
        sums[0] += e0.unsigned_abs();
        sums[1] += e1.unsigned_abs();
        sums[2] += e2.unsigned_abs();
        sums[3] += e3.unsigned_abs();
        sums[4] += e4.unsigned_abs();
        (d0, d1, d2, d3) = (e0, e1, e2, e3);
    }
    sums
}

/// Residual of the fixed predictor of `order` (0–4) for samples `order..`; samples of at
/// most 25 bits keep every value within 29 bits.
fn fixed_residual(x: &[i32], order: usize, res: &mut [i32]) {
    let n = x.len().min(res.len());
    let (x, res) = (&x[..n], &mut res[..n]);
    match order {
        0 => res.copy_from_slice(x),
        1 => {
            for (r, w) in res.iter_mut().skip(1).zip(x.windows(2)) {
                *r = w[1] - w[0];
            }
        }
        2 => {
            for (r, w) in res.iter_mut().skip(2).zip(x.windows(3)) {
                *r = w[2] - 2 * w[1] + w[0];
            }
        }
        3 => {
            for (r, w) in res.iter_mut().skip(3).zip(x.windows(4)) {
                *r = w[3] - 3 * w[2] + 3 * w[1] - w[0];
            }
        }
        _ => {
            for (r, w) in res.iter_mut().skip(4).zip(x.windows(5)) {
                *r = w[4] - 4 * w[3] + 6 * w[2] - 4 * w[1] + w[0];
            }
        }
    }
}

/// Fills `out` with `window` for a block of `n` frames.
fn fill_window(window: Window, n: usize, out: &mut Vec<f64>) {
    out.clear();
    out.resize(n, 0.0);
    match window {
        Window::Tukey(alpha) => tukey(out, alpha),
        Window::Partial(start, end) => {
            let a = ((start * n as f64) as usize).min(n);
            let b = ((end * n as f64) as usize).clamp(a, n);
            tukey(&mut out[a..b], 0.5);
        }
    }
}

/// Tukey (tapered cosine) window: a raised-cosine taper over `alpha / 2` of the length at
/// each end, flat in between.
fn tukey(w: &mut [f64], alpha: f64) {
    let n = w.len();
    if n < 3 || alpha <= 0.0 {
        w.fill(1.0);
        return;
    }
    let m = (n - 1) as f64;
    let taper = alpha.min(1.0) * m / 2.0;
    for (i, v) in w.iter_mut().enumerate() {
        let x = i as f64;
        let edge = x.min(m - x);
        *v = if edge >= taper {
            1.0
        } else {
            0.5 * (1.0 - (std::f64::consts::PI * edge / taper).cos())
        };
    }
}

/// Autocorrelation of `x` for lags `0..=max_lag` (`x.len() > max_lag`).
fn autocorrelation(x: &[f64], max_lag: usize, r: &mut [f64]) {
    for (lag, out) in r.iter_mut().enumerate().take(max_lag + 1) {
        let a = &x[lag..];
        let b = &x[..x.len() - lag];
        let mut acc = [0.0f64; 4];
        let mut ca = a.chunks_exact(4);
        let mut cb = b.chunks_exact(4);
        for (pa, pb) in (&mut ca).zip(&mut cb) {
            acc[0] += pa[0] * pb[0];
            acc[1] += pa[1] * pb[1];
            acc[2] += pa[2] * pb[2];
            acc[3] += pa[3] * pb[3];
        }
        let mut sum = (acc[0] + acc[1]) + (acc[2] + acc[3]);
        for (&p, &q) in ca.remainder().iter().zip(cb.remainder()) {
            sum += p * q;
        }
        *out = sum;
    }
}

/// Levinson–Durbin recursion on the autocorrelation `r`: the predictor of every order
/// `p` up to `max_order` in `coefs[p − 1][..p]` (the first coefficient multiplies the most
/// recent sample) and its prediction error in `err[p − 1]`. Returns the number of orders
/// computed, fewer than `max_order` when the error vanishes.
fn levinson(
    r: &[f64],
    max_order: usize,
    coefs: &mut [[f64; MAX_LPC_ORDER]; MAX_LPC_ORDER],
    err: &mut [f64; MAX_LPC_ORDER],
) -> usize {
    let mut a = [0.0f64; MAX_LPC_ORDER];
    let mut e = r[0];
    for i in 0..max_order.min(MAX_LPC_ORDER) {
        if e <= 0.0 || !e.is_finite() {
            return i;
        }
        let mut acc = r[i + 1];
        for j in 0..i {
            acc -= a[j] * r[i - j];
        }
        let k = acc / e;
        let prev = a;
        a[i] = k;
        for j in 0..i {
            a[j] = prev[j] - k * prev[i - 1 - j];
        }
        e *= 1.0 - k * k;
        coefs[i][..=i].copy_from_slice(&a[..=i]);
        err[i] = e;
    }
    max_order.min(MAX_LPC_ORDER)
}

/// Quantizes predictor coefficients to signed `precision`-bit integers with error
/// feedback; returns the shift (0–15) so that `q / 2^shift` approximates the coefficients,
/// or `None` when they are zero or too large for a non-negative shift.
fn quantize_coefs(lp: &[f64], precision: u32, out: &mut [i32]) -> Option<u32> {
    let cmax = lp.iter().fold(0.0f64, |m, &c| m.max(c.abs()));
    if !(cmax > 0.0 && cmax.is_finite()) {
        return None;
    }
    // 2^(magnitude − 1) <= cmax < 2^magnitude
    let magnitude = cmax.log2().floor() as i32 + 1;
    let shift = (precision as i32 - 1 - magnitude).min(15);
    if shift < 0 {
        return None;
    }
    let limit = f64::from(1u32 << (precision - 1));
    let scale = f64::from(1u32 << shift);
    let mut carry = 0.0;
    for (q, &c) in out.iter_mut().zip(lp) {
        let v = c * scale + carry;
        let r = v.round().clamp(-limit, limit - 1.0);
        carry = v - r;
        *q = r as i32;
    }
    Some(shift as u32)
}

/// LPC residual of `x` for samples `coefs.len()..`; `false` when a residual is too large.
fn lpc_residual(x: &[i32], coefs: &[i32], shift: u32, res: &mut [i32]) -> bool {
    match coefs.len() {
        1 => lpc_residual_n::<1>(x, coefs, shift, res),
        2 => lpc_residual_n::<2>(x, coefs, shift, res),
        3 => lpc_residual_n::<3>(x, coefs, shift, res),
        4 => lpc_residual_n::<4>(x, coefs, shift, res),
        5 => lpc_residual_n::<5>(x, coefs, shift, res),
        6 => lpc_residual_n::<6>(x, coefs, shift, res),
        7 => lpc_residual_n::<7>(x, coefs, shift, res),
        8 => lpc_residual_n::<8>(x, coefs, shift, res),
        9 => lpc_residual_n::<9>(x, coefs, shift, res),
        10 => lpc_residual_n::<10>(x, coefs, shift, res),
        11 => lpc_residual_n::<11>(x, coefs, shift, res),
        12 => lpc_residual_n::<12>(x, coefs, shift, res),
        _ => false,
    }
}

fn lpc_residual_n<const P: usize>(x: &[i32], coefs: &[i32], shift: u32, res: &mut [i32]) -> bool {
    // Reversed, so that q[j] multiplies x[i − P + j].
    let mut q = [0i64; P];
    for (j, &c) in coefs.iter().take(P).enumerate() {
        q[P - 1 - j] = i64::from(c);
    }
    let n = x.len().min(res.len());
    let mut worst = 0u64;
    for (r, w) in res[..n].iter_mut().skip(P).zip(x[..n].windows(P + 1)) {
        let mut sum = 0i64;
        for (&c, &s) in q.iter().zip(&w[..P]) {
            sum += c * i64::from(s);
        }
        let e = i64::from(w[P]) - (sum >> shift);
        worst = worst.max(e.unsigned_abs());
        *r = e as i32;
    }
    worst < RESIDUAL_LIMIT
}

/// Zigzag mapping of a residual for Rice coding: 0, −1, 1, −2, … → 0, 1, 2, 3, ….
#[inline]
fn fold(e: i32) -> u32 {
    ((e << 1) ^ (e >> 31)) as u32
}

/// Estimated bits of a Rice-coded partition of `n` values whose zigzag values sum to
/// `sum`, with parameter `k`: the unary stop bits and low bits are exact, the quotients
/// are estimated from the sum (each loses half its dropped fraction on average).
fn rice_bits(n: u64, sum: u64, k: u32) -> u64 {
    n * u64::from(k + 1) + (sum >> k) - ((n * ((1u64 << k) - 1)) >> (k + 1))
}

/// The best Rice parameter (0–30) for `n` values summing to `sum`, and its size.
fn best_rice(n: u64, sum: u64) -> (u8, u64) {
    if n == 0 {
        return (0, 0);
    }
    let mean = sum / n;
    let guess = if mean == 0 {
        0
    } else {
        (63 - mean.leading_zeros()).min(30)
    };
    let lo = guess.saturating_sub(1);
    let hi = (guess + 1).min(30);
    let mut best = (lo as u8, rice_bits(n, sum, lo));
    for k in lo + 1..=hi {
        let bits = rice_bits(n, sum, k);
        if bits < best.1 {
            best = (k as u8, bits);
        }
    }
    best
}

/// Bits of one partition (without its parameter field) and its parameter: a Rice
/// parameter, or [`ESCAPE`] with the raw bit width when that is smaller.
fn partition_cost(n: u64, sum: u64, or: u32) -> (u64, u8, u8) {
    let (k, rice) = best_rice(n, sum);
    let width = 32 - or.leading_zeros();
    let escape = 5 + n * u64::from(width);
    if escape < rice {
        (escape, ESCAPE, width as u8)
    } else {
        (rice, k, 0)
    }
}

/// Chooses the partition order and per-partition parameters for the residual
/// `res[order..]` (block length `res.len()`) by estimated size.
fn plan_rice(res: &[i32], order: usize, max_partition_order: u32, plan: &mut RicePlan) {
    let n = res.len();
    let mut top = max_partition_order
        .min(n.trailing_zeros())
        .min(MAX_PARTITION_ORDER);
    while top > 0 && (n >> top) <= order {
        top -= 1;
    }
    let mut sums = [0u64; MAX_PARTITIONS];
    let mut ors = [0u32; MAX_PARTITIONS];
    let size = n >> top;
    for (j, (sum, or)) in sums
        .iter_mut()
        .zip(ors.iter_mut())
        .take(1 << top)
        .enumerate()
    {
        let start = if j == 0 { order } else { j * size };
        let (mut s, mut o) = (0u64, 0u32);
        for &e in &res[start..(j + 1) * size] {
            let u = fold(e);
            s += u64::from(u);
            o |= u;
        }
        (*sum, *or) = (s, o);
    }
    plan.bits = u64::MAX;
    let mut params = [0u8; MAX_PARTITIONS];
    let mut widths = [0u8; MAX_PARTITIONS];
    let mut p = top;
    loop {
        let parts = 1usize << p;
        let size = (n >> p) as u64;
        let mut total = 2 + 4; // coding method, partition order
        let mut wide = false;
        for j in 0..parts {
            let count = size - if j == 0 { order as u64 } else { 0 };
            let (bits, k, width) = partition_cost(count, sums[j], ors[j]);
            total += bits;
            wide |= k != ESCAPE && k > 14;
            params[j] = k;
            widths[j] = width;
        }
        total += parts as u64 * if wide { 5 } else { 4 };
        if total < plan.bits {
            plan.bits = total;
            plan.order = p;
            plan.rice2 = wide;
            plan.params[..parts].copy_from_slice(&params[..parts]);
            plan.widths[..parts].copy_from_slice(&widths[..parts]);
        }
        if p == 0 {
            break;
        }
        for j in 0..parts / 2 {
            sums[j] = sums[2 * j] + sums[2 * j + 1];
            ors[j] = ors[2 * j] | ors[2 * j + 1];
        }
        p -= 1;
    }
}

/// Writes the residual `res[order..]` coded as `plan` says.
fn write_residual(w: &mut BitWriter, res: &[i32], order: usize, plan: &RicePlan) {
    let n = res.len();
    w.put(u32::from(plan.rice2), 2);
    w.put(plan.order, 4);
    let (len, escape) = if plan.rice2 { (5, 31) } else { (4, 15) };
    let size = n >> plan.order;
    for j in 0..1usize << plan.order {
        let start = if j == 0 { order } else { j * size };
        let part = &res[start..(j + 1) * size];
        match plan.params[j] {
            ESCAPE => {
                let width = u32::from(plan.widths[j]);
                w.put(escape, len);
                w.put(width, 5);
                for &e in part {
                    w.put(e as u32, width);
                }
            }
            k => {
                let k = u32::from(k);
                w.put(k, len);
                for &e in part {
                    w.put_rice(fold(e), k);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads back what [`BitWriter`] wrote.
    struct BitReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl BitReader<'_> {
        fn bit(&mut self) -> u32 {
            let b = (self.data[self.pos / 8] >> (7 - self.pos % 8)) & 1;
            self.pos += 1;
            u32::from(b)
        }

        fn bits(&mut self, n: u32) -> u32 {
            (0..n).fold(0, |v, _| (v << 1) | self.bit())
        }

        fn signed(&mut self, n: u32) -> i32 {
            if n == 0 {
                return 0;
            }
            let v = self.bits(n);
            ((v << (32 - n)) as i32) >> (32 - n)
        }

        fn rice(&mut self, k: u32) -> i32 {
            let mut q = 0;
            while self.bit() == 0 {
                q += 1;
            }
            let u = (q << k) | self.bits(k);
            ((u >> 1) as i32) ^ -((u & 1) as i32)
        }

        /// A residual as [`write_residual`] codes it, for a block of `n` frames.
        fn residual(&mut self, n: usize, order: usize) -> Vec<i32> {
            let rice2 = self.bits(2) == 1;
            let porder = self.bits(4);
            let size = n >> porder;
            let (len, escape) = if rice2 { (5, 31) } else { (4, 15) };
            let mut out = Vec::new();
            for j in 0..1usize << porder {
                let count = size - if j == 0 { order } else { 0 };
                let k = self.bits(len);
                if k == escape {
                    let width = self.bits(5);
                    out.extend((0..count).map(|_| self.signed(width)));
                } else {
                    out.extend((0..count).map(|_| self.rice(k)));
                }
            }
            out
        }
    }

    #[test]
    fn bit_writer_packs_msb_first() {
        let mut w = BitWriter::default();
        w.put(0b101, 3);
        w.put(0xFFFF_FFFF, 32);
        w.put(0, 0);
        w.put(0x1234, 16);
        w.put_rice(fold(-3), 1); // 5 → q 2, low 1: 001 1
        w.put_rice(fold(1000), 0); // 2000 zeros and a one
        w.put_rice(fold(-70_000), 3);
        w.align();
        let mut r = BitReader {
            data: &w.buf,
            pos: 0,
        };
        assert_eq!(r.bits(3), 0b101);
        assert_eq!(r.bits(32), 0xFFFF_FFFF);
        assert_eq!(r.bits(16), 0x1234);
        assert_eq!(r.rice(1), -3);
        assert_eq!(r.rice(0), 1000);
        assert_eq!(r.rice(3), -70_000);
        assert!(r.pos.div_ceil(8) == w.buf.len());
    }

    #[test]
    fn crcs_and_frame_numbers() {
        // Check values of CRC-8 (poly 0x07) and CRC-16/UMTS (poly 0x8005, init 0).
        assert_eq!(crc8(b"123456789"), 0xF4);
        assert_eq!(crc16(b"123456789"), 0xFEE8);
        let cases: [(u32, &[u8]); 7] = [
            (0, &[0x00]),
            (0x7F, &[0x7F]),
            (0x80, &[0xC2, 0x80]),
            (0x7FF, &[0xDF, 0xBF]),
            (0x800, &[0xE0, 0xA0, 0x80]),
            (0x1_0000, &[0xF0, 0x90, 0x80, 0x80]),
            (0x7FFF_FFFF, &[0xFD, 0xBF, 0xBF, 0xBF, 0xBF, 0xBF]),
        ];
        for (n, want) in cases {
            let mut v = Vec::new();
            utf8_number(n, &mut v);
            assert_eq!(v, want, "{n:#x}");
        }
        // Same as the fixture writer's coding for the 2..6 byte forms.
        let mut v = Vec::new();
        utf8_number(0x20_0000, &mut v);
        assert_eq!(v, [0xF8, 0x88, 0x80, 0x80, 0x80]);
    }

    #[test]
    fn frame_headers_code_sizes_and_rates() {
        let h = frame_header(4096, 44_100, 10, 16, 0);
        assert_eq!(&h[..5], &[0xFF, 0xF8, 0xC9, 0xA8, 0x00]);
        assert_eq!(h[5], crc8(&h[..5]));
        let h = frame_header(1152, 48_000, 0, 24, 1);
        assert_eq!(&h[..5], &[0xFF, 0xF8, 0x3A, 0x0C, 0x01]);
        // Uncommon sizes and rates go into the header's tail.
        let h = frame_header(100, 22_000, 5, 16, 300);
        assert_eq!(h[2], 0x6C);
        assert_eq!(h[3], 0x58);
        assert_eq!(&h[4..6], &[0xC4, 0xAC]);
        assert_eq!(h[6], 99);
        assert_eq!(h[7], 22);
        let h = frame_header(1000, 11_025, 0, 16, 0);
        assert_eq!(h[2], 0x7D);
        assert_eq!(&h[5..9], &[0x03, 0xE7, 0x2B, 0x11]);
        let h = frame_header(4096, 352_800, 0, 16, 0);
        assert_eq!(h[2] & 0x0F, 14);
        assert_eq!(&h[5..7], &35_280u16.to_be_bytes());
        let h = frame_header(4096, 352_801, 0, 16, 0);
        assert_eq!(h[2] & 0x0F, 0);
        assert_eq!(h.len(), 6);
    }

    #[test]
    fn rice_estimates_track_exact_sizes() {
        let res: Vec<i32> = crate::audio::dsp::analysis::white_noise(4096, 1.0, 3)
            .iter()
            .map(|&v| (v * v * v * 3000.0) as i32)
            .collect();
        let mut plan = RicePlan::default();
        plan_rice(&res, 0, 8, &mut plan);
        let mut w = BitWriter::default();
        write_residual(&mut w, &res, 0, &plan);
        let exact = w.buf.len() as u64 * 8 + u64::from(w.pending);
        let ratio = exact as f64 / plan.bits as f64;
        assert!(
            (0.97..1.03).contains(&ratio),
            "estimate {} exact {exact}",
            plan.bits
        );
        // Read the residual back.
        w.align();
        let mut r = BitReader {
            data: &w.buf,
            pos: 0,
        };
        assert_eq!(r.residual(4096, 0), res);
        // With a predictor order, the first partition is shorter by the warm-up.
        plan_rice(&res, 5, 8, &mut plan);
        let mut w = BitWriter::default();
        write_residual(&mut w, &res, 5, &plan);
        w.align();
        let mut r = BitReader {
            data: &w.buf,
            pos: 0,
        };
        assert_eq!(r.residual(4096, 5), &res[5..]);
    }

    #[test]
    fn escape_partitions_for_flat_noise_and_zeros() {
        // Uniform 10-bit noise is cheaper raw than Rice coded; zeros cost nothing.
        let mut res: Vec<i32> = crate::audio::dsp::analysis::white_noise(2048, 1.0, 9)
            .iter()
            .map(|&v| (v * 511.0) as i32)
            .collect();
        res.extend(std::iter::repeat_n(0, 2048));
        let mut plan = RicePlan::default();
        plan_rice(&res, 0, 4, &mut plan);
        assert!(plan.order >= 1);
        assert_eq!(plan.params[0], ESCAPE);
        assert_eq!(plan.widths[0], 10);
        let last = (1usize << plan.order) - 1;
        assert_eq!((plan.params[last], plan.widths[last]), (ESCAPE, 0));
        assert!(plan.params[..1 << plan.order].iter().all(|&k| k == ESCAPE));
        let mut w = BitWriter::default();
        write_residual(&mut w, &res, 0, &plan);
        w.align();
        let mut r = BitReader {
            data: &w.buf,
            pos: 0,
        };
        assert_eq!(r.residual(4096, 0), res);
    }

    #[test]
    fn partition_orders_respect_block_size_and_predictor_order() {
        let res = vec![1i32; 1000]; // 1000 = 8 · 125
        let mut plan = RicePlan::default();
        plan_rice(&res, 0, 8, &mut plan);
        assert!(plan.order <= 3);
        plan_rice(&res[..96], 12, 8, &mut plan);
        assert!(96 >> plan.order > 12, "order {}", plan.order);
        plan_rice(&res[..7], 4, 8, &mut plan);
        assert_eq!(plan.order, 0);
    }

    #[test]
    fn levinson_recovers_an_autoregressive_process() {
        // x[t] = 1.6 x[t-1] - 0.8 x[t-2] + noise
        let noise = crate::audio::dsp::analysis::white_noise(8192, 100.0, 4);
        let mut x = vec![0.0f64; 8192];
        for t in 2..8192 {
            x[t] = 1.6 * x[t - 1] - 0.8 * x[t - 2] + f64::from(noise[t]);
        }
        let mut r = [0.0; MAX_LPC_ORDER + 1];
        autocorrelation(&x, 4, &mut r);
        let mut lp = [[0.0; MAX_LPC_ORDER]; MAX_LPC_ORDER];
        let mut err = [0.0; MAX_LPC_ORDER];
        assert_eq!(levinson(&r, 4, &mut lp, &mut err), 4);
        assert!((lp[1][0] - 1.6).abs() < 0.05, "{:?}", &lp[1][..2]);
        assert!((lp[1][1] + 0.8).abs() < 0.05);
        // Higher orders add nothing: tiny extra coefficients, no better error.
        assert!(lp[3][2].abs() < 0.05 && lp[3][3].abs() < 0.05);
        assert!(err[1] < err[0] && (err[3] - err[1]).abs() < err[1] * 0.01);
        let mut q = [0i32; 2];
        let shift = quantize_coefs(&lp[1][..2], 12, &mut q).unwrap();
        assert_eq!(shift, 10); // 1.6 needs one integer bit: 12 − 1 − 1
        assert!((f64::from(q[0]) / 1024.0 - lp[1][0]).abs() < 1.0 / 1024.0);
        assert!(q.iter().all(|&c| (-2048..2048).contains(&c)));
        assert_eq!(quantize_coefs(&[0.0, 0.0], 12, &mut q), None);
        assert_eq!(quantize_coefs(&[5000.0], 12, &mut q[..1]), None);
        assert_eq!(quantize_coefs(&[1e-9], 12, &mut q[..1]), Some(15));
    }

    #[test]
    fn residuals_reject_overflowing_predictors() {
        let x = vec![8_000_000i32, -8_000_000, 8_000_000, -8_000_000, 8_000_000];
        let mut res = vec![0; 5];
        assert!(!lpc_residual(&x, &[16_000], 0, &mut res));
        assert!(lpc_residual(&x, &[-1], 0, &mut res));
        assert_eq!(&res[1..], &[0, 0, 0, 0]);
    }

    #[test]
    fn seek_points_thin_out_on_long_files() {
        let mut s = SeekPoints::new(44_100);
        let mut sample = 0u64;
        // 4096-frame blocks over 20 minutes: 120 ten-second points do not fit.
        while sample < 44_100 * 1200 {
            s.record(sample, sample * 2, 4096);
            sample += 4096;
        }
        assert_eq!(s.spacing, 44_100 * 20);
        // 0, 20, …, 1180 s, and the last block, which reaches past 1200 s.
        assert_eq!(s.points.len(), 61);
        assert_eq!(s.points[0].sample, 0);
        for (i, p) in s.points.iter().enumerate() {
            let target = i as u64 * 44_100 * 20;
            assert!(p.sample <= target && target < p.sample + 4096);
            assert_eq!(p.offset, p.sample * 2);
        }
        let t = s.table();
        assert_eq!(t.len(), 18 * SEEK_POINTS);
        assert_eq!(&t[18 * 61..18 * 61 + 8], &[0xFF; 8]);
        // At 1 Hz every block holds several 10-sample targets: one point per block.
        let mut low = SeekPoints::new(1);
        for b in 0..300u64 {
            low.record(b * 4096, b, 4096);
        }
        assert!(low.points.len() <= SEEK_POINTS);
        assert!(low.points.windows(2).all(|w| w[0].sample < w[1].sample));
    }

    #[test]
    fn tukey_window_shape() {
        let mut w = Vec::new();
        fill_window(Window::Tukey(0.5), 101, &mut w);
        assert_eq!(w[0], 0.0);
        assert_eq!(w[100], 0.0);
        assert!((w[25] - 1.0).abs() < 1e-12 && w[50] == 1.0);
        assert!((w[12] - 0.5).abs() < 0.05);
        assert!(w
            .iter()
            .zip(w.iter().rev())
            .all(|(a, b)| (a - b).abs() < 1e-12));
        fill_window(Window::Partial(0.5, 1.0), 100, &mut w);
        assert!(w[..50].iter().all(|&v| v == 0.0));
        assert!(w[75] == 1.0);
    }

    #[test]
    fn levels_grow_stronger() {
        for level in 0..=9 {
            let s = settings(level);
            assert!(s.max_lpc_order <= MAX_LPC_ORDER);
            assert!(s.max_partition_order <= MAX_PARTITION_ORDER);
            assert_eq!(s.block, if level <= 2 { 1152 } else { 4096 });
            assert_eq!(s.max_lpc_order > 0, level >= 3);
            assert!(s.windows.len() <= MAX_WINDOWS);
        }
        assert_eq!(settings(5).max_lpc_order, 8);
        assert_eq!(settings(8).max_lpc_order, 12);
    }
}
