//! Title memory shown through the runtime's software page table
//! (`victory_hle`'s `xmem`, `VICTORY_SOFT_PAGES`): pages the title has the
//! GPU map with its page-mapping copies (`CopyPageMappingsBatchX`), which on
//! the console change the GPU's page tables and not the CPU's. The runtime
//! notes which physical page each such address shows and maps nothing; a
//! page is mapped in the address space only when a CPU access faults on it
//! ([`fault`]).
//!
//! What reads or writes those pages here goes through the runtime's table
//! instead of the address ([`through`]): the kernel's copies of title memory
//! (`crate::host`'s `read` and `write_mapped`) and the texture refreshes
//! that would read in place. What changes those pages reaches them through
//! one way in ([`note`]: the invariant it keeps is written above
//! [`STAMPS`], and in docs/xbox-api-notes.md); [`writes`] answers from the
//! stamps it leaves, and the texture pass is told of each.
//!
//! A bit per 64 KiB page: set while the page is shown by the table and not
//! mapped (once mapped by a fault it is ordinary view memory again, guarded
//! and asked about as such).

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

/// The page of the runtime's table and of the guards (`crate::watch`).
const PAGE: usize = 64 << 10;

/// What the runtime gives: `read_write(title, host, len, write)` copies
/// between title memory at `title` (within one page) and `host` through the
/// table (false if the page is not shown by it any more); `fault(at,
/// write)` maps the page an access to `at` faulted on, if the table shows
/// it (true: go on).
#[derive(Clone, Copy)]
pub struct SoftHooks {
    pub read_write: fn(usize, *mut u8, usize, bool) -> bool,
    pub fault: fn(usize, bool, usize) -> bool,
}

/// `VICTORY_SOFT_PAGES` as a number, read once: 0 (unset, `0` or not a
/// number) off, 1 the page-mapping copies go into the runtime's table, 2 also
/// the title's maps into its page pool. The runtime (`victory_hle`'s `xmem`)
/// reads it from here too, so both sides take the same path.
pub fn soft_pages_level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        std::env::var("VICTORY_SOFT_PAGES")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0u8)
            .min(2)
    })
}

/// Whether the streaming path of 2026-11-27 11:55 runs (docs/streaming-paths.md):
/// the table is off, the default. The runtime then maps and copies pages as
/// it did at 11:55, and this side's pieces that came with the page copier's
/// rework follow: textures copied back are tiled in as then
/// (`crate::texback`), read-back buffers are made for each read back
/// (`crate::host::Host::read_back_pooled`), and neither textures' mapped
/// bytes nor lists' maps of table entries are kept (`crate::texture`,
/// `crate::draw`).
pub(crate) fn streaming_1155() -> bool {
    soft_pages_level() == 0
}

static HOOKS: OnceLock<SoftHooks> = OnceLock::new();
/// Optional multi-page batched `read_write(at, host, len, write) -> bytes_done`.
static BATCH_RW: OnceLock<fn(usize, *mut u8, usize, bool) -> usize> = OnceLock::new();
/// Whether a page was ever shown by the table: the hot paths' way out.
static ANY: AtomicBool = AtomicBool::new(false);

/// The runtime shows streamed pages through its table from now on.
pub fn use_soft_pages(hooks: SoftHooks) {
    let _ = HOOKS.set(hooks);
    // Faults on such pages come to the guards' handler first.
    crate::watch::install();
}

/// Installs an optional multi-page batched `read_write` hook that processes a
/// contiguous run of soft pages under one table lock.
pub fn use_soft_pages_batch(read_write_run: fn(usize, *mut u8, usize, bool) -> usize) {
    let _ = BATCH_RW.set(read_write_run);
}

/// Bits per 64 KiB page, in pieces of 4 GiB made when first needed and
/// never let go.
struct Bits([AtomicPtr<Piece>; PIECES]);
type Piece = [AtomicU64; WORDS];
const WORDS: usize = 1 << 10;
/// 128 TiB of address space.
const PIECES: usize = 1 << 15;

impl Bits {
    const fn new() -> Bits {
        Bits([const { AtomicPtr::new(std::ptr::null_mut()) }; PIECES])
    }

    fn piece(&self, word: usize, make: bool) -> Option<&Piece> {
        let place = self.0.get(word / WORDS)?;
        if place.load(Ordering::Acquire).is_null() {
            if !make {
                return None;
            }
            let piece = Box::into_raw(Box::new([const { AtomicU64::new(0) }; WORDS]));
            if place
                .compare_exchange(
                    std::ptr::null_mut(),
                    piece,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_err()
            {
                // SAFETY: made just now; another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        // SAFETY: a piece made above or by another thread, never freed.
        unsafe { place.load(Ordering::Acquire).as_ref() }
    }

    fn set(&self, page: usize, on: bool) {
        let word = page / 64;
        if let Some(piece) = self.piece(word, on) {
            let bit = 1u64 << (page % 64);
            if on {
                piece[word % WORDS].fetch_or(bit, Ordering::SeqCst);
            } else {
                piece[word % WORDS].fetch_and(!bit, Ordering::SeqCst);
            }
        }
    }

    fn get(&self, page: usize) -> bool {
        self.word(page / 64) >> (page % 64) & 1 != 0
    }

    /// The bits of 64 pages (from page `word * 64` on): 0 where none was set.
    fn word(&self, word: usize) -> u64 {
        self.piece(word, false)
            .map_or(0, |p| p[word % WORDS].load(Ordering::Acquire))
    }

    /// Whether a page of `[first, last)` is set.
    fn any_in(&self, first: usize, last: usize) -> bool {
        let last = last.min(PIECES * WORDS * 64);
        if first >= last {
            return false;
        }
        let (mut word, end) = (first / 64, (last - 1) / 64);
        while word <= end {
            // (Pieces of 4 GiB never made have no bit set: skipped whole.)
            let Some(piece) = self.piece(word, false) else {
                word = (word / WORDS + 1) * WORDS;
                continue;
            };
            if piece[word % WORDS].load(Ordering::Acquire) & of_word(word, first, last) != 0 {
                return true;
            }
            word += 1;
        }
        false
    }

    /// Whether every page of `[first, last)` is set.
    fn all_in(&self, first: usize, last: usize) -> bool {
        first < last
            && (first / 64..=(last - 1) / 64).all(|word| {
                let of = of_word(word, first, last);
                self.word(word) & of == of
            })
    }
}

/// The bits, of the pages of `[first, last)`, of word `word` of a [`Bits`].
fn of_word(word: usize, first: usize, last: usize) -> u64 {
    let low = first.saturating_sub(word * 64).min(64);
    let high = last.saturating_sub(word * 64).min(64);
    if low >= high {
        0
    } else {
        (u64::MAX >> (64 - (high - low))) << low
    }
}

static SOFT: Bits = Bits::new();
/// The pages that have a stamp ([`STAMPS`]): changed with its lock held.
static STAMPED: Bits = Bits::new();
/// The pages in [`PENDING`]: changed with its lock held.
static WAITING: Bits = Bits::new();

/// Whether questions about a range are answered from the pages' bits first,
/// a word for 64 pages (`VICTORY_SOFT_BITS=0`: by the locks and the ordered
/// maps behind them, as before; A/B-able by that name).
///
/// "Does the table show a page of this range" ([`any`]) asked each of its
/// pages' bits by itself, and "has one of them a stamp" ([`involved`]) and
/// "does one of them wait" ([`waiting`]) took a lock, though nearly always
/// the answer is no. The refreshes ask each some 10,000 times a frame, on
/// seven threads at once: in the profile of play-20261128-124847 (driving,
/// wall time by the sampled stacks) `Shadow::nothing_new` took 5.9 ms a frame
/// of the refreshing threads' time, of which half was this question's lock;
/// making the answers of the guards and the stamps into one ([`merge`], an
/// ordered map of both, made and taken apart each time) took 4.8 ms more.
/// Only "no" is answered without the lock: "yes" goes on as before.
fn bits_first() -> bool {
    crate::toggled!("VICTORY_SOFT_BITS")
}

/// Ranges of more pages than this are not looked at by the bits (the whole
/// address space, [`look_again`]'s question).
const BITS_MOST: usize = 1 << 20;

// What the table keeps true, and the one way a change gets in
// (docs/xbox-api-notes.md, "The soft page table's invariant").
//
// A table page T shows physical page X. When the bytes T shows may have
// changed (T's mapping changed, or X's bytes were written by anyone, through
// any view of X or none), then before anything ordered after that change
// reads T:
// (a) every host copy of title memory over T takes T again: T's stamp is
//     newer than the asking at which the copy last took it ([`writes`],
//     [`merge`]);
// (b) every texture slot over T is due again: the texture pass was told of
//     T ([`tell_textures`]);
// and every read of T, anywhere, goes through the table ([`through`]), never
// the address (which shows nothing).
//
// Every source of a change ends in [`note`], as one of three:
// - [`Seen::Done`]: the change is complete and the bytes are there (a change
//   of mapping, a write told once it landed, a store done beside a guard, our
//   own write through the table, what came through a view found open when it
//   is made read-only again): stamped and told now.
// - [`Seen::Opening`]: another view of X is opened for writing (a write
//   faulted on its guard, the kernel is about to write it, a fault mapped a
//   table page as a view): writes go on through it unseen, so nothing is
//   stamped yet. T goes into [`PENDING`]; the view is made read-only again at
//   the next asking about T or at the next frame, whichever comes first, and
//   T is stamped and told then (`Seen::Done`). Whoever made the view
//   read-only: an ordinary asking about the view's own memory (or about
//   another view of X, whose guards cover every view) guards it too, and
//   knows nothing of the table, so a page still in [`PENDING`] whose views
//   are all read-only is stamped then all the same ([`guard_views`],
//   [`look_again`]). It leaves the set only once stamped, and not if a view
//   was opened again meanwhile ([`settle`]).
// - [`Seen::Open`]: the view cannot be made read-only now (it rests open
//   after the title's last write, the kernel writes it, another holds its
//   claim). At an asking T counts as written (the copies take it again, as
//   the guards count a block they cannot cover); it stays in [`PENDING`], and
//   the texture pass is told of it once a frame until the view is guarded.
// What the guards' askings answer (`Seen::Done` for a view they found open
// and made read-only, `Seen::Open` for one they cannot) is stamped by the
// asking itself before it lets go of the guards' lock and the views' claims
// ([`note_stamped`], `crate::watch::guard_soft_aliases`): from then on another
// asking finds the view guarded and answers from the stamps alone.

/// The last change of each page the table shows, by the guards' askings
/// (`crate::watch`'s numbers): what [`writes`] answers with. A page has one
/// while the table shows it (unmapped or mapped by a fault, the guards and
/// the runtime's notes of a mapping answer for it). A leaf lock: nothing
/// else is taken with it held.
static STAMPS: RwLock<std::collections::BTreeMap<usize, u64>> =
    RwLock::new(std::collections::BTreeMap::new());

/// The frame of each table page's last stamp (diagnostics: the texture
/// pass's warning of a texture found changed since its upload says it,
/// `crate::draw`).
static STAMP_FRAMES: RwLock<std::collections::BTreeMap<usize, u64>> =
    RwLock::new(std::collections::BTreeMap::new());

/// Table pages (page numbers) another view of which was opened, or could not
/// be made read-only: looked at again once a frame ([`each_frame`]), whether
/// anyone asks about them or not. A texture shaders pick by index is filled
/// once, asking nothing (`texture.rs` `once`), and the title may write its
/// pool view for a long time after: this is what guards that view again and
/// tells the texture pass of what came through it. Each with the number of
/// its latest notice ([`NOTICES`]): a page leaves the set only if no view of
/// it was opened again since it was looked at ([`settle`]). Taken inside the
/// guards' lock (a fault opening a view tells of it here), never the other
/// way round.
static PENDING: std::sync::Mutex<std::collections::BTreeMap<usize, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Numbers the notices put into [`PENDING`].
static NOTICES: AtomicU64 = AtomicU64::new(0);

/// The longest range of a notice looked at for other addresses of its pages
/// ([`shown_with`]): the title's `fread` lengths are saturated products.
const NOTICE_MOST: usize = 4 << 30;

/// The table pages every other view of which was found guarded on their
/// behalf, and not opened since: an asking has nothing to look at in them
/// (`crate::watch::guard_soft_aliases`, [`crate::watch::soft_quiet`]).
///
/// The bit of table page T says: each other view of T's physical page is
/// read-only by our hand and noted aliased, or a table page itself
/// (`crate::watch`'s look with no lock finds nothing to do for T). It is set
/// by who looked, holding T's [`QUIET_LOCKS`] lock and finding it so once
/// more under it ([`note_quiet`]). What makes it untrue clears it, holding
/// that lock too, AFTER the view's bits are cleared and BEFORE the view can
/// be written:
/// - a view of the physical page is opened for writing ([`view_opened`], and
///   what opens views without it, [`guard_opened`]: the guards' `unguard`);
/// - a view of it is mapped or unmapped ([`crate::inplace`]'s census changes);
/// - T, or another table page of that physical page, is put in the table or
///   taken out of it ([`title_memory_soft`], [`title_memory_soft_mapped`]).
///
/// So a look that sets the bit and finds the guards as they were before the
/// clearing is undone by it, whichever came first, and a bit found set was
/// true at a moment before the opening the asker could not yet have seen: the
/// answer a look made then would have given. With the bits cleared first (the
/// view's read-only bits, `crate::watch`), then the quiet bit, then the write
/// possible, an asker that reads it set after the write could happen reads
/// it cleared.
static QUIET: Bits = Bits::new();
/// Held while a table page's [`QUIET`] bit is set or cleared (leaf locks:
/// nothing else is taken with one held but the census's shared lock before
/// it, [`crate::inplace::ViewsCursor`]); by page number.
static QUIET_LOCKS: [std::sync::Mutex<()>; 64] = [const { std::sync::Mutex::new(()) }; 64];

fn quiet_lock(page: usize) -> std::sync::MutexGuard<'static, ()> {
    QUIET_LOCKS[page % 64].lock().unwrap_or_else(|e| e.into_inner())
}

/// The table's bits of 64 pages, and the quiet bits among them
/// (`crate::watch`'s look by words).
pub(crate) fn table_word(word: usize) -> u64 {
    SOFT.word(word)
}

/// See [`table_word`].
pub(crate) fn quiet_word(word: usize) -> u64 {
    QUIET.word(word)
}

/// Table page `page` (a page number) was found to have every other view
/// guarded; `still` says so again, under the page's lock: noted quiet.
pub(crate) fn note_quiet(page: usize, still: impl FnOnce() -> bool) {
    let _lock = quiet_lock(page);
    if SOFT.get(page) && still() {
        QUIET.set(page, true);
    }
}

/// `page`'s (a page number) other addresses changed (the census,
/// `crate::inplace`): not quiet any more, if the table shows it. (A page the
/// table does not show has no use of the bit, and gets it cleared when it
/// is put in the table: [`title_memory_soft`].)
pub(crate) fn quiet_lost_of(page: usize) {
    // What the caller changed is seen before the table's bit is read: a
    // look that finds the page in the table after this finds the change too.
    std::sync::atomic::fence(Ordering::SeqCst);
    if SOFT.get(page) {
        quiet_lost(&[page]);
    }
}

/// Table pages (page numbers) whose bit must go ([`QUIET`]).
pub(crate) fn quiet_lost(pages: &[usize]) {
    for &page in pages {
        let _lock = quiet_lock(page);
        QUIET.set(page, false);
    }
}

/// The guards opened view block `block`, which other views' guards counted
/// on (noted aliased), with no write of the title's: a view of its physical
/// page was mapped (`crate::watch`'s `views_mapped`), so it is writable
/// until the next asking. What is written through it meanwhile faults on
/// nothing, and an asking about the block's own memory may guard it again
/// first, knowing nothing of the table: [`Seen::Opening`], as for any view
/// opened (before, the table's pages were looked at only if they were asked
/// about before that guard: a write lost, found by the stress test
/// `no_write_through_views_that_come_and_go_is_lost`).
pub(crate) fn guard_opened(block: usize) {
    view_opened(block * PAGE, PAGE);
}

/// Since the last asking ([`soft_counts`]): pages read and written through
/// the table by us, faults handled, table pages noted done by a write told
/// or done at another address of their physical pages ([`bytes_changed`]),
/// table pages noted opening (another view of theirs opened for writing,
/// [`view_opened`]), and pages put in the table that lie in memory only the
/// GPU uses (`crate::watch::gpu_only`).
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// For the runtime's line: see [`COUNTS`]; since the last call.
pub fn soft_counts() -> [u64; 6] {
    std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed))
}

