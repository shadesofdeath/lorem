//! ReplayGain scanner core (README §8.1): EBU R128 integrated loudness and true peak
//! with `ebur128`, reference −18 LUFS. An album's gain comes from the joint loudness of
//! its tracks (all their gated blocks together), its peak is the highest track peak.
//! Values are stored as `-6.53 dB` and `0.988123`.

use super::decoder;
use ebur128::{EbuR128, Mode};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Loudness that 0 dB of gain corresponds to.
pub const REFERENCE_LUFS: f64 = -18.0;

/// Frames read per decoder call.
const BLOCK: usize = 4096;

/// Loudness measurement of one track.
pub struct Measurement {
    state: EbuR128,
    /// Integrated loudness, LUFS.
    pub loudness: f64,
    /// True peak of the loudest channel (linear, 1.0 = full scale).
    pub peak: f64,
}

/// Gain (dB) and peak (linear) of a track or an album.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Values {
    pub gain_db: f64,
    pub peak: f64,
}

impl Values {
    /// `REPLAYGAIN_*_GAIN` / `_PEAK` text.
    pub fn texts(&self) -> (String, String) {
        (format_gain(self.gain_db), format_peak(self.peak))
    }
}

impl Measurement {
    pub fn values(&self) -> Values {
        Values {
            gain_db: REFERENCE_LUFS - self.loudness,
            peak: self.peak,
        }
    }
}

/// Measures a file, or the region `start_ms..end_ms` of it. Stops early with an error
/// when `cancel` is set. Silence (no block above the absolute gate) has no loudness
/// and is an error.
pub fn measure(
    path: &Path,
    start_ms: u64,
    end_ms: Option<u64>,
    cancel: &AtomicBool,
) -> Result<Measurement, String> {
    let mut dec = decoder::open(path).map_err(|e| e.0)?;
    let spec = dec.spec().clone();
    let ch = (spec.channels as usize).max(1);
    let rate = spec.rate.max(1);
    let mut state =
        EbuR128::new(ch as u32, rate, Mode::I | Mode::TRUE_PEAK).map_err(|e| format!("{e:?}"))?;
    let mut frame = if start_ms > 0 {
        dec.seek(start_ms).map_err(|e| e.0)?
    } else {
        0
    };
    let end = end_ms.map(|e| e * u64::from(rate) / 1000);
    let mut buf = vec![0.0f32; BLOCK * ch];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let mut want = BLOCK;
        if let Some(end) = end {
            let left = end.saturating_sub(frame);
            if left == 0 {
                break;
            }
            want = want.min(left as usize);
        }
        let n = dec.read(&mut buf[..want * ch]).map_err(|e| e.0)?;
        if n == 0 {
            break;
        }
        state
            .add_frames_f32(&buf[..n * ch])
            .map_err(|e| format!("{e:?}"))?;
        frame += n as u64;
    }
    let loudness = state.loudness_global().map_err(|e| format!("{e:?}"))?;
    if !loudness.is_finite() {
        return Err("silence".into());
    }
    let mut peak = 0.0f64;
    for c in 0..ch as u32 {
        peak = peak.max(state.true_peak(c).map_err(|e| format!("{e:?}"))?);
    }
    Ok(Measurement {
        state,
        loudness,
        peak,
    })
}

/// Album values of the measured tracks (`None` without any).
pub fn album(tracks: &[&Measurement]) -> Option<Values> {
    if tracks.is_empty() {
        return None;
    }
    let loudness = EbuR128::loudness_global_multiple(tracks.iter().map(|m| &m.state)).ok()?;
    if !loudness.is_finite() {
        return None;
    }
    Some(Values {
        gain_db: REFERENCE_LUFS - loudness,
        peak: tracks.iter().map(|m| m.peak).fold(0.0, f64::max),
    })
}

/// `-6.53 dB` (no minus sign on a zero).
pub fn format_gain(db: f64) -> String {
    let v = (db * 100.0).round() / 100.0;
    let v = if v == 0.0 { 0.0 } else { v };
    format!("{v:.2} dB")
}

/// `0.988123`.
pub fn format_peak(peak: f64) -> String {
    format!("{:.6}", peak.max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_use_the_stored_format() {
        assert_eq!(format_gain(-6.534), "-6.53 dB");
        assert_eq!(format_gain(2.1), "2.10 dB");
        assert_eq!(format_gain(-0.001), "0.00 dB");
        assert_eq!(format_peak(0.988_123_4), "0.988123");
        assert_eq!(format_peak(-1.0), "0.000000");
        let v = Values {
            gain_db: -5.0,
            peak: 1.0,
        };
        assert_eq!(v.texts(), ("-5.00 dB".to_string(), "1.000000".to_string()));
    }
}
