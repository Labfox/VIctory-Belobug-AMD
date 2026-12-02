//! What a submission reads ahead of a write it stands behind, counted and
//! named (`VICTORY_EARLY_READS`).
//!
//! On the console the card and the processors share one memory: whatever
//! stands behind a write in the order of the lists reads what it wrote. Here
//! a write by shaders, or by a copy at its place in a list ([`place`]), goes
//! into one host copy of the memory, and into title memory when its flight
//! lands. What reads the same bytes through that host copy is in order on the
//! card. What reads them another way takes them from title memory while its
//! submission is prepared, and unless something waits for the landing it
//! takes what stood there before the write: another host copy that is brought
//! up to date (a window of memory outside buffers, a buffer of an overlapping
//! one, a view's own bytes, `crate::shadow::exact`), a fill of upload memory,
//! a texture, rectangles made into triangles. With nothing in the air and the
//! write in an earlier submission there is no difference, so such a read is
//! wrong only now and then, for as long as a flight happens to be in the air.
//!
//! Who waits: a fill, a texture and a title copy for everything flights in
//! the air write (`blocked_by`; a fill may be done on the card instead, out of
//! the one host copy the flights write, [`card_steps`]); a refresh for a copy
//! done on the card in front of the lists (`copied_read`). Nothing waits for
//! the rest, which is what is counted here ([`KINDS`]). The title's frames in
//! two captures have none of it but one refresh of constants (what picks its
//! views by index is not in them), so nothing is waited for by default:
//! `VICTORY_PLACED_OTHERS` does, and a run that counts some while the picture
//! breaks is what would make it the default.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::*;
use crate::shadow::Shadow;

/// What is counted (`VICTORY_EARLY_READS`): `1` (the default) reads of the
/// title's copies at their place, which are few (some 30 a frame) and cost
/// next to nothing to look for; `2` every kind, of whatever shaders are
/// declared to write (for a run that is to settle the question); `0` nothing.
pub(super) fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| match std::env::var("VICTORY_EARLY_READS").ok().as_deref() {
        Some("0") => 0,
        Some("2") => 2,
        _ => 1,
    })
}

/// Whether the lists note which program is bound where in their steps
/// ([`Programs`]).
fn names() -> bool {
    cfg!(feature = "diagnostics") || stage() > 1
}

/// The kinds, as the log names them.
const KINDS: [&str; 8] = [
    "through another host copy, what a copy at its place earlier in the submission put",
    "through another host copy, what a copy at its place in a flight put",
    "through another host copy, what a flight's shaders write",
    "through another host copy, what shaders earlier in the submission write",
    "by a fill of upload memory, what shaders earlier in the submission write",
    "by a texture, what shaders earlier in the submission write",
    "by a step of ours, what a flight's shaders write",
    "by a title copy or a step of ours, what shaders earlier in the submission write",
];

const PLACED: usize = 0;
pub(super) const PLACED_FLYING: usize = 1;
pub(super) const FLYING: usize = 2;
pub(super) const EARLIER: usize = 3;
pub(super) const FILL: usize = 4;
const TEXTURE: usize = 5;
const STEP_FLYING: usize = 6;
const STEP_EARLIER: usize = 7;

/// Since the last frame-rate line, by kind; those of memory shaders write in
/// place (the title's heap of 32-bit addresses, declared whole by a view of
/// all of it) apart.
static COUNTS: [[AtomicU64; KINDS.len()]; 2] = [const { [const { AtomicU64::new(0) }; KINDS.len()] }; 2];

/// Since the start, by kind (the tests').
#[cfg(test)]
static ALL: [AtomicU64; KINDS.len()] = [const { AtomicU64::new(0) }; KINDS.len()];

/// How often each pair was counted: the kind, the host copies written and
/// read through.
type Named = std::collections::HashMap<(usize, (u64, u64), (u64, u64)), u64>;
static NAMED: Mutex<Option<Named>> = Mutex::new(None);

/// Pairs named at most: each is a line of the log, and one more at 100 and
/// 10,000 times.
const MOST_NAMED: usize = 96;