/// How a change of table pages was seen ([`note`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Seen {
    /// Complete: the bytes are there.
    Done,
    /// Another view of their pages was opened for writing.
    Opening,
    /// Another view of their pages cannot be made read-only now.
    Open,
}

/// The one way in: table `pages` (page numbers, in order) changed as `seen`
/// says (see the comment above [`STAMPS`]).
fn note(pages: &[usize], seen: Seen) {
    note_as(pages, seen, false);
}

/// [`note`] of pages the guards' asking stamped already, before it let go of
/// the guards (see the comment above [`STAMPS`]): all of it but the stamp.
fn note_stamped(pages: &[usize], seen: Seen) {
    note_as(pages, seen, true);
}

fn note_as(pages: &[usize], seen: Seen, stamped: bool) {
    if pages.is_empty() {
        return;
    }
    match seen {
        Seen::Done => {
            if !stamped {
                stamp(pages);
            }
            tell_textures(pages);
        }
        Seen::Opening => pending(pages),
        Seen::Open => {
            if !stamped {
                stamp(pages);
            }
            pending(pages);
        }
    }
}

/// Stamps `pages` (page numbers) changed as of now. A stamp only grows: two
/// threads stamping the same page take their numbers and the lock in either
/// order, and the older number put in last would hide the newer one from an
/// asking that took its own number between the two (it would find nothing
/// new of a page written before it).
///
/// The number is taken holding the lock: an asker takes its own and then
/// reads the stamps ([`writes`]), so it has either a lower number (a later
/// asking finds the stamp newer) or a higher one, and then waited for this
/// lock before it read them. Taken before the lock, the number could be
/// lower than that of an asker who had read the stamps already: the change
/// would never be newer than that asking.
fn stamp(pages: &[usize]) {
    {
        let mut stamps = STAMPS.write().unwrap_or_else(|e| e.into_inner());
        let now = crate::watch::next_asking();
        // The bound before the stamps it bounds ([`newest_in`]).
        for &page in pages {
            STAMP_NEWEST[(page >> STAMP_NEWEST_SHIFT) % STAMP_NEWEST.len()].fetch_max(now, Ordering::AcqRel);
        }
        for &page in pages {
            let at = stamps.entry(page).or_insert(now);
            *at = (*at).max(now);
            STAMPED.set(page, true);
        }
    }
    let frame = crate::frame::current();
    let mut frames = STAMP_FRAMES.write().unwrap_or_else(|e| e.into_inner());
    for &page in pages {
        frames.insert(page, frame);
    }
}

/// [`stamp`], for the guards' askings, which stamp the table pages they
/// answer before they let go of the guards' lock
/// (`crate::watch::guard_soft_aliases`); [`guard_views`] and [`look_again`]
/// then note them as stamped ([`note_stamped`]).
pub(crate) fn stamp_now(pages: &[usize]) {
    stamp(pages);
}

/// Textures placed in the table's `pages` (page numbers, in order) that
/// shaders pick by index are due again from the next frame
/// (`crate::descriptor::host::remapped`, as for a mapping or a write the
/// runtime tells at the address). The texture pass learns of changes only by
/// such notices, and those the guards and the runtime give reach the address
/// written, never the table's. (`page_written` makes nothing due unless
/// `VICTORY_PAGE_WRITES` asks for it.)
fn tell_textures(pages: &[usize]) {
    #[cfg(test)]
    TOLD.lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(pages.iter().copied());
    let mut run: Option<(usize, usize)> = None;
    for &page in pages {
        match run {
            Some((first, last)) if last == page => run = Some((first, page + 1)),
            _ => {
                if let Some((first, last)) = run {
                    crate::descriptor::host::remapped(first * PAGE, (last - first) * PAGE);
                }
                run = Some((page, page + 1));
            }
        }
    }
    if let Some((first, last)) = run {
        crate::descriptor::host::remapped(first * PAGE, (last - first) * PAGE);
    }
}

/// The pages told to the texture pass, for the tests.
#[cfg(test)]
static TOLD: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

fn pending(pages: &[usize]) {
    if pages.is_empty() {
        return;
    }
    let mut set = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for &page in pages {
        set.insert(page, NOTICES.fetch_add(1, Ordering::Relaxed) + 1);
        WAITING.set(page, true);
    }
}

/// The [`PENDING`] pages of pages `[first, last)` as they are now, each with
/// its latest notice. Taken before their views are guarded: a view opened
/// again after this keeps its page in the set ([`settle`]).
fn waiting(first: usize, last: usize) -> Vec<(usize, u64)> {
    if first >= last {
        return Vec::new();
    }
    // (Set and cleared with the lock held, with the page itself: none set is
    // what the set held at some moment, as a look under the lock would be.)
    if last - first <= BITS_MOST && bits_first() && !WAITING.any_in(first, last) {
        return Vec::new();
    }
    PENDING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .range(first..last)
        .map(|(&page, &n)| (page, n))
        .collect()
}

/// Of `waiting` (as [`waiting`] gave them, and stamped since), those `keep`
/// does not hold leave [`PENDING`], but a page with a newer notice (a view
/// of it opened again after the look) stays.
fn settle(waiting: &[(usize, u64)], keep: impl Fn(usize) -> bool) {
    if waiting.is_empty() {
        return;
    }
    let mut set = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for &(page, n) in waiting {
        if !keep(page) && set.get(&page) == Some(&n) {
            set.remove(&page);
            WAITING.set(page, false);
        }
    }
}

/// The pages of `[at, at + len)` are not the table's any more: their stamps
/// go (the guards and the runtime's notes of the mapping answer for them).
fn unstamp(at: usize, len: usize) {
    if !ANY.load(Ordering::Acquire) {
        return;
    }
    let mut stamps = STAMPS.write().unwrap_or_else(|e| e.into_inner());
    let pages: Vec<usize> = stamps
        .range(at / PAGE..at.saturating_add(len).div_ceil(PAGE))
        .map(|(&page, _)| page)
        .collect();
    for &page in &pages {
        stamps.remove(&page);
        STAMPED.set(page, false);
    }
    drop(stamps);
    let mut frames = STAMP_FRAMES.write().unwrap_or_else(|e| e.into_inner());
    for page in pages {
        frames.remove(&page);
    }
}

/// The table's pages that show the physical pages of `[at, at + len)`: those
/// of the range itself, and those at other addresses (the runtime's census,
/// `crate::inplace`, however many views show a page), in order.
fn shown_with(at: usize, len: usize) -> Vec<usize> {
    if !ANY.load(Ordering::Acquire) || len == 0 {
        return Vec::new();
    }
    let end = at.saturating_add(len.min(NOTICE_MOST));
    let mut pages: Vec<usize> = (at / PAGE..end.div_ceil(PAGE))
        .filter(|&page| SOFT.get(page))
        .collect();
    pages.extend(
        crate::inplace::shown_elsewhere_up_to(at, end, usize::MAX)
            .into_iter()
            .flat_map(|(_, others)| others)
            .map(|other| other / PAGE)
            .filter(|&page| SOFT.get(page)),
    );
    pages.sort_unstable();
    pages.dedup();
    pages
}

/// The runtime's table shows `[at, at + len)` (whole pages) from now on
/// (`soft`), with new contents (a change of mapping: [`Seen::Done`]), or no
/// longer (unmapped, or mapped by a fault: ordinary memory again).
pub fn title_memory_soft(at: usize, len: usize, soft: bool) {
    if len == 0 {
        return;
    }
    if soft {
        ANY.store(true, Ordering::Release);
    }
    // The bits of these pages go before they are the table's ([`QUIET`]: who
    // looks at one sets its bit only if the table shows it), and once they
    // are not, those of the pages that show the same physical pages (a table
    // page counts as guarded for them) go as well.
    let range = || (at / PAGE..at.saturating_add(len).div_ceil(PAGE)).collect::<Vec<_>>();
    if soft {
        quiet_lost(&range());
    }
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        SOFT.set(page, soft);
    }
    if !soft {
        quiet_lost(&range());
        quiet_lost(&shown_with(at, len));
    }
    // (Another page, or none, is there now: no write of anybody's says so.)
    crate::watch::note_other_pages(at, len);
    if !soft {
        unstamp(at, len);
        return;
    }
    if crate::watch::gpu_only(at, at.saturating_add(len)) {
        COUNTS[5].fetch_add(len.div_ceil(PAGE) as u64, Ordering::Relaxed);
    }
    let pages: Vec<usize> = (at / PAGE..at.saturating_add(len).div_ceil(PAGE)).collect();
    #[cfg(feature = "diagnostics")]
    crate::late::mapped(at, len);
    note(&pages, Seen::Done);
}

