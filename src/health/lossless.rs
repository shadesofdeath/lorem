//! "Fake lossless" detection: lossless files made from a lossy source, or upsampled to a
//! higher rate, recognized by the brick-wall low-pass the lossy encoder (or the
//! resampler) left in the spectrum.
//!
//! [`SpectrumAnalyzer`] averages the power spectrum of the mono downmix over the whole
//! file (Welch: [`FFT_SIZE`]-point Hann windows, hop = window length, so every sample is
//! analysed once; windows quieter than −70 dBFS RMS are skipped so silence and fades do
//! not dilute the average). [`find_cutoff`] then looks for a brick wall on the averaged
//! spectrum, in dB per FFT bin:
//!
//! 1. For every candidate frequency `f` from 5 kHz to just below Nyquist, the *step* is
//!    the mean level of the 1 kHz up to `f` minus the mean level of the 1 kHz starting
//!    0.5 kHz above `f` (the 0.5 kHz allow for the transition band).
//! 2. A wall needs a step of at least 25 dB, i.e. a fall of at least 16.7 dB/kHz between
//!    the centres of the two windows. Natural roll-offs (tape, old recordings, dark
//!    masters, gentle filters) fall a few dB per kHz and never qualify; even an 8th-order
//!    filter at 16 kHz does not, while lossy encoders cut off within a few hundred hertz.
//! 3. Nothing may come back above the wall: every bin beyond the upper window must stay
//!    20 dB below the level under the wall. The level under the wall must also be real
//!    content, within 65 dB of the median level of 2–10 kHz. The highest candidate is
//!    refined to the largest step in the 1.5 kHz below it; a wall failing these checks
//!    is skipped and the search goes on below it.
//! 4. The cutoff frequency is the highest frequency near the wall where the (43 Hz-
//!    smoothed) level is still within 6 dB of the level just below it (the 0.5 kHz
//!    ending 0.1 kHz lower), while that level is within 20 dB of the passband (the
//!    loudest 1 kHz in the 2 kHz under the wall).
//!
//! [`classify`] turns that into a [`Verdict`]. Up to 48 kHz a cutoff from
//! `min(20.5 kHz, 0.93 · Nyquist)` up is the anti-alias filter of the original A/D
//! conversion (genuine), the 1.5 kHz below that are suspicious (256–320 kbps lossy,
//! but also some early converters), lower cutoffs mean a lossy source. Above 50 kHz a
//! wall up to 25 kHz means the file was upsampled from 44.1 / 48 kHz (or comes from a
//! lossy source when it is below 19 kHz).
//!
//! False-positive risks, inherent to spectral detection: genuine recordings that were
//! band-limited on purpose (32 kHz broadcast masters, restorations with steep filters,
//! chiptune / sample-based music without high-frequency content) look transcoded.
//! False negatives: very quiet or dark material whose content under the cutoff is less
//! than 25 dB above the noise floor, and 320 kbps MP3s whose 20.5 kHz cutoff cannot be
//! told from a converter's filter.

use super::fft::{hann, Complex, RealFft};

/// log₂ of [`FFT_SIZE`].
const FFT_LOG2: u32 = 13;

/// Points of the analysis FFT (5.4 Hz bins at 44.1 kHz).
pub const FFT_SIZE: usize = 1 << FFT_LOG2;

/// Analysable windows a verdict needs (≈ 1.5 s at 44.1 kHz).
pub const MIN_WINDOWS: u64 = 8;

/// Windows whose downmix is quieter than this plain RMS (−70 dBFS) are skipped.
const QUIET_RMS: f64 = 3.162_277_660_168_379_4e-4;

/// Level of bins that never received energy.
const FLOOR_DB: f32 = -200.0;