/// Which program a list has bound where in its steps, for the log.
#[derive(Default)]
pub(super) struct Programs {
    names: std::collections::HashMap<usize, String, std::hash::BuildHasherDefault<AddressHash>>,
    /// From which step on, which pipeline.
    bound: Vec<(u32, usize)>,
}

impl Programs {
    /// The list, with `steps` steps so far, binds the pipeline at `pso`.
    pub(super) fn bind(&mut self, steps: usize, pso: usize, name: &str) {
        if !names() {
            return;
        }
        self.names.entry(pso).or_insert_with(|| name.to_owned());
        match self.bound.last_mut() {
            Some(last) if last.0 == steps as u32 => last.1 = pso,
            _ => self.bound.push((steps as u32, pso)),
        }
    }

    /// What is bound.
    #[cfg(feature = "diagnostics")]
    pub(super) fn last(&self) -> Option<String> {
        self.names.get(&self.bound.last()?.1).cloned()
    }

    /// For the frame recording: how many times a program was bound, the first
    /// of them and the last.
    #[cfg(feature = "diagnostics")]
    pub(super) fn said(&self) -> String {
        let name = |b: Option<&(u32, usize)>| b.and_then(|b| self.names.get(&b.1)).map_or("", String::as_str);
        format!("{} from {} to {}", self.bound.len(), name(self.bound.first()), name(self.bound.last()))
    }

    /// What was bound at `step`.
    fn at(&self, step: usize) -> String {
        if !names() {
            return String::new();
        }
        let i = self.bound.partition_point(|b| b.0 as usize <= step);
        let name = i.checked_sub(1).and_then(|i| self.names.get(&self.bound[i].1));
        name.cloned().unwrap_or_else(|| "no program of the title's".to_owned())
    }

    /// Empties the recorded bindings while keeping modest collection
    /// capacities so list resets do not churn the heap in diagnostics builds.
    pub(super) fn clear(&mut self, cap_most: usize) {
        self.names.clear();
        if self.names.capacity() > cap_most {
            self.names.shrink_to(cap_most);
        }
        self.bound.clear();
        if self.bound.capacity() > cap_most {
            self.bound.shrink_to(cap_most);
        }
    }
}

/// A write that title memory does not have yet.
struct Write {
    from: usize,
    to: usize,
    /// The host copy it goes through, by its address; 0: none (a texture that
    /// comes back, a value behind a flight).
    copy: usize,
    span: (u64, u64),
    in_place: bool,
    flying: bool,
    placed: bool,
    /// What wrote it.
    by: String,
}

/// The writes of flights ahead of a submission, and of its own lists so far,
/// that title memory does not have.
#[derive(Default)]
pub(super) struct Unlanded {
    writes: Vec<Write>,
    /// Their ranges, in order and joined.
    all: Vec<(usize, usize)>,
    /// How many of `writes` are in `all`.
    joined: usize,
    seen: std::collections::HashSet<(usize, usize, usize), std::hash::BuildHasherDefault<AddressHash>>,
}

/// The copies at their place of flights in the air. (Title memory has what it
/// took of them, so their declared writes are none that anything reads early.)
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());

struct Kept {
    from: usize,
    to: usize,
    /// The host copy it went into, by its address.
    copy: usize,
    span: (u64, u64),
    /// A fill went through it ([`place::Placed::through`]): what reads it
    /// elsewhere waits, as the fill did.
    through: bool,
    /// Title memory took it when its submission was prepared.
    taken: bool,
}

/// Whether `steps[i]`, a declared write, is that of the copy at its place
/// behind it: not shaders', and title memory may have taken it.
pub(super) fn of_a_copy(steps: &[Step], i: usize) -> bool {
    match (steps.get(i), steps.get(i + 1)) {
        (Some(&Step::GpuWrite(_, at, len)), Some(Step::Placed(p))) => p.dst == at && p.len == len,
        _ => false,
    }
}

/// [`KEPT`] without what has landed: `written` is what flights in the air
/// write, and a copy's destination is declared for as long as its flight is.
fn kept(written: &[(usize, usize)]) -> std::sync::MutexGuard<'static, Vec<Kept>> {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|k| touches(written, k.from, k.to));
    kept
}

