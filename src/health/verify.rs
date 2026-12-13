//! Integrity checks: the decode test (does the whole file decode, where is the first
//! problem, how much audio came out against the length the header states) and the FLAC
//! MD5 check (the checksum STREAMINFO carries against the decoded audio).
//!
//! The decode itself runs in [`super::analyze`], which feeds [`FlacMd5`] and collects the
//! problems into a [`DecodeCheck`]; this module holds the parts that need no decoder.
//!
//! FLAC's MD5 covers the samples in canonical form: signed, little endian,
//! `ceil(bits / 8)` bytes per sample, channels interleaved. [`FlacMd5`] takes them as
//! the original integers ([`FlacMd5::push_ints`]) or as decoder floats that it turns
//! back into integers with [`Quantizer`], which is exact for integer sources of up to
//! 24 bits ([`FlacMd5::push_f32`]).

use super::HealthError;
use crate::sys::hash::Md5;
use crate::transcode::quantize::Quantizer;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// What the STREAMINFO block of a native FLAC stream states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub rate: u32,
    pub channels: u16,
    /// Bits per sample (4–32).
    pub bits: u16,
    /// Length in frames (samples per channel); `None` when the encoder left it 0.
    pub total_frames: Option<u64>,
    /// MD5 of the decoded audio; `None` when it is all zero (not computed).
    pub md5: Option<[u8; 16]>,
}

/// Size of an ID3v2 tag at the start of `head` (header and footer included), 0 if none.
pub(crate) fn id3v2_len(head: &[u8]) -> usize {
    match head {
        [b'I', b'D', b'3', _, _, flags, s0, s1, s2, s3, ..] => {
            let size = [*s0, *s1, *s2, *s3]
                .iter()
                .fold(0usize, |acc, &b| (acc << 7) | usize::from(b & 0x7F));
            let footer = if flags & 0x10 != 0 { 10 } else { 0 };
            10 + size + footer
        }
        _ => 0,
    }
}

/// Parses the STREAMINFO of a native FLAC stream: `head` starts at the `fLaC` marker,
/// or at an ID3v2 tag the marker follows directly. `None` when `head` is not FLAC or
/// too short.
pub fn parse_streaminfo(head: &[u8]) -> Option<StreamInfo> {
    let head = head.get(id3v2_len(head)..)?;
    if head.get(..4)? != b"fLaC" {
        return None;
    }
    // Metadata block header: last flag + type (STREAMINFO = 0 comes first), 24-bit size.
    let block = head.get(4..8)?;
    if block[0] & 0x7F != 0 || u32::from_be_bytes([0, block[1], block[2], block[3]]) < 34 {
        return None;
    }
    let body = head.get(8..42)?;
    let packed = u64::from_be_bytes(body[10..18].try_into().ok()?);
    let rate = (packed >> 44) as u32;
    let channels = ((packed >> 41) & 0x7) as u16 + 1;
    let bits = ((packed >> 36) & 0x1F) as u16 + 1;
    let total = packed & 0xF_FFFF_FFFF;
    let md5: [u8; 16] = body[18..34].try_into().ok()?;
    Some(StreamInfo {
        rate,
        channels,
        bits,
        total_frames: (total > 0).then_some(total),
        md5: md5.iter().any(|&b| b != 0).then_some(md5),
    })
}

/// Reads the STREAMINFO of the file at `path`: `Ok(None)` when it is not a native FLAC
/// file (Ogg FLAC included).
pub fn read_streaminfo(path: &Path) -> io::Result<Option<StreamInfo>> {
    let mut file = File::open(path)?;
    let mut head = [0u8; 10];
    let n = read_up_to(&mut file, &mut head)?;
    let skip = id3v2_len(&head[..n]);
    file.seek(SeekFrom::Start(skip as u64))?;
    let mut info = [0u8; 42];
    let n = read_up_to(&mut file, &mut info)?;
    Ok(parse_streaminfo(&info[..n]))
}

