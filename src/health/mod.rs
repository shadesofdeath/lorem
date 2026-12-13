//! Library health checks (user request): duplicates, missing or inconsistent tags,
//! track-number gaps, broken files, transcoded "lossless" files and dynamic range.
//!
//! The analysis engine only: pure functions over plain inputs, no UI, threads or
//! storage. Two kinds of checks:
//!
//! * **Per file** — [`analyze()`] decodes a file once and runs the selected [`Checks`]:
//!   dynamic range ([`dr`]: DR value as TT DR Offline computes it, peak, RMS; album DR
//!   with [`dr::album_dr`]), transcode detection ([`lossless`]: a "lossless" file whose
//!   spectrum ends in a lossy encoder's wall), the decode test and the FLAC MD5 check
//!   ([`verify`]). Meant for a background thread: it polls a cancel flag and reports
//!   progress. The analyzers also work stand-alone on samples ([`dr::DrMeter`],
//!   [`lossless::SpectrumAnalyzer`], [`verify::FlacMd5`]); [`fft`] is the FFT they use.
//! * **Library-wide** — over [`TrackRecord`]s (borrowed tag values, e.g.
//!   [`TrackRecord::from_track`] of the library's rows): [`duplicates::find_duplicates`]
//!   groups duplicate tracks and suggests a keeper; [`consistency::check_consistency`]
//!   groups tracks into albums and reports tag issues. Both are hash-based and handle
//!   a 150,000-track library well within a second. [`normalize`] has the text keys
//!   they compare (case, diacritics, punctuation, Turkish `İ`/`ı`, "feat.", remaster
//!   notes).
//!
//! Results are data (enums with values), never user-facing text.

pub mod analyze;
pub mod consistency;
pub mod dr;
pub mod duplicates;
pub mod fft;
pub mod lossless;
pub mod normalize;
pub mod record;
mod source;
pub mod verify;

pub use analyze::{analyze, Checks, FileReport, FormatInfo};
pub use record::TrackRecord;

use crate::audio::decoder::DecodeError;
use crate::sys::SysError;
use std::fmt;

/// Why a file check failed. Damage found in a file that still decodes is not an error
/// but part of the [`FileReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealthError {
    /// The file cannot be opened or decoded at all — for the health center a broken
    /// (or missing) file. The reason is the short one playback gives (`file not found`,
    /// `access denied`, `unsupported format`, …).
    Decode(DecodeError),
    /// A Windows service failed (hashing).
    System(SysError),
    /// The cancel flag was set.
    Cancelled,
}

impl fmt::Display for HealthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HealthError::Decode(e) => write!(f, "{e}"),
            HealthError::System(e) => write!(f, "{e}"),
            HealthError::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for HealthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HealthError::Decode(e) => Some(e),
            HealthError::System(e) => Some(e),
            HealthError::Cancelled => None,
        }
    }
}

impl From<DecodeError> for HealthError {
    fn from(e: DecodeError) -> HealthError {
        HealthError::Decode(e)
    }
}

impl From<SysError> for HealthError {
    fn from(e: SysError) -> HealthError {
        HealthError::System(e)
    }
}