/// Whether `runs` bring up to date, through another host copy than it went
/// into, bytes that a copy at its place in a flight put and title memory does
/// not have: such a submission waits for it with `VICTORY_PLACED_OTHERS=1`
/// ([`place::others`]; `2`: for whatever flights' shaders write there), and
/// always where a fill went through that copy instead of waiting.
pub(super) fn read_elsewhere(line: &Line, runs: &[&HostList]) -> bool {
    let asked = place::others();
    if line.written.is_empty() {
        return false;
    }
    // From, to, the host copy.
    let mut writes: Vec<(usize, usize, usize)> = {
        let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
        let wanted = |k: &&Kept| (asked > 0 || k.through) && !k.taken && touches(&line.written, k.from, k.to);
        kept.iter().filter(wanted).map(|k| (k.from, k.to, k.copy)).collect()
    };
    if asked > 1 {
        let taken = taken_copies();
        // (Not what is written in place: the heap the constants are in is
        // declared whole, and every refresh of some would wait.)
        let write = |w: &card_steps::Writer| {
            let copy = w.shadow()?;
            let (from, to) = w.range();
            let key = (from, to, Arc::as_ptr(copy) as usize);
            (!copy.in_place() && !taken.contains(&key)).then_some(key)
        };
        writes.extend(card_steps::writers(&line.line).iter().filter_map(write));
        writes.extend(line.landing.iter().filter_map(write));
        writes.sort_unstable();
        writes.dedup();
    }
    if writes.is_empty() {
        return false;
    }
    reads_any(&writes, runs, asked > 1)
}

/// The copies of [`KEPT`] that title memory took: from, to, the host copy.
fn taken_copies() -> std::collections::HashSet<(usize, usize, usize)> {
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    // (A range that title memory did not take from a later copy is not here.)
    let left: std::collections::HashSet<_> = kept.iter().filter(|k| !k.taken).map(|k| (k.from, k.to, k.copy)).collect();
    kept.iter().filter(|k| k.taken).map(|k| (k.from, k.to, k.copy)).filter(|k| !left.contains(k)).collect()
}

/// Whether `runs` bring up to date, through another host copy, bytes that
/// `writes` (from, to, the host copy by its address) puts, or, if `steps`,
/// read some of them in a step of ours.
fn reads_any(writes: &[(usize, usize, usize)], runs: &[&HostList], steps: bool) -> bool {
    let mut all = Vec::new();
    join_ranges(&mut all, writes.iter().map(|w| (w.0, w.1)));
    runs.iter().any(|list| {
        list.deferred().copies.iter().any(|step| match step {
            &Step::Host(_, (from, to)) => steps && touches(&all, from, to),
            Step::Refresh(shadow, at, len) if touches(&all, *at, *at + *len) && !shadow.in_place() => {
                let own = Arc::as_ptr(shadow) as usize;
                let (at, to) = (*at, *at + *len);
                writes.iter().filter(|w| w.2 != own && w.0 < to && at < w.1).any(|w| {
                    // (Not where the flights write this copy there as well.)
                    !writes.iter().any(|o| o.2 == own && o.0 <= w.0.max(at) && w.1.min(to) <= o.1)
                })
            }
            _ => false,
        })
    })
}

/// As [`read_elsewhere`], for a part to be prepared with those ahead of it
/// (`crate::host::joinable`): whether `next` reads so what `ahead` writes.
pub(super) fn joined_elsewhere(ahead: &[&HostList], next: &[&HostList]) -> bool {
    let asked = place::others();
    if asked == 0 {
        return false;
    }
    let mut writes: Vec<(usize, usize, usize)> = Vec::new();
    for list in ahead {
        for step in &list.deferred().copies {
            match step {
                Step::Placed(p) => writes.push((p.dst, p.dst + p.len, Arc::as_ptr(&p.shadow) as usize)),
                Step::GpuWrite(shadow, at, len) if asked > 1 && !shadow.in_place() => {
                    writes.push((*at, *at + *len, Arc::as_ptr(shadow) as usize));
                }
                _ => {}
            }
        }
    }
    writes.sort_unstable();
    writes.dedup();
    !writes.is_empty() && reads_any(&writes, next, asked > 1)
}

