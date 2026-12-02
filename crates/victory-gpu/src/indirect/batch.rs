//! Clamps of many executions in one pass: the arguments of every indirect
//! execution between two points where they may change are bounded together,
//! at the first of them.
//!
//! The executions that come after it are not known yet when the pass is
//! recorded, so it reads what to clamp from a table of jobs in upload
//! memory, which the CPU goes on filling while the list is recorded: the
//! pass is as wide as the table and its threads past the count do nothing.
//! An execution that asks for a record already in the table (the title's
//! tile classes) reads the same clamped one.
//!
//! What the records charge the list's budget is as for records clamped
//! alone, times the executions that read them.
//!
//! Two switches change the pass's shape ([`Shape`]), not what it bounds:
//!
//! - `VICTORY_CLAMP_SCAN=1`: one group charges the budget with a prefix sum
//!   of its records' costs, and the budget's words are read with the table,
//!   not after it. The pass of 256 jobs in groups of 64 waited, one after
//!   the other, for the table's count (upload memory, across the bus), then
//!   for the job, then for the records, then for an atomic read of the
//!   budget and a compare and swap per group: some five trips to memory
//!   between two full waits, 218 times a frame in capture-2 (1.26 ms of the
//!   card's time and the waits around it, docs/card-time.md). Here the count
//!   and the job are read at once and the budget beside them: two trips.
//!   The passes of a list are ordered by the full waits before each, so the
//!   budget is read and written plainly. A record that does not fit takes
//!   the rest (`VICTORY_INDIRECT_REST=0` keeps the passes of 64). Replayed
//!   (`--clamp-scan`): 0.7-1.1 ms of the frame.
//! - `VICTORY_INDIRECT_BATCH_WIDE=1`: tables of 1,024 jobs read from up to 8
//!   host copies, where 256 and 4 ended batches with nothing of the title
//!   between them: in capture-2 24 of the 218 passes followed a full table
//!   and 7 a fifth source. Replayed without the 30 passes it saves
//!   (`--join-clamps`): 0.8 ms.

use windows::Win32::Graphics::Direct3D12::*;

use super::{Clamp, uav_barrier};
use crate::host::transition;

/// The jobs of a pass of the default shape.
pub(crate) const JOBS: u32 = 256;
/// The jobs of a wide one (`VICTORY_INDIRECT_BATCH_WIDE=1`).
pub(crate) const WIDE_JOBS: u32 = 1024;
/// The bytes of a default table in upload memory: the count, then the jobs.
#[cfg(test)]
pub(crate) const TABLE: u64 = table_bytes(JOBS);
/// The bytes of a clamped record's place in the scratch buffer.
pub(crate) const SLOT: u32 = 32;
/// The source buffers a pass of the default shape can read.
pub(crate) const SOURCES: usize = 4;
/// The most a pass of any shape reads.
pub(crate) const MOST_SOURCES: usize = 8;
/// The most executions charged by one job: the most a record costs (2^26)
/// as often still fits 32 bits.
pub(crate) const TIMES: u32 = 31;

/// The bytes of a table of `jobs` jobs.
pub(crate) const fn table_bytes(jobs: u32) -> u64 {
    16 + 16 * jobs as u64
}

/// What a pass looks like: its jobs, the sources it reads, and how it charges
/// the budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    pub(crate) jobs: u32,
    pub(crate) sources: usize,
    /// One group, with a prefix sum ([`SCAN_BODY`]); else groups of 64.
    pub(crate) scan: bool,
}

impl Shape {
    /// The shape lists were recorded with before the switches.
    pub(crate) const OLD: Shape = Shape { jobs: JOBS, sources: SOURCES, scan: false };

    /// The shape this run's passes have (`VICTORY_CLAMP_SCAN`,
    /// `VICTORY_INDIRECT_BATCH_WIDE`).
    pub(crate) fn current() -> Shape {
        static SHAPE: std::sync::OnceLock<Shape> = std::sync::OnceLock::new();
        *SHAPE.get_or_init(|| {
            let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
            let wide = on("VICTORY_INDIRECT_BATCH_WIDE");
            let scan = on("VICTORY_CLAMP_SCAN") && super::rest() == 1;
            let shape = Shape {
                jobs: if wide { WIDE_JOBS } else { JOBS },
                sources: if wide { MOST_SOURCES } else { SOURCES },
                scan,
            };
            if shape != Shape::OLD {
                tracing::info!(
                    jobs = shape.jobs,
                    sources = shape.sources,
                    scan = shape.scan,
                    "batched argument clamps: wider tables (VICTORY_INDIRECT_BATCH_WIDE) / one group with a prefix sum (VICTORY_CLAMP_SCAN)"
                );
            }
            shape
        })
    }

