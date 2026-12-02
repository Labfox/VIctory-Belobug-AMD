//! Big blocks of the process's allocator straight from the system's virtual
//! memory, outside the process heap's lock (`VICTORY_BIG_DIRECT`, on; `0`: all
//! through the heap, as before).
//!
//! The heap makes a block of a megabyte or more with a call for virtual
//! memory of its own, and makes it under its one lock: every other
//! allocation of every thread waits meanwhile. While an area streams in the
//! DirectStorage workers' buffers and the translating threads' maps of a
//! list's table entries grow by such blocks, and the translating threads
//! waited for the heap's lock 4-5 % of their wall time, 11 % of the time they
//! held a list (profile of play-20261127-160853, 22:10:16-21: RtlAllocateHeap
//! and RtlFreeHeap in RtlEnterCriticalSection, NtAllocateVirtualMemory under
//! it). A block of [`BIG`] bytes or more is now asked of the system by the
//! thread itself, without that lock; the system gives it zeroed.
//!
//! Whether a block is one of these follows from its layout alone (size and
//! alignment), which its release and its reallocation are given again; the
//! switch is read once, at the first allocation, without allocating.

use std::alloc::{GlobalAlloc, Layout, System};

/// Blocks of this many bytes and more are asked of the system directly.
pub(crate) const BIG: usize = 1 << 20;
/// The system's granularity: alignments up to it are met.
const GRANULE: usize = 64 << 10;

/// Bit 0: decided; bit 1: blocks asked directly; bit 2: kept for reuse
/// ([`kept`]). Decided once, at the first allocation that asks.
static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn state() -> u8 {
    use std::sync::atomic::Ordering::Relaxed;
    let state = ON.load(Relaxed);
    if state & 1 != 0 {
        return state;
    }
    let mut decided = 1;
    if !switched_off("VICTORY_BIG_DIRECT") {
        decided |= 2;
        if !switched_off("VICTORY_BIG_KEEP") {
            decided |= 4;
        }
    }
    // The first reader decides; every later call sees that.
    let _ = ON.compare_exchange(0, decided, Relaxed, Relaxed);
    ON.load(Relaxed)
}

fn on() -> bool {
    state() & 2 != 0
}

/// Whether big blocks let go are kept for the next of their size class
/// (`VICTORY_BIG_KEEP`, on; `0`: given back at once).
///
/// Asked and given back each time, they were calls for virtual memory, each
/// waiting for the process's address-space lock, which the page copier's
/// mappings and unmappings wait for too: 8.7 s of `VirtualAlloc` and
/// `VirtualFree` over 60 s of the threads' time in the freezes of
/// play-20261127-184149 (lists' maps of table entries made and let go with
/// their lists, DirectStorage's destination buffers, the sweep's lists),
/// while the copier went at 0.3-0.7 ms a page. Blocks are made at the size
/// of their class (four classes for each power of two: at most a quarter
/// more), and up to [`KEPT_BYTES`] of them kept, none over [`KEPT_LARGEST`].
fn keeping() -> bool {
    state() & 4 != 0
}

/// `name=0` in the environment, read without allocating.
#[cfg(windows)]
fn switched_off(name: &str) -> bool {
    use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;
    // (Terminated: one zero more than the name's units.)
    let mut wide = [0u16; 64];
    for (to, from) in wide.iter_mut().take(63).zip(name.encode_utf16()) {
        *to = from;
    }
    let mut value = [0u16; 8];
    // SAFETY: a terminated name and a buffer of the size given.
    let n = unsafe { GetEnvironmentVariableW(wide.as_ptr(), value.as_mut_ptr(), value.len() as u32) };
    n == 1 && value[0] == u16::from(b'0')
}

#[cfg(not(windows))]
fn switched_off(_: &str) -> bool {
    true
}

/// The size a block of `size` bytes (at least [`BIG`]) is made at: rounded
/// up to a quarter of its power of two.
fn class(size: usize) -> usize {
    let top = usize::BITS - 1 - size.leading_zeros();
    let step = (1usize << top) / 4;
    size.div_ceil(step) * step
}

/// Bytes of kept blocks at most, and the largest block kept.
const KEPT_BYTES: usize = 256 << 20;
const KEPT_LARGEST: usize = 64 << 20;
/// Places for kept blocks.
const KEPT_PLACES: usize = 128;