/// Before which of `runs` a submission is cut, so that what the rest reads on
/// the CPU of the writes ahead of it has landed, or is done on the card, when
/// the rest is prepared (`VICTORY_CUT_READS=1`; off: never, as before).
///
/// The lists of one call are prepared together, in front of the first. A fill
/// of upload memory, a texture's bytes or a copy taken on the CPU in a later
/// list, of what shaders of an earlier one write, reads what stood there
/// before them. Between calls of the title the same read waits for the flight
/// (`blocked_by`; parts prepared together, `joinable`, are refused for it: 1.7
/// to 2.1 times a frame, so the title does read that way); and
/// `VICTORY_TITLE_SUBMIT_MERGE` makes one call of up to three. Counted
/// (`VICTORY_EARLY_READS=2`) and not cut by default: no run has shown one.
pub(super) fn cut_for(runs: &[&HostList]) -> Option<usize> {
    static ON: OnceLock<bool> = OnceLock::new();
    if runs.len() < 2 || !*ON.get_or_init(|| crate::switch::on("VICTORY_CUT_READS")) {
        return None;
    }
    cut(runs)
}

fn cut(runs: &[&HostList]) -> Option<usize> {
    let mut written: Vec<(usize, usize)> = Vec::new();
    for (i, list) in runs.iter().enumerate() {
        let deferred = list.deferred();
        let reads = |step: &Step| match step {
            &Step::Fill(_, src, len, _) => touches(&written, src, src + len),
            &Step::Copy(dst, src, len) => touches(&written, src, src + len) || touches(&written, dst, dst + len),
            Step::Texture(upload) => {
                let (at, len) = upload.staging.memory();
                touches(&written, at, at + len)
            }
            &Step::Host(_, (from, to)) => touches(&written, from, to),
            Step::Placed(p) => p.reads_on_cpu() && touches(&written, p.src, p.src + p.len),
            _ => false,
        };
        if !written.is_empty() && deferred.copies.iter().any(reads) {
            return Some(i);
        }
        // (Not what is written in place: declared whole for a view of all of
        // the heap that the constants are in.)
        let mut more: Vec<(usize, usize)> = Vec::new();
        for (k, step) in deferred.copies.iter().enumerate() {
            if let Step::GpuWrite(shadow, at, len) = step
                && !shadow.in_place()
                && !more.contains(&(*at, *at + *len))
                && !of_a_copy(&deferred.copies, k)
            {
                more.push((*at, *at + *len));
            }
        }
        join_ranges(&mut written, more);
    }
    None
}

impl Unlanded {
    /// Before the steps of a submission are done, `written` being what flights
    /// in the air write.
    pub(super) fn begin(written: &[(usize, usize)]) -> Unlanded {
        let mut out = Unlanded::default();
        {
            let kept = kept(written);
            if stage() == 0 {
                return out;
            }
            out.writes.extend(kept.iter().filter(|k| !k.taken).map(|k| Write {
                from: k.from,
                to: k.to,
                copy: k.copy,
                span: k.span,
                in_place: false,
                flying: true,
                placed: true,
                by: String::new(),
            }));
        }
        if stage() > 1 {
            out.seen.extend(kept(written).iter().map(|k| (k.from, k.to, k.copy)));
            let line = line();
            let mut add = |shadow: Option<&Arc<Shadow>>, (from, to): (usize, usize)| {
                let copy = shadow.map_or(0, |s| Arc::as_ptr(s) as usize);
                if from < to && out.seen.insert((copy, from, to)) {
                    out.writes.push(Write {
                        from,
                        to,
                        copy,
                        span: shadow.map_or((0, 0), |s| s.span()),
                        in_place: shadow.is_some_and(|s| s.in_place()),
                        flying: true,
                        placed: false,
                        by: String::new(),
                    });
                }
            };
            card_steps::writers(&line.line).iter().for_each(|w| add(w.shadow(), w.range()));
            line.landing.iter().for_each(|w| add(w.shadow(), w.range()));
            for item in &line.line {
                if let Late::Run(flight) = item {
                    flight.texture_back_ranges.iter().for_each(|&r| add(None, r));
                }
            }
            drop(line);
            out.seen.clear();
        }
        out
    }

