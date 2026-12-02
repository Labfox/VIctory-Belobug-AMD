//! Code of ours at the start of the title's texture level pump
//! (`victory_loader::stream_pump`): looks at the batch ring before the pump
//! issues job lists, and says why the first waiting list is held up.
//!
//! Why. In the runs of 2026-11-28 the title's streaming queue stalled for
//! minutes with `VICTORY_TITLE_PUMP_RETIRE=1` on: 33 to 53 of the 64 job
//! lists waiting, the first one due yet held at 66 to 87 % of looks, the ring
//! 4 to 9 batches deep of sixteen and 154 MB of 512, the workers idle. Over
//! 1,588 windows of 5 s of that day's logs the stalled ones (98) have no more
//! pages mapped, bytes read or long requests than the flowing ones, and their
//! status entries are written as fast (longest 51 against 51 ms); what tells
//! them apart is how long a batch that is done goes unseen: its longest, by
//! window, 243 ms in the middle against 36 to 54. The title's retire at the
//! pump's start (+0x121f20) does not look when
//!
//! - no list is issued (it returns at once, though batches are in flight), or
//! - another thread has the ring's lock at that moment (it tries once); the
//!   ring's third user applies its batches' page mapping under it, 3 to 4 ms
//!   in the middle and up to 43 at once (profile of 2026-11-28).
//!
//! Which of the two, or neither, makes the stall no log said: the reasons
//! counted here do.
//!
//! - `VICTORY_TITLE_PUMP_POLL=1` (off): the ring is polled under its lock
//!   before the retire, whether a list is issued or not.
//! - `VICTORY_TITLE_PUMP_WAIT_US=n` (0): if another thread has the lock and
//!   the first list is due, it is tried for up to `n` microseconds (at most
//!   5,000) first. The render thread waits that long at worst a frame.
//! - `VICTORY_TITLE_POLL_MID=1` (off): the ring is also polled once a frame
//!   on the main thread, when the title makes its job list.
//! - `VICTORY_TITLE_PUMP_WHY=1` (diagnostics builds; off, whatever
//!   `VICTORY_TITLE_PUMP_RETIRE` says: it patches the title to count): why the
//!   first list waits, at every pass; how many lists a pass issues and what
//!   ends it (a call of ours in front of the pump's own retire, where its
//!   issuing ends whatever ended it); and who holds the ring's lock and in
//!   which call of ours, looked at a thousand times a second.
//!
//! A pass has no bound of its own: it issues the waiting lists in order, each
//! with a scope of the ring's (so the lock is tried once for each), until none
//! is left, one is not due, one lowers a texture whose pages a batch not seen
//! done writes (lists that only raise are not asked about that), or a scope is
//! refused: the lock not got, or the ring's slots or bytes used up.
//!
//! What is called and read (game_scarlett_master.exe 1.0.2.1, image offsets;
//! the sites and the functions' first bytes are compared before anything is
//! patched, the globals with `title_stream`'s and [`SITES`]): the ring's
//! scope begin (+0x54df0, five arguments; with no request slots and not
//! blocking it only tries the lock +0x78f6940) and end (+0x50498a0; without
//! slots it only lets go), its poll (+0x65c0), the busy test of a job entry
//! (+0x4fd26e0). Everything runs where the title runs the same: the pump's
//! lock is held, and the ring's is taken after it, as the pump does.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::title_stream::{
    FRAME, LIST_DUE, LISTS, LISTS_ISSUED, LISTS_WAITING, RING_RESERVED, RING_RETIRED, RING_SLOTS, RING_SUBMITTED, Site,
};

// Functions.
const SCOPE_BEGIN: usize = 0x5_4df0;
const RING_POLL: usize = 0x65c0;
const SCOPE_END: usize = 0x504_98a0;
const NOT_BUSY: usize = 0x4fd_26e0;
const FIRST_LEVEL: usize = 0x4fd_2940;
const RETIRE: usize = 0x12_1f20;

// Globals: the ring's lock word (its high half the owner's thread id), its
// batches, its oldest one's index (ffh none), how many are in flight, how
// many it holds, how many are free, their sequence numbers, the batch being
// filled and its counts, the requests a batch holds.
const RING_LOCK: usize = 0x78f_6940;
const RING_BATCHES: usize = 0x9c3_e088;
const RING_FILLING: usize = 0x9c3_e090;
const RING_SEQS: usize = 0x9c3_e098;
const RING_BATCH_BYTES: usize = 0x9c3_e070;
const RING_FILLED: usize = 0x9c3_e0b0;
const RING_OPS: usize = 0x9c3_e0b4;
const RING_BATCH_SLOTS: usize = 0x9c3_e0b8;
const RING_OLDEST: usize = 0x9c3_e0be;
const RING_CAPACITY: usize = 0x9c3_e0bf;
const RING_IN_FLIGHT: usize = 0x9c3_e0c0;
const RING_FREE: usize = 0x9c3_e0c1;
const TEXTURES: usize = 0x9c3_e108;
const CLASSES: usize = 0x9c3_e1d0;
const POOL_CPU: usize = 0x9e1_dac0;
const POOL_BYTES: usize = 0x9e1_dac8;
const POOL_GPU: usize = 0x9e1_dad0;

/// The instructions that name what `title_stream`'s do not.
pub(crate) const SITES: [Site; 7] = [
    // +0x54df0: lea r14, [lock].
    Site { at: 0x5_4e18, bytes: &[0x4c, 0x8d, 0x35, 0x21, 0x1b, 0x8a, 0x07], disp: 3, global: RING_LOCK },
    // +0x65c0: mov al, [oldest] ; mov rcx, [batches].
    Site { at: 0x65c4, bytes: &[0x8a, 0x05, 0xf4, 0x7a, 0xc3, 0x09], disp: 2, global: RING_OLDEST },
    Site { at: 0x65ce, bytes: &[0x48, 0x8b, 0x0d, 0xb3, 0x7a, 0xc3, 0x09], disp: 3, global: RING_BATCHES },
    // +0x4fd26e0: lea rbx, [classes] ; mov rax, [textures].
    Site { at: 0x4fd_26ff, bytes: &[0x48, 0x8d, 0x1d, 0xca, 0xba, 0xc6, 0x04], disp: 3, global: CLASSES },
    Site { at: 0x4fd_2750, bytes: &[0x48, 0x8b, 0x05, 0xb1, 0xb9, 0xc6, 0x04], disp: 3, global: TEXTURES },
    // +0x4fd2870: mov rax, [pool] ; mov rcx, [its size].
    Site { at: 0x4fd_287c, bytes: &[0x48, 0x8b, 0x05, 0x3d, 0xb2, 0xe4, 0x04], disp: 3, global: POOL_CPU },
    Site { at: 0x4fd_2883, bytes: &[0x48, 0x8b, 0x0d, 0x3e, 0xb2, 0xe4, 0x04], disp: 3, global: POOL_BYTES },
];

