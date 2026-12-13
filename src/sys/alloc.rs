//! Counting global allocator (README §19: the application's own heap, measured with a
//! counting global allocator in debug builds, must stay ≤ 3 MB at T0).
//!
//! [`Counting`] forwards every call to the system allocator and keeps the live bytes,
//! their peak, the live blocks and the number of allocation calls in relaxed atomics
//! (a few nanoseconds per call, nothing allocated). A binary opts in with
//!
//! ```ignore
//! #[global_allocator]
//! static HEAP: lorem::sys::alloc::Counting = lorem::sys::alloc::Counting;
//! ```
//!
//! `lorem.exe` does so in debug builds (`src/main.rs`, which also logs [`stats`] 10 s
//! and 30 s after start-up and at exit) and `cargo xtask bench-library` always. Without it every
//! counter stays 0 and [`HeapStats::installed`] is false.
//!
//! The counts are what Rust code asks for (`Layout::size`), without the system heap's
//! own per-block overhead. Memory that C code (SQLite, the vendored codecs) and system
//! DLLs (Direct2D, DirectWrite, WIC, WASAPI, WinHTTP) allocate on their own heaps is not
//! seen; the process's private working set (`scripts/measure-ram.ps1`) covers it.
//!
//! **No-allocation zones** (README §19: "no allocation on the audio thread"): code
//! that must not allocate runs inside a [`NoAllocZone`] guard (the audio thread's
//! render cycle does). Every allocation call a thread makes while it is inside a zone
//! is counted in [`zone_stats`] (`tests/audio_no_alloc.rs` plays a file and asserts
//! that the count stays 0 after warm-up). The guard is a thread-local flag, so it
//! costs a few nanoseconds; in release builds it does nothing.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// The counting allocator (a zero-sized wrapper of [`System`]).
pub struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static BLOCKS: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
/// Allocation / deallocation calls made inside a [`NoAllocZone`], and zone entries.
static ZONE_ALLOCS: AtomicU64 = AtomicU64::new(0);
static ZONE_FREES: AtomicU64 = AtomicU64::new(0);
static ZONE_ENTRIES: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Depth of the [`NoAllocZone`]s the current thread is in (const-initialised and
    /// without a destructor: readable from the allocator at any time, even while the
    /// thread exits).
    static ZONE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn in_zone() -> bool {
    ZONE_DEPTH.try_with(|d| d.get() > 0).unwrap_or(false)
}

fn grow(bytes: usize) {
    let now = CURRENT.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

fn shrink(bytes: usize) {
    CURRENT.fetch_sub(bytes, Ordering::Relaxed);
}

fn allocated(bytes: usize) {
    ALLOCS.fetch_add(1, Ordering::Relaxed);
    BLOCKS.fetch_add(1, Ordering::Relaxed);
    grow(bytes);
    if in_zone() {
        ZONE_ALLOCS.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments unchanged, so
// `System` upholds the `GlobalAlloc` contract; the bookkeeping only touches atomics
// (no allocation, no panics) and runs after a successful call.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller guarantees a non-zero-sized `layout` (`GlobalAlloc::alloc`).
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            allocated(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as in `alloc`.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            allocated(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller passes a block this allocator (that is, `System`) returned
        // for `layout`.
        unsafe { System.dealloc(ptr, layout) };
        BLOCKS.fetch_sub(1, Ordering::Relaxed);
        shrink(layout.size());
        if in_zone() {
            ZONE_FREES.fetch_add(1, Ordering::Relaxed);
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller passes a block `System` returned for `layout` and a valid
        // non-zero `new_size` (`GlobalAlloc::realloc`).
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            ALLOCS.fetch_add(1, Ordering::Relaxed);
            let old = layout.size();
            if new_size >= old {
                grow(new_size - old);
            } else {
                shrink(old - new_size);
            }
            if in_zone() {
                ZONE_ALLOCS.fetch_add(1, Ordering::Relaxed);
            }
        }
        p
    }
}

/// While alive, the current thread is in a no-allocation zone: allocation calls it
/// makes are counted in [`zone_stats`] (debug builds; a no-op in release builds).
/// Zones nest.
#[must_use = "the zone ends when the guard is dropped"]
pub struct NoAllocZone {
    _not_send: std::marker::PhantomData<*const ()>,
}

/// Enters a [`NoAllocZone`] on the current thread.
pub fn no_alloc_zone() -> NoAllocZone {
    if cfg!(debug_assertions) {
        let _ = ZONE_DEPTH.try_with(|d| d.set(d.get() + 1));
        ZONE_ENTRIES.fetch_add(1, Ordering::Relaxed);
    }
    NoAllocZone {
        _not_send: std::marker::PhantomData,
    }
}

impl Drop for NoAllocZone {
    fn drop(&mut self) {
        if cfg!(debug_assertions) {
            let _ = ZONE_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
        }
    }
}

/// What happened inside [`NoAllocZone`]s so far (all threads). Only counted when a
/// [`Counting`] allocator is installed (debug `lorem.exe`, the allocation tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZoneStats {
    /// Allocation calls (`alloc`, `alloc_zeroed`, `realloc`) made inside a zone.
    pub allocs: u64,
    /// Deallocation calls made inside a zone.
    pub frees: u64,
    /// Times a zone was entered.
    pub entries: u64,
}

/// The no-allocation zone counters now.
pub fn zone_stats() -> ZoneStats {
    ZoneStats {
        allocs: ZONE_ALLOCS.load(Ordering::Relaxed),
        frees: ZONE_FREES.load(Ordering::Relaxed),
        entries: ZONE_ENTRIES.load(Ordering::Relaxed),
    }
}

/// A snapshot of the counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapStats {
    /// Bytes allocated now.
    pub current: usize,
    /// Highest `current` since start-up (or the last [`reset_peak`]).
    pub peak: usize,
    /// Live blocks.
    pub blocks: usize,
    /// Allocation calls so far (`alloc`, `alloc_zeroed`, `realloc`).
    pub allocs: u64,
}

impl HeapStats {
    /// Whether a [`Counting`] allocator is installed (it has seen an allocation).
    pub fn installed(&self) -> bool {
        self.allocs > 0
    }
}

/// `1234567` → `1,234,567`.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

impl fmt::Display for HeapStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.installed() {
            return write!(f, "heap: counting allocator not installed");
        }
        write!(
            f,
            "heap: {} bytes live ({:.2} MiB) in {} blocks, peak {} bytes ({:.2} MiB), {} allocations",
            thousands(self.current as u64),
            mib(self.current),
            thousands(self.blocks as u64),
            thousands(self.peak as u64),
            mib(self.peak),
            thousands(self.allocs)
        )
    }
}

