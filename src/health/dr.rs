//! Dynamic Range meter after the published "DR" algorithm of the Pleasurize Music
//! Foundation (TT DR Offline Meter), streaming.
//!
//! Per channel the audio is cut into blocks of [`BLOCK_SECONDS`] seconds; the last,
//! shorter block counts too when it holds at least one frame. Of every block:
//!
//! * RMS `= sqrt(2 · mean(x²))` (a full-scale sine reads 1.0, i.e. 0 dB — AES17 dBFS);
//! * peak `= max |x|`.
//!
//! The loudest 20 % of the blocks by RMS (`floor(0.2 · blocks)`, at least one) give the
//! channel's RMS level `rms_top = sqrt(mean(rms²))`; the **second-highest** block peak
//! `peak₂` stands for the channel peak (one isolated peak does not count). Then
//! `DR_channel = 20 · log10(peak₂ / rms_top)` and the track's DR is the mean of the
//! channels, shown rounded (`DR12`, half away from zero) and kept precise.
//!
//! * **Short tracks**: with fewer than two blocks (3 s of audio or less) there is no
//!   second-highest peak, so the track has no DR value ([`DrResult::dr`] is `None`);
//!   peak and RMS are still measured.
//! * **Silent channels** (no block with signal, or a single non-zero block peak) have
//!   no DR and are left out of the mean, so mono material stored with one empty channel
//!   measures like the mono original. A track whose channels are all silent has no DR.
//! * The album value ([`album_dr`]) is the rounded mean of the rounded track values, as
//!   the meter's "Official DR value"; the unrounded mean is kept too.

/// Length of a measurement block.
pub const BLOCK_SECONDS: u32 = 3;

/// Share of the blocks, loudest first, that set a channel's RMS level.
const TOP_SHARE: f64 = 0.2;

/// Measurement of one track: feed interleaved samples with [`DrMeter::push`], then call
/// [`DrMeter::finish`].
#[derive(Clone, Debug)]
pub struct DrMeter {
    channels: usize,
    block_frames: usize,
    /// Frames in the current block so far.
    filled: usize,
    /// Per channel: Σx² and max |x| of the current block.
    sum: Vec<f64>,
    peak: Vec<f32>,
    /// Per channel: (RMS, peak) of every finished block.
    blocks: Vec<Vec<(f64, f64)>>,
    /// Per channel: Σx² over the whole track.
    total: Vec<f64>,
    frames: u64,
}

/// What [`DrMeter::finish`] measured.
#[derive(Clone, Debug, PartialEq)]
pub struct DrResult {
    /// The DR value as shown (`DR12`): [`DrResult::dr_precise`] rounded half away from
    /// zero. `None` when the track has fewer than two blocks or no channel has signal.
    pub dr: Option<i32>,
    /// Mean of the channel values, unrounded.
    pub dr_precise: Option<f64>,
    /// DR of every channel; `None` for a silent channel (and for all channels of a
    /// track with fewer than two blocks).
    pub channel_dr: Vec<Option<f64>>,
    /// Highest sample magnitude of all channels, linear (1.0 = full scale).
    pub peak: f64,
    /// RMS of the whole track over every sample of every channel, with the same
    /// `sqrt(2 · mean(x²))` convention as the blocks (a full-scale sine reads 1.0).
    pub rms: f64,
    /// Blocks per channel, the shorter last block included.
    pub blocks: usize,
    /// Frames measured.
    pub frames: u64,
}

impl DrResult {
    /// [`DrResult::peak`] in dBFS (−∞ for digital silence).
    pub fn peak_dbfs(&self) -> f64 {
        to_db(self.peak)
    }

    /// [`DrResult::rms`] in dBFS (AES17: a full-scale sine is 0 dBFS; −∞ for silence).
    pub fn rms_dbfs(&self) -> f64 {
        to_db(self.rms)
    }
}

/// `20 · log10(linear)`; −∞ for 0.
pub fn to_db(linear: f64) -> f64 {
    if linear > 0.0 {
        20.0 * linear.log10()
    } else {
        f64::NEG_INFINITY
    }
}

impl DrMeter {
    /// A meter for interleaved audio of `channels` channels at `rate` Hz (both at least
    /// one).
    pub fn new(rate: u32, channels: u16) -> DrMeter {
        let ch = usize::from(channels.max(1));
        DrMeter {
            channels: ch,
            block_frames: (rate.max(1) as usize).saturating_mul(BLOCK_SECONDS as usize),
            filled: 0,
            sum: vec![0.0; ch],
            peak: vec![0.0; ch],
            blocks: vec![Vec::new(); ch],
            total: vec![0.0; ch],
            frames: 0,
        }
    }

