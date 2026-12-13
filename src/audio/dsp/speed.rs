//! Pitch-preserving playback speed (README §8.1 "Hız": 0.50–2.00×, step 0.05;
//! 1.00× = completely bypassed) with WSOLA (waveform-similarity overlap-add).
//!
//! Design:
//!
//! * Frames of 32 ms (`2·hs` samples) with a periodic Hann window at 50 % overlap; the
//!   synthesis hop `hs` is 16 ms and overlapping windows sum to exactly one.
//! * Output frame `k` is the input segment starting near the nominal analysis position
//!   `k · hs · speed`. The start is moved by up to ±12 ms to the position whose first
//!   half best matches the natural continuation of the previous segment (maximum
//!   normalised cross-correlation), so consecutive segments overlap in phase.
//! * The search runs on a mono mix of all channels, so every channel uses the same
//!   segment boundaries and the channels stay sample-aligned. It is coarse-to-fine: a
//!   grid of about 11 kHz first, then sample-exact around the best candidate.
//! * The first output samples of a stream are the input verbatim (no fade-in), and the
//!   result does not depend on how the input is split into `process` calls.
//! * At 1.00× the input is copied verbatim. Switching to 1.00× mid-stream first emits
//!   the buffered input from the natural continuation point of the last segment, so
//!   the switch is seamless; switching away from 1.00× starts a fresh stream.
//! * `flush` finishes the stream: remaining full segments, then the rest of the input
//!   verbatim, trimmed so that the total output is `input_frames / speed`.
//!
//! `process` and `flush` never allocate except to grow the caller's output vector; the
//! internal buffers are sized in `new`. Input may be split anywhere: a partial frame at
//! the end of a `process` call is carried over to the next call (`flush` drops it).

use std::f64::consts::PI;

/// Slowest supported speed.
pub const MIN_SPEED: f32 = 0.5;
/// Fastest supported speed.
pub const MAX_SPEED: f32 = 2.0;
/// Speed resolution; [`TimeStretch::set_speed`] rounds to this grid.
pub const SPEED_STEP: f32 = 0.05;

const HOP_SECS: f64 = 0.016;
const SEEK_SECS: f64 = 0.012;
const SEARCH_RATE: f64 = 11_025.0;

/// WSOLA time stretcher for interleaved `f32` audio.
#[derive(Clone, Debug)]
pub struct TimeStretch {
    sample_rate: u32,
    channels: usize,
    speed: f32,
    /// Synthesis hop = half the frame length, in frames.
    hs: usize,
    /// Search radius around the nominal position, in frames.
    seek: usize,
    /// Grid step of the coarse search.
    decim: usize,
    /// Periodic Hann window of `2 · hs` samples.
    window: Vec<f32>,
    /// Input frames (interleaved), fixed capacity `cap` frames.
    buf: Vec<f32>,
    /// Mono mix of `buf` used for the similarity search.
    mono: Vec<f32>,
    cap: usize,
    /// Valid frames in `buf`.
    len: usize,
    /// Stream position (frames) of `buf[0]`.
    start: i64,
    /// Windowed second half of the previous segment (`hs` frames, interleaved).
    tail: Vec<f32>,
    /// Frames received since the stream started.
    received: i64,
    /// Segments emitted since the stream started.
    steps: u64,
    /// Nominal (unrounded) analysis position of the last segment.
    ana: f64,
    /// Input span represented by the output emitted so far.
    covered: f64,
    /// Start position of the last segment.
    prev: i64,
    /// Output frames emitted since the stream started.
    emitted: u64,
    /// Samples of an incomplete frame left over from the previous `process` call.
    carry: Vec<f32>,
    carry_len: usize,
}

