//! Sample tap for the visualization panels (Faz 32): a copy of exactly what the
//! device receives — after DSP, fades and volume — kept in a lock-free ring that
//! the UI reads.
//!
//! [`TapOutput`] wraps the open [`Output`]: every write passes through it, so no
//! write path of the engine can be missed. The audio thread never blocks, locks or
//! allocates for it: the ring is a fixed array of atomics (allocated by the UI the
//! first time a panel asks for it, [`Tap::enable`]), the bookkeeping is a seqlock of
//! atomics that the writer never waits on. DoP streams carry DSD payload, not PCM:
//! they are counted but not copied ([`Status::dop`]).
//!
//! The UI estimates the frame being heard ([`audible_frame`]): frames written −
//! device padding at the last write + the time since then × rate, clamped to what
//! was written; it reads the window that ends there, so a picture matches what is
//! audible (latency compensated).

use super::output::{DeviceFormat, OutFormat, Output, OutputError};
use crate::sys::sync::Event;
use std::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// Channels kept per frame (the first eight of a wider device).
pub const MAX_CHANNELS: usize = 8;
/// Ring capacity in samples (2 MiB of `f32`): 1.36 s of stereo at 192 kHz, 341 ms
/// of 7.1 at 192 kHz.
pub const RING_SAMPLES: usize = 1 << 19;

/// Flags of [`Status`] packed in one atomic.
const F_RUNNING: u32 = 1;
const F_DOP: u32 = 2;
const F_OPEN: u32 = 4;

/// Shared between the audio thread (one writer) and the UI (readers).
pub struct Tap {
    /// Interleaved `f32` bits, `channels` per frame; frame `n` at
    /// `(n % capacity) * channels`. Allocated on first [`Tap::enable`].
    ring: OnceLock<Box<[AtomicU32]>>,
    /// The UI wants samples (a visualization panel is on screen).
    enabled: AtomicBool,
    /// Seqlock over the fields below (odd while the writer updates them).
    seq: AtomicU64,
    /// Device format: rate, ring channels, flags.
    rate: AtomicU32,
    channels: AtomicU32,
    flags: AtomicU32,
    /// Opened devices so far (a new device restarts the frame count).
    gen: AtomicU64,
    /// Frames written to the device since it was opened.
    written: AtomicU64,
    /// First frame of the run the ring holds (copying started there; `u64::MAX`
    /// while nothing is copied).
    valid_from: AtomicU64,
    /// Device padding when `stamp` was taken, plus the frames written since.
    padding: AtomicU32,
    /// Nanoseconds since `epoch` of the last padding query.
    stamp: AtomicU64,
    epoch: Instant,
}

impl Default for Tap {
    fn default() -> Tap {
        Tap::new()
    }
}

/// What the device is doing, as the UI sees it ([`Tap::status`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub rate: u32,
    /// Channels per frame in the ring (at most [`MAX_CHANNELS`]).
    pub channels: usize,
    /// A DoP stream: nothing is copied.
    pub dop: bool,
    pub running: bool,
    pub gen: u64,
    pub written: u64,
    pub valid_from: u64,
    /// The frame being heard now ([`audible_frame`]).
    pub heard: u64,
}

/// The frame the listener hears: `written − padding`, advanced by the time since
/// the padding was measured while the device runs, never past `written`.
pub fn audible_frame(written: u64, padding: u32, elapsed_ns: u64, rate: u32, running: bool) -> u64 {
    let base = written.saturating_sub(u64::from(padding));
    if !running || rate == 0 {
        return base;
    }
    let played = (u128::from(elapsed_ns) * u128::from(rate) / 1_000_000_000) as u64;
    base.saturating_add(played).min(written)
}

impl Tap {
    pub fn new() -> Tap {
        Tap {
            ring: OnceLock::new(),
            enabled: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            rate: AtomicU32::new(0),
            channels: AtomicU32::new(0),
            flags: AtomicU32::new(0),
            gen: AtomicU64::new(0),
            written: AtomicU64::new(0),
            valid_from: AtomicU64::new(u64::MAX),
            padding: AtomicU32::new(0),
            stamp: AtomicU64::new(0),
            epoch: Instant::now(),
        }
    }

