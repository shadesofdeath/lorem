//! File conversion (the converter, added on the user's request beyond README §3):
//! streaming encoders that write one output file each.
//!
//! Every encoder takes interleaved `f32` frames in [-1, 1] at the rate and channel
//! count it was created with, quantizes where the format stores integers
//! ([`quantize::Quantizer`]) and writes the file incrementally; [`Encoder::finish`]
//! completes what can only be known at the end (lengths, seek tables, checksums).
//! Tags and pictures are written afterwards by `crate::tags`.

pub mod convert;
pub mod flac;
pub mod ogg;
pub mod opus;
pub mod quantize;
pub mod system;
pub mod wav;

use std::fmt;

/// Why a conversion step failed.
#[derive(Debug)]
pub enum TranscodeError {
    Io(std::io::Error),
    /// The format cannot take this input (rate, channel count, bit depth).
    Unsupported(String),
    /// The encoder itself reported an error.
    Encoder(String),
}

impl fmt::Display for TranscodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TranscodeError::Io(e) => write!(f, "{e}"),
            TranscodeError::Unsupported(s) | TranscodeError::Encoder(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for TranscodeError {}

impl From<std::io::Error> for TranscodeError {
    fn from(e: std::io::Error) -> Self {
        TranscodeError::Io(e)
    }
}

/// Input of an encoder: interleaved frames at `rate`, `channels` samples each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PcmSpec {
    pub rate: u32,
    pub channels: u16,
    /// Speaker positions (`SPEAKER_*` bits), 0 = unknown / default order.
    pub mask: u32,
}

/// A streaming encoder writing one output file.
pub trait Encoder: Send {
    /// Encodes whole frames: `interleaved.len()` is a multiple of the channel count.
    fn write(&mut self, interleaved: &[f32]) -> Result<(), TranscodeError>;

    /// Flushes buffered audio and completes the file. Dropping an encoder without
    /// calling this leaves a partial file, which the caller deletes.
    fn finish(self: Box<Self>) -> Result<(), TranscodeError>;
}
