//! The card's memory and the PC's memory shared with the card, by what made
//! it (`VICTORY_VRAM_LEDGER`, on; `0`: nothing noted).
//!
//! The policy's line (`crate::vram::tick`) knows the render targets, the
//! blocks of textures and the card copies of buffers; in session
//! play-20261127-165235 3,041 to 3,554 MB of the 12,000 MB in use were "the
//! rest", and 14,165 MB of the PC's memory shared with the card had no
//! breakdown at all. Each buffer, block and committed texture the layer
//! makes is noted here with its bytes and what made it (the line of code
//! that asked for a buffer, or a name), and leaves the count when the
//! system frees it: an object of ours the resource holds as private data
//! says so on its last release (as `crate::pool` gives a texture's piece
//! back). One line every five seconds gives the twenty makers that hold the
//! most of each memory, and the twenty largest objects alive.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Object;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Whether objects are noted (`VICTORY_VRAM_LEDGER`; `0`: none).
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_VRAM_LEDGER")
}

/// Makers noted apart; the last slot takes every maker past those.
const SLOTS: usize = 256;
/// Objects of this many bytes and more are also noted one by one.
const BIG: u64 = 16 << 20;

/// Each slot's maker and whether its memory is the card's own.
static NAMES: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
/// Per slot: objects alive, their bytes, the most bytes ever alive at once,
/// objects made since the start.
static COUNTS: [[AtomicU64; 4]; SLOTS] = [const { [const { AtomicU64::new(0) }; 4] }; SLOTS];
/// The big objects alive, by a number of ours: slot, bytes, what.
static BIGS: std::sync::LazyLock<Mutex<HashMap<u64, (usize, u64, String)>>> = std::sync::LazyLock::new(Default::default);
static NEXT_BIG: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The slot of maker `name`, its memory the card's own (`local`) or the
/// PC's shared with the card.
pub(crate) fn slot(name: &str, local: bool) -> usize {
    let mut names = lock(&NAMES);
    if let Some(i) = names.iter().position(|(n, l)| n == name && *l == local) {
        return i;
    }
    if names.len() >= SLOTS - 1 {
        return SLOTS - 1;
    }
    names.push((name.to_owned(), local));
    names.len() - 1
}

/// [`slot`] kept in `cell`, for a maker named once.
pub(crate) fn slot_in(cell: &'static OnceLock<usize>, name: &str, local: bool) -> usize {
    *cell.get_or_init(|| slot(name, local))
}

/// The slot of buffers of `kind` made at the line `caller`.
pub(crate) fn slot_at(kind: &str, caller: &'static std::panic::Location<'static>, local: bool) -> usize {
    if !on() {
        return SLOTS - 1;
    }
    let file = caller.file();
    let file = file.rsplit_once("src").map_or(file, |(_, f)| f.trim_start_matches(['/', '\\']));
    slot(&format!("{kind} made at {file}:{}", caller.line()), local)
}

/// Buffers are given memory in 64 KiB steps.
pub(crate) fn buffer_bytes(size: u64) -> u64 {
    size.max(1).next_multiple_of(64 << 10)
}

/// The count's side of an object noted: in the counts while it lives.
#[repr(C)]
struct Entry {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    slot: usize,
    bytes: u64,
    /// Its number among the big ones; 0: not one.
    big: u64,
}

impl Entry {
    fn new(slot: usize, bytes: u64, what: impl FnOnce() -> String) -> Box<Entry> {
        let slot = slot.min(SLOTS - 1);
        let c = &COUNTS[slot];
        c[0].fetch_add(1, Relaxed);
        let now = c[1].fetch_add(bytes, Relaxed) + bytes;
        c[2].fetch_max(now, Relaxed);
        c[3].fetch_add(1, Relaxed);
        let big = if bytes >= BIG {
            let n = NEXT_BIG.fetch_add(1, Relaxed);
            lock(&BIGS).insert(n, (slot, bytes, what()));
            n
        } else {
            0
        };
        Box::new(Entry { methods: &METHODS.0, references: AtomicU32::new(1), slot, bytes, big })
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        let c = &COUNTS[self.slot];
        c[0].fetch_sub(1, Relaxed);
        c[1].fetch_sub(self.bytes, Relaxed);
        if self.big != 0 {
            lock(&BIGS).remove(&self.big);
        }
    }
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static METHODS: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Entry>()).references.fetch_add(1, Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Entry>()).references.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this.cast::<Entry>()));
        }
        left
    }
}