    /// The bytes of its table.
    pub(crate) fn table(&self) -> u64 {
        table_bytes(self.jobs)
    }

    /// The groups the pass is dispatched with.
    pub(crate) fn groups(&self) -> u32 {
        if self.scan { 1 } else { self.jobs.div_ceil(64) }
    }

    /// Its HLSL.
    pub(crate) fn source(&self) -> String {
        let n = self.sources;
        let srvs: Vec<String> = (0..=n).map(|i| format!("SRV(t{i})")).collect();
        let mut s = format!("#define RS \"{}, UAV(u0), UAV(u1)\"\n#define JOBS {}u\n", srvs.join(", "), self.jobs);
        for i in 0..n {
            s += &format!("ByteAddressBuffer src{i} : register(t{i});\n");
        }
        s += &format!(
            "// The count, 12 bytes of nothing, then per job: source (bits 0-3), kind\n\
             // (4-7), words (8-11) and the executions that read it (16-31); the\n\
             // record's offset in the source; its place in the scratch buffer; nothing.\n\
             ByteAddressBuffer jobs : register(t{n});\n"
        );
        s += "uint load(uint source, uint at) {\n";
        for i in 0..n - 1 {
            s += &format!("    if (source == {i}) return src{i}.Load(at);\n");
        }
        s += &format!("    return src{}.Load(at);\n}}\n", n - 1);
        s += OUT;
        s += BOUND;
        s += if self.scan { SCAN_BODY } else { BODY };
        s
    }
}

/// The pass of the default shape, as lists were recorded with it.
#[cfg(test)]
pub(crate) fn old_source() -> String {
    Shape::OLD.source()
}

/// What a record of `kind` becomes and costs, as the clamp of one
/// execution (`super::SOURCE`) bounds them: `record`, `kind` and `words`
/// set, `cost` and `asked` out.
const BOUND: &str = r#"
static const uint BUDGET = 1u << 27;
static const uint GROUPS = 1u << 20;
void bound(uint kind, inout uint record[5], out uint cost, out uint asked) {
    cost = 0;
    asked = 0;
    if (kind <= 1) {
        if (record[0] >= 1u << 23) {
            record[0] = 0;
            record[1] = 0;
        }
        record[1] = min(record[1], (1u << 26) / max(record[0], 1u));
        cost = record[0] * record[1];
    } else if (kind == 2) {
        uint3 g = uint3(record[0], record[1], record[2]);
        g = min(g, uint3(g.x <= WIDEST ? WIDEST : 65535u, 65535u, 65535u));
        if ((g.y != 0 && g.x > GROUPS / g.y) || (g.z != 0 && g.x * g.y > GROUPS / g.z)) {
            g = uint3(0, 0, 0);
        }
        cost = g.x * g.y * g.z * 64u;
        record[0] = g.x;
        record[1] = g.y;
        record[2] = g.z;
    } else {
        if (record[0] > 65535u) {
            record[0] = 0;
            record[1] = 0;
            record[2] = 0;
        }
        asked = record[0];
        // The counts after the first mean nothing (`super::one_dim`).
        bool one = ONE_DIM && record[0] > 0;
        record[1] = one ? 1u : min(record[1], 1u);
        record[2] = one ? 1u : min(record[2], 1u);
        cost = record[0] * record[1] * record[2] * 128u;
    }
}
"#;

/// The views the passes write.
const OUT: &str = r#"
// Written as words: Wine's compiler stores to structured buffers only.
RWStructuredBuffer<uint> dst_args : register(u0);
// In words: 0 the budget, 1-4 diagnostics.
RWStructuredBuffer<uint> budget : register(u1);
"#;

/// Groups of 64, each charging the budget with a compare and swap (after
/// [`OUT`] and [`BOUND`]).
const BODY: &str = r#"
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;