    /// Starts (`true`, allocating the ring the first time) or stops copying samples.
    /// UI thread.
    pub fn enable(&self, on: bool) {
        if on {
            self.ring
                .get_or_init(|| (0..RING_SAMPLES).map(|_| AtomicU32::new(0)).collect());
        }
        self.enabled.store(on, Ordering::Release);
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    /// Writer: updates the bookkeeping under the seqlock.
    fn publish(&self, f: impl FnOnce()) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        f();
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    /// Frames the ring holds for `channels` channels per frame.
    fn capacity(channels: usize) -> u64 {
        (RING_SAMPLES / channels.clamp(1, MAX_CHANNELS)) as u64
    }

    /// The device as of now (the last one, once closed), or `None` before the
    /// first device opened.
    pub fn status(&self) -> Option<Status> {
        let now = self.now_ns();
        for _ in 0..64 {
            let s1 = self.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let rate = self.rate.load(Ordering::Relaxed);
            let channels = self.channels.load(Ordering::Relaxed) as usize;
            let flags = self.flags.load(Ordering::Relaxed);
            let gen = self.gen.load(Ordering::Relaxed);
            let written = self.written.load(Ordering::Relaxed);
            let valid_from = self.valid_from.load(Ordering::Relaxed);
            let padding = self.padding.load(Ordering::Relaxed);
            let stamp = self.stamp.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) != s1 {
                continue;
            }
            if flags & F_OPEN == 0 {
                return None;
            }
            let running = flags & F_RUNNING != 0;
            let elapsed = now.saturating_sub(stamp);
            return Some(Status {
                rate,
                channels,
                dop: flags & F_DOP != 0,
                running,
                gen,
                written,
                valid_from,
                heard: audible_frame(written, padding, elapsed, rate, running),
            });
        }
        None
    }

    /// Copies the `out.len() / st.channels` frames that end at frame `end` into `out`
    /// (interleaved, `st.channels` per frame). Frames the ring does not hold (before
    /// the copied run, overwritten meanwhile, a DoP stream) are zeros. Returns how many
    /// frames at the end are real.
    pub fn read(&self, st: &Status, end: u64, out: &mut [f32]) -> usize {
        let ch = st.channels.clamp(1, MAX_CHANNELS);
        let frames = out.len() / ch;
        out.fill(0.0);
        let Some(ring) = self.ring.get() else {
            return 0;
        };
        if st.dop || frames == 0 {
            return 0;
        }
        let cap = Tap::capacity(ch);
        let end = end.min(st.written);
        let start = end.saturating_sub(frames as u64);
        let first = start.max(st.valid_from).max(st.written.saturating_sub(cap));
        if first >= end {
            return 0;
        }
        for f in first..end {
            let base = ((f % cap) as usize) * ch;
            let dst = ((f - start) as usize) * ch;
            for c in 0..ch {
                out[dst + c] = f32::from_bits(ring[base + c].load(Ordering::Relaxed));
            }
        }
        // Frames the writer replaced while they were copied are not trusted.
        fence(Ordering::Acquire);
        let now_written = self.written.load(Ordering::Relaxed);
        let safe = now_written.saturating_sub(cap);
        if self.gen.load(Ordering::Relaxed) != st.gen {
            out.fill(0.0);
            return 0;
        }
        let mut real_from = first;
        if safe > first {
            real_from = safe.min(end);
            let zero_to = ((real_from - start) as usize) * ch;
            out[..zero_to].fill(0.0);
        }
        (end - real_from) as usize
    }
}

/// [`Output`] adapter that copies every sample written into a [`Tap`].
pub struct TapOutput {
    inner: Box<dyn Output>,
    tap: Arc<Tap>,
    /// Device channels (the ring keeps the first [`MAX_CHANNELS`]).
    channels: usize,
    dop: bool,
    /// Writer-side copy of `Tap::written` (single producer).
    written: u64,
    /// Samples are being copied (the ring's run started at `valid_from`).
    copying: bool,
}

impl TapOutput {
    /// Wraps `inner`; the tap starts a new device run.
    pub fn new(inner: Box<dyn Output>, tap: Arc<Tap>) -> TapOutput {
        let f = inner.format();
        let dop = inner.dop();
        let channels = usize::from(f.channels).max(1);
        tap.publish(|| {
            tap.rate.store(f.rate, Ordering::Relaxed);
            tap.channels
                .store(channels.min(MAX_CHANNELS) as u32, Ordering::Relaxed);
            tap.flags
                .store(F_OPEN | if dop { F_DOP } else { 0 }, Ordering::Relaxed);
            tap.gen.fetch_add(1, Ordering::Relaxed);
            tap.written.store(0, Ordering::Relaxed);
            tap.valid_from.store(u64::MAX, Ordering::Relaxed);
            tap.padding.store(0, Ordering::Relaxed);
            tap.stamp.store(tap.now_ns(), Ordering::Relaxed);
        });
        TapOutput {
            inner,
            tap,
            channels,
            dop,
            written: 0,
            copying: false,
        }
    }

