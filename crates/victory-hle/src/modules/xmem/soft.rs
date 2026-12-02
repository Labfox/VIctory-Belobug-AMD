//! A software page table for streamed memory (`VICTORY_SOFT_PAGES`).
//!
//! The title streams its textures by having the GPU copy mappings into its
//! tiled heap (`CopyPageMappingsBatchX`, about 6,000 pages a second while
//! driving) from its page pool, a range it mapped all of its physical pages
//! at once, at the start. Each page was a view of its own (`MapViewOfFile3`) and an
//! unmapping (`UnmapViewOfFile2`), system calls that wait for the process's
//! one address-space lock: 0.15-2 ms a page while the world streams in, the
//! copier's backlog held DirectStorage's status entries, and the title froze
//! for seconds.
//!
//! On the console a page-mapping copy changes the GPU's page tables only:
//! "CPU page tables are unmodified by this API" (the GDK's
//! `CopyPageMappingsX` remarks). The title's processor never reads or writes
//! a copy's destination; what does here is ours: texture refreshes, the
//! kernel's copies of title memory, what shaders wrote put back. So with
//! the switch a copy's destination pages are only noted here, page by page
//! (the physical page each shows), in the call, with no system call:
//! - our GPU side reads and writes them through this table
//!   (`victory_gpu::use_soft_pages`, [`read_write`]: into the section's own
//!   view, never the address), and is told of each change as of a mapping
//!   (`title_memory_unmapping`, `_remapped`, `_view`, `_soft`);
//! - a processor access to such a page (anyone's: a title thread's, or ours
//!   in place) faults, and the page is mapped then ([`fault`], one
//!   `MapViewOfFile3`); a later change of a page so mapped unmaps it;
//! - status entries wait for nothing: no copy is left to do.
//!
//! `VICTORY_SOFT_PAGES=2` also takes the title's own maps into its page
//! pool (the reservations copies take their pages from) this way: they are
//! mapped when the title's processor first touches them. Unset or `0`: off.
//! (Grand Theft Auto VI makes one such map, before the first copy: level 2
//! takes nothing of it. Until 2026-11-28 this text had the title map into
//! the pool with `XMemMapPhysicalPagesScatter`; it does not.)
//!
//! **The title's scattered maps** (`VICTORY_SOFT_TITLE_MAPS`, [`aside`]). With
//! `XMemMapPhysicalPagesScatter` it maps pages at a third range, the
//! processor's view of the tiled heap, a page where the GPU's view has it too
//! (game_scarlett_master.exe 1.0.2.1: +0xf2c470, in the submission of a batch
//! of reads, under its batch ring's lock; of its kinds of page operations
//! those of textures change the GPU's view alone, so what is mapped here is
//! what its processor reads: models and the like). It holds the lock while
//! this runs, a page a system call or two, each of which waits for some 0.2
//! to 0.3 ms at times, and its texture streaming waits for the lock: in
//! play-20261128-194129 for 34 s, "the ring's lock held by another thread" at
//! 75 to 92 % of its passes.
//!
//! With the switch no system call is made in that call: what is mapped goes
//! into the table, what is unmapped is taken out of every note at once and
//! unmapped by a thread of ours ([`Leaving`]). `1`: that thread also maps what
//! went in, in order, so that the title finds most of it mapped; `2`: pages
//! are mapped when touched, and before kernel writes, alone. Unset or `0`:
//! off. What makes it sound:
//! - nothing is mapped at an address whose old view is not gone: a map there
//!   waits for that, or unmaps it itself ([`settle`]), and so does every other
//!   way of mapping there ([`take`], [`freed`]);
//! - until then what still shows the old page is an address the title has
//!   unmapped;
//! - a page in the table that nothing maps yet faults, whoever touches it
//!   ([`fault`]), and it is mapped, or waited for, then;
//! - DirectStorage writes into pages, not addresses (its page lists), and
//!   whoever is told of writes is told at the addresses the table shows.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, RwLock};

use super::{PAGE, Physical, Slice};

/// `VICTORY_SOFT_PAGES`: 0 off, 1 page-mapping copies, 2 also the title's
/// maps into its page pool.
pub(super) fn level() -> u8 {
    const UNSET: u8 = u8::MAX;
    static LEVEL: AtomicU8 = AtomicU8::new(UNSET);
    match LEVEL.load(Ordering::Relaxed) {
        UNSET => {
            // (Read by the GPU side, which takes the same path:
            // docs/streaming-paths.md.)
            let level = victory_gpu::soft_pages_level();
            LEVEL.store(level, Ordering::Relaxed);
            if level > 0 {
                tracing::info!(
                    level,
                    "page-mapping copies (and with 2 the title's maps into its page pool) go into a table of ours, pages mapped when touched (VICTORY_SOFT_PAGES)"
                );
            } else {
                tracing::info!(
                    "streaming as at 2026-11-27 11:55: the page copier, the title's maps, DirectStorage and textures copied back of that build \
                     (VICTORY_SOFT_PAGES off; =1 for the table of streamed pages; docs/streaming-paths.md)"
                );
            }
            level
        }
        level => level,
    }
}

/// A page the table shows: its physical page, whether a view of it is
/// mapped at the address (a fault asked for it), and whether the
/// placeholder there is the page's own (no cut needed to map it).
struct Entry {
    slice: Slice,
    mapped: bool,
    own: bool,
    /// A thread maps it now, with no lock held ([`map_now`]): nobody changes
    /// the entry until it is done ([`free_of`]).
    busy: bool,
}

/// The pages the table shows, by address. Taken after [`super::PHYSICAL`]
/// and the GPU side's change of mapping where those are taken; the GPU side
/// is never told anything with it held (it may hold its own locks and ask
/// to read through the table).
static TABLE: LazyLock<RwLock<BTreeMap<usize, Entry>>> = LazyLock::new(Default::default);
/// Epoch incremented before (even -> odd) and after (odd -> even) every
/// [`table_mut`] write lock: lets single-page [`read_write`] serve cached
/// lookups from TLS without touching `TABLE`'s global RwLock or walking its
/// `BTreeMap`.
static TABLE_EPOCH: AtomicU64 = AtomicU64::new(2);
/// Whether the table ever showed a page: the hot paths' way out.
static ANY: AtomicBool = AtomicBool::new(false);

fn table() -> std::sync::RwLockReadGuard<'static, BTreeMap<usize, Entry>> {
    TABLE.read().unwrap_or_else(|e| e.into_inner())
}

struct TableMut(std::sync::RwLockWriteGuard<'static, BTreeMap<usize, Entry>>);

impl std::ops::Deref for TableMut {
    type Target = BTreeMap<usize, Entry>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for TableMut {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for TableMut {
    fn drop(&mut self) {
        // Odd -> even before releasing `TABLE`: any reader that runs after
        // this write lock drops observes the new even epoch.
        TABLE_EPOCH.fetch_add(1, Ordering::Release);
    }
}

fn table_mut() -> TableMut {
    let guard = TABLE.write().unwrap_or_else(|e| e.into_inner());
    // Even -> odd while mutating: concurrent TLS readers fall back to `TABLE`.
    TABLE_EPOCH.fetch_add(1, Ordering::AcqRel);
    TableMut(guard)
}

const SOFT_CACHE_LEN: usize = 512;

struct SoftCacheSlot {
    page: usize,
    epoch: u64,
    section: std::sync::Weak<super::Section>,
    index: usize,
    /// Non-zero once `Section::window(index, 1)` succeeded for this committed
    /// slice (monotonic for the lifetime of `section`).
    window_at: usize,
}

impl Default for SoftCacheSlot {
    fn default() -> Self {
        Self {
            page: usize::MAX,
            epoch: 0,
            section: std::sync::Weak::new(),
            index: 0,
            window_at: 0,
        }
    }
}

#[inline]
fn soft_cache_index(page: usize) -> usize {
    let p = page / PAGE;
    (p ^ (p >> 9)) & (SOFT_CACHE_LEN - 1)
}

fn soft_cache_put(slot_idx: usize, page: usize, epoch: u64, slice: &Slice, window_at: usize) {
    SOFT_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            let slots = cache.get_or_insert_with(|| {
                (0..SOFT_CACHE_LEN).map(|_| SoftCacheSlot::default()).collect::<Vec<_>>().into_boxed_slice()
            });
            slots[slot_idx] = SoftCacheSlot {
                page,
                epoch,
                section: std::sync::Arc::downgrade(&slice.section),
                index: slice.index,
                window_at,
            };
        }
    });
}

thread_local! {
    /// This thread holds [`TABLE`] for a change: a fault now is not one to
    /// take here (it would wait for itself).
    static CHANGING: Cell<bool> = const { Cell::new(false) };
    /// Direct-mapped TLS cache for single-page [`read_write`] hits, validated
    /// by [`TABLE_EPOCH`] and holding `Weak<Section>` so sections drop
    /// immediately when freed.
    static SOFT_CACHE: std::cell::RefCell<Option<Box<[SoftCacheSlot]>>> = const { std::cell::RefCell::new(None) };
}

/// Since the copier's last line, by index: 0 pages changed in the table,
/// 1 of them left as they were (the same page), 2 page-mapping copies done
/// in the table, 3 the title's maps done in it (level 2), 4 faults that
/// mapped a page, 5 nanoseconds in them, 6 pages unmapped because the table
/// changed them after a fault, 7 views of before taken away for the table,
/// 8 pages handed back to ordinary mapping (the title mapped them itself),
/// 9 pages mapped before a kernel write into them, 10 faults on pages the
/// table showed and could not map, 11 faults of the title's own code (its
/// image), 12 reads through the table answered with zeros because the page
/// was never committed anywhere, 13 reads through it that found only zeros;
/// of the title's scattered maps ([`aside`]): 14 pages put in the table, 15
/// views left to be unmapped, 16 of them unmapped in a call of the title's
/// after all, 17 pages mapped beside it, 18 maps at an address whose old view
/// was still to go, 19 of them of the page that view shows, 20 microseconds
/// since those views were left, in all; 21 nanoseconds the calls waited for
/// the page lock, 22 for the change of mapping, 23 for old views to go, 24
/// microseconds in the unmappings beside the title, 25 how many those were,
/// 26 views that left and were unmapped in one call (a page over another), 27
/// pages DirectStorage wrote straight into ([`writes_pages`]); of
/// [`victory_gpu::soft_told`]: 28 nanoseconds in telling once more, 29 waiting
/// for mappings ([`told_mapped`]), 30 marking the pages bytes come into; 31
/// pages mapped before a kernel read of them.
static COUNTS: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
/// The longest of one call since the line, as 21, 22 and 23 of [`COUNTS`].
static LONGEST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A call of the title's waited since `began`: `which` of [`LONGEST`].
fn waited(which: usize, began: std::time::Instant) {
    let ns = began.elapsed().as_nanos() as u64;
    count(21 + which, ns);
    LONGEST[which].fetch_max(ns, Ordering::Relaxed);
}

fn count(i: usize, n: u64) {
    COUNTS[i].fetch_add(n, Ordering::Relaxed);
}

/// `VICTORY_SOFT_TITLE_MAPS`: 0 off, 1 the title's scattered maps done beside
/// it, 2 done when touched (see the head of this file). Nothing with the table
/// off.
pub(super) fn aside() -> u8 {
    const UNSET: u8 = u8::MAX;
    static ASIDE: AtomicU8 = AtomicU8::new(UNSET);
    #[cfg(test)]
    if let Some(level) = ASIDE_IN_TEST.get() {
        return level;
    }
    match ASIDE.load(Ordering::Relaxed) {
        UNSET => {
            let asked = std::env::var("VICTORY_SOFT_TITLE_MAPS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0u8).min(2);
            let aside = if level() == 0 { 0 } else { asked };
            ASIDE.store(aside, Ordering::Relaxed);
            if aside > 0 {
                tracing::info!(aside, "the title's scattered maps go into the table of streamed pages, their system calls beside it (VICTORY_SOFT_TITLE_MAPS)");
            }
            aside
        }
        aside => aside,
    }
}

#[cfg(test)]
thread_local! {
    static ASIDE_IN_TEST: Cell<Option<u8>> = const { Cell::new(None) };
}

/// Whether the title's scattered maps of `pages` (addresses) are done beside
/// it: all of them whole pages of reservations of its own.
pub(super) fn takes_scatter(pages: impl IntoIterator<Item = usize>) -> bool {
    aside() > 0 && pages.into_iter().all(|at| at % PAGE == 0 && reservation(at).is_some())
}

/// A view that leaves ([`Leaving`]).
struct Left {
    /// A thread unmaps it now.
    begun: bool,
    /// Windows refused to unmap it ([`Unmapped::Stays`]): the old view is
    /// there, and nothing can touch it. Tried again by whoever maps there.
    stays: bool,
    /// When it was left, and the page it shows (its section and its place
    /// there), for the line.
    since: std::time::Instant,
    shows: (usize, usize),
}

/// Views the title has unmapped that are still to be unmapped, by us: nothing
/// notes them any more. A leaf lock: nothing is asked with it held.
struct Leaving {
    /// By address.
    views: std::collections::HashMap<usize, Left, Fixed>,
    /// What is done: a page's own placeholder, to be noted as one
    /// ([`Physical::holes`]) by who holds [`super::PHYSICAL`] next.
    holes: Vec<usize>,
}

static LEAVING: Mutex<Leaving> = Mutex::new(Leaving { views: std::collections::HashMap::with_hasher(Fixed), holes: Vec::new() });
/// Something of [`LEAVING`] is done.
static LEFT: Condvar = Condvar::new();
/// How many are in [`LEAVING`] (the way out of those that find none).
static LEAVES: AtomicUsize = AtomicUsize::new(0);

/// A hasher that needs no keys made at run time (addresses of 64 KiB pages).
#[derive(Clone, Copy, Default)]
struct Fixed;

struct FixedHasher(u64);

impl std::hash::BuildHasher for Fixed {
    type Hasher = FixedHasher;
    fn build_hasher(&self) -> FixedHasher {
        FixedHasher(0)
    }
}

impl std::hash::Hasher for FixedHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
    }
    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}

fn leaving() -> std::sync::MutexGuard<'static, Leaving> {
    LEAVING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Unmaps the leaving view at `at` if nobody has: whether this thread did.
/// Under no lock: who reads title memory in place does not take the page for
/// there ([`victory_gpu::title_memory_leaving`]), and who did when it was left
/// was waited for by the call that left it. (For a few commits of 2026-11-28
/// the threads beside the title took the change of mapping for each view
/// instead: one unmapping at a time, with the readers in place and the title's
/// calls waiting for it.)
///
/// If Windows will not unmap it ([`Unmapped::Stays`]) it stays noted as a view
/// that leaves, so nobody takes the page for there, and untouchable, so nobody
/// reads the old page there; who waited for it goes on without it (no wait
/// begins for such a one), and who maps there tries again ([`map_now`]).
fn leave_now(at: usize) -> Left3 {
    match leaving().views.get_mut(&at) {
        Some(left) if !left.begun => left.begun = true,
        _ => return Left3::Others,
    }
    // (Should what follows panic, the view is there to be unmapped again and
    // who waits for it wakes: nobody would otherwise.)
    let begun = Begun(at);
    #[cfg(test)]
    PAUSE_LEAVING.pass(at);
    #[cfg(test)]
    panic_at(at);
    let unmapped = unmap_for_good(at);
    std::mem::forget(begun);
    let mut l = leaving();
    if unmapped == Unmapped::Stays {
        if let Some(left) = l.views.get_mut(&at) {
            left.begun = false;
            left.stays = true;
        }
        drop(l);
        LEFT.notify_all();
        return Left3::Stays;
    }
    // (The page is not there any more: its bit goes before its note.)
    victory_gpu::title_memory_leaving(at, false);
    l.views.remove(&at);
    if unmapped == Unmapped::Own {
        l.holes.push(at);
    }
    LEAVES.fetch_sub(1, Ordering::Release);
    drop(l);
    LEFT.notify_all();
    Left3::Done
}

/// A view this thread has begun to unmap, until it is done ([`leave_now`]).
struct Begun(usize);

