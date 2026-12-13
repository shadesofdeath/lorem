//! Lock-free single-producer / single-consumer queues between the decode thread
//! (producer) and the audio thread (consumer), in safe Rust: samples are stored as
//! `AtomicU32` bit patterns (relaxed loads/stores compile to plain moves), and the
//! indices publish them with release/acquire ordering. Nothing allocates after `new`.
//!
//! Indices are absolute (`u64`, never wrap in practice): sample `k` of the stream is
//! slot `k & mask`. A *flush* makes the consumer skip everything written so far and
//! starts a new epoch; markers carry the epoch they were written in, so markers of
//! discarded audio are dropped even if they point into the future.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub struct Ring {
    buf: Box<[AtomicU32]>,
    mask: u64,
    channels: usize,
    rate: u32,
    write: AtomicU64,
    read: AtomicU64,
    skip: AtomicU64,
    epoch: AtomicU64,
}

impl Ring {
    /// A ring for `channels` × `rate` audio holding at least `min_samples` samples.
    pub fn new(min_samples: usize, channels: usize, rate: u32) -> Ring {
        let cap = min_samples.max(channels * 64).next_power_of_two();
        let buf: Box<[AtomicU32]> = (0..cap).map(|_| AtomicU32::new(0)).collect();
        Ring {
            buf,
            mask: (cap - 1) as u64,
            channels: channels.max(1),
            rate,
            write: AtomicU64::new(0),
            read: AtomicU64::new(0),
            skip: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    // ---- producer side -------------------------------------------------------

    /// Absolute index of the next sample to be written.
    pub fn write_pos(&self) -> u64 {
        self.write.load(Ordering::Relaxed)
    }

    /// Samples currently buffered (from the producer's point of view).
    pub fn buffered(&self) -> usize {
        let w = self.write.load(Ordering::Relaxed);
        let r = self
            .read
            .load(Ordering::Acquire)
            .max(self.skip.load(Ordering::Relaxed));
        w.saturating_sub(r) as usize
    }

    /// Free space in samples (whole frames).
    pub fn free(&self) -> usize {
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let free = self.buf.len() - (w - r) as usize;
        free / self.channels * self.channels
    }

    /// Writes as many whole frames of `data` as fit; returns the samples written.
    pub fn push(&self, data: &[f32]) -> usize {
        let n = data.len().min(self.free()) / self.channels * self.channels;
        let w = self.write.load(Ordering::Relaxed);
        for (i, s) in data[..n].iter().enumerate() {
            self.buf[((w + i as u64) & self.mask) as usize].store(s.to_bits(), Ordering::Relaxed);
        }
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Discards everything written so far (seek / new track); returns the new epoch.
    pub fn flush(&self) -> u64 {
        let e = self.epoch.load(Ordering::Relaxed) + 1;
        self.epoch.store(e, Ordering::Relaxed);
        self.skip
            .store(self.write.load(Ordering::Relaxed), Ordering::Release);
        e
    }

    /// Epoch of data written now (for markers).
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    // ---- consumer side -------------------------------------------------------

    /// Absolute index of the next sample to be read.
    pub fn read_pos(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    /// Position the consumer will jump to once it applies a pending flush (`None`
    /// when there is none). Until then the old samples before it stay readable (the
    /// producer never overwrites unread slots), so the consumer can fade them out.
    pub fn pending_skip(&self) -> Option<u64> {
        let s = self.skip.load(Ordering::Acquire);
        (s > self.read.load(Ordering::Relaxed)).then_some(s)
    }

    /// Applies a pending flush: returns `Some((new read position, epoch))` if data was
    /// skipped (the consumer must then drop stale state).
    pub fn take_skip(&self) -> Option<(u64, u64)> {
        let s = self.skip.load(Ordering::Acquire);
        let r = self.read.load(Ordering::Relaxed);
        if s > r {
            let e = self.epoch.load(Ordering::Relaxed);
            self.read.store(s, Ordering::Release);
            Some((s, e))
        } else {
            None
        }
    }

    /// Epoch as seen by the consumer (ordered after the flush that started it).
    pub fn consumer_epoch(&self) -> u64 {
        let _ = self.skip.load(Ordering::Acquire);
        self.epoch.load(Ordering::Relaxed)
    }

    /// Samples ready to be read.
    pub fn available(&self) -> usize {
        let w = self.write.load(Ordering::Acquire);
        let r = self.read.load(Ordering::Relaxed);
        w.saturating_sub(r) as usize
    }

    /// Reads up to `out.len()` samples (whole frames); returns the samples read.
    pub fn pop(&self, out: &mut [f32]) -> usize {
        self.pop_until(out, u64::MAX)
    }

    /// Like [`Ring::pop`], but never reads at or past the absolute sample index
    /// `limit` (the old data before a pending flush).
    pub fn pop_until(&self, out: &mut [f32], limit: u64) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let before = limit.saturating_sub(r).min(usize::MAX as u64) as usize;
        let n = out.len().min(self.available()).min(before) / self.channels * self.channels;
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = f32::from_bits(
                self.buf[((r + i as u64) & self.mask) as usize].load(Ordering::Relaxed),
            );
        }
        self.read.store(r + n as u64, Ordering::Release);
        n
    }

    /// Drops everything readable now (the output stopped for good); a pending flush
    /// is applied too.
    pub fn discard(&self) {
        let w = self.write.load(Ordering::Acquire);
        let s = self.skip.load(Ordering::Acquire);
        self.read.store(w.max(s), Ordering::Release);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MarkerKind {
    /// A stream (track or seek target) starts at `frame`; position there is `pos_ms`.
    Start,
    /// The last stream ended at `frame`; nothing follows.
    End,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Marker {
    /// Absolute frame index in the ring (sample index / channels).
    pub frame: u64,
    pub token: u64,
    pub pos_ms: u64,
    pub kind: MarkerKind,
    pub epoch: u64,
    /// Playback speed from this marker on: one output frame advances the position
    /// by `speed` source frames.
    pub speed: f32,
}

/// SPSC queue of markers (stream boundaries) in frame order.
pub struct Markers {
    slots: Box<[[AtomicU64; 5]]>,
    write: AtomicU64,
    read: AtomicU64,
}

impl Markers {
    pub fn new(capacity: usize) -> Markers {
        let cap = capacity.max(2).next_power_of_two();
        Markers {
            slots: (0..cap)
                .map(|_| std::array::from_fn(|_| AtomicU64::new(0)))
                .collect(),
            write: AtomicU64::new(0),
            read: AtomicU64::new(0),
        }
    }

    /// Producer: appends a marker; false if the queue is full.
    pub fn push(&self, m: Marker) -> bool {
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        if (w - r) as usize >= self.slots.len() {
            return false;
        }
        let slot = &self.slots[(w as usize) & (self.slots.len() - 1)];
        let kind = match m.kind {
            MarkerKind::Start => 0,
            MarkerKind::End => 1,
        };
        slot[0].store(m.frame, Ordering::Relaxed);
        slot[1].store(m.token, Ordering::Relaxed);
        slot[2].store(m.pos_ms, Ordering::Relaxed);
        slot[3].store(m.epoch << 1 | kind, Ordering::Relaxed);
        slot[4].store(u64::from(m.speed.to_bits()), Ordering::Relaxed);
        self.write.store(w + 1, Ordering::Release);
        true
    }

    /// Consumer: the oldest marker, if any.
    pub fn peek(&self) -> Option<Marker> {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        if r == w {
            return None;
        }
        let slot = &self.slots[(r as usize) & (self.slots.len() - 1)];
        let k = slot[3].load(Ordering::Relaxed);
        Some(Marker {
            frame: slot[0].load(Ordering::Relaxed),
            token: slot[1].load(Ordering::Relaxed),
            pos_ms: slot[2].load(Ordering::Relaxed),
            kind: if k & 1 == 1 {
                MarkerKind::End
            } else {
                MarkerKind::Start
            },
            epoch: k >> 1,
            speed: f32::from_bits(slot[4].load(Ordering::Relaxed) as u32),
        })
    }

    /// Consumer: drops the oldest marker.
    pub fn pop(&self) {
        let r = self.read.load(Ordering::Relaxed);
        if r < self.write.load(Ordering::Acquire) {
            self.read.store(r + 1, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn push_pop_wraps_and_keeps_frames_whole() {
        let r = Ring::new(16, 2, 48000);
        assert_eq!(r.capacity(), 128);
        let data: Vec<f32> = (0..200).map(|i| i as f32).collect();
        assert_eq!(r.push(&data[..7]), 6, "whole frames only");
        let mut out = [0.0f32; 5];
        assert_eq!(r.pop(&mut out), 4);
        assert_eq!(&out[..4], &[0.0, 1.0, 2.0, 3.0]);
        // Fill past the wrap point.
        let n = r.push(&data[6..]);
        assert_eq!(n, 126);
        assert_eq!(r.free(), 0);
        let mut all = vec![0.0f32; 200];
        let got = r.pop(&mut all);
        assert_eq!(got, 128);
        assert_eq!(all[0], 4.0);
        assert_eq!(all[127], 131.0);
    }

    #[test]
    fn flush_skips_old_data_and_bumps_epoch() {
        let r = Ring::new(64, 1, 48000);
        r.push(&[1.0, 2.0, 3.0]);
        assert_eq!(r.flush(), 1);
        r.push(&[9.0]);
        assert_eq!(r.take_skip(), Some((3, 1)));
        assert_eq!(r.take_skip(), None);
        let mut out = [0.0f32; 4];
        assert_eq!(r.pop(&mut out), 1);
        assert_eq!(out[0], 9.0);
    }

    #[test]
    fn old_data_stays_readable_until_the_skip_is_applied() {
        let r = Ring::new(64, 1, 48000);
        r.push(&[1.0, 2.0, 3.0, 4.0]);
        let mut out = [0.0f32; 1];
        assert_eq!(r.pop(&mut out), 1);
        r.flush();
        r.push(&[9.0, 8.0]);
        assert_eq!(r.pending_skip(), Some(4));
        let mut old = [0.0f32; 8];
        assert_eq!(r.pop_until(&mut old, 4), 3, "only the old samples");
        assert_eq!(&old[..3], &[2.0, 3.0, 4.0]);
        assert_eq!(r.pop_until(&mut old, 4), 0);
        assert_eq!(r.take_skip(), None, "nothing left to skip");
        assert_eq!(r.pending_skip(), None);
        assert_eq!(r.pop(&mut old), 2);
        assert_eq!(&old[..2], &[9.0, 8.0]);
        r.push(&[5.0, 6.0]);
        r.discard();
        assert_eq!(r.available(), 0);
    }

    #[test]
    fn markers_round_trip_in_order() {
        let q = Markers::new(4);
        for i in 0..4u64 {
            assert!(q.push(Marker {
                frame: i * 10,
                token: i + 1,
                pos_ms: i * 100,
                kind: if i == 3 {
                    MarkerKind::End
                } else {
                    MarkerKind::Start
                },
                epoch: 7,
                speed: 1.25,
            }));
        }
        assert!(!q.push(Marker {
            frame: 0,
            token: 0,
            pos_ms: 0,
            kind: MarkerKind::Start,
            epoch: 0,
            speed: 1.0,
        }));
        for i in 0..4u64 {
            let m = q.peek().expect("marker");
            assert_eq!(
                (m.frame, m.token, m.pos_ms, m.epoch),
                (i * 10, i + 1, i * 100, 7)
            );
            assert_eq!(m.kind == MarkerKind::End, i == 3);
            assert_eq!(m.speed, 1.25);
            q.pop();
        }
        assert!(q.peek().is_none());
    }

    #[test]
    fn concurrent_transfer_is_lossless() {
        let r = Arc::new(Ring::new(1024, 2, 48000));
        let p = Arc::clone(&r);
        let total = 200_000usize;
        let producer = std::thread::spawn(move || {
            let mut next = 0usize;
            let mut chunk = Vec::with_capacity(300);
            while next < total {
                chunk.clear();
                let n = 300.min(total - next);
                chunk.extend((next..next + n).map(|v| v as f32));
                let mut off = 0;
                while off < n {
                    off += p.push(&chunk[off..n]);
                    std::thread::yield_now();
                }
                next += n;
            }
        });
        let mut got = 0usize;
        let mut buf = [0.0f32; 256];
        while got < total {
            let n = r.pop(&mut buf);
            for (i, v) in buf[..n].iter().enumerate() {
                assert_eq!(*v as usize, got + i);
            }
            got += n;
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().expect("producer");
    }
}