/// The pages whose views leave ([`title_memory_leaving`]), and how many.
static LEAVING: Bits = Bits::new();
static LEAVES: AtomicUsize = AtomicUsize::new(0);

/// The title unmapped the page at `at`, and the view that is still there is
/// to be unmapped beside it (`leaves`), or is gone now. Told with the change of
/// mapping held (`crate::watch::title_memory_remapping`) when it begins, and
/// once the view is gone, under nothing, when it ends.
///
/// What it is for: the promise to readers in place
/// (`crate::watch::title_memory_reading`). The system goes on saying that the
/// page is there, so who asks it would read what may go under it; what asks
/// before reading in place asks this first ([`leaving`]). A reader that asked
/// before the page began to leave was waited for then.
pub fn title_memory_leaving(at: usize, leaves: bool) {
    if LEAVING.get(at / PAGE) == leaves {
        return;
    }
    if leaves {
        LEAVES.fetch_add(1, Ordering::SeqCst);
    }
    LEAVING.set(at / PAGE, leaves);
    if !leaves {
        LEAVES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether a view of `[start, end)` leaves ([`title_memory_leaving`]). To be
/// asked before the system is.
pub(crate) fn leaving(start: usize, end: usize) -> bool {
    LEAVES.load(Ordering::SeqCst) != 0 && LEAVING.any_in(start / PAGE, end.div_ceil(PAGE))
}

/// Whether all of `[at, at + len)` is there to be read in place, for as long
/// as [`crate::title_memory_reading`] is held. (What the table shows alone is
/// found committed, through the table: read in place, it would fault.)
pub fn title_memory_there(at: usize, len: usize) -> bool {
    crate::texture::committed(at as *const u8, len) && !any(at, at.saturating_add(len))
}

/// Whether the table's changes are told so that nothing read of a page before
/// all was told counts as what is there (`VICTORY_SOFT_TOLD`, on; `0`: told as
/// before, with the three holes `what_is_not_told_changed_is_what_was_read` of
/// the runtime's tests finds; A/B-able): once more when the GPU side knows
/// where else a page is seen ([`title_memory_soft_shown`]), behind who maps the
/// page elsewhere just then (the runtime's `told_mapped`), and with the pages
/// bytes are coming into marked ([`title_memory_coming`]).
pub fn soft_told() -> bool {
    crate::toggled!("VICTORY_SOFT_TOLD")
}

/// The pages bytes are coming into ([`title_memory_coming`]), each with how
/// many writes are under way, and their bits.
static COMING: std::sync::Mutex<std::collections::BTreeMap<usize, u32>> = std::sync::Mutex::new(std::collections::BTreeMap::new());
static COMING_BITS: Bits = Bits::new();

/// Bytes are being written into title memory until this goes
/// ([`title_memory_coming`]).
pub struct Coming(Vec<(usize, usize)>);

/// The runtime is about to write the bytes of the ranges `ranges` (address,
/// bytes: every address that shows them) through a view of its own, which no
/// guard sees, and tells of them once they are there. Until what this returns
/// is dropped (after that telling) a copy read there is not known to be what is
/// there ([`unchanged_since`]): it may hold half of them, and the telling comes
/// after it was read, which says nothing to who asks in between.
pub fn title_memory_coming(ranges: &[(usize, usize)]) -> Coming {
    let ranges: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.1 > 0)
        .map(|&(at, len)| (at / PAGE, at.saturating_add(len).div_ceil(PAGE)))
        .collect();
    let mut coming = COMING.lock().unwrap_or_else(|e| e.into_inner());
    for &(first, last) in &ranges {
        for page in first..last {
            *coming.entry(page).or_default() += 1;
            COMING_BITS.set(page, true);
        }
    }
    Coming(ranges)
}

impl Drop for Coming {
    fn drop(&mut self) {
        let mut coming = COMING.lock().unwrap_or_else(|e| e.into_inner());
        for &(first, last) in &self.0 {
            for page in first..last {
                if let Some(n) = coming.get_mut(&page) {
                    *n -= 1;
                    if *n == 0 {
                        coming.remove(&page);
                        COMING_BITS.set(page, false);
                    }
                }
            }
        }
    }
}

/// Whether bytes are coming into a page of `[start, end)`.
pub(crate) fn coming(start: usize, end: usize) -> bool {
    COMING_BITS.any_in(start / PAGE, end.div_ceil(PAGE))
}

/// Since the start: uploads of textures that read their memory while bytes
/// were coming into pages of it, and looks of the texture pass that waited for
/// that (`VICTORY_COMING_WAITS`).
pub(crate) static COMING_READ: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// An upload reads `[at, at + len)`: counted if bytes are coming there.
pub(crate) fn read_coming(at: usize, len: usize) {
    if coming(at, at.saturating_add(len)) {
        let n = COMING_READ[0].fetch_add(1, Ordering::Relaxed);
        if n < 24 {
            tracing::info!(
                at = format_args!("{at:#x}"),
                bytes = len,
                "a texture read for its upload while bytes were coming into pages of its memory (VICTORY_COMING_WAITS)"
            );
        }
    }
}

/// Whether the texture pass leaves a texture whose memory bytes are coming into
/// for a later look, half a second at most, as one not all mapped
/// (`VICTORY_COMING_WAITS=1`; off).
pub(crate) fn coming_waits() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_COMING_WAITS") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_COMING_WAITS"))
}

/// A fault had the runtime map `[at, at + len)` (whole pages), a view of
/// the physical bytes `[offset, offset + len)` of `section`: ordinary view
/// memory from now on, writable and not guarded, so the same bytes guarded
/// at another view are looked at again (as for any view mapped,
/// `crate::watch::views_mapped`), what the guards noted of the address while
/// nothing was mapped there no longer holds, and the table's other pages of
/// the same physical pages see what is written here ([`Seen::Opening`]).
/// Called from the fault's handling.
pub fn title_memory_soft_mapped(at: usize, len: usize, section: usize, offset: u64) {
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        SOFT.set(page, false);
    }
    // (The table's other pages of these physical pages do not count this
    // address as guarded from here on: a look at them made before it did may
    // have found them quiet.)
    quiet_lost(&shown_with(at, len));
    crate::watch::views_mapped(section, offset, len);
    crate::watch::soft_page_mapped(at, len);
    unstamp(at, len);
    view_opened(at, len);
}

/// The runtime has told all there is to tell of `[at, at + len)` (whole pages),
/// which the table shows since a moment ago ([`title_memory_soft`]): which
/// physical pages they are, last ([`crate::title_memory_view`]). Changed once
/// more. Who read them in between could read the new page and yet not know
/// where else it is seen, and guarded nothing there: a write of the title's
/// through a view it has open of that page would have told nobody of what a
/// texture filled once holds (by the recheck alone, up to some seconds later).
pub fn title_memory_soft_shown(at: usize, len: usize) {
    let pages: Vec<usize> = (at / PAGE..at.saturating_add(len).div_ceil(PAGE)).filter(|&page| SOFT.get(page)).collect();
    note(&pages, Seen::Done);
}

/// Bytes of title memory `[at, at + len)` were written and are there (the
/// kernel's, DirectStorage's, a store done beside a guard, a landing of
/// ours), or are about to be with the guards there opened: the table's pages
/// there and those showing the same physical pages elsewhere,
/// [`Seen::Done`].
pub(crate) fn bytes_changed(at: usize, len: usize) {
    if !ANY.load(Ordering::Acquire) || len == 0 {
        return;
    }
    let pages = shown_with(at, len);
    COUNTS[3].fetch_add(pages.len() as u64, Ordering::Relaxed);
    note(&pages, Seen::Done);
}

/// A view at `[at, at + len)` (not the table's) was opened for writing: a
/// write faulted on a guard set on behalf of the table's pages that show its
/// physical pages, or the kernel is about to write it. [`Seen::Opening`] for
/// those table pages.
pub(crate) fn view_opened(at: usize, len: usize) {
    if !ANY.load(Ordering::Acquire) || len == 0 {
        return;
    }
    let pages = shown_with(at, len);
    COUNTS[4].fetch_add(pages.len() as u64, Ordering::Relaxed);
    // Not quiet any more, before anyone finds them among those waiting
    // (what finds them waiting looks at them, and must not find them quiet).
    quiet_lost(&pages);
    note(&pages, Seen::Opening);
}

/// Of title memory `[at, at + len)` (a texture's): how many of its 64 KiB
/// pages the table shows, and the frame of the newest stamp among them.
pub(crate) fn texture_pages(at: usize, len: usize) -> (usize, Option<u64>) {
    if !ANY.load(Ordering::Acquire) || len == 0 {
        return (0, None);
    }
    let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
    let shown = (first..last).filter(|&page| SOFT.get(page)).count();
    let newest = STAMP_FRAMES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .range(first..last)
        .map(|(_, &frame)| frame)
        .max();
    (shown, newest)
}

/// Whether the table shows every page of `[at, at + len)`, none of them
/// waits to be looked at ([`PENDING`]), and none was changed since the
/// asking `asked` ([`crate::watch::next_asking`]) was numbered: what was read
/// there with that number taken before is what is there. False of memory the
/// table does not show (nothing here tells of its changes).
pub(crate) fn unchanged_since(at: usize, len: usize, asked: u64) -> bool {
    let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
    if asked == 0 || len == 0 || !all(at, at.saturating_add(len)) || WAITING.any_in(first, last) || COMING_BITS.any_in(first, last) {
        return false;
    }
    if newest_in(first, last).is_some_and(|newest| newest <= asked) {
        return true;
    }
    let stamps = STAMPS.read().unwrap_or_else(|e| e.into_inner());
    let mut pages = 0;
    stamps.range(first..last).all(|(_, &stamp)| {
        pages += 1;
        stamp <= asked
    }) && pages == last - first
}

/// Whether a page of `[start, end)` is shown by the table.
pub(crate) fn any(start: usize, end: usize) -> bool {
    ANY.load(Ordering::Acquire)
        && if bits_first() {
            SOFT.any_in(start / PAGE, end.div_ceil(PAGE))
        } else {
            (start / PAGE..end.div_ceil(PAGE)).any(|page| SOFT.get(page))
        }
}

/// Whether every page of `[start, end)` is shown by the table.
pub(crate) fn all(start: usize, end: usize) -> bool {
    ANY.load(Ordering::Acquire)
        && end > start
        && if bits_first() {
            SOFT.all_in(start / PAGE, end.div_ceil(PAGE))
        } else {
            (start / PAGE..end.div_ceil(PAGE)).all(|page| SOFT.get(page))
        }
}

/// Whether the table shows a page of `[start, end)` (it has a stamp): the
/// guards' quick answers ("nothing new" from their bits and notes) do not
/// know of its changes, which only [`writes`] and [`merge`] answer with.
pub(crate) fn involved(start: usize, end: usize) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // (The bit is set as the stamp is put in and cleared as it goes, both
    // with the lock held: none set, no stamp was there at that moment.)
    ANY.load(Ordering::Acquire)
        && end > start
        && if bits_first() && last - first <= BITS_MOST {
            STAMPED.any_in(first, last)
        } else {
            STAMPS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .range(first..last)
                .next()
                .is_some()
        }
}

/// Per bucket of 256 KiB of addresses (direct-mapped): a number at or above
/// the newest stamp of any page in it. Raised before a stamp goes in, never
/// lowered (a page that left the table leaves it high, which is only looser).
static STAMP_NEWEST: [AtomicU64; 1 << 18] = [const { AtomicU64::new(0) }; 1 << 18];
const STAMP_NEWEST_SHIFT: u32 = 2;
/// Ranges of more pages than this are not looked at by [`newest_in`].
const STAMP_NEWEST_MOST: usize = 1 << 12;

