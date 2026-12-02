//! Experiments on a list's commands: the same list with something left out
//! or put otherwise.

use std::collections::{HashMap, HashSet};

use super::wire::{ALL, Barrier, Cmd, NONE, Va, slot};

/// The buffer the clamped arguments of all clamp passes lie in, in lists
/// edited by [`clamps`].
pub const RESULTS: u32 = u32::MAX - 1;
/// The buffer texels are read back through (`play::pixel`).
pub const PROBE: u32 = u32::MAX - 2;
/// A buffer of the card's that depth goes through on the way there.
pub const SCRATCH: u32 = u32::MAX - 3;

const INDIRECT_ARGUMENT: i32 = 0x200;
const UNORDERED_ACCESS: i32 = 0x8;
const COPY_SOURCE: i32 = 0x800;

/// Drops what runs a pipeline of `psos`; how many commands that were.
pub fn skip_pipelines(cmds: Vec<Cmd>, psos: &HashSet<u32>) -> (Vec<Cmd>, u32) {
    let mut bound = NONE;
    let mut dropped = 0;
    let out = cmds
        .into_iter()
        .filter(|c| {
            if let Cmd::Pipeline { pso } = c {
                bound = *pso;
            }
            let drop = c.runs_shaders() && psos.contains(&bound);
            dropped += u32::from(drop);
            !drop
        })
        .collect();
    (out, dropped)
}

/// Drops unordered-access barriers, and enhanced global ones (waits for
/// work of kinds, as the host layer makes them); how many.
pub fn no_uav_barriers(cmds: Vec<Cmd>) -> (Vec<Cmd>, u32) {
    let mut dropped = 0;
    let out = cmds
        .into_iter()
        .filter_map(|c| match c {
            Cmd::Barriers { mut all } => {
                let n = all.len();
                all.retain(|b| !matches!(b, Barrier::Uav { .. }));
                dropped += (n - all.len()) as u32;
                (!all.is_empty()).then_some(Cmd::Barriers { all })
            }
            Cmd::Enhanced { globals, buffers, textures } => {
                dropped += globals.len() as u32;
                (!buffers.is_empty() || !textures.is_empty()).then_some(Cmd::Enhanced {
                    globals: Vec::new(),
                    buffers,
                    textures,
                })
            }
            c => Some(c),
        })
        .collect();
    (out, dropped)
}

/// Barriers only: what a list left out still does to the states of
/// resources.
pub fn barriers_only(cmds: Vec<Cmd>) -> Vec<Cmd> {
    cmds.into_iter()
        .filter(Cmd::is_barrier)
        .collect()
}

/// Joins the barrier calls with no work between them into one; how many
/// calls that saved.
///
/// With `VICTORY_REPLAY_MERGE_QUIET=1`, only what the renderer's
/// `VICTORY_JOIN_BARRIERS_MORE` joins (`crate::host::rec::more`): a call
/// after which only root signatures, pipelines, view heaps and root
/// constants were set, or one right after the call before that changes a
/// resource of it again.
pub fn merge_barriers(cmds: Vec<Cmd>) -> (Vec<Cmd>, u32) {
    let quiet_only = std::env::var_os("VICTORY_REPLAY_MERGE_QUIET").is_some_and(|v| v == "1");
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    let mut open: Option<usize> = None;
    let mut saved = 0;
    // Since the open call: quiet state only, and how many such commands.
    let mut quiet = 0usize;
    let names = |all: &[Barrier]| -> Vec<u32> {
        all.iter().filter_map(|b| if let Barrier::Transition { res, .. } = b { Some(*res) } else { None }).collect()
    };
    for c in cmds {
        match c {
            Cmd::Barriers { all } => {
                let joins = !quiet_only
                    || quiet > 0
                    || open.is_some_and(|i| {
                        matches!(&out[i], Cmd::Barriers { all: have } if names(have).iter().any(|r| names(&all).contains(r)))
                    });
                quiet = 0;
                if !joins {
                    open = None;
                }
                if let Some(i) = open
                    && let Cmd::Barriers { all: have } = &mut out[i]
                {
                    for b in all {
                        join(have, b);
                    }
                    saved += 1;
                } else {
                    open = Some(out.len());
                    let mut have = Vec::new();
                    for b in all {
                        join(&mut have, b);
                    }
                    out.push(Cmd::Barriers { all: have });
                }
            }
            c => {
                if c.works() || matches!(c, Cmd::BeginQuery { .. } | Cmd::EndQuery { .. } | Cmd::Enhanced { .. }) {
                    open = None;
                }
                if quiet_only && open.is_some() {
                    if matches!(c, Cmd::RootSignature { .. } | Cmd::Pipeline { .. } | Cmd::Heaps { .. } | Cmd::Constants { .. }) {
                        quiet += 1;
                    } else {
                        // Anything else is a use of the list that sends what is held.
                        open = None;
                        quiet = 0;
                    }
                }
                out.push(c);
            }
        }
    }
    out.retain(|c| !matches!(c, Cmd::Barriers { all } if all.is_empty()));
    (out, saved)
}

/// Adds a barrier to a call's.
fn join(have: &mut Vec<Barrier>, b: Barrier) {
    match b {
        Barrier::Uav { res, .. } => {
            let covered = have
                .iter()
                .any(|h| matches!(h, Barrier::Uav { res: r, .. } if *r == res || *r == NONE));
            if covered {
                return;
            }
            if res == NONE {
                have.retain(|h| !matches!(h, Barrier::Uav { .. }));
            }
            have.push(b);
        }
        Barrier::Transition {
            flags: 0,
            res,
            sub,
            before,
            after,
        } => {
            // The last one of this resource, if it is of the same part of it.
            let last = have
                .iter()
                .rposition(|h| matches!(h, Barrier::Transition { res: r, .. } if *r == res));
            if let Some(i) = last
                && let Barrier::Transition {
                    flags: 0,
                    sub: s,
                    before: first,
                    after: until,
                    ..
                } = have[i]
                && s == sub
                && until == before
            {
                if first != after {
                    have[i] = Barrier::Transition {
                        flags: 0,
                        res,
                        sub,
                        before: first,
                        after,
                    };
                } else {
                    have.remove(i);
                    if after == UNORDERED_ACCESS {
                        // Still a wait for the writes before.
                        join(have, Barrier::Uav { flags: 0, res });
                    }
                }
                return;
            }
            have.push(b);
        }
        b => have.push(b),
    }
}

/// Whether a batched clamp's root parameter `param` is the scratch buffer it
/// writes: after its sources and table, of either shape
/// (`crate::indirect::batch::Shape`; the clamp of one execution has no such
/// parameter).
pub fn batch_scratch_param(param: u32) -> bool {
    use crate::indirect::batch::{MOST_SOURCES, SOURCES};
    param as usize == SOURCES + 1 || param as usize == MOST_SOURCES + 1
}

/// A clamp pass of ours found in a list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clamp {
    /// The command that dispatches it.
    pub at: usize,
    /// The scratch buffer it writes the arguments to, from its start.
    pub scratch: u32,
    pub bytes: u64,
    /// Where its arguments are in [`RESULTS`].
    pub result: u64,
}

/// The clamp passes of a list (`psos`: the clamp's pipelines), given places
/// in the results from `next` on. A batched clamp (`crate::indirect::batch`,
/// as the host layer makes them now: its table of jobs at root parameter
/// `SOURCES`, the scratch buffer it
/// writes as the unordered-access view after it) is taken with all of its
/// scratch buffer, of `size` bytes.
pub fn find_clamps(cmds: &[Cmd], psos: &HashSet<u32>, next: &mut u64, size: &dyn Fn(u32) -> u64) -> Vec<Clamp> {
    let (mut bound, mut constants, mut to) = (NONE, [0u32; 6], None);
    let mut batched: Option<u32> = None;
    let mut found = Vec::new();
    for (at, c) in cmds.iter().enumerate() {
        match c {
            Cmd::Pipeline { pso } => {
                bound = *pso;
                batched = None;
            }
            Cmd::RootView {
                graphics: false,
                kind: slot::UAV,
                param,
                va: Va::At { res, offset: 0 },
            } if batch_scratch_param(*param) && psos.contains(&bound) => {
                batched = Some(*res);
            }
            Cmd::Dispatch { .. } if psos.contains(&bound) && batched.is_some() => {
                let scratch = batched.unwrap_or(NONE);
                let bytes = size(scratch);
                found.push(Clamp {
                    at,
                    scratch,
                    bytes,
                    result: *next,
                });
                *next += bytes.next_multiple_of(256);
            }
            Cmd::Constants {
                graphics: false,
                param: 0,
                offset,
                values,
            } => {
                for (i, v) in values.iter().enumerate() {
                    if let Some(c) = constants.get_mut(*offset as usize + i) {
                        *c = *v;
                    }
                }
            }
            // The clamp's parameters: constants (kind, stride, records,
            // ...), arguments, count, then where it writes.
            Cmd::RootView {
                graphics: false,
                param: 3,
                va: Va::At { res, offset: 0 },
                ..
            } => to = Some(*res),
            Cmd::Dispatch { .. } if psos.contains(&bound) => {
                if let Some(scratch) = to {
                    let bytes = u64::from(constants[1]) * u64::from(constants[2]);
                    found.push(Clamp {
                        at,
                        scratch,
                        bytes,
                        result: *next,
                    });
                    *next += bytes.next_multiple_of(256);
                }
            }
            _ => {}
        }
    }
    found
}