[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint count = jobs.Load(0);
    bool active = id.x < count;
    uint4 job = uint4(0, 0, 0, 0);
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = 0;
    uint words = 0;
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
    }
    if (active) {
        job = jobs.Load4(16 + id.x * 16);
        kind = (job.x >> 4) & 15;
        words = min((job.x >> 8) & 15, 5);
        for (uint w = 0; w < words; w++) {
            record[w] = load(job.x & 15, job.y + w * 4);
        }
        bound(kind, record, cost, asked);
        cost *= job.x >> 16;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && kind > 2) {
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    uint first = id.x - gi;
    uint n = count > first ? min(64u, count - first) : 0u;
    if (gi == 0 && n > 0) {
        uint before;
        InterlockedOr(budget[0], 0, before);
        // No `[allow_uav_condition]`: Wine's compiler stops at it.
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next < c) ? (REST ? BUDGET : next) : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            InterlockedCompareExchange(budget[0], before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        uint refused = 0;
        uint biggest = 0;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at < c) ? (REST ? BUDGET : at) : (at + c);
                refused += 1 - fit;
                biggest = max(biggest, c);
            }
            fits[k] = fit;
        }
        // Diagnostics: the records that run empty for want of budget, and
        // the largest cost there was (small ones are not told).
        uint told;
        if (refused > 0) {
            InterlockedAdd(budget[3], refused, told);
        }
        if (biggest >= (1u << 22)) {
            InterlockedMax(budget[4], biggest, told);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0 && all_asked > 0) {
        uint was;
        InterlockedMax(budget[1], largest_asked, was);
        InterlockedAdd(budget[2], all_asked, was);
    }
    if (!active) {
        return;
    }
    if (fits[gi] == 0) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    for (uint s = 0; s < words; s++) {
        dst_args[job.z / 4 + s] = record[s];
    }
}
"#;

