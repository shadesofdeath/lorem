//! Decoder interface (README §8.1): `open(source) -> Box<dyn Decoder>`; `spec()`,
//! `duration()`, `seek(time)`, `read(&mut [f32]) -> frames`, interleaved `f32`.

pub mod dsd;
pub mod sym;

use std::fmt;
use std::path::Path;

/// Stream properties as decoded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub rate: u32,
    pub channels: u16,
    /// Speaker positions (`SPEAKER_*` / Symphonia `Channels` bits), 0 = unknown.
    pub mask: u32,
    /// Bits per sample of the source (0 for lossy codecs).
    pub bits: u16,
    /// Display name: `FLAC`, `MP3`, `AAC`, `ALAC`, `Vorbis`, `PCM`, …
    pub codec: String,
    /// Average bitrate in kbps (0 when unknown).
    pub bitrate_kbps: u32,
    pub lossless: bool,
}

/// Short reason shown as `Cannot play: <file> (<reason>)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError(pub String);

impl DecodeError {
    pub fn new(reason: impl Into<String>) -> DecodeError {
        DecodeError(reason.into())
    }

    pub fn from_io(e: &std::io::Error) -> DecodeError {
        DecodeError::new(match e.kind() {
            std::io::ErrorKind::NotFound => "file not found",
            std::io::ErrorKind::PermissionDenied => "access denied",
            std::io::ErrorKind::UnexpectedEof => "unexpected end of file",
            _ => "read error",
        })
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DecodeError {}

pub trait Decoder: Send {
    fn spec(&self) -> &Spec;

    /// Total length in frames, when known.
    fn frames(&self) -> Option<u64>;

    fn duration_ms(&self) -> Option<u64> {
        let rate = u64::from(self.spec().rate.max(1));
        self.frames().map(|f| f * 1000 / rate)
    }

    /// Seeks to `ms` from the start; returns the frame position reached (sample exact).
    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError>;

    /// Reads up to `out.len() / channels` interleaved frames; `Ok(0)` = end of stream.
    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError>;
}

/// Opens a local file with the first decoder that accepts it.
pub fn open(path: &Path) -> Result<Box<dyn Decoder>, DecodeError> {
    let d = sym::SymphoniaDecoder::open(path)?;
    Ok(Box::new(d))
}
