//! Renderer port #1: the title's 32-bit graphics heap as the card's own
//! memory (`VICTORY_PORT_CONSTANTS`, off by default).
//!
//! What the title does (game_scarlett_master.exe, the routine at image
//! +0x1e86440, reached at its start): one `XMemVirtualAlloc` of the five
//! sizes it is given together (kind 0x42000: a reservation of 64 KiB
//! pages, flags 7: graphics memory below 4 GiB, 185 MB at 0x34310000 in
//! every run so far), split into five placeholders (`VirtualFree` with
//! `MEM_PRESERVE_PLACEHOLDER`), each turned into graphics memory of its own
//! protection (`XMemVirtualAlloc`, kind 0x20406000, flags 0x27); then ONE
//! `XMemAllocatePhysicalPages` for all their pages and five
//! `XMemMapPhysicalPages`, in order, each from the next page of that one
//! array. `xmem` makes one section of all the pages, so the whole
//! reservation is one stretch of one section: views that follow one
//! another in memory and in the section alike. The title's 174 MB buffer at
//! 0x34e10000 (where its ring of constants lies, and what the skinning
//! passes write through one view of all of it) is in it; it is never
//! tile-mapped (`CopyPageMappings` maps the GPU heap's pages, not these).
//!
//! What the layer did with it: a host copy in the card's memory, the title's
//! writes found and sent up (17 MB a frame in ~600 pieces), what shaders
//! wrote fetched back and merged, and every constant buffer read out of it
//! (~6,000 fills a frame) either waited for flights or done on the card
//! from the copy.
//!
//! What is done here instead: the stretch is mapped once more, at an
//! address of ours (a view of the same section: the same physical pages),
//! and opened as a host heap there (`OpenExistingHeapFromAddress1`); title
//! buffers and windows of title memory in it are buffers placed in that
//! heap ([`crate::shadow::Shadow`]'s in-place form): the card reads and
//! writes the title's bytes where the title wrote them. Nothing is tracked,
//! sent up, fetched back or compared for it, and no compare or hash pass
//! of ours ever runs over it (they are for copies in the card's memory:
//! one such pass over memory shared with the PC removed the device on
//! another tree). No tile mapping is ever made into this heap (that removes
//! the device).
//!
//! Why our own view: a heap opened from an address holds the pages it was
//! opened on: the title could not unmap, decommit or protect them while it
//! stands. Opened on our view, the title's own views stay free to change.
//! When the title maps other pages at such an address, what is in place
//! there is let go (`crate::inplace::title_memory_freeing`) and the region
//! forgotten; the view of ours stays (shortcut: it is never unmapped, a
//! few hundred MB of address space at most).
//!
//! What it assumes: the CPU steps of ours that read this memory at
//! submission (fills of constant buffers, the title's buffer copies done on
//! the CPU) read what the title's CPU wrote, not what a submission still in
//! the air writes there: in place nothing tells the flights' writes, so
//! nothing waits for them. The title's constants are its CPU's; how many
//! such steps there are is on the frame-rate line ([`log`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::inplace::{Placed, cover, stretch};

const K64: u64 = 64 << 10;

/// The ported memory lies below this: the title's graphics memory for
/// 32-bit addresses, which only that heap is.
const LOW: u64 = 1 << 32;

/// The most bytes of one region: its pages are locked into the PC's memory
/// while the heap stands.
const MOST: u64 = 512 << 20;

/// `VICTORY_PORT_CONSTANTS`: `1` turns renderer port #1 on (title buffers
/// and windows of title memory in the title's 32-bit graphics memory, view
/// memory that is one stretch of a section, used in place); unset or
/// anything else: off, everything as before.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #1.
    *ON.get_or_init(|| {
        let asked = std::env::var("VICTORY_PORT_CONSTANTS").is_ok_and(|v| v.trim() == "1");
        // Under Wine (vkd3d-proton, measured on RADV with GE-Proton11-14) a
        // heap opened from the address of a view of ours does not alias the
        // title's view of the same section: the card reads none of what the
        // title writes there and the title sees none of the card's writes
        // (`VICTORY_INPLACE_PROBE=1`, "a view of our own of a committed
        // section"). In place the card would read stale constants.
        // With a libdrm that lets the card take pages of a file (scripts/
        // play-linux.sh --shared-views) it does: tried once here.
        if asked && crate::host::under_wine() {
            let shared = crate::host::host().is_some_and(|h| crate::inplace::own_view_shared(&h.device));
            if !shared {
                tracing::warn!(
                    "renderer port 1 (VICTORY_PORT_CONSTANTS=1) left off under Wine: a heap opened on a view of ours does not see the title's view there (libdrm's USERPTR takes anonymous memory only)"
                );
                return false;
            }
            tracing::info!("renderer port 1 under Wine: a heap opened on a view of ours shows the title's view (tried)");
        }
        asked
    })
}