/// A number at or above the newest stamp of pages `[first, last)`; `None` if
/// the range is too long to look at.
pub(crate) fn newest_in(first: usize, last: usize) -> Option<u64> {
    if first >= last {
        return Some(0);
    }
    if last - first > STAMP_NEWEST_MOST {
        return None;
    }
    Some(
        (first >> STAMP_NEWEST_SHIFT..=(last - 1) >> STAMP_NEWEST_SHIFT)
            .map(|k| STAMP_NEWEST[k % STAMP_NEWEST.len()].load(Ordering::Acquire))
            .max()
            .unwrap_or(0),
    )
}

/// Of the 64 pages of word `word`, the table's that need nothing looked at
/// ([`QUIET`]) or told (none of them waits, [`PENDING`]): what an asking
/// about them says is their stamps, and nothing is to be done. (The quiet
/// bit first: who notes a page quiet saw its view guarded, after what made
/// it waiting was settled or after the notice that did was seen; a page
/// found quiet and not waiting has been looked at since every notice of it.)
pub(crate) fn settled_word(word: usize) -> u64 {
    let quiet = SOFT.word(word) & QUIET.word(word);
    if quiet == 0 || every_time() {
        return 0;
    }
    quiet & !WAITING.word(word)
}

/// The stamp of `page` (a page number), if the table shows it.
pub(crate) fn stamp_of(page: usize) -> Option<u64> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    STAMPS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&page)
        .copied()
}

/// The other views of the table's pages in `[start, end)` are made read-only
/// (`crate::watch::guard_soft_aliases`), and each table page answered: one a
/// view of which was open until now is [`Seen::Done`] (unless `told` is
/// false: stamped, the texture pass not told), one a view of which cannot
/// be guarded now is [`Seen::Open`]. (Both stamped already, by the asking,
/// before it let go of the guards: only what [`note`] does besides is left.)
/// A page waiting since a view of it was opened ([`PENDING`]) whose views
/// are all read-only now, though not by this asking (another guarded the
/// view again: an asking about the view's own memory), is [`Seen::Done`]
/// too, stamped here: what came through the view while it was open is
/// taken now.
fn guard_views(start: usize, end: usize, told: bool) {
    // (Before the views are guarded: see [`waiting`].)
    let waiting = waiting(start / PAGE, end.div_ceil(PAGE));
    let (mut done, mut open) = (Vec::new(), Vec::new());
    for (page, opened, covered) in crate::watch::guard_soft_aliases(start, end) {
        if opened {
            done.push(page / PAGE);
        }
        if !covered {
            open.push(page / PAGE);
        }
    }
    let guarded_by_another: Vec<usize> = waiting
        .iter()
        .map(|w| w.0)
        .filter(|page| SOFT.get(*page) && !done.contains(page) && !open.contains(page))
        .collect();
    if told {
        note(&guarded_by_another, Seen::Done);
        note_stamped(&done, Seen::Done);
    } else {
        stamp(&guarded_by_another);
    }
    note_stamped(&open, Seen::Open);
    settle(&waiting, |page| open.contains(&page));
}

/// Before an answer about `[start, end)` ([`writes`], [`before_merge`]):
/// [`guard_views`], told.
fn guard_elsewhere(start: usize, end: usize) {
    if every_time() {
        let pages: Vec<usize> = (start / PAGE..end.div_ceil(PAGE))
            .filter(|&page| SOFT.get(page))
            .collect();
        note(&pages, Seen::Done);
        return;
    }
    guard_views(start, end, true);
}

/// A texture picked by index is filled from title memory `[start, end)`
/// now, once (`texture.rs` `once`: no asking, no guard of its own memory):
/// [`guard_views`] all the same, so that writes through the title's pool
/// make it due again. A view open until now is not told to the texture pass:
/// the texture is filled after this, and would be uploaded twice.
pub(crate) fn guard_for_upload(start: usize, end: usize) {
    if !any(start, end) || every_time() {
        return;
    }
    guard_views(start, end, false);
}

/// Once a frame, from the texture pass before it takes the runtime's notices:
/// the [`PENDING`] pages' other views are made read-only again. A page one of
/// whose views was open is [`Seen::Done`]; one whose view still cannot be
/// guarded is too (told once a frame: the title is writing it, and a texture
/// there is uploaded again as it is written) and stays in the set; one whose
/// views were all read-only already (another asking guarded them again since
/// one was opened) is too, stamped here, and leaves it.
pub(crate) fn each_frame() {
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    if !ANY.load(Ordering::Acquire) {
        return;
    }
    let frame = crate::frame::current();
    if LAST.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    look_again();
}

/// For the runtime's tests: the number of an asking made now, to read `[at,
/// at + len)` after it as an upload does ([`guard_for_upload`]), with what a
/// frame's look at the table's pages does ([`each_frame`]) first if `look`.
pub fn title_memory_asking(at: usize, len: usize, look: bool) -> u64 {
    if look {
        look_again();
    }
    let asked = crate::watch::next_asking();
    guard_for_upload(at, at.saturating_add(len));
    asked
}

/// For the runtime's tests: [`unchanged_since`].
pub fn title_memory_unchanged(at: usize, len: usize, asked: u64) -> bool {
    unchanged_since(at, len, asked)
}

/// [`each_frame`]'s work, whatever the frame.
fn look_again() {
    // (Left in the set until stamped: see [`settle`].)
    let waiting = waiting(0, usize::MAX);
    if waiting.is_empty() {
        return;
    }
    let (mut done, mut guarded_by_another, mut still) = (Vec::new(), Vec::new(), Vec::new());
    for &(page, _) in waiting.iter().filter(|w| SOFT.get(w.0)) {
        let at = page * PAGE;
        let answered = crate::watch::guard_soft_aliases(at, at + PAGE);
        if answered.is_empty() {
            guarded_by_another.push(page);
            continue;
        }
        done.push(page);
        if answered.iter().any(|a| !a.2) {
            still.push(page);
        }
    }
    note(&guarded_by_another, Seen::Done);
    note_stamped(&done, Seen::Done);
    // (`still` in page order, as `waiting` is.)
    settle(&waiting, |page| still.binary_search(&page).is_ok());
}

/// Diagnostic (`VICTORY_SOFT_EVERY_TIME=1`; off by default): every page the
/// table shows is taken as changed at every asking about it, so that the
/// GPU side's copies of it are taken again each time they are refreshed.
/// If what is missing comes back with it, a change of such a page is not
/// told somewhere; if not, what is missing is not a stale copy of it.
fn every_time() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_SOFT_EVERY_TIME").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "the table's pages are taken as changed at every asking (VICTORY_SOFT_EVERY_TIME=1, a diagnostic)"
            );
        }
        on
    })
}

/// As `crate::watch::writes`, for a range all of whose pages the table
/// shows: a fresh asking number and the pages changed since tracking began
/// with the asking that stamped each. `None` if a page is not the table's.
pub(crate) fn writes(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    if !all(start, end) {
        return None;
    }
    guard_elsewhere(start, end);
    let now = crate::watch::next_asking();
    let stamps = STAMPS.read().unwrap_or_else(|e| e.into_inner());
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let mut written = Vec::new();
    for (&page, &w) in stamps.range(first..last) {
        crate::watch::put_note(&mut written, (page, w), first, last);
    }
    Some((now, written))
}

/// Before the guards are asked about `[start, end)`, part of which the
/// table shows ([`merge`]): its other views are guarded ([`guard_elsewhere`]).
pub(crate) fn before_merge(start: usize, end: usize) {
    if any(start, end) {
        guard_elsewhere(start, end);
    }
}

/// The guards' answer about `[start, end)`, part of which is shown
/// by the table ([`involved`]), with the table's stamps put in. A page the
/// table shows is not guarded: the guards note it absent (nothing mapped
/// there), tell it written once and never again, so its changes are the
/// stamps. `answer`: a fresh asking number, and pages with the asking that
/// last found each written, in page order.
pub(crate) fn merge(
    start: usize,
    end: usize,
    answer: (u64, Vec<(usize, u64)>),
) -> (u64, Vec<(usize, u64)>) {
    let (now, pages) = answer;
    let stamps = STAMPS.read().unwrap_or_else(|e| e.into_inner());
    let mut stamped = stamps.range(start / PAGE..end.div_ceil(PAGE)).peekable();
    if stamped.peek().is_none() {
        return (now, pages);
    }
    if !bits_first() {
        let mut all: std::collections::BTreeMap<usize, u64> = pages.into_iter().collect();
        for (&page, &w) in stamped {
            let at = all.entry(page).or_insert(0);
            *at = (*at).max(w);
        }
        return (now, all.into_iter().collect());
    }
    // Both are in page order: gone through once, side by side.
    let mut all = Vec::with_capacity(pages.len() + 64);
    let mut pages = pages.into_iter().peekable();
    for (&page, &w) in stamped {
        while let Some(before) = pages.next_if(|p| p.0 < page) {
            all.push(before);
        }
        match pages.next_if(|p| p.0 == page) {
            Some((_, at)) => all.push((page, at.max(w))),
            None => all.push((page, w)),
        }
    }
    all.extend(pages);
    (now, all)
}

/// Copies between title memory `[at, at + len)` and host memory at `host`
/// (`write`: into title memory): the pages the table shows through it, the
/// others with `plain(at, host, len)`. Whether every byte was copied; `None`
/// if no page of the range is the table's (the caller copies as before).
pub(crate) fn through(
    at: usize,
    host: *mut u8,
    len: usize,
    write: bool,
    mut plain: impl FnMut(usize, *mut u8, usize) -> bool,
) -> Option<bool> {
    let end = at.checked_add(len)?;
    if len == 0 || !any(at, end) {
        return None;
    }
    let hooks = HOOKS.get()?;
    let mut ok = true;
    // A run of pages not the table's, copied in one go.
    let mut run: Option<usize> = None;
    let batch_rw = BATCH_RW.get().copied();
    let mut piece = at;
    while piece < end {
        let next = ((piece / PAGE + 1) * PAGE).min(end);
        if SOFT.get(piece / PAGE) {
            if let Some(from) = run.take() {
                ok &= plain(from, host.wrapping_add(from - at), piece - from);
            }
            if let Some(batch_rw) = batch_rw {
                let mut soft_end = next;
                while soft_end < end && SOFT.get(soft_end / PAGE) {
                    soft_end = ((soft_end / PAGE + 1) * PAGE).min(end);
                }
                let mut pos = piece;
                let mut pages = 0u64;
                while pos < soft_end {
                    let done = batch_rw(pos, host.wrapping_add(pos - at), soft_end - pos, write);
                    if done > 0 {
                        pages += ((pos + done - 1) / PAGE - pos / PAGE + 1) as u64;
                        if write {
                            bytes_changed(pos, done);
                        }
                        pos += done;
                    }
                    if pos < soft_end {
                        // Not the table's any more (unmapped meanwhile): fall back for this page.
                        let next_p = ((pos / PAGE + 1) * PAGE).min(soft_end);
                        ok &= plain(pos, host.wrapping_add(pos - at), next_p - pos);
                        pages += 1;
                        pos = next_p;
                    }
                }
                COUNTS[usize::from(write)].fetch_add(pages, Ordering::Relaxed);
                piece = soft_end;
                continue;
            }
            let host_at = host.wrapping_add(piece - at);
            let done = (hooks.read_write)(piece, host_at, next - piece, write);
            if !done {
                // Not the table's any more (unmapped meanwhile): as a page
                // that is not there.
                ok &= plain(piece, host_at, next - piece);
            } else if write {
                // Our own write, there now: this page and the others showing
                // its physical page.
                bytes_changed(piece, next - piece);
            }
            COUNTS[usize::from(write)].fetch_add(1, Ordering::Relaxed);
        } else if run.is_none() {
            run = Some(piece);
        }
        piece = next;
    }
    if let Some(from) = run {
        ok &= plain(from, host.wrapping_add(from - at), end - from);
    }
    Some(ok)
}