/// A job list's fields: its entries' ring (the entries' address at +0, how
/// many at +10h), its first and end, the bytes and request slots it wants,
/// its batch once issued.
const LIST_SEQ: usize = 0x58;
const LIST_ENTRIES: usize = 0x60;
const LIST_FIRST: usize = 0x68;
const LIST_END: usize = 0x6c;
const LIST_SLOTS: usize = 0x8c;

/// A batch's: its status array, its requests, its page ranges (how many,
/// where), whether it was submitted.
const BATCH_STATUS: usize = 0x30;
const BATCH_REQUESTS: usize = 0x64;
const BATCH_RANGES: usize = 0x6c;
const BATCH_PAGES: usize = 0x70;

const MOST_WAIT_US: u64 = 5_000;

/// What the switches ask for.
#[derive(Clone, Copy)]
struct Switches {
    poll: bool,
    wait_us: u64,
    mid: bool,
    why: bool,
    retire: bool,
}

fn switches() -> Switches {
    static SWITCHES: OnceLock<Switches> = OnceLock::new();
    *SWITCHES.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_owned());
        let on = |name: &str| var(name).is_some_and(|v| v != "0");
        let retire = victory_loader::stream_pump::retire_asked();
        let why = var("VICTORY_TITLE_PUMP_WHY");
        Switches {
            poll: on("VICTORY_TITLE_PUMP_POLL"),
            wait_us: var("VICTORY_TITLE_PUMP_WAIT_US").and_then(|v| v.parse().ok()).unwrap_or(0).min(MOST_WAIT_US),
            mid: on("VICTORY_TITLE_POLL_MID"),
            why: why_asked(cfg!(feature = "diagnostics"), why.as_deref()),
            retire,
        }
    })
}

/// Whether the counts are asked for (`VICTORY_TITLE_PUMP_WHY`).
fn why_asked(diagnostics: bool, said: Option<&str>) -> bool {
    diagnostics && said.is_some_and(|v| v != "0")
}

/// What is to be patched in, for the launcher; nothing without a switch.
pub fn asked() -> victory_loader::stream_pump::Asked {
    let s = switches();
    DOING.store(s.why, Relaxed);
    victory_loader::stream_pump::Asked {
        issued: s.why.then_some(issued_point as extern "system" fn()),
        pump: (s.poll || s.wait_us > 0 || s.why).then_some(pump_point as extern "system" fn()),
        maker: s.mid.then_some(maker_point as extern "system" fn()),
    }
}

/// `n` (4 or 8, or 1) bytes of the title's memory.
///
/// # Safety
/// They are mapped.
unsafe fn u64_at(at: usize) -> u64 {
    // SAFETY: as the caller says.
    unsafe { (at as *const u64).read_volatile() }
}
/// # Safety
/// As [`u64_at`].
unsafe fn u32_at(at: usize) -> u32 {
    // SAFETY: as the caller says.
    unsafe { (at as *const u32).read_volatile() }
}
/// # Safety
/// As [`u64_at`].
unsafe fn u16_at(at: usize) -> u16 {
    // SAFETY: as the caller says.
    unsafe { (at as *const u16).read_volatile() }
}
/// # Safety
/// As [`u64_at`].
unsafe fn u8_at(at: usize) -> u8 {
    // SAFETY: as the caller says.
    unsafe { (at as *const u8).read_volatile() }
}

/// The title: where it lies, and its functions (a test's own).
struct Title {
    base: usize,
    not_busy: unsafe extern "system" fn(usize, u64) -> u8,
    first_level: unsafe extern "system" fn(u64, u64) -> u64,
    state: fn(usize) -> Option<(bool, u64)>,
}

impl Title {
    fn new(base: usize) -> Title {
        // SAFETY: functions of the title whose first bytes were compared
        // when the pump was patched, with the arguments they take.
        unsafe {
            Title {
                base,
                not_busy: std::mem::transmute::<usize, unsafe extern "system" fn(usize, u64) -> u8>(base + NOT_BUSY),
                first_level: std::mem::transmute::<usize, unsafe extern "system" fn(u64, u64) -> u64>(base + FIRST_LEVEL),
                state: crate::modules::dstorage::status_state,
            }
        }
    }
}

/// What a batch that keeps the first list's page busy is at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holder {
    /// Its reads run: nothing was done yet.
    Running,
    /// Done, not seen, and an older batch in the ring still runs (the ring
    /// is looked at oldest first).
    Behind,
    /// Done, all older ones too: nobody has looked since.
    Unseen,
}

/// Why the first waiting list is not issued at this pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// No list waits.
    Nothing,
    NotDue,
    /// Nothing is in its way.
    Free,
    /// A page of the entry's texture is marked by a batch: the page (64 KiB,
    /// from the pool's start), the batch's number, whether an issued texture
    /// list's, what it is at.
    Busy { page: u64, seq: u64, texture: bool, holder: Holder },
    /// The title says busy and no batch in flight has the page.
    BusyUnknown,
    /// The ring has not the request slots, or the bytes, for it.
    Slots { wants: u32, left: u32 },
    Bytes,
}