/// The list with a copy of what each clamp wrote into the results.
pub fn keep_clamped(cmds: Vec<Cmd>, clamps: &[Clamp]) -> anyhow::Result<Vec<Cmd>> {
    let mut out = Vec::with_capacity(cmds.len() + 3 * clamps.len());
    let mut open = None;
    let mut copied = 0;
    for (at, mut c) in cmds.into_iter().enumerate() {
        if let Some(clamp) = clamps.iter().find(|c| c.at == at) {
            open = Some(*clamp);
        }
        let (Some(clamp), Cmd::Barriers { all }) = (open, &mut c) else {
            out.push(c);
            continue;
        };
        // BEGIN_ONLY leaves the buffer inaccessible until END_ONLY.
        let Some(i) = all.iter().position(|b| {
            matches!(b,
                Barrier::Transition { flags, res, after: INDIRECT_ARGUMENT, .. }
                    if flags & 1 == 0 && *res == clamp.scratch
            )
        }) else {
            out.push(c);
            continue;
        };
        // Later barriers in the same call can change its state again.
        let rest = all.split_off(i + 1);
        out.push(c);
        let moved = |before, after| Cmd::Barriers {
            all: vec![Barrier::Transition {
                flags: 0,
                res: clamp.scratch,
                sub: ALL,
                before,
                after,
            }],
        };
        out.push(moved(INDIRECT_ARGUMENT, COPY_SOURCE));
        out.push(Cmd::CopyBuffer {
            dst: RESULTS,
            dst_at: clamp.result,
            src: clamp.scratch,
            src_at: 0,
            len: clamp.bytes,
        });
        out.push(moved(COPY_SOURCE, INDIRECT_ARGUMENT));
        if !rest.is_empty() {
            out.push(Cmd::Barriers { all: rest });
        }
        open = None;
        copied += 1;
    }
    anyhow::ensure!(
        copied == clamps.len(),
        "clamp capture has no completed scratch transition in its command list"
    );
    Ok(out)
}

/// The list without its clamp passes and the barriers of their scratch
/// buffers; what they bounded is read from the results instead.
pub fn skip_clamps(cmds: Vec<Cmd>, clamps: &[Clamp]) -> Vec<Cmd> {
    let scratches: HashSet<u32> = clamps.iter().map(|c| c.scratch).collect();
    let by_at: HashMap<usize, &Clamp> = clamps.iter().map(|c| (c.at, c)).collect();
    let mut last: HashMap<u32, u64> = HashMap::new();
    let mut out = Vec::with_capacity(cmds.len());
    for (at, c) in cmds.into_iter().enumerate() {
        if let Some(clamp) = by_at.get(&at) {
            last.insert(clamp.scratch, clamp.result);
            continue;
        }
        match c {
            Cmd::Barriers { mut all } => {
                let of_scratch = |b: &Barrier| matches!(b, Barrier::Transition { res, .. } if scratches.contains(res));
                if all.iter().any(of_scratch) {
                    // The waits made with the scratch buffer's moves are the
                    // clamp's too.
                    all.retain(|b| !of_scratch(b) && !matches!(b, Barrier::Uav { res: NONE, .. }));
                }
                if !all.is_empty() {
                    out.push(Cmd::Barriers { all });
                }
            }
            Cmd::Indirect {
                signature,
                most,
                args,
                at,
                count,
                count_at,
            } if last.contains_key(&args) => {
                let result = last.get(&args).copied().unwrap_or(0);
                out.push(Cmd::Indirect {
                    signature,
                    most,
                    args: RESULTS,
                    at: result + at,
                    count,
                    count_at,
                });
            }
            c => out.push(c),
        }
    }
    out
}

/// Of a list's batched clamp passes ([`find_clamps`]), the ones a host with
/// wider batches (`VICTORY_INDIRECT_BATCH_WIDE`: 1,024 jobs from 8 sources,
/// where 256 from 4) would not have made: its records would have been
/// clamped by the pass before. A pass is taken as one of those when nothing
/// of the title between it and the one before can have ended the batch (no
/// barrier, dispatch, copy, clear or write of its own, and no indirect
/// dispatch followed by an indirect draw, which waits for it), and the pass
/// before had a full table (256 executions) or the new one reads a source
/// the one before did not; and while the joined passes stay within 1,024
/// executions and 8 sources. (A batch the host ended for a draw whose
/// shaders store to buffers is not told apart from one it ended for a full
/// table there.) By their place in `clamps`.
pub fn joinable_clamps(cmds: &[Cmd], clamps: &[Clamp], psos: &HashSet<u32>, compute: &HashSet<u32>) -> Vec<usize> {
    use crate::indirect::batch::{JOBS, MOST_SOURCES, WIDE_JOBS};
    // Per pass: its sources and the executions that read it, and whether
    // what lies before it (from the pass before) can have ended a batch.
    let scratches: HashSet<u32> = clamps.iter().map(|c| c.scratch).collect();
    let names_scratch = |all: &[Barrier]| all.iter().any(|b| matches!(b, Barrier::Transition { res, .. } if scratches.contains(res)));
    struct Pass {
        sources: Vec<u32>,
        runs: u32,
        ended: bool,
        /// An indirect dispatch since the pass before and no wait.
        dispatched: bool,
        /// The first execution after it is a draw.
        draws_first: bool,
    }
    let mut passes: Vec<Pass> = Vec::with_capacity(clamps.len());
    let mut bound = NONE;
    let (mut ended, mut dispatched) = (false, false);
    // The views the next pass binds: parameter and buffer; the first that
    // is not a source (the table) is the one before its scratch buffer's.
    let mut views: Vec<(u32, u32)> = Vec::new();
    let mut table_param = MOST_SOURCES as u32;
    let mut next = 0;
    for (at, c) in cmds.iter().enumerate() {
        if next < clamps.len() && at == clamps[next].at {
            let mut sources: Vec<u32> = Vec::new();
            for (param, res) in std::mem::take(&mut views) {
                if param < table_param && !sources.contains(&res) {
                    sources.push(res);
                }
            }
            passes.push(Pass {
                sources,
                runs: 0,
                ended,
                dispatched,
                draws_first: false,
            });
            (ended, dispatched) = (false, false);
            next += 1;
            continue;
        }
        match c {
            Cmd::Pipeline { pso } => bound = *pso,
            Cmd::RootView {
                graphics: false,
                kind,
                param,
                va: Va::At { res, .. },
            } if psos.contains(&bound) => {
                if *kind == slot::UAV && batch_scratch_param(*param) {
                    table_param = *param - 1;
                } else if *kind == slot::SRV {
                    views.push((*param, *res));
                }
            }
            Cmd::Barriers { all } => {
                if !names_scratch(all) {
                    ended = true;
                }
            }
            Cmd::Indirect { args, .. } => {
                let dispatch = compute.contains(&bound) && !psos.contains(&bound);
                if let Some(last) = passes.last_mut()
                    && scratches.contains(args)
                {
                    if last.runs == 0 {
                        last.draws_first = !dispatch;
                    }
                    last.runs += 1;
                }
                if dispatch {
                    dispatched = true;
                }
            }
            c if c.works() && !matches!(c, Cmd::Draw { .. } | Cmd::DrawIndexed { .. } | Cmd::DispatchMesh { .. }) => ended = true,
            Cmd::Enhanced { .. } => ended = true,
            _ => {}
        }
    }
    let mut out = Vec::new();
    // The pass the joined ones would be part of: its sources and executions.
    let mut head: Option<(Vec<u32>, u32)> = None;
    for (k, p) in passes.iter().enumerate() {
        let prev_full = k > 0 && passes[k - 1].runs >= JOBS;
        let joins = match &head {
            Some((have, runs)) if k > 0 && !p.ended && !(p.dispatched && p.draws_first) => {
                let new_source = p.sources.iter().any(|s| !passes[k - 1].sources.contains(s));
                let union = have.iter().chain(p.sources.iter().filter(|s| !have.contains(s))).count();
                (prev_full || new_source) && union <= MOST_SOURCES && runs + p.runs <= WIDE_JOBS
            }
            _ => false,
        };
        if joins {
            out.push(k);
            if let Some((have, runs)) = &mut head {
                for s in &p.sources {
                    if !have.contains(s) {
                        have.push(*s);
                    }
                }
                *runs += p.runs;
            }
        } else {
            head = Some((p.sources.clone(), p.runs));
        }
    }
    out
}