/// Lowest frequency a cutoff is searched at.
const SEARCH_FROM_HZ: f32 = 5_000.0;
/// Bins this close to Nyquist are ignored (filter artefacts of decoders / resamplers).
const GUARD_HZ: f32 = 200.0;
/// Width of the window just below a candidate cutoff.
const PRE_HZ: f32 = 1_000.0;
/// Transition band allowed between the two windows.
const GAP_HZ: f32 = 500.0;
/// Width of the window above the transition band...
const POST_HZ: f32 = 1_000.0;
/// ...which may shrink to this much next to Nyquist.
const POST_MIN_HZ: f32 = 300.0;
/// How far below its highest qualifying candidate the steepest step is looked for.
const REFINE_HZ: f32 = 1_500.0;
/// Smallest level step of a wall.
const STEP_MIN_DB: f32 = 25.0;
/// Everything above the wall stays this far below the level under it.
const TAIL_MARGIN_DB: f32 = 20.0;
/// The level under the wall is within this of the 2–10 kHz median.
const CONTENT_RANGE_DB: f32 = 65.0;
/// The cutoff is where the level falls this far below the level just under it...
const KNEE_DB: f32 = 6.0;
/// ...which is the mean of this much...
const KNEE_REF_HZ: f32 = 500.0;
/// ...ending this far below the candidate...
const KNEE_REF_GAP_HZ: f32 = 100.0;
/// ...and must be within this of the passband level...
const KNEE_RANGE_DB: f32 = 20.0;
/// ...which is the loudest window of this much under the wall.
const KNEE_SEARCH_HZ: f32 = 2_000.0;
/// Smoothing width of the cutoff search.
const SMOOTH_HZ: f32 = 43.0;

/// Below 48 kHz: cutoffs from here are the converter's anti-alias filter (genuine)...
const GENUINE_FROM_HZ: f32 = 20_500.0;
/// ...or from this share of Nyquist, when lower (32 kHz files).
const GENUINE_NYQUIST_SHARE: f32 = 0.93;
/// Width of the suspicious band below the genuine edge.
const SUSPICIOUS_BAND_HZ: f32 = 1_500.0;
/// Files above this rate are high resolution...
const HI_RES_ABOVE: u32 = 50_000;
/// ...and a wall below this means upsampled material.
const HI_RES_EDGE_HZ: f32 = 25_000.0;
/// Hi-res walls below this are lossy sources rather than plain upsampling.
const HI_RES_LOSSY_BELOW_HZ: f32 = 19_000.0;

/// Averaged power spectrum of a file: feed interleaved samples with
/// [`SpectrumAnalyzer::push`], then call [`SpectrumAnalyzer::finish`].
#[derive(Clone, Debug)]
pub struct SpectrumAnalyzer {
    rate: u32,
    channels: usize,
    fft: RealFft,
    window: Vec<f32>,
    /// Downmix samples of the window being filled.
    pending: Vec<f32>,
    /// Windowed copy handed to the FFT.
    frame: Vec<f32>,
    bins: Vec<Complex>,
    /// Σ|X|² per bin over the analysed windows.
    acc: Vec<f64>,
    windows: u64,
    windows_total: u64,
}

/// The averaged spectrum [`SpectrumAnalyzer::finish`] returns.
#[derive(Clone, Debug, PartialEq)]
pub struct Spectrum {
    pub rate: u32,
    pub fft_size: usize,
    /// Mean power of every bin from DC to Nyquist (`fft_size / 2 + 1` values) in dB,
    /// scaled so that a full-scale sine centred on a bin reads 0 dB. Bins without any
    /// energy read −200 dB.
    pub db: Vec<f32>,
    /// Windows averaged (loud enough).
    pub windows: u64,
    /// Complete windows seen, quiet ones included.
    pub windows_total: u64,
}

impl Spectrum {
    /// Width of one bin in hertz.
    pub fn bin_hz(&self) -> f32 {
        self.rate as f32 / self.fft_size.max(1) as f32
    }

    pub fn nyquist_hz(&self) -> f32 {
        self.rate as f32 / 2.0
    }

    /// Level of the bin nearest to `hz` (−200 dB outside the spectrum).
    pub fn level_at(&self, hz: f32) -> f32 {
        let bin = (hz / self.bin_hz()).round();
        if bin < 0.0 {
            return FLOOR_DB;
        }
        self.db.get(bin as usize).copied().unwrap_or(FLOOR_DB)
    }
}

/// A brick-wall low-pass found by [`find_cutoff`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cutoff {
    /// Highest frequency still within 6 dB of the level just below it (see the module
    /// documentation): the −6 dB point of the low-pass.
    pub hz: f32,
    /// Fall across the wall in dB per kHz: [`Cutoff::drop_db`] over the distance between
    /// the centres of the window below the wall and the one above it (1.5 kHz, less
    /// next to Nyquist).
    pub steepness: f32,
    /// Mean level of the 1 kHz below the wall minus that of the window above it.
    pub drop_db: f32,
}

