//! The streaming path of 2026-11-27 11:55 (commit c84dac9f), which runs
//! while the software page table is off (`VICTORY_SOFT_PAGES` unset or 0,
//! the default): docs/streaming-paths.md.
//!
//! The user's runs of that build streamed well: textures came in fast and
//! nothing froze. Every build from 16:22 on streamed badly with the table
//! off, because the page copier and the title's maps were reworked after
//! 11:55 (copies picked out of order and folded, waits for the copies of a
//! map's own pages only, the page lock let go for the system calls, maps of
//! what a page shows already left alone, runs mapped as one view...). That
//! rework stays in `xmem.rs` for the table's path (`VICTORY_SOFT_PAGES=1`),
//! which builds on it; this is the 11:55 code itself, function for function:
//! - the title's maps ([`map_physical_pages`]) wait for every page-mapping
//!   copy asked before them, and always unmap and map again;
//! - the copies ([`map_alias`], [`map_aliases`], [`map_aliases_later`]) look
//!   their sources up in the views alone;
//! - the copier ([`alias_mapper`]) takes the copies in the order asked, in
//!   groups of [`GROUP`] pages, each group's system calls under the page
//!   lock and the change of mapping ([`change`]), and marks each copy done
//!   in order ([`ALIASES_DONE`]), which DirectStorage's status entries wait
//!   for (`dstorage`: every copy asked before an entry).
//!
//! What both paths share stays in `xmem.rs`: the sections, the page table,
//! `map`, `unmap`, `split`, `show`, the pool of threads for the system
//! calls, and the numbers of the copies asked and done.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::{
    ALIASES_ASKED, ALIASES_DONE, ALIASES_MOVED, Busy, Costed, GROUP, Op, PAGE, Physical, Slice,
    arrange, async_aliases, lean, lift_thread, map, page_table, physical, pool, port_on,
    shown_mut, side_by_side, split, unmap, wait_aliases,
};

/// Whether this path runs: the software page table is off.
pub(super) fn on() -> bool {
    super::soft::level() == 0
}

/// `XMemMapPhysicalPages` as at 11:55: maps `n` pages at `address`, in place
/// of what is mapped there; null `pages` unmaps. Returns `address`, or null
/// if a page or the host fails.
pub(super) fn map_physical_pages(address: *mut c_void, n: usize, pages: *const usize) -> *mut c_void {
    let base = address as usize;
    // After the page-mapping copies asked before ([`map_aliases_later`]; the
    // title does not map this way while it streams).
    wait_aliases();
    // Read before any lock is taken: a fault in title memory may wait for
    // the mapping call that holds them.
    // SAFETY: the title passes `n` page numbers, or null.
    let pages = (!pages.is_null()).then(|| unsafe { std::slice::from_raw_parts(pages, n) }.to_vec());
    if port_on()
        && let Some(pages) = &pages
    {
        arrange(base, pages);
    }
    let mut costed = Costed::begin(Some(n));
    let _called = victory_gpu::timeline::span("the title's XMemMapPhysicalPages");
    let _busy = Busy::begin();
    let mut physical = physical();
    if let Some(costed) = &mut costed {
        costed.waited = costed.started.elapsed().as_nanos() as u64;
    }
    // Until the pages are mapped again: `unmap` takes whole views away and
    // maps what stays of them again, and a mapped view is a reservation
    // until it is committed. A read of title memory in place must not fall
    // into that gap (`victory_gpu::title_memory_remapping`).
    let _changing = victory_gpu::title_memory_remapping();
    unmap(&mut physical, base, n * PAGE);
    let Some(pages) = pages else {
        return address;
    };
    let slices: Vec<Option<Slice>> = {
        let table = page_table();
        pages.iter().map(|page| table.pages.get(page).cloned()).collect()
    };
    let mut i = 0;
    while i < n {
        let Some(first) = slices[i].clone() else {
            tracing::warn!(page = pages[i], "XMemMapPhysicalPages: unknown page");
            return std::ptr::null_mut();
        };
        // One view per run of consecutive slices of one section.
        let run = 1 + slices[i + 1..]
            .iter()
            .zip(1..)
            .take_while(|&(slice, k)| {
                slice.as_ref().is_some_and(|s| {
                    Arc::ptr_eq(&s.section, &first.section) && s.index == first.index + k
                })
            })
            .count();
        if !map(&mut physical, base + i * PAGE, run * PAGE, first) {
            return std::ptr::null_mut();
        }
        i += run;
    }
    address
}

