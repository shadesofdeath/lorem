//! Sample-rate conversion with rubato's synchronous FFT resampler (README §8.1:
//! "kaynak hızı farklıysa rubato ile dönüştür").
//!
//! The wrapper takes interleaved input of any length, removes the resampler's group
//! delay from the start of the output, and on [`Resampler::finish`] flushes exactly
//! enough output that the run has `round(in · out_rate / in_rate)` frames, so output
//! frame `j` always corresponds to input time `j / out_rate`. A run that continues
//! across tracks (same rates) is therefore seamless (gapless playback).
//! Nothing allocates after `new` except growing the caller's output vector.

use rubato::{FftFixedIn, Resampler as _};

pub struct Resampler {
    inner: FftFixedIn<f32>,
    channels: usize,
    in_rate: u32,
    out_rate: u32,
    /// Planar input being collected for the next chunk.
    inbuf: Vec<Vec<f32>>,
    filled: usize,
    outbuf: Vec<Vec<f32>>,
    /// Output frames still to drop (group delay).
    to_skip: usize,
    in_total: u64,
    out_total: u64,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> Result<Resampler, String> {
        let channels = channels.max(1);
        let inner = FftFixedIn::<f32>::new(in_rate as usize, out_rate as usize, 1024, 2, channels)
            .map_err(|e| e.to_string())?;
        let chunk = inner.input_frames_max();
        let out_max = inner.output_frames_max();
        let delay = inner.output_delay();
        Ok(Resampler {
            inner,
            channels,
            in_rate,
            out_rate,
            inbuf: vec![vec![0.0; chunk]; channels],
            filled: 0,
            outbuf: vec![vec![0.0; out_max]; channels],
            to_skip: delay,
            in_total: 0,
            out_total: 0,
        })
    }

    pub fn rates(&self) -> (u32, u32) {
        (self.in_rate, self.out_rate)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Output frames that correspond to `in_frames` input frames of this run.
    pub fn out_frames_for(&self, in_frames: u64) -> u64 {
        ((u128::from(in_frames) * u128::from(self.out_rate) + u128::from(self.in_rate) / 2)
            / u128::from(self.in_rate)) as u64
    }

    /// The filter's delay in output frames: also how far an input sample's
    /// response reaches past it.
    pub fn delay(&self) -> usize {
        self.inner.output_delay()
    }

    /// Input frames fed in this run.
    pub fn in_total(&self) -> u64 {
        self.in_total
    }

    /// Appends converted frames for `input` (interleaved) to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        let mut frames = input.chunks_exact(ch);
        loop {
            let need = self.inner.input_frames_next();
            while self.filled < need {
                let Some(f) = frames.next() else {
                    return;
                };
                for (c, s) in f.iter().enumerate() {
                    self.inbuf[c][self.filled] = *s;
                }
                self.filled += 1;
                self.in_total += 1;
            }
            self.run_chunk(out);
        }
    }

    fn run_chunk(&mut self, out: &mut Vec<f32>) {
        let result = self
            .inner
            .process_into_buffer(&self.inbuf, &mut self.outbuf, None);
        self.filled = 0;
        if let Ok((_, produced)) = result {
            self.emit(out, produced, u64::MAX);
        }
    }

    /// Interleaves `produced` frames of `outbuf` into `out`, skipping the delay and not
    /// exceeding `limit` output frames in total.
    fn emit(&mut self, out: &mut Vec<f32>, produced: usize, limit: u64) {
        let mut start = 0;
        if self.to_skip > 0 {
            start = self.to_skip.min(produced);
            self.to_skip -= start;
        }
        let mut end = produced;
        let room = limit.saturating_sub(self.out_total);
        if ((end - start) as u64) > room {
            end = start + room as usize;
        }
        for i in start..end {
            for c in 0..self.channels {
                out.push(self.outbuf[c][i]);
            }
        }
        self.out_total += (end - start) as u64;
    }

    /// Ends the run: emits the remaining output so that the run produced exactly
    /// `out_frames_for(in_total)` frames, then resets for a new run.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        let target = self.out_frames_for(self.in_total);
        let mut guard = 0;
        while self.out_total < target && guard < 64 {
            guard += 1;
            let need = self.inner.input_frames_next();
            for c in 0..self.channels {
                self.inbuf[c][self.filled..need].fill(0.0);
            }
            self.filled = 0;
            match self
                .inner
                .process_into_buffer(&self.inbuf, &mut self.outbuf, None)
            {
                Ok((_, produced)) => self.emit(out, produced, target),
                Err(_) => break,
            }
        }
        self.reset();
    }

    /// Drops all state (seek, stop, new run).
    pub fn reset(&mut self) {
        self.inner.reset();
        self.filled = 0;
        self.to_skip = self.inner.output_delay();
        self.in_total = 0;
        self.out_total = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::analysis::{channel, sine, tone_amplitude};

    fn run(r: &mut Resampler, input: &[f32], chunk: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for c in input.chunks(chunk * r.channels()) {
            r.process(c, &mut out);
        }
        r.finish(&mut out);
        out
    }

    #[test]
    fn keeps_frequency_level_and_length() {
        let input = sine(1000.0, 44100, 1.0, 0.5, 2);
        let mut r = Resampler::new(44100, 48000, 2).expect("resampler");
        let out = run(&mut r, &input, 777);
        assert_eq!(out.len(), 48000 * 2);
        let left = channel(&out, 2, 0);
        let mid = &left[4800..43200];
        let a = tone_amplitude(mid, 48000.0, 1000.0);
        assert!((a - 0.5).abs() < 0.01, "amplitude {a}");
        // No time shift: the output follows the ideal 1 kHz sine at 48 kHz.
        for (i, v) in mid.iter().enumerate().step_by(97) {
            let t = (i + 4800) as f64 / 48000.0;
            let want = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            assert!(
                (f64::from(*v) - want).abs() < 0.01,
                "frame {i}: {v} vs {want}"
            );
        }
    }

    #[test]
    fn chunking_does_not_change_the_output() {
        let input = sine(440.0, 48000, 0.5, 0.7, 1);
        let mut a = Resampler::new(48000, 44100, 1).expect("resampler");
        let mut b = Resampler::new(48000, 44100, 1).expect("resampler");
        let x = run(&mut a, &input, 100_000);
        let y = run(&mut b, &input, 61);
        assert_eq!(x.len(), y.len());
        assert_eq!(x.len(), a.out_frames_for(24000) as usize);
        assert!(x.iter().zip(y.iter()).all(|(p, q)| p == q));
    }
}