/// Notes `object` (a resource or a heap) of `bytes` made by the maker of
/// `slot`; `what` names it if it is a big one. Noting the same object again
/// takes the place of the note before (its count goes).
pub(crate) fn note(object: &impl Interface, slot: usize, bytes: u64, what: impl FnOnce() -> String) {
    const KEY: GUID = GUID::from_u128(0x3c1d_9b7e_51a4_4f0e_8e62_a0b5_17c4_d2f9);
    if !on() || bytes == 0 {
        return;
    }
    let Ok(object) = object.cast::<ID3D12Object>() else { return };
    let made = Box::into_raw(Entry::new(slot, bytes, what));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the resource takes its own. If the resource does
    // not take it, the drop is its last release: the counts are as before.
    unsafe {
        let entry = IUnknown::from_raw(made.cast());
        let _ = object.SetPrivateDataInterface(&KEY, &entry);
    }
}

/// What the system counted of the card's own memory before and after work
/// whose objects are made elsewhere (the FidelityFX upscaler's own textures,
/// made by its DLL; the swap chain's buffers, made by DXGI), by a name: the
/// sum of the changes (MB can go either way: a context destroyed is
/// measured too) and how many times. Other threads make and free memory
/// meanwhile, so one look is an estimate; these are made once or seldom, at
/// quiet moments (a resolution change, a menu).
static MEASURED: Mutex<Vec<(String, i64, u64)>> = Mutex::new(Vec::new());

/// Runs `f`, and counts what the card's own memory in use changed by
/// meanwhile under `name` ([`MEASURED`]), when the ledger is on and the
/// host has a card.
pub(crate) fn measured<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let host = on().then(crate::host::host).flatten();
    let before = host.and_then(|h| h.video_memory()).map(|m| m[1]);
    let out = f();
    if let (Some(before), Some(after)) = (before, host.and_then(|h| h.video_memory()).map(|m| m[1])) {
        let change = after as i64 - before as i64;
        let mut measured = lock(&MEASURED);
        match measured.iter_mut().find(|m| m.0 == name) {
            Some(m) => {
                m.1 += change;
                m.2 += 1;
            }
            None => measured.push((name.to_owned(), change, 1)),
        }
        tracing::info!(
            what = name,
            mb = change >> 20,
            "the card's own memory in use changed meanwhile (VICTORY_VRAM_LEDGER: made outside the layer's own makers)"
        );
    }
    out
}

/// The bytes [`measured`] counted in all (those of them still alive, as far
/// as their destruction was measured too).
pub(crate) fn measured_total() -> i64 {
    lock(&MEASURED).iter().map(|m| m.1).sum()
}

/// [`MEASURED`] for the ledger's line.
fn measured_list() -> String {
    let measured = lock(&MEASURED);
    if measured.is_empty() {
        return "none".into();
    }
    measured.iter().map(|(name, bytes, n)| format!("{name} {} MB ({n} looks)", bytes >> 20)).collect::<Vec<_>>().join(", ")
}

/// One maker's part: its name, whether the card's own memory, objects
/// alive, their bytes, the most bytes at once, objects made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Part {
    pub(crate) name: String,
    pub(crate) local: bool,
    pub(crate) alive: u64,
    pub(crate) bytes: u64,
    pub(crate) peak: u64,
    pub(crate) made: u64,
}

/// Every maker's part, the most bytes first.
pub(crate) fn parts() -> Vec<Part> {
    let names = lock(&NAMES).clone();
    let mut parts: Vec<Part> = (0..SLOTS)
        .filter_map(|i| {
            let c = &COUNTS[i];
            let made = c[3].load(Relaxed);
            if made == 0 {
                return None;
            }
            let (name, local) = names.get(i).cloned().unwrap_or_else(|| ("other makers".into(), true));
            Some(Part { name, local, alive: c[0].load(Relaxed), bytes: c[1].load(Relaxed), peak: c[2].load(Relaxed), made })
        })
        .collect();
    parts.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    parts
}

/// Bytes noted alive: the card's own, the PC's shared with the card.
pub(crate) fn totals() -> [u64; 2] {
    let names = lock(&NAMES);
    let mut t = [0u64; 2];
    for (i, c) in COUNTS.iter().enumerate() {
        let local = names.get(i).is_none_or(|n| n.1);
        t[usize::from(!local)] += c[1].load(Relaxed);
    }
    t
}

