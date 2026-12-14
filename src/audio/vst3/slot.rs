//! One plugin as the audio side sees it (Faz 38): a [`Slot`] per plugin class,
//! shared by the host thread (which makes and prepares instances), the decode
//! thread (which leases one per running chain) and the UI (which reads the
//! status).
//!
//! An instance's processing half is an [`Engine`]: the processor, its buffers
//! ([`ProcessBlock`]) and its parameter table, all made on the host thread at
//! setup for one [`Fmt`] (rate and channels). The decode thread takes a prepared
//! engine with [`Slot::try_lease`] (never blocking; it registers the format it
//! wants and wakes the host when there is none) and gives it back when the
//! [`Lease`] drops. Processing ([`Engine::process`]) never allocates or locks.
//!
//! Parameter edits reach every instance through its [`ParamTable`]: the host
//! writes the latest value of a parameter, the engine turns what changed into
//! `IParameterChanges` at the next block.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::MAX_INSTANCES;
use crate::sys::sync::Event;
use crate::sys::vst3::{ParamChanges, ProcessBlock, Processor, TResult, Tuid, K_RESULT_OK};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What an instance is prepared for: the chain's rate and channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fmt {
    pub rate: u32,
    pub channels: usize,
}

/// Why a loaded plugin passes the audio through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bypass {
    /// No bus arrangement for this many channels was accepted.
    Layout(usize),
    /// It only processes 64-bit samples.
    Sample64,
}

/// A plugin's state for the DSP Manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Known from the scan; loaded when it is needed.
    Idle,
    Loading,
    /// Prepared; its latency in samples (reported, not compensated).
    Ready {
        latency: u32,
    },
    /// Loaded, but the audio passes through.
    Bypassed(Bypass),
    /// Setup or processing failed: out of use for this session.
    Failed(String),
    /// On the blacklist (it crashed the application).
    Blocked,
    /// Not among the scanned plugins (uninstalled, or not scanned yet).
    Missing,
}

impl Status {
    /// The decode thread may ask for instances.
    pub fn usable(&self) -> bool {
        matches!(self, Status::Idle | Status::Loading | Status::Ready { .. })
    }
}

/// How the chain's channels map onto the plugin's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Map {
    /// Same channel count.
    Direct,
    /// A mono chain into a stereo plugin: the input on both sides, the output
    /// the mean of both.
    MonoToStereo,
    /// More channels than the stereo plugin: the first two go through it, the
    /// others pass untouched.
    FirstTwo,
}

/// The latest value of each parameter, written by the host and read by one
/// engine (lock-free; the last value wins).
pub struct ParamTable {
    ids: Box<[u32]>,
    values: Box<[AtomicU64]>,
    dirty: Box<[AtomicBool]>,
    any: AtomicBool,
}

impl ParamTable {
    /// For the parameters `ids` (any order).
    pub fn new(ids: &[u32]) -> ParamTable {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let n = ids.len();
        ParamTable {
            ids: ids.into_boxed_slice(),
            values: (0..n).map(|_| AtomicU64::new(0)).collect(),
            dirty: (0..n).map(|_| AtomicBool::new(false)).collect(),
            any: AtomicBool::new(false),
        }
    }

    /// Sets parameter `id` (unknown ids are ignored); false if unknown.
    pub fn set(&self, id: u32, value: f64) -> bool {
        let Ok(i) = self.ids.binary_search(&id) else {
            return false;
        };
        self.values[i].store(value.to_bits(), Ordering::Relaxed);
        self.dirty[i].store(true, Ordering::Release);
        self.any.store(true, Ordering::Release);
        true
    }

    /// Moves what changed into `changes` (offset 0). Never allocates; what does
    /// not fit waits for the next block.
    pub fn drain(&self, changes: &mut ParamChanges) {
        if !self.any.swap(false, Ordering::AcqRel) {
            return;
        }
        for (i, d) in self.dirty.iter().enumerate() {
            if d.swap(false, Ordering::AcqRel) {
                let v = f64::from_bits(self.values[i].load(Ordering::Relaxed));
                if !changes.push(self.ids[i], 0, v) {
                    d.store(true, Ordering::Release);
                    self.any.store(true, Ordering::Release);
                }
            }
        }
    }
}