    /// A copy at its place; `taken`: title memory took it.
    pub(super) fn placed(&mut self, p: &place::Placed, taken: bool, programs: &Programs, step: usize) {
        if taken && stage() < 2 && place::others() < 2 || stage() == 0 && place::others() == 0 && !p.through {
            return;
        }
        let (copy, span) = (Arc::as_ptr(&p.shadow) as usize, p.shadow.span());
        let (from, to, through) = (p.dst, p.dst + p.len, p.through);
        KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(Kept { from, to, copy, span, through, taken });
        if stage() > 0 && !taken {
            self.writes.push(Write {
                from,
                to,
                copy,
                span,
                in_place: false,
                flying: false,
                placed: true,
                by: programs.at(step),
            });
        }
    }

    /// Shaders of the list write `[at, at + len)` through `shadow`. (Not for
    /// the writes a copy at its place declares: [`of_a_copy`].)
    pub(super) fn written(&mut self, shadow: &Arc<Shadow>, at: usize, len: usize, programs: &Programs, step: usize) {
        let copy = Arc::as_ptr(shadow) as usize;
        if stage() < 2 || !self.seen.insert((copy, at, at + len)) {
            return;
        }
        self.writes.push(Write {
            from: at,
            to: at + len,
            copy,
            span: shadow.span(),
            in_place: shadow.in_place(),
            flying: false,
            placed: false,
            by: programs.at(step),
        });
    }

    /// Whether any of the writes is over `[from, to)`.
    fn meets(&mut self, from: usize, to: usize) -> bool {
        if self.joined < self.writes.len() {
            let new = self.writes[self.joined..].iter().map(|w| (w.from, w.to));
            join_ranges(&mut self.all, new);
            self.joined = self.writes.len();
        }
        touches(&self.all, from, to)
    }

    /// `[at, at + len)` of `shadow` is brought up to date.
    pub(super) fn refreshed(&mut self, shadow: &Arc<Shadow>, at: usize, len: usize, programs: &Programs, step: usize) {
        if self.writes.is_empty() || !self.meets(at, at + len) || shadow.in_place() {
            return;
        }
        let own = Arc::as_ptr(shadow) as usize;
        let others = || self.writes.iter().rev().filter(|w| w.copy != own && w.from < at + len && at < w.to);
        // (Not where this copy is written as well: its bytes there are the
        // card's, whatever title memory holds.)
        let itself = |w: &Write| {
            let (from, to) = (w.from.max(at), w.to.min(at + len));
            self.writes.iter().any(|o| o.copy == own && o.from <= from && to <= o.to)
        };
        // (What a copy at its place put first: its flight declared it too.)
        let found = || others().filter(|w| !itself(w));
        if let Some(w) = found().find(|w| w.placed).or_else(|| found().next()) {
            let kind = match (w.placed, w.flying) {
                (true, false) => PLACED,
                (true, true) => PLACED_FLYING,
                (false, true) => FLYING,
                (false, false) => EARLIER,
            };
            say(kind, w, (at, len), shadow.span(), &programs.at(step));
        }
    }

    /// `step` of the list, which may read title memory on the CPU.
    pub(super) fn read(&mut self, reads: &Step, programs: &Programs, step: usize) {
        if stage() < 2 || self.writes.is_empty() {
            return;
        }
        let (kind, from, to) = match reads {
            &Step::Fill(_, src, len, _) => (FILL, src, src + len),
            &Step::Copy(_, src, len) => (STEP_EARLIER, src, src + len),
            Step::Texture(upload) => {
                let (at, len) = upload.staging.memory();
                (TEXTURE, at, at + len)
            }
            &Step::Host(_, (from, to)) if from < to => (STEP_EARLIER, from, to),
            _ => return,
        };
        if !self.meets(from, to) {
            return;
        }
        // (For what flights write all but the steps of ours waited; and for
        // copies at their place, `place::read_by`.)
        let host = matches!(reads, Step::Host(..));
        let early = |w: &&Write| w.from < to && from < w.to && !w.placed && (host || !w.flying);
        if let Some(w) = self.writes.iter().rev().find(early) {
            let kind = if w.flying { STEP_FLYING } else { kind };
            say(kind, w, (from, to - from), (from as u64, (to - from) as u64), &programs.at(step));
        }
    }
}