    /// Adds interleaved frames (a trailing partial frame is ignored).
    pub fn push(&mut self, interleaved: &[f32]) {
        let ch = self.channels;
        let mut rest = &interleaved[..interleaved.len() / ch * ch];
        while !rest.is_empty() {
            let run = (rest.len() / ch).min(self.block_frames - self.filled);
            let (now, later) = rest.split_at(run * ch);
            for c in 0..ch {
                let (mut s, mut p) = (0.0f64, 0.0f32);
                for &x in now.iter().skip(c).step_by(ch) {
                    s += f64::from(x) * f64::from(x);
                    p = p.max(x.abs());
                }
                self.sum[c] += s;
                self.peak[c] = self.peak[c].max(p);
            }
            self.filled += run;
            self.frames += run as u64;
            if self.filled == self.block_frames {
                self.close_block();
            }
            rest = later;
        }
    }

    /// Ends the current block (when it holds any frame).
    fn close_block(&mut self) {
        if self.filled == 0 {
            return;
        }
        let n = self.filled as f64;
        for c in 0..self.channels {
            let rms = (2.0 * self.sum[c] / n).sqrt();
            self.blocks[c].push((rms, f64::from(self.peak[c])));
            self.total[c] += self.sum[c];
            self.sum[c] = 0.0;
            self.peak[c] = 0.0;
        }
        self.filled = 0;
    }

    /// Completes the measurement.
    pub fn finish(mut self) -> DrResult {
        self.close_block();
        let blocks = self.blocks.first().map_or(0, Vec::len);
        let peak = self
            .blocks
            .iter()
            .flatten()
            .map(|&(_, p)| p)
            .fold(0.0, f64::max);
        let samples = self.frames as f64 * self.channels as f64;
        let rms = if samples > 0.0 {
            (2.0 * self.total.iter().sum::<f64>() / samples).sqrt()
        } else {
            0.0
        };
        let channel_dr: Vec<Option<f64>> = self
            .blocks
            .iter()
            .map(|b| if blocks >= 2 { channel_dr(b) } else { None })
            .collect();
        let measured: Vec<f64> = channel_dr.iter().flatten().copied().collect();
        let dr_precise = if measured.is_empty() {
            None
        } else {
            Some(measured.iter().sum::<f64>() / measured.len() as f64)
        };
        DrResult {
            dr: dr_precise.map(|v| v.round() as i32),
            dr_precise,
            channel_dr,
            peak,
            rms,
            blocks,
            frames: self.frames,
        }
    }
}

/// DR of one channel from its (RMS, peak) blocks (at least two); `None` when silent.
fn channel_dr(blocks: &[(f64, f64)]) -> Option<f64> {
    let mut rms: Vec<f64> = blocks.iter().map(|&(r, _)| r).collect();
    let mut peaks: Vec<f64> = blocks.iter().map(|&(_, p)| p).collect();
    rms.sort_by(|a, b| b.total_cmp(a));
    peaks.sort_by(|a, b| b.total_cmp(a));
    let top = ((blocks.len() as f64 * TOP_SHARE).floor() as usize).max(1);
    let mean_square = rms.iter().take(top).map(|r| r * r).sum::<f64>() / top as f64;
    let rms_top = mean_square.sqrt();
    let second_peak = peaks.get(1).copied().unwrap_or(0.0);
    if rms_top > 0.0 && second_peak > 0.0 {
        Some(20.0 * (second_peak / rms_top).log10())
    } else {
        None
    }
}

/// DR of an album.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlbumDr {
    /// Mean of the rounded track values, rounded (the meter's "Official DR value").
    pub dr: i32,
    /// Mean of the unrounded track values.
    pub precise: f64,
    /// Tracks that had a value.
    pub tracks: usize,
}

/// The album DR of its tracks' precise values ([`DrResult::dr_precise`]; rounded values
/// work too). Non-finite values are skipped; `None` without any value.
pub fn album_dr(track_values: &[f64]) -> Option<AlbumDr> {
    let values: Vec<f64> = track_values
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .collect();
    if values.is_empty() {
        return None;
    }
    let n = values.len() as f64;
    let rounded = values.iter().map(|v| v.round()).sum::<f64>() / n;
    Some(AlbumDr {
        dr: rounded.round() as i32,
        precise: values.iter().sum::<f64>() / n,
        tracks: values.len(),
    })
}