/// The processing half of an instance (moved to the decode thread by a lease).
pub struct Engine {
    pub(super) serial: u64,
    pub(super) fmt: Fmt,
    pub(super) generation: u64,
    proc_: Processor,
    block: ProcessBlock,
    map: Map,
    table: Arc<ParamTable>,
    /// Set after the first block that went well (the host then removes the
    /// instance's marker).
    first_ok: Arc<AtomicBool>,
    processing: bool,
    latency: u32,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        serial: u64,
        fmt: Fmt,
        generation: u64,
        proc_: Processor,
        block: ProcessBlock,
        map: Map,
        table: Arc<ParamTable>,
        first_ok: Arc<AtomicBool>,
        latency: u32,
    ) -> Engine {
        Engine {
            serial,
            fmt,
            generation,
            proc_,
            block,
            map,
            table,
            first_ok,
            processing: false,
            latency,
        }
    }

    pub fn fmt(&self) -> Fmt {
        self.fmt
    }

    pub fn latency(&self) -> u32 {
        self.latency
    }

    /// `setProcessing(true)` (on the processing thread, as the SDK says).
    pub fn start(&mut self) {
        if !self.processing {
            self.proc_.set_processing(true);
            self.processing = true;
        }
    }

    /// `setProcessing(false)`.
    pub fn stop(&mut self) {
        if self.processing {
            self.proc_.set_processing(false);
            self.processing = false;
        }
    }

    /// Delivers the parameter changes waiting in the table: a call of 0 frames
    /// (the SDK's way to flush parameters without audio).
    pub fn flush(&mut self) -> TResult {
        self.table.drain(self.block.changes());
        self.block.run(&self.proc_, 0)
    }

    /// Forgets the input (a seek): processing off and on again, time back to 0.
    pub fn restart(&mut self) {
        if self.processing {
            self.proc_.set_processing(false);
            self.proc_.set_processing(true);
        }
        self.block.rewind();
    }

    /// Processes interleaved `data` (`ch` channels, the engine's format) in
    /// place. Never allocates or locks. A failing call leaves the frames from it
    /// on untouched and returns its result.
    pub fn process(&mut self, data: &mut [f32], ch: usize) -> Result<(), TResult> {
        let ch = ch.max(1);
        let frames = data.len() / ch;
        let max = self.block.max_frames();
        let mut at = 0;
        while at < frames {
            let n = (frames - at).min(max);
            let piece = &mut data[at * ch..(at + n) * ch];
            self.table.drain(self.block.changes());
            self.fill(piece, ch, n);
            let r = self.block.run(&self.proc_, n);
            if r != K_RESULT_OK {
                return Err(r);
            }
            self.take(piece, ch, n);
            self.block.advance(n);
            at += n;
        }
        if frames > 0 {
            self.first_ok.store(true, Ordering::Release);
        }
        Ok(())
    }

    fn fill(&mut self, piece: &[f32], ch: usize, n: usize) {
        match self.map {
            Map::Direct => {
                for c in 0..ch {
                    let buf = self.block.input(0, c);
                    for (i, d) in buf[..n].iter_mut().enumerate() {
                        *d = piece[i * ch + c];
                    }
                }
            }
            Map::MonoToStereo => {
                for c in 0..2 {
                    let buf = self.block.input(0, c);
                    buf[..n].copy_from_slice(&piece[..n]);
                }
            }
            Map::FirstTwo => {
                for c in 0..2 {
                    let buf = self.block.input(0, c);
                    for (i, d) in buf[..n].iter_mut().enumerate() {
                        *d = piece[i * ch + c];
                    }
                }
            }
        }
    }

    fn take(&mut self, piece: &mut [f32], ch: usize, n: usize) {
        let clean = |x: f32| if x.is_finite() { x } else { 0.0 };
        match self.map {
            Map::Direct => {
                for c in 0..ch {
                    let buf = self.block.output(0, c);
                    for (i, s) in buf[..n].iter().enumerate() {
                        piece[i * ch + c] = clean(*s);
                    }
                }
            }
            Map::MonoToStereo => {
                let (l, r) = (self.block.output(0, 0), self.block.output(0, 1));
                for i in 0..n {
                    piece[i] = clean(0.5 * (l[i] + r[i]));
                }
            }
            Map::FirstTwo => {
                for c in 0..2 {
                    let buf = self.block.output(0, c);
                    for (i, s) in buf[..n].iter().enumerate() {
                        piece[i * ch + c] = clean(*s);
                    }
                }
            }
        }
    }
}

struct Pool {
    /// Boxed: a lease moves the box between the pool and the decode thread
    /// (no allocation there, and no large move).
    #[allow(clippy::vec_box)]
    engines: Vec<Box<Engine>>,
    /// Formats the decode thread asked for and has not got yet.
    wants: Vec<(Fmt, Instant)>,
    leased: usize,
}