/// A stretch of title memory opened as a heap through a view of ours.
struct Region {
    start: u64,
    end: u64,
    heap: ID3D12Heap,
}

/// The section and offset of each 64 KiB page a region was opened over.
type Pages = Vec<(usize, u64)>;

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// The lowest start and highest end of every region (both 0: none), for a
/// quick look on the paths that run thousands of times a frame.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: regions opened, their bytes; title buffers and windows
/// placed; refused because the memory is not one stretch of a section,
/// not committed, refused by the host; regions forgotten because the title
/// mapped other pages there; regions dropped for being mapped anew while
/// they were opened. Then, since the last line: fills read out of
/// ported memory on the CPU, their bytes, buffer copies on the CPU that
/// touch it, their bytes.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// Whether `[at, at + len)` may be ported: in the title's 32-bit graphics
/// memory.
pub(crate) fn wanted(at: u64, len: u64) -> bool {
    on() && at.checked_add(len).is_some_and(|end| (end <= LOW || everywhere()) && len > 0)
}

/// `VICTORY_PORT_ALL=1` (experimental): all view memory, not only the
/// 32-bit graphics memory: the page pool's windows too, which the title
/// maps pages into and out of (each remap lets go what is in place there).
/// On an integrated GPU their copies were 1.8 GB of the PC's 16 (run 39).
fn everywhere() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_ALL").is_ok_and(|v| v.trim() == "1"))
}

/// Title memory `[start, start + len)` in place, if [`wanted`] and the
/// memory is one stretch of a section: a buffer placed in the region's
/// heap. `None` leaves the caller to do what it did before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if !wanted(start, len) {
        return None;
    }
    let host = crate::host::host()?;
    match place_in(&host.device, start, len) {
        Ok(placed) => {
            crate::inplace::counted(window, len);
            let n = STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "renderer port 1: title memory in place, read and written by the card where the title has it"
                );
            }
            Some(placed)
        }
        Err((at, why)) => {
            let n = STATS[at].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, "renderer port 1: title memory not in place, a copy as before");
            }
            None
        }
    }
}

/// [`place_for`]'s work: the region holding the pages of `[start, start +
/// len)`, opened if none does, and a buffer placed in it. `Err` with the
/// statistic to count and why.
pub(crate) fn place_in(device: &ID3D12Device, start: u64, len: u64) -> Result<Placed, (usize, String)> {
    let at = start & !(K64 - 1);
    let end = (start + len.max(1)).next_multiple_of(K64);
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            let (region, pages) = open_region(device, at, end)?;
            regions.push(region);
            let n = regions.len() - 1;
            bounds(&regions);
            // The title may have mapped other pages there while the region
            // was made, and [`forget`] passed it by: it was not within the
            // bounds yet. Asked after the bounds are set, so that a change
            // from here on does find it.
            let r = &regions[n];
            if !still_shows(r.start, r.end, &pages) {
                regions.pop();
                bounds(&regions);
                return Err((8, "mapped anew while it was opened".to_owned()));
            }
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(r.end - r.start, Ordering::Relaxed);
            n
        }
    };
    let region = &regions[i];
    let buffer = crate::inplace::place(device, &region.heap, at - region.start, end - at).map_err(|e| (6, format!("no buffer placed in the region: {e}")))?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(Placed { buffer, heap: region.heap.clone(), gpu, bias: start - at })
}

/// Whether the title's views of `[start, end)` still show `pages`.
fn still_shows(start: u64, end: u64, pages: &[(usize, u64)]) -> bool {
    crate::inplace::pages_in(start as usize, end as usize).is_some_and(|now| now == pages)
}