/// The list without the clamp passes `skip` names (by their place in
/// `clamps`, [`joinable_clamps`]) and their own barrier calls; what they
/// bounded is read from the results ([`keep_clamped`]). The others stay.
pub fn skip_some_clamps(cmds: Vec<Cmd>, clamps: &[Clamp], skip: &[usize]) -> Vec<Cmd> {
    let skipped: HashSet<usize> = skip.iter().filter_map(|&k| clamps.get(k)).map(|c| c.at).collect();
    if skipped.is_empty() {
        return cmds;
    }
    // The barrier calls of each skipped pass: the one before it that moves
    // its scratch buffer to unordered access, the one after that moves it
    // back to arguments.
    let mut drop: HashSet<usize> = HashSet::new();
    for c in clamps.iter().filter(|c| skipped.contains(&c.at)) {
        let moves = |at: usize, after: i32| {
            matches!(&cmds[at], Cmd::Barriers { all } if all.iter().any(|b| matches!(b, Barrier::Transition { res, after: a, .. } if *res == c.scratch && *a == after)))
        };
        if let Some(before) = (0..c.at).rev().find(|&at| moves(at, UNORDERED_ACCESS)) {
            drop.insert(before);
        }
        if let Some(after) = (c.at + 1..cmds.len()).find(|&at| moves(at, INDIRECT_ARGUMENT)) {
            drop.insert(after);
        }
    }
    let by_at: HashMap<usize, &Clamp> = clamps.iter().map(|c| (c.at, c)).collect();
    // Where each scratch buffer's executions read now: the results of a
    // skipped pass, or the buffer itself.
    let mut reading: HashMap<u32, Option<u64>> = HashMap::new();
    let mut out = Vec::with_capacity(cmds.len());
    for (at, c) in cmds.into_iter().enumerate() {
        if let Some(clamp) = by_at.get(&at) {
            let skip = skipped.contains(&at);
            reading.insert(clamp.scratch, skip.then_some(clamp.result));
            if skip {
                continue;
            }
        }
        if drop.contains(&at) {
            continue;
        }
        match c {
            Cmd::Indirect {
                signature,
                most,
                args,
                at,
                count,
                count_at,
            } if matches!(reading.get(&args), Some(Some(_))) => {
                let result = reading.get(&args).copied().flatten().unwrap_or(0);
                out.push(Cmd::Indirect {
                    signature,
                    most,
                    args: RESULTS,
                    at: result + at,
                    count,
                    count_at,
                });
            }
            c => out.push(c),
        }
    }
    out
}

/// Joins each barrier call of a clamp pass (the one that moves its scratch
/// buffer to unordered access, with its wait) to the call right before it
/// if no work lies between them, as the host does when it holds the
/// clamp's barriers with the title's (`VICTORY_JOIN_CLAMP_BARRIERS`); how
/// many calls that saved.
pub fn merge_clamp_barriers(cmds: Vec<Cmd>, clamps: &[Clamp]) -> (Vec<Cmd>, u32) {
    let scratches: HashSet<u32> = clamps.iter().map(|c| c.scratch).collect();
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    // The last barrier call, if nothing that works came after it.
    let mut open: Option<usize> = None;
    let mut saved = 0;
    for c in cmds {
        match c {
            Cmd::Barriers { all } => {
                let ours = all.iter().any(|b| matches!(b, Barrier::Transition { res, after: UNORDERED_ACCESS, .. } if scratches.contains(res)));
                if ours
                    && let Some(i) = open
                    && let Cmd::Barriers { all: have } = &mut out[i]
                {
                    for b in all {
                        join(have, b);
                    }
                    saved += 1;
                } else {
                    open = Some(out.len());
                    out.push(Cmd::Barriers { all });
                }
            }
            c => {
                if c.works() || matches!(c, Cmd::BeginQuery { .. } | Cmd::EndQuery { .. } | Cmd::Enhanced { .. }) {
                    open = None;
                }
                out.push(c);
            }
        }
    }
    (out, saved)
}

/// The pipeline and root signature lists edited by [`scan_clamps`] name for
/// the batched clamp of one group (`VICTORY_CLAMP_SCAN`).
pub const SCAN_CLAMP: u32 = u32::MAX - 5;

/// The list with its batched clamps run by [`SCAN_CLAMP`] (dispatched as one
/// group); how many passes. The clamps of one execution stay.
pub fn scan_clamps(cmds: Vec<Cmd>, psos: &HashSet<u32>) -> (Vec<Cmd>, u32) {
    // The clamp pipelines bound with a scratch buffer of a batch.
    let mut batched = HashSet::new();
    let mut bound = NONE;
    for c in &cmds {
        match c {
            Cmd::Pipeline { pso } => bound = *pso,
            Cmd::RootView { graphics: false, kind: slot::UAV, param, .. } if psos.contains(&bound) && batch_scratch_param(*param) => {
                batched.insert(bound);
            }
            _ => {}
        }
    }
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    let mut n = 0;
    let mut scanning = false;
    for c in cmds {
        match c {
            Cmd::Pipeline { pso } if batched.contains(&pso) => {
                if let Some(Cmd::RootSignature { graphics: false, root }) = out.last_mut() {
                    *root = SCAN_CLAMP;
                }
                scanning = true;
                out.push(Cmd::Pipeline { pso: SCAN_CLAMP });
            }
            Cmd::Pipeline { pso } => {
                scanning = false;
                out.push(Cmd::Pipeline { pso });
            }
            Cmd::Dispatch { .. } if scanning => {
                n += 1;
                out.push(Cmd::Dispatch { groups: [1, 1, 1] });
            }
            c => out.push(c),
        }
    }
    (out, n)
}

/// The root signature, pipeline and table of the batched clamp
/// (`crate::indirect::batch`), and the scratch buffer it writes in the
/// first list of the frame (the next lists' are the ids before it), in lists
/// edited by [`batch_clamps`].
pub const BATCH_ROOT: u32 = u32::MAX - 2;
pub const BATCH: u32 = u32::MAX - 3;
pub const BATCH_JOBS: u32 = u32::MAX - 4;
pub const BATCH_SCRATCH: u32 = u32::MAX - 16;

/// What [`batch_clamps`] did to a list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Batched {
    /// Clamp passes before; after; the records the latter clamp.
    pub clamps: u32,
    pub batches: u32,
    pub jobs: u32,
    /// The bytes of the scratch buffer.
    pub scratch: u64,
}

/// A clamp batch being filled by [`batch_clamps`].
struct Batch {
    /// Where its table is in the jobs, and its root views in the list.
    table: usize,
    at: usize,
    sources: Vec<u32>,
    /// By source, offset and kind: the job, and how often it is read.
    known: HashMap<(u32, u64, u32), (u32, u32)>,
    n: u32,
    base: u64,
}

