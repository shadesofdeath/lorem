//! One-pass analysis of a file: the file is decoded once and every selected check is
//! fed from the same samples — dynamic range ([`super::dr`]), the transcode check
//! ([`super::lossless`]), the decode test and the FLAC MD5 check ([`super::verify`]).
//!
//! Runs on the caller's (background) thread; `cancel` is polled between packets and
//! `progress` receives the decoded share (0–1) in steps of at least 1 % when the file
//! states its length, and 1.0 at the end.

use super::dr::{DrMeter, DrResult};
use super::lossless::{self, SpectrumAnalyzer, SpectrumReport};
use super::source;
pub use super::source::FormatInfo;
use super::verify::{self, DecodeCheck, FlacMd5, Md5Check, StreamInfo};
use super::HealthError;
use crate::audio::decoder::DecodeError;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Which checks [`analyze`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Checks {
    /// Dynamic range, peak and RMS ([`super::dr`]).
    pub dynamic_range: bool,
    /// Transcode ("fake lossless") detection ([`super::lossless`]); lossless files at
    /// 32 kHz or more only, others report the reason.
    pub spectrum: bool,
    /// The decode test: problems with positions, decoded against stated length.
    pub decode: bool,
    /// The FLAC STREAMINFO MD5 against the decoded audio (other files: `NotFlac`).
    pub flac_md5: bool,
}

impl Checks {
    /// Every check.
    pub const ALL: Checks = Checks {
        dynamic_range: true,
        spectrum: true,
        decode: true,
        flac_md5: true,
    };

    /// No check: [`analyze`] only opens the file and reports its format.
    pub const NONE: Checks = Checks {
        dynamic_range: false,
        spectrum: false,
        decode: false,
        flac_md5: false,
    };
}

/// What [`analyze`] found; a check that was not selected is `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct FileReport {
    pub format: FormatInfo,
    /// Frames decoded (0 when no selected check needed decoding).
    pub frames_decoded: u64,
    pub dynamic_range: Option<DrResult>,
    pub spectrum: Option<SpectrumReport>,
    pub decode: Option<DecodeCheck>,
    pub flac_md5: Option<Md5Check>,
}

impl FileReport {
    /// Seconds of audio decoded.
    pub fn decoded_seconds(&self) -> f64 {
        self.frames_decoded as f64 / f64::from(self.format.rate.max(1))
    }
}

/// Analyzes the file at `path` with the selected `checks` in one decode.
///
/// Fails when the file cannot be opened or decoded at all ([`HealthError::Decode`]),
/// when hashing fails ([`HealthError::System`]) and with [`HealthError::Cancelled`]
/// when `cancel` is set. Damage found while decoding is not an error: it is reported
/// in [`FileReport::decode`] (and the other checks cover the audio that did decode).
///
/// CUE sub-tracks are not separated: the whole file is analyzed.
pub fn analyze(
    path: &Path,
    checks: Checks,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<FileReport, HealthError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(HealthError::Cancelled);
    }
    // STREAMINFO first: whether to keep FLAC's integers for the MD5.
    let streaminfo = if checks.flac_md5 {
        verify::read_streaminfo(path).map_err(|e| DecodeError::from_io(&e))?
    } else {
        None
    };
    let expected_md5 = streaminfo.as_ref().and_then(|s| s.md5);
    let mut src = source::open(path, expected_md5.is_some())?;
    let format = src.info().clone();

    let spectrum_skip = lossless::ineligible(format.rate, format.lossless);
    let mut dr = checks
        .dynamic_range
        .then(|| DrMeter::new(format.rate, format.channels));
    let mut spectrum = (checks.spectrum && spectrum_skip.is_none())
        .then(|| SpectrumAnalyzer::new(format.rate, format.channels));
    let md5_bits = streaminfo.as_ref().map_or(format.bits, |s| s.bits);
    let mut md5 = match expected_md5 {
        Some(_) => Some(FlacMd5::new(md5_bits)?),
        None => None,
    };
    let mut md5_unsupported = false;

    let needs_decode = dr.is_some() || spectrum.is_some() || md5.is_some() || checks.decode;
    if needs_decode {
        let total = format.frames_expected;
        let mut reported = 0.0f32;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(HealthError::Cancelled);
            }
            let Some(chunk) = src.next_chunk() else {
                break;
            };
            if let Some(m) = dr.as_mut() {
                m.push(chunk.samples);
            }
            if let Some(s) = spectrum.as_mut() {
                s.push(chunk.samples);
            }
            if let Some(h) = md5.as_mut() {
                match chunk.ints {
                    Some(ints) => h.push_ints(ints)?,
                    None if md5_bits <= 24 => h.push_f32(chunk.samples)?,
                    None => md5_unsupported = true,
                }
            }
            if let Some(total) = total {
                let share = (src.frames_decoded() as f64 / total as f64).min(1.0) as f32;
                if share - reported >= 0.01 {
                    reported = share;
                    progress(share);
                }
            }
        }
    }
    let frames_decoded = src.frames_decoded();
    let decode = if checks.decode {
        Some(src.finish())
    } else {
        None
    };

    let flac_md5 = if checks.flac_md5 {
        Some(match (streaminfo, md5) {
            (None, _) => Md5Check::NotFlac,
            (Some(_), _) if md5_unsupported => Md5Check::Unsupported,
            (
                Some(StreamInfo {
                    md5: Some(expected),
                    ..
                }),
                Some(hash),
            ) => {
                let actual = hash.finish()?;
                if actual == expected {
                    Md5Check::Match
                } else {
                    Md5Check::Mismatch { expected, actual }
                }
            }
            (Some(_), _) => Md5Check::Unavailable,
        })
    } else {
        None
    };
    let spectrum = if checks.spectrum {
        match (spectrum, spectrum_skip) {
            (Some(a), _) => Some(SpectrumReport::of(a.finish(), format.lossless)),
            (None, Some(reason)) => Some(SpectrumReport::skipped(reason)),
            (None, None) => None,
        }
    } else {
        None
    };
    progress(1.0);
    Ok(FileReport {
        format,
        frames_decoded,
        dynamic_range: dr.map(DrMeter::finish),
        spectrum,
        decode,
        flac_md5,
    })
}