impl TimeStretch {
    /// A stretcher for the given format, initially at 1.00× (bypass).
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let channels = channels.max(1);
        let rate = if sample_rate == 0 {
            44_100.0
        } else {
            f64::from(sample_rate)
        };
        let hs = ((rate * HOP_SECS).round() as usize).max(32);
        let seek = ((rate * SEEK_SECS).round() as usize).max(16);
        let decim = ((rate / SEARCH_RATE).round() as usize).max(1);
        let n = 2 * hs;
        let window = (0..n)
            .map(|i| (0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos()) as f32)
            .collect();
        // Worst-case span needed for one segment is 3.5·hs + 2·seek (see `compact`).
        let cap = 3 * n + 4 * seek + 64;
        Self {
            sample_rate,
            channels,
            speed: 1.0,
            hs,
            seek,
            decim,
            window,
            buf: vec![0.0; cap * channels],
            mono: vec![0.0; cap],
            cap,
            len: 0,
            start: 0,
            tail: vec![0.0; hs * channels],
            received: 0,
            steps: 0,
            ana: 0.0,
            covered: 0.0,
            prev: 0,
            emitted: 0,
            carry: vec![0.0; channels],
            carry_len: 0,
        }
    }

    /// Sets the speed: rounded to the 0.05 grid and clamped to 0.50–2.00 (NaN → 1.00).
    /// Takes effect with the next segment; no state is lost.
    pub fn set_speed(&mut self, speed: f32) {
        let s = if speed.is_finite() {
            ((speed * 20.0).round() / 20.0).clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        self.speed = if (s - 1.0).abs() < 1e-4 { 1.0 } else { s };
    }

    /// Current speed.
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// True at exactly 1.00×, where `process` copies the input verbatim.
    pub fn is_bypass(&self) -> bool {
        self.speed == 1.0
    }

    /// Sample rate given to `new`.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Channel count (at least 1).
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Appends the stretched version of `input` to `output`. While stretching, output
    /// lags the input by up to about 50 ms; call [`TimeStretch::flush`] at the end of
    /// the stream.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if self.is_bypass() {
            self.drain(output);
            output.extend_from_slice(input);
            return;
        }
        let ch = self.channels;
        let mut input = input;
        if self.carry_len > 0 {
            // Complete the frame left over from the previous call first.
            let take = ch.saturating_sub(self.carry_len).min(input.len());
            let (head, rest) = input.split_at_checked(take).unwrap_or((input, &[]));
            if let Some(dst) = self.carry.get_mut(self.carry_len..self.carry_len + take) {
                for (d, s) in dst.iter_mut().zip(head) {
                    *d = *s;
                }
            }
            self.carry_len += take;
            input = rest;
            if self.carry_len < ch {
                return;
            }
            let frame = std::mem::take(&mut self.carry);
            self.stretch_frames(&frame, output);
            self.carry = frame;
            self.carry_len = 0;
        }
        let whole = input.len() - input.len() % ch;
        let (frames, partial) = input.split_at_checked(whole).unwrap_or((&[], &[]));
        self.stretch_frames(frames, output);
        for (d, s) in self.carry.iter_mut().zip(partial) {
            *d = *s;
        }
        self.carry_len = partial.len();
    }

    /// Feeds whole frames through the WSOLA engine.
    fn stretch_frames(&mut self, frames: &[f32], output: &mut Vec<f32>) {
        let ch = self.channels;
        let mut rest = frames;
        loop {
            let take = self.cap.saturating_sub(self.len).min(rest.len() / ch);
            let Some((head, remaining)) = rest.split_at_checked(take * ch) else {
                break;
            };
            self.push_frames(head);
            rest = remaining;
            let mut stepped = false;
            while self.try_step(output, false) {
                stepped = true;
            }
            self.compact();
            if rest.is_empty() || (take == 0 && !stepped) {
                break;
            }
        }
    }

    /// Ends the stream: emits everything still buffered so that the total output is
    /// `input_frames / speed` (rounded), then resets for a new stream. At 1.00× it only
    /// emits input still buffered from before a switch to 1.00×.
    pub fn flush(&mut self, output: &mut Vec<f32>) {
        if self.is_bypass() {
            self.drain(output);
            return;
        }
        // An incomplete frame at the very end of the stream cannot be played.
        self.carry_len = 0;
        if self.steps == 0 && self.len == 0 {
            self.reset();
            return;
        }
        let ch = self.channels;
        let base_len = output.len();
        let remaining = ((self.received as f64 - self.covered) / f64::from(self.speed)).max(0.0);
        let target = self.emitted + remaining.round() as u64;
        if self.steps > 0 {
            while self.emitted < target && self.try_step(output, true) {}
        }
        let emitted = self.emitted;
        let before_raw = output.len();
        self.drain(output);
        let total = emitted + ((output.len() - before_raw) / ch) as u64;
        if total > target {
            let excess = usize::try_from(total - target).unwrap_or(usize::MAX);
            let new_len = output
                .len()
                .saturating_sub(excess.saturating_mul(ch))
                .max(base_len);
            output.truncate(new_len);
        }
    }

    /// Drops all buffered audio and starts a new stream (use on seek or track change).
    pub fn reset(&mut self) {
        self.len = 0;
        self.start = 0;
        self.received = 0;
        self.steps = 0;
        self.ana = 0.0;
        self.covered = 0.0;
        self.prev = 0;
        self.emitted = 0;
        self.tail.fill(0.0);
        self.carry_len = 0;
    }

    fn push_frames(&mut self, frames: &[f32]) {
        let ch = self.channels;
        let n = (frames.len() / ch).min(self.cap.saturating_sub(self.len));
        if n == 0 {
            return;
        }
        let base = self.len;
        let (Some(dst), Some(mono)) = (
            self.buf.get_mut(base * ch..(base + n) * ch),
            self.mono.get_mut(base..base + n),
        ) else {
            return;
        };
        for (d, s) in dst.iter_mut().zip(frames) {
            *d = *s;
        }
        for (m, fr) in mono.iter_mut().zip(frames.chunks_exact(ch)) {
            *m = fr.iter().sum();
        }
        self.len += n;
        self.received += n as i64;
    }

    /// Emits one segment if enough input is buffered. While flushing, segments may end
    /// right at the end of the input and the search window shrinks accordingly.
    fn try_step(&mut self, output: &mut Vec<f32>, flushing: bool) -> bool {
        let hs = self.hs;
        let n = 2 * hs;
        let end = self.start + self.len as i64;
        let ha = hs as f64 * f64::from(self.speed);
        let p = if self.steps == 0 {
            if self.start + n as i64 > end {
                return false;
            }
            self.start
        } else {
            let nominal = (self.ana + ha).round() as i64;
            let seek = self.seek as i64;
            let lo = (nominal - seek).max(self.start);
            let hi = if flushing {
                if nominal + n as i64 > end {
                    return false;
                }
                (nominal + seek).min(end - n as i64)
            } else {
                nominal + seek
            }
            .max(lo);
            if hi + n as i64 > end {
                return false;
            }
            self.search(lo, hi, nominal, self.prev + hs as i64)
        };
        let ch = self.channels;
        let Ok(rel) = usize::try_from(p - self.start) else {
            return false;
        };
        let Some(seg) = self.buf.get(rel * ch..(rel + n) * ch) else {
            return false;
        };
        let Some((first, second)) = seg.split_at_checked(hs * ch) else {
            return false;
        };
        let Some((w1, w2)) = self.window.split_at_checked(hs) else {
            return false;
        };
        if self.steps == 0 {
            output.extend_from_slice(first);
        } else {
            for ((fr, tf), &w) in first
                .chunks_exact(ch)
                .zip(self.tail.chunks_exact(ch))
                .zip(w1)
            {
                output.extend(fr.iter().zip(tf).map(|(&x, &t)| t + x * w));
            }
        }
        for ((tf, fr), &w) in self
            .tail
            .chunks_exact_mut(ch)
            .zip(second.chunks_exact(ch))
            .zip(w2)
        {
            for (t, &x) in tf.iter_mut().zip(fr) {
                *t = x * w;
            }
        }
        if self.steps == 0 {
            self.ana = p as f64;
        } else {
            self.ana += ha;
        }
        self.covered += ha;
        self.prev = p;
        self.steps += 1;
        self.emitted += hs as u64;
        true
    }

    /// Best segment start in `[lo, hi]` for the template starting at `tmpl`.
    fn search(&self, lo: i64, hi: i64, nominal: i64, tmpl: i64) -> i64 {
        let hs = self.hs;
        let fallback = nominal.clamp(lo, hi);
        let Some(template) = self.mono_at(tmpl, hs) else {
            return fallback;
        };
        let score = |p: i64, step: usize| -> f32 {
            match self.mono_at(p, hs) {
                Some(cand) => {
                    let (mut xy, mut yy) = (0.0f32, 0.0f32);
                    for (&a, &b) in cand.iter().step_by(step).zip(template.iter().step_by(step)) {
                        xy += a * b;
                        yy += a * a;
                    }
                    xy / (yy + 1e-9).sqrt()
                }
                None => f32::NEG_INFINITY,
            }
        };
        let d = self.decim as i64;
        let mut best = fallback;
        let mut best_score = score(best, self.decim);
        let mut p = lo;
        while p <= hi {
            let s = score(p, self.decim);
            if s > best_score {
                best_score = s;
                best = p;
            }
            p += d;
        }
        if d > 1 {
            let centre = best;
            best_score = score(centre, 1);
            for p in (centre - d + 1).max(lo)..=(centre + d - 1).min(hi) {
                let s = score(p, 1);
                if s > best_score {
                    best_score = s;
                    best = p;
                }
            }
        }
        best
    }

    fn mono_at(&self, pos: i64, len: usize) -> Option<&[f32]> {
        let rel = usize::try_from(pos - self.start).ok()?;
        let end = rel.checked_add(len)?;
        if end > self.len {
            return None;
        }
        self.mono.get(rel..end)
    }

    /// Drops input that no future segment can use. The next nominal position is at
    /// least `ana + MIN_SPEED·hs` and its search starts `seek` earlier; the next
    /// template starts at `prev + hs`.
    fn compact(&mut self) {
        if self.steps == 0 {
            return;
        }
        let earliest =
            (self.ana + f64::from(MIN_SPEED) * self.hs as f64).round() as i64 - self.seek as i64;
        let keep = earliest.min(self.prev + self.hs as i64);
        let Ok(drop) = usize::try_from(keep - self.start) else {
            return;
        };
        let drop = drop.min(self.len);
        let ch = self.channels;
        if drop == 0 || self.len * ch > self.buf.len() || self.len > self.mono.len() {
            return;
        }
        self.buf.copy_within(drop * ch..self.len * ch, 0);
        self.mono.copy_within(drop..self.len, 0);
        self.len -= drop;
        self.start += drop as i64;
    }

    /// Emits the buffered input verbatim from the natural continuation point of the
    /// last segment (where the windows sum to one), then any carried partial frame, and
    /// resets the stream.
    fn drain(&mut self, output: &mut Vec<f32>) {
        if self.steps == 0 && self.len == 0 && self.carry_len == 0 {
            return;
        }
        let from = if self.steps == 0 {
            self.start
        } else {
            self.prev + self.hs as i64
        };
        let ch = self.channels;
        if let Ok(rel) = usize::try_from(from - self.start) {
            if let Some(rest) = self.buf.get(rel * ch..self.len * ch) {
                output.extend_from_slice(rest);
            }
        }
        if let Some(partial) = self.carry.get(..self.carry_len) {
            output.extend_from_slice(partial);
        }
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{
        channel, max_abs_step, rms, sine, white_noise, windowed_tone_fraction,
    };

    /// Asserts that `x` is dominated by `freq` on every ~46 ms window (at 44.1 kHz).
    fn assert_tone(x: &[f32], rate: u32, freq: f32, what: &str) {
        let (mean, min) = windowed_tone_fraction(x, rate as f32, freq, 2048);
        assert!(
            mean > 0.99 && min > 0.97,
            "{what}: {freq} Hz holds mean {mean}, min {min}"
        );
    }

    fn stretch(input: &[f32], rate: u32, channels: usize, speed: f32, chunk: usize) -> Vec<f32> {
        let mut ts = TimeStretch::new(rate, channels);
        ts.set_speed(speed);
        let mut out = Vec::new();
        for c in input.chunks(chunk * channels) {
            ts.process(c, &mut out);
        }
        ts.flush(&mut out);
        out
    }

    #[test]
    fn unity_speed_is_exact_passthrough() {
        let x = white_noise(2 * 10_000 + 1, 0.9, 1); // odd length on purpose
        let mut ts = TimeStretch::new(44_100, 2);
        assert!(ts.is_bypass());
        let mut out = Vec::new();
        for c in x.chunks(777) {
            ts.process(c, &mut out);
        }
        ts.flush(&mut out);
        assert_eq!(out, x);
    }

    #[test]
    fn speed_setting_grid_and_limits() {
        let mut ts = TimeStretch::new(48_000, 1);
        ts.set_speed(1.25);
        assert_eq!(ts.speed(), 1.25);
        assert!(!ts.is_bypass());
        ts.set_speed(1.02);
        assert_eq!(ts.speed(), 1.0);
        assert!(ts.is_bypass());
        ts.set_speed(3.0);
        assert_eq!(ts.speed(), MAX_SPEED);
        ts.set_speed(0.1);
        assert_eq!(ts.speed(), MIN_SPEED);
        ts.set_speed(0.76);
        assert_eq!(ts.speed(), 0.75);
        ts.set_speed(f32::NAN);
        assert!(ts.is_bypass());
    }

    #[test]
    fn sine_keeps_pitch_length_and_continuity() {
        let rate = 44_100;
        let amp = 0.5;
        let x = sine(1000.0, rate, 2.0, amp, 1);
        let natural_step = max_abs_step(&x, 1);
        for speed in [0.5f32, 0.75, 1.25, 1.5, 2.0] {
            let out = stretch(&x, rate, 1, speed, 1024);
            let expected = x.len() as f32 / speed;
            let ratio = out.len() as f32 / expected;
            assert!(
                (ratio - 1.0).abs() < 0.02,
                "speed {speed}: {} vs {expected}",
                out.len()
            );
            // Pitch is preserved: 1 kHz everywhere, nothing at the resampled pitch.
            assert_tone(&out, rate, 1000.0, &format!("speed {speed}"));
            let (naive, _) = windowed_tone_fraction(&out, rate as f32, 1000.0 * speed, 2048);
            assert!(
                naive < 1e-3,
                "speed {speed}: energy at {} Hz: {naive}",
                1000.0 * speed
            );
            // No clicks: no jump larger than the sine's own slope.
            let step = max_abs_step(&out, 1);
            assert!(
                step < natural_step * 1.1,
                "speed {speed}: step {step} vs {natural_step}"
            );
            // Constant level: no dips where segments overlap (10 ms envelope).
            let reference = rms(&x);
            for (i, w) in out.chunks_exact(441).enumerate() {
                let level = rms(w);
                assert!(
                    (level / reference - 1.0).abs() < 0.01,
                    "speed {speed}: envelope {level} at window {i}"
                );
            }
        }
    }

    #[test]
    fn start_of_output_is_the_input_verbatim() {
        let x = sine(440.0, 48_000, 0.5, 0.7, 2);
        let out = stretch(&x, 48_000, 2, 1.5, 4096);
        let hs = (48_000.0 * HOP_SECS).round() as usize;
        assert_eq!(out[..hs * 2], x[..hs * 2]);
    }

    #[test]
    fn stereo_channels_stay_aligned() {
        let rate = 44_100;
        let left = white_noise(rate as usize, 0.5, 21);
        let tone = sine(330.0, rate, 1.0, 0.3, 1);
        let left: Vec<f32> = left.iter().zip(&tone).map(|(n, t)| n * 0.3 + t).collect();
        let x: Vec<f32> = left.iter().flat_map(|&l| [l, -0.7 * l]).collect();
        for speed in [0.75f32, 1.25, 2.0] {
            let out = stretch(&x, rate, 2, speed, 1000);
            for f in out.chunks_exact(2) {
                assert!((f[1] + 0.7 * f[0]).abs() < 1e-5, "speed {speed}: {f:?}");
            }
        }
        let st = sine(1000.0, rate, 1.0, 0.5, 2);
        let out = stretch(&st, rate, 2, 1.25, 512);
        let l = channel(&out, 2, 0);
        let r = channel(&out, 2, 1);
        assert_eq!(l, r);
        assert_tone(&l, rate, 1000.0, "stereo 1.25");
    }

    #[test]
    fn output_does_not_depend_on_chunking() {
        let x = white_noise(2 * 30_000, 0.8, 5);
        let whole = stretch(&x, 44_100, 2, 1.35, 30_000);
        for chunk in [1, 100, 441, 4096] {
            assert_eq!(stretch(&x, 44_100, 2, 1.35, chunk), whole, "chunk {chunk}");
        }
        // Splits inside frames are carried over, so channels never shift.
        for samples in [1usize, 333, 1001] {
            let mut ts = TimeStretch::new(44_100, 2);
            ts.set_speed(1.35);
            let mut out = Vec::new();
            for c in x.chunks(samples) {
                ts.process(c, &mut out);
            }
            ts.flush(&mut out);
            assert_eq!(out, whole, "{samples}-sample chunks");
        }
    }

    #[test]
    fn partial_frame_survives_switch_to_bypass() {
        let x = white_noise(2 * 5000, 0.5, 77);
        let run = |split: usize| {
            let mut ts = TimeStretch::new(44_100, 2);
            ts.set_speed(0.75);
            let mut out = Vec::new();
            ts.process(&x[..split], &mut out);
            ts.set_speed(1.0);
            ts.process(&x[split..], &mut out);
            out
        };
        let aligned = run(2 * 2500);
        // Ending a stretched call half-way through a frame must not lose or shift the
        // carried sample when playback switches to the verbatim 1.00× path.
        let ragged = run(2 * 2500 + 1);
        assert_eq!(ragged, aligned);
        assert_eq!(aligned.len() % 2, 0);
        assert_eq!(aligned[aligned.len() - 400..], x[x.len() - 400..]);
    }

    #[test]
    fn speed_changes_mid_stream_are_seamless() {
        let rate = 48_000;
        let x = sine(1000.0, rate, 3.0, 0.5, 2);
        let natural_step = max_abs_step(&x, 2);
        let mut ts = TimeStretch::new(rate, 2);
        let mut out = Vec::new();
        let schedule = [1.25f32, 0.75, 1.0, 1.5, 1.0, 0.5, 2.0];
        let part = x.len() / schedule.len() / 2 * 2;
        let mut expected = 0.0f32;
        for (i, &speed) in schedule.iter().enumerate() {
            ts.set_speed(speed);
            let end = if i + 1 == schedule.len() {
                x.len()
            } else {
                (i + 1) * part
            };
            ts.process(&x[i * part..end], &mut out);
            expected += (end - i * part) as f32 / 2.0 / speed;
        }
        ts.flush(&mut out);
        let step = max_abs_step(&out, 2);
        assert!(step < natural_step * 1.1, "step {step} vs {natural_step}");
        let frames = out.len() as f32 / 2.0;
        assert!(
            (frames / expected - 1.0).abs() < 0.05,
            "{frames} vs {expected}"
        );
        let l = channel(&out, 2, 0);
        assert_tone(&l, rate, 1000.0, "speed changes");
        let reference = rms(&channel(&x, 2, 0));
        for w in l.chunks_exact(480) {
            assert!((rms(w) / reference - 1.0).abs() < 0.01);
        }
    }

    #[test]
    fn short_and_empty_streams() {
        let mut ts = TimeStretch::new(44_100, 2);
        ts.set_speed(0.75);
        let mut out = Vec::new();
        ts.flush(&mut out);
        assert!(out.is_empty());
        // Shorter than one frame: emitted verbatim on flush (never longer than input/speed).
        let x = sine(1000.0, 44_100, 0.01, 0.5, 2);
        ts.process(&x, &mut out);
        assert!(out.is_empty());
        ts.flush(&mut out);
        assert_eq!(out, x);
        // At 2× the same 441 frames are trimmed to round(441 / 2) = 221 frames.
        out.clear();
        ts.set_speed(2.0);
        ts.process(&x, &mut out);
        ts.flush(&mut out);
        assert_eq!(x.len(), 441 * 2);
        assert_eq!(out.len(), 221 * 2);
        assert_eq!(out[..], x[..221 * 2]);
    }

    #[test]
    fn reset_discards_pending_audio() {
        let mut ts = TimeStretch::new(44_100, 1);
        ts.set_speed(1.5);
        let mut out = Vec::new();
        ts.process(&sine(500.0, 44_100, 0.5, 0.5, 1), &mut out);
        assert!(!out.is_empty());
        ts.reset();
        let before = out.len();
        ts.flush(&mut out);
        assert_eq!(out.len(), before);
    }

    #[test]
    fn many_channels_and_odd_rates() {
        for (rate, ch) in [(22_050u32, 6usize), (96_000, 1), (192_000, 2)] {
            let x = sine(800.0, rate, 0.5, 0.4, ch);
            let out = stretch(&x, rate, ch, 1.25, 999);
            let expected = (x.len() / ch) as f32 / 1.25;
            assert!(((out.len() / ch) as f32 / expected - 1.0).abs() < 0.02);
            let c0 = channel(&out, ch, 0);
            let (mean, min) = windowed_tone_fraction(&c0, rate as f32, 800.0, rate as usize / 20);
            assert!(mean > 0.99 && min > 0.97, "{rate} Hz: {mean} {min}");
            assert_eq!(out.len() % ch, 0);
        }
    }
}