/// Opens the stretch around `[at, end)` (64 KiB aligned) as a heap through
/// a view of ours of the same pages.
fn open_region(device: &ID3D12Device, at: u64, end: u64) -> Result<(Region, Pages), (usize, String)> {
    let Some((first, bytes, section, offset)) = stretch(at as usize, (end - at) as usize) else {
        if everywhere() && stitching() {
            return open_stitched(device, at, end);
        }
        return Err((3, format!("not one stretch of a section: {:?}", cover(at as usize, (end - at) as usize))));
    };
    // The whole stretch, kept to what may be ported: the next buffer in it
    // finds the region made.
    let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
    if first < LOW && first + bytes > LOW {
        bytes = LOW.saturating_sub(first);
    }
    if bytes > MOST {
        // Only what was asked for.
        offset += at - first;
        (first, bytes) = (at, end - at);
    }
    if bytes > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err((3, format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    // SAFETY: the section of a view the title has; the runtime keeps its
    // handle open while a view of it is there, and the range is inside it.
    let view = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if view == 0 {
        return Err((5, format!("no view of the stretch: {}", std::io::Error::last_os_error())));
    }
    let unmap = || {
        // SAFETY: our own view, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    };
    if !committed(view, bytes as usize) {
        unmap();
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes as usize)) {
        Ok(heap) => {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                section = format_args!("{section:#x}"),
                offset = format_args!("{offset:#x}"),
                view = format_args!("{view:#x}"),
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap through a view of ours"
            );
            // Run 40 and 42: the kernel refused the first list after this
            // (-EFAULT), the check's own read too.
            if std::env::var("VICTORY_PORT_CHECK").is_ok_and(|v| v.trim() == "1") {
                scan_region(device, view, bytes as usize);
                check_region(device, &heap, bytes);
            }
            // shortcut: the view stays mapped for good (the heap holds its
            // pages while anything names it).
            let pages = (0..bytes).step_by(K64 as usize).map(|i| (section, offset + i)).collect();
            Ok((Region { start: first, end: first + bytes, heap }, pages))
        }
        Err(e) => {
            unmap();
            Err((5, format!("refused by the host: {e}")))
        }
    }
}

/// `VICTORY_PORT_STITCH=0`: with [`everywhere`], pages that do not follow
/// one another in their section are left to copies, as before.
fn stitching() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !std::env::var("VICTORY_PORT_STITCH").is_ok_and(|v| v.trim() == "0"))
}

/// Regions opened over scattered pages, since the start.
static STITCHED: AtomicU64 = AtomicU64::new(0);

/// [`open_region`] of pages that do not follow one another in their
/// section: lined up side by side in a view of ours, one 64 KiB view each
/// (`card_scattered_pages_stitched`). Only `[at, end)`, which the title
/// shows as one range of addresses.
fn open_stitched(device: &ID3D12Device, at: u64, end: u64) -> Result<(Region, Pages), (usize, String)> {
    let bytes = (end - at) as usize;
    if end - at > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    let Some(pages) = crate::inplace::pages_in(at as usize, end as usize) else {
        return Err((3, format!("not all of it shown: {:?}", cover(at as usize, bytes))));
    };
    let view = line_up(&pages).ok_or_else(|| (5, format!("pages not lined up: {}", std::io::Error::last_os_error())))?;
    let drop_view = || unline(view, pages.len());
    if !committed(view, bytes) {
        drop_view();
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes)) {
        Ok(heap) => {
            STITCHED.fetch_add(1, Ordering::Relaxed);
            // shortcut: the views stay mapped for good, as `open_region`'s.
            Ok((Region { start: at, end, heap }, pages))
        }
        Err(e) => {
            drop_view();
            Err((5, format!("refused by the host: {e}")))
        }
    }
}