/// The pages (64 KiB, from the pool's start) the title tests for a job entry
/// that lowers a texture's level (+0x4fd26e0): one range a slice.
///
/// # Safety
/// `entry` is one of a waiting list, under the pump's lock.
unsafe fn tested(title: &Title, entry: u64) -> Vec<(u64, u64)> {
    let texture = (entry & 0x1fff_ffff_ffff_fff8) as usize;
    let (now, target) = ((entry & 7) as u32, (entry >> 61) as u32);
    // SAFETY: as the caller says; the same reads the title makes.
    unsafe {
        let class = title.base + CLASSES + (u32_at(texture) & 0xfff) as usize * 0x38;
        let record = u64_at(u64_at(title.base + TEXTURES) as usize + usize::from(u16_at(texture + 6)) * 0x10) as usize;
        if record == 0 {
            return Vec::new();
        }
        let packed = u32_at(class + 4);
        let levels = (packed & 7) + 1 - u32::from(u32_at(class) < 0x1000_0000);
        let small = packed >> 24 & 7;
        let (cpu, bytes, gpu) = (u64_at(title.base + POOL_CPU), u64_at(title.base + POOL_BYTES), u64_at(title.base + POOL_GPU));
        let range = |at: u64, len: u64| {
            let from = if at >= cpu && at < cpu.wrapping_add(bytes) { cpu } else { gpu };
            let first = at.wrapping_sub(from) >> 16;
            (first, (at.wrapping_sub(from) + len).wrapping_sub(1) >> 16)
        };
        // Offsets in the texture and sizes by level, in 4 KiB.
        let offset = |level: u32| u32::from(u16_at(class + 0x18 + level as usize * 2));
        let size = |level: u32| u32::from(u16_at(class + 0x20 + level as usize * 2));
        let up = |pages: u32| u64::from((pages * 0x1000 + 0xffff) & 0x1fff_0000);
        if small < now {
            let level = levels.wrapping_sub(now) & 7;
            let left = offset(levels.wrapping_sub(1 + target) & 7);
            let start = up(left);
            let len = up(u32::from(((offset(level).wrapping_sub(if target == 0 { 0 } else { left })).wrapping_add(size(level))) as u16));
            let first = (title.first_level)(u64_at(record + 0x18), u64_at(record + 0x20)) & !0xffff;
            let stride = u64::from(u16_at(class + 0x2a)) << 12;
            (0..u64::from(u16_at(class + 0x28))).map(|slice| range(first + start + slice * stride, len)).collect()
        } else if target == 0 {
            vec![range(u64_at(record + 0x18), u64::from(size(levels.wrapping_sub(now) & 7)) << 12)]
        } else {
            Vec::new()
        }
    }
}

/// Which batch in flight marked a page of `ranges`.
///
/// # Safety
/// Under the pump's lock and the ring's.
unsafe fn marked_by(title: &Title, ranges: &[(u64, u64)]) -> Option<Why> {
    // SAFETY: as the caller says; the ring's own arrays.
    unsafe {
        let g = |offset: usize| title.base + offset;
        let (oldest, capacity) = (usize::from(u8_at(g(RING_OLDEST))), usize::from(u8_at(g(RING_CAPACITY))));
        if oldest == 0xff || capacity == 0 {
            return None;
        }
        let (batches, seqs) = (u64_at(g(RING_BATCHES)) as usize, u64_at(g(RING_SEQS)) as usize);
        let mut older_runs = false;
        for n in 0..usize::from(u8_at(g(RING_IN_FLIGHT))).min(capacity) {
            let index = (oldest + n) % capacity;
            let batch = u64_at(batches + index * 8) as usize;
            if batch == 0 {
                continue;
            }
            let running =
                u32_at(batch + BATCH_REQUESTS) != 0 && (title.state)(u64_at(batch + BATCH_STATUS) as usize).is_some_and(|(done, _)| !done);
            let pages = u64_at(batch + BATCH_PAGES) as usize;
            for i in 0..(u32_at(batch + BATCH_RANGES) as usize).min(1 << 16) {
                let packed = u64::from(u32_at(pages + i * 4));
                let (first, count) = (packed & 0x1f_ffff, packed >> 21);
                let Some(page) = ranges.iter().find_map(|&(from, to)| (first <= to && first + count > from).then(|| first.max(from))) else {
                    continue;
                };
                let seq = u64_at(seqs + index * 8);
                let mut list = u64_at(g(LISTS_ISSUED)) as usize;
                let mut texture = false;
                for _ in 0..LISTS {
                    if list == 0 {
                        break;
                    }
                    texture |= u64_at(list + LIST_SEQ) == seq;
                    list = u64_at(list) as usize;
                }
                let holder = match (running, older_runs) {
                    (true, _) => Holder::Running,
                    (false, true) => Holder::Behind,
                    (false, false) => Holder::Unseen,
                };
                return Some(Why::Busy { page, seq, texture, holder });
            }
            older_runs |= running;
        }
        None
    }
}

/// The waiting lists in order, as they can be told apart later: where each
/// lies, its entries' end and the frame it is due at. (A list issued can be
/// let go, made again and wait again before the next look; its entries then
/// end elsewhere in their ring.)
///
/// # Safety
/// Under the pump's lock.
unsafe fn waiting(base: usize) -> Vec<(usize, u32, u32)> {
    let mut all = Vec::new();
    // SAFETY: as the caller says; the title's own chain.
    unsafe {
        let mut list = u64_at(base + LISTS_WAITING) as usize;
        while list != 0 && all.len() < LISTS {
            all.push((list, u32_at(list + LIST_END), u32_at(list + LIST_DUE)));
            list = u64_at(list) as usize;
        }
    }
    all
}

/// How many of `before` are gone from the front of `now`.
fn issued_of(before: &[(usize, u32, u32)], now: &[(usize, u32, u32)]) -> usize {
    match now.first() {
        Some(first) => before.iter().position(|l| l == first).unwrap_or(before.len()),
        None => before.len(),
    }
}