impl Drop for Begun {
    fn drop(&mut self) {
        if let Some(left) = leaving().views.get_mut(&self.0) {
            left.begun = false;
        }
        LEFT.notify_all();
    }
}

/// What [`leave_now`] did: unmapped the view, found none that was its to
/// unmap, or could not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Left3 {
    Done,
    Others,
    Stays,
}

/// [`leave_now`] by a thread beside the title.
fn leave_beside(at: usize) {
    #[cfg(test)]
    PAUSE_BESIDE.pass(at);
    let began = std::time::Instant::now();
    if leave_now(at) == Left3::Done {
        count(24, began.elapsed().as_micros() as u64);
        count(25, 1);
    }
}

/// The views still to be unmapped at the addresses `wanted` maps a page at,
/// before the call that maps them takes a lock: the threads beside the title
/// are asked for them ahead of everything else, this thread does its share,
/// and those being unmapped are waited for. What comes to leave after this is
/// the locked call's ([`settle`]).
fn settle_ahead(wanted: &[(usize, Option<Slice>)]) {
    if LEAVES.load(Ordering::Acquire) == 0 {
        return;
    }
    let asked: Vec<usize> = {
        let l = leaving();
        let mut asked = Vec::new();
        for (at, want) in wanted {
            if let (Some(want), Some(left)) = (want, l.views.get(at)) {
                count(18, 1);
                count(19, u64::from(left.shows == shows_page(want)));
                count(20, left.since.elapsed().as_micros() as u64);
                asked.push(*at);
            }
        }
        asked
    };
    if asked.is_empty() {
        return;
    }
    if asked.len() > 1 {
        let mut queue = BESIDE.0.lock().unwrap_or_else(|e| e.into_inner());
        for &at in &asked[1..] {
            queue.unmap.push_front(at);
        }
        drop(queue);
        BESIDE.1.notify_all();
    }
    for &at in &asked {
        if leave_now(at) == Left3::Done {
            count(16, 1);
        }
    }
    let mut l = leaving();
    while asked.iter().any(|at| l.views.get(at).is_some_and(|left| left.begun)) {
        l = LEFT.wait(l).unwrap_or_else(|e| e.into_inner());
    }
}

/// The page `slice` is, to compare.
fn shows_page(slice: &Slice) -> (usize, usize) {
    (std::sync::Arc::as_ptr(&slice.section) as usize, slice.index)
}

/// No view leaves `[base, base + len)` any more: those still to be unmapped
/// there are, by this thread or by the one that does it now. And every
/// placeholder left so, anywhere, is noted. With [`super::PHYSICAL`] held.
fn settle(physical: &mut Physical, base: usize, len: usize) {
    if LEAVES.load(Ordering::Acquire) != 0 && len != 0 {
        let (first, end) = (base - base % PAGE, base.saturating_add(len));
        // (By the address for a few pages, by what leaves for many; not those
        // Windows would not unmap just now.)
        let mut stay: Vec<usize> = Vec::new();
        loop {
            let mut l = leaving();
            let there = if end - first <= 64 * PAGE {
                (first..end).step_by(PAGE).find(|at| l.views.contains_key(at) && !stay.contains(at))
            } else {
                l.views.keys().copied().find(|at| (first..end).contains(at) && !stay.contains(at))
            };
            let Some(at) = there else { break };
            if l.views.get(&at).is_some_and(|left| left.begun) {
                l = LEFT.wait(l).unwrap_or_else(|e| e.into_inner());
                drop(l);
                continue;
            }
            drop(l);
            match leave_now(at) {
                Left3::Done => count(16, 1),
                Left3::Stays => stay.push(at),
                Left3::Others => {}
            }
        }
    }
    let holes = std::mem::take(&mut leaving().holes);
    for at in holes {
        physical.holes.insert(at, PAGE);
    }
}

/// Tests that ask the system what is at an address: until nothing is left to
/// be unmapped beside the title. (Not for ever: a test that fails with a view
/// left is not to hang the others.)
#[cfg(test)]
pub(super) fn settled() {
    let began = std::time::Instant::now();
    while LEAVES.load(Ordering::Acquire) != 0 {
        assert!(began.elapsed().as_secs() < 30, "views are left that nothing unmaps");
        std::thread::yield_now();
    }
}

/// What the threads beside the title are to do, by address. The unmappings
/// first: the title waits for one if it maps there again, for a mapping only
/// if it touches the page ([`fault`]).
struct Work {
    unmap: VecDeque<usize>,
    map: VecDeque<usize>,
}

static BESIDE: (Mutex<Work>, Condvar) = (Mutex::new(Work { unmap: VecDeque::new(), map: VecDeque::new() }), Condvar::new());

/// How many threads unmap and map beside the title. More are no faster: an
/// unmapping takes the longer the more threads unmap at once (`leave_bench`).
const BESIDE_THREADS: usize = 2;

fn beside(unmap: &[usize], map: &[usize]) {
    if unmap.is_empty() && map.is_empty() {
        return;
    }
    static THREADS: std::sync::Once = std::sync::Once::new();
    THREADS.call_once(|| {
        for n in 0..BESIDE_THREADS {
            let _ = std::thread::Builder::new().name(format!("victory-maps-{n}")).spawn(|| {
                loop {
                    let (at, goes) = {
                        let mut queue = BESIDE.0.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(at) = queue.unmap.pop_front() {
                                break (at, true);
                            }
                            if let Some(at) = queue.map.pop_front() {
                                break (at, false);
                            }
                            queue = BESIDE.1.wait(queue).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let done = std::panic::catch_unwind(|| {
                        if goes {
                            leave_beside(at);
                        // (Touched meanwhile, or changed again: nothing.)
                        } else if table().get(&at).is_some_and(|e| !e.mapped && !e.busy) && map_now(at) {
                            count(17, 1);
                        }
                    });
                    // (The marks are undone ([`Begun`], [`Mapping`]): who maps
                    // or touches there does it itself.)
                    if done.is_err() {
                        tracing::error!(at = format_args!("{at:#x}"), goes, "a thread that maps and unmaps beside the title panicked: it goes on with the next");
                    }
                }
            });
        }
    });
    let mut queue = BESIDE.0.lock().unwrap_or_else(|e| e.into_inner());
    queue.unmap.extend(unmap);
    queue.map.extend(map);
    MOST_BESIDE[0].fetch_max(queue.unmap.len() as u64, Ordering::Relaxed);
    MOST_BESIDE[1].fetch_max(queue.map.len() as u64, Ordering::Relaxed);
    drop(queue);
    BESIDE.1.notify_all();
}

/// The most there was to do beside the title since the line: unmappings,
/// mappings.
static MOST_BESIDE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's scattered maps since the line: calls, pages, nanoseconds in
/// them, the longest call (whichever way they are done).
pub(super) static SCATTERED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The title's scattered maps of `wanted` (address, page number or 0), their
/// system calls beside it ([`takes_scatter`]); false if a page is not the
/// title's.
pub(super) fn scatter_aside(wanted: &[(usize, usize)]) -> bool {
    let (ok, slices) = slices_of(wanted);
    for &(at, _) in wanted {
        victory_gpu::title_memory_streamed(at, PAGE);
    }
    let _costed = super::Costed::begin(Some(wanted.len()));
    let began = std::time::Instant::now();
    settle_ahead(&slices);
    waited(2, began);
    let _busy = super::Busy::begin();
    let began = std::time::Instant::now();
    let mut physical = super::physical();
    waited(0, began);
    let began = std::time::Instant::now();
    let changing = victory_gpu::title_memory_remapping();
    waited(1, began);
    let (unmap, map) = apply_aside(&mut physical, slices);
    drop(changing);
    drop(physical);
    beside(&unmap, &map);
    ok
}

/// [`apply`] with no system call: what is to be made beside the title is
/// returned (unmappings, mappings). With [`super::PHYSICAL`] and the GPU
/// side's change of mapping held.
fn apply_aside(physical: &mut Physical, wanted: Vec<(usize, Option<Slice>)>) -> (Vec<usize>, Vec<usize>) {
    hooks();
    let mut last: BTreeMap<usize, Option<Slice>> = BTreeMap::new();
    for (at, slice) in wanted {
        last.insert(at, slice);
    }
    settle(physical, 0, 0);
    // The views of before: a page's own goes as the table's do; a larger one
    // is cut here (it has to be mapped again around the page).
    let mut gone: Vec<(usize, Slice)> = Vec::new();
    for &at in last.keys() {
        let there = physical.views.range(..=at).next_back().filter(|(base, v)| at < **base + v.0).map(|(base, v)| (*base, v.0));
        match there {
            Some((base, PAGE)) if base == at => {
                if let Some((_, slice)) = physical.views.remove(&at) {
                    gone.push((at, slice));
                }
                physical.holes.remove(&at);
            }
            Some(_) => {
                super::unmap(physical, at, PAGE);
                count(7, 1);
            }
            None => {}
        }
    }
    for (at, slice) in &gone {
        count(7, 1);
        leaves(*at, slice);
    }
    let mut changed: Vec<(usize, Option<Slice>, Option<Slice>)> = Vec::with_capacity(last.len());
    {
        let mut table = free_of(last.keys().copied());
        CHANGING.set(true);
        for (&at, want) in &last {
            let before = table.get(&at);
            if let (Some(e), Some(s)) = (before, want)
                && std::sync::Arc::ptr_eq(&e.slice.section, &s.section)
                && e.slice.index == s.index
            {
                count(1, 1);
                continue;
            }
            let was_view = gone.iter().position(|g| g.0 == at);
            let mut own = physical.holes.remove(&at) == Some(PAGE);
            if let Some(e) = before {
                own |= e.own;
                if e.mapped {
                    victory_gpu::title_memory_soft(at, PAGE, false);
                    leaves(at, &e.slice);
                    count(6, 1);
                    own = false;
                }
            }
            let old = match want {
                Some(slice) => {
                    table.insert(at, Entry { slice: slice.clone(), mapped: false, own, busy: false }).map(|e| e.slice)
                }
                None => {
                    if own {
                        physical.holes.insert(at, PAGE);
                    }
                    table.remove(&at).map(|e| e.slice)
                }
            };
            let old = old.or_else(|| was_view.map(|i| gone[i].1.clone()));
            if old.is_none() && want.is_none() {
                continue;
            }
            victory_gpu::title_memory_soft(at, PAGE, want.is_some());
            changed.push((at, old, want.clone()));
        }
        if !table.is_empty() {
            ANY.store(true, Ordering::Release);
        }
        CHANGING.set(false);
    }
    // A page that shows another now and whose old view is still to be unmapped
    // (by this call or an earlier one): the view first (no table lock held, and nobody maps the page meanwhile but
    // who finds it settled: the entry is not told of yet, and a fault there
    // meets the old view, not a fault).
    for (at, _, want) in &changed {
        if want.is_some() && leaving().views.contains_key(at) {
            count(26, 1);
            settle(physical, *at, PAGE);
            if let Some(e) = table_mut().get_mut(at) {
                e.own = physical.holes.remove(at) == Some(PAGE);
            }
        }
    }
    let unmap = leaving_now();
    let mut map: Vec<usize> = Vec::new();
    if aside() == 1 {
        map.extend(changed.iter().filter(|c| c.2.is_some()).map(|c| c.0));
    }
    count(0, changed.len() as u64);
    count(14, changed.iter().filter(|c| c.2.is_some()).count() as u64);
    // The notes, as for a mapping (`super::prepare`, `super::tell`); runs of
    // addresses told at once, as their guards' lock is waited for each time.
    {
        let mut shown = super::shown_mut();
        for (at, old, new) in &changed {
            if let Some(old) = old {
                shown.forget(*at, PAGE, old);
            }
            if let Some(new) = new {
                shown.note(*at, PAGE, new);
            }
        }
    }
    for (at, n) in runs(changed.iter().map(|c| c.0)) {
        victory_gpu::title_memory_unmapping(at, n * PAGE);
    }
    for (at, n) in runs(changed.iter().filter(|c| c.2.is_some()).map(|c| c.0)) {
        victory_gpu::title_memory_remapped(at, n * PAGE);
    }
    let shown = runs(changed.iter().filter(|c| c.2.is_some()).map(|c| c.0));
    for (at, _, new) in changed {
        if let Some(new) = new {
            victory_gpu::title_memory_view(at, PAGE, new.section.handle as usize, (new.index * PAGE) as u64);
        }
    }
    for (at, n) in shown {
        told(at, n);
    }
    (unmap, map)
}

/// The runs of pages side by side of `pages`, in order.
fn runs(pages: impl Iterator<Item = usize>) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for at in pages {
        match out.last_mut() {
            Some((start, n)) if *start + *n * PAGE == at => *n += 1,
            _ => out.push((at, 1)),
        }
    }
    out
}

thread_local! {
    /// What this call of [`apply_aside`] leaves to be unmapped.
    static LEAVES_NOW: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The view at `at`, which shows `slice`, is to be unmapped beside the title.
/// With the GPU side's change of mapping held (no reader in place reads there).
fn leaves(at: usize, slice: &Slice) {
    victory_gpu::title_memory_leaving(at, true);
    leaving().views.insert(at, Left { begun: false, stays: false, since: std::time::Instant::now(), shows: shows_page(slice) });
    LEAVES.fetch_add(1, Ordering::Release);
    LEAVES_NOW.with_borrow_mut(|l| l.push(at));
    count(15, 1);
}

/// Of what this call left to be unmapped, what still is.
fn leaving_now() -> Vec<usize> {
    let mine = LEAVES_NOW.with_borrow_mut(std::mem::take);
    let l = leaving();
    mine.into_iter().filter(|at| l.views.contains_key(at)).collect()
}

/// A wait for another thread, with locks held that others wait for: named once
/// it takes 100 ms, so that a hang says what it is.
struct Slow {
    since: std::time::Instant,
    said: bool,
    what: &'static str,
}

/// Waits that took that long, for the tests.
static SLOW: AtomicU64 = AtomicU64::new(0);

impl Slow {
    fn new(what: &'static str) -> Slow {
        Slow { since: std::time::Instant::now(), said: false, what }
    }

    /// Gives the other thread a turn.
    fn turn(&mut self, at: usize) {
        if !self.said && self.since.elapsed().as_millis() >= 100 {
            self.said = true;
            let n = SLOW.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::warn!(
                n,
                at = format_args!("{at:#x}"),
                mapping = MAPPING_NOW.load(Ordering::SeqCst),
                "{}: has waited for 100 ms for a thread that maps a page, the page lock and the change of mapping held maybe; it goes on waiting",
                self.what
            );
        }
        std::thread::yield_now();
    }
}

/// The table, for a change of the pages `at`: none of them being mapped by
/// another thread ([`Entry::busy`]).
fn free_of(at: impl Iterator<Item = usize> + Clone) -> TableMut {
    let mut slow = Slow::new("a change of the table");
    loop {
        let table = table_mut();
        let Some(busy) = at.clone().find(|at| table.get(at).is_some_and(|e| e.busy)) else {
            return table;
        };
        drop(table);
        slow.turn(busy);
    }
}

/// The title's reservations that can take physical pages (placeholders):
/// base and bytes; and those page-mapping copies took pages from (its page
/// pool; level 2).
static RESERVED: Mutex<BTreeMap<usize, (usize, bool)>> = Mutex::new(BTreeMap::new());

/// `XMemVirtualAlloc` made the placeholder reservation `[at, at + len)`.
pub(super) fn reserved(at: usize, len: usize) {
    RESERVED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(at, (len, false));
}

/// The reservation holding `at`: base, bytes, a pool.
fn reservation(at: usize) -> Option<(usize, usize, bool)> {
    let reserved = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    reserved
        .range(..=at)
        .next_back()
        .filter(|(base, r)| at < *base + r.0)
        .map(|(&base, &(len, pool))| (base, len, pool))
}

/// Copies take pages from `at`: its reservation is a page pool.
fn pool_seen(at: usize) {
    let mut reserved = RESERVED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((base, r)) = reserved.range_mut(..=at).next_back()
        && at < *base + r.0
        && !r.1
    {
        r.1 = true;
        tracing::info!(
            at = format_args!("{base:#x}"),
            mb = r.0 >> 20,
            "the title's page pool (copies take their pages from it)"
        );
    }
}

/// Whether the title's maps of `pages` (addresses) go into the table: level
/// 2, and all of them in a page pool.
pub(super) fn takes_title_maps(pages: impl IntoIterator<Item = usize>) -> bool {
    level() >= 2
        && pages
            .into_iter()
            .all(|at| at % PAGE == 0 && reservation(at).is_some_and(|r| r.2))
}

/// What the table shows at `at` (page-aligned or not).
pub(super) fn slice_at(at: usize) -> Option<Slice> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    table().get(&(at - at % PAGE)).map(|e| e.slice.clone())
}