/// One reservation with a 64 KiB view of each of `pages` (section, offset)
/// in turn: its address.
fn line_up(pages: &[(usize, u64)]) -> Option<usize> {
    const PAGE: usize = K64 as usize;
    // SAFETY: a reservation of our own, split and mapped over piece by
    // piece; each section is one a view of the title's shows, so its handle
    // is open.
    unsafe {
        let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
        let hole = mem::VirtualAlloc2(process, std::ptr::null(), pages.len() * PAGE, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
            .cast::<u8>();
        if hole.is_null() {
            return None;
        }
        for (i, &(section, offset)) in pages.iter().enumerate() {
            let here = hole.add(i * PAGE);
            if i + 1 < pages.len() {
                mem::VirtualFree(here.cast(), PAGE, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            }
            let view = mem::MapViewOfFile3(section as _, process, here.cast(), offset, PAGE, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
            if view.Value.is_null() {
                // The views made, then what is left of the reservation.
                unline(hole as usize, i);
                mem::VirtualFree(here.cast(), 0, mem::MEM_RELEASE);
                if i + 1 < pages.len() {
                    mem::VirtualFree(here.add(PAGE).cast(), 0, mem::MEM_RELEASE);
                }
                return None;
            }
        }
        Some(hole as usize)
    }
}

/// Unmaps the first `pages` views of [`line_up`]'s at `view`.
fn unline(view: usize, pages: usize) {
    for i in 0..pages {
        // SAFETY: a view of ours, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: (view + i * K64 as usize) as *mut _ }) };
    }
}

/// `VICTORY_PORT_CHECK=1`, first: the view opened again in slices of
/// 8 MB, each read by the card on a queue of its own, until one fails: the
/// part of the region the kernel will not take (runs 40, 42, 44).
fn scan_region(device: &ID3D12Device, view: usize, bytes: usize) {
    const SLICE: usize = 8 << 20;
    let Ok(mut rig) = crate::inplace::Rig::new(device) else { return };
    let mut at = 0;
    while at < bytes {
        let n = SLICE.min(bytes - at);
        // What Windows says of the slice's pages, for the log.
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        unsafe { mem::VirtualQuery((view + at) as *const _, &mut info, size_of_val(&info)) };
        let read = crate::inplace::open(device, crate::inplace::From::Part(view + at, n)).and_then(|heap| {
            let buffer = crate::inplace::place(device, &heap, 0, n as u64)?;
            rig.fetch(&buffer, 0, 64 << 10).map(|_| ())
        });
        let ok = read.is_ok();
        tracing::warn!(
            offset = format_args!("{at:#x}"),
            n,
            ok,
            error = ?read.err(),
            state = format_args!("{:#x}", info.State),
            protect = format_args!("{:#x}", info.Protect),
            kind = format_args!("{:#x}", info.Type),
            region = format_args!("{:#x}+{:#x}", info.BaseAddress as usize, info.RegionSize),
            "renderer port 1: a slice of the view read by the card"
        );
        if !ok {
            return;
        }
        at += n;
    }
}

/// `VICTORY_PORT_CHECK=1`: a buffer over the whole region read by the card
/// at once, on a queue of its own: a region the kernel will not take
/// fails here, before any list of the title's names it.
fn check_region(device: &ID3D12Device, heap: &ID3D12Heap, bytes: u64) {
    let checked = crate::inplace::Rig::new(device).and_then(|mut rig| {
        let buffer = crate::inplace::place(device, heap, 0, bytes)?;
        rig.fetch(&buffer, 0, 64 << 10).map(|_| ())
    });
    // SAFETY: a plain query.
    let removed = unsafe { device.GetDeviceRemovedReason() };
    tracing::warn!(?checked, ?removed, "renderer port 1: the card read the new region on a queue of its own");
}

/// Whether every page of `[at, at + len)` is committed.
fn committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// The title maps other pages at `[at, at + len)`: the regions over it are
/// forgotten (what is placed in them is let go by the caller).
pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = regions.len();
    regions.retain(|r| r.end <= at || r.start >= end);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

/// Whether `[at, at + len)` touches ported memory (a quick look).
fn touches(at: usize, len: usize) -> bool {
    let hi = BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > BOUNDS[0].load(Ordering::Relaxed)
}

/// `n` view-heap slots over memory let go were made anew.
pub(crate) fn remade(n: usize) {
    REMADE.fetch_add(n as u64, Ordering::Relaxed);
}

static REMADE: AtomicU64 = AtomicU64::new(0);
/// Whether all of `[at, at + len)` is ported memory.
pub(crate) fn holds(at: u64, len: u64) -> bool {
    let Some(end) = at.checked_add(len).filter(|_| touches(at as usize, len as usize)) else {
        return false;
    };
    REGIONS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|r| r.start <= at && end <= r.end)
}

/// A fill of upload memory read `len` bytes at `src` on the CPU.
pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        STATS[10].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// A title buffer copy was done on the CPU.
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS[11].fetch_add(1, Ordering::Relaxed);
        STATS[12].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// For the frame-rate line: what is in place, and what of ours read or
/// wrote it on the CPU per frame.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let per: Vec<f64> = STATS[9..].iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "renderer port 1 (VICTORY_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there); {} view-heap slots made anew over memory mapped again; {} regions of scattered pages lined up; {} dropped for being mapped anew while opened",
        s[0],
        s[1] >> 20,
        s[2],
        per[0],
        per[1] / 1024.0,
        per[2],
        per[3] / 1024.0,
        s[3],
        s[4],
        s[5],
        s[6],
        s[7],
        REMADE.load(Ordering::Relaxed),
        STITCHED.load(Ordering::Relaxed),
        s[8],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the title's 32-bit memory is asked for.
    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        // The switch is read once from the environment; tests do not set
        // it, so nothing is wanted.
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0xe_1c80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    /// A stretch of a reserved section, mapped as `xmem` maps physical
    /// pages (views of consecutive pages in turn, committed), is opened
    /// through a view of ours: the card reads the bytes the title's views
    /// show, at the buffer's offset, and its writes show in them; a second
    /// buffer in the stretch is placed in the same region.
    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        let _one = crate::watch::one_test_at_a_time();
        let _turn = crate::indirect::tests::warp_turn();
        let Some(device) = crate::inplace::tests::warp() else { return };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section, placeholder and views made
        // here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // Two views, pages 0..3 and 3..8 of the section, in turn.
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(placed.bias, 0x40);
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            // Another buffer in the same stretch: the same region.
            let regions = REGIONS.lock().unwrap().len();
            let second = place_in(&device, base + 6 * K as u64, 100).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(), regions, "one region for the stretch");
            assert_eq!(second.bias, 0);
            // The title's views may change under the heap.
            drop((placed, second));
            forget(base as usize, 8 * K);
            for view in views {
                assert!(mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            }
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// As run 40 met it, on the card (`--ignored`): one committed section of
    /// all the title's physical pages (6.1 GB, as `xmem` makes it under
    /// Wine), five views of consecutive pages of it in one placeholder
    /// reservation (the title's 185 MB of graphics memory, below 4 GiB when
    /// the reservation lands there), and a buffer of 174 MB placed in the
    /// stretch through a view of ours; the card reads and writes it, then a
    /// list runs that names only another buffer of ours.
    #[test]
    #[ignore]
    fn card_the_title_graphics_memory_in_place() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        const K: usize = 64 << 10;
        const MB: usize = 1 << 20;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a card");
        let device = device.expect("a device");
        let whole: u64 = std::env::var("VICTORY_BIG_SECTION_MB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(6250) << 20;
        let parts: [usize; 5] = [16 * MB, 32 * MB, 8 * MB, 128 * MB + 64 * K * 3, 1 * MB];
        let total: usize = parts.iter().sum();
        // SAFETY (the whole test): the section, placeholder and views made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_COMMIT,
                (whole >> 32) as u32,
                whole as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            // Below 4 GiB where the reservation can be had there, as the title's is.
            let want = std::env::var("VICTORY_BIG_AT").ok().and_then(|v| u64::from_str_radix(v.trim_start_matches("0x"), 16).ok()).unwrap_or(0x9_3e0_000);
            let mut hole = mem::VirtualAlloc2(process, want as *const _, total, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0).cast::<u8>();
            if hole.is_null() {
                hole = mem::VirtualAlloc2(process, std::ptr::null(), total, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0).cast::<u8>();
            }
            assert!(!hole.is_null());
            eprintln!("title reservation at {:#x}, {} MB", hole as usize, total >> 20);
            let mut at = 0usize;
            let mut views = Vec::new();
            for (i, &n) in parts.iter().enumerate() {
                if i + 1 < parts.len() {
                    mem::VirtualFree(hole.add(at).cast(), n, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
                }
                let view = mem::MapViewOfFile3(section, process, hole.add(at).cast(), at as u64, n, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                crate::inplace::title_memory_view(view.Value as usize, n, section as usize, at as u64);
                views.push(view);
                at += n;
            }
            // The title writes a little here and there, as a fresh heap is.
            for off in (0..total).step_by(8 * MB) {
                *hole.add(off) = 1;
            }
            let base = hole as u64;
            let (start, len) = (base + 11 * MB as u64, 174 * MB as u64);
            let placed = place_in(&device, start, len).unwrap_or_else(|e| panic!("not placed: {e:?}"));
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for probe in [0u64, len / 2, len - K as u64] {
                let at = (start + probe) as *mut u8;
                for (i, b) in std::slice::from_raw_parts_mut(at, K).iter_mut().enumerate() {
                    *b = (i * 7 + probe as usize) as u8;
                }
                let got = rig.fetch(&placed.buffer, placed.bias + probe, K);
                let same = got.as_ref().is_ok_and(|g| g == std::slice::from_raw_parts(at, K));
                eprintln!("the card reads the title's bytes at +{probe:#x}: {same} ({:?})", got.err());
            }
            let stored = rig.store(&placed.buffer, placed.bias + 5 * MB as u64, &[0x5a; 256]);
            let shows = std::slice::from_raw_parts((start + 5 * MB as u64) as *const u8, 256).iter().all(|&b| b == 0x5a);
            eprintln!("the card's write shows in the title's view: {shows} ({stored:?})");
            eprintln!("device removed reason: {:?}", device.GetDeviceRemovedReason());
            drop(placed);
            forget(base as usize, total);
            for view in views {
                mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER);
            }
            crate::inplace::views_gone(base as usize, total);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// Pages of a section that do not follow one another, lined up side by
    /// side in a view of ours (one 64 KiB view each) and opened as one heap:
    /// whether the kernel takes such a range, and whether the card reads and
    /// writes the title's pages through it (`--ignored`, with
    /// `scripts/libdrm-shared.sh`'s library).
    #[test]
    #[ignore]
    fn card_scattered_pages_stitched() {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        const K: usize = 64 << 10;
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("a card");
        let device = device.expect("a device");
        // SAFETY (the whole test): the section, placeholders and views made here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let whole = 1u64 << 30;
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_COMMIT,
                0,
                whole as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            // 64 KiB views of `offsets`, side by side in one reservation.
            let line = |offsets: &[u64]| -> usize {
                let total = offsets.len() * K;
                let hole = mem::VirtualAlloc2(process, std::ptr::null(), total, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0).cast::<u8>();
                assert!(!hole.is_null());
                for (i, &offset) in offsets.iter().enumerate() {
                    if i + 1 < offsets.len() {
                        mem::VirtualFree(hole.add(i * K).cast(), K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
                    }
                    let view = mem::MapViewOfFile3(section, process, hole.add(i * K).cast(), offset, K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                    assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                }
                hole as usize
            };
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for pages in [4usize, 64, 1024] {
                // Every seventh page of the section, backwards: no two follow.
                let offsets: Vec<u64> = (0..pages).map(|i| ((pages - 1 - i) * 7 * K + K) as u64).collect();
                let title = line(&offsets);
                for i in 0..pages {
                    std::slice::from_raw_parts_mut((title + i * K) as *mut u8, K).fill((i % 251) as u8 + 1);
                }
                let ours = line(&offsets);
                let began = std::time::Instant::now();
                let heap = crate::inplace::open(&device, crate::inplace::From::Part(ours, pages * K));
                eprintln!("{pages} scattered pages: opened {:?} in {:?}", heap.as_ref().map(|_| ()), began.elapsed());
                let Ok(heap) = heap else { continue };
                let buffer = crate::inplace::place(&device, &heap, 0, (pages * K) as u64).expect("a buffer in the heap");
                let mut reads = 0;
                for i in [0, 1, pages / 2, pages - 1] {
                    let got = rig.fetch(&buffer, (i * K) as u64, K);
                    reads += u32::from(got.as_ref().is_ok_and(|g| g.iter().all(|&b| b == (i % 251) as u8 + 1)));
                    if let Err(e) = got {
                        eprintln!("  read of page {i}: {e}");
                    }
                }
                let stored = rig.store(&buffer, ((pages - 1) * K) as u64, &[0xa5; 256]);
                let shows = std::slice::from_raw_parts((title + (pages - 1) * K) as *const u8, 256).iter().all(|&b| b == 0xa5);
                eprintln!("  the card reads the title's pages: {reads} of 4; its write shows there: {shows} ({stored:?}); device: {:?}", device.GetDeviceRemovedReason());
            }
        }
    }
}