/// Why the first waiting list would not be issued now.
///
/// # Safety
/// Under the pump's lock and the ring's.
unsafe fn why(title: &Title) -> Why {
    // SAFETY: as the caller says; the reads the pump makes itself.
    unsafe {
        let g = |offset: usize| title.base + offset;
        let list = u64_at(g(LISTS_WAITING)) as usize;
        if list == 0 {
            return Why::Nothing;
        }
        if u32_at(g(FRAME)) < u32_at(list + LIST_DUE) {
            return Why::NotDue;
        }
        let ring = u64_at(list + LIST_ENTRIES) as usize;
        let (mut at, end) = (u32_at(list + LIST_FIRST), u32_at(list + LIST_END));
        if ring != 0 {
            let (entries, capacity) = (u64_at(ring) as usize, u32_at(ring + 0x10));
            for _ in 0..capacity {
                if at == end {
                    break;
                }
                let entry = u64_at(entries + at as usize * 0x10);
                let (now, target) = (entry & 7, entry >> 61);
                if target < now {
                    let texture = (entry & 0x1fff_ffff_ffff_fff8) as usize;
                    let small = u32_at(g(CLASSES) + (u32_at(texture) & 0xfff) as usize * 0x38 + 4) >> 24 & 7;
                    if (target == 0 || u64::from(small) < target) && (title.not_busy)(texture, entry) == 0 {
                        return marked_by(title, &tested(title, entry)).unwrap_or(Why::BusyUnknown);
                    }
                }
                at += 1;
                if at == capacity {
                    at = 0;
                }
            }
        }
        let filling = if u64_at(g(RING_FILLING)) == 0 {
            0
        } else {
            u32_at(g(RING_BATCH_SLOTS)).wrapping_sub(u32_at(g(RING_FILLED)).max(u32_at(g(RING_OPS))))
        };
        let slots = u32_at(g(RING_BATCH_SLOTS)).wrapping_mul(u32::from(u8_at(g(RING_FREE)))).wrapping_add(filling);
        let left = (slots.wrapping_sub(u32_at(g(RING_SLOTS))) as i32).max(0x10) as u32 - 0x10;
        let wants = u32_at(list + LIST_SLOTS);
        if wants != 0 && wants >= left {
            return Why::Slots { wants, left };
        }
        let oldest = usize::from(u8_at(g(RING_OLDEST)));
        let first = if oldest == 0xff { 0 } else { u64_at(u64_at(g(RING_BATCH_BYTES)) as usize + oldest * 8) };
        let bytes = u64_at(g(RING_SUBMITTED)).wrapping_add(u64_at(g(RING_RESERVED))).wrapping_add(first);
        if wants != 0 && bytes > 512 << 20 {
            return Why::Bytes;
        }
        Why::Free
    }
}

// What is counted since the last line.

static PASSES: AtomicU64 = AtomicU64::new(0);
/// The ring's lock: got at the first try, after a wait, not at all; the
/// waits' microseconds, the longest.
static LOCK: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Batches our poll found done in the pump; of them with no list issued (the
/// title would not have looked); in the list maker; its tries that found the
/// lock taken.
static POLLED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// [`Why`], in [`slot`]'s order; whether the list was the first at the pass
/// before too ([0] no, [1] yes).
static REASONS: [[AtomicU64; 14]; 2] = [const { [const { AtomicU64::new(0) }; 14] }; 2];
const REASON_NAMES: [&str; 14] = [
    "nothing waiting",
    "not due",
    "free to issue",
    "busy: a texture batch's reads run",
    "busy: a texture batch done behind an older one",
    "busy: a texture batch done, not looked at",
    "busy: another batch's reads run",
    "busy: another batch done behind an older one",
    "busy: another batch done, not looked at",
    "busy: no batch in flight has the page",
    "no request slots",
    "no bytes of the ring's budget",
    "the ring's lock held by another thread",
    "(unused)",
];
/// A thread that held the lock when it was tried: its id, how often.
static OWNERS: [(AtomicU32, AtomicU64); 6] = [const { (AtomicU32::new(0), AtomicU64::new(0)) }; 6];
/// The waiting list that was first at the last pass, how many passes it has
/// been, the most of any since the line.
static FIRST: AtomicUsize = AtomicUsize::new(0);
static STAYED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

const LOCK_HELD: usize = 12;
/// What ended a pass, beside [`slot`]'s: the scope was refused, and nothing is
/// in the list's way by the time we look.
const LOCK_GONE: usize = 13;

/// What passes did, since the line: passes that issued none, one, two or more,
/// the most; lists made (seen to have come between a pass's end and the next
/// one's start) and issued; what ended the passes, in [`slot`]'s order.
static BY_ISSUED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static LISTS_MADE: AtomicU64 = AtomicU64::new(0);
static LISTS_OUT: AtomicU64 = AtomicU64::new(0);
static ENDS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
/// The same for those that issued one list or more.
static ENDS_AFTER: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];
/// The waiting lists as the pass under way found them, and as the last one
/// left them (only the pass touches it, under the pump's lock).
static CHAIN: std::sync::Mutex<[Vec<(usize, u32, u32)>; 2]> = std::sync::Mutex::new([Vec::new(), Vec::new()]);

/// What a thread does in a call of the title's to us, for [`HELD`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Doing {
    Scatter = 1,
    CopyMappings = 2,
    Enqueue = 3,
    Submit = 4,
    Status = 5,
}

const DOING_NAMES: [&str; 6] =
    ["its own code", "mapping pages (XMemMapPhysicalPagesScatter)", "copying page mappings", "enqueueing", "submitting", "asking for a status"];

/// Whether calls are noted ([`doing`]).
static DOING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// By thread (its id's low bits): its id and, from bit 32, what it does.
static INSIDE: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];

/// Until this goes, the thread does what it said.
pub(crate) struct Inside(Option<u32>);

fn place(thread: u32) -> &'static AtomicU64 {
    &INSIDE[(thread / 4) as usize % INSIDE.len()]
}

/// Notes what this thread does now, if somebody looks (diagnostics).
pub(crate) fn doing(what: Doing) -> Inside {
    if !DOING.load(Relaxed) {
        return Inside(None);
    }
    // SAFETY: a plain query.
    let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    place(thread).store(u64::from(thread) | (what as u64) << 32, Relaxed);
    Inside(Some(thread))
}