/// One plugin class: its prepared instances, what is wanted of it and its
/// status.
pub struct Slot {
    pub id: Tuid,
    pool: Mutex<Pool>,
    ready: Condvar,
    wake: Option<Arc<Event>>,
    usable: AtomicBool,
    generation: AtomicU64,
    /// The first processing failure (its result; 0: none).
    failure: AtomicI32,
    failed: AtomicBool,
    latency: AtomicU32,
    status: Mutex<Status>,
    tables: Mutex<Vec<Arc<ParamTable>>>,
}

impl fmt::Debug for Slot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Slot")
            .field("id", &self.id.to_hex())
            .field("status", &self.status())
            .finish()
    }
}

impl Slot {
    /// A slot whose host is woken through `wake`.
    pub fn new(id: Tuid, status: Status, wake: Option<Arc<Event>>) -> Slot {
        Slot {
            id,
            pool: Mutex::new(Pool {
                engines: Vec::with_capacity(MAX_INSTANCES + 1),
                wants: Vec::with_capacity(4),
                leased: 0,
            }),
            ready: Condvar::new(),
            wake,
            usable: AtomicBool::new(status.usable()),
            generation: AtomicU64::new(1),
            failure: AtomicI32::new(0),
            failed: AtomicBool::new(false),
            latency: AtomicU32::new(0),
            status: Mutex::new(status),
            tables: Mutex::new(Vec::new()),
        }
    }

    /// A slot without a host (tests): nothing prepares instances but
    /// [`Slot::offer`].
    pub fn detached(id: Tuid) -> Slot {
        Slot::new(id, Status::Idle, None)
    }

    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    pub fn set_status(&self, s: Status) {
        self.usable.store(s.usable(), Ordering::Release);
        if let Status::Ready { latency } = s {
            self.latency.store(latency, Ordering::Release);
        }
        *lock(&self.status) = s;
        self.ready.notify_all();
    }

    pub fn usable(&self) -> bool {
        self.usable.load(Ordering::Acquire) && !self.failed.load(Ordering::Acquire)
    }

    pub fn latency(&self) -> u32 {
        self.latency.load(Ordering::Acquire)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Engines made before this are retired (the plugin's buses or setup
    /// changed).
    pub fn bump_generation(&self) -> u64 {
        let g = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.ready.notify_all();
        if let Some(w) = &self.wake {
            w.set();
        }
        g
    }

    fn wake_host(&self) {
        if let Some(w) = &self.wake {
            w.set();
        }
    }

    /// A prepared engine for `fmt`, if one is free; otherwise `fmt` is wanted
    /// and the host is woken. Never blocks (a busy pool counts as none free).
    pub fn try_lease(self: &Arc<Self>, fmt: Fmt) -> Option<Lease> {
        if !self.usable() {
            return None;
        }
        let gen = self.generation();
        let mut p = self.pool.try_lock().ok()?;
        if let Some(i) = p
            .engines
            .iter()
            .position(|e| e.fmt == fmt && e.generation == gen)
        {
            let e = p.engines.swap_remove(i);
            p.leased += 1;
            p.wants.retain(|w| w.0 != fmt);
            return Some(Lease {
                engine: Some(e),
                slot: Arc::clone(self),
            });
        }
        let now = Instant::now();
        match p.wants.iter_mut().find(|w| w.0 == fmt) {
            Some(w) => w.1 = now,
            None => p.wants.push((fmt, now)),
        }
        drop(p);
        self.wake_host();
        None
    }

    /// Like [`Slot::try_lease`], waiting up to `timeout` for the host (the start
    /// of a run).
    pub fn wait_lease(self: &Arc<Self>, fmt: Fmt, timeout: Duration) -> Option<Lease> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(l) = self.try_lease(fmt) {
                return Some(l);
            }
            if !self.usable() {
                return None;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let p = lock(&self.pool);
            let _ = self
                .ready
                .wait_timeout(p, left.min(Duration::from_millis(50)));
        }
    }

    /// The formats wanted now (wants older than `stale` are dropped).
    pub fn wants(&self, stale: Duration) -> Vec<Fmt> {
        let mut p = lock(&self.pool);
        p.wants.retain(|w| w.1.elapsed() < stale);
        p.wants.iter().map(|w| w.0).collect()
    }

    /// Puts a prepared engine into the pool (the host).
    pub fn offer(&self, e: Box<Engine>) {
        lock(&self.pool).engines.push(e);
        self.ready.notify_all();
    }

    /// Takes the idle engine `serial` out of the pool (the host, to reconfigure or
    /// close it); none while it is leased.
    pub fn take_idle(&self, serial: u64) -> Option<Box<Engine>> {
        let mut p = lock(&self.pool);
        let i = p.engines.iter().position(|e| e.serial == serial)?;
        Some(p.engines.swap_remove(i))
    }

    /// The idle engines' serials, formats and generations.
    pub fn idle(&self) -> Vec<(u64, Fmt, u64)> {
        lock(&self.pool)
            .engines
            .iter()
            .map(|e| (e.serial, e.fmt, e.generation))
            .collect()
    }

    /// Engines the decode thread holds.
    pub fn leased(&self) -> usize {
        lock(&self.pool).leased
    }

    fn give_back(&self, e: Box<Engine>) {
        let mut p = lock(&self.pool);
        p.leased = p.leased.saturating_sub(1);
        p.engines.push(e);
        drop(p);
        self.ready.notify_all();
        self.wake_host();
    }

    /// The decode thread: processing failed with `r` (first failure kept).
    pub fn report_failure(&self, r: TResult) {
        let code = if r == 0 { -1 } else { r };
        let _ = self
            .failure
            .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
        self.failed.store(true, Ordering::Release);
        self.wake_host();
    }

    /// A processing failure, once (the host).
    pub fn take_failure(&self) -> Option<TResult> {
        if !self.failed.load(Ordering::Acquire) {
            return None;
        }
        let r = self.failure.swap(0, Ordering::AcqRel);
        (r != 0).then_some(r)
    }

    /// Out of use for the session.
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Back in use (the host, after a re-enable or reload).
    pub fn clear_failure(&self) {
        self.failed.store(false, Ordering::Release);
        self.failure.store(0, Ordering::Release);
    }

    /// The parameter tables of the live instances (for edits).
    pub fn add_table(&self, t: Arc<ParamTable>) {
        lock(&self.tables).push(t);
    }

    pub fn remove_table(&self, t: &Arc<ParamTable>) {
        lock(&self.tables).retain(|x| !Arc::ptr_eq(x, t));
    }

    /// An edit for every instance.
    pub fn broadcast(&self, id: u32, value: f64) {
        for t in lock(&self.tables).iter() {
            t.set(id, value);
        }
    }
}

/// An engine the decode thread holds; back to its slot on drop (processing
/// switched off first).
pub struct Lease {
    engine: Option<Box<Engine>>,
    slot: Arc<Slot>,
}

impl Lease {
    pub fn engine(&mut self) -> &mut Engine {
        match self.engine.as_mut() {
            Some(e) => e,
            None => unreachable!("the engine is taken only on drop"),
        }
    }