/// Kept blocks (address and size; 0: a free place) and their bytes, under a
/// lock of its own that never allocates.
struct Kept {
    blocks: [(usize, usize); KEPT_PLACES],
    bytes: usize,
}

static KEPT: std::sync::Mutex<Kept> = std::sync::Mutex::new(Kept { blocks: [(0, 0); KEPT_PLACES], bytes: 0 });

/// Since the start: big blocks taken from the kept ones, made, kept, given
/// back.
pub(crate) static KEPT_COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn kept() -> std::sync::MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// A kept block of exactly `size` bytes (a class size), if there is one.
fn take_kept(size: usize) -> Option<*mut u8> {
    let mut kept = kept();
    let place = kept.blocks.iter().position(|&(at, s)| at != 0 && s == size)?;
    let (at, _) = std::mem::replace(&mut kept.blocks[place], (0, 0));
    kept.bytes -= size;
    Some(at as *mut u8)
}

/// Keeps the block at `at` of `size` bytes if there is room; whether it did.
fn keep(at: *mut u8, size: usize) -> bool {
    if size > KEPT_LARGEST {
        return false;
    }
    let mut kept = kept();
    if kept.bytes + size > KEPT_BYTES {
        return false;
    }
    let Some(place) = kept.blocks.iter().position(|&(at, _)| at == 0) else {
        return false;
    };
    kept.blocks[place] = (at as usize, size);
    kept.bytes += size;
    true
}

/// Asks the system for a block of `size` bytes, or takes a kept one.
fn make(size: usize, zeroed: bool) -> *mut u8 {
    use std::sync::atomic::Ordering::Relaxed;
    if !keeping() {
        return system_alloc(size);
    }
    let size = class(size);
    if let Some(at) = take_kept(size) {
        KEPT_COUNTS[0].fetch_add(1, Relaxed);
        if zeroed {
            // SAFETY: a block of ours of `size` bytes, nobody else's now.
            unsafe { std::ptr::write_bytes(at, 0, size) };
        }
        return at;
    }
    KEPT_COUNTS[1].fetch_add(1, Relaxed);
    system_alloc(size)
}

/// Lets go of a block [`make`] made for `size` bytes.
fn let_go(at: *mut u8, size: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    if keeping() && keep(at, class(size)) {
        KEPT_COUNTS[2].fetch_add(1, Relaxed);
        return;
    }
    KEPT_COUNTS[3].fetch_add(1, Relaxed);
    system_free(at);
}

/// Whether a block of `layout` is asked of the system directly.
fn direct(layout: &Layout) -> bool {
    layout.size() >= BIG && layout.align() <= GRANULE && on()
}

/// [`GlobalAlloc::alloc`] (`zeroed`: `alloc_zeroed`).
///
/// # Safety
/// As for [`GlobalAlloc::alloc`].
pub(crate) unsafe fn alloc(layout: Layout, zeroed: bool) -> *mut u8 {
    if direct(&layout) {
        return make(layout.size(), zeroed);
    }
    // SAFETY: the caller's contract, passed on.
    unsafe { if zeroed { System.alloc_zeroed(layout) } else { System.alloc(layout) } }
}

/// [`GlobalAlloc::dealloc`].
///
/// # Safety
/// As for [`GlobalAlloc::dealloc`].
pub(crate) unsafe fn dealloc(at: *mut u8, layout: Layout) {
    if direct(&layout) {
        let_go(at, layout.size());
        return;
    }
    // SAFETY: the caller's contract, passed on.
    unsafe { System.dealloc(at, layout) }
}

/// [`GlobalAlloc::realloc`].
///
/// # Safety
/// As for [`GlobalAlloc::realloc`].
pub(crate) unsafe fn realloc(at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    let Ok(new) = Layout::from_size_align(size, layout.align()) else {
        return std::ptr::null_mut();
    };
    if !direct(&layout) && !direct(&new) {
        // SAFETY: the caller's contract, passed on.
        return unsafe { System.realloc(at, layout, size) };
    }
    // Made at its class's size: one of the same class fits as it is.
    if keeping() && direct(&layout) && direct(&new) && class(layout.size()) == class(size) {
        return at;
    }
    // SAFETY: a valid layout of a non-zero size (`realloc`'s contract).
    let moved = unsafe { alloc(new, false) };
    if !moved.is_null() {
        // SAFETY: both blocks hold at least the bytes copied; distinct blocks.
        unsafe {
            std::ptr::copy_nonoverlapping(at, moved, layout.size().min(size));
            dealloc(at, layout);
        }
    }
    moved
}