impl Drop for Inside {
    fn drop(&mut self) {
        if let Some(thread) = self.0 {
            place(thread).store(0, Relaxed);
        }
    }
}

/// What `thread` does now.
fn does(thread: u32) -> usize {
    let word = place(thread).load(Relaxed);
    if word as u32 == thread { ((word >> 32) as usize).min(DOING_NAMES.len() - 1) } else { 0 }
}

/// Looks at the ring's lock since the line, and those that found it held, by
/// what its owner did; the longest it was held by one thread without a look
/// that found it free (microseconds), and in what that thread was at most of
/// those looks.
static LOOKS: AtomicU64 = AtomicU64::new(0);
static HELD: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static LONGEST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Looks at the lock's word about a thousand times a second.
fn watch_lock(base: usize) {
    let mut hold: Option<(u32, Instant, [u32; 6])> = None;
    loop {
        std::thread::sleep(Duration::from_millis(1));
        // SAFETY: a global of the title's, found where the probe compared the
        // code that names it.
        let word = unsafe { u64_at(base + RING_LOCK) };
        let owner = (word >> 32) as u32;
        LOOKS.fetch_add(1, Relaxed);
        if owner == u32::MAX || owner == 0 {
            hold = None;
            continue;
        }
        let what = does(owner);
        HELD[what].fetch_add(1, Relaxed);
        let h = match &mut hold {
            Some(h) if h.0 == owner => h,
            other => other.insert((owner, Instant::now(), [0; 6])),
        };
        h.2[what] += 1;
        let us = h.1.elapsed().as_micros() as u64;
        if us > LONGEST[0].load(Relaxed) {
            let most = (0..6).max_by_key(|&i| h.2[i]).unwrap_or(0);
            LONGEST[0].store(us, Relaxed);
            LONGEST[1].store(most as u64, Relaxed);
        }
    }
}

fn slot(why: &Why) -> usize {
    match *why {
        Why::Nothing => 0,
        Why::NotDue => 1,
        Why::Free => 2,
        Why::Busy { texture, holder, .. } => {
            (if texture { 3 } else { 6 })
                + match holder {
                    Holder::Running => 0,
                    Holder::Behind => 1,
                    Holder::Unseen => 2,
                }
        }
        Why::BusyUnknown => 9,
        Why::Slots { .. } => 10,
        Why::Bytes => 11,
    }
}

/// The last few lists held by a mark, for the line: page, batch.
static LAST_BUSY: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static LAST_SLOTS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// The thread that has the lock now, counted.
fn note_owner(word: u64) {
    let owner = (word >> 32) as u32;
    if owner == u32::MAX || owner == 0 {
        return;
    }
    for (id, n) in &OWNERS {
        let was = id.load(Relaxed);
        if was == owner || (was == 0 && id.compare_exchange(0, owner, Relaxed, Relaxed).is_ok()) {
            n.fetch_add(1, Relaxed);
            return;
        }
    }
}

type Scope = [u32; 4];
type ScopeBegin = unsafe extern "system" fn(*mut Scope, u32, u64, u32, u32) -> usize;

/// The ring's scope, no slots asked: its lock, tried once.
///
/// # Safety
/// On a thread of the title's; the functions' bytes were compared.
unsafe fn try_lock(base: usize, scope: &mut Scope) -> bool {
    // SAFETY: as the caller says.
    unsafe {
        let begin: ScopeBegin = std::mem::transmute(base + SCOPE_BEGIN);
        begin(scope, 0, 0, 0, 0);
    }
    scope[1] & 0xff == 1
}

/// # Safety
/// As [`try_lock`], which gave `scope` the lock.
unsafe fn unlock(base: usize, scope: &mut Scope) {
    // SAFETY: as the caller says.
    unsafe {
        let end: unsafe extern "system" fn(*mut Scope) = std::mem::transmute(base + SCOPE_END);
        end(scope);
    }
}

/// How many batches the title's poll of the ring found done.
///
/// # Safety
/// The ring's lock is held by this thread.
unsafe fn poll(base: usize) -> u64 {
    // SAFETY: as the caller says.
    unsafe {
        let before = u64_at(base + RING_RETIRED);
        let poll: unsafe extern "system" fn() -> u64 = std::mem::transmute(base + RING_POLL);
        poll().wrapping_sub(before)
    }
}

