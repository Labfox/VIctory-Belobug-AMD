//! Diagnostics: two counts of what a texture's slot waits for
//! (`VICTORY_LATE_COUNTS=1`, in diagnostics builds; a line each every few
//! seconds, with the memory lines). Nothing is decided by them.
//!
//! **Why the card had no copy** of what a slot was written with
//! (`crate::resource::there_now` found none with those levels, in 187,049 of
//! 261,000 writes of play-20261128-174958): the sweep had let it go, and how
//! long before; there was one, with fewer levels; one was on its way to be
//! made again; or there had been none yet.
//!
//! **How long a texture's bytes lie in title memory before a view that shows
//! them is written** (docs/detail-in-place.md, "Ready ahead of the view"):
//! what could be gained by uploading them when they land. Told by the
//! landing of DirectStorage's reads (4 KiB pages) and the mapping of the
//! pages (64 KiB) at the address the view names; the moment all are there is
//! the latest of both. A read that landed before its page was mapped there is
//! told by the mapping alone. Measured when a slot is written with a view of
//! a texture new to the count, of larger levels than any before it, or of a
//! level that landed again since.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, MutexGuard};

pub(crate) fn on() -> bool {
    if let Some(on) = crate::ab::pick("VICTORY_LATE_COUNTS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_LATE_COUNTS"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// Why there was no copy.

/// The classes of [`Missing`].
pub(crate) const CLASSES: [&str; 9] = [
    "the sweep had let it go less than 1 s before",
    "less than 10 s",
    "less than 60 s",
    "longer ago",
    "a copy with fewer levels is there",
    "it is being made again (more levels, or without those the title let go of)",
    "none was ever made of the texture",
    "the texture was never named before",
    "not told (host-written, level by level, or not one the title fills)",
];

/// What is known of a texture a slot was written with, of which the card has
/// no copy with the levels the view shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Missing {
    /// No texture of ours at that address with that description.
    Unnamed,
    /// A copy is there, from a later level on.
    Fewer,
    /// None is there: let go to be made again, let go by the sweep that long
    /// ago (ms) if it was, or neither.
    None { again: bool, gone: Option<u64> },
    Other,
}

impl Missing {
    fn class(self) -> usize {
        match self {
            Missing::None { again: true, .. } => 5,
            Missing::None { gone: Some(ms), .. } => match ms {
                0..1_000 => 0,
                1_000..10_000 => 1,
                10_000..60_000 => 2,
                _ => 3,
            },
            Missing::None { gone: None, .. } => 6,
            Missing::Fewer => 4,
            Missing::Unnamed => 7,
            Missing::Other => 8,
        }
    }
}

/// When the sweep let go of the copy of a title texture (ms), and the first
/// level that copy had.
static LET_GO: LazyLock<Mutex<HashMap<usize, (u64, u32)>>> = LazyLock::new(Default::default);

pub(crate) fn let_go(texture: usize, base: u32) {
    if on() {
        lock(&LET_GO).insert(texture, (crate::host::now_ms(), base));
    }
}

/// How long ago (ms) the sweep let go of `texture`'s copy, if it did, and
/// whether that had the level `needed`.
pub(crate) fn let_go_ago(texture: usize, needed: u32) -> Option<(u64, bool)> {
    let &(at, base) = lock(&LET_GO).get(&texture)?;
    Some((crate::host::now_ms().saturating_sub(at), base <= needed))
}

/// `texture` is freed: another may come to lie where it did.
pub(crate) fn texture_gone(texture: usize) {
    lock(&LET_GO).remove(&texture);
}

/// By [`CLASSES`], since the start: writes, the bytes of what the view shows,
/// of those let go, the writes whose copy had the level.
static MISSING: [[AtomicU64; 3]; 9] = [const { [const { AtomicU64::new(0) }; 3] }; 9];
/// The textures of each class since the last line.
static MISSING_TEXTURES: LazyLock<Mutex<[HashSet<(u64, u32)>; 9]>> = LazyLock::new(Default::default);

/// A slot was written with a view of the texture at `address` from level
/// `first` (`bytes` of title memory), and the card had no copy of that.
pub(crate) fn missing(why: Missing, had: bool, address: u64, first: u32, bytes: u64) {
    let class = why.class();
    MISSING[class][0].fetch_add(1, Relaxed);
    MISSING[class][1].fetch_add(bytes, Relaxed);
    MISSING[class][2].fetch_add(u64::from(had), Relaxed);
    lock(&MISSING_TEXTURES)[class].insert((address, first));
}

// How long the bytes were there.

/// A frame and a time (ms), by page: direct-mapped, tagged, the newest wins
/// (8 GB of addresses side by side do not collide at 4 KiB).
struct Stamps(Box<[AtomicU64]>);

const SLOTS: usize = 1 << 21;
/// A stamp's fields: whether it is one, the tag, the frame, the ms.
const VALID: u64 = 1 << 63;
const TAG: (u32, u64) = (44, (1 << 19) - 1);
const FRAME: (u32, u64) = (22, (1 << 22) - 1);
const MS: u64 = (1 << 22) - 1;

impl Stamps {
    fn new() -> Stamps {
        Stamps((0..SLOTS).map(|_| AtomicU64::new(0)).collect())
    }

    fn put(&self, page: u64, (frame, ms): (u64, u64)) {
        let tag = (page >> 21) & TAG.1;
        self.0[page as usize % SLOTS].store(VALID | tag << TAG.0 | (frame & FRAME.1) << FRAME.0 | (ms & MS), Relaxed);
    }

    /// The stamp of `page` (the frame, the ms).
    fn get(&self, page: u64) -> Option<(u64, u64)> {
        let v = self.0[page as usize % SLOTS].load(Relaxed);
        let same = v & VALID != 0 && (v >> TAG.0) & TAG.1 == (page >> 21) & TAG.1;
        same.then_some(((v >> FRAME.0) & FRAME.1, v & MS))
    }
}

/// By 4 KiB page: when a read landed, when a view came to show it; by 64 KiB
/// page: when it was mapped.
static LANDED: LazyLock<Stamps> = LazyLock::new(Stamps::new);
static VIEWED: LazyLock<Stamps> = LazyLock::new(Stamps::new);
static MAPPED: LazyLock<Stamps> = LazyLock::new(Stamps::new);

const K4: u64 = 4 << 10;
const K64: u64 = 64 << 10;

fn now() -> (u64, u64) {
    (crate::frame::current() & FRAME.1, crate::host::now_ms() & MS)
}

/// Reads that landed, until a second has gone by: when, where, how much.
static WAITING: LazyLock<Mutex<VecDeque<(u64, u64, u32)>>> = LazyLock::new(Default::default);
const WAITING_MOST: usize = 1 << 17;

/// DirectStorage's bytes are at `[at, at + len)`, an address the title has
/// the pages mapped at: there, and where it shows the same pages elsewhere.
pub fn landed(at: usize, len: usize) {
    if len == 0 || !on() {
        return;
    }
    let mut pieces = vec![(at as u64, len as u64)];
    let (start, end) = (at as u64, (at + len) as u64);
    for (page, others) in crate::inplace::shown_elsewhere_up_to(at, at + len, usize::MAX) {
        let (from, to) = ((page as u64).max(start), (page as u64 + K64).min(end));
        pieces.extend(others.into_iter().filter(|_| from < to).map(|other| (other as u64 + (from - page as u64), to - from)));
    }
    let when = now();
    // Runs: a read's pages lie side by side at the other address too, as a
    // rule (one wait for each run).
    pieces[1..].sort_unstable();
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for (at, len) in pieces {
        stamp(&LANDED, at, len, K4, when);
        match runs.last_mut() {
            Some((start, n)) if *start + *n == at => *n += len,
            _ => runs.push((at, len)),
        }
    }
    // (The address the read was made at is the title's CPU view of the page;
    // textures are viewed elsewhere: both are asked about when due.)
    let mut waiting = lock(&WAITING);
    for (at, len) in runs {
        if waiting.len() < WAITING_MOST {
            waiting.push_back((when.1, at, len.min(u64::from(u32::MAX)) as u32));
        }
    }
}

/// The pages of `[at, at + len)` (64 KiB ones) show other bytes from now on.
pub(crate) fn mapped(at: usize, len: usize) {
    if on() {
        stamp(&MAPPED, at as u64, len as u64, K64, now());
    }
}

fn stamp(stamps: &Stamps, at: u64, len: u64, page: u64, when: (u64, u64)) {
    for p in at / page..(at + len).div_ceil(page) {
        stamps.put(p, when);
    }
}

/// The latest of two stamps of one run (22 bits of ms go around in 70
/// minutes: the later one is at most half of that ahead).
fn later(a: (u64, u64), b: (u64, u64)) -> (u64, u64) {
    if b.1.wrapping_sub(a.1) & MS < MS / 2 { b } else { a }
}

/// When the bytes `[from, to)` were all there: the stamp, whether a page's
/// was told by its mapping alone. `None`: of some page nothing was told. (Of
/// more than 64 pages, 64 spread over them, the last among them.)
fn ready(from: u64, to: u64) -> Option<((u64, u64), bool)> {
    let (first, last) = (from / K4, (to - 1) / K4);
    let step = (last - first).div_ceil(64).max(1);
    let mut all: Option<(u64, u64)> = None;
    let mut by_mapping = false;
    for page in (first..last).step_by(step as usize).chain([last]) {
        let (landed, mapped) = (LANDED.get(page), MAPPED.get(page * K4 / K64));
        let at = match (landed, mapped) {
            (Some(l), Some(m)) => {
                by_mapping |= later(l, m) == m && l != m;
                later(l, m)
            }
            (Some(l), None) => l,
            (None, Some(m)) => {
                by_mapping = true;
                m
            }
            (None, None) => return None,
        };
        all = Some(all.map_or(at, |a| later(a, at)));
    }
    all.map(|at| (at, by_mapping))
}

/// What a view's write was, for the counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    New = 0,
    Larger = 1,
    Again = 2,
}