/// `map_alias` as at 11:55: maps the physical pages shown at `[from, from +
/// len)` at `to` as well, in place of what `to` shows; `from` 0 unmaps. Page
/// by page; false if a source page is not mapped physical memory.
pub(super) fn map_alias(to: u64, from: u64, len: u64) -> bool {
    let (to, from, len) = (to as usize, from as usize, len as usize);
    victory_gpu::title_memory_streamed(to, len);
    let _costed = Costed::begin(None);
    let _busy = Busy::begin();
    let mut physical = physical();
    // As in `XMemMapPhysicalPages`: no read in place meets the gap.
    let _changing = victory_gpu::title_memory_remapping();
    unmap(&mut physical, to, len);
    for k in (0..len).step_by(PAGE) {
        if from == 0 {
            break;
        }
        let at = from + k;
        let Some(slice) = physical.slice_at(at) else {
            return false;
        };
        if !map(&mut physical, to + k, PAGE, slice) {
            return false;
        }
    }
    true
}

/// `map_aliases` as at 11:55: [`map_alias`] of many ranges, in order.
pub(super) fn map_aliases(ranges: &[(u64, u64, u64)]) -> bool {
    let _costed = Costed::begin(None);
    lift_thread();
    for &(to, _, len) in ranges {
        victory_gpu::title_memory_streamed(to as usize, len as usize);
    }
    if side_by_side() <= 1 {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    // By the page: the address, and the one whose page it is to show.
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    if pages.iter().any(|p| p.0 % PAGE != 0 || p.1.is_some_and(|from| from % PAGE != 0)) {
        return ranges.iter().all(|&(to, from, len)| map_alias(to, from, len));
    }
    let mut ok = true;
    let mut at = 0;
    while at < pages.len() {
        let _busy = Busy::begin();
        let mut physical = physical();
        let mut ops: Vec<Op> = Vec::new();
        let mut touched = std::collections::HashSet::new();
        for &(to, from) in &pages[at..] {
            // A page the group changes already, or one it would be mapped
            // from: after it.
            if ops.len() == GROUP || touched.contains(&to) || from.is_some_and(|from| touched.contains(&from)) {
                break;
            }
            let slice = from.map(|from| physical.slice_at(from));
            ok &= !matches!(slice, Some(None));
            touched.insert(to);
            ops.push(Op::new(to, slice.flatten()));
            at += 1;
        }
        let _changing = victory_gpu::title_memory_remapping();
        ok &= change(&mut physical, ops);
    }
    ok
}

/// Page-mapping copies to do, in order: the number of each and its pages,
/// their sources looked up when the title asked ([`map_aliases_later`]).
static ALIASES: (Mutex<std::collections::VecDeque<(u64, Vec<Op>)>>, std::sync::Condvar) =
    (Mutex::new(std::collections::VecDeque::new()), std::sync::Condvar::new());

/// `map_aliases_later` as at 11:55: [`map_aliases`], done by a thread of
/// ours after it returns (`async_aliases`). Each page's source (the
/// physical page shown at it now) is looked up here: the title may map
/// other pages there before the thread gets to it. Ranges mapped from one
/// another, or not on whole pages, are mapped in the call, after what was
/// asked before.
pub(super) fn map_aliases_later(ranges: &[(u64, u64, u64)]) -> bool {
    if !async_aliases() {
        return map_aliases(ranges);
    }
    defer_aliases(ranges)
}

/// [`map_aliases_later`] whatever the switch.
pub(super) fn defer_aliases(ranges: &[(u64, u64, u64)]) -> bool {
    for &(to, _, len) in ranges {
        victory_gpu::title_memory_streamed(to as usize, len as usize);
    }
    let pages: Vec<(usize, Option<usize>)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            (0..len as usize).step_by(PAGE).map(move |k| (to as usize + k, (from != 0).then_some(from as usize + k)))
        })
        .collect();
    let targets: std::collections::HashSet<usize> = pages.iter().map(|p| p.0).collect();
    let aligned = pages.iter().all(|p| p.0 % PAGE == 0 && p.1.is_none_or(|from| from % PAGE == 0));
    if !aligned || pages.iter().any(|p| p.1.is_some_and(|from| targets.contains(&from))) {
        wait_aliases();
        return map_aliases(ranges);
    }
    let mut ok = true;
    let ops: Vec<Op> = {
        let physical = physical();
        pages
            .iter()
            .map(|&(to, from)| {
                let slice = from.map(|from| physical.slice_at(from));
                ok &= !matches!(slice, Some(None));
                Op::new(to, slice.flatten())
            })
            .collect()
    };
    if ops.is_empty() {
        return ok;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-alias-mapper".into()).spawn(alias_mapper) {
            tracing::warn!(error = %e, "no thread for page-mapping copies; they are done in the call");
        }
    });
    let (queue, work) = &ALIASES;
    {
        let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
        let number = ALIASES_ASKED.fetch_add(1, Ordering::AcqRel) + 1;
        queue.push_back((number, ops));
    }
    work.notify_one();
    ok
}