/// Outcome of the transcode check.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// No brick wall below the original converter's anti-alias filter.
    Genuine,
    /// A brick wall just below the genuine range (e.g. 19–20.5 kHz at 44.1 kHz): a
    /// high-bitrate lossy source is possible, so is an early converter's filter.
    Suspicious { cutoff_hz: f32, steepness: f32 },
    /// A brick wall well inside the audio band: the file was made from a lossy source
    /// (or, for hi-res files, upsampled). `likely_source` is a short technical label
    /// such as `MP3 ≤ 128 kbps`; `confidence` is 0.5–1.0, growing with the drop.
    Transcoded {
        cutoff_hz: f32,
        likely_source: &'static str,
        confidence: f32,
    },
    /// No verdict possible.
    Inconclusive { reason: InconclusiveReason },
}

/// Why the transcode check gave no verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InconclusiveReason {
    /// Less than [`MIN_WINDOWS`] windows of audio (≈ 1.5 s at 44.1 kHz).
    TooShort,
    /// Less than [`MIN_WINDOWS`] windows louder than −70 dBFS (silence included).
    TooQuiet,
    /// Sample rate below 32 kHz: no high band to inspect.
    LowSampleRate,
    /// The file itself is lossy: the check is only meaningful for lossless files.
    LossySource,
}

/// Everything the transcode check found about one file.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumReport {
    pub verdict: Verdict,
    /// The brick wall found, also when the verdict is [`Verdict::Genuine`] (a
    /// converter's anti-alias filter near Nyquist).
    pub cutoff: Option<Cutoff>,
    /// The averaged spectrum, for display; `None` when the check was skipped (lossy
    /// source, low sample rate).
    pub spectrum: Option<Spectrum>,
}

impl SpectrumReport {
    /// The report of a file the check does not apply to.
    pub fn skipped(reason: InconclusiveReason) -> SpectrumReport {
        SpectrumReport {
            verdict: Verdict::Inconclusive { reason },
            cutoff: None,
            spectrum: None,
        }
    }

    /// The report of an analysed spectrum.
    pub fn of(spectrum: Spectrum, lossless: bool) -> SpectrumReport {
        SpectrumReport {
            verdict: classify(&spectrum, lossless),
            cutoff: find_cutoff(&spectrum),
            spectrum: Some(spectrum),
        }
    }
}

/// Whether a file of this kind can be checked: `None` if so, else why not.
pub fn ineligible(rate: u32, lossless: bool) -> Option<InconclusiveReason> {
    if !lossless {
        Some(InconclusiveReason::LossySource)
    } else if rate < 32_000 {
        Some(InconclusiveReason::LowSampleRate)
    } else {
        None
    }
}

impl SpectrumAnalyzer {
    /// An analyzer for interleaved audio of `channels` channels at `rate` Hz.
    pub fn new(rate: u32, channels: u16) -> SpectrumAnalyzer {
        let fft = RealFft::with_log2(FFT_LOG2);
        let bins = fft.bins();
        SpectrumAnalyzer {
            rate,
            channels: usize::from(channels.max(1)),
            fft,
            window: hann(FFT_SIZE),
            pending: Vec::with_capacity(FFT_SIZE),
            frame: vec![0.0; FFT_SIZE],
            bins: vec![Complex::ZERO; bins],
            acc: vec![0.0; bins],
            windows: 0,
            windows_total: 0,
        }
    }

    /// Adds interleaved frames (a trailing partial frame is ignored).
    pub fn push(&mut self, interleaved: &[f32]) {
        let ch = self.channels;
        let scale = 1.0 / ch as f32;
        let mut frames = interleaved.chunks_exact(ch);
        loop {
            let room = FFT_SIZE - self.pending.len();
            if ch == 1 {
                self.pending
                    .extend(frames.by_ref().take(room).map(|f| f[0]));
            } else {
                self.pending.extend(
                    frames
                        .by_ref()
                        .take(room)
                        .map(|f| f.iter().sum::<f32>() * scale),
                );
            }
            if self.pending.len() < FFT_SIZE {
                break;
            }
            self.analyse_window();
            self.pending.clear();
        }
    }

