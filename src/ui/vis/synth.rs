//! A synthetic signal for the visualization panels without an engine (the demo
//! fixture, snapshots): a few tones, a pulsing bass and seeded noise, a pure
//! function of the frame index, so every picture is reproducible.

use super::Source;
use crate::audio::tap::Status;
use std::f64::consts::TAU;

/// The synthetic signal's rate and channels.
pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

/// Noise in −1..1 from the frame index (an integer hash: no state).
fn noise(f: u64, salt: u64) -> f32 {
    let mut x = f.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ salt;
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 40) as f32 / (1u64 << 23) as f32 - 1.0
}

/// Pink-ish noise in about −1..1: octave layers of held random values (each
/// layer changes every 2^k frames), still a pure function of the frame index.
fn pink(f: u64, salt: u64) -> f32 {
    const LAYERS: u64 = 12;
    let sum: f32 = (0..LAYERS).map(|k| noise(f >> k, salt + k)).sum();
    sum / (LAYERS as f32).sqrt() / 2.0
}

/// Left and right samples of frame `f`: a kick and a hi-hat on a 120 bpm grid,
/// a bass note, a slowly swelling chord with falling harmonics and a little
/// pink noise. Peaks stay below −1 dBFS.
pub fn sample(f: u64) -> (f32, f32) {
    let rate = f64::from(RATE);
    let t = f as f64 / rate;
    // Kick: every half second, its pitch falling from 90 to 50 Hz.
    let since = (f % (u64::from(RATE) / 2)) as f64 / rate;
    let kick_phase = TAU * (50.0 * since + 40.0 * (1.0 - (-30.0 * since).exp()) / 30.0);
    let kick = 0.36 * (-9.0 * since).exp() * kick_phase.sin();
    // Hi-hat: differentiated noise (bright), every quarter second.
    let hat_since = (f % (u64::from(RATE) / 4)) as f64 / rate;
    let hat_env = (-55.0 * hat_since).exp() as f32;
    let hat = 0.03 * hat_env * (noise(f, 3) - noise(f.wrapping_sub(1), 3));
    let bass = 0.12 * (TAU * 110.0 * t).sin();
    // A major chord, harmonics falling with 1/k^1.5, swelling over seconds.
    let swell = 0.65 + 0.35 * (TAU * 0.2 * t).sin();
    let mut chord = 0.0;
    for (i, note) in [220.0, 277.18, 329.63].iter().enumerate() {
        for k in 1..=5 {
            let kf = f64::from(k);
            chord += 0.05 / kf.powf(1.5) * (TAU * note * kf * t + kf + i as f64).sin();
        }
    }
    let chord = swell * chord;
    let l = kick + bass + chord + f64::from(hat + 0.006 * pink(f, 10));
    let r = kick + 0.85 * bass + 0.9 * chord + f64::from(0.8 * hat + 0.006 * pink(f, 40));
    (l as f32, r as f32)
}

/// The synthetic signal heard up to frame `heard`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Synth {
    pub heard: u64,
    pub running: bool,
}

impl Synth {
    /// The signal at playback position `ms` (milliseconds).
    pub fn at_ms(ms: u64, running: bool) -> Synth {
        Synth {
            heard: ms * u64::from(RATE) / 1000,
            running,
        }
    }
}

impl Source for Synth {
    fn status(&self) -> Option<Status> {
        Some(Status {
            rate: RATE,
            channels: CHANNELS,
            dop: false,
            running: self.running,
            gen: 1,
            written: self.heard,
            valid_from: 0,
            heard: self.heard,
        })
    }

    fn read(&self, _st: &Status, end: u64, out: &mut [f32]) -> usize {
        let frames = out.len() / CHANNELS;
        let end = end.min(self.heard);
        let start = end.saturating_sub(frames as u64);
        let lead = frames - (end - start) as usize;
        out[..lead * CHANNELS].fill(0.0);
        for (i, fr) in out[lead * CHANNELS..]
            .chunks_exact_mut(CHANNELS)
            .enumerate()
        {
            let (l, r) = sample(start + i as u64);
            fr[0] = l;
            fr[1] = r;
        }
        (end - start) as usize
    }
}