/// One group: a prefix sum of the costs says which records fit (after
/// [`OUT`] and [`BOUND`]). Sums saturate at `SAT`, one past the budget: two
/// of them still fit 32 bits.
const SCAN_BODY: &str = r#"
static const uint SAT = BUDGET + 1u;
groupshared uint sums[JOBS];
groupshared uint before_all;
groupshared uint largest_asked;
groupshared uint all_asked;
groupshared uint refused_all;
groupshared uint biggest_all;
[numthreads(JOBS, 1, 1)]
void main(uint3 group : SV_GroupID, uint gi : SV_GroupIndex) {
    // The count and the job at once (the table is JOBS jobs long, so the
    // job is there to read whatever the count), and the budget's words
    // beside them. One group charges: lists recorded for passes of groups
    // of 64 dispatch more, which do nothing.
    uint count = jobs.Load(0);
    uint4 job = jobs.Load4(16 + gi * 16);
    uint4 noted = uint4(0, 0, 0, 0);
    uint biggest_noted = 0;
    if (gi == 0) {
        noted = uint4(budget[0], budget[1], budget[2], budget[3]);
        biggest_noted = budget[4];
        largest_asked = 0;
        all_asked = 0;
        refused_all = 0;
        biggest_all = 0;
    }
    bool active = group.x == 0 && gi < count;
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = (job.x >> 4) & 15;
    uint words = active ? min((job.x >> 8) & 15, 5) : 0;
    for (uint w = 0; w < words; w++) {
        record[w] = load(job.x & 15, job.y + w * 4);
    }
    if (active) {
        bound(kind, record, cost, asked);
        cost *= job.x >> 16;
    }
    sums[gi] = min(cost, SAT);
    if (gi == 0) {
        before_all = noted.x;
    }
    GroupMemoryBarrierWithGroupSync();
    uint was;
    if (active && kind > 2) {
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    // Inclusive prefix sums, in lane order.
    [unroll]
    for (uint d = 1; d < JOBS; d <<= 1) {
        uint add = gi >= d ? sums[gi - d] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sums[gi] = min(sums[gi] + add, SAT);
        GroupMemoryBarrierWithGroupSync();
    }
    uint before = before_all;
    // A record fits whole after those before it, or runs empty; the first
    // that does not fit takes the rest, so none with a cost after it fits.
    bool fit = cost == 0 || before + sums[gi] <= BUDGET;
    if (active && !fit) {
        InterlockedAdd(refused_all, 1u, was);
    }
    if (active && cost > 0) {
        InterlockedMax(biggest_all, cost, was);
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && group.x == 0) {
        uint total = sums[JOBS - 1];
        uint next = before + total > BUDGET ? BUDGET : before + total;
        // Diagnostics as the passes of 64 note them: the largest group count
        // a mesh record asked for and the groups asked in all; the records
        // refused; the largest cost, if 2^22 or more.
        uint4 now = uint4(next, noted.y, noted.z, noted.w + refused_all);
        if (all_asked > 0) {
            now.y = max(now.y, largest_asked);
            now.z += all_asked;
        }
        if (any(now != noted)) {
            budget[0] = now.x;
            budget[1] = now.y;
            budget[2] = now.z;
            budget[3] = now.w;
        }
        if (biggest_all >= (1u << 22) && biggest_all > biggest_noted) {
            budget[4] = biggest_all;
        }
    }
    if (!active) {
        return;
    }
    if (!fit) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    for (uint s = 0; s < words; s++) {
        // In words: job.z is a byte offset, a multiple of 4.
        dst_args[job.z / 4 + s] = record[s];
    }
}
"#;

/// The words of a record of `kind` (PC argument numbering).
pub(crate) fn words(kind: u32) -> Option<u32> {
    super::min_stride(kind).map(|bytes| bytes / 4)
}

/// A job's first word.
pub(crate) fn job(source: u32, kind: u32, times: u32) -> u32 {
    source | (kind << 4) | (words(kind).unwrap_or(0) << 8) | (times << 16)
}

/// The jobs of a pass as the CPU fills them ([`Shape::source`]), and where it
/// keeps which record is where.
#[derive(Default)]
pub(crate) struct Table {
    /// The table in upload memory ([`table_bytes`] of `jobs` bytes).
    at: usize,
    /// The place of the first clamped record in the scratch buffer.
    base: u32,
    /// The jobs it has room for.
    jobs: u32,
    /// The host copies it can read, by number ([`crate::shadow::Shadow::id`];
    /// 0: none).
    sources: [u64; MOST_SOURCES],
    /// How many executions each job is charged for so far.
    times: Vec<u32>,
    /// The job of a record (source, offset, kind).
    known: std::collections::HashMap<(u32, u32, u32), u32>,
}

impl Table {
    /// A table of [`JOBS`] jobs at `at`, with no job yet.
    ///
    /// # Safety
    /// As [`Table::with_jobs`]'s.
    #[cfg(test)]
    pub(crate) unsafe fn new<const N: usize>(at: *mut u8, base: u32, sources: [u64; N]) -> Table {
        // SAFETY: the caller's.
        unsafe { Table::with_jobs(at, base, &sources, JOBS) }
    }

    /// A table of `jobs` jobs at `at` that names `sources` (at most
    /// [`MOST_SOURCES`]), with no job yet.
    ///
    /// # Safety
    /// `at` is [`table_bytes`] of `jobs` bytes of mapped upload memory,
    /// 4-byte aligned, that live until the list that reads them is recorded
    /// and is not run before.
    pub(crate) unsafe fn with_jobs(at: *mut u8, base: u32, sources: &[u64], jobs: u32) -> Table {
        // SAFETY: the caller's.
        unsafe { at.cast::<u32>().write_volatile(0) };
        let mut named = [0; MOST_SOURCES];
        for (to, from) in named.iter_mut().zip(sources) {
            *to = *from;
        }
        Table { at: at as usize, base, jobs, sources: named, ..Table::default() }
    }

    /// The place in the scratch buffer of the record of `kind` at `offset`
    /// of the host copy `id`, once the pass has run: a job of it is added if
    /// there is none. `None` if the pass cannot read that copy or has no
    /// room for another job.
    pub(crate) fn place(&mut self, id: u64, offset: u64, kind: u32) -> Option<u64> {
        let source = self.sources.iter().position(|&s| s == id && s != 0)? as u32;
        let offset = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4))?;
        offset.checked_add(words(kind)? * 4)?;
        let key = (source, offset, kind);
        let table = self.at as *mut u32;
        let place = |i: u32| u64::from(self.base + i * SLOT);
        if let Some(&i) = self.known.get(&key)
            && self.times[i as usize] < TIMES
        {
            self.times[i as usize] += 1;
            // SAFETY: the job's own word of the table ([`Table::new`]).
            unsafe { table.add(4 + 4 * i as usize).write_volatile(job(source, kind, self.times[i as usize])) };
            return Some(place(i));
        }
        let i = self.times.len() as u32;
        if i == self.jobs {
            return None;
        }
        self.times.push(1);
        self.known.insert(key, i);
        // SAFETY: inside the table: fewer than `jobs` jobs before it.
        unsafe {
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(self.base + i * SLOT);
            to.add(3).write_volatile(0);
            table.write_volatile(i + 1);
        }
        Some(place(i))
    }
}

