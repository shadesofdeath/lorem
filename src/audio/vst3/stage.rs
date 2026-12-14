//! A VST3 plugin as a stage of the DSP chain (Faz 38), on the decode thread.
//!
//! The stage holds a [`Lease`] on a prepared instance while it is on. It fades
//! between the dry and the plugin's signal over [`RAMP_MS`] when the instance
//! arrives, when it is switched on or off and before an instance is given back
//! (a retired one, after the plugin's setup changed), so none of these clicks.
//! A run that starts with the instance ready starts wet (no fade-in at the start
//! of a track). A failing `process` passes the dry signal from then on and
//! reports the failure to the slot; the application takes the plugin out of the
//! chain.
//!
//! [`Vst3Stage::process`] never allocates or locks; [`Vst3Stage::maintain`]
//! (between buffers) leases and gives back.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::slot::{Fmt, Lease, Slot};
use crate::sys::vst3::Tuid;

/// Dry/wet fade (ms).
pub const RAMP_MS: u32 = 30;
/// Frames mixed per piece while fading.
const PIECE: usize = 1024;

pub struct Vst3Stage {
    pub id: Tuid,
    slot: Arc<Slot>,
    fmt: Fmt,
    lease: Option<Lease>,
    on: bool,
    /// 0 dry … 1 the plugin's output.
    mix: f32,
    step: f32,
    dry: Box<[f32]>,
    failed: bool,
    /// The lease is for an older setup: fade out, give it back, lease anew.
    retire: bool,
    /// Out of the chain: fades out, then the chain drops it.
    leaving: bool,
}

impl Vst3Stage {
    pub fn new(slot: Arc<Slot>, rate: u32, channels: usize, on: bool) -> Vst3Stage {
        let channels = channels.max(1);
        let ramp = (u64::from(rate) * u64::from(RAMP_MS) / 1000).max(1) as f32;
        Vst3Stage {
            id: slot.id,
            slot,
            fmt: Fmt { rate, channels },
            lease: None,
            on,
            mix: 0.0,
            step: 1.0 / ramp,
            dry: vec![0.0; PIECE * channels].into_boxed_slice(),
            failed: false,
            retire: false,
            leaving: false,
        }
    }

    pub fn slot(&self) -> &Arc<Slot> {
        &self.slot
    }

    pub fn set_on(&mut self, on: bool) {
        self.on = on && !self.leaving;
    }

    /// Leaves the chain (fades out first).
    pub fn leave(&mut self) {
        self.leaving = true;
        self.on = false;
    }

    pub fn is_leaving(&self) -> bool {
        self.leaving
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// The stage changes the samples now (or is fading).
    pub fn is_present(&self) -> bool {
        self.lease.is_some() && (self.mix > 0.0 || self.target() > 0.0)
    }

    /// Holds an instance.
    pub fn is_leased(&self) -> bool {
        self.lease.is_some()
    }

    /// The plugin's latency in samples (reported, not compensated).
    pub fn latency(&self) -> u32 {
        self.lease.as_ref().map_or(0, Lease::latency)
    }

    fn target(&self) -> f32 {
        if self.on && !self.failed && !self.retire {
            1.0
        } else {
            0.0
        }
    }

    /// On without an instance (waiting for the host).
    pub fn wants_lease(&self) -> bool {
        self.on && !self.failed && self.lease.is_none() && self.slot.usable()
    }

    fn take(&mut self, mut l: Lease, wet: bool) {
        l.engine().start();
        self.lease = Some(l);
        self.mix = if wet { 1.0 } else { 0.0 };
        self.retire = false;
    }

    /// The start of a run: an instance ready now (or within `wait`) makes the
    /// stage start wet.
    pub fn start(&mut self, wait: Duration) {
        if !self.wants_lease() {
            return;
        }
        let l = if wait.is_zero() {
            self.slot.try_lease(self.fmt)
        } else {
            self.slot.wait_lease(self.fmt, wait)
        };
        if let Some(l) = l {
            self.take(l, true);
        }
    }

    /// Processes interleaved frames in place. Never allocates or locks.
    pub fn process(&mut self, data: &mut [f32]) {
        let ch = self.fmt.channels;
        let target = self.target();
        let Some(lease) = self.lease.as_mut() else {
            return;
        };
        if self.failed {
            return;
        }
        if self.mix >= 1.0 && target >= 1.0 {
            if let Err(r) = lease.engine().process(data, ch) {
                self.failed = true;
                self.mix = 0.0;
                self.slot.report_failure(r);
            }
            return;
        }
        let frames = data.len() / ch;
        let mut at = 0;
        while at < frames {
            let n = (frames - at).min(PIECE);
            let piece = &mut data[at * ch..(at + n) * ch];
            let dry = &mut self.dry[..n * ch];
            dry.copy_from_slice(piece);
            if let Err(r) = lease.engine().process(piece, ch) {
                piece.copy_from_slice(dry);
                self.failed = true;
                self.mix = 0.0;
                self.slot.report_failure(r);
                return;
            }
            for (frame, d) in piece.chunks_mut(ch).zip(dry.chunks(ch)) {
                if self.mix < target {
                    self.mix = (self.mix + self.step).min(target);
                } else if self.mix > target {
                    self.mix = (self.mix - self.step).max(target);
                }
                let m = self.mix;
                for (s, x) in frame.iter_mut().zip(d) {
                    *s = m * *s + (1.0 - m) * x;
                }
            }
            at += n;
        }
    }

    /// Between buffers: gives back an instance that faded out (switched off,
    /// failed, retired) and leases one when on without one.
    pub fn maintain(&mut self) {
        if let Some(l) = &self.lease {
            if l.generation() != self.slot.generation() {
                self.retire = true;
            }
        }
        if self.lease.is_some() && self.mix <= 0.0 && self.target() <= 0.0 {
            self.lease = None;
            self.retire = false;
        }
        if self.wants_lease() {
            if let Some(l) = self.slot.try_lease(self.fmt) {
                self.take(l, false);
            }
        }
    }

    /// Forgets the input (seek).
    pub fn reset(&mut self) {
        if let Some(l) = self.lease.as_mut() {
            l.engine().restart();
        }
    }
}

/// Waits for the instances of `stages` that a starting run wants, up to `total`
/// for all of them together.
pub fn start_all<'a>(stages: impl Iterator<Item = &'a mut Vst3Stage>, total: Duration) {
    let deadline = Instant::now() + total;
    for s in stages {
        s.start(deadline.saturating_duration_since(Instant::now()));
    }
}