/// What the pump's site calls, its lock held.
extern "system" fn pump_point() {
    let Some(base) = crate::runtime::main_image() else { return };
    let s = switches();
    // SAFETY: on the render thread (or the one that flushes), inside the
    // pump, whose site and callees were compared before it was patched.
    unsafe {
        PASSES.fetch_add(1, Relaxed);
        if s.why {
            static WATCH: std::sync::Once = std::sync::Once::new();
            WATCH.call_once(|| {
                let _ = std::thread::Builder::new().name("victory-ring-lock".into()).spawn(move || watch_lock(base));
            });
            let now = waiting(base);
            let mut chain = CHAIN.lock().unwrap_or_else(|e| e.into_inner());
            let left = chain[1].len() - issued_of(&chain[1], &now);
            LISTS_MADE.fetch_add(now.len().saturating_sub(left) as u64, Relaxed);
            chain[0] = now;
        }
        let first = u64_at(base + LISTS_WAITING) as usize;
        let due = first != 0 && u32_at(base + FRAME) >= u32_at(first + LIST_DUE);
        let stays = first != 0 && FIRST.swap(first, Relaxed) == first;
        let stayed = if stays { STAYED[0].fetch_add(1, Relaxed) + 1 } else { STAYED[0].store(0, Relaxed); 0 };
        STAYED[1].fetch_max(stayed, Relaxed);
        let mut scope: Scope = [0; 4];
        let mut locked = try_lock(base, &mut scope);
        if locked {
            LOCK[0].fetch_add(1, Relaxed);
        } else {
            note_owner(u64_at(base + RING_LOCK));
            if s.wait_us > 0 && due {
                let began = Instant::now();
                let limit = Duration::from_micros(s.wait_us);
                while !locked && began.elapsed() < limit {
                    for _ in 0..200 {
                        std::hint::spin_loop();
                    }
                    locked = try_lock(base, &mut scope);
                }
                let us = began.elapsed().as_micros() as u64;
                LOCK[3].fetch_add(us, Relaxed);
                LOCK[4].fetch_max(us, Relaxed);
            }
            LOCK[if locked { 1 } else { 2 }].fetch_add(1, Relaxed);
        }
        if locked {
            if s.poll {
                let found = poll(base);
                POLLED[0].fetch_add(found, Relaxed);
                if u64_at(base + LISTS_ISSUED) == 0 {
                    POLLED[1].fetch_add(found, Relaxed);
                }
            }
            unlock(base, &mut scope);
        }
        if s.retire {
            let retire: unsafe extern "system" fn() = std::mem::transmute(base + RETIRE);
            retire();
        }
        if s.why {
            // What the issuing meets in a moment.
            let mut scope: Scope = [0; 4];
            let slot = if try_lock(base, &mut scope) {
                let why = why(&Title::new(base));
                unlock(base, &mut scope);
                match why {
                    Why::Busy { page, seq, .. } => {
                        LAST_BUSY[0].store(page, Relaxed);
                        LAST_BUSY[1].store(seq, Relaxed);
                    }
                    Why::Slots { wants, left } => {
                        LAST_SLOTS[0].store(wants, Relaxed);
                        LAST_SLOTS[1].store(left, Relaxed);
                    }
                    _ => {}
                }
                slot(&why)
            } else {
                note_owner(u64_at(base + RING_LOCK));
                match (first, due) {
                    (0, _) => 0,
                    (_, false) => 1,
                    _ => LOCK_HELD,
                }
            };
            REASONS[usize::from(stays)][slot].fetch_add(1, Relaxed);
        }
    }
}

/// What the pump calls where its issuing has ended, its lock held.
extern "system" fn issued_point() {
    let Some(base) = crate::runtime::main_image() else { return };
    // SAFETY: as in `pump_point`.
    unsafe {
        let now = waiting(base);
        let mut chain = CHAIN.lock().unwrap_or_else(|e| e.into_inner());
        let issued = issued_of(&chain[0], &now);
        LISTS_OUT.fetch_add(issued as u64, Relaxed);
        BY_ISSUED[issued.min(2)].fetch_add(1, Relaxed);
        BY_ISSUED[3].fetch_max(issued as u64, Relaxed);
        let end = match now.first() {
            None => 0,
            Some(first) if u32_at(base + FRAME) < first.2 => 1,
            Some(_) => {
                let mut scope: Scope = [0; 4];
                if try_lock(base, &mut scope) {
                    let why = why(&Title::new(base));
                    unlock(base, &mut scope);
                    if why == Why::Free { LOCK_GONE } else { slot(&why) }
                } else {
                    note_owner(u64_at(base + RING_LOCK));
                    LOCK_HELD
                }
            }
        };
        ENDS[end].fetch_add(1, Relaxed);
        if issued > 0 {
            ENDS_AFTER[end].fetch_add(1, Relaxed);
        }
        chain[1] = now;
    }
}

/// What the job list maker calls first, on the main thread.
extern "system" fn maker_point() {
    let Some(base) = crate::runtime::main_image() else { return };
    // SAFETY: on a thread of the title's; what is called was compared before
    // the maker was patched.
    unsafe {
        // Nothing in flight: nothing to look at.
        if u8_at(base + RING_OLDEST) == 0xff {
            return;
        }
        let mut scope: Scope = [0; 4];
        if try_lock(base, &mut scope) {
            POLLED[2].fetch_add(poll(base), Relaxed);
            unlock(base, &mut scope);
        } else {
            POLLED[3].fetch_add(1, Relaxed);
            note_owner(u64_at(base + RING_LOCK));
        }
    }
}

/// The name the title gave the thread, if it did.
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