/// Whether the table shows a page of `[base, base + len)`.
fn shows(base: usize, len: usize) -> bool {
    ANY.load(Ordering::Acquire)
        && len > 0
        && table()
            .range(base - base % PAGE..base.saturating_add(len))
            .next()
            .is_some()
}

/// What is shown at `at` now: the table's page, or a view's.
fn shown(physical: &Physical, at: usize) -> Option<Slice> {
    slice_at(at).or_else(|| physical.slice_at(at))
}

fn hooks() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        victory_gpu::use_soft_pages(victory_gpu::SoftHooks { read_write, fault });
        victory_gpu::use_soft_pages_batch(read_write_run);
    });
}

/// The page-mapping copies `ranges` (destination, source or 0, bytes) in
/// the table, in order, in the call; `None` if a range is not on whole
/// pages (done as before then).
pub(super) fn copies(ranges: &[(u64, u64, u64)]) -> Option<bool> {
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize)
                .step_by(PAGE)
                .map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages
        .iter()
        .any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0))
    {
        return None;
    }
    for &(to, _, len) in ranges {
        victory_gpu::title_memory_streamed(to as usize, len as usize);
    }
    if let Some(&(_, Some(from))) = pages.iter().find(|p| p.1.is_some()) {
        pool_seen(from);
    }
    count(2, 1);
    let _costed = super::Costed::begin(None);
    let _busy = super::Busy::begin();
    let mut physical = super::physical();
    let changing = victory_gpu::title_memory_remapping();
    let mut ok = true;
    // Each page's source as the copies before it in the call left it.
    let mut now: std::collections::HashMap<usize, Option<Slice>> = std::collections::HashMap::new();
    let mut wanted: Vec<(usize, Option<Slice>)> = Vec::with_capacity(pages.len());
    for (to, from) in pages {
        let slice = from.map(|from| {
            now.get(&from)
                .cloned()
                .unwrap_or_else(|| shown(&physical, from))
        });
        ok &= !matches!(slice, Some(None));
        let slice = slice.flatten();
        now.insert(to, slice.clone());
        wanted.push((to, slice));
    }
    apply(&mut physical, wanted);
    drop(changing);
    drop(physical);
    super::title_waits_line();
    Some(ok)
}

/// What each of `wanted` (address, page number or 0) is to show, and whether
/// every page is the title's.
fn slices_of(wanted: &[(usize, usize)]) -> (bool, Vec<(usize, Option<Slice>)>) {
    let mut ok = true;
    let table = super::page_table();
    let slices = wanted
        .iter()
        .map(|&(at, page)| {
            let slice = (page != 0).then(|| table.pages.get(&page).cloned()).flatten();
            if page != 0 && slice.is_none() {
                tracing::warn!(page, "a map of the title's: unknown page");
                ok = false;
            }
            (at, slice)
        })
        .collect();
    (ok, slices)
}

/// The title's maps of `wanted` (address, page number or 0) in the table
/// (level 2, [`takes_title_maps`]); false if a page is not the title's.
pub(super) fn title_maps(wanted: &[(usize, usize)]) -> bool {
    count(3, 1);
    let (ok, slices) = slices_of(wanted);
    for &(at, _) in wanted {
        victory_gpu::title_memory_streamed(at, PAGE);
    }
    let _costed = super::Costed::begin(Some(wanted.len()));
    let _busy = super::Busy::begin();
    let mut physical = super::physical();
    let changing = victory_gpu::title_memory_remapping();
    apply(&mut physical, slices);
    drop(changing);
    drop(physical);
    ok
}

/// Puts `wanted` (page address, what it is to show) into the table, in
/// order (the last of an address counts). With [`super::PHYSICAL`] and the
/// GPU side's change of mapping held.
fn apply(physical: &mut Physical, wanted: Vec<(usize, Option<Slice>)>) {
    hooks();
    // The last asked of each page, in the order first asked.
    let mut last: BTreeMap<usize, Option<Slice>> = BTreeMap::new();
    let mut order: Vec<usize> = Vec::with_capacity(wanted.len());
    for (at, slice) in wanted {
        if last.insert(at, slice).is_none() {
            order.push(at);
        }
    }
    for &at in &order {
        settle(physical, at, PAGE);
    }
    // Views of before there go (one cut at a time: a view of many pages is
    // mapped again around them, as the title's own unmapping does).
    for &at in &order {
        let viewed = physical
            .views
            .range(..=at)
            .next_back()
            .is_some_and(|(base, (size, _))| at < base + size);
        if viewed {
            super::unmap(physical, at, PAGE);
            count(7, 1);
        }
    }
    let same = |e: &Entry, s: &Slice| {
        std::sync::Arc::ptr_eq(&e.slice.section, &s.section) && e.slice.index == s.index
    };
    // What changes, with what was shown before (for the notes).
    let mut changed: Vec<(usize, Option<Slice>, Option<Slice>)> = Vec::with_capacity(order.len());
    {
        let mut table = free_of(order.iter().copied());
        CHANGING.set(true);
        for &at in &order {
            let want = last.remove(&at).flatten();
            let before = table.get(&at);
            if let (Some(e), Some(s)) = (before, &want)
                && same(e, s)
            {
                count(1, 1);
                continue;
            }
            // Nothing there before, nothing after (a view of before, if any,
            // went above).
            if before.is_none() && want.is_none() {
                continue;
            }
            // A page mapped by a fault: unmapped first, its placeholder its own.
            let mut own = physical.holes.remove(&at) == Some(PAGE);
            if let Some(e) = before {
                own |= e.own;
                if e.mapped {
                    victory_gpu::title_memory_soft(at, PAGE, false);
                    own = unmap_or_leave(at, &e.slice);
                    count(6, 1);
                }
            }
            let old = match &want {
                Some(slice) => table
                    .insert(
                        at,
                        Entry {
                            slice: slice.clone(),
                            mapped: false,
                            own,
                            busy: false,
                        },
                    )
                    .map(|e| e.slice),
                None => {
                    if own {
                        physical.holes.insert(at, PAGE);
                    }
                    table.remove(&at).map(|e| e.slice)
                }
            };
            // (Only atomic bits on the GPU side: nothing it locks.)
            victory_gpu::title_memory_soft(at, PAGE, want.is_some());
            changed.push((at, old, want));
        }
        if !table.is_empty() {
            ANY.store(true, Ordering::Release);
        }
        CHANGING.set(false);
    }
    count(0, changed.len() as u64);
    // The notes, as for a mapping (`super::prepare`, `super::tell`).
    let shown: Vec<(usize, usize)> = runs({
        let mut at: Vec<usize> = changed.iter().filter(|c| c.2.is_some()).map(|c| c.0).collect();
        at.sort_unstable();
        at.into_iter()
    });
    for (at, old, new) in changed {
        {
            let mut shown = super::shown_mut();
            if let Some(old) = &old {
                shown.forget(at, PAGE, old);
            }
            if let Some(new) = &new {
                shown.note(at, PAGE, new);
            }
        }
        victory_gpu::title_memory_unmapping(at, PAGE);
        if let Some(new) = &new {
            victory_gpu::title_memory_remapped(at, PAGE);
            victory_gpu::title_memory_view(
                at,
                PAGE,
                new.section.handle as usize,
                (new.index * PAGE) as u64,
            );
        }
    }
    for (at, n) in shown {
        told(at, n);
    }
}

/// What became of a view that was to be unmapped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unmapped {
    /// Its placeholder is the page's own now.
    Own,
    /// There is no view at the address (any more).
    Gone,
    /// Windows would not: the view is there, and no access to it is allowed.
    Stays,
}

/// Unmaps the view at `at`, trying a few times; if it cannot be, it is made
/// untouchable and that is said: the title would find the old page there
/// otherwise, and go on with its bytes.
fn unmap_for_good(at: usize) -> Unmapped {
    use windows_sys::Win32::System::Memory::{
        MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualProtect, VirtualQuery,
    };
    let mut error = std::io::Error::from_raw_os_error(0);
    for k in 0..3 {
        if k > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        if unmap_view(at) {
            return Unmapped::Own;
        }
        error = std::io::Error::last_os_error();
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n != 0 && info.Type != MEM_MAPPED {
            return Unmapped::Gone;
        }
    }
    let mut old = 0;
    // SAFETY: a view of ours that nothing is to read or write any more.
    let barred = unsafe { VirtualProtect(at as *const _, PAGE, PAGE_NOACCESS, &mut old) } != 0;
    static SAID: AtomicU64 = AtomicU64::new(0);
    let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 32 || n.is_power_of_two() {
        tracing::warn!(
            n,
            at = format_args!("{at:#x}"),
            %error,
            barred,
            "a view the title unmapped could not be unmapped: tried again by who maps there; until then an access there faults"
        );
    }
    Unmapped::Stays
}

/// [`unmap_for_good`], under the locks of a call of the title's, of the view at
/// `at` (of `slice`): whether the placeholder is the page's own now. One that
/// cannot be unmapped is noted as a view that leaves.
fn unmap_or_leave(at: usize, slice: &Slice) -> bool {
    let unmapped = unmap_for_good(at);
    if unmapped == Unmapped::Stays {
        victory_gpu::title_memory_leaving(at, true);
        let left = Left { begun: false, stays: true, since: std::time::Instant::now(), shows: shows_page(slice) };
        if leaving().views.insert(at, left).is_none() {
            LEAVES.fetch_add(1, Ordering::Release);
        }
    }
    unmapped == Unmapped::Own
}

/// Unmaps the view a fault mapped at `at`, leaving its placeholder: whether
/// that is the page's own now.
fn unmap_view(at: usize) -> bool {
    #[cfg(test)]
    if let Some(left) = REFUSED.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&at)
        && *left > 0
    {
        *left -= 1;
        return false;
    }
    use windows_sys::Win32::System::Memory::{
        MEM_PRESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a view a fault mapped; it becomes a placeholder again.
    super::counted(super::Call::Unmap, || unsafe {
        UnmapViewOfFile2(
            GetCurrentProcess(),
            MEMORY_MAPPED_VIEW_ADDRESS {
                Value: at as *mut _,
            },
            MEM_PRESERVE_PLACEHOLDER,
        )
    }) != 0
}

/// Before `[base, base + len)` is mapped, unmapped or freed some other way
/// (the title's own maps, the copies done as before): the table no longer
/// shows its pages, and pages a fault mapped are unmapped. With
/// [`super::PHYSICAL`] (and the change of mapping, unless freed) held.
pub(super) fn take(physical: &mut Physical, base: usize, len: usize) {
    settle(physical, base, len);
    if !shows(base, len) {
        return;
    }
    let first = base - base % PAGE;
    let taken: Vec<(usize, Entry)> = {
        let mut slow = Slow::new("pages taken out of the table");
        let mut table = loop {
            let table = table_mut();
            let Some(busy) = table.range(first..base + len).find(|(_, e)| e.busy).map(|(&at, _)| at) else {
                break table;
            };
            drop(table);
            slow.turn(busy);
        };
        CHANGING.set(true);
        let at: Vec<usize> = table.range(first..base + len).map(|(&at, _)| at).collect();
        let taken = at
            .into_iter()
            .filter_map(|at| {
                table.remove(&at).map(|mut e| {
                    if e.mapped {
                        victory_gpu::title_memory_soft(at, PAGE, false);
                        e.own = unmap_or_leave(at, &e.slice);
                        count(6, 1);
                    }
                    victory_gpu::title_memory_soft(at, PAGE, false);
                    (at, e)
                })
            })
            .collect();
        CHANGING.set(false);
        taken
    };
    count(8, taken.len() as u64);
    for (at, e) in taken {
        if e.own {
            physical.holes.insert(at, PAGE);
        }
        super::shown_mut().forget(at, PAGE, &e.slice);
        victory_gpu::title_memory_unmapping(at, PAGE);
    }
}

/// `[base, base + len)` is freed (`len` 0: the whole reservation at
/// `base`): the table forgets it, unmapping what faults mapped.
pub(super) fn freed(base: usize, len: usize) {
    let len = if len == 0 {
        match reservation(base) {
            Some((at, bytes, _)) if at == base => {
                RESERVED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&base);
                bytes
            }
            _ => return,
        }
    } else {
        len
    };
    if !shows(base, len) && LEAVES.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut physical = super::physical();
    let _changing = victory_gpu::title_memory_remapping();
    take(&mut physical, base, len);
}

/// The kernel is about to write title memory `[at, at + len)` (a file read):
/// it does not fault, so the pages of it the table shows are mapped first.
pub(crate) fn before_kernel_write(at: usize, len: usize) {
    before_kernel(at, len, 9);
}

/// The kernel is about to read title memory `[at, at + len)` (a file written, a
/// datagram sent): as [`before_kernel_write`]. Only a page the title's
/// processor touched, or the kernel wrote, is mapped by itself: with
/// `VICTORY_SOFT_TITLE_MAPS=2` any other is not, and the call would fail
/// (`ERROR_NOACCESS`) where the console's reads the page.
pub(super) fn before_kernel_read(at: usize, len: usize) {
    before_kernel(at, len, 31);
}

fn before_kernel(at: usize, len: usize, counted: usize) {
    if !shows(at, len) {
        return;
    }
    let pages: Vec<usize> = table()
        .range(at - at % PAGE..at.saturating_add(len))
        .filter(|e| !e.1.mapped)
        .map(|e| *e.0)
        .collect();
    for page in pages {
        if map_now(page) {
            count(counted, 1);
        }
    }
}

/// Whether the table shows a page of `[at, at + len)`, mapped or not.
pub(super) fn streams(at: usize, len: usize) -> bool {
    shows(at, len)
}

/// Whether what DirectStorage writes to an address goes straight into the
/// pages the table shows there (`VICTORY_SOFT_WRITE_PAGES=1`, off), as with a
/// page list, instead of having each page mapped first
/// ([`before_kernel_write`]). In play-20261128-205700 that mapped 300 to 3,000
/// pages a second, each a system call or two and an unmapping later; nobody
/// had touched them and, as far as the faults say, hardly anybody did after.
fn writes_pages() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SOFT_WRITE_PAGES").is_some_and(|v| v != "0"))
}

/// The pages behind a destination ([`behind`]), held.
pub(crate) struct Behind {
    at: usize,
    slices: Vec<Slice>,
    within: usize,
    len: usize,
}

/// The pages the table shows at `[at, at + len)`, if it shows all of them and
/// none is mapped (nor being mapped) at its address.
pub(super) fn behind(at: usize, len: usize) -> Option<Behind> {
    if len == 0 || !writes_pages() {
        return None;
    }
    behind_now(at, len)
}

fn behind_now(at: usize, len: usize) -> Option<Behind> {
    let first = at - at % PAGE;
    let end = at.checked_add(len)?;
    let table = table();
    let mut slices = Vec::with_capacity((end - first).div_ceil(PAGE));
    for page in (first..end).step_by(PAGE) {
        slices.push(table.get(&page).filter(|e| !e.mapped && !e.busy)?.slice.clone());
    }
    Some(Behind { at, slices, within: at - first, len })
}