/// By [`What`]: views whose bytes were there for less than 1, 2, 4, 8 frames,
/// and for more; views written before all their bytes were there; views of
/// whose bytes nothing was told; of the first five, those some page of which
/// was told by its mapping alone; bytes of the first five; of them, bytes
/// there for 2 frames or more; the ms they were there in all.
type Leads = [AtomicU64; 11];
static LEADS: [Leads; 3] = [const { [const { AtomicU64::new(0) }; 11] }; 3];

/// Of the textures viewed so far, by address and description: the lowest
/// level a view began at, and by level when the last page of a view from it
/// was there as that was measured.
type Known = HashMap<(u64, [u32; 13]), (u32, [(u64, u64); 16])>;
static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);

/// What was asked about last, by a hash of the question and of the stamps it
/// was answered from: most writes repeat one.
static ASKED: [AtomicU64; 1 << 15] = [const { AtomicU64::new(0) }; 1 << 15];

fn hash(words: impl IntoIterator<Item = u64>) -> u64 {
    words.into_iter().fold(0xcbf2_9ce4_8422_2325u64, |h, w| {
        let h = (h ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^ (h >> 29)
    }) | 1
}

fn bucket(frames: u64) -> usize {
    match frames {
        0 => 0,
        1 => 1,
        2..4 => 2,
        4..8 => 3,
        _ => 4,
    }
}

/// A slot is written with a view of the texture at `address` from level
/// `first` on; `bytes(level)` what it is read from from that level on, `mips`
/// how many levels it has.
pub(crate) fn viewed(address: u64, desc: &[u32; 14], first: u32, bytes: impl Fn(u32) -> Option<u64>) {
    if address == 0 || !on() {
        return;
    }
    let Some((what, from, end)) = shows_new(address, desc, first, bytes) else { return };
    let there = crate::texture::mapped_bytes(from as *const u8, (end - from) as usize);
    measure(&LEADS[what as usize], from, end, there >= end - from, now());
}

/// What such a view shows that none before it did, and where that lies.
fn shows_new(address: u64, desc: &[u32; 14], first: u32, bytes: impl Fn(u32) -> Option<u64>) -> Option<(What, u64, u64)> {
    let held = bytes(first).filter(|&b| b > 0)?;
    let end = address + held;
    // (The last page: the largest level's, the one that lands last as a rule.)
    let last = (end - 1) / K4;
    let packed = |s: Option<(u64, u64)>| s.map_or(0, |(f, m)| f << 22 | m | 1 << 63);
    let of = hash(
        [address, u64::from(first), packed(LANDED.get(last)), packed(MAPPED.get(last * K4 / K64))]
            .into_iter()
            .chain(desc[4..10].iter().map(|&w| u64::from(w))),
    );
    let asked = &ASKED[(of >> 40) as usize % ASKED.len()];
    if asked.swap(of, Relaxed) == of {
        return None;
    }
    let at = ready(last * K4, end).map(|r| r.0);
    let mut key = [0u32; 13];
    key[..1].copy_from_slice(&desc[..1]);
    key[1..].copy_from_slice(&desc[2..]);
    // (Filler: `crate::resource::texture_at`.)
    key[12] = 0;
    let (what, from) = {
        let mut known = lock(&KNOWN);
        if known.len() >= 1 << 20 {
            known.clear();
        }
        let new = !known.contains_key(&(address, key));
        let (lowest, stamps) = known.entry((address, key)).or_insert((first, [(0, 0); 16]));
        let was = std::mem::replace(&mut stamps[first.min(15) as usize], at.unwrap_or_default());
        let old = std::mem::replace(lowest, first.min(*lowest));
        if new {
            (What::New, 0)
        } else if old > first {
            (What::Larger, bytes(old).unwrap_or(0))
        } else if at.is_some_and(|at| at != was) && was != (0, 0) {
            (What::Again, bytes(first + 1).unwrap_or(0))
        } else {
            return None;
        }
    };
    Some((what, address + if from < held { from } else { 0 }, end))
}

fn measure(c: &Leads, from: u64, end: u64, there: bool, now: (u64, u64)) {
    stamp(&VIEWED, from, end - from, K4, now);
    if !there {
        c[5].fetch_add(1, Relaxed);
        return;
    }
    let Some((at, by_mapping)) = ready(from, end) else {
        c[6].fetch_add(1, Relaxed);
        return;
    };
    let frames = now.0.wrapping_sub(at.0) & FRAME.1;
    c[bucket(frames)].fetch_add(1, Relaxed);
    c[7].fetch_add(u64::from(by_mapping), Relaxed);
    c[8].fetch_add(end - from, Relaxed);
    c[9].fetch_add(if frames >= 2 { end - from } else { 0 }, Relaxed);
    c[10].fetch_add(now.1.wrapping_sub(at.1) & MS, Relaxed);
}

/// Reads a second old: viewed since by a slot written after; shown all the
/// while (a view written before covers them); of a texture some slot views,
/// its bytes past what any view shows; of none any slot views, in the pages
/// the runtime's table shows (streamed textures'); elsewhere (buffers, the
/// title's own views of the pages). Reads and their bytes.
static AFTER: [[AtomicU64; 2]; 5] = [const { [const { AtomicU64::new(0) }; 2] }; 5];

/// Which of [`AFTER`]'s classes a read that landed at `ms` is of.
fn after(ms: u64, viewed: Option<(u64, u64)>, (covered, known): (bool, bool), streamed: bool) -> usize {
    match viewed {
        Some((_, at)) if at.wrapping_sub(ms) & MS < MS / 2 => 0,
        _ if covered => 1,
        _ if known => 2,
        _ if streamed => 3,
        _ => 4,
    }
}

/// Looks at the reads that landed a second ago (the texture pass, once a
/// frame): at most some a time, so that a burst does not hold it.
pub(crate) fn tick() {
    if !on() {
        return;
    }
    let (_, ms) = now();
    let due: Vec<(u64, u64, u32)> = {
        let mut waiting = lock(&WAITING);
        let old = waiting.iter().take(2048).take_while(|w| ms.wrapping_sub(w.0) & MS >= 1_000).count();
        waiting.drain(..old).collect()
    };
    for (landed, at, len) in due {
        let end = at + u64::from(len);
        let last = (end - 1) / K4;
        let spans = crate::descriptor::host::views_of(at, end);
        let streamed = crate::soft::any(at as usize, end as usize);
        let class = after(landed, VIEWED.get(last), spans, streamed);
        AFTER[class][0].fetch_add(1, Relaxed);
        AFTER[class][1].fetch_add(u64::from(len), Relaxed);
    }
}

/// The two lines, started again.
pub(crate) fn lines() -> Vec<String> {
    if !on() {
        return Vec::new();
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let t = crate::host::now_ms();
    let last = LAST.swap(t, Relaxed);
    let seconds = if last == 0 { 0.0 } else { t.saturating_sub(last) as f64 / 1000.0 };
    let textures = std::mem::take(&mut *lock(&MISSING_TEXTURES));
    let take = |n: &AtomicU64| n.swap(0, Relaxed);
    let missing: Vec<String> = CLASSES
        .iter()
        .zip(&MISSING)
        .zip(&textures)
        .map(|((name, c), textures)| {
            let [n, bytes, had] = c.each_ref().map(take);
            let had = if had > 0 { format!(", {had} of them with the level") } else { String::new() };
            format!("{name}: {n} ({} MB, {} textures{had})", bytes >> 20, textures.len())
        })
        .collect();
    let leads: Vec<String> = ["textures new to the count", "larger levels", "levels that landed again"]
        .iter()
        .zip(&LEADS)
        .map(|(name, c)| {
            let c = c.each_ref().map(take);
            let n: u64 = c[..5].iter().sum();
            format!(
                "{name}: {n} ({:.0} a second, {:.1} MB a second), their bytes there for under 1 frame {}, 2 {}, 4 {}, 8 {}, more {}; \
                 {:.1} frames' time (ms) in the mean; there for 2 frames or more {:.1} MB a second; told by the mapping alone {}; \
                 written before the bytes were all there {}, of bytes nothing was told of {}",
                n as f64 / seconds.max(0.001),
                c[8] as f64 / seconds.max(0.001) / 1e6,
                c[0],
                c[1],
                c[2],
                c[3],
                c[4],
                c[10] as f64 / n.max(1) as f64,
                c[9] as f64 / seconds.max(0.001) / 1e6,
                c[7],
                c[5],
                c[6]
            )
        })
        .collect();
    let after = AFTER.each_ref().map(|c| c.each_ref().map(take));
    vec![
        format!(
            "slot writes left to the pass as the card had no copy with those levels (VICTORY_LATE_COUNTS), in the last {seconds:.1} s, by why: {}",
            missing.join("; ")
        ),
        format!(
            "how long a texture's bytes were there when a view that shows them was written (VICTORY_LATE_COUNTS), in the last {seconds:.1} s: {}; \
             reads a second after they landed: viewed since {} ({} MB), shown by a view written before {} ({} MB), past what any view of their \
             texture shows {} ({} MB), of no texture a slot views in the streamed pages {} ({} MB), elsewhere {} ({} MB)",
            leads.join("; "),
            after[0][0],
            after[0][1] >> 20,
            after[1][0],
            after[1][1] >> 20,
            after[2][0],
            after[2][1] >> 20,
            after[3][0],
            after[3][1] >> 20,
            after[4][0],
            after[4][1] >> 20
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_copy_is_told_by_what_became_of_it() {
        let gone = |ms| Missing::None { again: false, gone: Some(ms) }.class();
        assert_eq!([gone(0), gone(999), gone(1_000), gone(9_999), gone(10_000), gone(59_999), gone(60_000)], [0, 0, 1, 1, 2, 2, 3]);
        assert_eq!(Missing::Fewer.class(), 4);
        assert_eq!(Missing::None { again: true, gone: Some(3) }.class(), 5, "on its way wins");
        assert_eq!(Missing::None { again: false, gone: None }.class(), 6);
        assert_eq!((Missing::Unnamed.class(), Missing::Other.class()), (7, 8));
        // (An address no texture has; nothing is kept with the counts off.)
        if !on() {
            return;
        }
        let_go(0x7001, 2);
        let (ago, had) = let_go_ago(0x7001, 2).unwrap();
        assert!(ago < 5_000 && had);
        assert!(!let_go_ago(0x7001, 1).unwrap().1, "it had no level 1");
        texture_gone(0x7001);
        assert_eq!(let_go_ago(0x7001, 2), None);
    }

    #[test]
    fn stamps_are_told_apart_and_compared() {
        let s = Stamps::new();
        s.put(5, (7, 100));
        assert_eq!(s.get(5), Some((7, 100)));
        assert_eq!(s.get(5 + (1 << 21)), None, "the same slot, another page");
        s.put(5 + (1 << 21), (8, 101));
        assert_eq!(s.get(5), None);
        assert_eq!(later((1, 10), (2, 11)), (2, 11));
        assert_eq!(later((2, 11), (1, 10)), (2, 11));
        assert_eq!(later((2, MS), (3, 1)), (3, 1), "around the end");
        assert_eq!([0, 1, 2, 3, 4, 7, 8, 900].map(bucket), [0, 1, 2, 2, 3, 3, 4, 4]);
    }

    #[test]
    fn bytes_are_there_when_the_last_of_them_landed_and_was_mapped() {
        // Addresses no test and no title uses.
        let at = 0x6100_0000_0000u64;
        assert_eq!(ready(at, at + K64), None);
        stamp(&MAPPED, at, K64, K64, (10, 1_000));
        assert_eq!(ready(at, at + K64), Some(((10, 1_000), true)), "by the mapping alone");
        stamp(&LANDED, at, K64, K4, (12, 1_050));
        assert_eq!(ready(at, at + K64), Some(((12, 1_050), false)));
        stamp(&LANDED, at + 3 * K4, 1, K4, (13, 1_060));
        assert_eq!(ready(at, at + K64), Some(((13, 1_060), false)), "one page later than the others");
        assert_eq!(ready(at, at + 3 * K4), Some(((12, 1_050), false)), "which another range has not");
        stamp(&MAPPED, at, K64, K64, (15, 1_090));
        assert_eq!(ready(at, at + K64), Some(((15, 1_090), true)), "mapped after it landed");
        // A long range: its last page counts, and a page nothing told of.
        stamp(&LANDED, at + K64, 100 * K64, K4, (20, 2_000));
        stamp(&LANDED, at + 101 * K64 - K4, K4, K4, (21, 2_010));
        assert_eq!(ready(at + K64, at + 101 * K64), Some(((21, 2_010), false)));
        assert_eq!(ready(at + K64, at + 101 * K64 + 1), None);
    }

    #[test]
    fn a_views_lead_is_counted_by_frames() {
        let at = 0x6200_1000_0000u64;
        let c: Leads = Default::default();
        let since = |i: usize| c[i].load(Relaxed);
        measure(&c, at, at + K64, true, (50, 5_000));
        assert_eq!(since(6), 1, "nothing told");
        measure(&c, at, at + K64, false, (50, 5_000));
        assert_eq!(since(5), 1, "not there");
        stamp(&LANDED, at, K64, K4, (47, 4_950));
        measure(&c, at, at + K64, true, (50, 5_000));
        assert_eq!((since(2), since(8), since(9), since(10)), (1, K64, K64, 50));
        measure(&c, at, at + K64, true, (48, 4_960));
        assert_eq!((since(1), since(8), since(9)), (1, 2 * K64, K64), "one frame is not two");
        assert_eq!(VIEWED.get(at / K4), Some((48, 4_960)));
        // What a read a second old was: viewed after it landed, or before.
        assert_eq!(after(4_950, VIEWED.get(at / K4), (true, true), true), 0);
        assert_eq!(after(4_961, VIEWED.get(at / K4), (true, true), true), 1);
        assert_eq!(after(4_961, None, (false, true), true), 2);
        assert_eq!(after(4_961, None, (false, false), true), 3);
        assert_eq!(after(4_961, None, (false, false), false), 4);
    }

    #[test]
    fn a_view_is_measured_when_it_shows_something_new() {
        let at = 0x6300_2000_0000u64;
        let desc = [3u32, 0, 0, 0, 64, 0, 64, 0x3_0001, 98, 1, 0, 0x105, 0, 0];
        // Three levels: from 0 on 64 KiB, from 1 on 16, from 2 on 4.
        let bytes = |l: u32| Some([K64, 4 * K4, K4, K4][l.min(3) as usize]);
        let step = |first: u32| shows_new(at, &desc, first, bytes);
        assert_eq!(step(2), Some((What::New, at, at + K4)));
        assert_eq!(step(2), None, "the same");
        assert_eq!(step(1), Some((What::Larger, at + K4, at + 4 * K4)));
        assert_eq!(step(2), None, "smaller");
        assert_eq!(step(0), Some((What::Larger, at + 4 * K4, at + K64)), "one level more");
        assert_eq!((step(1), step(0)), (None, None), "seen before, and nothing landed since");
        stamp(&LANDED, at + 4 * K4, 12 * K4, K4, (2, 70));
        assert_eq!(step(0), None, "nothing was told of it before: not known to be another");
        stamp(&LANDED, at + 4 * K4, 12 * K4, K4, (3, 77));
        assert_eq!(step(0), Some((What::Again, at + 4 * K4, at + K64)), "landed again");
        assert_eq!(step(0), None);
        // Another description at the address is another texture; the filler
        // is no part of one.
        let mut other = desc;
        other[4] = 128;
        assert_eq!(shows_new(at, &other, 2, bytes), Some((What::New, at, at + K4)));
        other = desc;
        (other[1], other[13]) = (7, 9);
        stamp(&LANDED, at + 4 * K4, 12 * K4, K4, (4, 90));
        assert_eq!(shows_new(at, &other, 0, bytes), Some((What::Again, at + 4 * K4, at + K64)));
    }

    /// What a landing at the CPU's address does to what is viewed elsewhere is
    /// told by the views; here, without any: where it was.
    #[test]
    fn a_landing_is_stamped_and_waits_a_second() {
        if !on() {
            return;
        }
        let at = 0x6400_3000_0000usize;
        landed(at + 0x1800, 0x1000);
        assert!(LANDED.get((at as u64 + 0x1000) / K4).is_some() && LANDED.get((at as u64 + 0x2000) / K4).is_some());
        assert!(LANDED.get(at as u64 / K4).is_none() && LANDED.get((at as u64 + 0x3000) / K4).is_none());
        assert!(lock(&WAITING).iter().any(|w| (w.1, w.2) == (at as u64 + 0x1800, 0x1000)));
    }
}