/// The synthetic signal rendered once for frames `start..end`, read like
/// [`Synth`] at any heard frame (priming runs hundreds of overlapping windows).
pub struct Rendered {
    start: u64,
    data: Vec<f32>,
    pub heard: u64,
}

impl Rendered {
    pub fn new(start: u64, end: u64) -> Rendered {
        let mut data = Vec::with_capacity((end.saturating_sub(start) as usize) * CHANNELS);
        for f in start..end {
            let (l, r) = sample(f);
            data.extend_from_slice(&[l, r]);
        }
        Rendered {
            start,
            data,
            heard: end,
        }
    }
}

impl Source for Rendered {
    fn status(&self) -> Option<Status> {
        Synth {
            heard: self.heard,
            running: true,
        }
        .status()
    }

    fn read(&self, st: &Status, end: u64, out: &mut [f32]) -> usize {
        let frames = out.len() / CHANNELS;
        let end = end.min(self.heard);
        let from = end.saturating_sub(frames as u64);
        let held = self.start + (self.data.len() / CHANNELS) as u64;
        if from < self.start || end > held {
            let synth = Synth {
                heard: self.heard,
                running: true,
            };
            return synth.read(st, end, out);
        }
        let lead = frames - (end - from) as usize;
        out[..lead * CHANNELS].fill(0.0);
        let at = (from - self.start) as usize * CHANNELS;
        out[lead * CHANNELS..].copy_from_slice(&self.data[at..at + (frames - lead) * CHANNELS]);
        (end - from) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signal_is_reproducible_and_in_range() {
        for f in (0..480_000).step_by(997) {
            let (l, r) = sample(f);
            assert_eq!((l, r), sample(f));
            assert!(l.abs() < 1.0 && r.abs() < 1.0, "{f}: {l} {r}");
        }
        assert_ne!(sample(10), sample(11));
        let a = noise(5, 1);
        assert!((-1.0..1.0).contains(&a));
        assert_ne!(noise(5, 1), noise(5, 2));
    }

    #[test]
    fn a_rendered_range_reads_like_the_signal() {
        let r = Rendered::new(1_000, 9_000);
        let mut a = vec![0.0f32; 512 * 2];
        let mut b = vec![0.0f32; 512 * 2];
        for heard in [1_200u64, 5_000, 9_000] {
            let r = Rendered {
                heard,
                ..Rendered::new(1_000, 9_000)
            };
            let s = Synth {
                heard,
                running: true,
            };
            let st = s.status().unwrap();
            assert_eq!(r.read(&st, heard, &mut a), s.read(&st, heard, &mut b));
            assert_eq!(a, b, "{heard}");
        }
        assert_eq!(r.status().unwrap().heard, 9_000);
    }

    #[test]
    fn reads_end_at_the_heard_frame() {
        let s = Synth::at_ms(1000, true);
        assert_eq!(s.heard, 48_000);
        let st = s.status().expect("status");
        assert_eq!((st.rate, st.channels, st.heard), (48_000, 2, 48_000));
        let mut out = vec![0.0f32; 8];
        assert_eq!(s.read(&st, 48_000, &mut out), 4);
        assert_eq!((out[6], out[7]), sample(47_999));
        // Before the start: zeros, only the real frames counted.
        let s = Synth::at_ms(0, true);
        let mut out = vec![1.0f32; 8];
        assert_eq!(s.read(&st, 2, &mut out), 0);
        let s = Synth {
            heard: 2,
            running: true,
        };
        assert_eq!(s.read(&st, 2, &mut out), 2);
        assert_eq!(&out[..4], &[0.0; 4]);
        assert_eq!((out[4], out[5]), sample(0));
    }
}