#[cfg(windows)]
fn system_alloc(size: usize) -> *mut u8 {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
    // SAFETY: a fresh reservation and commit of our own.
    unsafe { VirtualAlloc(std::ptr::null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE).cast() }
}

#[cfg(windows)]
fn system_free(at: *mut u8) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    // SAFETY: a block `system_alloc` made, released whole.
    unsafe { VirtualFree(at.cast(), 0, MEM_RELEASE) };
}

#[cfg(not(windows))]
fn system_alloc(_: usize) -> *mut u8 {
    std::ptr::null_mut()
}

#[cfg(not(windows))]
fn system_free(_: *mut u8) {}

/// The process's allocator in builds without the counting one
/// (`crate::copystat`, diagnostics builds): the system's, with the big
/// blocks asked for directly.
#[cfg(not(feature = "diagnostics"))]
struct Direct;

// SAFETY: blocks go to the system's allocator or to its virtual memory, and
// each comes back to the one it came from (decided by its layout).
#[cfg(not(feature = "diagnostics"))]
unsafe impl GlobalAlloc for Direct {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { alloc(layout, false) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { alloc(layout, true) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { dealloc(at, layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { realloc(at, layout, size) }
    }
}

#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: Direct = Direct;

#[cfg(test)]
mod tests {
    use super::*;

    /// Classes: a quarter of each power of two, never less than asked.
    #[test]
    fn classes_round_up_to_a_quarter_of_their_power_of_two() {
        assert_eq!(class(BIG), BIG);
        assert_eq!(class(BIG + 1), BIG + BIG / 4);
        assert_eq!(class(3 * BIG / 2 + 7), 7 * BIG / 4);
        assert_eq!(class(2 * BIG - 1), 2 * BIG);
        assert_eq!(class(5 * BIG), 5 * BIG);
        for size in [BIG, BIG + 4095, 3 * BIG + 1, 33 * BIG + 5, 1000 * BIG + 3] {
            assert!(class(size) >= size && class(size) <= size + size / 4, "{size}");
        }
    }

    /// A block let go is kept and made again for one of its class, zeroed
    /// when asked; one grown within its class stays where it is.
    #[test]
    fn kept_blocks_come_back_for_their_class() {
        if !keeping() {
            return;
        }
        // SAFETY: layouts of non-zero sizes; each block released with its own.
        unsafe {
            let layout = Layout::from_size_align(3 * BIG + 100, 16).unwrap();
            let at = alloc(layout, false);
            std::ptr::write_bytes(at, 0x5a, layout.size());
            let grown = realloc(at, layout, 3 * BIG + 200);
            assert_eq!(grown, at, "the same class");
            dealloc(grown, Layout::from_size_align(3 * BIG + 200, 16).unwrap());
            let again = alloc(Layout::from_size_align(3 * BIG + 50, 16).unwrap(), true);
            assert!((0..3 * BIG + 50).step_by(4093).all(|i| *again.add(i) == 0), "zeroed");
            dealloc(again, Layout::from_size_align(3 * BIG + 50, 16).unwrap());
        }
    }

    /// Big blocks come zeroed, keep what was written over reallocations
    /// across the threshold either way, and go back to where they came from.
    #[test]
    fn big_blocks_keep_their_bytes_across_the_threshold() {
        // SAFETY: layouts of non-zero sizes; each block released with its own.
        unsafe {
            let small = Layout::from_size_align(4096, 16).unwrap();
            let at = alloc(small, false);
            assert!(!at.is_null());
            std::ptr::write_bytes(at, 0xab, 4096);
            let grown = realloc(at, small, 3 * BIG);
            assert!(!grown.is_null());
            assert!((0..4096).all(|i| *grown.add(i) == 0xab));
            let big = Layout::from_size_align(3 * BIG, 16).unwrap();
            let shrunk = realloc(grown, big, 1000);
            assert!((0..1000).all(|i| *shrunk.add(i) == 0xab));
            dealloc(shrunk, Layout::from_size_align(1000, 16).unwrap());
            let zeroed = alloc(Layout::from_size_align(BIG, 4096).unwrap(), true);
            assert!((0..BIG).step_by(4093).all(|i| *zeroed.add(i) == 0));
            dealloc(zeroed, Layout::from_size_align(BIG, 4096).unwrap());
        }
    }
}