/// Does the page-mapping copies asked for ([`map_aliases_later`]), in order,
/// a group of pages at a time under the locks, as [`map_aliases`] does; then
/// writes the status entries that waited for them.
fn alias_mapper() {
    lift_thread();
    let (queue, work) = &ALIASES;
    loop {
        let (number, ops) = {
            let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                match queue.pop_front() {
                    Some(job) => break job,
                    None => queue = work.wait(queue).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let _costed = Costed::begin(None);
        let mut ops = ops.into_iter().peekable();
        let mut ok = true;
        while ops.peek().is_some() {
            let group: Vec<Op> = ops.by_ref().take(GROUP).collect();
            let _busy = Busy::begin();
            let mut physical = physical();
            let _changing = victory_gpu::title_memory_remapping();
            ok &= change(&mut physical, group);
        }
        if !ok {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a page-mapping copy done beside the title failed"));
        }
        ALIASES_DONE.store(number, Ordering::Release);
        {
            let (lock, moved) = &ALIASES_MOVED;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            moved.notify_all();
        }
        super::super::dstorage::aliases_done_now();
    }
}

/// `change` as at 11:55: does `ops`, each of another page, side by side:
/// first what is noted of the pages goes, then the system calls, then what
/// is there now is noted. With `PHYSICAL` and the change of mapping
/// (`title_memory_remapping`) held.
fn change(physical: &mut Physical, mut ops: Vec<Op>) -> bool {
    for op in &mut ops {
        let there = physical
            .views
            .range(..=op.at)
            .next_back()
            .filter(|(base, view)| op.at < **base + view.0)
            .map(|(base, view)| (*base, view.0));
        match there {
            Some((base, PAGE)) if base == op.at => {
                if let Some((size, slice)) = physical.views.remove(&op.at) {
                    shown_mut().forget(op.at, size, &slice);
                }
                victory_gpu::title_memory_unmapping(op.at, PAGE);
                physical.holes.remove(&op.at);
                (op.had, op.own) = (true, lean());
            }
            // Part of a larger view.
            Some(_) => {
                unmap(physical, op.at, PAGE);
            }
            None => {}
        }
        if op.had {
            continue;
        }
        op.own = physical.holes.remove(&op.at) == Some(PAGE) && lean();
        if op.slice.is_some() && !op.own {
            // Cut out of a larger placeholder here, not side by side: a
            // thread that maps a piece while others cut the same one can
            // fail.
            split(op.at, PAGE);
            op.own = true;
        }
    }
    let done = pool::all(ops);
    let mut ok = true;
    for (op, done) in done {
        match op.slice {
            Some(slice) if done => {
                // As in `map`.
                shown_mut().note(op.at, PAGE, &slice);
                victory_gpu::title_memory_remapped(op.at, PAGE);
                victory_gpu::title_memory_view(op.at, PAGE, slice.section.handle as usize, (slice.index * PAGE) as u64);
                physical.views.insert(op.at, (PAGE, slice));
            }
            None if op.had && done => {
                physical.holes.insert(op.at, PAGE);
            }
            _ => ok &= done,
        }
    }
    ok
}