/// The counters now.
pub fn stats() -> HeapStats {
    HeapStats {
        current: CURRENT.load(Ordering::Relaxed),
        peak: PEAK.load(Ordering::Relaxed),
        blocks: BLOCKS.load(Ordering::Relaxed),
        allocs: ALLOCS.load(Ordering::Relaxed),
    }
}

/// Starts a new peak at the current size (to measure one operation's peak).
pub fn reset_peak() {
    PEAK.store(CURRENT.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// Logs [`stats`] `secs[i]` seconds after the call, from a small background thread
/// (`scripts/measure-ram.ps1 -Scenario Heap` reads the 10 s line at T0; a later line
/// covers scenarios that are still loading after 10 s in a debug build).
pub fn log_at(secs: &'static [u64]) {
    let started = std::time::Instant::now();
    let spawned = std::thread::Builder::new()
        .name("lorem-heap".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            for &s in secs {
                let at = Duration::from_secs(s);
                std::thread::sleep(at.saturating_sub(started.elapsed()));
                crate::log_info!("{} ({s} s after start-up)", stats());
            }
        });
    if let Err(e) = spawned {
        crate::log_error!("heap report thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_and_thousands() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
        // The unit tests run on the system allocator: nothing is counted.
        assert_eq!(
            HeapStats::default().to_string(),
            "heap: counting allocator not installed"
        );
        let s = HeapStats {
            current: 3 * 1024 * 1024,
            peak: 4 * 1024 * 1024,
            blocks: 12_345,
            allocs: 1_000_000,
        };
        assert!(s.installed());
        assert_eq!(
            s.to_string(),
            "heap: 3,145,728 bytes live (3.00 MiB) in 12,345 blocks, peak 4,194,304 bytes \
             (4.00 MiB), 1,000,000 allocations"
        );
    }

    #[test]
    fn counting_tracks_blocks_and_peak() {
        // The allocator is called directly: it is not the global one in the unit
        // tests, so nothing else moves the counters.
        let a = Counting;
        let before = stats();
        let layout = Layout::from_size_align(4096, 8).expect("layout");
        // SAFETY: non-zero layout; the block is reallocated and freed below.
        let p = unsafe { a.alloc(layout) };
        assert!(!p.is_null());
        let mid = stats();
        assert_eq!(mid.blocks, before.blocks + 1);
        assert_eq!(mid.current, before.current + 4096);
        assert_eq!(mid.allocs, before.allocs + 1);
        // SAFETY: `p` came from `a.alloc(layout)`; the new size is non-zero.
        let q = unsafe { a.realloc(p, layout, 8192) };
        assert!(!q.is_null());
        assert_eq!(stats().current, before.current + 8192);
        let grown = Layout::from_size_align(8192, 8).expect("layout");
        // SAFETY: `q` came from `a.realloc` with size 8192 and the same alignment.
        unsafe { a.dealloc(q, grown) };
        let after = stats();
        assert_eq!(after.blocks, before.blocks);
        assert_eq!(after.current, before.current);
        assert_eq!(after.allocs, before.allocs + 2);
        assert!(after.peak >= before.current + 8192);
        reset_peak();
        assert_eq!(stats().peak, after.current);
    }

    #[test]
    fn zones_count_this_threads_allocations() {
        let a = Counting;
        let layout = Layout::from_size_align(64, 8).expect("layout");
        let before = zone_stats();
        // SAFETY: non-zero layout; freed at once.
        unsafe { a.dealloc(a.alloc(layout), layout) };
        assert_eq!(zone_stats().allocs, before.allocs, "outside a zone");
        {
            let _outer = no_alloc_zone();
            let _inner = no_alloc_zone();
            // SAFETY: non-zero layout; the block is reallocated and freed below.
            let p = unsafe { a.alloc(layout) };
            assert!(!p.is_null());
            // SAFETY: `p` came from `a.alloc(layout)`; the new size is non-zero.
            let q = unsafe { a.realloc(p, layout, 128) };
            assert!(!q.is_null());
            let grown = Layout::from_size_align(128, 8).expect("layout");
            // SAFETY: `q` came from `a.realloc` with size 128 and the same alignment.
            unsafe { a.dealloc(q, grown) };
            // Another thread's allocations are not this zone's.
            std::thread::spawn(move || {
                // SAFETY: non-zero layout; freed at once.
                unsafe { Counting.dealloc(Counting.alloc(layout), layout) };
            })
            .join()
            .expect("thread");
        }
        // SAFETY: non-zero layout; freed at once.
        unsafe { a.dealloc(a.alloc(layout), layout) };
        let after = zone_stats();
        if cfg!(debug_assertions) {
            assert_eq!(after.allocs, before.allocs + 2);
            assert_eq!(after.frees, before.frees + 1);
            assert_eq!(after.entries, before.entries + 2);
        } else {
            assert_eq!(after, before, "zones do nothing in release builds");
        }
    }
}