/// The list with its clamps done in batches, as `crate::draw` does with
/// `VICTORY_INDIRECT_BATCH`: one pass at the first execution after a
/// point where arguments may have changed (a wait for shader writes, with
/// dispatches since the batch before it; or a draw, with dispatches since
/// the last wait). `careful`: before indirect dispatches too, with
/// dispatches since the last wait. `compute`: the pipelines that are compute
/// ones. The tables go to `jobs` (the contents of [`BATCH_JOBS`]).
pub fn batch_clamps(
    cmds: Vec<Cmd>,
    psos: &HashSet<u32>,
    compute: &HashSet<u32>,
    scratch: u32,
    careful: bool,
    jobs: &mut Vec<u8>,
) -> (Vec<Cmd>, Batched) {
    use crate::indirect::batch::{JOBS, SLOT, SOURCES, TIMES, job};
    const DISPATCH: u32 = 2;
    let mut done = Batched::default();
    // Clamps the host layer batched already (it does by default) are left
    // as they are: made of them, batches clamped nothing (capture-2: a
    // picture of 19.7 dB, 7 ms "saved" by draws of nothing).
    let mut bound = NONE;
    let batched = cmds.iter().any(|c| {
        if let Cmd::Pipeline { pso } = c {
            bound = *pso;
        }
        psos.contains(&bound)
            && matches!(c, Cmd::RootView { graphics: false, kind: slot::UAV, param, .. } if batch_scratch_param(*param))
    });
    if batched {
        return (cmds, done);
    }
    let scratches: HashSet<u32> = {
        let mut next = 0;
        let found = find_clamps(&cmds, psos, &mut next, &|_| 0);
        found.iter().map(|c| c.scratch).collect()
    };
    if scratches.is_empty() {
        return (cmds, done);
    }
    let of_clamp =
        |b: &Barrier| matches!(b, Barrier::Transition { res, .. } if scratches.contains(res));
    let moved = |before, after| Barrier::Transition {
        flags: 0,
        res: scratch,
        sub: ALL,
        before,
        after,
    };
    // What the last clamp into a scratch buffer clamped: source, offset,
    // kind.
    let mut clamps: HashMap<u32, (u32, u64, u32)> = HashMap::new();
    let (mut bound, mut constants, mut views) = (NONE, [0u32; 6], [(NONE, 0u64); 5]);
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    let mut open: Option<Batch> = None;
    let (mut written, mut dirty, mut readable) = (true, true, false);
    let mut cmds = cmds.into_iter().peekable();
    while let Some(c) = cmds.next() {
        match &c {
            // A clamp's own commands: its root signature and all it sets.
            Cmd::RootSignature {
                graphics: false, ..
            } if matches!(cmds.peek(), Some(Cmd::Pipeline { pso }) if psos.contains(pso)) => {}
            Cmd::Pipeline { pso } => {
                bound = *pso;
                if !psos.contains(pso) {
                    out.push(c);
                }
            }
            Cmd::Constants {
                graphics: false,
                values,
                offset,
                ..
            } if psos.contains(&bound) => {
                for (i, v) in values.iter().enumerate() {
                    if let Some(c) = constants.get_mut(*offset as usize + i) {
                        *c = *v;
                    }
                }
            }
            Cmd::RootView {
                graphics: false,
                param,
                va: Va::At { res, offset },
                ..
            } if psos.contains(&bound) => {
                if let Some(v) = views.get_mut(*param as usize) {
                    *v = (*res, *offset);
                }
            }
            Cmd::Dispatch { .. } if psos.contains(&bound) => {
                done.clamps += 1;
                let (source, offset) = views[1];
                clamps.insert(
                    views[3].0,
                    (source, offset + u64::from(constants[3]), constants[0]),
                );
                // What it was clamped for follows: a batch is open by then.
                let full =
                    |o: &Batch| !o.sources.contains(&source) && o.sources.len() == SOURCES;
                if dirty && (constants[0] != DISPATCH || careful) || open.as_ref().is_some_and(full)
                {
                    open = None;
                }
                if open.is_some() {
                    continue;
                }
                done.batches += 1;
                let table = jobs.len();
                jobs.resize(table + 16 + 16 * 2048, 0);
                out.push(Cmd::Barriers {
                    all: vec![
                        Barrier::Uav {
                            flags: 0,
                            res: NONE,
                        },
                        moved(if readable { INDIRECT_ARGUMENT } else { 0 }, UNORDERED_ACCESS),
                    ],
                });
                readable = true;
                out.push(Cmd::RootSignature {
                    graphics: false,
                    root: BATCH_ROOT,
                });
                out.push(Cmd::Pipeline { pso: BATCH });
                let at = out.len();
                let mut view = |kind, param: usize, res, offset| {
                    out.push(Cmd::RootView {
                        graphics: false,
                        kind,
                        param: param as u32,
                        va: Va::At { res, offset },
                    });
                };
                for i in 0..SOURCES {
                    view(slot::SRV, i, source, 0);
                }
                view(slot::SRV, SOURCES, BATCH_JOBS, table as u64);
                view(slot::UAV, SOURCES + 1, scratch, 0);
                view(slot::UAV, SOURCES + 2, views[4].0, views[4].1);
                out.push(Cmd::Dispatch {
                    groups: [JOBS.div_ceil(64), 1, 1],
                });
                out.push(Cmd::Barriers {
                    all: vec![moved(UNORDERED_ACCESS, INDIRECT_ARGUMENT)],
                });
                open = Some(Batch {
                    table,
                    at,
                    sources: Vec::new(),
                    known: HashMap::new(),
                    n: 0,
                    base: done.scratch,
                });
                (written, dirty) = (false, false);
            }
            Cmd::Barriers { all } => {
                if all.iter().any(of_clamp) {
                    continue;
                }
                let waits = |b: &Barrier| matches!(b, Barrier::Uav { res: NONE, .. });
                if all.iter().any(waits) {
                    if written {
                        open = None;
                    }
                    dirty = false;
                }
                out.push(c);
            }
            Cmd::Indirect {
                signature,
                most,
                args,
                at,
                count,
                count_at,
            } if clamps.contains_key(args) => {
                let (source, offset, kind) = clamps.get(args).copied().unwrap_or_default();
                let Some(o) = &mut open else {
                    // Not clamped by any batch: left out, which shows.
                    continue;
                };
                let slot = match o.sources.iter().position(|&s| s == source) {
                    Some(i) => i,
                    None => {
                        o.sources.push(source);
                        let i = o.sources.len() - 1;
                        if let Some(Cmd::RootView {
                            va: Va::At { res, .. },
                            ..
                        }) = out.get_mut(o.at + i)
                        {
                            *res = source;
                        }
                        i
                    }
                };
                let offset = offset + at;
                let entry = o.known.entry((source, offset, kind)).or_insert((o.n, 0));
                entry.1 += 1;
                let (i, times) = *entry;
                if i == o.n {
                    o.n += 1;
                    done.jobs += 1;
                    done.scratch = o.base + u64::from(o.n * SLOT);
                    // Wider than the live pass where its table is longer.
                    if let Some(Cmd::Dispatch { groups }) = out.get_mut(o.at + SOURCES + 3) {
                        groups[0] = groups[0].max(o.n.div_ceil(64));
                    }
                }
                let place = o.base + u64::from(i * SLOT);
                let words = [
                    job(slot as u32, kind, times.min(TIMES)),
                    offset as u32,
                    place as u32,
                    0,
                ];
                let mut put = |at: usize, w: u32| {
                    jobs[o.table + at..o.table + at + 4].copy_from_slice(&w.to_le_bytes());
                };
                for (k, w) in words.into_iter().enumerate() {
                    put(16 + 16 * i as usize + 4 * k, w);
                }
                put(0, o.n);
                out.push(Cmd::Indirect {
                    signature: *signature,
                    most: *most,
                    args: scratch,
                    at: place,
                    count: *count,
                    count_at: *count_at,
                });
                if compute.contains(&bound) {
                    (written, dirty) = (true, true);
                }
            }
            Cmd::Dispatch { .. } => {
                (written, dirty) = (true, true);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    if readable {
        out.push(Cmd::Barriers {
            all: vec![moved(INDIRECT_ARGUMENT, 0)],
        });
    }
    (out, done)
}

/// The root signature, the two pipelines and the sky shares' buffer of the
/// reflections' stand-in, in lists edited by [`reflect`].
pub const REFLECT_ROOT: u32 = u32::MAX - 6;
pub const REFLECT_SKY: u32 = u32::MAX - 6;
pub const REFLECT_MIRROR: u32 = u32::MAX - 7;
pub const REFLECT_SKIES: u32 = u32::MAX - 6;

/// What the stand-in for the indirect light (`crate::ambient`) bound in a
/// recorded frame, where it ran after the diffuse light's resolve: its
/// cells, points and the probe's sums, the picture's size and camera
/// `[near, tan_y]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ambient {
    pub cells: u32,
    pub points: u32,
    pub stats: u32,
    pub size: [u32; 2],
    pub camera: [f32; 2],
}

/// The stand-in's buffers, from the first place in `lists` where it bound
/// them with two tables of other views (the diffuse light's resolve; the
/// other passes give the same view twice): fifteen root constants, then
/// two tables, then three root views.
pub fn find_ambient<'a>(lists: impl IntoIterator<Item = &'a [Cmd]>) -> Option<Ambient> {
    for cmds in lists {
        for (at, c) in cmds.iter().enumerate() {
            let Cmd::Constants { graphics: false, param: 0, offset: 0, values } = c else {
                continue;
            };
            if values.len() != 15 || !matches!(at.checked_sub(1).map(|b| &cmds[b]), Some(Cmd::RootSignature { graphics: false, .. })) {
                continue;
            }
            let mut tables = [None; 2];
            let mut views = [None; 3];
            for c in cmds.iter().skip(at + 1).take(6) {
                match c {
                    Cmd::Table { graphics: false, param: p @ 1..=2, slot, .. } => tables[*p as usize - 1] = Some(*slot),
                    Cmd::RootView { graphics: false, param: p @ 3..=5, va: Va::At { res, offset: 0 }, .. } => {
                        views[*p as usize - 3] = Some(*res);
                    }
                    _ => {}
                }
            }
            if let ([Some(a), Some(b)], [Some(cells), Some(points), Some(stats)]) = (tables, views)
                && a != b
            {
                let near = f32::from_bits(values[4]);
                let tan_y = f32::from_bits(values[5]);
                let camera = if near.is_finite() && near > 0.0 && tan_y.is_finite() && tan_y > 0.0 {
                    [near, tan_y]
                } else {
                    [0.1, 0.45]
                };
                return Some(Ambient { cells, points, stats, size: [values[6], values[7]], camera });
            }
        }
    }
    None
}

/// The list with the stand-in for the indirect light (as [`find_ambient`]
/// finds it after the diffuse light's resolve) reading the depth from
/// another place of the title's table: `dwords` into the table of root
/// parameter 0 of the title's dispatch before it (a place in the heap in
/// its root constant 4). How many times.
pub fn ambient_depth(mut cmds: Vec<Cmd>, dwords: u32) -> (Vec<Cmd>, u32) {
    let mut user: Vec<u32> = Vec::new();
    let mut n = 0;
    for at in 0..cmds.len() {
        let Cmd::Constants { graphics: false, param: 0, offset, values } = &cmds[at] else {
            continue;
        };
        let ours = values.len() == 15
            && *offset == 0
            && matches!(at.checked_sub(1).map(|b| &cmds[b]), Some(Cmd::RootSignature { graphics: false, .. }));
        if !ours {
            let end = *offset as usize + values.len();
            if user.len() < end {
                user.resize(end, 0);
            }
            user[*offset as usize..end].copy_from_slice(values);
            continue;
        }
        let (Some(Cmd::Table { graphics: false, param: 1, slot: a, .. }), Some(Cmd::Table { graphics: false, param: 2, slot: b, .. })) =
            (cmds.get(at + 1), cmds.get(at + 2))
        else {
            continue;
        };
        if a == b {
            continue;
        }
        let Some(&start) = user.get(4) else {
            continue;
        };
        if let Some(Cmd::Table { slot, .. }) = cmds.get_mut(at + 1) {
            *slot = (start + dwords * 4) / 32;
            n += 1;
        }
    }
    (cmds, n)
}

/// The root signature and the passes of this build's stand-in for the
/// diffuse light (`crate::ambient::ambient_pipelines`, in that order), in
/// lists edited by [`ambient`].
pub const AMBIENT_ROOT: u32 = u32::MAX - 8;
pub const AMBIENT_PASSES: [u32; 7] =
    [u32::MAX - 8, u32::MAX - 9, u32::MAX - 10, u32::MAX - 11, u32::MAX - 12, u32::MAX - 13, u32::MAX - 14];

/// How [`ambient`] changes the stand-in for the diffuse light of a capture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AmbientEdit {
    /// The estimate's share in place of the recorded one.
    pub level: Option<f32>,
    /// Only the share of the recorded passes is changed.
    pub old: bool,
    /// A bright region of this light (1 % of the screen) added to what the
    /// stand-in sees, as a sign coming into view (0: none).
    pub light: f32,
    /// The estimate as before it was made robust to bright regions.
    pub before: bool,
}