/// The line, every 5 s with the probe's; nothing if the pump was not entered.
pub(crate) fn line() -> Option<String> {
    let take = |n: &AtomicU64| n.swap(0, Relaxed);
    let passes = take(&PASSES);
    let mid = (take(&POLLED[2]), take(&POLLED[3]));
    if passes == 0 && mid == (0, 0) {
        return None;
    }
    let (got, waited, not) = (take(&LOCK[0]), take(&LOCK[1]), take(&LOCK[2]));
    let (us, longest) = (take(&LOCK[3]), take(&LOCK[4]));
    let mut owners: Vec<(u64, u32)> =
        OWNERS.iter().map(|(id, n)| (n.swap(0, Relaxed), id.swap(0, Relaxed))).filter(|o| o.0 > 0).collect();
    owners.sort_unstable_by(|a, b| b.cmp(a));
    let owners: Vec<String> = owners.iter().map(|&(n, id)| format!("{id} {:?} {n}", thread_name(id))).collect();
    let reasons = |which: usize| {
        let all: Vec<(u64, &str)> = REASONS[which].iter().map(take).zip(REASON_NAMES).filter(|r| r.0 > 0).collect();
        if all.is_empty() { "-".to_owned() } else { all.iter().map(|(n, name)| format!("{name} {n}")).collect::<Vec<_>>().join(", ") }
    };
    let ends = |of: &[AtomicU64; 14]| {
        let names = |i: usize| if i == LOCK_GONE { "the ring's lock, free again when looked at" } else { REASON_NAMES[i] };
        let all: Vec<String> = of.iter().enumerate().map(|(i, n)| (i, take(n))).filter(|e| e.1 > 0).map(|(i, n)| format!("{} {n}", names(i))).collect();
        if all.is_empty() { "-".to_owned() } else { all.join(", ") }
    };
    let by: [u64; 4] = std::array::from_fn(|i| take(&BY_ISSUED[i]));
    let passes_counted = by[0] + by[1] + by[2];
    let looks = take(&LOOKS);
    let held: Vec<String> = HELD
        .iter()
        .map(take)
        .zip(DOING_NAMES)
        .filter(|h| h.0 > 0)
        .map(|(n, name)| format!("{name} {:.1}%", n as f64 * 100.0 / looks.max(1) as f64))
        .collect();
    let (hold, hold_in) = (take(&LONGEST[0]), take(&LONGEST[1]));
    let lists = format!(
        "; job lists since the last line: {} made, {} issued; passes that issued none {}, one {}, two or more {} (most {}); what ended them: {}; those that had issued some: {}; \
         the ring's lock held at {looks} looks by a thread in: {}; held {:.1} ms in a row at most (looked at each ms), mostly in {}",
        take(&LISTS_MADE),
        take(&LISTS_OUT),
        by[0],
        by[1],
        by[2],
        by[3],
        ends(&ENDS),
        ends(&ENDS_AFTER),
        if held.is_empty() { "-".to_owned() } else { held.join(", ") },
        hold as f64 / 1e3,
        DOING_NAMES[hold_in as usize % DOING_NAMES.len()],
    );
    Some(format!(
        "{passes} passes; the ring's lock got at the first try {got}, after a wait {waited}, not at all {not} (waits {us} us, longest {longest}), \
         its owners then: {}; batches found done by our poll {} ({} with no list issued); by the main thread's {} ({} tries found the lock held); \
         the first list, new at the pass: {}; first at the pass before too: {} (longest {} passes); last busy page {} of batch {}, last short of slots {} of {}",
        if owners.is_empty() { "-".to_owned() } else { owners.join(", ") },
        take(&POLLED[0]),
        take(&POLLED[1]),
        mid.0,
        mid.1,
        reasons(0),
        reasons(1),
        take(&STAYED[1]),
        LAST_BUSY[0].load(Relaxed),
        LAST_BUSY[1].load(Relaxed),
        LAST_SLOTS[0].load(Relaxed),
        LAST_SLOTS[1].load(Relaxed),
    ) + if passes_counted == 0 { "" } else { &lists })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_site_names_its_global() {
        for site in &SITES {
            assert_eq!(site.target(), Some(site.global), "{:#x}", site.at);
        }
        // And what is called is what the loader compares.
        let called = victory_loader::stream_pump::CALLED.map(|c| c.0);
        assert_eq!(called, [SCOPE_BEGIN, RING_POLL, SCOPE_END, NOT_BUSY, FIRST_LEVEL]);
        assert_eq!(RETIRE, victory_loader::stream_pump::TITLE.retire_at);
    }

    // The title's part of the test: a texture of the class below is busy if
    // its word says so; its first level lies where its record says.
    static BUSY: AtomicU64 = AtomicU64::new(0);
    /// (Entries that raise, to 4 levels from 3, are never to be asked about:
    /// not busy; the decoy, to 3, always is.)
    unsafe extern "system" fn not_busy(_: usize, entry: u64) -> u8 {
        u8::from(entry >> 61 != 3 && (BUSY.load(Relaxed) == 0 || entry >> 61 > entry & 7))
    }
    unsafe extern "system" fn first_level(at: u64, _: u64) -> u64 {
        at
    }
    /// A status array is its own state here: 1 done, else running.
    fn state(array: usize) -> Option<(bool, u64)> {
        // SAFETY: the test's own memory.
        Some((unsafe { u64_at(array) } == 1, 0))
    }

    /// The globals of a fake title.
    struct Fake {
        image: Vec<u64>,
        more: Vec<Vec<u64>>,
    }

    impl Fake {
        fn base(&self) -> usize {
            self.image.as_ptr() as usize
        }
        fn put<T: Copy>(&mut self, at: usize, value: T) {
            // SAFETY: inside the vector.
            unsafe { ((self.base() + at) as *mut T).write_unaligned(value) }
        }
        /// `n` zeroed words of their own.
        fn room(&mut self, n: usize) -> usize {
            self.more.push(vec![0; n]);
            self.more.last().unwrap().as_ptr() as usize
        }
    }

    fn set<T: Copy>(at: usize, value: T) {
        // SAFETY: a `room` of the fake's.
        unsafe { (at as *mut T).write_unaligned(value) }
    }

    /// Everything of one test, for the statics the fake functions read.
    #[test]
    fn the_first_list_is_told_why_it_waits() {
        // Pages of memory nobody touches cost nothing.
        let mut fake = Fake { image: vec![0u64; (FRAME + 0x1000) / 8], more: Vec::new() };
        let base = fake.base();
        let title = Title { base, not_busy, first_level, state };
        // SAFETY (all): the fake's own memory, all of it laid out below.
        let now = || unsafe { why(&title) };
        fake.put(RING_OLDEST, 0xffu8);
        fake.put(RING_CAPACITY, 16u8);
        fake.put(RING_FREE, 16u8);
        fake.put(RING_BATCH_SLOTS, 0x200u32);
        assert_eq!(now(), Why::Nothing);
        // SAFETY: as above.
        assert_eq!(unsafe { waiting(base) }, []);

        // A list of one entry that lowers a texture from 5 levels to 4.
        let list = fake.room(0x98 / 8);
        fake.put(LISTS_WAITING, list as u64);
        set(list + LIST_DUE, 12u32);
        // SAFETY: as above.
        assert_eq!(unsafe { waiting(base) }, [(list, 0, 12)]);
        fake.put(FRAME, 11u32);
        assert_eq!(now(), Why::NotDue);
        fake.put(FRAME, 12u32);
        let ring = fake.room(4);
        let entries = fake.room(16);
        set(list + LIST_ENTRIES, ring as u64);
        set(ring, entries as u64);
        set(ring + 0x10, 4u32);
        // It wraps: entries 3 and 0.
        set(list + LIST_FIRST, 3u32);
        set(list + LIST_END, 1u32);
        let texture = fake.room(2);
        set(texture, 7u32); // its class
        set(texture + 6, 2u16); // its record
        let textures = fake.room(8);
        let record = fake.room(8);
        fake.put(TEXTURES, textures as u64);
        set(textures + 0x20, record as u64);
        let pool = 0x1_0000_0000u64;
        fake.put(POOL_CPU, pool);
        fake.put(POOL_BYTES, 0x1000_0000u64);
        fake.put(POOL_GPU, 0x9_0000_0000u64);
        set(record + 0x18, pool + 0x40_0000);
        let class = CLASSES + 7 * 0x38;
        fake.put(class, 0x1000_0000u32); // all its levels counted
        fake.put(class + 4, 4u32 | 1 << 24); // 5 levels, small to 1
        // Level 0 starts at 64 pages and is 64 long; level 1 at 16.
        fake.put(class + 0x18, 64u16);
        fake.put(class + 0x1a, 16u16);
        fake.put(class + 0x20, 64u16);
        fake.put(class + 0x28, 1u16);
        // Entry 3 raises: never tested. Entry 0 lowers 5 to 4.
        set(entries + 3 * 0x10, texture as u64 | 3 | 4 << 61);
        set(entries, texture as u64 | 5 | 4 << 61);
        // Past the ring's end, and not of the list: a busy one.
        set(entries + 4 * 0x10, texture as u64 | 5 | 3 << 61);
        BUSY.store(0, Relaxed);
        assert_eq!(now(), Why::Free);
        set(list + LIST_SLOTS, 0x200u32 * 16 - 0x10);
        assert_eq!(now(), Why::Slots { wants: 0x1ff0, left: 0x1ff0 });
        set(list + LIST_SLOTS, 0x200u32 * 16 - 0x11);
        assert_eq!(now(), Why::Free);
        fake.put(RING_SUBMITTED, (512u64 << 20) + 1);
        assert_eq!(now(), Why::Bytes);
        fake.put(RING_SUBMITTED, 0u64);

        // Busy, and no batch has it.
        BUSY.store(1, Relaxed);
        assert_eq!(now(), Why::BusyUnknown);
        // What the title tests: 64 KiB pages from 64 pages past the first
        // level's start (the level above the kept one's offset, as read).
        // SAFETY: as above.
        let ranges = unsafe { tested(&title, u64_at(entries)) };
        assert_eq!(ranges, [(0x44, 0x47)]);
        // Two batches in flight, the second has page 0x45.
        let batches = fake.room(16);
        let seqs = fake.room(16);
        fake.put(RING_BATCHES, batches as u64);
        fake.put(RING_SEQS, seqs as u64);
        fake.put(RING_OLDEST, 15u8);
        fake.put(RING_IN_FLIGHT, 2u8);
        let mut arrays = Vec::new();
        for (index, seq) in [(15usize, 70u64), (0, 71)] {
            let batch = fake.room(16);
            let array = fake.room(1);
            let pages = fake.room(1);
            set(batches + index * 8, batch as u64);
            set(seqs + index * 8, seq);
            set(batch + BATCH_STATUS, array as u64);
            set(batch + BATCH_REQUESTS, 3u32);
            set(batch + BATCH_PAGES, pages as u64);
            set(batch + BATCH_RANGES, 1u32);
            set(pages, if seq == 70 { 0x10u32 | 4 << 21 } else { 0x44u32 | 2 << 21 });
            arrays.push(array);
        }
        let busy = |texture, holder| Why::Busy { page: 0x44, seq: 71, texture, holder };
        assert_eq!(now(), busy(false, Holder::Running));
        // A list issued with that batch: the texture pump's own.
        let issued = fake.room(0x98 / 8);
        set(issued + LIST_SEQ, 71u64);
        fake.put(LISTS_ISSUED, issued as u64);
        assert_eq!(now(), busy(true, Holder::Running));
        set(arrays[1], 1u64);
        assert_eq!(now(), busy(true, Holder::Behind));
        set(arrays[0], 1u64);
        assert_eq!(now(), busy(true, Holder::Unseen));
        // A batch that only neighbours the pages is not its.
        let pages = fake.more.iter().rev().nth(1).unwrap().as_ptr() as usize;
        assert_eq!(unsafe { u64_at(pages) } as u32, 0x44 | 2 << 21);
        set(pages, 0x42u32 | 2 << 21);
        assert_eq!(now(), Why::BusyUnknown);
        assert_ne!(slot(&busy(true, Holder::Unseen)), slot(&busy(false, Holder::Unseen)));
    }

    #[test]
    fn the_counts_are_asked_for() {
        assert!(why_asked(true, Some("1")));
        assert!(!why_asked(true, None) && !why_asked(true, Some("0")) && !why_asked(false, Some("1")));
    }

    #[test]
    fn a_pass_is_told_by_the_lists_it_leaves() {
        let l = |at: usize, end: u32| (at, end, 0);
        let before = [l(1, 5), l(2, 6), l(3, 7)];
        assert_eq!(issued_of(&before, &before), 0);
        assert_eq!(issued_of(&before, &before[2..]), 2);
        assert_eq!(issued_of(&before, &[]), 3);
        assert_eq!(issued_of(&before, &[l(3, 7), l(4, 8)]), 2);
        // Issued, let go, made again and waiting: not the list it was.
        assert_eq!(issued_of(&before, &[l(1, 9)]), 3);
        assert_eq!(issued_of(&[], &before), 0);
    }

    #[test]
    fn what_a_thread_does_is_told_while_it_does_it() {
        // SAFETY: a plain query.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        assert!(doing(Doing::Submit).0.is_none(), "nobody looks");
        DOING.store(true, Relaxed);
        let inside = doing(Doing::Submit);
        assert_eq!(DOING_NAMES[does(me)], "submitting");
        assert_eq!(does(me + 4 * INSIDE.len() as u32), 0, "another thread in the same place");
        drop(inside);
        assert_eq!(does(me), 0);
        DOING.store(false, Relaxed);
    }

    #[test]
    fn the_locks_owners_are_counted() {
        note_owner(0xffff_ffff_0000_0000); // free
        note_owner(7 << 32 | 1);
        note_owner(7 << 32 | 1);
        note_owner(9 << 32);
        let n = |id: u32| OWNERS.iter().find(|o| o.0.load(Relaxed) == id).map_or(0, |o| o.1.load(Relaxed));
        assert_eq!((n(7), n(9), n(u32::MAX)), (2, 1, 0));
    }
}
