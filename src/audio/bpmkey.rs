//! BPM and key analysis of a file (Faz 44): decoded with the playback decoders,
//! downmixed to mono, resampled to [`ANALYSIS_RATE`] with the playback resampler and
//! streamed through [`super::tempo`] and [`super::keydetect`]. At most the first
//! [`MAX_SECONDS`] of a track (or CUE region) are analysed.

use super::decoder;
use super::dsp::resample::Resampler;
use super::keydetect::KeyAnalyzer;
use super::tempo::TempoAnalyzer;
use crate::library::musickey::Key;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Sample rate of the analysis (enough for onsets and for pitches up to 2 kHz).
pub const ANALYSIS_RATE: u32 = 11025;
/// Longest stretch analysed, seconds.
pub const MAX_SECONDS: u64 = 600;
/// Frames read per decoder call.
const BLOCK: usize = 4096;

/// What the analysis found; either part may be missing (no pulse, no pitch).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Analysis {
    /// Tempo, 0.1 BPM steps.
    pub bpm: Option<f64>,
    pub key: Option<Key>,
}

/// Streams mono samples at [`ANALYSIS_RATE`] into both analyzers.
pub struct Analyzer {
    tempo: TempoAnalyzer,
    key: KeyAnalyzer,
}

impl Default for Analyzer {
    fn default() -> Analyzer {
        Analyzer::new()
    }
}

impl Analyzer {
    pub fn new() -> Analyzer {
        Analyzer {
            tempo: TempoAnalyzer::new(ANALYSIS_RATE),
            key: KeyAnalyzer::new(ANALYSIS_RATE),
        }
    }

    pub fn push(&mut self, mono: &[f32]) {
        self.tempo.push(mono);
        self.key.push(mono);
    }

    pub fn finish(&self) -> Analysis {
        Analysis {
            bpm: self.tempo.finish(),
            key: self.key.finish().map(|(k, _)| k),
        }
    }
}

/// Analyses mono samples at `rate` (resampled to [`ANALYSIS_RATE`] first).
pub fn analyze(mono: &[f32], rate: u32) -> Analysis {
    let mut a = Analyzer::new();
    if rate == ANALYSIS_RATE {
        a.push(mono);
    } else if let Ok(mut rs) = Resampler::new(rate.max(1), ANALYSIS_RATE, 1) {
        let mut out = Vec::new();
        rs.process(mono, &mut out);
        rs.finish(&mut out);
        a.push(&out);
    }
    a.finish()
}

/// Analyses a file, or the region `start_ms..end_ms` of it. Stops with an error
/// when `cancel` is set; a track with neither a pulse nor a pitch (silence) is an
/// error too.
pub fn analyze_file(
    path: &Path,
    start_ms: u64,
    end_ms: Option<u64>,
    cancel: &AtomicBool,
) -> Result<Analysis, String> {
    let mut dec = decoder::open(path).map_err(|e| e.0)?;
    let spec = dec.spec().clone();
    let ch = (spec.channels as usize).max(1);
    let rate = spec.rate.max(1);
    let mut frame = if start_ms > 0 {
        dec.seek(start_ms).map_err(|e| e.0)?
    } else {
        0
    };
    let limit = frame + MAX_SECONDS * u64::from(rate);
    let end = end_ms
        .map(|e| e * u64::from(rate) / 1000)
        .map_or(limit, |e| e.min(limit));
    let mut resampler = if rate == ANALYSIS_RATE {
        None
    } else {
        Some(Resampler::new(rate, ANALYSIS_RATE, 1)?)
    };
    let mut analyzer = Analyzer::new();
    let mut buf = vec![0.0f32; BLOCK * ch];
    let mut mono = Vec::with_capacity(BLOCK);
    let mut out = Vec::with_capacity(BLOCK);
    let gain = 1.0 / ch as f32;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let left = end.saturating_sub(frame);
        if left == 0 {
            break;
        }
        let want = BLOCK.min(usize::try_from(left).unwrap_or(BLOCK));
        let n = dec.read(&mut buf[..want * ch]).map_err(|e| e.0)?;
        if n == 0 {
            break;
        }
        mono.clear();
        mono.extend(
            buf[..n * ch]
                .chunks_exact(ch)
                .map(|f| f.iter().sum::<f32>() * gain),
        );
        match resampler.as_mut() {
            Some(rs) => {
                out.clear();
                rs.process(&mono, &mut out);
                analyzer.push(&out);
            }
            None => analyzer.push(&mono),
        }
        frame += n as u64;
    }
    if let Some(rs) = resampler.as_mut() {
        out.clear();
        rs.finish(&mut out);
        analyzer.push(&out);
    }
    let a = analyzer.finish();
    if a.bpm.is_none() && a.key.is_none() {
        return Err(crate::t!("analysis.silence").into());
    }
    Ok(a)
}

/// `128` (the tempo as shown: rounded).
pub fn format_bpm(bpm: f64) -> String {
    format!("{}", bpm.round() as i64)
}

/// `128.0` (one decimal).
pub fn format_bpm_exact(bpm: f64) -> String {
    format!("{bpm:.1}")
}

/// The tempo as a tag value: a whole number where the format holds one (ID3v2
/// `TBPM`, MP4 `tmpo`), else one decimal when it has one (`120.5`).
pub fn bpm_tag_text(bpm: f64, path: &Path) -> String {
    let whole = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| {
            matches!(
                e.as_str(),
                "mp3" | "m4a" | "m4b" | "mp4" | "aac" | "wav" | "wave" | "aif" | "aiff" | "aifc"
            )
        });
    let tenths = (bpm * 10.0).round() as i64;
    if whole || tenths % 10 == 0 {
        format_bpm(bpm)
    } else {
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bpm_texts() {
        assert_eq!(format_bpm(127.6), "128");
        assert_eq!(format_bpm_exact(127.56), "127.6");
        assert_eq!(bpm_tag_text(120.5, Path::new("a.flac")), "120.5");
        assert_eq!(bpm_tag_text(120.0, Path::new("a.flac")), "120");
        assert_eq!(bpm_tag_text(120.5, Path::new("a.MP3")), "121");
        assert_eq!(bpm_tag_text(87.04, Path::new("a.m4a")), "87");
    }
}