/// The `n` largest objects alive: bytes, what, its maker's name.
pub(crate) fn largest(n: usize) -> Vec<(u64, String, String)> {
    let names = lock(&NAMES).clone();
    let mut bigs: Vec<(u64, String, String)> = lock(&BIGS)
        .values()
        .map(|(slot, bytes, what)| (*bytes, what.clone(), names.get(*slot).map_or_else(|| "other makers".into(), |n| n.0.clone())))
        .collect();
    bigs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    bigs.truncate(n);
    bigs
}

/// The ledger's line: the card's own memory and the PC's shared with the
/// card noted, the twenty makers of each that hold the most, and the twenty
/// largest objects alive. `None` while nothing is noted.
pub(crate) fn line() -> Option<String> {
    if !on() {
        return None;
    }
    let parts = parts();
    if parts.is_empty() {
        return None;
    }
    let mb = |b: u64| (b as f64) / f64::from(1 << 20);
    let [local, shared] = totals();
    let list = |local: bool| {
        parts
            .iter()
            .filter(|p| p.local == local && p.bytes > 0)
            .take(20)
            .map(|p| format!("{} {:.0} MB in {} (most {:.0} MB, {} made)", p.name, mb(p.bytes), p.alive, mb(p.peak), p.made))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let big = largest(20)
        .into_iter()
        .map(|(bytes, what, maker)| format!("{what} {:.0} MB ({maker})", mb(bytes)))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "video memory by what made it (VICTORY_VRAM_LEDGER): the card's own {:.0} MB noted: {}; the PC's shared with the card {:.0} MB noted: {}; the largest alive: {}; measured around work that makes its objects elsewhere (the card's own memory in use before and after): {}",
        mb(local),
        list(true),
        mb(shared),
        list(false),
        if big.is_empty() { "none of 16 MB or more".into() } else { big },
        measured_list(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An entry as `note` makes it, released as the resource would.
    fn noted(slot: usize, bytes: u64, what: &str) -> *mut c_void {
        Box::into_raw(Entry::new(slot, bytes, || what.to_owned())).cast()
    }

    #[test]
    fn an_object_counts_while_it_lives_and_its_peak_stays() {
        let s = slot("test: a maker that lives and goes", true);
        let a = noted(s, 3 << 20, "a");
        let b = noted(s, 5 << 20, "b");
        let c = &COUNTS[s];
        assert_eq!((c[0].load(Relaxed), c[1].load(Relaxed)), (2, 8 << 20));
        // SAFETY: entries of ours, one reference each.
        unsafe {
            add_ref(a);
            assert_eq!(release(a), 1);
            assert_eq!(release(a), 0);
        }
        assert_eq!((c[0].load(Relaxed), c[1].load(Relaxed), c[2].load(Relaxed), c[3].load(Relaxed)), (1, 5 << 20, 8 << 20, 2));
        // SAFETY: as above.
        unsafe { release(b) };
        assert_eq!(c[1].load(Relaxed), 0);
        let part = parts().into_iter().find(|p| p.name == "test: a maker that lives and goes").unwrap();
        assert_eq!((part.alive, part.bytes, part.peak, part.made, part.local), (0, 0, 8 << 20, 2, true));
    }

    #[test]
    fn big_objects_are_listed_one_by_one_until_they_go() {
        let s = slot("test: big objects", false);
        let big = noted(s, 40 << 20, "test: a 40 MB thing");
        let small = noted(s, 1 << 20, "test: a small thing");
        let names: Vec<String> = largest(usize::MAX).into_iter().map(|b| b.1).collect();
        assert!(names.iter().any(|n| n == "test: a 40 MB thing"));
        assert!(!names.iter().any(|n| n == "test: a small thing"));
        // SAFETY: entries of ours, one reference each.
        unsafe {
            release(big);
            release(small);
        }
        assert!(!largest(usize::MAX).into_iter().any(|b| b.1 == "test: a 40 MB thing"));
    }

    #[test]
    fn makers_are_named_once_and_by_line() {
        let a = slot("test: named once", true);
        assert_eq!(slot("test: named once", true), a);
        assert_ne!(slot("test: named once", false), a);
        static CELL: OnceLock<usize> = OnceLock::new();
        assert_eq!(slot_in(&CELL, "test: named once", true), a);
        let here = std::panic::Location::caller();
        let at = slot_at("test buffer", here, true);
        assert!(lock(&NAMES)[at].0.starts_with("test buffer made at "));
        assert_eq!(buffer_bytes(1), 64 << 10);
        assert_eq!(buffer_bytes(64 << 10), 64 << 10);
        assert_eq!(buffer_bytes((64 << 10) + 1), 128 << 10);
    }
}