/// An access to `at` faulted (`write`: a write): whether the runtime mapped
/// the page its table shows there, so that the access can be made again.
/// Called first by the guards' handler.
pub(crate) fn fault(at: usize, write: bool, pc: usize) -> bool {
    if !ANY.load(Ordering::Acquire) {
        return false;
    }
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    let done = (hooks.fault)(at, write, pc);
    if done {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_and_stamps_follow_the_table() {
        let _one = crate::watch::one_test_at_a_time();
        // Far from any real memory (and from the GPU-only test's, at 0x7e00...).
        let base = 0x7c00_0000_0000usize;
        assert!(!any(base, base + 4 * PAGE));
        title_memory_soft(base + PAGE, 2 * PAGE, true);
        assert!(any(base, base + 2 * PAGE));
        assert!(!all(base, base + 2 * PAGE));
        assert!(all(base + PAGE, base + 3 * PAGE));
        let (first, written) = writes(base + PAGE, base + 3 * PAGE).expect("all the table's");
        assert_eq!(written.len(), 2);
        assert!(written.iter().all(|&(_, w)| w < first));
        // Nothing new: nothing past the asking.
        let (second, again) = writes(base + PAGE, base + 3 * PAGE).unwrap();
        assert!(again.iter().all(|&(_, w)| w <= second));
        bytes_changed(base + 2 * PAGE, 1);
        let (_, after) = writes(base + PAGE, base + 3 * PAGE).unwrap();
        assert!(
            after
                .iter()
                .any(|&(page, w)| page == (base + 2 * PAGE) / PAGE && w > second)
        );
        title_memory_soft(base + PAGE, 2 * PAGE, false);
        assert!(!any(base, base + 4 * PAGE));
        assert!(writes(base + PAGE, base + 3 * PAGE).is_none());
    }

    /// Held by the tests that look at [`PENDING`] and call [`look_again`],
    /// which takes every page out of the set and puts back those it cannot
    /// guard yet: run beside each other, one test's page was out of the set,
    /// or guarded and told by the other test's look, when it asserted.
    static LOOKS_AGAIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A table of our own: the page's bytes by its address.
    static FAKE: std::sync::Mutex<Option<std::collections::HashMap<usize, Vec<u8>>>> =
        std::sync::Mutex::new(None);

    fn fake_read_write(title: usize, host: *mut u8, len: usize, write: bool) -> bool {
        let mut fake = FAKE.lock().unwrap();
        let Some(page) = fake
            .get_or_insert_with(Default::default)
            .get_mut(&(title - title % PAGE))
        else {
            return false;
        };
        let within = title % PAGE;
        // SAFETY: the caller's `len` bytes.
        let host = unsafe { std::slice::from_raw_parts_mut(host, len) };
        if write {
            page[within..within + len].copy_from_slice(host);
        } else {
            host.copy_from_slice(&page[within..within + len]);
        }
        true
    }

    fn fake_fault(_: usize, _: bool, _: usize) -> bool {
        false
    }

    /// A copy of title memory that holds a real hole (nothing mapped, and
    /// not the table's) beside pages the table shows: the bulk read fails on
    /// the hole and the copy goes on region by region (`host::read_sparse`).
    /// The table's pages lie in reserved memory too, and must be read
    /// through it, not taken for holes and filled with zeros (window copies
    /// of the heap held zeros for streamed pages until the next change of
    /// mapping: the ground and the body missing, play-20261127-232330).
    #[test]
    fn a_copy_around_a_hole_reads_the_table_pages_beside_it() {
        let _one = crate::watch::one_test_at_a_time();
        use windows_sys::Win32::System::Memory::{
            MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // Four pages reserved: a hole, two the table shows, a hole.
        // SAFETY: a plain reservation of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0);
        for (k, byte) in [(1, 3u8), (2, 4u8)] {
            FAKE.lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(base + k * PAGE, vec![byte; PAGE]);
            title_memory_soft(base + k * PAGE, PAGE, true);
        }
        let mut out = vec![0xffu8; 4 * PAGE];
        crate::host::copy_mapped(out.as_mut_ptr(), base as *const u8, 4 * PAGE, false);
        assert!(
            out[..PAGE].iter().all(|&b| b == 0),
            "the hole reads as zeros"
        );
        assert!(
            out[PAGE..2 * PAGE].iter().all(|&b| b == 3),
            "a table page beside a hole is read through the table"
        );
        assert!(out[2 * PAGE..3 * PAGE].iter().all(|&b| b == 4));
        assert!(out[3 * PAGE..].iter().all(|&b| b == 0));
        for k in [1, 2] {
            title_memory_soft(base + k * PAGE, PAGE, false);
        }
        // SAFETY: our reservation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The kernel's copies of title memory (`crate::host`) read and write
    /// pages the table shows through it, and the others as before, in one
    /// call; the guards' questions about such pages are answered from the
    /// table's stamps.
    #[test]
    fn copies_of_title_memory_go_through_the_table() {
        let _one = crate::watch::one_test_at_a_time();
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // Three pages: the first committed, the next two only reserved (the
        // table shows the middle one).
        // SAFETY: plain reservations of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 3 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(base, 0);
        // SAFETY: inside the reservation.
        assert!(
            !unsafe { VirtualAlloc(base as *const _, PAGE, MEM_COMMIT, PAGE_READWRITE) }.is_null()
        );
        // SAFETY: committed just now.
        unsafe { (base as *mut u8).write_bytes(1, PAGE) };
        FAKE.lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(base + PAGE, vec![2; PAGE]);
        title_memory_soft(base + PAGE, PAGE, true);
        let mut out = vec![0u8; 2 * PAGE];
        assert!(crate::host::read_into(
            (base + PAGE / 2) as *const u8,
            &mut out[..PAGE]
        ));
        assert!(
            out[..PAGE / 2].iter().all(|&b| b == 1) && out[PAGE / 2..PAGE].iter().all(|&b| b == 2)
        );
        // The third page is not there: not all read.
        assert!(!crate::host::read_into(
            (base + PAGE) as *const u8,
            &mut out
        ));
        // Written through the table, and the committed page in place.
        let bytes = vec![7u8; PAGE];
        crate::host::write_mapped((base + PAGE / 2) as *mut u8, bytes.as_ptr(), PAGE);
        // SAFETY: committed.
        assert_eq!(unsafe { ((base + PAGE - 1) as *const u8).read() }, 7);
        assert_eq!(
            FAKE.lock().unwrap().as_ref().unwrap()[&(base + PAGE)][PAGE / 2 - 1],
            7
        );
        assert_eq!(
            FAKE.lock().unwrap().as_ref().unwrap()[&(base + PAGE)][PAGE / 2],
            2
        );
        // The guards' question: the table's stamps.
        let (asked, _) =
            crate::watch::writes(base + PAGE, base + 2 * PAGE, true).expect("the table's");
        let (_, again) = crate::watch::writes(base + PAGE, base + 2 * PAGE, true).unwrap();
        assert!(again.iter().all(|&(_, w)| w <= asked), "nothing new");
        crate::watch::writing(base + PAGE + 8, 8);
        let (_, after) = crate::watch::writes(base + PAGE, base + 2 * PAGE, true).unwrap();
        assert!(after.iter().any(|&(_, w)| w > asked), "a notice stamps it");
        title_memory_soft(base + PAGE, PAGE, false);
        // SAFETY: our reservation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The title's page pool is a view of the physical pages its page-mapping
    /// copies put in its tiled heap, which the table shows there. What is
    /// written through the pool (by the title's processor, which faults on a
    /// guard of the pool's page set on the table page's behalf, or told: a
    /// read into the pool) is a change of the table's page at the heap: the
    /// GPU side's copies of the heap take it again, also where the table
    /// shows only part of what they ask about, and the guards' quick answers
    /// ("nothing new") leave such memory to them.
    ///
    /// Before: nothing guarded the pool for a table page (the table page is
    /// never guarded itself, and `cover` starts from guarded blocks), and a
    /// notice of a write at the pool stamped only table pages at the pool:
    /// the heap's copies kept what the page held when they first took it
    /// (streamed vertex data, broken characters and black screens, run
    /// play-20261127-214907).
    #[test]
    fn writes_through_the_pool_are_changes_of_the_table_pages_that_show_its_pages() {
        let _one = crate::watch::one_test_at_a_time();
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // Two physical pages; the pool: a view of both; the heap: two pages
        // reserved, the first of which the table shows (the pool's first
        // page), the second nothing.
        // SAFETY: a pagefile-backed section of our own.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * PAGE) as u32,
                std::ptr::null(),
            )
        };
        assert!(!section.is_null());
        // SAFETY: the whole of it.
        let pool = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE) }.Value as usize;
        assert_ne!(pool, 0);
        // SAFETY: a plain reservation of our own.
        let heap = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) }
            as usize;
        assert_ne!(heap, 0);
        // As the runtime tells it (`xmem`'s `map` and `soft::apply`).
        crate::inplace::title_memory_view(pool, 2 * PAGE, section as usize, 0);
        FAKE.lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(heap, vec![0; PAGE]);
        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGE);
        crate::inplace::title_memory_view(heap, PAGE, section as usize, 0);
        let page = heap / PAGE;
        // (What the texture pass's warning says of the texture's pages.)
        let (shown, changed_at) = texture_pages(heap, 2 * PAGE);
        assert_eq!(shown, 1);
        assert!(changed_at.is_some_and(|at| at <= crate::frame::current()));
        let newer = |answer: &(u64, Vec<(usize, u64)>), than: u64| {
            answer.1.iter().any(|&(p, w)| p == page && w > than)
        };

        // A copy of the heap's table page takes it.
        let first = crate::watch::writes(heap, heap + PAGE, true).expect("the table's");
        let again = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(!newer(&again, first.0), "nothing new");
        // The title's processor writes the pool's page: a fault, the pool's
        // guard opened, the heap's page stamped.
        // SAFETY: the pool is mapped read-write (read-only for the moment by
        // a guard of ours, which the fault opens).
        unsafe { (pool as *mut u64).write_volatile(0x5eed) };
        let after = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(
            newer(&after, again.0),
            "a write through the pool is a change of the heap's page"
        );
        // A read into the pool, told: the same.
        crate::watch::writing(pool + 64, 8);
        let told = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(
            newer(&told, after.0),
            "a told write at the pool stamps the heap's page"
        );

        // A copy that holds the table page and a page the table does not
        // show: the guards answer for the other, the table's stamps for it.
        let mixed = crate::watch::writes(heap, heap + 2 * PAGE, true).expect("view memory");
        let quiet = crate::watch::writes(heap, heap + 2 * PAGE, true).unwrap();
        assert!(!newer(&quiet, mixed.0), "nothing new");
        // SAFETY: as above.
        unsafe { (pool as *mut u64).add(1).write_volatile(0xfeed) };
        let changed = crate::watch::writes(heap, heap + 2 * PAGE, true).unwrap();
        assert!(
            newer(&changed, quiet.0),
            "the table's page in a copy of more is taken again"
        );
        // A page taken before and changed since is taken whole.
        assert_eq!(
            crate::watch::parts_written(&[(page, quiet.0)]),
            vec![u16::MAX]
        );
        // The quick answers do not speak for it.
        assert_eq!(
            crate::watch::nothing_new_quick(heap, heap + 2 * PAGE, u64::MAX),
            Some(false)
        );
        assert!(!crate::watch::nothing_new(
            heap,
            heap + 2 * PAGE,
            page,
            &[u64::MAX, u64::MAX],
            u64::MAX
        ));
        assert!(crate::watch::asked(heap, heap + PAGE).is_none());

        // The pool's page open across an asking (here the kernel writes it,
        // and the guards leave it alone; a page that rests after a fault is
        // the same), written meanwhile with nothing faulting, and guarded
        // again at the next asking: the table's page is taken again then.
        // (Before, only the first write's fault stamped it: run
        // play-20261127-225017, VICTORY_REFRESH_CHECK=1, windows of the heap
        // stale three refreshes in a row.)
        let kernel = crate::watch::kernel_writing(pool, 8);
        let open = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        // SAFETY: mapped read-write, and open while the kernel writes it.
        unsafe { (pool as *mut u64).add(2).write_volatile(0xbeef) };
        drop(kernel);
        let guarded = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(
            newer(&guarded, open.0),
            "what came through a view while it was open is taken when it is guarded again"
        );
        let calm = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(!newer(&calm, guarded.0), "and nothing new after that");

        // Which of those also tell the textures there (`tell_textures`): a
        // view open until now, guarded again, yes; one that only cannot be
        // guarded for the moment, not at every asking.
        assert!(
            crate::watch::guard_soft_aliases(heap, heap + PAGE).is_empty(),
            "guarded since"
        );
        let kernel = crate::watch::kernel_writing(pool, 8);
        assert_eq!(
            crate::watch::guard_soft_aliases(heap, heap + PAGE),
            vec![(heap, false, false)]
        );
        // An asking while the view cannot be guarded leaves the page to be
        // looked at again once a frame, whether anyone asks or not (a
        // texture picked by index asks nothing after its upload); then,
        // guarded, it is stamped and told, and leaves the set.
        let asked = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(PENDING.lock().unwrap().contains_key(&page));
        drop(kernel);
        look_again();
        assert!(
            stamp_of(page).is_some_and(|w| w > asked.0),
            "told once guarded"
        );
        assert!(!PENDING.lock().unwrap().contains_key(&page));
        assert!(crate::watch::guard_soft_aliases(heap, heap + PAGE).is_empty());

        crate::watch::title_memory_unmapping(heap, 2 * PAGE);
        title_memory_soft(heap, PAGE, false);
        crate::watch::title_memory_unmapping(pool, 2 * PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
    }

    /// Threads that write the pool's pages (faulting on the guards set there
    /// on the table pages' behalf) and ask about the heap's table pages at
    /// the same time, some under renderer port #6 and some not, some the
    /// quick way (`VICTORY_SOFT_GUARD_QUICK`) and some as before: whoever
    /// wrote a page before asking is told of that write, by its own asking
    /// or by one that guarded the pool again after it. (The quick way takes
    /// no claim of a view it finds guarded already; a fault opening it beside
    /// the look must still reach the next asking.) Some askings about the
    /// pool's own memory come between, which guard it again for its own
    /// copies and stamp nothing of the table
    /// (`writes_through_a_view_another_asking_guarded_again_are_still_taken`):
    /// then the pending set is the only record of the write, and the frame's
    /// look, which runs beside on a thread of its own, must not lose it.
    /// (It failed 5 runs in 40 once that came in: another test emptied the
    /// whole set, the stress test's pages with its own. Each test now takes
    /// out only its own page.)
    #[test]
    fn no_write_through_the_pool_is_lost_between_askers() {
        let _one = crate::watch::one_test_at_a_time();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        const PAGES: usize = 8;
        const THREADS: usize = 8;
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // SAFETY: a pagefile-backed section of our own, a view of all of it
        // (the pool) and a reservation (the heap the table shows it at).
        let (section, pool, heap) = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let pool = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
            let heap =
                VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(pool != 0 && heap != 0);
            (section, pool, heap)
        };
        crate::inplace::title_memory_view(pool, PAGES * PAGE, section as usize, 0);
        for k in 0..PAGES {
            FAKE.lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(heap + k * PAGE, vec![0; PAGE]);
        }
        crate::watch::title_memory_unmapping(heap, PAGES * PAGE);
        title_memory_soft(heap, PAGES * PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGES * PAGE);
        crate::inplace::title_memory_view(heap, PAGES * PAGE, section as usize, 0);
        // The frame's look ([`each_frame`], the texture pass's thread) runs
        // beside the askers here, all the time; no other test's runs beside
        // (they take the set's pages out and put them back as they assert).
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        for mode in [2u8, 3, 1, 0] {
            let writing = std::sync::atomic::AtomicUsize::new(THREADS);
            let writing = &writing;
            std::thread::scope(|s| {
                s.spawn(move || {
                    while writing.load(Ordering::Acquire) > 0 {
                        look_again();
                        std::thread::yield_now();
                    }
                });
                for t in 0..THREADS {
                    s.spawn(move || {
                        struct Done<'a>(&'a std::sync::atomic::AtomicUsize);
                        impl Drop for Done<'_> {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, Ordering::Release);
                            }
                        }
                        let _done = Done(writing);
                        crate::watch::PORT_GUARD_IN_TEST.set(t % 2 == 1);
                        // 0: all quick, with no lock first; 1: every other
                        // thread as before, and of the quick ones every
                        // other under the lock; 2: all as before; 3: all
                        // quick, under the lock.
                        crate::watch::SOFT_QUICK_OFF_IN_TEST
                            .set(mode == 2 || mode == 1 && t % 4 < 2);
                        crate::watch::SOFT_FREE_OFF_IN_TEST
                            .set(mode == 3 || mode == 1 && t % 8 >= 6);
                        // Of the quick ones with no lock, some skipping the
                        // pages noted quiet, some looking at each.
                        crate::watch::SOFT_QUIET_OFF_IN_TEST.set(mode == 0 && t % 3 == 0);
                        let mut last = [0u64; PAGES];
                        let mut seed = t as u64 * 7919 + u64::from(mode) * 104_729 + 1;
                        let mut next = |n: usize| {
                            seed = seed
                                .wrapping_mul(6364136223846793005)
                                .wrapping_add(1442695040888963407);
                            (seed >> 33) as usize % n
                        };
                        for _ in 0..400 {
                            let page = next(PAGES);
                            let from = page - next(page.min(3) + 1);
                            let to = page + 1 + next((PAGES - page).min(3));
                            // SAFETY: the pool is mapped read-write (read-only
                            // by a guard of ours at times, which the fault
                            // opens); each thread its own word.
                            unsafe {
                                ((pool + page * PAGE + t * 8) as *mut u64).write_volatile(1)
                            };
                            // (The page was taken whole at asking `last`.)
                            assert_ne!(
                                crate::watch::nothing_new_quick(
                                    heap + page * PAGE,
                                    heap + (page + 1) * PAGE,
                                    last[page]
                                ),
                                Some(true),
                                "mode {mode}, page {page}"
                            );
                            // At times an ordinary asking about the pool's own
                            // memory comes between, which guards the views
                            // again knowing nothing of the table.
                            if next(4) == 0 {
                                let _ = crate::watch::writes(
                                    pool + from * PAGE,
                                    pool + to * PAGE,
                                    true,
                                );
                            }
                            let (now, written) =
                                crate::watch::writes(heap + from * PAGE, heap + to * PAGE, true)
                                    .expect("the table's");
                            let number = written
                                .iter()
                                .find(|w| w.0 == heap / PAGE + page)
                                .map_or(0, |w| w.1);
                            assert!(
                                number > last[page],
                                "mode {mode}, page {page}: {number} is not after {}",
                                last[page]
                            );
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                        }
                    });
                }
            });
        }
        crate::watch::title_memory_unmapping(heap, PAGES * PAGE);
        title_memory_soft(heap, PAGES * PAGE, false);
        crate::watch::title_memory_unmapping(pool, PAGES * PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
    }

    /// Files read into the pool (the kernel writes it) beside askings about
    /// the table's pages, which guard the pool's on their behalf, and about
    /// the pool's own: no read meets a read-only page, and each is told to
    /// who asks about the table's page after it.
    #[test]
    fn no_read_into_the_pool_meets_a_guard() {
        use std::os::windows::fs::FileExt;
        use std::sync::atomic::AtomicUsize;
        let _one = crate::watch::one_test_at_a_time();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        const PAGES: usize = 8;
        const READERS: usize = 4;
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // SAFETY: a pagefile-backed section of our own, a view of all of it
        // (the pool) and a reservation (the heap the table shows it at).
        let (section, pool, heap) = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let pool = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
            let heap =
                VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(pool != 0 && heap != 0);
            (section, pool, heap)
        };
        crate::watch::title_memory_remapped(pool, PAGES * PAGE);
        crate::inplace::title_memory_view(pool, PAGES * PAGE, section as usize, 0);
        for k in 0..PAGES {
            FAKE.lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(heap + k * PAGE, vec![0; PAGE]);
        }
        crate::watch::title_memory_unmapping(heap, PAGES * PAGE);
        title_memory_soft(heap, PAGES * PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGES * PAGE);
        crate::inplace::title_memory_view(heap, PAGES * PAGE, section as usize, 0);
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        let (met, reads, left) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(READERS));
        let (met, reads, left) = (&met, &reads, &left);
        struct Done<'a>(&'a AtomicUsize);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let rng = |seed: u64| {
            let mut seed = seed * 7919 + 1;
            move |n: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize % n
            }
        };
        std::thread::scope(|s| {
            s.spawn(move || {
                crate::watch::PORT_GUARD_IN_TEST.set(true);
                while left.load(Ordering::SeqCst) != 0 {
                    look_again();
                    std::thread::yield_now();
                }
            });
            for t in 0..4usize {
                let mut next = rng(100 + t as u64);
                s.spawn(move || {
                    crate::watch::PORT_GUARD_IN_TEST.set(true);
                    while left.load(Ordering::SeqCst) != 0 {
                        let at = if t == 0 { pool } else { heap };
                        let from = next(PAGES);
                        let to = from + 1 + next(PAGES - from);
                        assert!(crate::watch::writes(at + from * PAGE, at + to * PAGE, true).is_some());
                        if t == 3 {
                            // SAFETY: the pool's, this thread's own word; a
                            // guard there is opened by the fault.
                            unsafe { ((pool + from * PAGE) as *mut u64).write_volatile(1) };
                        }
                    }
                });
            }
            for t in 0..READERS {
                let mut next = rng(t as u64);
                s.spawn(move || {
                    let _done = Done(left);
                    crate::watch::PORT_GUARD_IN_TEST.set(true);
                    let mut file = tempfile::tempfile().unwrap();
                    std::io::Write::write_all(&mut file, &[7; 64]).unwrap();
                    let mut last = [0u64; PAGES];
                    for _ in 0..3000 {
                        let page = next(PAGES);
                        let into = pool + page * PAGE + 4096 * (t + 1);
                        {
                            let _writing = crate::watch::kernel_writing(into, 64);
                            reads.fetch_add(1, Ordering::SeqCst);
                            // SAFETY: the pool's, this thread's alone.
                            let out = unsafe { std::slice::from_raw_parts_mut(into as *mut u8, 64) };
                            if file.seek_read(out, 0).is_err() {
                                met.fetch_add(1, Ordering::SeqCst);
                                continue;
                            }
                        }
                        let (now, written) =
                            crate::watch::writes(heap + page * PAGE, heap + (page + 1) * PAGE, true).expect("the table's");
                        let number = written.iter().find(|w| w.0 == heap / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        last[page] = now;
                    }
                });
            }
        });
        crate::watch::title_memory_unmapping(heap, PAGES * PAGE);
        title_memory_soft(heap, PAGES * PAGE, false);
        crate::watch::title_memory_unmapping(pool, PAGES * PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
        println!("reads into the pool that met a guard: {met:?} of {reads:?}");
        assert_eq!(met.load(Ordering::SeqCst), 0, "of {reads:?} reads met a guard");
    }

    /// A page is noted quiet ([`QUIET`]) while every other view of its
    /// physical page is guarded, and not a moment longer: views of the same
    /// physical pages mapped (registered with the census, guarded for the
    /// table by the askings) and unmapped again all the time, on several
    /// threads that write through the views they mapped and ask the table's
    /// page at once, beside writers of the pool, the frame's look and askers
    /// of ordinary memory. Whatever is written before an asking begins is
    /// in its answer.
    #[test]
    fn no_write_through_views_that_come_and_go_is_lost() {
        let _one = crate::watch::one_test_at_a_time();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        const PAGES: usize = 8;
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // SAFETY: a pagefile-backed section of our own, a view of all of it
        // (the pool) and a reservation (the heap the table shows it at).
        let (section, pool, heap) = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let pool = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
            let heap =
                VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(pool != 0 && heap != 0);
            (section, pool, heap)
        };
        crate::inplace::title_memory_view(pool, PAGES * PAGE, section as usize, 0);
        for k in 0..PAGES {
            FAKE.lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(heap + k * PAGE, vec![0; PAGE]);
        }
        crate::watch::title_memory_unmapping(heap, PAGES * PAGE);
        title_memory_soft(heap, PAGES * PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGES * PAGE);
        crate::inplace::title_memory_view(heap, PAGES * PAGE, section as usize, 0);
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        let done = std::sync::atomic::AtomicUsize::new(0);
        let done = &done;
        // The mappers unmap here, one at a time, as the runtime does holding
        // its lock over the change.
        static CHANGE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let section_at = section as usize;
        std::thread::scope(|s| {
            s.spawn(move || {
                while done.load(Ordering::Acquire) < 8 {
                    look_again();
                    std::thread::yield_now();
                }
            });
            // Askers of the pool's own memory, and writers of it.
            for t in 0..5usize {
                s.spawn(move || {
                    struct Done<'a>(&'a std::sync::atomic::AtomicUsize);
                    impl Drop for Done<'_> {
                        fn drop(&mut self) {
                            self.0.fetch_add(1, Ordering::Release);
                        }
                    }
                    let _done = Done(done);
                    crate::watch::PORT_GUARD_IN_TEST.set(true);
                    crate::watch::SOFT_QUIET_OFF_IN_TEST.set(t == 4);
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 17;
                    let mut next = |n: usize| {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..1500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        // SAFETY: the pool is mapped read-write (read-only by
                        // a guard of ours at times, which the fault opens);
                        // each thread its own word.
                        unsafe { ((pool + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        assert_ne!(
                            crate::watch::nothing_new_quick(heap + page * PAGE, heap + (page + 1) * PAGE, last[page]),
                            Some(true),
                            "page {page}"
                        );
                        if next(4) == 0 {
                            let _ = crate::watch::writes(pool + from * PAGE, pool + to * PAGE, true);
                        }
                        let (now, written) =
                            crate::watch::writes(heap + from * PAGE, heap + to * PAGE, true).expect("the table's");
                        let number = written.iter().find(|w| w.0 == heap / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
            // Mappers: a view of one page, written, asked about, gone again.
            for t in 0..3usize {
                s.spawn(move || {
                    struct Done<'a>(&'a std::sync::atomic::AtomicUsize);
                    impl Drop for Done<'_> {
                        fn drop(&mut self) {
                            self.0.fetch_add(1, Ordering::Release);
                        }
                    }
                    let _done = Done(done);
                    crate::watch::PORT_GUARD_IN_TEST.set(true);
                    let section = section_at;
                    let mut last = [0u64; PAGES];
                    for round in 0..250usize {
                        let page = (round * 5 + t * 3) % PAGES;
                        let at = {
                            let _change = CHANGE.lock().unwrap_or_else(|e| e.into_inner());
                            // SAFETY: a view of one page of the section.
                            let at = unsafe {
                                MapViewOfFile(section as _, FILE_MAP_WRITE, 0, (page * PAGE) as u32, PAGE).Value as usize
                            };
                            assert_ne!(at, 0);
                            crate::inplace::title_memory_view(at, PAGE, section, (page * PAGE) as u64);
                            at
                        };
                        for _ in 0..3 {
                            // SAFETY: as above (read-only by a guard of ours at
                            // times); the mapper's own word.
                            unsafe { ((at + 1024 + t * 8) as *mut u64).write_volatile(round as u64) };
                            assert_ne!(
                                crate::watch::nothing_new_quick(heap + page * PAGE, heap + (page + 1) * PAGE, last[page]),
                                Some(true),
                                "mapped, page {page}"
                            );
                            let (now, written) =
                                crate::watch::writes(heap + page * PAGE, heap + (page + 1) * PAGE, true).expect("the table's");
                            let number = written.iter().find(|w| w.0 == heap / PAGE + page).map_or(0, |w| w.1);
                            assert!(number > last[page], "mapped, page {page}: {number} is not after {}", last[page]);
                            last[page] = now;
                        }
                        let _change = CHANGE.lock().unwrap_or_else(|e| e.into_inner());
                        crate::watch::title_memory_unmapping(at, PAGE);
                        // SAFETY: mapped above, told unmapped, and nothing else
                        // uses it but a guard that then finds it gone.
                        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
                    }
                });
            }
        });
        crate::watch::title_memory_unmapping(heap, PAGES * PAGE);
        title_memory_soft(heap, PAGES * PAGE, false);
        crate::watch::title_memory_unmapping(pool, PAGES * PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
    }

    /// A table page all of whose other views are guarded is noted quiet, and
    /// askings about it answer from its bits ([`QUIET`], `VICTORY_SOFT_KNOWN`)
    /// until something changes: a write through the pool, a write we were
    /// told of, the kernel's, a view of the page mapped (also when it is shown
    /// in very many places, where the other views are not opened by the
    /// mapping), the page taken out of the table, or another table page of the
    /// same physical page mapped by a fault. Each is seen by the next look.
    #[test]
    fn a_quiet_table_page_has_nothing_new_until_something_is_written() {
        let _one = crate::watch::one_test_at_a_time();
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        crate::watch::PORT_GUARD_IN_TEST.set(true);
        // Two physical pages: the pool, a view of both; two reservations
        // (the heap, and another) the table shows the first page at.
        // SAFETY: a pagefile-backed section of our own and plain reservations.
        let (section, pool, heap, other) = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * PAGE) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let pool = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize;
            let heap = VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            let other = VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(pool != 0 && heap != 0 && other != 0);
            (section, pool, heap, other)
        };
        crate::inplace::title_memory_view(pool, 2 * PAGE, section as usize, 0);
        let shown = |at: usize| {
            FAKE.lock()
                .unwrap()
                .get_or_insert_with(Default::default)
                .insert(at, vec![0; PAGE]);
            crate::watch::title_memory_unmapping(at, PAGE);
            title_memory_soft(at, PAGE, true);
            crate::watch::title_memory_remapped(at, PAGE);
            crate::inplace::title_memory_view(at, PAGE, section as usize, 0);
        };
        shown(heap);
        shown(other);
        let page = heap / PAGE;
        let quiet = || QUIET.get(page);
        let known = |ranged| crate::watch::nothing_new_quick(heap, heap + PAGE, ranged);
        // Asked: taken as of `now`, and its views guarded (the answer of the
        // first asking may tell them opened).
        let ask = || crate::watch::writes(heap, heap + PAGE, true).expect("the table's").0;
        ask();
        let ranged = ask();
        assert!(quiet(), "guarded everywhere");
        assert_eq!(known(ranged), Some(true));
        assert_eq!(known(ranged), Some(true), "still");
        assert_eq!(known(ranged - 1), Some(true), "also as of the asking before");

        // A write through the pool.
        // SAFETY: the pool is mapped read-write (read-only by a guard of ours,
        // which the fault opens).
        unsafe { (pool as *mut u64).write_volatile(1) };
        assert!(!quiet());
        assert_eq!(known(ranged), Some(false));
        let ranged = {
            let (now, written) = crate::watch::writes(heap, heap + PAGE, true).unwrap();
            assert!(written.iter().any(|w| w.0 == page && w.1 > ranged));
            now
        };
        // (The pool's page was open when it was asked: guarded again.)
        let ranged = ranged.max(ask());
        assert!(quiet());
        assert_eq!(known(ranged), Some(true));

        // A write we were told of.
        crate::watch::writing(pool + 64, 8);
        assert_eq!(known(ranged), Some(false));
        ask();
        let ranged = ask();
        assert_eq!(known(ranged), Some(true));

        // Writes of the kernel's: it may write while we are told of it.
        let kernel = crate::watch::kernel_writing(pool, 8);
        assert_eq!(known(ranged), Some(false));
        drop(kernel);
        ask();
        let ranged = ask();
        assert_eq!(known(ranged), Some(true));

        // Another view of the page mapped: opened by it, so known of.
        // SAFETY: a view of the section's first page.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE).Value as usize };
        crate::inplace::title_memory_view(view, PAGE, section as usize, 0);
        assert_eq!(known(ranged), Some(false));
        ask();
        let ranged = ask();
        assert_eq!(known(ranged), Some(true));
        // SAFETY: mapped read-write, read-only by our guard.
        unsafe { ((view + 8) as *mut u64).write_volatile(2) };
        assert_eq!(known(ranged), Some(false));
        ask();
        let ranged = ask();
        assert_eq!(known(ranged), Some(true));
        crate::watch::title_memory_unmapping(view, PAGE);
        // SAFETY: mapped above.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
        ask();
        let ranged = ask();
        assert_eq!(known(ranged), Some(true));

        // Views past [`crate::watch::MANY_VIEWS`] are not opened by another
        // being mapped (`views_mapped` leaves them): the census alone tells.
        let mut many: Vec<usize> = Vec::new();
        for _ in 0..crate::watch::MANY_VIEWS + 4 {
            // SAFETY: as above.
            let at = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE).Value as usize };
            assert_ne!(at, 0);
            crate::inplace::title_memory_view(at, PAGE, section as usize, 0);
            many.push(at);
        }
        ask();
        let ranged = {
            let mut ranged = ask();
            for _ in 0..8 {
                ranged = ask();
                if quiet() {
                    break;
                }
            }
            assert!(quiet(), "guarded in all its places");
            ranged
        };
        // SAFETY: as above.
        let late = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE).Value as usize };
        crate::inplace::title_memory_view(late, PAGE, section as usize, 0);
        assert!(!quiet(), "a view the page's guards do not know");
        assert_eq!(known(ranged), Some(false));
        // SAFETY: mapped read-write, and not guarded yet: no fault.
        unsafe { ((late + 16) as *mut u64).write_volatile(3) };
        let answer = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(answer.1.iter().any(|w| w.0 == page && w.1 > ranged), "the write through it is told");
        many.push(late);

        for at in many {
            crate::watch::title_memory_unmapping(at, PAGE);
            // SAFETY: mapped above.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        ask();
        let ranged = ask();
        assert!(quiet() && known(ranged) == Some(true));

        // Another table page of the same physical page becomes a view of its
        // own: no longer counted as guarded.
        let offset = 0u64;
        title_memory_soft_mapped(other, PAGE, section as usize, offset);
        assert!(!SOFT.get(other / PAGE));
        assert!(!quiet(), "its other view is a plain one now");
        // (The fault mapped it: a mapping of ours stands in.)
        ask();
        let ranged = ask();
        let _ = ranged;

        // Taken out of the table and put back.
        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, false);
        assert!(!quiet());
        assert_eq!(known(ranged), Some(false), "not the table's any more, and not known by its bits");
        title_memory_soft(heap, PAGE, true);
        assert!(!quiet());
        assert_eq!(known(ranged), Some(false), "new to the table: its stamp is newer");
        title_memory_soft(heap, PAGE, false);
        title_memory_soft(other, PAGE, false);

        // Put here alone, what notes a page quiet must find it so under its
        // lock, and the page in the table.
        let far = 0x7a00_0000_0000usize / PAGE;
        note_quiet(far, || true);
        assert!(!QUIET.get(far), "not in the table");
        SOFT.set(far, true);
        note_quiet(far, || false);
        assert!(!QUIET.get(far), "not guarded");
        note_quiet(far, || true);
        assert!(QUIET.get(far));
        quiet_lost(&[far]);
        assert!(!QUIET.get(far));
        SOFT.set(far, false);

        // (The census forgets `other` too: another test's section may have
        // this one's handle.)
        crate::watch::title_memory_unmapping(heap, PAGE);
        crate::watch::title_memory_unmapping(other, PAGE);
        crate::watch::title_memory_unmapping(pool, 2 * PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: pool as *mut _ });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
            VirtualFree(other as *mut _, 0, MEM_RELEASE);
        }
        crate::watch::PORT_GUARD_IN_TEST.set(false);
    }

    /// Bits by words are what the pages say one by one, and the guards'
    /// answer put together with the stamps the same as by an ordered map.
    #[test]
    fn words_and_merged_answers_are_as_before() {
        let _one = crate::watch::one_test_at_a_time();
        static BITS: Bits = Bits::new();
        let base = 0x7b00_0000usize;
        let mut seed = 99u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..400 {
            BITS.set(base + next(1000), next(3) != 0);
            let first = base + next(1000);
            let last = first + next(300);
            let each = (first..last).any(|p| BITS.get(p));
            assert_eq!(BITS.any_in(first, last), each);
            assert_eq!(BITS.all_in(first, last), first < last && (first..last).all(|p| BITS.get(p)));
        }
        assert!(!BITS.any_in(1 << 40, 1 << 47));
        assert!(!BITS.all_in(5, 5));

        let soft = base * PAGE;
        for round in 0..20 {
            let mut pages: Vec<(usize, u64)> = Vec::new();
            let mut stamped: Vec<usize> = Vec::new();
            for k in 0..200 {
                if next(3) == 0 {
                    pages.push((base + k, 1 + next(50) as u64));
                }
                if next(4) == 0 {
                    stamped.push(base + k);
                }
            }
            {
                let mut stamps = STAMPS.write().unwrap_or_else(|e| e.into_inner());
                for &p in &stamped {
                    stamps.insert(p, 30 + round);
                }
            }
            let mut want: std::collections::BTreeMap<usize, u64> = pages.iter().copied().collect();
            for &p in &stamped {
                let at = want.entry(p).or_insert(0);
                *at = (*at).max(30 + round);
            }
            let (now, got) = merge(soft, soft + 200 * PAGE, (77, pages));
            assert_eq!(now, 77);
            assert_eq!(got, want.into_iter().collect::<Vec<_>>());
            let mut stamps = STAMPS.write().unwrap_or_else(|e| e.into_inner());
            for p in stamped {
                stamps.remove(&p);
            }
        }
    }

    /// The askings remember each table page's other address
    /// (`crate::inplace::alias_of`, `VICTORY_SOFT_GUARD_FREE`). A second view
    /// of the same physical page mapped after that is guarded at the next
    /// asking all the same, and a write through it is a change of the table's
    /// page; once it is unmapped again, the first view alone is looked at.
    /// (Had the remembered address stayed, the new view would never have been
    /// guarded, and the write through it never told.)
    #[test]
    fn a_view_mapped_after_the_table_page_was_looked_at_is_guarded_too() {
        let _one = crate::watch::one_test_at_a_time();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // SAFETY: a pagefile-backed section of our own, two views of it and
        // a reservation (the heap the table shows it at).
        let (section, pool, heap) = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PAGE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let pool = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE).Value as usize;
            let heap = VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(pool != 0 && heap != 0);
            (section, pool, heap)
        };
        crate::inplace::title_memory_view(pool, PAGE, section as usize, 0);
        FAKE.lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(heap, vec![0; PAGE]);
        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGE);
        crate::inplace::title_memory_view(heap, PAGE, section as usize, 0);
        let page = heap / PAGE;
        let newer = |answer: &(u64, Vec<(usize, u64)>), than: u64| {
            answer.1.iter().any(|&(p, w)| p == page && w > than)
        };
        assert_eq!(
            crate::inplace::alias_of(heap),
            crate::inplace::Alias::One(pool)
        );
        let _ = crate::watch::writes(heap, heap + PAGE, true).expect("the table's");
        let calm = crate::watch::writes(heap, heap + PAGE, true).unwrap();

        // A second view of the page, mapped now.
        // SAFETY: a view of our section.
        let second = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE) }.Value as usize;
        assert_ne!(second, 0);
        crate::watch::title_memory_remapped(second, PAGE);
        crate::inplace::title_memory_view(second, PAGE, section as usize, 0);
        assert_eq!(crate::inplace::alias_of(heap), crate::inplace::Alias::Many);
        // The next asking guards it (and takes what the mapping told).
        let mapped = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        let _ = calm;
        let quiet = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(!newer(&quiet, mapped.0), "nothing new");
        // SAFETY: mapped read-write (read-only by a guard of ours, which the
        // fault opens).
        unsafe { (second as *mut u64).write_volatile(0x5eed) };
        let after = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(
            newer(&after, quiet.0),
            "a write through a view mapped after the page was looked at is a change of it"
        );

        // Unmapped again: the first view alone.
        {
            let _changing = crate::watch::title_memory_remapping();
            crate::watch::title_memory_unmapping(second, PAGE);
            // SAFETY: our view, nothing uses it any more.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: second as *mut _,
                })
            };
        }
        assert_eq!(
            crate::inplace::alias_of(heap),
            crate::inplace::Alias::One(pool)
        );
        let _ = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        let calm = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        // SAFETY: as above.
        unsafe { (pool as *mut u64).write_volatile(0xfeed) };
        let after = crate::watch::writes(heap, heap + PAGE, true).unwrap();
        assert!(newer(&after, calm.0), "and through the first one still");

        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, false);
        crate::watch::title_memory_unmapping(pool, PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
    }

    /// A write through the pool opens its view, and the heap's table page
    /// waits to be taken again when the view is read-only once more
    /// ([`Seen::Opening`]). The view may be made read-only by someone else
    /// first: an ordinary asking about memory at the pool itself (a copy of
    /// it, or one of another view of the same pages, whose guards cover
    /// every view), which knows nothing of the table. The next asking about
    /// the heap's page, and the next frame's look, then found every view
    /// read-only and noted nothing: what the title wrote while the view was
    /// open never reached the heap's copies, nor the texture pass.
    #[test]
    fn writes_through_a_view_another_asking_guarded_again_are_still_taken() {
        let _one = crate::watch::one_test_at_a_time();
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // SAFETY: a pagefile-backed section of our own, a view of it (the
        // pool) and a reservation (the heap the table shows it at).
        let (section, pool, heap) = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PAGE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let pool = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE).Value as usize;
            let heap = VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) as usize;
            assert!(pool != 0 && heap != 0);
            (section, pool, heap)
        };
        crate::inplace::title_memory_view(pool, PAGE, section as usize, 0);
        FAKE.lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(heap, vec![0; PAGE]);
        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGE);
        crate::inplace::title_memory_view(heap, PAGE, section as usize, 0);
        let page = heap / PAGE;
        let newer = |answer: &(u64, Vec<(usize, u64)>), than: u64| {
            answer.1.iter().any(|&(p, w)| p == page && w > than)
        };
        let word = |k: usize| (pool as *mut u64).wrapping_add(k);

        for (k, by_frame) in [(0usize, false), (1, true)] {
            // A copy of the heap's page takes it; the pool is guarded on its
            // behalf.
            let taken = crate::watch::writes(heap, heap + PAGE, true).expect("the table's");
            let calm = crate::watch::writes(heap, heap + PAGE, true).unwrap();
            assert!(!newer(&calm, taken.0), "nothing new");
            TOLD.lock().unwrap().retain(|&p| p != page);
            // The title writes through the pool: the fault opens the view.
            // SAFETY: mapped read-write (read-only by a guard of ours, which
            // the fault opens).
            unsafe { word(k).write_volatile(0x1234 + k as u64) };
            // An asking about the pool's own memory comes first: the guards
            // make the view read-only again, for the copies there.
            let _ = crate::watch::writes(pool, pool + PAGE, true).expect("view memory");
            if by_frame {
                look_again();
                assert!(
                    stamp_of(page).is_some_and(|w| w > calm.0),
                    "the frame's look takes what came through the view"
                );
                assert!(
                    TOLD.lock().unwrap().contains(&page),
                    "and tells the texture pass"
                );
            }
            let after = crate::watch::writes(heap, heap + PAGE, true).unwrap();
            assert!(
                newer(&after, calm.0),
                "a write through the pool, guarded again by another asking, is a change of the heap's page (by the frame: {by_frame})"
            );
            assert!(!PENDING.lock().unwrap().contains_key(&page), "settled");
            let quiet = crate::watch::writes(heap, heap + PAGE, true).unwrap();
            assert!(!newer(&quiet, after.0), "and nothing new after that");
        }

        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, false);
        crate::watch::title_memory_unmapping(pool, PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
    }

    /// The invariant (above [`STAMPS`]), source by source: after each way
    /// the bytes a table page shows can change, the next asking of a copy of
    /// it answers the page as written since the asking before (copies take
    /// it again), and the texture pass has been told of it, at once or by
    /// the next frame's look ([`each_frame`]).
    #[test]
    fn every_change_of_a_table_page_reaches_the_copies_and_the_texture_pass() {
        let _one = crate::watch::one_test_at_a_time();
        let _alone = LOOKS_AGAIN.lock().unwrap_or_else(|e| e.into_inner());
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_RELEASE, MEM_RESERVE,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            VirtualAlloc, VirtualFree,
        };
        use_soft_pages(SoftHooks {
            read_write: fake_read_write,
            fault: fake_fault,
        });
        // One physical page, at the pool (an ordinary view) and, through the
        // table, at the heap.
        // SAFETY: a pagefile-backed section of our own.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                PAGE as u32,
                std::ptr::null(),
            )
        };
        assert!(!section.is_null());
        // SAFETY: the whole of it.
        let pool = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE) }.Value as usize;
        assert_ne!(pool, 0);
        // SAFETY: a plain reservation of our own.
        let heap =
            unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(heap, 0);
        crate::inplace::title_memory_view(pool, PAGE, section as usize, 0);
        FAKE.lock()
            .unwrap()
            .get_or_insert_with(Default::default)
            .insert(heap, vec![0; PAGE]);
        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, true);
        crate::watch::title_memory_remapped(heap, PAGE);
        crate::inplace::title_memory_view(heap, PAGE, section as usize, 0);
        let page = heap / PAGE;
        let told = || TOLD.lock().unwrap().contains(&page);
        let reaches = |what: &str, change: &dyn Fn()| {
            let before = crate::watch::writes(heap, heap + PAGE, true)
                .expect("the table's")
                .0;
            TOLD.lock().unwrap().retain(|&p| p != page);
            // What was read from here on is known to be there (a texture
            // filled now is shown at the write of its view) ...
            let read_at = crate::watch::next_asking();
            assert!(unchanged_since(heap, PAGE, read_at), "{what}: nothing changed yet");
            change();
            // ... and not any more, before anyone looks again.
            assert!(!unchanged_since(heap, PAGE, read_at), "{what}: what was read before is not what is there");
            look_again();
            let after = crate::watch::writes(heap, heap + PAGE, true).unwrap();
            assert!(
                after.1.iter().any(|&(p, w)| p == page && w > before),
                "{what}: a copy takes the page again"
            );
            assert!(told(), "{what}: the texture pass is told");
        };
        let word = |at: usize, k: usize| (at as *mut u64).wrapping_add(k);
        reaches("a change of mapping", &|| {
            title_memory_soft(heap, PAGE, true)
        });
        reaches(
            "a write told at the table's address (DirectStorage to physical pages)",
            &|| crate::watch::writing(heap + 16, 8),
        );
        reaches("a write told at the pool (a read into the pool)", &|| {
            crate::watch::writing(pool + 16, 8)
        });
        reaches("the title's processor through the pool", &|| {
            // SAFETY: mapped read-write (read-only by a guard of ours, which
            // the fault opens).
            unsafe { word(pool, 3).write_volatile(1) }
        });
        reaches(
            "the kernel through the pool, with nothing told after",
            &|| {
                let kernel = crate::watch::kernel_writing(pool, 64);
                // SAFETY: open while the kernel writes it.
                unsafe { word(pool, 4).write_volatile(2) };
                drop(kernel);
            },
        );
        reaches(
            "the title's processor through the pool while it rests open",
            &|| {
                // SAFETY: as above.
                unsafe { word(pool, 5).write_volatile(3) };
                // An asking meanwhile, then more writes through the open view.
                let _ = crate::watch::writes(heap, heap + PAGE, true);
                // SAFETY: as above.
                unsafe { word(pool, 6).write_volatile(4) };
            },
        );
        reaches("our own write through the table", &|| {
            let bytes = [5u8; 8];
            crate::host::write_mapped((heap + 64) as *mut u8, bytes.as_ptr(), bytes.len());
        });
        reaches("a landing of ours beside the guard", &|| {
            let _ = crate::watch::landed_beside(&[pool / 4096], &[(pool, 8)]);
        });

        // A texture picked by index is filled once and asks nothing after
        // (`texture.rs` `once`): no copy's asking ever guards the pool view
        // for it. Here the pool view is open, nothing is pending, and no
        // asking comes; the fill guards the view, a later write through it
        // faults, and the next frame's look tells the texture pass. (Before:
        // nothing guarded the view, the write went unseen, and the texture
        // stayed as filled: the black buildings, billboards and signs of
        // play-20261128-000452.)
        let kernel = crate::watch::kernel_writing(pool, 8);
        drop(kernel);
        PENDING.lock().unwrap().remove(&page);
        guard_for_upload(heap, heap + PAGE);
        TOLD.lock().unwrap().retain(|&p| p != page);
        // SAFETY: as above.
        unsafe { word(pool, 7).write_volatile(6) };
        assert!(!told(), "not before the write is done");
        look_again();
        assert!(told(), "a write through the pool after a fill once is told");

        crate::watch::title_memory_unmapping(heap, PAGE);
        title_memory_soft(heap, PAGE, false);
        crate::watch::title_memory_unmapping(pool, PAGE);
        // SAFETY: ours, and nothing uses them any more.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: pool as *mut _,
            });
            CloseHandle(section);
            VirtualFree(heap as *mut _, 0, MEM_RELEASE);
        }
    }
}