impl Behind {
    /// Whether the address shows the same pages still (mapped there by now or
    /// not): what was written is where the title looks for it. (By its protocol
    /// it leaves a destination alone until the request is done; said aloud and
    /// written again at the address if not, as for a page list that changes.)
    pub(crate) fn still(&self) -> bool {
        let first = self.at - self.within;
        let table = table();
        let same = self
            .slices
            .iter()
            .enumerate()
            .all(|(k, slice)| table.get(&(first + k * PAGE)).is_some_and(|e| shows_page(&e.slice) == shows_page(slice)));
        drop(table);
        if !same {
            static SAID: AtomicU64 = AtomicU64::new(0);
            let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 16 || n.is_power_of_two() {
                tracing::warn!(
                    n,
                    at = format_args!("{:#x}", self.at),
                    len = self.len,
                    "dstorage: what an address shows changed while the pages behind it were written; written at the address too"
                );
            }
        }
        same
    }

    /// Runs `fill` on the bytes, in place if the pages are consecutive ones,
    /// else on a buffer that is copied into them; tells who looks at the
    /// addresses that show them. `None`: the host failed (nothing was told).
    pub(crate) fn write<E>(&self, fill: impl FnOnce(&mut [u8]) -> Result<usize, E>) -> Option<Result<(), E>> {
        let runs = super::runs_of(self.slices.iter());
        let slices: Vec<Option<Slice>> = self.slices.iter().cloned().map(Some).collect();
        let _coming = coming(&slices, self.within, self.len);
        let filled = match super::window_of(&runs, self.within, self.len) {
            Some(mut window) => fill(window.bytes()).map(drop),
            None => {
                let mut data = vec![0; self.len];
                match fill(&mut data) {
                    Ok(n) => {
                        if !super::write_runs(&runs, self.within, &data[..n]) {
                            return None;
                        }
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            }
        };
        super::tell_written(super::shown_of(&slices, self.within, self.len));
        count(27, self.slices.len() as u64);
        Some(filled)
    }
}

/// The addresses `slices` show at (from `within` on, `len` bytes) marked as
/// memory bytes come into ([`victory_gpu::title_memory_coming`]), for as long
/// as what is returned lives; nothing without [`victory_gpu::soft_told`].
fn coming(slices: &[Option<Slice>], within: usize, len: usize) -> Option<victory_gpu::Coming> {
    if !victory_gpu::soft_told() {
        return None;
    }
    let began = std::time::Instant::now();
    let coming = victory_gpu::title_memory_coming(&super::shown_of(slices, within, len));
    count(30, began.elapsed().as_nanos() as u64);
    Some(coming)
}

/// [`coming`], of a page list's bytes.
/// Nothing with the table off: the streaming path of 11:55 told nothing so.
pub(super) fn coming_into(pages: &[usize], offset: usize, len: usize) -> Option<victory_gpu::Coming> {
    if level() == 0 || !victory_gpu::soft_told() {
        return None;
    }
    let began = std::time::Instant::now();
    let coming = victory_gpu::title_memory_coming(&super::shown_at(pages, offset, len));
    count(30, began.elapsed().as_nanos() as u64);
    Some(coming)
}

/// All of `[at, at + n * PAGE)` has been told ([`victory_gpu::soft_told`]).
fn told(at: usize, n: usize) {
    if !victory_gpu::soft_told() {
        return;
    }
    let began = std::time::Instant::now();
    told_mapped(at, n);
    count(29, began.elapsed().as_nanos() as u64);
    let began = std::time::Instant::now();
    victory_gpu::title_memory_soft_shown(at, n * PAGE);
    count(28, began.elapsed().as_nanos() as u64);
}

/// Threads in [`map_now`] that have marked their entry.
static MAPPING_NOW: AtomicUsize = AtomicUsize::new(0);

/// The pages the table shows at `[at, at + n * PAGE)` are mapped nowhere by a
/// thread that has not told of it ([`map_now`]): a view that is there untold,
/// when a page is shown at one more address, is written with nobody knowing
/// that it is seen there too.
fn told_mapped(at: usize, n: usize) {
    let mut slow = Slow::new("the telling of a change of the table");
    while MAPPING_NOW.load(Ordering::SeqCst) != 0 {
        let slices: Vec<Slice> =
            table().range(at..at + n * PAGE).map(|(_, e)| e.slice.clone()).collect();
        let others: Vec<usize> = {
            let shown = super::SHOWN.read().unwrap_or_else(|e| e.into_inner());
            slices.iter().flat_map(|s| shown.at(s)).map(|s| s.0).collect()
        };
        let busy = {
            let table = table();
            others.iter().copied().find(|at| table.get(at).is_some_and(|e| e.busy))
        };
        let Some(busy) = busy else { return };
        slow.turn(busy);
    }
}

/// Maps the page at `page` as the table shows it, unless it is mapped:
/// whether it is now.
fn map_now(page: usize) -> bool {
    // The system calls with no lock held (a cut, a map, a commit: 0.2 ms and
    // more at times, and our GPU side reads through the table 100,000 times a
    // second), the entry marked: who would change it waits ([`free_of`]), and
    // so does who wants it mapped too. Told to the GPU side before the mark
    // goes: told after, a change made in between would be told first, and the
    // page taken for mapped memory after it was unmapped.
    let mut slow = Slow::new("the mapping of a page");
    let (slice, own, mut mapping) = loop {
        let mut table = table_mut();
        let Some(e) = table.get_mut(&page) else {
            return false;
        };
        if e.mapped {
            return true;
        }
        if !e.busy {
            e.busy = true;
            MAPPING_NOW.fetch_add(1, Ordering::SeqCst);
            break (e.slice.clone(), e.own, Mapping { page, done: false });
        }
        drop(table);
        slow.turn(page);
    };
    // A view before it that could not be unmapped: once more.
    if LEAVES.load(Ordering::Acquire) != 0 && leaving().views.get(&page).is_some_and(|left| left.stays) {
        leave_now(page);
    }
    // From the moment the view is there any thread of the title's may write it,
    // with no fault, and the GPU side is told of the view only after: until it
    // is, what was read of the page at its other addresses is not known to be
    // what is there.
    let coming = coming(&[Some(slice.clone())], 0, PAGE);
    // A cut and a map, retried once: another thread may be cutting the same
    // placeholder.
    CHANGING.set(true);
    #[cfg(test)]
    panic_at(page);
    let done = super::show(page, PAGE, &slice, own) || super::show(page, PAGE, &slice, false);
    CHANGING.set(false);
    if done {
        #[cfg(test)]
        PAUSE_MAPPING.pass(page);
        // Ordinary view memory from now on (guarded and asked as such), and
        // writable: the same bytes guarded at other views are looked at
        // again.
        victory_gpu::title_memory_soft_mapped(page, PAGE, slice.section.handle as usize, (slice.index * PAGE) as u64);
    }
    drop(coming);
    mapping.done = done;
    drop(mapping);
    done
}

/// This thread maps the page at `page` ([`map_now`]): the entry's mark, and the
/// count of those that map, until it is done or (a panic) gives up. A mark that
/// stays would have every call of the title's there wait for ever.
struct Mapping {
    page: usize,
    done: bool,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        CHANGING.set(false);
        let mut table = table_mut();
        if let Some(e) = table.get_mut(&self.page) {
            e.busy = false;
            if self.done {
                e.mapped = true;
                e.own = true;
            }
        }
        drop(table);
        MAPPING_NOW.fetch_sub(1, Ordering::SeqCst);
    }
}

thread_local! {
    /// The page this thread touched and had mapped last.
    static LAST_FAULT: Cell<usize> = const { Cell::new(0) };
}

/// By thread, since the line: faults that mapped a page, nanoseconds in them,
/// the longest, those of the page after the one before.
static BY_THREAD: Mutex<BTreeMap<u32, [u64; 4]>> = Mutex::new(BTreeMap::new());

/// How many pages after one a thread touched, the one after the page it touched
/// before, are mapped ahead beside it (`VICTORY_SOFT_AHEAD`, 0; at most 64).
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    #[cfg(test)]
    if let Some(n) = AHEAD_IN_TEST.get() {
        return n;
    }
    *AHEAD.get_or_init(|| std::env::var("VICTORY_SOFT_AHEAD").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0usize).min(64))
}

#[cfg(test)]
thread_local! {
    static AHEAD_IN_TEST: Cell<Option<usize>> = const { Cell::new(None) };
}

/// This thread touched `page` and had it mapped, in `ns`; `after`: the page
/// after the one before.
fn touched(page: usize, ns: u64, after: bool) {
    // SAFETY: a plain query.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    {
        let mut all = BY_THREAD.lock().unwrap_or_else(|e| e.into_inner());
        let n = all.entry(thread).or_default();
        n[0] += 1;
        n[1] += ns;
        n[2] = n[2].max(ns);
        n[3] += u64::from(after);
    }
    let n = ahead();
    if n == 0 || !after {
        return;
    }
    let next: Vec<usize> = {
        let table = table();
        table
            .range(page + PAGE..page + (n + 1) * PAGE)
            .filter(|(_, e)| !e.mapped && !e.busy)
            .map(|(&at, _)| at)
            .collect()
    };
    beside(&[], &next);
}