    /// Adds the full window in `pending` to the average (unless it is quiet).
    fn analyse_window(&mut self) {
        self.windows_total += 1;
        let energy: f64 = self
            .pending
            .iter()
            .map(|&x| f64::from(x) * f64::from(x))
            .sum();
        if (energy / FFT_SIZE as f64).sqrt() < QUIET_RMS {
            return;
        }
        for (f, (&x, &w)) in self
            .frame
            .iter_mut()
            .zip(self.pending.iter().zip(&self.window))
        {
            *f = x * w;
        }
        if !self.fft.forward(&self.frame, &mut self.bins) {
            return;
        }
        for (a, c) in self.acc.iter_mut().zip(&self.bins) {
            *a += f64::from(c.norm_sqr());
        }
        self.windows += 1;
    }

    /// The averaged spectrum. A last, incomplete window is not analysed.
    pub fn finish(self) -> Spectrum {
        // A full-scale sine on a bin gives |X| = Σw / 2 = n / 4 with a periodic Hann
        // window: scale by (4 / n)² so that it reads 0 dB.
        let scale = (4.0 / FFT_SIZE as f64).powi(2) / self.windows.max(1) as f64;
        let db = self
            .acc
            .iter()
            .map(|&p| {
                let v = p * scale;
                if v > 0.0 {
                    ((10.0 * v.log10()) as f32).max(FLOOR_DB)
                } else {
                    FLOOR_DB
                }
            })
            .collect();
        Spectrum {
            rate: self.rate,
            fft_size: FFT_SIZE,
            db,
            windows: self.windows,
            windows_total: self.windows_total,
        }
    }
}

/// Looks for a brick-wall low-pass in `spectrum` (see the module documentation).
pub fn find_cutoff(spectrum: &Spectrum) -> Option<Cutoff> {
    let db = &spectrum.db;
    let n = db.len();
    let bin_hz = spectrum.bin_hz();
    if n < 64 || bin_hz <= 0.0 {
        return None;
    }
    let bins = |hz: f32| ((hz / bin_hz).round() as usize).max(1);
    let top = (((spectrum.nyquist_hz() - GUARD_HZ) / bin_hz)
        .floor()
        .max(0.0) as usize)
        .min(n - 1);
    let (pre, gap, post, post_min) = (bins(PRE_HZ), bins(GAP_HZ), bins(POST_HZ), bins(POST_MIN_HZ));
    let start = ((SEARCH_FROM_HZ / bin_hz).ceil() as usize).max(pre);
    // The window above a candidate needs `post_min` bins up to `top`.
    let last = (top + 1).checked_sub(gap + post_min)?;
    if last < start {
        return None;
    }
    let mut prefix = Vec::with_capacity(n + 1);
    prefix.push(0.0f64);
    let mut running = 0.0f64;
    for &v in db {
        running += f64::from(v);
        prefix.push(running);
    }
    // Mean of the bins `a..b` (b > a).
    let mean = |a: usize, b: usize| ((prefix[b] - prefix[a]) / (b - a) as f64) as f32;
    let post_end = |j: usize| (j + gap + post).min(top + 1);
    let below = |j: usize| mean(j + 1 - pre, j + 1);
    let step = |j: usize| below(j) - mean(j + gap, post_end(j));
    // Levels under a wall must reach this: programme material, not a step in the noise
    // floor (the median of 2–10 kHz minus the content range).
    let (ref_lo, ref_hi) = (bins(2_000.0), bins(10_000.0).min(top));
    let content = if ref_hi > ref_lo {
        let mut band: Vec<f32> = db[ref_lo..ref_hi].to_vec();
        let mid = band.len() / 2;
        let (_, median, _) = band.select_nth_unstable_by(mid, f32::total_cmp);
        *median - CONTENT_RANGE_DB
    } else {
        f32::MIN
    };

    // From the top down: the highest candidate with a large enough step, refined to the
    // largest step in the 1.5 kHz below it. A wall that fails the checks makes the
    // search go on below it.
    let mut upper = last;
    let (wall, drop_db) = loop {
        let highest = (start..=upper).rev().find(|&j| step(j) >= STEP_MIN_DB)?;
        let from = highest.saturating_sub(bins(REFINE_HZ)).max(start);
        let (wall, drop_db) = (from..=highest)
            .map(|j| (j, step(j)))
            .max_by(|a, b| a.1.total_cmp(&b.1))?;
        let level = below(wall);
        // Nothing may come back above the window over the wall.
        let tail = db
            .get(post_end(wall)..=top)
            .map_or(f32::MIN, |t| t.iter().copied().fold(f32::MIN, f32::max));
        if tail <= level - TAIL_MARGIN_DB && level >= content {
            break (wall, drop_db);
        }
        if from <= start {
            return None;
        }
        upper = from - 1;
    };

    // The knee: the highest frequency up to `gap` above the wall whose smoothed level
    // is within 6 dB of its local reference (the level just below it), where that
    // reference is still near the passband level (the loudest 1 kHz under the wall),
    // not on the way down or in the floor. The largest step can sit well above the
    // cutoff when the stopband keeps falling (a filter rather than a codec's cut to the
    // noise floor), so the knee is not tied to the wall itself; a local reference keeps
    // a naturally falling spectrum from pulling the knee down.
    let low = wall.saturating_sub(bins(KNEE_SEARCH_HZ)).max(start);
    let passband = (low..=wall).map(below).fold(f32::MIN, f32::max);
    let (ref_len, ref_gap) = (bins(KNEE_REF_HZ), bins(KNEE_REF_GAP_HZ));
    let local = |k: usize| mean(k + 1 - ref_gap - ref_len, k + 1 - ref_gap);
    let half = bins(SMOOTH_HZ) / 2;
    let smooth = |k: usize| mean(k.saturating_sub(half), (k + half + 1).min(n));
    let knee = (low..=wall + gap)
        .rev()
        .find(|&k| {
            let reference = local(k);
            smooth(k) >= reference - KNEE_DB && reference >= passband - KNEE_RANGE_DB
        })
        .unwrap_or(wall);
    let span_khz = (pre as f32 / 2.0 + gap as f32 + (post_end(wall) - wall - gap) as f32 / 2.0)
        * bin_hz
        / 1000.0;
    Some(Cutoff {
        hz: knee as f32 * bin_hz,
        steepness: drop_db / span_khz.max(f32::EPSILON),
        drop_db,
    })
}

