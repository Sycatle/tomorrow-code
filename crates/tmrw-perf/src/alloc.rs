#![expect(
    unsafe_code,
    reason = "implementing `GlobalAlloc` is unsafe by contract; it only forwards to `System` and counts"
)]

//! A counting global allocator, installed by the perf binaries only: the production `tmrw`
//! binary keeps the system allocator.
//!
//! Counters are process-wide and relaxed. The load bench runs on one thread, so they are exact
//! there; the micro-benches read them around a single iteration.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

/// Forwards to the system allocator and counts allocation calls, bytes requested and live bytes.
pub struct Counting;

/// The counters at one instant.
#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    /// Allocation calls so far (`alloc`, `alloc_zeroed` and `realloc`).
    pub allocs: u64,
    /// Bytes requested so far; a `realloc` adds only what it grows by.
    pub bytes: u64,
    /// Bytes allocated and not yet freed.
    pub live: i64,
    /// Highest `live` since the last [`reset_peak`].
    pub peak: i64,
}

/// Reads the counters.
pub fn snapshot() -> Snapshot {
    Snapshot {
        allocs: ALLOCS.load(Relaxed),
        bytes: BYTES.load(Relaxed),
        live: LIVE.load(Relaxed),
        peak: PEAK.load(Relaxed),
    }
}

/// Restarts the peak at the current live size.
pub fn reset_peak() {
    PEAK.store(LIVE.load(Relaxed), Relaxed);
}

unsafe extern "C" {
    /// glibc: consolidates the free lists of every arena and gives what it can back to the
    /// system.
    fn malloc_trim(pad: usize) -> i32;
}

/// Has the system allocator sort out what the setup of a measure freed, before the measure.
///
/// A load point frees millions of blocks while it builds its sessions (the template history,
/// the rows of each replay). glibc keeps them unsorted until a later allocation in the same arena
/// needs a block it cannot take from the top: that allocation then walks them all, a cost of
/// about 12 million instructions at 10 000 turns that lands in whichever measured turn makes it
/// first, or in none, depending on which arena each thread got. Sorting them here makes the
/// measured turns pay only for themselves.
pub fn release_freed() {
    // SAFETY: `malloc_trim` takes no pointer and only reorganizes the allocator's own lists.
    unsafe {
        malloc_trim(0);
    }
}

fn grew(by: usize) {
    ALLOCS.fetch_add(1, Relaxed);
    BYTES.fetch_add(by as u64, Relaxed);
    let live = LIVE.fetch_add(by as i64, Relaxed) + by as i64;
    PEAK.fetch_max(live, Relaxed);
}

// SAFETY: every method forwards its arguments unchanged to `System`, which upholds the
// `GlobalAlloc` contract; the counters never touch the memory handed out.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: same layout, same contract as ours.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: same layout, same contract as ours.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as i64, Relaxed);
        // SAFETY: `ptr` and `layout` come from a matching `alloc` of ours, so of `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` and `layout` come from a matching `alloc` of ours, so of `System`.
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            ALLOCS.fetch_add(1, Relaxed);
            let delta = new_size as i64 - layout.size() as i64;
            BYTES.fetch_add(delta.max(0) as u64, Relaxed);
            let live = LIVE.fetch_add(delta, Relaxed) + delta;
            PEAK.fetch_max(live, Relaxed);
        }
        moved
    }
}