/// The list with this build's stand-in for the diffuse light in place of
/// the one recorded: after the light of visible surfaces is kept (two tables
/// of the same view; the cells, 8x9 groups, then their mean) and after the
/// diffuse light's resolve (as [`find_ambient`] finds it; the cells' places
/// first, 8x9 groups): its root signature, the recorded constants with
/// [`AmbientEdit`]'s changes, the recorded tables and buffers, the sky
/// shares' buffer ([`REFLECT_SKIES`]) and its passes; the recorded passes,
/// up to the last and the wait after it, left out. At a share of 0 without
/// the raise (the title's own light, as a run with the stand-in turned
/// down). With `old`, only the share of the recorded passes is changed.
/// How many times (both kinds).
pub fn ambient(cmds: Vec<Cmd>, edit: AmbientEdit) -> (Vec<Cmd>, u32) {
    let wait = || Cmd::Barriers { all: vec![Barrier::Uav { flags: 0, res: 0 }] };
    let is_wait = |c: &Cmd| matches!(c, Cmd::Barriers { all } if all.iter().all(|b| matches!(b, Barrier::Uav { res: 0, .. })));
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len() + 16);
    let mut n = 0;
    let mut at = 0;
    while at < cmds.len() {
        let c = &cmds[at];
        let ours = matches!(c, Cmd::Constants { graphics: false, param: 0, offset: 0, values } if values.len() == 15)
            && matches!(out.last(), Some(Cmd::RootSignature { graphics: false, .. }));
        let tables = match (cmds.get(at + 1), cmds.get(at + 2)) {
            (Some(Cmd::Table { graphics: false, param: 1, slot: a, .. }), Some(Cmd::Table { graphics: false, param: 2, slot: b, .. })) => {
                Some(a == b)
            }
            _ => None,
        };
        // (The reflections' stand-in also has two tables of other views, and
        // the air's the same view twice; neither begins with 8x9 groups.)
        let first = || {
            cmds.iter().skip(at + 1).find_map(|c| match c {
                Cmd::Dispatch { groups } => Some(*groups),
                _ => None,
            })
        };
        let Some(same) = tables.filter(|_| ours && first() == Some([8, 9, 1])) else {
            out.push(c.clone());
            at += 1;
            continue;
        };
        let Cmd::Constants { values, .. } = c else { unreachable!() };
        let mut values = values.clone();
        let size = [values[6], values[7]];
        if let Some(level) = edit.level {
            values[0] = level.to_bits();
        }
        if same {
            // (Never so in a run: `crate::ambient`'s `keep` and `mean`.)
            if edit.light > 0.0 {
                values[1] = (-edit.light).to_bits();
            }
            if edit.before {
                values[2] = (-1.0f32).to_bits();
            }
        }
        if edit.old {
            out.push(Cmd::Constants { graphics: false, param: 0, offset: 0, values });
            at += 1;
            n += 1;
            continue;
        }
        out.pop();
        out.push(Cmd::RootSignature { graphics: false, root: AMBIENT_ROOT });
        out.push(Cmd::Constants { graphics: false, param: 0, offset: 0, values });
        at += 1;
        // The tables and buffers as recorded.
        while let Some(c @ (Cmd::Table { graphics: false, .. } | Cmd::RootView { graphics: false, .. })) = cmds.get(at) {
            out.push(c.clone());
            at += 1;
        }
        // The recorded passes, up to the last (the mean, one group; the
        // raise, the picture's size in 8x8 groups) and the wait after it.
        let raise = [size[0].div_ceil(8), size[1].div_ceil(8), 1];
        let last = if same { [1, 1, 1] } else { raise };
        while let Some(c) = cmds.get(at) {
            match c {
                Cmd::Pipeline { .. } => at += 1,
                c if is_wait(c) => at += 1,
                Cmd::Dispatch { groups } => {
                    at += 1;
                    if *groups == last {
                        if cmds.get(at).is_some_and(is_wait) {
                            at += 1;
                        }
                        break;
                    }
                }
                _ => break,
            }
        }
        out.push(Cmd::RootView { graphics: false, kind: slot::UAV, param: 6, va: Va::At { res: REFLECT_SKIES, offset: 0 } });
        let [keep, mean, place, gather, tally, typical, raise_pass] = AMBIENT_PASSES;
        let passes = if same {
            vec![(keep, [8, 9, 1]), (mean, [1, 1, 1])]
        } else {
            let pts = crate::ambient::POINTS_GROUPS;
            let mut passes = vec![(place, [8, 9, 1]), (gather, pts), (tally, pts), (typical, [1, 1, 1])];
            if edit.level != Some(0.0) {
                passes.push((raise_pass, raise));
            }
            passes
        };
        for (pso, groups) in passes {
            out.extend([Cmd::Pipeline { pso }, Cmd::Dispatch { groups }, wait()]);
        }
        n += 1;
    }
    (out, n)
}