/// Whether the wait before a batch and its scratch buffer's move go with the
/// barriers held for the list's next use (`VICTORY_JOIN_CLAMP_BARRIERS=1`,
/// with `VICTORY_JOIN_BARRIERS=1`): one call with the title's barriers
/// before it instead of a call of its own. In capture-2 (barriers not
/// precise) 156 of the 218 passes came right after a barrier call of the
/// title's.
pub(crate) fn join_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOIN_CLAMP_BARRIERS").is_some_and(|v| v == "1"))
}

/// Records the pass of `shape` over the table at `jobs` (a host address)
/// into `dst`, which is in state `before` and left in `INDIRECT_ARGUMENT`:
/// after every earlier shader write (the title's argument passes), before
/// what reads the clamped records. `sources`: as many as the shape reads.
/// `held`: records the barriers before the pass (the list's own call, or
/// held with others, [`join_barriers`]).
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn record(
    c: &Clamp,
    shape: Shape,
    l: &ID3D12GraphicsCommandList,
    held: Option<&dyn Fn(&[D3D12_RESOURCE_BARRIER])>,
    (dst, before): (&ID3D12Resource, D3D12_RESOURCE_STATES),
    budget: u64,
    sources: &[u64],
    jobs: u64,
) {
    let after = transition(
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    );
    let first = [uav_barrier(), transition(dst, before, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)];
    // SAFETY: an open list; our root signature and pipeline; live buffers:
    // the sources and the table are read in the common state (promoted).
    unsafe {
        match held {
            Some(held) => held(&first),
            None => l.ResourceBarrier(&first),
        }
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        for i in 0..shape.sources {
            l.SetComputeRootShaderResourceView(i as u32, sources.get(i).or(sources.first()).copied().unwrap_or(0));
        }
        let n = shape.sources as u32;
        l.SetComputeRootShaderResourceView(n, jobs);
        l.SetComputeRootUnorderedAccessView(n + 1, dst.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(n + 2, budget);
        l.Dispatch(shape.groups(), 1, 1);
        // Nothing else the pass writes is read before the next full wait
        // (the budget, by the next pass): only the records have to be there.
        l.ResourceBarrier(&[after]);
    }
}

/// Same as [`record`], recording through [`crate::host::rec::Rec`] so that:
/// - when `join_first` ([`join_barriers`]) is set, `first` coalesces with
///   previously held barriers and flushes right before `Dispatch` (via `Deref`
///   on `rec`) instead of prematurely flushing before `record_rec` is entered;
/// - the trailing `dst: UAV -> INDIRECT_ARGUMENT` transition goes through
///   `rec.barriers` so it coalesces with following title barriers before the
///   next `ExecuteIndirect`.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_rec(
    c: &Clamp,
    shape: Shape,
    rec: &crate::host::rec::Rec,
    join_first: bool,
    (dst, before): (&ID3D12Resource, D3D12_RESOURCE_STATES),
    budget: u64,
    sources: &[u64],
    jobs: u64,
) {
    let after = transition(
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    );
    let first = [uav_barrier(), transition(dst, before, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)];
    // SAFETY: an open list; our root signature and pipeline; live buffers:
    // the sources and the table are read in the common state (promoted).
    unsafe {
        if join_first {
            rec.barriers(&first);
        } else {
            rec.ResourceBarrier(&first);
        }
        let s = rec.quiet();
        s.SetComputeRootSignature(&c.root);
        s.SetPipelineState(&c.pso);
        for i in 0..shape.sources {
            s.SetComputeRootShaderResourceView(i as u32, sources.get(i).or(sources.first()).copied().unwrap_or(0));
        }
        let n = shape.sources as u32;
        s.SetComputeRootShaderResourceView(n, jobs);
        s.SetComputeRootUnorderedAccessView(n + 1, dst.GetGPUVirtualAddress());
        s.SetComputeRootUnorderedAccessView(n + 2, budget);
        rec.Dispatch(shape.groups(), 1, 1);
        // Nothing else the pass writes is read before the next full wait
        // (the budget, by the next pass): only the records have to be there.
        rec.barriers(&[after]);
    }
}