/// Counts a read of `read` through `reader` ahead of `w`, and names it if it
/// is new.
fn say(kind: usize, w: &Write, read: (usize, usize), reader: (u64, u64), by: &str) {
    COUNTS[usize::from(w.in_place)][kind].fetch_add(1, Ordering::Relaxed);
    // (Not what is written in place: the title's heap, declared whole.)
    #[cfg(feature = "diagnostics")]
    if !w.in_place {
        crate::flashrec::note(|| {
            format!(
                "early {kind} write {:#x}+{:#x} of {:#x} by {} read {:#x}+{:#x} of {:#x}+{:#x} by {by}",
                w.from,
                w.to - w.from,
                w.span.0,
                w.by,
                read.0,
                read.1,
                reader.0,
                reader.1
            )
        });
    }
    #[cfg(test)]
    ALL[kind].fetch_add(1, Ordering::Relaxed);
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    let named = named.get_or_insert_with(Named::new);
    let key = (kind, w.span, reader);
    if !named.contains_key(&key) && named.len() >= MOST_NAMED {
        return;
    }
    let n = named.entry(key).or_insert(0);
    *n += 1;
    if !matches!(*n, 1 | 100 | 10_000) {
        return;
    }
    tracing::warn!(
        so_far = *n,
        frame = crate::frame::current(),
        write = format_args!("{:#x}+{:#x}", w.from, w.to - w.from),
        through = format_args!("{:#x}+{:#x}{}", w.span.0, w.span.1, if w.in_place { " in place" } else { "" }),
        by = w.by,
        read = format_args!("{:#x}+{:#x}", read.0, read.1),
        of = format_args!("{:#x}+{:#x}", reader.0, reader.1),
        reader = by,
        "read too early: {} (VICTORY_PLACED_OTHERS=1 waits for copies at their place, 2 for flights' shaders too)",
        KINDS[kind]
    );
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    aside::log(frames);
    let cut = crate::draw::CUT_TABLES.swap(0, Ordering::Relaxed);
    if cut > 0 || stage() > 1 {
        tracing::info!(
            "descriptor tables made ahead of a cut of their list and asked for behind it, per frame: {:.2} (VICTORY_CUT_TABLES=0: used, with \
             constants in memory another list may have by then)",
            cut as f64 / frames
        );
    }
    let t: [[u64; KINDS.len()]; 2] = [0, 1].map(|p: usize| COUNTS[p].each_ref().map(|c| c.swap(0, Ordering::Relaxed)));
    if stage() < 2 && t.iter().flatten().all(|&n| n == 0) {
        return;
    }
    let line = |t: &[u64; KINDS.len()]| {
        let found = t.iter().zip(KINDS).filter(|(n, _)| **n > 0);
        let some: Vec<String> = found.map(|(&n, what)| format!("{:.2} {what}", n as f64 / frames)).collect();
        if some.is_empty() { "none".to_owned() } else { some.join("; ") }
    };
    tracing::info!(
        "read too early per frame (VICTORY_EARLY_READS={}): {}; of memory shaders write in place: {}",
        stage(),
        line(&t[0]),
        line(&t[1])
    );
}

/// [`cut_for`], whatever the switch says.
#[cfg(test)]
pub(super) fn cut_of(runs: &[&HostList]) -> Option<usize> {
    cut(runs)
}

/// Reads counted since the start, by kind (the tests').
#[cfg(test)]
pub(super) fn counted() -> [u64; KINDS.len()] {
    ALL.each_ref().map(|c| c.load(Ordering::Relaxed))
}
