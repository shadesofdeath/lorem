//! ReplayGain scanner core (README §8.1): EBU R128 integrated loudness, sample and
//! true peak with `ebur128`, reference −18 LUFS, and (Faz 46) the loudness range
//! (EBU Tech 3342 LRA). An album's gain comes from the joint loudness of its tracks
//! (all their gated blocks together), its LRA from all their short-term blocks
//! together, its peaks are the highest track peaks. Tags are stored as `-6.53 dB` and
//! `0.988123`; the peak tag holds the sample peak unless the true peak is asked for.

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
    /// Sample peak of the loudest channel (linear, 1.0 = full scale).
    pub sample_peak: f64,
    /// True peak (4× oversampled below 96 kHz) of the loudest channel, linear; never
    /// below the sample peak.
    pub true_peak: f64,
    /// Loudness range, LU (0 when the track is too short for short-term blocks).
    pub lra: f64,
}

/// Gain, peaks and loudness range of a track or an album.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Values {
    pub gain_db: f64,
    /// Linear.
    pub sample_peak: f64,
    /// Linear.
    pub true_peak: f64,
    /// LU.
    pub lra: f64,
}

impl Values {
    /// `REPLAYGAIN_*_GAIN` / `_PEAK` text; `true_peak`: the peak tag gets the true
    /// peak instead of the sample peak (Faz 46, `playback.rg_true_peak_tags`).
    pub fn texts(&self, true_peak: bool) -> (String, String) {
        let peak = if true_peak {
            self.true_peak
        } else {
            self.sample_peak
        };
        (format_gain(self.gain_db), format_peak(peak))
    }

    /// The true peak in dBTP (−∞ for digital silence is clamped to −200).
    pub fn true_peak_db(&self) -> f64 {
        to_db(self.true_peak)
    }

    /// The sample peak in dBFS.
    pub fn sample_peak_db(&self) -> f64 {
        to_db(self.sample_peak)
    }
}

impl Measurement {
    pub fn values(&self) -> Values {
        Values {
            gain_db: REFERENCE_LUFS - self.loudness,
            sample_peak: self.sample_peak,
            true_peak: self.true_peak,
            lra: self.lra,
        }
    }
}

/// Linear amplitude in dB (at least −200).
pub fn to_db(linear: f64) -> f64 {
    if linear > 1e-10 {
        20.0 * linear.log10()
    } else {
        -200.0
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
    // TRUE_PEAK includes SAMPLE_PEAK; LRA the short-term blocks.
    let mode = Mode::I | Mode::TRUE_PEAK | Mode::LRA;
    let mut state = EbuR128::new(ch as u32, rate, mode).map_err(|e| format!("{e:?}"))?;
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
    let (mut sample_peak, mut true_peak) = (0.0f64, 0.0f64);
    for c in 0..ch as u32 {
        sample_peak = sample_peak.max(state.sample_peak(c).map_err(|e| format!("{e:?}"))?);
        true_peak = true_peak.max(state.true_peak(c).map_err(|e| format!("{e:?}"))?);
    }
    let lra = state.loudness_range().map_err(|e| format!("{e:?}"))?;
    Ok(Measurement {
        state,
        loudness,
        sample_peak,
        true_peak,
        lra: if lra.is_finite() { lra.max(0.0) } else { 0.0 },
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
    let lra = EbuR128::loudness_range_multiple(tracks.iter().map(|m| &m.state)).ok()?;
    Some(Values {
        gain_db: REFERENCE_LUFS - loudness,
        sample_peak: tracks.iter().map(|m| m.sample_peak).fold(0.0, f64::max),
        true_peak: tracks.iter().map(|m| m.true_peak).fold(0.0, f64::max),
        lra: if lra.is_finite() { lra.max(0.0) } else { 0.0 },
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

/// `+0.48 dBTP`, `-1.20 dBTP` (Faz 46; `-0.00` reads `0.00`).
pub fn format_dbtp(db: f64) -> String {
    signed_db(db, "dBTP")
}

/// `-0.10 dBFS`.
pub fn format_dbfs(db: f64) -> String {
    signed_db(db, "dBFS")
}

fn signed_db(db: f64, unit: &str) -> String {
    let v = (db * 100.0).round() / 100.0;
    if v == 0.0 {
        format!("0.00 {unit}")
    } else {
        format!("{v:+.2} {unit}")
    }
}

/// `6.4 LU`.
pub fn format_lra(lu: f64) -> String {
    format!("{:.1} LU", lu.max(0.0))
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
            sample_peak: 1.0,
            true_peak: 1.122,
            lra: 6.43,
        };
        assert_eq!(
            v.texts(false),
            ("-5.00 dB".to_string(), "1.000000".to_string())
        );
        assert_eq!(
            v.texts(true),
            ("-5.00 dB".to_string(), "1.122000".to_string())
        );
        assert_eq!(format_dbtp(v.true_peak_db()), "+1.00 dBTP");
        assert_eq!(format_dbfs(v.sample_peak_db()), "0.00 dBFS");
        assert_eq!(format_dbtp(-0.004), "0.00 dBTP");
        assert_eq!(format_dbtp(-1.2), "-1.20 dBTP");
        assert_eq!(format_lra(v.lra), "6.4 LU");
        assert_eq!(to_db(0.0), -200.0);
    }
}