    pub fn generation(&self) -> u64 {
        self.engine.as_ref().map_or(0, |e| e.generation)
    }

    pub fn latency(&self) -> u32 {
        self.engine.as_ref().map_or(0, |e| e.latency)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some(mut e) = self.engine.take() {
            e.stop();
            self.slot.give_back(e);
        }
    }
}

/// A plugin stage as the engine's [`Dsp`](crate::audio::engine::Dsp) holds it.
#[derive(Clone)]
pub struct PluginRef {
    pub id: Tuid,
    /// Switched on in the chain.
    pub on: bool,
    pub slot: Arc<Slot>,
}

impl PartialEq for PluginRef {
    fn eq(&self, o: &PluginRef) -> bool {
        self.id == o.id && self.on == o.on && Arc::ptr_eq(&self.slot, &o.slot)
    }
}

impl fmt::Debug for PluginRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PluginRef({}, on: {})", self.id.to_hex(), self.on)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_keeps_the_latest_value_and_what_does_not_fit() {
        let t = ParamTable::new(&[5, 1, 3, 3]);
        assert!(t.set(3, 0.25));
        assert!(t.set(3, 0.5));
        assert!(t.set(1, 1.0));
        assert!(!t.set(9, 1.0));
        let mut c = ParamChanges::new(1, false);
        t.drain(&mut c);
        let mut seen = Vec::new();
        c.last_values(|id, v| seen.push((id, v)));
        assert_eq!(seen, [(1, 1.0)]);
        c.clear();
        t.drain(&mut c);
        seen.clear();
        c.last_values(|id, v| seen.push((id, v)));
        assert_eq!(seen, [(3, 0.5)], "the rest came with the next block");
        c.clear();
        t.drain(&mut c);
        assert!(c.is_empty());
    }

    #[test]
    fn failures_are_reported_once() {
        let s = Slot::detached(Tuid::new(1, 2, 3, 4));
        assert!(s.usable());
        assert_eq!(s.take_failure(), None);
        s.report_failure(-5);
        s.report_failure(-6);
        assert!(!s.usable());
        assert_eq!(s.take_failure(), Some(-5));
        assert_eq!(s.take_failure(), None);
        s.clear_failure();
        assert!(s.usable());
        s.set_status(Status::Blocked);
        assert!(!s.usable());
    }
}