/// The threads that took most of the faults since the line: their names, how
/// many, milliseconds, the longest, how many of the page after the one before.
fn by_thread(secs: f64) -> String {
    let mut all: Vec<(u32, [u64; 4])> =
        std::mem::take(&mut *BY_THREAD.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
    all.sort_unstable_by_key(|t| std::cmp::Reverse(t.1[1]));
    let threads = all.len();
    let some: Vec<String> = all
        .into_iter()
        .take(6)
        .map(|(id, [n, ns, most, after])| {
            format!(
                "{id} {:?} {:.1} ({:.2} ms, the longest {:.2} ms, {:.0}% the page after the one before)",
                thread_name(id),
                n as f64 / secs,
                ns as f64 / 1e6 / secs,
                most as f64 / 1e6,
                after as f64 * 100.0 / n.max(1) as f64
            )
        })
        .collect();
    if some.is_empty() { "none".to_owned() } else { format!("{} of {threads} threads: {}", some.len(), some.join(", ")) }
}

/// The name the title (or we) gave the thread, if one.
fn thread_name(id: u32) -> String {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::System::Threading::{GetThreadDescription, OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: a handle of our own, closed again; the text Windows gives is
    // zero-terminated and freed as it asks.
    unsafe {
        let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, id);
        if thread.is_null() {
            return String::new();
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut name = String::new();
        if GetThreadDescription(thread, &mut text) >= 0 && !text.is_null() {
            let len = (0..256).take_while(|&i| *text.add(i) != 0).count();
            name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
        }
        CloseHandle(thread);
        name
    }
}

/// A processor access to `at` faulted: maps the page the table shows there,
/// if it does and nothing is mapped there yet. Called first by the GPU
/// side's exception handler.
fn fault(at: usize, write: bool, pc: usize) -> bool {
    if CHANGING.get() || !ANY.load(Ordering::Acquire) {
        return false;
    }
    let page = at - at % PAGE;
    // Mapped already (another thread was first, or a guard of the GPU side
    // made it read-only): not ours.
    if table().get(&page).is_none_or(|e| e.mapped) {
        return false;
    }
    let started = std::time::Instant::now();
    // (A panic goes no further than here, what is above is Windows'; and it is
    // tried once more, the access would end the title.)
    let done = std::panic::catch_unwind(|| map_now(page)).unwrap_or_else(|_| {
        tracing::error!(at = format_args!("{at:#x}"), "mapping a page the title touched panicked: tried again");
        std::panic::catch_unwind(|| map_now(page)).unwrap_or(false)
    });
    if done {
        count(4, 1);
        let ns = started.elapsed().as_nanos() as u64;
        count(5, ns);
        let after = LAST_FAULT.replace(page) + PAGE == page;
        touched(page, ns, after);
        let title = title_offset(pc);
        if title.is_some() {
            count(11, 1);
        }
        // The first ones said, by who touched the page: the title's code
        // (its image) or ours.
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Ordering::Relaxed) < 16 {
            let by = match title {
                Some(offset) => format!("title+{offset:#x}"),
                None => format!("{pc:#x} (not the title's code)"),
            };
            tracing::info!(
                at = format_args!("{at:#x}"),
                write,
                by,
                "a page shown by the table of streamed pages was touched and mapped (VICTORY_SOFT_PAGES)"
            );
        }
    } else {
        count(10, 1);
    }
    done
}

/// `pc`'s offset in the title's main image, if it lies in it.
fn title_offset(pc: usize) -> Option<usize> {
    static IMAGE: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
    let &(base, size) = IMAGE
        .get_or_init(|| {
            let base = crate::runtime::main_image()?;
            // SAFETY: a mapped PE image: its DOS header's offset of the NT
            // headers, and the optional header's `SizeOfImage` (0x50 into them).
            let size = unsafe {
                let nt =
                    base + (base as *const u8).add(0x3c).cast::<u32>().read_unaligned() as usize;
                (nt as *const u8).add(0x50).cast::<u32>().read_unaligned() as usize
            };
            Some((base, size))
        })
        .as_ref()?;
    (base..base + size).contains(&pc).then(|| pc - base)
}

/// Copies between title memory at `title` (inside one page) and host
/// memory at `host` (`write`: into title memory), through the section's own
/// view of the page the table shows there. False if it shows none.
fn read_write(title: usize, host: *mut u8, len: usize, write: bool) -> bool {
    let page = title - title % PAGE;
    let within = title - page;
    if within + len > PAGE {
        return false;
    }
    let slot_idx = soft_cache_index(page);
    let epoch = TABLE_EPOCH.load(Ordering::Acquire);
    let mut cached = None;
    if epoch & 1 == 0 {
        SOFT_CACHE.with(|cell| {
            if let Ok(cache) = cell.try_borrow()
                && let Some(slots) = cache.as_ref()
            {
                let s = &slots[slot_idx];
                if s.epoch == epoch
                    && s.page == page
                    && let Some(section) = s.section.upgrade()
                {
                    cached = Some((section, s.index, s.window_at));
                }
            }
        });
    }
    if let Some((_section, _index, window_at)) = &cached
        && *window_at != 0
    {
        // SAFETY: `_section` keeps the permanent section window alive and
        // `window_at` came from `Section::window(index, 1)` (committed,
        // `within + len <= PAGE`).
        unsafe {
            let at = (*window_at as *mut u8).add(within);
            if write {
                std::ptr::copy_nonoverlapping(host, at, len);
            } else {
                std::ptr::copy_nonoverlapping(at, host, len);
            }
        }
        return true;
    }
    let was_cached = cached.is_some();
    let (slice, cache_epoch) = match cached {
        Some((section, index, _)) => (Slice { section, index }, Some(epoch)),
        None => {
            let table = table();
            let Some(slice) = table.get(&page).map(|e| e.slice.clone()) else {
                return false;
            };
            let e = TABLE_EPOCH.load(Ordering::Acquire);
            drop(table);
            (slice, (e & 1 == 0).then_some(e))
        }
    };
    let committed = super::on_wine()
        || slice.section.committed[slice.index / 64].load(Ordering::Acquire) >> (slice.index % 64)
            & 1
            != 0;
    if !write && !committed {
        if !was_cached
            && let Some(e) = cache_epoch
        {
            soft_cache_put(slot_idx, page, e, &slice, 0);
        }
        // Never written anywhere: zeros.
        count(12, 1);
        // SAFETY: the caller's `len` writable bytes.
        unsafe { host.write_bytes(0, len) };
        return true;
    }
    let copy = |at: *mut u8| {
        // SAFETY: committed bytes of the section's own view (or of a view of
        // ours), `len` of them from `within` on, and the caller's bytes.
        unsafe {
            if write {
                std::ptr::copy_nonoverlapping(host, at.add(within), len);
            } else {
                std::ptr::copy_nonoverlapping(at.add(within), host, len);
            }
        }
    };
    match slice.section.window(slice.index, 1) {
        Some(at) => {
            if let Some(e) = cache_epoch {
                soft_cache_put(slot_idx, page, e, &slice, at);
            }
            copy(at as *mut u8);
        }
        None => match super::View::map(&slice, 1) {
            Some(mut view) => copy(view.bytes().as_mut_ptr()),
            None => return false,
        },
    }
    true
}

/// Batched version of [`read_write`] over a contiguous run of soft pages
/// `[title, title + len)`: acquires [`TABLE`] once, walks pages sequentially
/// with a B-tree range cursor, deduplicates `Arc<Section>` clones, coalesces
/// physically contiguous copies/zeros, and runs the copies after releasing
/// [`TABLE`]. Returns the leading byte count handled before any missing page.
fn read_write_run(title: usize, host: *mut u8, len: usize, write: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let end = match title.checked_add(len) {
        Some(e) => e,
        None => return 0,
    };
    let first_page = title - title % PAGE;
    let last_page = (end - 1) - (end - 1) % PAGE;
    if first_page == last_page {
        return if read_write(title, host, len, write) { len } else { 0 };
    }

    enum Op {
        Zero { dst_off: usize, bytes: usize },
        Copy { src: usize, dst_off: usize, bytes: usize },
        MapFallback { slice: Slice, within: usize, dst_off: usize, bytes: usize },
    }

    let on_wine = super::on_wine();
    let mut sections: Vec<std::sync::Arc<super::Section>> = Vec::new();
    let mut ops: Vec<Op> = Vec::new();
    let mut zero_pages = 0u64;
    let mut handled = 0usize;

    {
        let table = table();
        let mut expected_page = first_page;
        for (&page, entry) in table.range(first_page..=last_page) {
            if page != expected_page {
                break;
            }
            let cur_addr = title + handled;
            let within = cur_addr - page;
            let bytes = (page + PAGE).min(end) - cur_addr;
            let slice = &entry.slice;
            let committed = on_wine
                || slice.section.committed[slice.index / 64].load(Ordering::Acquire)
                    >> (slice.index % 64)
                    & 1
                    != 0;
            if !write && !committed {
                zero_pages += 1;
                match ops.last_mut() {
                    Some(Op::Zero { dst_off, bytes: prev }) if *dst_off + *prev == handled => {
                        *prev += bytes;
                    }
                    _ => ops.push(Op::Zero { dst_off: handled, bytes }),
                }
            } else if let Some(at) = slice.section.window(slice.index, 1) {
                if !sections
                    .last()
                    .is_some_and(|s| std::sync::Arc::ptr_eq(s, &slice.section))
                {
                    sections.push(slice.section.clone());
                }
                let src = at + within;
                match ops.last_mut() {
                    Some(Op::Copy { src: psrc, dst_off, bytes: prev })
                        if *psrc + *prev == src && *dst_off + *prev == handled =>
                    {
                        *prev += bytes;
                    }
                    _ => ops.push(Op::Copy { src, dst_off: handled, bytes }),
                }
            } else {
                ops.push(Op::MapFallback {
                    slice: slice.clone(),
                    within,
                    dst_off: handled,
                    bytes,
                });
            }
            handled += bytes;
            expected_page = match expected_page.checked_add(PAGE) {
                Some(p) => p,
                None => break,
            };
        }
    }

    if zero_pages > 0 {
        count(12, zero_pages);
    }

    for op in ops {
        match op {
            Op::Zero { dst_off, bytes } => {
                // SAFETY: `dst_off + bytes <= len`; caller guarantees `host` is writable.
                unsafe { host.add(dst_off).write_bytes(0, bytes) };
            }
            Op::Copy { src, dst_off, bytes } => {
                // SAFETY: `sections` keeps each section's permanent window alive for the copy.
                unsafe {
                    if write {
                        std::ptr::copy_nonoverlapping(host.add(dst_off), src as *mut u8, bytes);
                    } else {
                        std::ptr::copy_nonoverlapping(src as *const u8, host.add(dst_off), bytes);
                    }
                }
            }
            Op::MapFallback { slice, within, dst_off, bytes } => {
                let Some(mut view) = super::View::map(&slice, 1) else {
                    return dst_off;
                };
                // SAFETY: `view` is a live single-page mapping; `within + bytes <= PAGE`.
                unsafe {
                    let at = view.bytes().as_mut_ptr().add(within);
                    if write {
                        std::ptr::copy_nonoverlapping(host.add(dst_off), at, bytes);
                    } else {
                        std::ptr::copy_nonoverlapping(at, host.add(dst_off), bytes);
                    }
                }
            }
        }
    }
    drop(sections);
    handled
}

/// For the copier's line: what the table did since the last one.
pub(super) fn line(secs: f64) -> Option<String> {
    if level() == 0 && !ANY.load(Ordering::Acquire) {
        return None;
    }
    let n: [u64; 32] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let [read, written, passed, told_elsewhere, through_other, gpu_only] = victory_gpu::soft_counts();
    let (pages, mapped) = {
        let table = table();
        (table.len(), table.values().filter(|e| e.mapped).count())
    };
    let per = |n: u64| n as f64 / secs;
    Some(format!(
        "streamed pages in our table (VICTORY_SOFT_PAGES={}) per second: {:.0} pages changed ({:.0} of them the same page again) by {:.1} page-mapping copies and {:.1} maps of the title's; \
         {:.1} pages touched and mapped ({:.1} by the title's code, the rest by ours; {:.2} ms in those faults; the GPU side's handler passed {:.1}; {:.1} could not be mapped), {:.1} so mapped unmapped again, \
         {:.1} views of before taken away, {:.1} handed back to the title's own maps, {:.1} mapped for a kernel write, {:.1} for a kernel read; our GPU side read {:.0} and wrote {:.0} pages through it \
         (reads that found only zeros {:.0}, {:.0} of them of pages never committed); pages in it changed by writes told or done at an address of theirs {:.1}, whose other view (its page pool) was opened for writing {:.1}; {:.1} pages put in it in memory only the GPU uses; now {} pages in it, {} of them mapped",
        level(),
        per(n[0]),
        per(n[1]),
        per(n[2]),
        per(n[3]),
        per(n[4]),
        per(n[11]),
        n[5] as f64 / 1e6 / secs,
        per(passed),
        per(n[10]),
        per(n[6]),
        per(n[7]),
        per(n[8]),
        per(n[9]),
        per(n[31]),
        per(read),
        per(written),
        per(n[12] + n[13]),
        per(n[12]),
        per(told_elsewhere),
        per(through_other),
        per(gpu_only),
        pages,
        mapped
    ) + &{
        let [calls, scattered, ns, longest] = std::array::from_fn(|i| SCATTERED[i].swap(0, Ordering::Relaxed));
        format!(
            "; the title's scattered maps (VICTORY_SOFT_TITLE_MAPS={}): {:.1} calls of {:.0} pages, {:.2} ms in them, the longest {:.2} ms; {:.1} pages put in the table, \
             {:.1} of them mapped beside it; {:.1} views left to be unmapped beside it, {:.1} of them unmapped in its call after all; {:.1} maps where the old view was still to go; \
             at most {} unmappings and {} mappings to do beside it; {:.1} of those maps of the page the old view shows, the views left {:.1} ms before on average; {:.1} pages over another; \
             per second the calls waited {:.2} ms for the page lock (one at most {:.2}), {:.2} ms for the change of mapping (at most {:.2}), {:.2} ms for old views to go before either (at most {:.2}); \
             an unmapping beside them takes {:.0} us; pages DirectStorage wrote straight into, not mapped (VICTORY_SOFT_WRITE_PAGES) {:.1}; what is told once more (VICTORY_SOFT_TOLD={}): {:.2} ms a second in the telling, {:.2} waiting for mappings, {:.2} marking the pages bytes come into; \
             pages touched and mapped per second by thread (VICTORY_SOFT_AHEAD={}): {}",
            aside(),
            per(calls),
            per(scattered),
            ns as f64 / 1e6 / secs,
            longest as f64 / 1e6,
            per(n[14]),
            per(n[17]),
            per(n[15]),
            per(n[16]),
            per(n[18]),
            MOST_BESIDE[0].swap(0, Ordering::Relaxed),
            MOST_BESIDE[1].swap(0, Ordering::Relaxed),
            per(n[19]),
            n[20] as f64 / 1e3 / n[18].max(1) as f64,
            per(n[26]),
            n[21] as f64 / 1e6 / secs,
            LONGEST[0].swap(0, Ordering::Relaxed) as f64 / 1e6,
            n[22] as f64 / 1e6 / secs,
            LONGEST[1].swap(0, Ordering::Relaxed) as f64 / 1e6,
            n[23] as f64 / 1e6 / secs,
            LONGEST[2].swap(0, Ordering::Relaxed) as f64 / 1e6,
            n[24] as f64 / n[25].max(1) as f64,
            per(n[27]),
            u8::from(victory_gpu::soft_told()),
            n[28] as f64 / 1e6 / secs,
            n[29] as f64 / 1e6 / secs,
            n[30] as f64 / 1e6 / secs,
            ahead(),
            by_thread(secs),
        )
    })
}

/// Tests: a place at which who comes by with an address of a range is held
/// until let on. (Of other addresses nobody is: another test's thread that
/// waits for such a one holds the page lock, and who holds here may need it.)
#[cfg(test)]
struct Pause(Mutex<((usize, usize), u64)>, Condvar);

#[cfg(test)]
impl Pause {
    const fn new() -> Pause {
        Pause(Mutex::new(((0, 0), 0)), Condvar::new())
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, ((usize, usize), u64)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn pass(&self, at: usize) {
        let held = |h: &((usize, usize), u64)| (h.0.0..h.0.1).contains(&at);
        let mut h = self.lock();
        if held(&h) {
            h.1 += 1;
            self.1.notify_all();
        }
        while held(&h) {
            h = self.1.wait(h).unwrap_or_else(|e| e.into_inner());
        }
    }
    /// Holds whoever comes by with an address of the `n` pages at `at` from
    /// now on, until [`Pause::let_on`] or what this returns is dropped (a test
    /// that fails holds nobody for good).
    fn hold(&'static self, at: usize, n: usize) -> Held {
        *self.lock() = ((at, at + n * PAGE), 0);
        Held(self)
    }
    /// Until one is held; false after a while.
    fn reached(&self) -> bool {
        let (held, _) = self
            .1
            .wait_timeout_while(self.lock(), std::time::Duration::from_secs(10), |h| h.1 == 0)
            .unwrap_or_else(|e| e.into_inner());
        held.1 != 0
    }
    fn let_on(&self) {
        self.lock().0 = (0, 0);
        self.1.notify_all();
    }
}

#[cfg(test)]
struct Held(&'static Pause);

#[cfg(test)]
impl Drop for Held {
    fn drop(&mut self) {
        self.0.let_on();
    }
}

#[cfg(test)]
static PAUSE_MAPPING: Pause = Pause::new();
#[cfg(test)]
static PAUSE_LEAVING: Pause = Pause::new();
/// Where the next that maps or unmaps panics (0: nowhere).
#[cfg(test)]
static PANIC_AT: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
fn panic_at(at: usize) {
    if PANIC_AT.compare_exchange(at, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
        panic!("as the test asks, at {at:#x}");
    }
}
/// How many unmappings at an address are refused, as by Windows.
#[cfg(test)]
static REFUSED: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// Before a thread beside the title takes a view to unmap it.
#[cfg(test)]
static PAUSE_BESIDE: Pause = Pause::new();

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_READWRITE,
        VirtualQuery,
    };

    use super::super::{
        PAGES_64K, XMemAllocatePhysicalPages, XMemFreePhysicalPages, XMemMapPhysicalPages,
        XMemMapPhysicalPagesScatter, XMemVirtualAlloc, physical, shown_at, title_virtual_free,
        write_physical,
    };
    use super::*;

    /// Whether the table shows `at`, and whether a fault mapped it.
    fn mapped_at(at: usize) -> Option<bool> {
        table().get(&(at - at % PAGE)).map(|e| e.mapped)
    }

    /// One at a time: they count on the table and the views of before.
    fn alone() -> std::sync::MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        ALONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What a test asked to fail does so no longer once the test is over, a
    /// failed one too.
    struct Works;

    impl Drop for Works {
        fn drop(&mut self) {
            PANIC_AT.store(0, Ordering::SeqCst);
            REFUSED.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    fn allocate(n: usize) -> Vec<usize> {
        let (mut pages, mut given) = (vec![0; n], n);
        assert_eq!(
            XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
            1
        );
        pages
    }

    fn reserve(n: usize) -> usize {
        let at = XMemVirtualAlloc(
            std::ptr::null_mut(),
            n * PAGE,
            MEM_RESERVE | PAGES_64K,
            0,
            PAGE_READWRITE,
        );
        assert!(!at.is_null());
        at as usize
    }

    fn state(at: usize) -> u32 {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        assert_ne!(
            unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) },
            0
        );
        info.State
    }

    /// The first word of the page at `at`, read through the table as our GPU
    /// side reads it.
    fn through_table(at: usize) -> Option<u64> {
        let mut word = [0u8; 8];
        read_write(at, word.as_mut_ptr(), 8, false).then(|| u64::from_le_bytes(word))
    }

    fn word(at: usize) -> *mut u64 {
        at as *mut u64
    }

    /// Copies go into the table and map nothing; what they show is read
    /// through it, and a processor's read faults the page in, showing the
    /// same; a later copy over a page so mapped unmaps it, and the next read
    /// faults in the new page; a copy from a page the table shows takes its
    /// page; DirectStorage's writes are seen there; unmapped pages read as
    /// nothing.
    #[test]
    fn copies_go_into_the_table_and_pages_are_mapped_when_touched() {
        let _alone = alone();
        const N: usize = 4;
        let pages = allocate(N);
        let (pool, heap) = (reserve(N), reserve(3 * N));
        let at = |base: usize, k: usize| base + k * PAGE;
        // The pool shows the pages, each marked.
        let to: Vec<*mut c_void> = (0..N).map(|k| at(pool, k) as *mut c_void).collect();
        assert_eq!(
            XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()),
            1
        );
        for k in 0..N {
            // SAFETY: mapped read-write.
            unsafe { word(at(pool, k)).write(100 + k as u64) };
        }
        assert_eq!(
            copies(&[(heap as u64, pool as u64, (N * PAGE) as u64)]),
            Some(true)
        );
        for k in 0..N {
            assert_eq!(state(at(heap, k)), MEM_RESERVE, "not mapped");
            assert_eq!(mapped_at(at(heap, k)), Some(false));
            assert_eq!(through_table(at(heap, k)), Some(100 + k as u64));
        }
        assert!(
            physical()
                .views
                .range(heap..heap + 3 * N * PAGE)
                .next()
                .is_none()
        );
        // A read in place faults the page in.
        // SAFETY: the table shows the page; the fault maps it.
        assert_eq!(unsafe { word(at(heap, 1)).read_volatile() }, 101);
        assert_eq!(mapped_at(at(heap, 1)), Some(true));
        assert_eq!(state(at(heap, 1)), MEM_COMMIT);
        assert_eq!(state(at(heap, 2)), MEM_RESERVE, "only the page touched");
        // A write through it lands in the physical page, seen at the pool.
        // SAFETY: mapped now.
        unsafe { word(at(heap, 1)).write_volatile(7) };
        // SAFETY: mapped read-write.
        assert_eq!(unsafe { word(at(pool, 1)).read() }, 7);
        // Another page copied over the page mapped: it goes; the next read
        // faults in the new one.
        assert_eq!(
            copies(&[(at(heap, 1) as u64, at(pool, 3) as u64, PAGE as u64)]),
            Some(true)
        );
        assert_eq!(mapped_at(at(heap, 1)), Some(false));
        assert_eq!(state(at(heap, 1)), MEM_RESERVE);
        // SAFETY: as above.
        assert_eq!(unsafe { word(at(heap, 1)).read_volatile() }, 103);
        // From a page the table shows (heap 0 shows pool 0) to another
        // address, and from what the same call just copied.
        assert_eq!(
            copies(&[
                (at(heap, N) as u64, heap as u64, PAGE as u64),
                (at(heap, N + 1) as u64, at(heap, N) as u64, PAGE as u64)
            ]),
            Some(true)
        );
        assert_eq!(through_table(at(heap, N)), Some(100));
        assert_eq!(through_table(at(heap, N + 1)), Some(100));
        // DirectStorage writes into the physical page: seen through the
        // table at each address showing it, which are said to it.
        assert!(write_physical(&pages[..1], 0, &55u64.to_le_bytes()));
        for k in [0, N, N + 1] {
            assert_eq!(through_table(at(heap, k)), Some(55));
        }
        let mut shown: Vec<usize> = shown_at(&pages[..1], 0, 8)
            .into_iter()
            .map(|r| r.0)
            .collect();
        shown.sort_unstable();
        let mut want = vec![pool, heap, at(heap, N), at(heap, N + 1)];
        want.sort_unstable();
        assert_eq!(shown, want);
        // Unmapped (null pages): nothing there any more.
        assert_eq!(
            copies(&[(heap as u64, 0, (3 * N * PAGE) as u64)]),
            Some(true)
        );
        assert!(
            (0..3 * N)
                .all(|k| mapped_at(at(heap, k)).is_none() && state(at(heap, k)) == MEM_RESERVE)
        );
        assert_eq!(through_table(heap), None);
        assert_eq!(shown_at(&pages[..1], 0, 8), vec![(pool, 8)]);
        // Not on whole pages: done as before.
        assert_eq!(copies(&[(heap as u64 + 8, pool as u64, PAGE as u64)]), None);
        assert_eq!(
            XMemMapPhysicalPagesScatter(to.as_ptr(), N, std::ptr::null()),
            1
        );
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// One physical page at two addresses through the table: a write at one,
    /// faulted in, reads at the other; the title's own map of an address
    /// takes it out of the table; a freed reservation leaves it.
    #[test]
    fn one_page_at_two_addresses_and_the_title_taking_one_back() {
        // The title's maps and frees look at the table only with it on: off,
        // they take the path of 11:55 (`super::legacy`). `VICTORY_SOFT_PAGES=1`
        // runs this.
        if level() == 0 {
            eprintln!("skipped: the table of streamed pages is off (VICTORY_SOFT_PAGES=1 runs it)");
            return;
        }
        let _alone = alone();
        let pages = allocate(2);
        let (pool, heap) = (reserve(2), reserve(4));
        assert_eq!(
            XMemMapPhysicalPages(pool as *mut c_void, 2, pages.as_ptr()),
            pool as *mut c_void
        );
        assert_eq!(
            copies(&[
                (heap as u64, pool as u64, PAGE as u64),
                ((heap + 2 * PAGE) as u64, pool as u64, PAGE as u64)
            ]),
            Some(true)
        );
        // SAFETY: the table shows both; each fault maps one.
        unsafe {
            word(heap).write_volatile(0xabc);
            assert_eq!(word(heap + 2 * PAGE).read_volatile(), 0xabc);
        }
        // The title maps the second page itself where the table showed one.
        let second = (heap + 2 * PAGE) as *mut c_void;
        assert_eq!(XMemMapPhysicalPages(second, 1, pages[1..].as_ptr()), second);
        assert_eq!(mapped_at(heap + 2 * PAGE), None, "the title's own now");
        assert!(physical().views.contains_key(&(heap + 2 * PAGE)));
        // SAFETY: mapped by the title.
        assert_eq!(unsafe { word(heap + 2 * PAGE).read() }, 0);
        assert_eq!(XMemMapPhysicalPages(second, 1, std::ptr::null()), second);
        // The title frees its reservation: the table forgets what it showed
        // there, mapped by a fault or not.
        assert_eq!(
            copies(&[((heap + PAGE) as u64, pool as u64, PAGE as u64)]),
            Some(true)
        );
        assert_eq!(mapped_at(heap), Some(true));
        title_virtual_free(heap as *mut c_void, 0, MEM_RELEASE);
        assert!(table().range(heap..heap + 4 * PAGE).next().is_none());
        assert_eq!(
            XMemMapPhysicalPages(pool as *mut c_void, 2, std::ptr::null()),
            pool as *mut c_void
        );
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// With the table off the title's maps take the path of 11:55
    /// (`super::legacy`), and nothing is noted of its reservations.
    fn off() -> bool {
        if level() == 0 {
            eprintln!("skipped: the table of streamed pages is off (VICTORY_SOFT_PAGES=1 runs it)");
        }
        level() == 0
    }

    /// The title's scattered maps, done beside it as `level` says, for as long
    /// as this lives (on this thread).
    struct Aside;
    impl Aside {
        fn of(level: u8) -> Aside {
            ASIDE_IN_TEST.set(Some(level));
            Aside
        }
    }
    impl Drop for Aside {
        fn drop(&mut self) {
            ASIDE_IN_TEST.set(None);
        }
    }

    fn scatter(at: usize, pages: &[usize]) {
        let to: Vec<*mut c_void> = (0..pages.len()).map(|k| (at + k * PAGE) as *mut c_void).collect();
        assert_eq!(XMemMapPhysicalPagesScatter(to.as_ptr(), to.len(), pages.as_ptr()), 1);
    }

    fn within(what: impl Fn() -> bool) -> bool {
        let began = std::time::Instant::now();
        while began.elapsed().as_secs() < 10 {
            if what() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        false
    }

    /// Whether `thread` is still at it a moment later.
    fn waits<T>(thread: &std::thread::JoinHandle<T>) -> bool {
        std::thread::sleep(std::time::Duration::from_millis(150));
        !thread.is_finished()
    }

    /// Scattered maps make no system call: what is mapped is read through the
    /// table and mapped when touched; what is unmapped is told of nowhere at
    /// once and unmapped beside the title; a copy takes a page from there.
    #[test]
    fn scattered_maps_are_made_when_touched() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(3);
        let (cpu, heap) = (reserve(3), reserve(1));
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 0, &(40 + k as u64).to_le_bytes()));
        }
        scatter(cpu, &pages);
        for k in 0..3 {
            assert_eq!(state(cpu + k * PAGE), MEM_RESERVE);
            assert_eq!(through_table(cpu + k * PAGE), Some(40 + k as u64));
        }
        assert!(physical().views.range(cpu..cpu + 3 * PAGE).next().is_none());
        // SAFETY: the table shows it; the fault maps it.
        assert_eq!(unsafe { word(cpu + PAGE).read_volatile() }, 41);
        assert_eq!(mapped_at(cpu + PAGE), Some(true));
        assert_eq!(state(cpu), MEM_RESERVE, "only the page touched");
        assert!(map_now(cpu + PAGE), "mapped already");
        // Writes into the pages are told at these addresses.
        assert_eq!(shown_at(&pages[1..2], 0, 8), [(cpu + PAGE, 8)]);
        assert_eq!(shown_at(&pages[..1], 0, 8), [(cpu, 8)]);
        assert_eq!(copies(&[(heap as u64, cpu as u64, PAGE as u64)]), Some(true));
        assert_eq!(through_table(heap), Some(40));
        // The kernel writes: mapped first.
        before_kernel_write(cpu + 2 * PAGE + 8, 8);
        assert_eq!(state(cpu + 2 * PAGE), MEM_COMMIT);
        // Unmapped, the thread beside held: gone from every note in the call.
        let _held = PAUSE_LEAVING.hold(cpu, 3);
        scatter(cpu, &[0, 0, 0]);
        assert!((0..3).all(|k| mapped_at(cpu + k * PAGE).is_none()));
        assert!(shown_at(&pages[1..2], 0, 8).is_empty() && shown_at(&pages[2..], 0, 8).is_empty());
        assert!(PAUSE_LEAVING.reached());
        PAUSE_LEAVING.let_on();
        assert!(within(|| (0..3).all(|k| state(cpu + k * PAGE) == MEM_RESERVE)));
        assert!(within(|| !leaving().views.keys().any(|at| (cpu..cpu + 3 * PAGE).contains(at))));
        // And again, over placeholders of one page each.
        scatter(cpu, &[pages[2], 0, pages[1]]);
        // SAFETY: as above.
        assert_eq!(unsafe { (word(cpu).read_volatile(), word(cpu + 2 * PAGE).read_volatile()) }, (42, 41));
        scatter(cpu, &[0, 0, 0]);
        assert_eq!(copies(&[(heap as u64, 0, PAGE as u64)]), Some(true));
        assert_eq!(XMemFreePhysicalPages(3, pages.as_ptr()), 1);
    }

    /// Done beside the title: mapped with nobody touching them.
    #[test]
    fn scattered_maps_are_made_beside_the_title() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(1);
        let pages = allocate(4);
        let cpu = reserve(4);
        scatter(cpu, &pages);
        assert!(within(|| (0..4).all(|k| mapped_at(cpu + k * PAGE) == Some(true) && state(cpu + k * PAGE) == MEM_COMMIT)));
        // The same pages again: nothing changes.
        scatter(cpu, &pages);
        assert!((0..4).all(|k| mapped_at(cpu + k * PAGE) == Some(true)));
        scatter(cpu, &[0; 4]);
        assert!(within(|| (0..4).all(|k| state(cpu + k * PAGE) == MEM_RESERVE)));
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// A thread that touches pages one after the other finds the next ones
    /// mapped beside it, once it has touched two, and none before.
    #[test]
    fn the_pages_after_those_touched_are_mapped_ahead() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(8);
        let cpu = reserve(8);
        scatter(cpu, &pages);
        let mapped = || (0..8).filter(|&k| mapped_at(cpu + k * PAGE) == Some(true)).collect::<Vec<_>>();
        AHEAD_IN_TEST.set(Some(3));
        // SAFETY: the table shows it; the fault maps it.
        let touch = |k: usize| unsafe { word(cpu + k * PAGE).read_volatile() };
        touch(6);
        touch(2);
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(mapped(), [2, 6]);
        touch(3);
        assert!(within(|| mapped() == [2, 3, 4, 5, 6]), "{:?}", mapped());
        AHEAD_IN_TEST.set(Some(0));
        touch(0);
        touch(1);
        std::thread::sleep(std::time::Duration::from_millis(60));
        assert_eq!(mapped(), [0, 1, 2, 3, 4, 5, 6]);
        AHEAD_IN_TEST.set(None);
        // SAFETY: a plain query.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let mine = BY_THREAD.lock().unwrap_or_else(|e| e.into_inner()).get(&me).copied().unwrap_or_default();
        assert_eq!((mine[0], mine[3]), (5, 2));
        scatter(cpu, &[0; 8]);
        settled();
        assert_eq!(XMemFreePhysicalPages(8, pages.as_ptr()), 1);
    }

    /// What is written into the pages behind an address is there for who reads
    /// it, through the table and at the address, and nothing is mapped for it;
    /// pages that are mapped, or are not the table's, are not taken.
    #[test]
    fn pages_behind_an_address_are_written_with_no_mapping() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(4);
        let cpu = reserve(4);
        // In place, and (the pages out of order) through a buffer.
        for order in [[0, 1, 2, 3], [2, 0, 3, 1]] {
            scatter(cpu, &order.map(|i: usize| pages[i]));
            let (at, len) = (cpu + PAGE + 0x100, 2 * PAGE);
            let before = through_table(cpu + PAGE);
            let behind = behind_now(at, len).expect("the table's, not mapped");
            let mut round = 0u8;
            let wrote = behind.write(|out: &mut [u8]| {
                assert_eq!(out.len(), len);
                for (i, byte) in out.iter_mut().enumerate() {
                    *byte = (i % 251) as u8;
                }
                round += 1;
                Ok::<usize, ()>(len)
            });
            assert_eq!((wrote, round), (Some(Ok(())), 1));
            assert_eq!(super::super::TOLD.take(), [(at, len)]);
            assert!((0..4).all(|k| state(cpu + k * PAGE) == MEM_RESERVE && mapped_at(cpu + k * PAGE) == Some(false)));
            assert_eq!(through_table(cpu + PAGE), before, "the bytes before it");
            assert_eq!(through_table(cpu + 2 * PAGE), Some(u64::from_le_bytes(std::array::from_fn(|i| ((0xff00 + i) % 251) as u8))));
            // SAFETY: the table shows it; the fault maps it.
            let seen = |i: usize| unsafe { ((at + i) as *const u8).read_volatile() };
            for i in [0, 1, PAGE - 0x101, PAGE - 0x100, PAGE, len - 1] {
                assert_eq!(seen(i), (i % 251) as u8, "{i}");
            }
            // Mapped by that: no longer taken.
            assert!(behind_now(at, len).is_none());
            // An error is the caller's, and is told.
            let failed = behind_now(cpu, 8).expect("not touched").write(|_| Err(5));
            assert_eq!(failed, Some(Err(5)));
            assert_eq!(super::super::TOLD.take(), [(cpu, 8)]);
            // The address shows other pages by the end of it: told, so that
            // it is written again there. Mapped meanwhile: it is the same.
            let held = behind_now(cpu, 8).expect("not touched");
            assert!(held.still());
            // SAFETY: the table shows it.
            unsafe { word(cpu).read_volatile() };
            assert!(held.still(), "mapped, the same page");
            scatter(cpu, &[pages[order[1]]]);
            assert!(!held.still(), "another page");
            scatter(cpu, &[0]);
            assert!(!held.still(), "nothing");
            scatter(cpu, &[pages[order[0]]]);
            assert!(held.still());
            scatter(cpu, &[0; 4]);
            settled();
            assert!(behind_now(cpu, 8).is_none(), "nothing there");
        }
        // Off unless asked for (the run's `VICTORY_SOFT_WRITE_PAGES`).
        scatter(cpu, &pages);
        assert_eq!(behind(cpu, 8).is_some(), writes_pages());
        scatter(cpu, &[0; 4]);
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// A map at an address whose old view is still to go waits for it, though
    /// the thread that unmaps it is slow: the title never sees the old page
    /// there. So does a map of another page over one that is mapped.
    #[test]
    fn a_scattered_map_waits_for_the_view_it_replaces() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(2);
        let cpu = reserve(1);
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 0, &(70 + k as u64).to_le_bytes()));
        }
        scatter(cpu, &pages[..1]);
        // SAFETY: the table shows it.
        assert_eq!(unsafe { word(cpu).read_volatile() }, 70);
        let _held = PAUSE_LEAVING.hold(cpu, 1);
        scatter(cpu, &[0]);
        assert!(PAUSE_LEAVING.reached());
        let second = pages[1];
        let title = std::thread::spawn(move || {
            let _aside = Aside::of(2);
            scatter(cpu, &[second]);
            // SAFETY: as above.
            unsafe { word(cpu).read_volatile() }
        });
        let waited = waits(&title);
        PAUSE_LEAVING.let_on();
        assert_eq!(title.join().unwrap(), 71);
        assert!(waited, "it went on with the old view there");
        // Over a page mapped: in the call.
        scatter(cpu, &pages[..1]);
        // SAFETY: as above.
        assert_eq!(unsafe { word(cpu).read_volatile() }, 70);
        scatter(cpu, &[0]);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// A reader in place that began after the title's unmapping returned, and
    /// before its view is unmapped beside it, does not find the page there,
    /// though the system says it is; one that found it before is waited for by
    /// the title's call (`victory_gpu::title_memory_reading`'s promise). The
    /// readers hold nothing up beside the title.
    #[test]
    fn a_reader_in_place_does_not_find_the_view_that_leaves() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(1);
        let cpu = reserve(1);
        let touched = || {
            scatter(cpu, &pages);
            // SAFETY: the table shows it.
            unsafe { word(cpu).write_volatile(61) };
        };
        touched();
        let there = || victory_gpu::title_memory_there(cpu, PAGE);
        // After the call: not there, and unmapped with the reader reading.
        let held = PAUSE_BESIDE.hold(cpu, 1);
        scatter(cpu, &[0]);
        assert!(PAUSE_BESIDE.reached());
        let reading = victory_gpu::title_memory_reading();
        assert_eq!(state(cpu), MEM_COMMIT, "still there as the system has it");
        assert!(!there(), "read in place, and it goes");
        drop(held);
        assert!(within(|| state(cpu) == MEM_RESERVE), "a reader in its way");
        drop(reading);
        assert!(within(|| !leaving().views.contains_key(&cpu)));
        // Before the call: it waits for the reader, who keeps the page.
        touched();
        let reading = victory_gpu::title_memory_reading();
        assert!(there());
        let title = std::thread::spawn(move || {
            let _aside = Aside::of(2);
            scatter(cpu, &[0]);
        });
        assert!(waits(&title));
        // SAFETY: there, and nothing unmaps it while the reader reads.
        assert_eq!((state(cpu), unsafe { word(cpu).read_volatile() }), (MEM_COMMIT, 61));
        drop(reading);
        title.join().unwrap();
        assert!(within(|| state(cpu) == MEM_RESERVE));
        // Mapped again it is there again.
        touched();
        assert!(there());
        scatter(cpu, &[0]);
        settled();
        assert_eq!(XMemFreePhysicalPages(1, pages.as_ptr()), 1);
    }

    /// Readers in place that ask what is there and read it, beside a title
    /// that maps and unmaps: none meets an unmapping. (The control, what
    /// leaves not told ([`leaves`]): some 800 of 360,000 did.)
    #[test]
    fn readers_in_place_meet_no_unmapping() {
        if off() {
            return;
        }
        let _alone = alone();
        const N: usize = 8;
        let pages = allocate(N);
        let cpu = reserve(N);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..3)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let (mut read, mut lost) = (0u64, 0u64);
                    while !stop.load(Ordering::Relaxed) {
                        for k in 0..N {
                            let reading = victory_gpu::title_memory_reading();
                            if !victory_gpu::title_memory_there(cpu + k * PAGE, PAGE) {
                                continue;
                            }
                            for _ in 0..40 {
                                std::hint::spin_loop();
                            }
                            // (Asked of the system in place of a read: a lost
                            // page would end the test program.)
                            if state(cpu + k * PAGE) == MEM_COMMIT { read += 1 } else { lost += 1 }
                            drop(reading);
                        }
                    }
                    (read, lost)
                })
            })
            .collect();
        let _aside = Aside::of(1);
        let began = std::time::Instant::now();
        while began.elapsed().as_millis() < 800 {
            scatter(cpu, &pages);
            for k in 0..N {
                // SAFETY: the table shows it, or it is mapped.
                unsafe { word(cpu + k * PAGE).read_volatile() };
            }
            scatter(cpu, &[0; N]);
        }
        stop.store(true, Ordering::Relaxed);
        let (read, lost) = readers.into_iter().map(|r| r.join().unwrap()).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        println!("read {read}, lost {lost}");
        assert!(read > 0);
        assert_eq!(lost, 0, "of {read}");
        assert!(within(|| (0..N).all(|k| state(cpu + k * PAGE) == MEM_RESERVE)));
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// What the title writes to a file from pages nothing has touched is what
    /// they hold, whichever call it uses, and what it reads from one is there:
    /// the kernel does not fault them in. (What each did before: failed with
    /// `ERROR_NOACCESS`, as the first assertion of the host's own says.)
    #[test]
    fn the_kernel_reads_and_writes_pages_nothing_touched() {
        use crate::modules::files;
        use std::os::windows::io::AsRawHandle;
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        const N: usize = 8;
        let pages = allocate(N);
        let cpu = reserve(N);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a save");
        let mut x = 7u32;
        let data: Vec<u8> = (0..N * PAGE)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 0, &data[k * PAGE..(k + 1) * PAGE]));
        }
        let anew = || {
            scatter(cpu, &[0; N]);
            scatter(cpu, &pages);
            settled();
            assert!((0..N).all(|k| mapped_at(cpu + k * PAGE) == Some(false)));
        };
        let (at, len) = (cpu + 100, 5 * PAGE + 33);
        let want = &data[100..100 + len];
        let written = |f: &dyn Fn(*mut c_void) -> i32| {
            let file = std::fs::File::create(&path).unwrap();
            let done = f(file.as_raw_handle().cast());
            drop(file);
            (done, std::fs::read(&path).unwrap())
        };
        let mut n = 0u32;
        let n_at = &raw mut n as usize;
        // The host's own.
        anew();
        // SAFETY: a file of ours; the pages are the test's.
        let (done, _) = written(&|file| unsafe {
            windows_sys::Win32::Storage::FileSystem::WriteFile(file, at as *const u8, len as u32, n_at as *mut u32, std::ptr::null_mut())
        });
        assert_eq!(done, 0, "the kernel does not fault them in");
        // Ours; and as if the pages went after they were mapped.
        for unmapped in [false, true] {
            anew();
            files::tests::unmapped(unmapped);
            let (done, got) = written(&|file| files::WriteFile(file, at as *const u8, len as u32, n_at as *mut u32, std::ptr::null_mut()));
            files::tests::unmapped(false);
            assert!(done != 0 && got == want, "{unmapped}");
            assert_eq!(n as usize, len);
        }
        // The C library's, small and large pieces.
        for piece in [1usize, 100, len] {
            anew();
            let name: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
            let mode: Vec<u16> = "wb".encode_utf16().chain([0]).collect();
            let file = files::_wfopen(name.as_ptr(), mode.as_ptr());
            assert!(!file.is_null());
            assert_eq!(files::fwrite(at as *const u8, piece, len / piece, file), len / piece);
            files::tests::close(file);
            assert!(std::fs::read(&path).unwrap() == want[..len / piece * piece], "{piece}");
        }
        // Read back into pages nothing touched.
        std::fs::write(&path, want).unwrap();
        for page in &pages {
            assert!(write_physical(&[*page], 0, &vec![0u8; PAGE]));
        }
        anew();
        let file = std::fs::File::open(&path).unwrap();
        assert_ne!(files::ReadFile(file.as_raw_handle().cast(), at as *mut u8, len as u32, &mut n, std::ptr::null_mut()), 0);
        // SAFETY: the test's pages.
        assert!(n as usize == len && unsafe { std::slice::from_raw_parts(at as *const u8, len) } == want);
        // A socket, sent from and received into such pages.
        use std::os::windows::io::AsRawSocket;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let one = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (two, _) = listener.accept().unwrap();
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 0, &data[k * PAGE..(k + 1) * PAGE]));
        }
        anew();
        let small = 3000;
        let sent = crate::modules::net::send(one.as_raw_socket() as usize, (cpu + PAGE - 1000) as *const u8, small, 0);
        assert_eq!(sent, small);
        let mut got = 0;
        while got < small {
            let n = crate::modules::net::recv(two.as_raw_socket() as usize, (cpu + 4 * PAGE - 1000 + got as usize) as *mut u8, small - got, 0);
            assert!(n > 0);
            got += n;
        }
        // SAFETY: the test's pages.
        let there = unsafe { std::slice::from_raw_parts((cpu + 4 * PAGE - 1000) as *const u8, small as usize) };
        assert!(there == &data[PAGE - 1000..PAGE + 2000]);
        scatter(cpu, &[0; N]);
        settled();
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// A thread that panics while it maps or unmaps a page leaves no mark:
    /// nobody waits for it for good, the threads beside the title go on.
    #[test]
    fn a_panic_leaves_nobody_waiting() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(1);
        let _works = Works;
        let pages = allocate(2);
        let cpu = reserve(2);
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 0, &(20 + k as u64).to_le_bytes()));
        }
        // Mapping: the thread beside the title panics at it. The title's next
        // call there does not wait for that, and the page is mapped when touched.
        PANIC_AT.store(cpu, Ordering::SeqCst);
        scatter(cpu, &pages[..1]);
        assert!(within(|| PANIC_AT.load(Ordering::SeqCst) == 0));
        assert!(within(|| MAPPING_NOW.load(Ordering::SeqCst) == 0));
        assert_eq!(mapped_at(cpu), Some(false));
        let first = pages[0];
        let title = std::thread::spawn(move || {
            let _aside = Aside::of(1);
            scatter(cpu, &[first]);
            // SAFETY: the table shows it.
            unsafe { word(cpu).read_volatile() }
        });
        assert!(within(|| title.is_finished()), "waits for a thread that is gone");
        assert_eq!(title.join().unwrap(), 20);
        // Unmapping: the same; the title's next call there does it itself.
        PANIC_AT.store(cpu, Ordering::SeqCst);
        scatter(cpu, &[0]);
        assert!(within(|| PANIC_AT.load(Ordering::SeqCst) == 0));
        assert!(within(|| !leaving().views.get(&cpu).is_some_and(|left| left.begun)));
        let second = pages[1];
        let title = std::thread::spawn(move || {
            let _aside = Aside::of(1);
            scatter(cpu, &[second]);
            // SAFETY: as above.
            unsafe { word(cpu).read_volatile() }
        });
        assert!(within(|| title.is_finished()), "waits for a thread that is gone");
        assert_eq!(title.join().unwrap(), 21);
        // The threads beside the title are there still: both, a page each.
        let _held = PAUSE_LEAVING.hold(cpu, 2);
        scatter(cpu + PAGE, &pages[..1]);
        assert!(within(|| mapped_at(cpu + PAGE) == Some(true)));
        scatter(cpu, &[0, 0]);
        assert!(within(|| [cpu, cpu + PAGE].iter().all(|at| leaving().views.get(at).is_some_and(|left| left.begun))));
        PAUSE_LEAVING.let_on();
        settled();
        // In a fault: tried again, and the access is made.
        let _aside = Aside::of(2);
        scatter(cpu, &pages[..1]);
        PANIC_AT.store(cpu, Ordering::SeqCst);
        // SAFETY: the table shows it.
        assert_eq!(unsafe { word(cpu).read_volatile() }, 20);
        assert_eq!(PANIC_AT.load(Ordering::SeqCst), 0);
        scatter(cpu, &[0]);
        settled();
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// A view Windows will not unmap: nobody waits for it for good, nobody finds
    /// the old page there, and it goes once Windows lets it.
    #[test]
    fn a_view_that_cannot_be_unmapped_is_untouchable_and_tried_again() {
        use windows_sys::Win32::System::Memory::PAGE_NOACCESS;
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let _works = Works;
        let pages = allocate(2);
        let (cpu, heap) = (reserve(1), reserve(1));
        for (k, page) in pages.iter().enumerate() {
            assert!(write_physical(&[*page], 0, &(90 + k as u64).to_le_bytes()));
        }
        let refuse = |at: usize, n: u32| REFUSED.lock().unwrap().insert(at, n);
        let protection = |at: usize| {
            // SAFETY: plain data the query fills in.
            unsafe {
                let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
                VirtualQuery(at as *const c_void, &mut info, size_of_val(&info));
                info.Protect
            }
        };
        // SAFETY (both): the table shows it, or it is mapped.
        let touch = |at: usize| unsafe { word(at).read_volatile() };
        scatter(cpu, &pages[..1]);
        assert_eq!(touch(cpu), 90);
        // Once, twice: done in the same go.
        refuse(cpu, 2);
        scatter(cpu, &[0]);
        assert!(within(|| state(cpu) == MEM_RESERVE && !leaving().views.contains_key(&cpu)));
        // For longer: the call goes on, the old page is not to be had.
        scatter(cpu, &pages[..1]);
        assert_eq!(touch(cpu), 90);
        refuse(cpu, u32::MAX);
        scatter(cpu, &[0]);
        assert!(within(|| protection(cpu) == PAGE_NOACCESS));
        assert!(!victory_gpu::title_memory_there(cpu, 8));
        let second = pages[1];
        let title = std::thread::spawn(move || {
            let _aside = Aside::of(2);
            scatter(cpu, &[second]);
        });
        assert!(within(|| title.is_finished()), "waits for what never goes");
        title.join().unwrap();
        assert_eq!(mapped_at(cpu), Some(false));
        assert!(!map_now(cpu), "over the old view");
        assert_eq!(protection(cpu), PAGE_NOACCESS);
        // It can be unmapped again: by who touches the page.
        refuse(cpu, 0);
        assert_eq!(touch(cpu), 91);
        assert!(!leaving().views.contains_key(&cpu));
        // A page of the table's own, taken back while Windows refuses.
        assert_eq!(copies(&[(heap as u64, cpu as u64, PAGE as u64)]), Some(true));
        assert_eq!(touch(heap), 91);
        refuse(heap, u32::MAX);
        assert_eq!(copies(&[(heap as u64, 0, PAGE as u64)]), Some(true));
        assert_eq!(protection(heap), PAGE_NOACCESS);
        refuse(heap, 0);
        assert_eq!(copies(&[(heap as u64, cpu as u64, PAGE as u64)]), Some(true));
        assert_eq!(touch(heap), 91);
        assert_eq!(copies(&[(heap as u64, 0, PAGE as u64)]), Some(true));
        scatter(cpu, &[0]);
        settled();
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// Pages mapped again while their old views are still to go: those are
    /// waited for before the call takes a lock, so that others go on meanwhile.
    #[test]
    fn old_views_are_waited_for_with_no_lock_held() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(4);
        let cpu = reserve(4);
        let free = allocate(1);
        let other = reserve(1);
        scatter(cpu, &pages);
        for k in 0..4 {
            // SAFETY: the table shows it.
            unsafe { word(cpu + k * PAGE).write_volatile(k as u64) };
        }
        let _held = PAUSE_LEAVING.hold(cpu, 4);
        scatter(cpu, &[0; 4]);
        assert!(PAUSE_LEAVING.reached());
        let again: Vec<usize> = pages.iter().rev().copied().collect();
        let title = std::thread::spawn(move || {
            let _aside = Aside::of(2);
            scatter(cpu, &again);
            // SAFETY: as above.
            (0..4).map(|k| unsafe { word(cpu + k * PAGE).read_volatile() }).collect::<Vec<_>>()
        });
        assert!(waits(&title));
        // Another of the title's calls, and a reader, go on.
        let beside = std::thread::spawn(move || {
            let _aside = Aside::of(2);
            scatter(other, &free);
            // SAFETY: as above.
            unsafe { word(other).write_volatile(5) };
            drop(victory_gpu::title_memory_reading());
            scatter(other, &[0]);
            free[0]
        });
        let went_on = within(|| beside.is_finished());
        PAUSE_LEAVING.let_on();
        assert_eq!(title.join().unwrap(), [3, 2, 1, 0]);
        let page = beside.join().unwrap();
        assert!(went_on, "held up by the waiting");
        scatter(cpu, &[0; 4]);
        settled();
        assert_eq!(XMemFreePhysicalPages(1, &page), 1);
        assert_eq!(XMemFreePhysicalPages(4, pages.as_ptr()), 1);
    }

    /// Every other way of mapping there waits for the old view too, and a
    /// freed reservation has none left.
    #[test]
    fn what_maps_or_frees_there_waits_for_the_view_that_goes() {
        if off() {
            return;
        }
        let _alone = alone();
        let _aside = Aside::of(2);
        let pages = allocate(2);
        let cpu = reserve(2);
        assert!(write_physical(&pages[1..], 0, &81u64.to_le_bytes()));
        let touched = || {
            scatter(cpu, &pages[..1]);
            // SAFETY: the table shows it.
            unsafe { word(cpu).write_volatile(80) };
            let held = PAUSE_LEAVING.hold(cpu, 2);
            scatter(cpu, &[0]);
            assert!(PAUSE_LEAVING.reached());
            held
        };
        let held = touched();
        let second = pages[1];
        let title = std::thread::spawn(move || {
            let at = cpu as *mut c_void;
            assert_eq!(XMemMapPhysicalPages(at, 1, &second), at);
            // SAFETY: mapped by the title.
            unsafe { word(cpu).read_volatile() }
        });
        let waited = waits(&title);
        PAUSE_LEAVING.let_on();
        assert_eq!(title.join().unwrap(), 81);
        assert!(waited);
        assert_eq!(XMemMapPhysicalPages(cpu as *mut c_void, 1, std::ptr::null()), cpu as *mut c_void);
        drop(held);
        let _held = touched();
        let title = std::thread::spawn(move || title_virtual_free(cpu as *mut c_void, 0, MEM_RELEASE));
        let waited = waits(&title);
        PAUSE_LEAVING.let_on();
        title.join().unwrap();
        assert!(waited);
        assert!(!leaving().views.keys().any(|at| (cpu..cpu + 2 * PAGE).contains(at)));
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// A page being mapped by a fault is not changed meanwhile: a change told
    /// before that mapping is would leave the GPU side taking the page for
    /// mapped memory after it was unmapped.
    #[test]
    fn a_page_being_mapped_is_not_changed_until_it_is_told() {
        let _alone = alone();
        let pages = allocate(2);
        let (pool, heap) = (reserve(2), reserve(1));
        scatter(pool, &pages);
        for k in 0..2 {
            // SAFETY: mapped read-write.
            unsafe { word(pool + k * PAGE).write(90 + k as u64) };
        }
        assert_eq!(copies(&[(heap as u64, pool as u64, PAGE as u64)]), Some(true));
        let _held = PAUSE_MAPPING.hold(heap, 1);
        // SAFETY: the table shows it.
        let toucher = std::thread::spawn(move || unsafe { word(heap).read_volatile() });
        assert!(PAUSE_MAPPING.reached());
        let changer = std::thread::spawn(move || copies(&[(heap as u64, (pool + PAGE) as u64, PAGE as u64)]));
        let said = SLOW.load(Ordering::Relaxed);
        let waited = waits(&changer);
        assert!(within(|| SLOW.load(Ordering::Relaxed) > said), "a wait that long names itself");
        PAUSE_MAPPING.let_on();
        assert_eq!(changer.join().unwrap(), Some(true));
        assert!(matches!(toucher.join().unwrap(), 90 | 91));
        assert!(waited, "changed while it was being mapped");
        // (The toucher's read may have come after the change: mapped then.)
        // SAFETY: as above.
        assert_eq!(unsafe { word(heap).read_volatile() }, 91);
        assert_eq!(copies(&[(heap as u64, 0, PAGE as u64)]), Some(true));
        scatter(pool, &[0, 0]);
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }

    /// The title maps, writes, reads, and unmaps pages while threads beside it
    /// map and unmap and others read the pages: what it reads where it mapped
    /// a page is what it wrote into that page, always.
    #[test]
    fn what_the_title_reads_is_the_page_it_mapped() {
        if off() {
            return;
        }
        let _alone = alone();
        const N: usize = 24;
        let pages = allocate(N);
        let cpu = reserve(N);
        for level in [1, 2] {
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let readers: Vec<_> = (0..2)
                .map(|_| {
                    let (stop, pages) = (stop.clone(), pages.clone());
                    std::thread::spawn(move || {
                        let mut n = 0u64;
                        while !stop.load(Ordering::Relaxed) {
                            for k in 0..N {
                                n += u64::from(through_table(cpu + k * PAGE).is_some());
                                n += shown_at(&pages[k..k + 1], 0, 8).len() as u64;
                            }
                        }
                        n
                    })
                })
                .collect();
            let _aside = Aside::of(level);
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            let mut next = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as usize
            };
            // What each address shows (an index of `pages`), what each page holds.
            let (mut at, mut holds) = (vec![None; N], vec![0u64; N]);
            for page in &pages {
                assert!(write_physical(&[*page], 0, &0u64.to_le_bytes()));
            }
            let began = std::time::Instant::now();
            let mut rounds = 0;
            while began.elapsed().as_millis() < 700 {
                let (k, p) = (next() % N, next() % N);
                match next() % 4 {
                    0 if at[k].is_some() => {
                        scatter(cpu + k * PAGE, &[0]);
                        at[k] = None;
                    }
                    // (A page at two addresses at once is allowed too.)
                    _ => {
                        scatter(cpu + k * PAGE, &[pages[p]]);
                        at[k] = Some(p);
                    }
                }
                let j = next() % N;
                if let Some(p) = at[j] {
                    // SAFETY: the table shows it, or it is mapped.
                    let seen = unsafe { word(cpu + j * PAGE).read_volatile() };
                    assert_eq!(seen, holds[p], "round {rounds}, address {j}");
                    holds[p] = next() as u64;
                    // SAFETY: as above.
                    unsafe { word(cpu + j * PAGE).write_volatile(holds[p]) };
                }
                rounds += 1;
            }
            stop.store(true, Ordering::Relaxed);
            assert!(readers.into_iter().map(|r| r.join().unwrap()).sum::<u64>() > 0 && rounds > 50, "{rounds}");
            scatter(cpu, &[0; N]);
            assert!(within(|| (0..N).all(|k| state(cpu + k * PAGE) == MEM_RESERVE)));
        }
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// What the copies of title memory and the texture pass go by: a page of
    /// the table read with an asking's number, and not changed since as they
    /// are told, holds what was read. While the title maps and unmaps pages at
    /// its processor's addresses, writes them there (the first touch maps them,
    /// the later ones meet guards), has DirectStorage write into them, and views
    /// them at the GPU's; with readers beside it all the while.
    #[test]
    fn what_is_not_told_changed_is_what_was_read() {
        if off() {
            return;
        }
        let _alone = alone();
        const N: usize = 6;
        let pages = allocate(N);
        let (cpu, gpu) = (reserve(N), reserve(N));
        for level in [1u8, 2] {
            let _aside = Aside::of(level);
            for page in &pages {
                assert!(write_physical(&[*page], 0, &0u64.to_le_bytes()));
            }
            // By the GPU's address: the newest read of each reader.
            let read: std::sync::Arc<[Mutex<[Option<(u64, u64)>; N]>; 2]> = std::sync::Arc::new([const { Mutex::new([None; N]) }; 2]);
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let readers: Vec<_> = (0..2)
                .map(|r| {
                    let (read, stop) = (read.clone(), stop.clone());
                    std::thread::spawn(move || {
                        while !stop.load(Ordering::Relaxed) {
                            for k in 0..N {
                                let asked = victory_gpu::title_memory_asking(gpu + k * PAGE, PAGE, r == 1 && k == 0);
                                let seen = through_table(gpu + k * PAGE);
                                read[r].lock().unwrap()[k] = seen.map(|v| (asked, v));
                            }
                        }
                    })
                })
                .collect();
            let mut x = 0x9e37_79b9_7f4a_7c15u64;
            let mut next = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as usize
            };
            // What each address shows (an index of `pages`), what each page holds.
            let (mut at_cpu, mut at_gpu, mut holds) = ([None; N], [None; N], [0u64; N]);
            let (mut rounds, mut known, mut changed) = (0u64, 0u64, 0u64);
            let mut ops: Vec<(usize, usize, usize, Option<usize>, Option<bool>)> = Vec::new();
            let began = std::time::Instant::now();
            while began.elapsed().as_millis() < 1200 {
                rounds += 1;
                let (k, p) = (next() % N, next() % N);
                let op = next() % 8;
                ops.push((op, k, p, at_cpu[k], mapped_at(cpu + k * PAGE)));
                match op {
                    0 => {
                        scatter(cpu + k * PAGE, &[pages[p]]);
                        at_cpu[k] = Some(p);
                    }
                    1 => {
                        scatter(cpu + k * PAGE, &[0]);
                        at_cpu[k] = None;
                    }
                    2 | 3 => {
                        if let Some(p) = at_cpu[k] {
                            // SAFETY: the table shows it, or it is mapped.
                            let seen = unsafe { word(cpu + k * PAGE).read_volatile() };
                            assert_eq!(seen, holds[p], "round {rounds}");
                            holds[p] = next() as u64 | 1;
                            // SAFETY: as above.
                            unsafe { word(cpu + k * PAGE).write_volatile(holds[p]) };
                        }
                    }
                    4 | 5 => {
                        if let Some(p) = at_cpu[k]
                            && let Some(behind) = behind_now(cpu + k * PAGE, 8)
                        {
                            holds[p] = next() as u64 | 1;
                            let done = behind.write(|out: &mut [u8]| {
                                out.copy_from_slice(&holds[p].to_le_bytes());
                                std::thread::yield_now();
                                Ok::<usize, ()>(8)
                            });
                            assert_eq!(done, Some(Ok(())));
                        }
                    }
                    6 => {
                        let from = (0..N).find(|&j| at_cpu[j] == Some(p));
                        if let Some(j) = from {
                            let (to, from) = ((gpu + k * PAGE) as u64, (cpu + j * PAGE) as u64);
                            assert_eq!(copies(&[(to, from, PAGE as u64)]), Some(true));
                            at_gpu[k] = Some(p);
                        }
                    }
                    _ => {
                        assert!(write_physical(&pages[p..p + 1], 0, &(next() as u64 | 1).to_le_bytes()) || rounds == 0);
                        holds[p] = u64::from_le_bytes(super::super::page_window(&pages[p..p + 1], 0, 8).unwrap().bytes().try_into().unwrap());
                        super::super::pages_written(&pages[p..p + 1], 0, 8);
                    }
                }
                for k in 0..N {
                    let Some(p) = at_gpu[k] else { continue };
                    for reader in read.iter() {
                        let Some((asked, value)) = reader.lock().unwrap()[k] else { continue };
                        if !victory_gpu::title_memory_unchanged(gpu + k * PAGE, PAGE, asked) {
                            changed += 1;
                            continue;
                        }
                        known += 1;
                        assert_eq!(value, holds[p], "level {level}, round {rounds}: read at {asked} and said to be what is there: {k} shows {p}; cpu {at_cpu:?} gpu {at_gpu:?}; {:?}", &ops[ops.len().saturating_sub(12)..]);
                    }
                }
            }
            stop.store(true, Ordering::Relaxed);
            for reader in readers {
                reader.join().unwrap();
            }
            println!("level {level}: {rounds} rounds, {known} reads known to hold, {changed} not");
            assert!(known > 100 && changed > 100, "{known} {changed}");
            scatter(cpu, &[0; N]);
            assert_eq!(copies(&[(gpu as u64, 0, (N * PAGE) as u64)]), Some(true));
            settled();
        }
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    #[test]
    fn runs_are_pages_side_by_side() {
        assert_eq!(runs([1, 2, 3, 5, 7, 8].map(|k| k * PAGE).into_iter()), [(PAGE, 3), (5 * PAGE, 1), (7 * PAGE, 2)]);
        assert!(runs(std::iter::empty()).is_empty());
    }

    /// What a page costs in the table: copies of 2,048 pages over each other,
    /// against the same done with views (`super::super::map_aliases`).
    /// `cargo test --release -p victory-hle --lib soft_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn soft_bench() {
        let _alone = alone();
        const N: usize = 2048;
        let pages = allocate(N);
        let (pool, heap) = (reserve(N), reserve(N));
        let to: Vec<*mut c_void> = (0..N).map(|k| (pool + k * PAGE) as *mut c_void).collect();
        assert_eq!(
            XMemMapPhysicalPagesScatter(to.as_ptr(), N, pages.as_ptr()),
            1
        );
        for soft in [true, false] {
            let started = std::time::Instant::now();
            for round in 0..10 {
                // Every page shows another one each round.
                let shift = (round * 7 % N) * PAGE;
                let ranges = [
                    (
                        heap as u64,
                        (pool + shift) as u64,
                        (N * PAGE - shift) as u64,
                    ),
                    ((heap + N * PAGE - shift) as u64, pool as u64, shift as u64),
                ];
                let ranges: Vec<(u64, u64, u64)> = ranges.into_iter().filter(|r| r.2 > 0).collect();
                if soft {
                    assert_eq!(copies(&ranges), Some(true));
                } else {
                    assert!(super::super::map_aliases(&ranges));
                }
            }
            println!(
                "{}: {:.2} us a page",
                if soft { "table" } else { "views" },
                started.elapsed().as_secs_f64() * 1e6 / (10 * N) as f64
            );
            if soft {
                assert_eq!(copies(&[(heap as u64, 0, (N * PAGE) as u64)]), Some(true));
            } else {
                assert!(super::super::map_aliases(&[(
                    heap as u64,
                    0,
                    (N * PAGE) as u64
                )]));
            }
        }
        assert_eq!(
            XMemMapPhysicalPagesScatter(to.as_ptr(), N, std::ptr::null()),
            1
        );
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// What an unmapping (and a mapping) of one page takes by how many threads
    /// do them at once, with and without another that asks the system about
    /// pages meanwhile.
    /// `VICTORY_SOFT_PAGES=1 cargo test --release -p victory-hle --lib leave_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn leave_bench() {
        let _alone = alone();
        const N: usize = 8192;
        let pages = allocate(N);
        let cpu = reserve(N);
        let _aside = Aside::of(2);
        for load in [false, true] {
            for threads in [1usize, 2, 3, 4, 8] {
                let stop = AtomicBool::new(false);
                let mut us = [0.0; 2];
                std::thread::scope(|scope| {
                    if load {
                        for _ in 0..4 {
                            scope.spawn(|| {
                                while !stop.load(Ordering::Relaxed) {
                                    let at = Box::new([0u8; 1 << 20]);
                                    std::hint::black_box(state(std::hint::black_box(&at[..]).as_ptr() as usize));
                                    for k in (0..1 << 20).step_by(4096) {
                                        std::hint::black_box(at[k]);
                                    }
                                }
                            });
                        }
                    }
                    for round in 0..4 {
                        scatter(cpu, &pages);
                        let next = AtomicUsize::new(0);
                        let each = |f: &(dyn Fn(usize) + Sync)| {
                            next.store(0, Ordering::SeqCst);
                            let began = std::time::Instant::now();
                            std::thread::scope(|s| {
                                for _ in 0..threads {
                                    s.spawn(|| {
                                        loop {
                                            let k = next.fetch_add(1, Ordering::SeqCst);
                                            if k >= N {
                                                break;
                                            }
                                            f(cpu + k * PAGE);
                                        }
                                    });
                                }
                            });
                            began.elapsed().as_secs_f64() * 1e6 / N as f64
                        };
                        let map = each(&|at| {
                            map_now(at);
                            // SAFETY: mapped.
                            unsafe { word(at).write_volatile(1) };
                        });
                        let gone = each(&|at| {
                            unmap_view(at);
                        });
                        // (Not the system's any more: as the fault's are.)
                        let mut table = table_mut();
                        for k in 0..N {
                            if let Some(e) = table.get_mut(&(cpu + k * PAGE)) {
                                e.mapped = false;
                                victory_gpu::title_memory_soft(cpu + k * PAGE, PAGE, true);
                            }
                        }
                        drop(table);
                        if round > 0 {
                            us[0] += map / 3.0;
                            us[1] += gone / 3.0;
                        }
                    }
                    stop.store(true, Ordering::Relaxed);
                });
                println!("{threads} threads, load {load}: a map {:.2} us, an unmapping {:.2} us (wall time over the pages)", us[0], us[1]);
            }
        }
        scatter(cpu, &vec![0; N]);
        settled();
        assert_eq!(XMemFreePhysicalPages(N, pages.as_ptr()), 1);
    }

    /// The title's own maps into its page pool (level 2): in the table, the
    /// page mapped when the title's processor touches it, or before a kernel
    /// write; a copy takes its page from there; an unmap of a page so mapped
    /// unmaps it, and the physical page keeps what was written.
    #[test]
    fn the_titles_maps_into_its_pool_are_mapped_when_touched() {
        let _alone = alone();
        let pages = allocate(2);
        let (pool, heap) = (reserve(2), reserve(2));
        assert!(write_physical(&pages, 0, &[1u8; 8]));
        assert!(title_maps(&[(pool, pages[0]), (pool + PAGE, pages[1])]));
        assert_eq!(state(pool), MEM_RESERVE);
        assert_eq!(
            copies(&[(heap as u64, (pool + PAGE) as u64, PAGE as u64)]),
            Some(true)
        );
        assert_eq!(through_table(heap), Some(0));
        assert_eq!(through_table(pool), Some(u64::from_le_bytes([1; 8])));
        // SAFETY: the table shows it; the fault maps it.
        unsafe { word(pool).write_volatile(9) };
        assert_eq!(mapped_at(pool), Some(true));
        // A kernel write into a page the table shows: mapped first.
        before_kernel_write(pool + PAGE + 16, 8);
        assert_eq!(mapped_at(pool + PAGE), Some(true));
        assert_eq!(state(pool + PAGE), MEM_COMMIT);
        assert!(title_maps(&[(pool, 0), (pool + PAGE, 0)]));
        assert_eq!(state(pool), MEM_RESERVE);
        assert_eq!(mapped_at(pool), None);
        assert_eq!(copies(&[(heap as u64, 0, PAGE as u64)]), Some(true));
        // The physical page kept the write.
        assert!(title_maps(&[(pool, pages[0])]));
        assert_eq!(through_table(pool), Some(9));
        assert!(title_maps(&[(pool, 0)]));
        assert_eq!(XMemFreePhysicalPages(2, pages.as_ptr()), 1);
    }
}