/// The verdict on an averaged spectrum of a file that is `lossless` or not.
pub fn classify(spectrum: &Spectrum, lossless: bool) -> Verdict {
    if let Some(reason) = ineligible(spectrum.rate, lossless) {
        return Verdict::Inconclusive { reason };
    }
    if spectrum.windows_total < MIN_WINDOWS {
        return Verdict::Inconclusive {
            reason: InconclusiveReason::TooShort,
        };
    }
    if spectrum.windows < MIN_WINDOWS {
        return Verdict::Inconclusive {
            reason: InconclusiveReason::TooQuiet,
        };
    }
    match find_cutoff(spectrum) {
        Some(cutoff) => verdict_for(spectrum.rate, cutoff),
        None => Verdict::Genuine,
    }
}

/// The verdict on a brick wall at `cutoff` in a file at `rate`.
fn verdict_for(rate: u32, cutoff: Cutoff) -> Verdict {
    let hz = cutoff.hz;
    let confidence = (0.5 + (cutoff.drop_db - STEP_MIN_DB) / 70.0).clamp(0.5, 1.0);
    let transcoded = |likely_source| Verdict::Transcoded {
        cutoff_hz: hz,
        likely_source,
        confidence,
    };
    if rate > HI_RES_ABOVE {
        return if hz < HI_RES_LOSSY_BELOW_HZ {
            transcoded(lossy_source(hz))
        } else if hz < HI_RES_EDGE_HZ {
            transcoded(if hz < 22_100.0 {
                "44.1 kHz source (upsampled)"
            } else {
                "48 kHz source (upsampled)"
            })
        } else {
            Verdict::Genuine
        };
    }
    let genuine_from = GENUINE_FROM_HZ.min(GENUINE_NYQUIST_SHARE * rate as f32 / 2.0);
    if hz >= genuine_from {
        Verdict::Genuine
    } else if hz >= genuine_from - SUSPICIOUS_BAND_HZ {
        Verdict::Suspicious {
            cutoff_hz: hz,
            steepness: cutoff.steepness,
        }
    } else {
        transcoded(lossy_source(hz))
    }
}

/// The lossy source a cutoff typically comes from (LAME's and older encoders' low-pass
/// frequencies; AAC encoders are similar at similar rates).
fn lossy_source(hz: f32) -> &'static str {
    if hz < 12_000.0 {
        "lossy ≤ 64 kbps"
    } else if hz < 15_300.0 {
        "MP3 ~96 kbps"
    } else if hz < 16_600.0 {
        "MP3 ≤ 128 kbps"
    } else if hz < 17_800.0 {
        "MP3 128–160 kbps"
    } else {
        "MP3 ~192 kbps"
    }
}