/// The list with the reflections' stand-in after each execution of a
/// pipeline of `resolves` (the reflections' resolve, a compute program): a
/// wait, the stand-in's root signature, `words` as root constants, the
/// depth's and the reflections' views (where the title's tables have them:
/// `depth` and `image`, root parameter and dwords into the table, the table
/// a place in the heap in the root constant `4 + parameter`; and the sky
/// probe's, `probe`, where the table has one, else the depth's again), the buffers,
/// the sky shares' pass and the bound, a wait; then the compute root
/// signature, arguments and pipeline the list had, again. How many times.
pub fn reflect(
    cmds: Vec<Cmd>,
    resolves: &HashMap<u32, (u8, u32)>,
    ambient: &Ambient,
    words: &[u32; 15],
    (depth, probe): ((u8, u32), (u8, u32)),
) -> (Vec<Cmd>, u32) {
    let mut out: Vec<Cmd> = Vec::with_capacity(cmds.len());
    let mut n = 0;
    let mut bound = NONE;
    let mut heap = NONE;
    let mut root = None;
    // What the compute root signature has been given since it was set,
    // and its constants of parameter 0 as words.
    let mut given: Vec<Cmd> = Vec::new();
    let mut user: Vec<u32> = Vec::new();
    for c in cmds {
        match &c {
            Cmd::Pipeline { pso } => bound = *pso,
            Cmd::Heaps { heaps } => heap = heaps.first().copied().unwrap_or(NONE),
            Cmd::RootSignature { graphics: false, root: r } => {
                root = Some(*r);
                given.clear();
                user.clear();
            }
            Cmd::Constants { graphics: false, param, offset, values } => {
                if *param == 0 {
                    let end = *offset as usize + values.len();
                    if user.len() < end {
                        user.resize(end, 0);
                    }
                    user[*offset as usize..end].copy_from_slice(values);
                }
                given.push(c.clone());
            }
            Cmd::Table { graphics: false, .. } | Cmd::RootView { graphics: false, .. } => given.push(c.clone()),
            _ => {}
        }
        let image = matches!(c, Cmd::Dispatch { .. } | Cmd::Indirect { .. })
            .then(|| resolves.get(&bound).copied())
            .flatten();
        out.push(c);
        let place = |(param, dwords): (u8, u32)| {
            user.get(4 + usize::from(param)).map(|&start| (start + dwords * 4) / 32)
        };
        let (Some(root), Some(image), Some(depth)) = (root, image.and_then(place), place(depth)) else {
            continue;
        };
        if heap == NONE {
            continue;
        }
        let probe = place(probe).unwrap_or(depth);
        n += 1;
        let wait = || Cmd::Barriers { all: vec![Barrier::Uav { flags: 0, res: 0 }] };
        let view = |param, res| Cmd::RootView { graphics: false, kind: slot::UAV, param, va: Va::At { res, offset: 0 } };
        let [w, h] = ambient.size;
        out.extend([
            wait(),
            Cmd::RootSignature { graphics: false, root: REFLECT_ROOT },
            Cmd::Constants { graphics: false, param: 0, offset: 0, values: words.to_vec() },
            Cmd::Table { graphics: false, param: 1, heap, slot: depth },
            Cmd::Table { graphics: false, param: 2, heap, slot: image },
            view(3, ambient.cells),
            view(4, ambient.points),
            view(5, ambient.stats),
            view(6, REFLECT_SKIES),
            Cmd::Table { graphics: false, param: 7, heap, slot: probe },
            Cmd::Pipeline { pso: REFLECT_SKY },
            Cmd::Dispatch { groups: crate::ambient::POINTS_GROUPS },
            wait(),
            Cmd::Pipeline { pso: REFLECT_MIRROR },
            Cmd::Dispatch { groups: [w.div_ceil(8), h.div_ceil(8), 1] },
            wait(),
            Cmd::RootSignature { graphics: false, root },
        ]);
        out.extend(given.iter().cloned());
        out.push(Cmd::Pipeline { pso: bound });
    }
    (out, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reflections_stand_in_follows_their_resolve_and_puts_back_what_was_bound() {
        let at = |res| Va::At { res, offset: 0 };
        let ambient_list = vec![
            Cmd::RootSignature { graphics: false, root: 9 },
            Cmd::Constants { graphics: false, param: 0, offset: 0, values: vec![0, 0, 0, 0, 0, 0, 2560, 1440, 0, 0, 0, 0, 0, 0, 0] },
            Cmd::Table { graphics: false, param: 1, heap: 5, slot: 100 },
            Cmd::Table { graphics: false, param: 2, heap: 5, slot: 200 },
            Cmd::RootView { graphics: false, kind: slot::UAV, param: 3, va: at(11) },
            Cmd::RootView { graphics: false, kind: slot::UAV, param: 4, va: at(12) },
            Cmd::RootView { graphics: false, kind: slot::UAV, param: 5, va: at(13) },
            Cmd::Pipeline { pso: 8 },
            Cmd::Dispatch { groups: [8, 9, 1] },
        ];
        let ambient = find_ambient([ambient_list.as_slice()]).expect("found");
        assert_eq!(ambient, Ambient { cells: 11, points: 12, stats: 13, size: [2560, 1440], camera: [0.1, 0.45] });
        let mut resolved = vec![Cmd::Constants { graphics: false, param: 0, offset: 0, values: vec![0, 0, 0, 0, 32 * 3000, 0] }];
        resolved.extend(ambient_list.iter().cloned());
        let (moved, n) = ambient_depth(resolved, 688);
        assert_eq!(n, 1);
        assert_eq!(moved[3], Cmd::Table { graphics: false, param: 1, heap: 5, slot: 3086 });
        let title = Cmd::Constants { graphics: false, param: 0, offset: 0, values: vec![0, 0, 0, 0, 32 * 1000, 32 * 2000, 0, 0] };
        let cmds = vec![
            Cmd::Heaps { heaps: vec![5] },
            Cmd::RootSignature { graphics: false, root: 3 },
            Cmd::Pipeline { pso: 7 },
            title.clone(),
            Cmd::Indirect { signature: 1, most: 1, args: 2, at: 0, count: 0, count_at: 0 },
            Cmd::Pipeline { pso: 6 },
            go(),
        ];
        let resolves = HashMap::from([(7, (1, 128))]);
        let (out, n) = reflect(cmds, &resolves, &ambient, &[0; 15], ((0, 448), (0, 832)));
        assert_eq!(n, 1);
        // Depth at 1000 + 448 / 8, the reflections at 2000 + 128 / 8.
        assert!(out.contains(&Cmd::Table { graphics: false, param: 1, heap: 5, slot: 1056 }));
        assert!(out.contains(&Cmd::Table { graphics: false, param: 2, heap: 5, slot: 2016 }));
        // The sky probe at 1000 + 832 / 8.
        assert!(out.contains(&Cmd::Table { graphics: false, param: 7, heap: 5, slot: 1104 }));
        let back = out.iter().rposition(|c| *c == Cmd::RootSignature { graphics: false, root: 3 }).unwrap();
        assert_eq!(&out[back + 1..back + 3], &[title, Cmd::Pipeline { pso: 7 }]);
        assert_eq!(out.iter().filter(|c| matches!(c, Cmd::Dispatch { .. })).count(), 3);
    }

    #[test]
    fn the_diffuse_stand_in_is_put_in_place_of_the_recorded_one() {
        let at = |res| Va::At { res, offset: 0 };
        let wait = || barriers(&[uav(0)]);
        let tables = [
            Cmd::Table { graphics: false, param: 1, heap: 5, slot: 100 },
            Cmd::Table { graphics: false, param: 2, heap: 5, slot: 200 },
            Cmd::RootView { graphics: false, kind: slot::UAV, param: 3, va: at(11) },
        ];
        let words = vec![0.8f32.to_bits(), 0, 0, 0, 0, 0, 64, 32, 0, 0, 0, 0, 0, 0, 0];
        let mut cmds = vec![Cmd::RootSignature { graphics: false, root: 9 }, Cmd::Constants { graphics: false, param: 0, offset: 0, values: words.clone() }];
        cmds.extend(tables.iter().cloned());
        for groups in [[8, 9, 1], [20, 45, 1], [8, 4, 1]] {
            cmds.extend([pso(8), Cmd::Dispatch { groups }, wait()]);
        }
        // The title's next command, and the reflections' stand-in (whose
        // first pass is the sky shares'), which stay.
        cmds.push(pso(77));
        cmds.extend([Cmd::RootSignature { graphics: false, root: 9 }, Cmd::Constants { graphics: false, param: 0, offset: 0, values: words.clone() }]);
        cmds.extend(tables.iter().cloned());
        cmds.extend([pso(8), Cmd::Dispatch { groups: [20, 45, 1] }, wait()]);

        let (out, n) = ambient(cmds.clone(), AmbientEdit { level: Some(0.08), ..Default::default() });
        assert_eq!(n, 1);
        assert_eq!(out[0], Cmd::RootSignature { graphics: false, root: AMBIENT_ROOT });
        let Cmd::Constants { values, .. } = &out[1] else { panic!("constants") };
        assert_eq!(f32::from_bits(values[0]), 0.08);
        assert_eq!(&out[2..5], &tables);
        let dispatched: Vec<[u32; 3]> = out
            .iter()
            .take_while(|c| **c != pso(77))
            .filter_map(|c| match c {
                Cmd::Dispatch { groups } => Some(*groups),
                _ => None,
            })
            .collect();
        assert_eq!(dispatched, [[8, 9, 1], crate::ambient::POINTS_GROUPS, crate::ambient::POINTS_GROUPS, [1, 1, 1], [8, 4, 1]]);
        assert!(out.contains(&pso(AMBIENT_PASSES[6])) && !out[..10].contains(&pso(8)));
        let next = out.iter().position(|c| *c == pso(77)).unwrap();
        assert_eq!(&out[next + 1..], &cmds[cmds.len() - 8..]);

        // At a share of 0, no raise; with `old`, only the share changes.
        let (out, _) = ambient(cmds.clone(), AmbientEdit { level: Some(0.0), ..Default::default() });
        assert!(!out.contains(&pso(AMBIENT_PASSES[6])));
        let (out, n) = ambient(cmds.clone(), AmbientEdit { level: Some(0.08), old: true, ..Default::default() });
        assert_eq!((n, out.len()), (1, cmds.len()));
        assert_eq!(out[1], Cmd::Constants { graphics: false, param: 0, offset: 0, values: [&[0.08f32.to_bits()][..], &words[1..]].concat() });

        // Where the light of visible surfaces is kept (the same view twice):
        // the cells and their mean, with the bright region and the rule
        // before given to them.
        let mut kept = vec![Cmd::RootSignature { graphics: false, root: 9 }, Cmd::Constants { graphics: false, param: 0, offset: 0, values: words.clone() }];
        kept.extend([
            Cmd::Table { graphics: false, param: 1, heap: 5, slot: 300 },
            Cmd::Table { graphics: false, param: 2, heap: 5, slot: 300 },
            Cmd::RootView { graphics: false, kind: slot::UAV, param: 3, va: at(11) },
        ]);
        kept.extend([pso(8), Cmd::Dispatch { groups: [8, 9, 1] }, wait(), pso(8), Cmd::Dispatch { groups: [1, 1, 1] }, wait(), pso(77)]);
        let (out, n) = ambient(kept, AmbientEdit { light: 3.0, before: true, ..Default::default() });
        assert_eq!(n, 1);
        let Cmd::Constants { values, .. } = &out[1] else { panic!("constants") };
        assert_eq!((f32::from_bits(values[1]), f32::from_bits(values[2])), (-3.0, -1.0));
        let tail = &out[out.len() - 7..];
        assert_eq!(tail[0], pso(AMBIENT_PASSES[0]));
        assert_eq!(tail[3], pso(AMBIENT_PASSES[1]));
        assert_eq!(tail[6], pso(77));
    }

    fn pso(pso: u32) -> Cmd {
        Cmd::Pipeline { pso }
    }
    fn go() -> Cmd {
        Cmd::Dispatch { groups: [1, 1, 1] }
    }
    fn uav(res: u32) -> Barrier {
        Barrier::Uav { flags: 0, res }
    }
    fn moved(res: u32, before: i32, after: i32) -> Barrier {
        Barrier::Transition {
            flags: 0,
            res,
            sub: ALL,
            before,
            after,
        }
    }
    fn barriers(all: &[Barrier]) -> Cmd {
        Cmd::Barriers { all: all.to_vec() }
    }

    #[test]
    fn pipelines_are_skipped() {
        let list = vec![
            pso(1),
            go(),
            pso(2),
            go(),
            go(),
            Cmd::CopyResource { dst: 1, src: 2 },
            pso(1),
            go(),
        ];
        let (out, n) = skip_pipelines(list.clone(), &HashSet::from([2]));
        assert_eq!(n, 2);
        assert_eq!(
            out,
            vec![
                pso(1),
                go(),
                pso(2),
                Cmd::CopyResource { dst: 1, src: 2 },
                pso(1),
                go()
            ]
        );
        assert_eq!(skip_pipelines(list.clone(), &HashSet::new()), (list, 0));
    }

    #[test]
    fn uav_barriers_are_dropped() {
        let list = vec![
            barriers(&[uav(0)]),
            go(),
            barriers(&[uav(1), moved(1, 8, 4)]),
        ];
        assert_eq!(
            no_uav_barriers(list.clone()),
            (vec![go(), barriers(&[moved(1, 8, 4)])], 2)
        );
        assert_eq!(
            barriers_only(list.clone()),
            vec![list[0].clone(), list[2].clone()]
        );
    }

    #[test]
    fn barriers_are_merged() {
        let list = vec![
            barriers(&[moved(1, 0, 8)]),
            pso(1),
            barriers(&[uav(2), moved(1, 8, 64)]),
            barriers(&[uav(0), uav(3)]),
            go(),
            // There and back again: nothing is left but the wait.
            barriers(&[moved(1, 8, 64)]),
            barriers(&[moved(1, 64, 8)]),
            go(),
            barriers(&[moved(4, 4, 128)]),
            barriers(&[moved(4, 128, 4)]),
        ];
        let (out, saved) = merge_barriers(list);
        assert_eq!(saved, 4);
        assert_eq!(
            out,
            vec![
                barriers(&[moved(1, 0, 64), uav(0)]),
                pso(1),
                go(),
                barriers(&[uav(1)]),
                go()
            ]
        );
        // Parts of a resource are not mixed up.
        let part = |sub, before, after| Barrier::Transition {
            flags: 0,
            res: 1,
            sub,
            before,
            after,
        };
        let list = vec![
            barriers(&[part(0, 4, 8)]),
            barriers(&[part(1, 4, 8)]),
            barriers(&[part(ALL, 8, 64)]),
        ];
        assert_eq!(
            merge_barriers(list).0,
            vec![barriers(&[part(0, 4, 8), part(1, 4, 8), part(ALL, 8, 64)])]
        );
    }

    #[test]
    fn clamp_copy_waits_for_the_end_of_a_split_transition() {
        let clamp = Clamp {
            at: 0,
            scratch: 7,
            bytes: 16,
            result: 256,
        };
        let transition = |flags| {
            barriers(&[Barrier::Transition {
                flags,
                res: clamp.scratch,
                sub: ALL,
                before: UNORDERED_ACCESS,
                after: INDIRECT_ARGUMENT,
            }])
        };
        let begin = transition(1);
        let end = transition(2);
        let pending = vec![
            go(),
            begin,
            barriers(&[moved(8, UNORDERED_ACCESS, INDIRECT_ARGUMENT)]),
            pso(3),
        ];
        assert!(keep_clamped(pending.clone(), &[clamp]).is_err());

        let mut list = pending;
        list.push(end);
        let mut expected = list.clone();
        expected.extend([
            barriers(&[moved(7, INDIRECT_ARGUMENT, COPY_SOURCE)]),
            Cmd::CopyBuffer {
                dst: RESULTS,
                dst_at: 256,
                src: 7,
                src_at: 0,
                len: 16,
            },
            barriers(&[moved(7, COPY_SOURCE, INDIRECT_ARGUMENT)]),
        ]);
        assert_eq!(keep_clamped(list.clone(), &[clamp]).unwrap(), expected);
        let next = moved(7, INDIRECT_ARGUMENT, UNORDERED_ACCESS);
        if let Some(Cmd::Barriers { all }) = list.last_mut() {
            all.push(next.clone());
        }
        expected.push(barriers(&[next]));
        assert_eq!(keep_clamped(list, &[clamp]).unwrap(), expected);
    }

    /// The host layer's batched clamps (as in capture-2): the scratch
    /// buffer is the view after the table of jobs, taken whole; the replay
    /// does not batch them again.
    #[test]
    fn batched_clamps_are_found() {
        let view = |kind, param, res| Cmd::RootView {
            graphics: false,
            kind,
            param,
            va: Va::At { res, offset: 0 },
        };
        let list = vec![
            Cmd::Pipeline { pso: 9 },
            view(slot::SRV, 0, 3),
            view(slot::SRV, 4, 4),
            view(slot::UAV, 5, 7),
            view(slot::UAV, 6, 8),
            Cmd::Dispatch { groups: [4, 1, 1] },
            Cmd::Pipeline { pso: 1 },
            view(slot::UAV, 5, 2),
            Cmd::Dispatch { groups: [1, 1, 1] },
        ];
        let mut next = 0;
        let size = |id: u32| u64::from(id) * 1000;
        let found = find_clamps(&list, &HashSet::from([9]), &mut next, &size);
        assert_eq!(found, [Clamp { at: 5, scratch: 7, bytes: 7000, result: 0 }]);
        assert_eq!(next, 7168);
        let (same, done) = batch_clamps(list.clone(), &HashSet::from([9]), &HashSet::new(), 99, false, &mut Vec::new());
        assert_eq!((same, done), (list, Batched::default()));
    }

    #[test]
    fn clamps_are_found_kept_and_skipped() {
        let clamp = |scratch, stride, records| {
            vec![
                barriers(&[uav(0), moved(scratch, 0, 8)]),
                pso(9),
                Cmd::Constants {
                    graphics: false,
                    param: 0,
                    offset: 0,
                    values: vec![10, stride, records, 0, 0, 0],
                },
                Cmd::RootView {
                    graphics: false,
                    kind: 3,
                    param: 3,
                    va: Va::At {
                        res: scratch,
                        offset: 0,
                    },
                },
                go(),
                barriers(&[uav(0), moved(scratch, 8, 0x200)]),
            ]
        };
        let run = |args, at| Cmd::Indirect {
            signature: 1,
            most: 1,
            args,
            at,
            count: 0,
            count_at: 0,
        };
        let mut list = clamp(5, 12, 2);
        list.extend([pso(1), run(5, 12), run(5, 0), run(6, 0)]);
        list.extend(clamp(5, 12, 100));
        list.extend([pso(1), run(5, 24), barriers(&[moved(5, 0x200, 0)])]);
        let mut next = 0;
        let found = find_clamps(&list, &HashSet::from([9]), &mut next, &|_| 0);
        assert_eq!(
            found
                .iter()
                .map(|c| (c.scratch, c.bytes, c.result))
                .collect::<Vec<_>>(),
            [(5, 24, 0), (5, 1200, 256)]
        );
        assert_eq!(next, 256 + 1280);
        let kept = keep_clamped(list.clone(), &found).unwrap();
        assert_eq!(kept.len(), list.len() + 6);
        assert_eq!(
            kept[7],
            Cmd::CopyBuffer {
                dst: RESULTS,
                dst_at: 0,
                src: 5,
                src_at: 0,
                len: 24
            }
        );
        assert_eq!(
            kept.iter()
                .filter(|c| matches!(c, Cmd::CopyBuffer { .. }))
                .count(),
            2
        );
        let skipped = skip_clamps(list, &found);
        assert!(
            !skipped
                .iter()
                .any(|c| matches!(c, Cmd::Dispatch { .. } | Cmd::Barriers { .. }))
        );
        let runs: Vec<(u32, u64)> = skipped
            .iter()
            .filter_map(|c| {
                if let Cmd::Indirect { args, at, .. } = c {
                    Some((*args, *at))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            runs,
            [(RESULTS, 12), (RESULTS, 0), (6, 0), (RESULTS, 256 + 24)]
        );
    }

    #[test]
    fn clamps_are_batched() {
        use crate::indirect::batch::job;
        let clamp = |kind, offset, records, source| {
            let view = |param, res| Cmd::RootView {
                graphics: false,
                kind: 2,
                param,
                va: Va::At { res, offset: 0 },
            };
            vec![
                barriers(&[uav(0), moved(5, 0x200, 8)]),
                Cmd::RootSignature {
                    graphics: false,
                    root: 8,
                },
                pso(9),
                Cmd::Constants {
                    graphics: false,
                    param: 0,
                    offset: 0,
                    values: vec![kind, 32, records, offset, 0, 0],
                },
                view(1, source),
                view(2, source),
                view(3, 5),
                view(4, 6),
                go(),
                barriers(&[uav(0), moved(5, 8, 0x200)]),
            ]
        };
        let run = |at| Cmd::Indirect {
            signature: 1,
            most: 1,
            args: 5,
            at,
            count: 0,
            count_at: 0,
        };
        // A dispatch, two indirect ones with a wait of the title's between
        // them, then draws: a window of two and another buffer's.
        let mut list = vec![pso(1), go()];
        list.extend(clamp(2, 0, 1, 70));
        list.extend([pso(1), run(0)]);
        list.extend(clamp(2, 64, 1, 70));
        list.extend([pso(1), run(0), barriers(&[uav(0)])]);
        list.extend(clamp(2, 64, 1, 70));
        list.extend([pso(1), run(0)]);
        list.extend(clamp(10, 128, 2, 70));
        list.extend([pso(2), run(0), run(32), run(32)]);
        list.extend(clamp(10, 256, 1, 71));
        list.extend([pso(2), run(0)]);
        let (clamps, compute) = (HashSet::from([9]), HashSet::from([1]));
        let table = 16 + 16 * 2048;
        for (careful, batches) in [(false, 3), (true, 4)] {
            let mut jobs = Vec::new();
            let (out, done) = batch_clamps(list.clone(), &clamps, &compute, 99, careful, &mut jobs);
            assert_eq!((done.clamps, done.batches, done.jobs), (5, batches, 6), "careful {careful}");
            assert_eq!(jobs.len(), table * batches as usize);
            let passes = out.iter().filter(|c| matches!(c, Cmd::Pipeline { pso: BATCH })).count();
            assert_eq!(passes, batches as usize);
            // Nothing of the clamps is left; the title's wait is.
            assert!(!out.contains(&pso(9)) && out.contains(&barriers(&[uav(0)])));
            let names_5 = |c: &Cmd| matches!(c, Cmd::Barriers { all } if all.iter().any(|b| matches!(b, Barrier::Transition { res: 5, .. })));
            assert!(!out.iter().any(names_5));
            let places: Vec<u64> = out
                .iter()
                .filter_map(|c| match c {
                    Cmd::Indirect { args: 99, at, .. } => Some(*at),
                    _ => None,
                })
                .collect();
            assert_eq!(places, [0, 32, 64, 96, 128, 128, 160]);
            // The last table: two records, one read twice, then one of the
            // other buffer.
            let word = |i: usize| {
                let at = jobs.len() - table + 4 * i;
                u32::from_le_bytes(jobs[at..at + 4].try_into().unwrap())
            };
            assert_eq!(word(0), 3);
            let all: Vec<u32> = (4..16).map(word).collect();
            assert_eq!(
                all,
                [
                    [job(0, 10, 1), 128, 96, 0],
                    [job(0, 10, 2), 160, 128, 0],
                    [job(1, 10, 1), 256, 160, 0]
                ]
                .concat()
            );
            let sources: Vec<u32> = out
                .iter()
                .filter_map(|c| match c {
                    Cmd::RootView { param: 1, va: Va::At { res, .. }, .. } => Some(*res),
                    _ => None,
                })
                .collect();
            assert_eq!(sources.last(), Some(&71));
            // It ends common, as it began.
            assert_eq!(out.last(), Some(&barriers(&[moved(99, 0x200, 0)])));
        }
        // A list without clamps is left as it is.
        let plain = vec![pso(1), go(), barriers(&[uav(0)])];
        let (out, done) = batch_clamps(plain.clone(), &clamps, &compute, 99, false, &mut Vec::new());
        assert_eq!((out, done), (plain, Batched::default()));
    }

    /// A batched pass as the host records it: its wait and move, its
    /// pipeline, sources (`sources`, then the table), scratch buffer 7 and
    /// budget, the dispatch, the move back.
    fn batch_pass(sources: &[u32]) -> Vec<Cmd> {
        let view = |kind, param: usize, res| Cmd::RootView {
            graphics: false,
            kind,
            param: param as u32,
            va: Va::At { res, offset: 0 },
        };
        let mut out = vec![
            barriers(&[uav(0), moved(7, INDIRECT_ARGUMENT, UNORDERED_ACCESS)]),
            Cmd::RootSignature { graphics: false, root: 8 },
            pso(9),
        ];
        for i in 0..4 {
            out.push(view(slot::SRV, i, sources.get(i).copied().unwrap_or(sources[0])));
        }
        out.extend([
            view(slot::SRV, 4, 50),
            view(slot::UAV, 5, 7),
            view(slot::UAV, 6, 51),
            go(),
            barriers(&[moved(7, UNORDERED_ACCESS, INDIRECT_ARGUMENT)]),
        ]);
        out
    }

    fn run(at: u64) -> Cmd {
        Cmd::Indirect {
            signature: 1,
            most: 1,
            args: 7,
            at,
            count: 0,
            count_at: 0,
        }
    }

    /// The passes wide batches would not make: after a full table or with a
    /// new source, and nothing of the title's between that ends a batch.
    #[test]
    fn joinable_clamps_are_found_and_skipped() {
        let (psos, compute) = (HashSet::from([9]), HashSet::from([1, 9]));
        let mut list = vec![pso(2)];
        // A full table of draws, then another pass of the same source: joins.
        list.extend(batch_pass(&[70]));
        list.extend([pso(2)]);
        list.extend((0..256).map(|i| run(i * 32)));
        list.extend(batch_pass(&[70]));
        list.extend([pso(2), run(8192)]);
        // A new source with draws between: joins.
        list.extend(batch_pass(&[71, 70]));
        list.extend([pso(2), run(16384)]);
        // The title's wait before: does not.
        list.push(barriers(&[uav(0)]));
        list.extend(batch_pass(&[72]));
        list.extend([pso(2), run(24576)]);
        // Indirect dispatches, then a pass whose first execution is a draw:
        // does not (the draw waits for them).
        list.extend([pso(1), run(24576 + 32)]);
        list.extend(batch_pass(&[73]));
        list.extend([pso(2), run(32768)]);
        // Neither full nor new: ended for something else (a draw that
        // stores to buffers): does not.
        list.extend(batch_pass(&[73]));
        list.extend([pso(2), run(40960)]);
        let mut next = 0;
        let found = find_clamps(&list, &psos, &mut next, &|_| 256 << 10);
        assert_eq!(found.len(), 6);
        assert_eq!(joinable_clamps(&list, &found, &psos, &compute), [1, 2]);
        let out = skip_some_clamps(list.clone(), &found, &[1, 2]);
        assert_eq!(out.iter().filter(|c| matches!(c, Cmd::Dispatch { .. })).count(), 4);
        // Their own barrier calls went with them; the others' stayed.
        let moves = |l: &[Cmd]| l.iter().filter(|c| matches!(c, Cmd::Barriers { all } if all.iter().any(|b| matches!(b, Barrier::Transition { res: 7, .. })))).count();
        assert_eq!((moves(&list), moves(&out)), (12, 8));
        // Their executions read the results; the others the scratch buffer.
        let reads: Vec<(u32, u64)> = out
            .iter()
            .filter_map(|c| match c {
                Cmd::Indirect { args, at, .. } => Some((*args, *at)),
                _ => None,
            })
            .collect();
        assert_eq!(reads[256], (RESULTS, found[1].result + 8192));
        assert_eq!(reads[257], (RESULTS, found[2].result + 16384));
        assert_eq!(reads[0], (7, 0));
        assert_eq!(reads[258], (7, 24576));
        assert_eq!(skip_some_clamps(list.clone(), &found, &[]), list);
    }

    /// A clamp's barrier call joins the title's right before it, not one
    /// with work between; the passes swap to the pass of one group.
    #[test]
    fn clamp_barriers_merge_and_passes_swap() {
        let psos = HashSet::from([9]);
        let mut list = vec![barriers(&[uav(3)])];
        list.extend(batch_pass(&[70]));
        list.extend([pso(2), run(0), go()]);
        list.extend(batch_pass(&[70]));
        let mut next = 0;
        let found = find_clamps(&list, &psos, &mut next, &|_| 1024);
        let (merged, saved) = merge_clamp_barriers(list.clone(), &found);
        assert_eq!(saved, 1);
        assert_eq!(merged[0], barriers(&[uav(0), moved(7, INDIRECT_ARGUMENT, UNORDERED_ACCESS)]));
        assert_eq!(merged.len(), list.len() - 1);
        let (swapped, n) = scan_clamps(list.clone(), &psos);
        assert_eq!(n, 2);
        assert!(swapped.contains(&Cmd::Pipeline { pso: SCAN_CLAMP }) && !swapped.contains(&pso(9)));
        assert!(swapped.contains(&Cmd::RootSignature { graphics: false, root: SCAN_CLAMP }));
        assert_eq!(swapped.iter().filter(|c| **c == Cmd::Dispatch { groups: [1, 1, 1] }).count(), 3);
        // A clamp of one execution (no scratch buffer of a batch) stays.
        let one = vec![Cmd::RootSignature { graphics: false, root: 8 }, pso(9), go()];
        assert_eq!(scan_clamps(one.clone(), &psos), (one, 0));
    }
}