    /// The device started (`true`) or stopped consuming frames.
    fn set_running(&self, on: bool) {
        let tap = &self.tap;
        let flags = F_OPEN | if self.dop { F_DOP } else { 0 } | if on { F_RUNNING } else { 0 };
        let stamp = tap.now_ns();
        tap.publish(|| {
            tap.flags.store(flags, Ordering::Relaxed);
            tap.stamp.store(stamp, Ordering::Relaxed);
        });
    }
}

/// Copies one write's samples into the ring (no allocation, no locks) and counts
/// them: `written` and `copying` are the writer's own state of [`TapOutput`].
fn push(tap: &Tap, ch: usize, dop: bool, written: &mut u64, copying: &mut bool, buf: &[f32]) {
    let ch = ch.max(1);
    let frames = (buf.len() / ch) as u64;
    let want = !dop && tap.enabled.load(Ordering::Relaxed);
    match tap.ring.get().filter(|_| want) {
        Some(ring) => {
            if !*copying {
                *copying = true;
                let from = *written;
                tap.publish(|| tap.valid_from.store(from, Ordering::Relaxed));
            }
            let keep = ch.min(MAX_CHANNELS);
            let cap = Tap::capacity(keep);
            let mut slot = (*written % cap) as usize;
            for frame in buf.chunks_exact(ch) {
                let base = slot * keep;
                for (c, s) in frame.iter().take(keep).enumerate() {
                    ring[base + c].store(s.to_bits(), Ordering::Relaxed);
                }
                slot += 1;
                if slot as u64 == cap {
                    slot = 0;
                }
            }
        }
        None if *copying => {
            *copying = false;
            tap.publish(|| tap.valid_from.store(u64::MAX, Ordering::Relaxed));
        }
        None => {}
    }
    *written += frames;
}

impl Drop for TapOutput {
    /// The device closed: it no longer runs and holds nothing; what it received
    /// stays readable until the next device opens.
    fn drop(&mut self) {
        let tap = &self.tap;
        let flags = F_OPEN | if self.dop { F_DOP } else { 0 };
        tap.publish(|| {
            tap.flags.store(flags, Ordering::Relaxed);
            tap.padding.store(0, Ordering::Relaxed);
        });
    }
}

impl Output for TapOutput {
    fn format(&self) -> OutFormat {
        self.inner.format()
    }

    fn buffer_frames(&self) -> u32 {
        self.inner.buffer_frames()
    }

    fn padding(&mut self) -> Result<u32, OutputError> {
        let p = self.inner.padding()?;
        let tap = &self.tap;
        let stamp = tap.now_ns();
        tap.publish(|| {
            tap.padding.store(p, Ordering::Relaxed);
            tap.stamp.store(stamp, Ordering::Relaxed);
        });
        Ok(p)
    }

    fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> Result<(), OutputError> {
        let TapOutput {
            inner,
            tap,
            channels,
            dop,
            written,
            copying,
            ..
        } = self;
        let before = *written;
        inner.write(frames, &mut |buf| {
            fill(buf);
            push(tap, *channels, *dop, written, copying, buf);
        })?;
        let (total, wrote) = (*written, *written - before);
        tap.publish(|| {
            tap.written.store(total, Ordering::Relaxed);
            // The device holds the frames just written on top of the padding measured.
            let p = tap.padding.load(Ordering::Relaxed);
            let p = p.saturating_add(u32::try_from(wrote).unwrap_or(u32::MAX));
            tap.padding.store(p, Ordering::Relaxed);
        });
        Ok(())
    }

    fn start(&mut self) -> Result<(), OutputError> {
        self.inner.start()?;
        self.set_running(true);
        Ok(())
    }

    fn stop(&mut self) -> Result<(), OutputError> {
        self.inner.stop()?;
        self.set_running(false);
        Ok(())
    }

    fn reset(&mut self) -> Result<(), OutputError> {
        self.inner.reset()?;
        let tap = &self.tap;
        tap.publish(|| tap.padding.store(0, Ordering::Relaxed));
        Ok(())
    }

    fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        self.inner.wait(wake, timeout_ms);
    }

    fn lossless(&self) -> bool {
        self.inner.lossless()
    }

    fn device_format(&self) -> DeviceFormat {
        self.inner.device_format()
    }

    fn set_source(&mut self, source_bits: u32, processed: bool) {
        self.inner.set_source(source_bits, processed);
    }

    fn dop(&self) -> bool {
        self.dop
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    /// A device that takes whatever is written and reports a padding the test sets.
    struct Fake {
        format: OutFormat,
        padding: Arc<AtomicU32>,
        dop: bool,
        scratch: Vec<f32>,
    }

    impl Fake {
        fn new(channels: u16, dop: bool) -> (Fake, Arc<AtomicU32>) {
            let padding = Arc::new(AtomicU32::new(0));
            let f = Fake {
                format: OutFormat {
                    rate: 48_000,
                    channels,
                    mask: 0,
                },
                padding: Arc::clone(&padding),
                dop,
                scratch: vec![0.0; 48_000 * usize::from(channels)],
            };
            (f, padding)
        }
    }

    impl Output for Fake {
        fn format(&self) -> OutFormat {
            self.format
        }
        fn buffer_frames(&self) -> u32 {
            48_000
        }
        fn padding(&mut self) -> Result<u32, OutputError> {
            Ok(self.padding.load(Ordering::Relaxed))
        }
        fn write(
            &mut self,
            frames: u32,
            fill: &mut dyn FnMut(&mut [f32]),
        ) -> Result<(), OutputError> {
            let n = frames as usize * usize::from(self.format.channels);
            fill(&mut self.scratch[..n]);
            Ok(())
        }
        fn start(&mut self) -> Result<(), OutputError> {
            Ok(())
        }
        fn stop(&mut self) -> Result<(), OutputError> {
            Ok(())
        }
        fn reset(&mut self) -> Result<(), OutputError> {
            Ok(())
        }
        fn wait(&mut self, _wake: &Event, _timeout_ms: u32) {}
        fn dop(&self) -> bool {
            self.dop
        }
    }

    /// The sample of channel `c` of frame `f` that [`write_ramp`] writes (exact in
    /// `f32`).
    fn ramp(f: u64, c: usize) -> f32 {
        (f % 65_536) as f32 + c as f32 * 0.125
    }

    fn write_ramp(out: &mut TapOutput, from: u64, frames: u32, ch: usize) {
        out.write(frames, &mut |buf| {
            for (i, f) in buf.chunks_exact_mut(ch).enumerate() {
                for (c, s) in f.iter_mut().enumerate() {
                    *s = ramp(from + i as u64, c);
                }
            }
        })
        .expect("write");
    }

    #[test]
    fn the_audible_frame_follows_padding_and_time() {
        // 10 000 written, 4 800 queued: 5 200 heard; 50 ms later 2 400 more.
        assert_eq!(audible_frame(10_000, 4_800, 0, 48_000, true), 5_200);
        assert_eq!(
            audible_frame(10_000, 4_800, 50_000_000, 48_000, true),
            7_600
        );
        // Never past what was written.
        assert_eq!(
            audible_frame(10_000, 4_800, 5_000_000_000, 48_000, true),
            10_000
        );
        // A stopped device does not advance.
        assert_eq!(
            audible_frame(10_000, 4_800, 50_000_000, 48_000, false),
            5_200
        );
        // More padding than frames (a fresh device): nothing heard yet.
        assert_eq!(audible_frame(100, 4_800, 0, 48_000, true), 0);
        assert_eq!(audible_frame(100, 0, 1_000_000, 0, true), 100);
    }

    #[test]
    fn the_ring_wraps_and_keeps_the_newest_frames() {
        let tap = Arc::new(Tap::new());
        assert!(tap.status().is_none(), "no device yet");
        tap.enable(true);
        let (fake, padding) = Fake::new(2, false);
        let mut out = TapOutput::new(Box::new(fake), Arc::clone(&tap));
        out.start().expect("start");
        let cap = Tap::capacity(2);
        // Two and a half times around the ring, in uneven writes.
        let total = cap * 5 / 2 + 123;
        let mut done = 0u64;
        while done < total {
            let n = (total - done).min(17_001) as u32;
            write_ramp(&mut out, done, n, 2);
            done += u64::from(n);
        }
        padding.store(0, Ordering::Relaxed);
        out.padding().expect("padding");
        let st = tap.status().expect("status");
        assert_eq!((st.written, st.channels, st.rate), (total, 2, 48_000));
        assert!(st.running && !st.dop);
        // The newest 4096 frames, exactly.
        let mut buf = vec![0.0f32; 4096 * 2];
        assert_eq!(tap.read(&st, total, &mut buf), 4096);
        for (i, f) in buf.chunks_exact(2).enumerate() {
            let at = total - 4096 + i as u64;
            assert_eq!((f[0], f[1]), (ramp(at, 0), ramp(at, 1)), "frame {i}");
        }
        // A window reaching past the ring: only its newest `cap` frames are real.
        let mut big = vec![1.0f32; (cap as usize + 1000) * 2];
        assert_eq!(tap.read(&st, total, &mut big) as u64, cap);
        assert!(big[..2000].iter().all(|s| *s == 0.0));
        assert_eq!(big[2000], ramp(total - cap, 0));
        // A window ending earlier.
        let mut early = vec![0.0f32; 8];
        assert_eq!(tap.read(&st, total - 10, &mut early), 4);
        assert_eq!(early[6], ramp(total - 11, 0));
    }

    #[test]
    fn padding_and_writes_give_the_heard_frame() {
        let tap = Arc::new(Tap::new());
        tap.enable(true);
        let (fake, padding) = Fake::new(2, false);
        let mut out = TapOutput::new(Box::new(fake), Arc::clone(&tap));
        // Not started: 0 queued, then 4 800 written on top.
        padding.store(0, Ordering::Relaxed);
        out.padding().expect("padding");
        write_ramp(&mut out, 0, 4_800, 2);
        let st = tap.status().expect("status");
        assert_eq!((st.written, st.heard), (4_800, 0));
        assert!(!st.running);
        // The device took half of it.
        out.start().expect("start");
        padding.store(2_400, Ordering::Relaxed);
        out.padding().expect("padding");
        let st = tap.status().expect("status");
        assert!(st.heard >= 2_400 && st.heard <= 4_800, "{}", st.heard);
        // Reset drops the queue: everything written is heard.
        out.stop().expect("stop");
        out.reset().expect("reset");
        assert_eq!(tap.status().expect("status").heard, 4_800);
        // Closed: not running, nothing queued, the frames still readable.
        drop(out);
        let st = tap.status().expect("status");
        assert!(!st.running);
        assert_eq!((st.written, st.heard), (4_800, 4_800));
        let mut buf = vec![0.0f32; 4];
        assert_eq!(tap.read(&st, st.heard, &mut buf), 2);
    }

    #[test]
    fn dop_streams_and_a_disabled_tap_copy_nothing() {
        let tap = Arc::new(Tap::new());
        tap.enable(true);
        let (fake, _) = Fake::new(2, true);
        let mut out = TapOutput::new(Box::new(fake), Arc::clone(&tap));
        assert!(out.dop());
        write_ramp(&mut out, 0, 1000, 2);
        let st = tap.status().expect("status");
        assert!(st.dop);
        let mut buf = vec![1.0f32; 200];
        assert_eq!(tap.read(&st, st.written, &mut buf), 0);
        assert!(buf.iter().all(|s| *s == 0.0));
        drop(out);
        // Disabled: frames are counted, nothing is copied; enabling starts a run.
        tap.enable(false);
        let (fake, _) = Fake::new(1, false);
        let mut out = TapOutput::new(Box::new(fake), Arc::clone(&tap));
        write_ramp(&mut out, 0, 1000, 1);
        let st = tap.status().expect("status");
        assert_eq!(st.written, 1000);
        assert_eq!(tap.read(&st, 1000, &mut buf), 0);
        tap.enable(true);
        write_ramp(&mut out, 1000, 50, 1);
        let st = tap.status().expect("status");
        assert_eq!(st.valid_from, 1000);
        let mut buf = vec![0.0f32; 80];
        assert_eq!(tap.read(&st, st.written, &mut buf), 50);
        assert_eq!(buf[30], 1000.0);
        assert_eq!(buf[29], 0.0);
    }

    #[test]
    fn wide_devices_keep_eight_channels() {
        let tap = Arc::new(Tap::new());
        tap.enable(true);
        let (fake, _) = Fake::new(10, false);
        let mut out = TapOutput::new(Box::new(fake), Arc::clone(&tap));
        write_ramp(&mut out, 0, 100, 10);
        let st = tap.status().expect("status");
        assert_eq!(st.channels, MAX_CHANNELS);
        let mut buf = vec![0.0f32; 8 * 2];
        assert_eq!(tap.read(&st, 100, &mut buf), 2);
        assert_eq!(buf[15], ramp(99, 7));
    }
}