/// Fills as much of `buf` as the file holds; returns the bytes read.
fn read_up_to(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// MD5 of audio in FLAC's canonical form (see the module documentation).
pub struct FlacMd5 {
    hash: Md5,
    /// Bytes per sample.
    width: usize,
    /// Converts floats at 8 bits or more...
    quantizer: Quantizer,
    /// ...shifted down for 4–7-bit streams.
    shift: u32,
    bytes: Vec<u8>,
}

impl FlacMd5 {
    /// A hash for samples of `bits` bits (clamped to FLAC's 4–32).
    pub fn new(bits: u16) -> Result<FlacMd5, HealthError> {
        let bits = bits.clamp(4, 32);
        Ok(FlacMd5 {
            hash: Md5::new()?,
            width: usize::from(bits).div_ceil(8),
            quantizer: Quantizer::new(bits, false),
            shift: u32::from(8u16.saturating_sub(bits)),
            bytes: Vec::new(),
        })
    }

    /// Adds interleaved samples given as their original integer values.
    pub fn push_ints(&mut self, samples: &[i32]) -> Result<(), HealthError> {
        self.bytes.clear();
        self.bytes.reserve(samples.len() * self.width);
        for &s in samples {
            self.bytes.extend_from_slice(&s.to_le_bytes()[..self.width]);
        }
        self.hash.update(&self.bytes)?;
        Ok(())
    }

    /// Adds interleaved decoder samples (`v / 2^(bits−1)`), converted back to integers;
    /// exact for integer sources of up to 24 bits.
    pub fn push_f32(&mut self, samples: &[f32]) -> Result<(), HealthError> {
        self.bytes.clear();
        self.bytes.reserve(samples.len() * self.width);
        for &x in samples {
            let v = self.quantizer.quantize(x) >> self.shift;
            self.bytes.extend_from_slice(&v.to_le_bytes()[..self.width]);
        }
        self.hash.update(&self.bytes)?;
        Ok(())
    }

    /// The digest of everything added.
    pub fn finish(self) -> Result<[u8; 16], HealthError> {
        Ok(self.hash.finish()?)
    }
}

/// Outcome of the FLAC MD5 check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Md5Check {
    /// The decoded audio has the checksum STREAMINFO states.
    Match,
    /// It does not: the audio is not what was encoded (damage, or decoding stopped
    /// early — see the decode check).
    Mismatch {
        expected: [u8; 16],
        actual: [u8; 16],
    },
    /// STREAMINFO carries no checksum (all zero: the encoder did not compute one).
    Unavailable,
    /// Not a native FLAC file.
    NotFlac,
    /// The audio could only be decoded to floats and has more than 24 bits, so the
    /// original integers cannot be reproduced exactly.
    Unsupported,
}

/// Outcome of the decode test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeCheck {
    pub rate: u32,
    /// Frames that decoded.
    pub frames_decoded: u64,
    /// Length the file states (frames), when it states one.
    pub frames_expected: Option<u64>,
    /// The first problem, with its position.
    pub first_issue: Option<DecodeIssue>,
    /// Problems found, the first one included.
    pub issue_count: u32,
}

impl DecodeCheck {
    /// No problem found.
    pub fn is_ok(&self) -> bool {
        self.issue_count == 0
    }
}

/// One problem of the decode test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeIssue {
    /// Position from the start of the audio, in frames.
    pub frame: u64,
    pub kind: IssueKind,
}

impl DecodeIssue {
    /// [`DecodeIssue::frame`] in milliseconds at `rate`.
    pub fn ms(&self, rate: u32) -> u64 {
        (u128::from(self.frame) * 1000 / u128::from(rate.max(1))) as u64
    }
}

/// Kinds of problems of the decode test. `reason` texts are the decoder's short English
/// diagnostics (e.g. `corrupt data`, `flac: subframe padding is not 0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueKind {
    /// A packet failed to decode and was skipped, like playback skips it (a dropout).
    CorruptPacket { reason: String },
    /// The stream jumps ahead by `frames`: audio lost to damage, e.g. FLAC frames that
    /// failed their checksum and were dropped by the reader.
    MissingFrames { frames: u64 },
    /// Reading stopped with an error; the rest of the file was not decoded.
    ReadError { reason: String },
    /// The audio ended `missing` frames before the length the header states (a
    /// truncated file).
    Truncated { missing: u64 },
}

/// Collects the problems of one decode.
#[derive(Clone, Debug, Default)]
pub(crate) struct IssueTracker {
    first: Option<DecodeIssue>,
    count: u32,
    /// Frames decoded so far.
    pub frames: u64,
    /// Frames known to be lost (skipped packets, gaps): no truncation.
    pub lost: u64,
}

impl IssueTracker {
    pub fn record(&mut self, frame: u64, kind: IssueKind) {
        self.count = self.count.saturating_add(1);
        if self.first.is_none() {
            self.first = Some(DecodeIssue { frame, kind });
        }
    }

    /// The result: a stream shorter than `expected` by more than `tolerance` frames
    /// (beyond the frames already reported lost) is truncated. `tolerance` `None` means
    /// the stated length is not reliable enough to judge.
    pub fn finish(
        mut self,
        rate: u32,
        expected: Option<u64>,
        tolerance: Option<u64>,
    ) -> DecodeCheck {
        if let (Some(e), Some(tol)) = (expected, tolerance) {
            let have = self.frames.saturating_add(self.lost);
            if e > have.saturating_add(tol) {
                let at = self.frames;
                self.record(at, IssueKind::Truncated { missing: e - have });
            }
        }
        DecodeCheck {
            rate,
            frames_decoded: self.frames,
            frames_expected: expected,
            first_issue: self.first,
            issue_count: self.count,
        }
    }
}
