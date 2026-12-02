//! Diagnostics: the flash detector (`VICTORY_FLASH_WATCH=1`).
//!
//! While the player moves, whole groups of trees vanish for exactly one
//! frame and come back. The title culls on the GPU: its compute passes write
//! the group counts of one-record indirect executions, so the CPU issues the
//! same executions every frame and only the arguments say what runs. This
//! reads back what each indirect execution actually ran (the clamped record
//! the host's `ExecuteIndirect` read), per frame, and flags a frame where a
//! pipeline ran far less work than in the frames before and after it while
//! the title issued as many executions of it.
//!
//! How the records come back: a batch's clamped records (`crate::indirect::batch`)
//! stay in the batch's place until the list closes, so the batch buffers a
//! list used are copied to a read-back buffer at its close (one copy each);
//! an execution clamped alone (or read from a window) has its records copied
//! right after it, as the next clamp overwrites them. That is two state
//! changes of the scratch buffer per such execution, which the title's
//! executions (one record, no count: batched) mostly do not need. Once the
//! list has run (its reset, or its end if it is let go of), the records are
//! read and summed by frame (the frame its first execution was recorded in),
//! by pipeline, and by execution (pipeline and argument address).
//!
//! A frame is looked at once it and both neighbours are complete (every list
//! with executions in them has run): a pipeline is flagged when its work
//! (groups of dispatches and mesh dispatches, vertex instances of draws) is
//! below `VICTORY_FLASH_DROP` percent (60) of both neighbours', both
//! neighbours ran at least a floor of work (64 groups, 4,096 vertex
//! instances), and the frame issued at least 80 % of the neighbours'
//! executions of it (else the work moved to another frame on the CPU side,
//! which is no flash). A flagged frame is logged with, per pipeline, the
//! work and executions of the three frames, and its executions that ran
//! empty (or far less) where the same execution ran work in a neighbour:
//! the argument address, whether the record came from a batch (and which),
//! the host copy and what it is (in place, the GPU's only, not watched, in
//! the card's memory, written by shaders, shader writes still in flight
//! when the execution was recorded), the record, the list (frames it was
//! recorded, submitted and ran in, its batches, the records its budget
//! refused and the largest cost asked) and the frame's value waits.
//!
//! Vegetation is singled out by the programs' names
//! (`VICTORY_FLASH_NAMES=<text>,..`, case-insensitive parts of the names; by
//! default tree, foliage, veg, leaf, leaves, speedtree, grass, plant, bush,
//! branch, frond, palm): each such pipeline is logged when first seen, and
//! flagged ones are marked `[veg]`.
//!
//! Direct draws and mesh dispatches are counted by pipeline too (their
//! counts as the title gave them): a pipeline whose direct work falls the
//! same way in a frame that issued as many direct calls is logged apart, as
//! work the title's CPU side left out (which points at what it read back).
//! Flagged frames carry their time (`crate::host::now_ms`, as the pop
//! watch's, `VICTORY_POP_WATCH`): a blip the pop watch saw with no flag near
//! it ran its usual work, so its cause is in what the work read (instance
//! data, views, textures), not in the culling's counts.
//!
//! The frame recorder cannot be armed for a flagged frame: a flag is known
//! some frames after the frame ran, and the recorder starts a few frames
//! after its trigger, once per process. So there is no capture switch.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use crate::host::{HostList, ReadBack, host, transition};
use crate::pipeline::host::HostPipeline;
use crate::shadow::Shadow;

/// Whether the detector is on (`VICTORY_FLASH_WATCH=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_FLASH_WATCH");
        if on {
            tracing::info!(
                drop = share(),
                names = ?names(),
                "flash watch: indirect work read back per frame (VICTORY_FLASH_WATCH)"
            );
        }
        on
    })
}

/// The share of both neighbours' work below which a pipeline is flagged.
fn share() -> f64 {
    static SHARE: OnceLock<f64> = OnceLock::new();
    *SHARE.get_or_init(|| {
        std::env::var("VICTORY_FLASH_DROP")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|p| *p > 0.0 && *p < 100.0)
            .unwrap_or(60.0)
            / 100.0
    })
}

const DEFAULT_NAMES: &str = "tree,foliage,veg,leaf,leaves,speedtree,grass,plant,bush,branch,frond,palm";

/// The parts of program names that mark vegetation, lower case.
fn names() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| parse_names(&std::env::var("VICTORY_FLASH_NAMES").unwrap_or_else(|_| DEFAULT_NAMES.into())))
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(',').map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).collect()
}

fn is_vegetation(label: &str, names: &[String]) -> bool {
    let label = label.to_lowercase();
    names.iter().any(|n| label.contains(n.as_str()))
}

/// The most records read back of one execution.
const RECORDS: u32 = 64;
/// The read-back chunks a list takes, at least.
const CHUNK: u64 = 256 << 10;

/// What a pipeline is called in the log, and whether it is vegetation, by
/// its host pipeline's address.
static LABELS: Mutex<Option<HashMap<usize, (Arc<str>, bool)>>> = Mutex::new(None);

fn label_of(pipeline: usize) -> Option<(Arc<str>, bool)> {
    LABELS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&pipeline).cloned()
}

/// Names `p` (once): its stages' program names and hashes.
fn label(pipeline: usize, p: &HostPipeline) {
    let mut labels = LABELS.lock().unwrap_or_else(|e| e.into_inner());
    let labels = labels.get_or_insert_with(HashMap::new);
    if labels.contains_key(&pipeline) {
        return;
    }
    let text: Vec<String> =
        p.stages.iter().map(|s| format!("{} {} {}", s.shader.stage, s.shader.program_name(), s.shader.hash)).collect();
    let text = text.join(" + ");
    let veg = is_vegetation(&text, names());
    if veg {
        static TOLD: AtomicU64 = AtomicU64::new(0);
        if TOLD.fetch_add(1, Relaxed) < 64 {
            tracing::info!("flash watch: vegetation pipeline {text}");
        }
    }
    labels.insert(pipeline, (text.into(), veg));
}

/// Where an execution's clamped records are read from once its list ran.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// In the list's batch buffer `which`, at `at`: copied whole at the
    /// list's close.
    Batch { which: usize, at: u64 },
    /// Copied right after the execution: read-back chunk, offset, records.
    Copied { chunk: usize, at: u64, records: u32 },
    /// No read-back memory.
    Unread,
}

/// What the host copy the arguments were read from is (bits).
mod copy_bits {
    pub(super) const IN_PLACE: u8 = 1;
    pub(super) const GPU_ONLY: u8 = 2;
    pub(super) const UNWATCHED: u8 = 4;
    pub(super) const CARD: u8 = 8;
    pub(super) const SHADER_WRITTEN: u8 = 16;
    pub(super) const PENDING: u8 = 32;
}

fn copy_text(bits: u8) -> String {
    use copy_bits::*;
    let mut parts = Vec::new();
    for (bit, name) in [
        (IN_PLACE, "in place"),
        (GPU_ONLY, "GPU's only"),
        (UNWATCHED, "not watched"),
        (CARD, "card memory"),
        (SHADER_WRITTEN, "shaders write it"),
        (PENDING, "shader writes in flight"),
    ] {
        if bits & bit != 0 {
            parts.push(name);
        }
    }
    if parts.is_empty() { "plain".into() } else { parts.join(", ") }
}

struct Exec {
    pipeline: usize,
    kind: u32,
    stride: u32,
    arguments: u64,
    copy: u64,
    bits: u8,
    place: Place,
}

#[derive(Default)]
struct Inner {
    /// The frame its first execution was recorded in.
    frame: Option<u64>,
    /// The frame it was submitted in.
    submitted: Option<u64>,
    execs: Vec<Exec>,
    /// The batch buffers its executions read, and the bytes used of each.
    batch_buffers: Vec<(ID3D12Resource, u64)>,
    /// Where each was copied at the close: chunk, offset.
    batch_copies: Vec<Option<(usize, u64)>>,
    /// Read-back memory: buffer, bytes used, bytes.
    chunks: Vec<(ReadBack, u64, u64)>,
}

impl Inner {
    /// `bytes` of read-back memory: chunk and offset.
    fn space(&mut self, bytes: u64) -> Option<(usize, u64)> {
        let bytes = bytes.next_multiple_of(16);
        if let Some((i, c)) = self.chunks.iter_mut().enumerate().last()
            && c.1 + bytes <= c.2
        {
            let at = c.1;
            c.1 += bytes;
            return Some((i, at));
        }
        let size = bytes.max(CHUNK);
        let buffer = host()?.read_back_pooled(size)?;
        self.chunks.push((buffer, bytes, size));
        Some((self.chunks.len() - 1, 0))
    }
}

/// A host list's executions and their read-back memory.
#[derive(Default)]
pub(crate) struct Noted(Mutex<Inner>);

impl Drop for Noted {
    fn drop(&mut self) {
        let inner = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        finish(inner, None, 0);
    }
}

/// An indirect execution was recorded into `list` (after its
/// `ExecuteIndirect`): `p` with `(kind, stride, max)` and the title's
/// arguments at `arguments`, read from the host copy `args`; the host read
/// them at `at` of `scratch`, in a batch's place if `batched`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn executed(
    list: &HostList,
    p: &HostPipeline,
    (kind, stride, max): (u32, u32, u32),
    arguments: u64,
    args: &Shadow,
    (scratch, at): (&ID3D12Resource, u64),
    batched: bool,
) {
    let pipeline = p.pso.as_raw() as usize;
    label(pipeline, p);
    let len = u64::from(stride) * u64::from(max.max(1));
    let bits = {
        use copy_bits::*;
        let mut bits = 0;
        for (on, bit) in [
            (args.in_place(), IN_PLACE),
            (args.gpu_only(), GPU_ONLY),
            (args.unwatched(), UNWATCHED),
            (args.on_card(), CARD),
            (args.shader_written(), SHADER_WRITTEN),
            (args.writes_pending_in(arguments as usize, (arguments + len) as usize), PENDING),
        ] {
            if on {
                bits |= bit;
            }
        }
        bits
    };
    let exec = Exec { pipeline, kind, stride, arguments, copy: args.id(), bits, place: Place::Unread };
    note(list, exec, max, (scratch, at), batched);
}

/// [`executed`] once the pipeline and the copy are told by `exec` (its
/// place to be found here).
fn note(list: &HostList, mut exec: Exec, max: u32, (scratch, at): (&ID3D12Resource, u64), batched: bool) {
    let stride = exec.stride;
    let mut inner = list.flash.0.lock().unwrap_or_else(|e| e.into_inner());
    if inner.frame.is_none() {
        let frame = crate::frame::current();
        inner.frame = Some(frame);
        with_frame(frame, |f| f.pending += 1);
    }
    let place = if batched {
        let raw = scratch.as_raw() as usize;
        let which = match inner.batch_buffers.iter().position(|(b, _)| b.as_raw() as usize == raw) {
            Some(i) => i,
            None => {
                inner.batch_buffers.push((scratch.clone(), 0));
                inner.batch_buffers.len() - 1
            }
        };
        let end = &mut inner.batch_buffers[which].1;
        *end = (*end).max(at + u64::from(crate::indirect::batch::SLOT));
        Place::Batch { which, at }
    } else {
        let records = max.clamp(1, RECORDS);
        let bytes = u64::from(stride) * u64::from(records);
        match inner.space(bytes) {
            Some((chunk, to)) => {
                let back: &ID3D12Resource = &inner.chunks[chunk].0;
                // SAFETY: an open list; the scratch buffer is readable as
                // arguments here (a clamp left it so) and goes back to that;
                // the read-back buffer is ours, in the copy destination state.
                unsafe {
                    list.list.ResourceBarrier(&[transition(
                        scratch,
                        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.list.CopyBufferRegion(back, to, scratch, at, bytes);
                    list.list.ResourceBarrier(&[transition(
                        scratch,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                    )]);
                }
                Place::Copied { chunk, at: to, records }
            }
            None => Place::Unread,
        }
    };
    exec.place = place;
    inner.execs.push(exec);
}

/// Before `list` closes (before its batch buffers go back to the common
/// state): the batch buffers its executions read are copied out.
pub(crate) fn closing(list: &HostList) {
    let mut inner = list.flash.0.lock().unwrap_or_else(|e| e.into_inner());
    if inner.batch_buffers.is_empty() || !inner.batch_copies.is_empty() {
        return;
    }
    let wanted: Vec<u64> = inner.batch_buffers.iter().map(|b| b.1).collect();
    let copies: Vec<Option<(usize, u64)>> = wanted.iter().map(|&bytes| inner.space(bytes)).collect();
    let buffers: Vec<(&ID3D12Resource, u64, (usize, u64))> = inner
        .batch_buffers
        .iter()
        .zip(&copies)
        .filter_map(|((b, bytes), c)| c.map(|c| (b, *bytes, c)))
        .collect();
    if !buffers.is_empty() {
        let to: Vec<D3D12_RESOURCE_BARRIER> = buffers
            .iter()
            .map(|(b, ..)| transition(b, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT, D3D12_RESOURCE_STATE_COPY_SOURCE))
            .collect();
        let back: Vec<D3D12_RESOURCE_BARRIER> = buffers
            .iter()
            .map(|(b, ..)| transition(b, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT))
            .collect();
        // SAFETY: an open list; the batch buffers this recording used are
        // readable as arguments until the list's close moves them to common
        // (`HostList::batches_common`, after this); read-back buffers ours.
        unsafe {
            list.list.ResourceBarrier(&to);
            for (b, bytes, (chunk, at)) in &buffers {
                list.list.CopyBufferRegion(&*inner.chunks[*chunk].0, *at, *b, 0, *bytes);
            }
            list.list.ResourceBarrier(&back);
        }
    }
    inner.batch_copies = copies;
}

/// `lists` are being submitted.
pub(crate) fn submitted(lists: &[&HostList]) {
    let frame = crate::frame::current();
    for list in lists {
        let mut inner = list.flash.0.lock().unwrap_or_else(|e| e.into_inner());
        if inner.frame.is_some() {
            inner.submitted = Some(frame);
        }
    }
}

/// `list` has run (it is being reset): what its executions ran is read.
pub(crate) fn ran(list: &HostList) {
    let inner = std::mem::take(&mut *list.flash.0.lock().unwrap_or_else(|e| e.into_inner()));
    if inner.frame.is_none() {
        return;
    }
    finish(inner, list.budget_notes(), std::ptr::from_ref(list) as usize);
}

/// A value wait was recorded, met already or not.
pub(crate) fn waited(met: bool) {
    with_frame(crate::frame::current(), |f| {
        f.waits[0] += 1;
        f.waits[1] += u32::from(met);
    });
}

/// The work a clamped record of `kind` runs: vertex instances of a draw,
/// groups of a dispatch or a mesh dispatch.
fn work(kind: u32, words: [u32; 3]) -> u64 {
    let [a, b, c] = words.map(u64::from);
    if kind <= 1 { a * b } else { a * b * c }
}

/// The bytes of a mapped read-back chunk.
fn read_chunk(back: &ReadBack, used: u64) -> Option<Vec<u8>> {
    let mut data = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: used as usize };
    // SAFETY: a read-back buffer of ours that a finished list copied into;
    // `used` bytes of it are inside it.
    unsafe {
        back.Map(0, Some(&range), Some(&mut data)).ok()?;
        if data.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), used as usize).to_vec();
        back.Unmap(0, Some(&D3D12_RANGE::default()));
        Some(bytes)
    }
}

fn words_at(bytes: &[u8], at: usize) -> Option<[u32; 3]> {
    let w = |i: usize| Some(u32::from_le_bytes(bytes.get(at + i * 4..at + i * 4 + 4)?.try_into().ok()?));
    Some([w(0)?, w(1)?, w(2)?])
}

/// The executions of a list that ran (or of one let go of: `notes` none),
/// summed into their frame. `id`: the list, for the log.
fn finish(inner: Inner, notes: Option<[u32; 5]>, id: usize) {
    let Some(frame) = inner.frame else { return };
    let Some(submitted) = inner.submitted else {
        with_frame(frame, |f| {
            f.pending = f.pending.saturating_sub(1);
            f.lost += 1;
        });
        return;
    };
    let chunks: Vec<Option<Vec<u8>>> = inner.chunks.iter().map(|(b, used, _)| read_chunk(b, *used)).collect();
    let read = |place: Place, stride: u32| -> Option<Vec<[u32; 3]>> {
        match place {
            Place::Batch { which, at } => {
                let (chunk, base) = (*inner.batch_copies.get(which)?)?;
                Some(vec![words_at(chunks.get(chunk)?.as_ref()?, (base + at) as usize)?])
            }
            Place::Copied { chunk, at, records } => {
                let bytes = chunks.get(chunk)?.as_ref()?;
                (0..records).map(|r| words_at(bytes, (at + u64::from(r) * u64::from(stride)) as usize)).collect()
            }
            Place::Unread => None,
        }
    };
    let ran = crate::frame::current();
    let batches = {
        let jobs = u64::from(crate::indirect::batch::Shape::current().jobs * crate::indirect::batch::SLOT);
        let mut seen: Vec<(usize, u64)> = inner
            .execs
            .iter()
            .filter_map(|e| match e.place {
                Place::Batch { which, at } => Some((which, at / jobs)),
                _ => None,
            })
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len() as u32
    };
    with_frame(frame, |f| {
        f.pending = f.pending.saturating_sub(1);
        f.done += 1;
        let list = f.lists.len() as u32;
        let [_, _, _, refused, biggest] = notes.unwrap_or_default();
        f.refused += u64::from(refused);
        f.lists.push(ListInfo {
            id,
            submitted,
            ran,
            execs: inner.execs.len() as u32,
            batches,
            refused,
            biggest,
        });
        for e in &inner.execs {
            let Some(records) = read(e.place, e.stride) else {
                f.unread += 1;
                continue;
            };
            let w: u64 = records.iter().map(|r| work(e.kind, *r)).sum();
            let first = records.first().copied().unwrap_or_default();
            let total = &mut f.totals[usize::from(e.kind > 1) + usize::from(e.kind > 2)];
            *total += w;
            let pipe = f.pipes.entry(e.pipeline).or_default();
            pipe.kind = e.kind;
            pipe.execs += 1;
            pipe.empty += u32::from(w == 0);
            pipe.work += w;
            let seen = f.execs.entry((e.pipeline, e.arguments)).or_insert(Seen {
                work: 0,
                place: e.place,
                copy: e.copy,
                bits: e.bits,
                list,
                words: first,
            });
            seen.work += w;
        }
    });
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PipeAgg {
    kind: u32,
    execs: u32,
    empty: u32,
    work: u64,
}

struct Seen {
    work: u64,
    place: Place,
    copy: u64,
    bits: u8,
    list: u32,
    words: [u32; 3],
}

struct ListInfo {
    id: usize,
    submitted: u64,
    ran: u64,
    execs: u32,
    batches: u32,
    refused: u32,
    biggest: u32,
}

#[derive(Default)]
struct FrameAgg {
    /// Lists with executions in it that have not run yet, that ran, that
    /// were let go of unsubmitted.
    pending: u32,
    done: u32,
    lost: u32,
    /// Executions whose records were not read.
    unread: u32,
    /// Vertex instances of draws, groups of dispatches, groups of mesh
    /// dispatches.
    totals: [u64; 3],
    pipes: HashMap<usize, PipeAgg>,
    execs: HashMap<(usize, u64), Seen>,
    lists: Vec<ListInfo>,
    /// Value waits recorded, and of them met when recorded.
    waits: [u32; 2],
    /// Records the lists' budgets refused.
    refused: u64,
    /// Direct draws and mesh dispatches by pipeline (work as the title
    /// asked), and their number.
    direct: HashMap<usize, PipeAgg>,
    direct_draws: u64,
    looked: bool,
    /// When it was first noted (`crate::host::now_ms`, as the pop watch's times).
    ms: u64,
}

static FRAMES: Mutex<BTreeMap<u64, FrameAgg>> = Mutex::new(BTreeMap::new());

fn with_frame(frame: u64, f: impl FnOnce(&mut FrameAgg)) {
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    // A list of a frame already forgotten (long late) is not counted.
    if let Some((&first, _)) = frames.first_key_value()
        && frame < first
        && frames.get(&first).is_some_and(|f| f.looked)
    {
        return;
    }
    f(frames.entry(frame).or_insert_with(|| FrameAgg { ms: crate::host::now_ms(), ..FrameAgg::default() }));
}

/// A pipeline that ran far less work in a frame than in both neighbours.
#[derive(Debug, PartialEq)]
struct Dropped {
    pipeline: usize,
    work: [u64; 3],
    execs: [u32; 3],
    empty: [u32; 3],
}

/// The work below which a neighbour's is too little to judge by.
fn floor(kind: u32) -> u64 {
    if kind <= 1 { 4096 } else { 64 }
}

/// The pipelines of `now` flagged against `before` and `after`, the most
/// work lost first.
fn dropped(before: &HashMap<usize, PipeAgg>, now: &HashMap<usize, PipeAgg>, after: &HashMap<usize, PipeAgg>, share: f64) -> Vec<Dropped> {
    let mut out: Vec<Dropped> = now
        .iter()
        .filter_map(|(&pipeline, n)| {
            let (b, a) = (before.get(&pipeline)?, after.get(&pipeline)?);
            let least = b.work.min(a.work);
            let issued = f64::from(b.execs.min(a.execs));
            let flagged = least >= floor(n.kind) && f64::from(n.execs) >= 0.8 * issued && (n.work as f64) < share * least as f64;
            flagged.then_some(Dropped {
                pipeline,
                work: [b.work, n.work, a.work],
                execs: [b.execs, n.execs, a.execs],
                empty: [b.empty, n.empty, a.empty],
            })
        })
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.work[0].min(d.work[2]) - d.work[1]));
    out
}

/// The pipelines whose direct work (draws and mesh dispatches the title
/// issued with their counts) in `now` is below `share` of both neighbours',
/// in a frame that issued at least 80 % of the neighbours' direct calls (a
/// frame the CPU side did not split differently). Here fewer calls are the
/// point: the title's CPU side chose not to draw.
fn not_issued(before: &FrameAgg, now: &FrameAgg, after: &FrameAgg, share: f64) -> Vec<Dropped> {
    let calls = before.direct_draws.min(after.direct_draws);
    if (now.direct_draws as f64) < 0.8 * calls as f64 {
        return Vec::new();
    }
    let none = PipeAgg::default();
    let mut out: Vec<Dropped> = before
        .direct
        .iter()
        .filter_map(|(&pipeline, b)| {
            let a = after.direct.get(&pipeline)?;
            let n = now.direct.get(&pipeline).unwrap_or(&none);
            let least = b.work.min(a.work);
            let flagged = least >= floor(b.kind) && (n.work as f64) < share * least as f64;
            flagged.then_some(Dropped {
                pipeline,
                work: [b.work, n.work, a.work],
                execs: [b.execs, n.execs, a.execs],
                empty: [0; 3],
            })
        })
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.work[0].min(d.work[2]) - d.work[1]));
    out
}

/// A direct draw (`vertices` x `instances`) or mesh dispatch (`instances`
/// 0: `vertices` groups) of `p` was recorded: counted in the frame.
pub(crate) fn direct(p: &HostPipeline, vertices: u32, instances: u32) {
    let pipeline = p.pso.as_raw() as usize;
    label(pipeline, p);
    let (kind, work) = if p.mesh { (10, u64::from(vertices)) } else { (0, u64::from(vertices) * u64::from(instances)) };
    with_frame(crate::frame::current(), |f| {
        f.direct_draws += 1;
        let d = f.direct.entry(pipeline).or_default();
        d.kind = kind;
        d.execs += 1;
        d.work += work;
    });
}

/// Frames looked at, flagged, flagged with vegetation, too incomplete to
/// look at.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The title's present is over: frames whose neighbours are complete are
/// looked at.
pub(crate) fn presented() {
    if !on() {
        return;
    }
    let now = crate::frame::current();
    let mut frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
    let keys: Vec<u64> = frames.keys().copied().collect();
    for &f in &keys {
        if frames[&f].looked || f + 4 > now {
            continue;
        }
        let complete = |k: u64| frames.get(&k).is_some_and(|x| x.pending == 0);
        if f > 0 && complete(f - 1) && complete(f) && complete(f + 1) {
            look(&frames, f);
            COUNTS[0].fetch_add(1, Relaxed);
        } else if now - f > 120 {
            COUNTS[3].fetch_add(1, Relaxed);
        } else {
            continue;
        }
        if let Some(x) = frames.get_mut(&f) {
            x.looked = true;
        }
    }
    // Kept: the frame before the first not looked at, and what is recent.
    while let Some((&first, _)) = frames.first_key_value() {
        let second_looked = frames.range(first + 1..).next().is_none_or(|(_, x)| x.looked);
        if frames[&first].looked && second_looked && first + 8 < now {
            frames.remove(&first);
        } else {
            break;
        }
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    if now >= LAST.load(Relaxed) + 600 {
        LAST.store(now, Relaxed);
        tracing::info!(
            "flash watch: {} frames looked at, {} flagged ({} with vegetation), {} not complete in time",
            COUNTS[0].load(Relaxed),
            COUNTS[1].load(Relaxed),
            COUNTS[2].load(Relaxed),
            COUNTS[3].load(Relaxed)
        );
    }
}

/// What a list's executions out of one host copy did: executions, of them
/// empty, work, the least and greatest argument address.
type ListSum = (u32, u32, u64, u64, u64);

/// The executions of the pipelines in `of` summed by list and host copy of
/// the arguments, in the lists' order.
fn sums(frame: &FrameAgg, of: &[usize]) -> BTreeMap<(u32, u64, u8), ListSum> {
    let mut out: BTreeMap<(u32, u64, u8), ListSum> = BTreeMap::new();
    for (&(pipeline, at), s) in &frame.execs {
        if of.contains(&pipeline) {
            let e = out.entry((s.list, s.copy, s.bits)).or_insert((0, 0, 0, u64::MAX, 0));
            e.0 += 1;
            e.1 += u32::from(s.work == 0);
            e.2 += s.work;
            e.3 = e.3.min(at);
            e.4 = e.4.max(at);
        }
    }
    out
}

/// Logs where the flagged pipelines' executions of `f` and of both
/// neighbours lie: the lists (in the order they ran in) and the host copies
/// their arguments were read from. Empty ones all in one copy's range point
/// at the arguments, empty ones spread alike over all of them at what the
/// culling read. Then every pipeline's share, flagged or not, as what is
/// left over says what kind of thing went.
fn by_list(frames: &BTreeMap<u64, FrameAgg>, f: u64, found: &[Dropped]) {
    let of: Vec<usize> = found.iter().map(|d| d.pipeline).collect();
    for (which, k) in [("before", f - 1), ("lost", f), ("after", f + 1)] {
        let frame = &frames[&k];
        for ((list, copy, bits), (execs, empty, work, least, most)) in sums(frame, &of) {
            let l = frame.lists.get(list as usize);
            tracing::warn!(
                "flash watch:   [{which} f{k}] list {list} of {} (submitted f{}, ran by f{}): {execs} executions, {empty} empty, work {work},                  arguments {least:#x}..{most:#x}, copy {copy} ({})",
                frame.lists.len(),
                l.map_or(0, |l| l.submitted),
                l.map_or(0, |l| l.ran),
                copy_text(bits),
            );
        }
    }
    let (b, n, a) = (&frames[&(f - 1)], &frames[&f], &frames[&(f + 1)]);
    let mut all: Vec<(usize, u64, u64, u64, u32)> = n
        .pipes
        .iter()
        .map(|(&p, x)| (p, b.pipes.get(&p).map_or(0, |y| y.work), x.work, a.pipes.get(&p).map_or(0, |y| y.work), x.kind))
        .filter(|&(_, wb, _, wa, _)| wb.min(wa) >= 16)
        .collect();
    all.sort_by_key(|&(_, wb, ..)| std::cmp::Reverse(wb));
    for (p, wb, wn, wa, kind) in all.into_iter().take(60) {
        let name = label_of(p).map_or_else(|| "unnamed".into(), |l| l.0);
        tracing::warn!("flash watch:   [all] kind {kind} {wb} / {wn} / {wa} ({:.0} %) {name}", wn as f64 * 100.0 / wb.min(wa) as f64);
    }
}

/// Looks at frame `f` (it and both neighbours complete) and logs it if a
/// pipeline lost its work.
fn look(frames: &BTreeMap<u64, FrameAgg>, f: u64) {
    let (b, n, a) = (&frames[&(f - 1)], &frames[&f], &frames[&(f + 1)]);
    let found = dropped(&b.pipes, &n.pipes, &a.pipes, share());
    let missing = not_issued(b, n, a, share());
    if found.is_empty() && missing.is_empty() {
        return;
    }
    let name = |p: usize| label_of(p).unwrap_or_else(|| ("unnamed".into(), false));
    let labels: Vec<(Arc<str>, bool)> = found.iter().map(|d| name(d.pipeline)).collect();
    let missing_labels: Vec<(Arc<str>, bool)> = missing.iter().map(|d| name(d.pipeline)).collect();
    let veg = labels.iter().filter(|l| l.1).count();
    let veg_missing = missing_labels.iter().filter(|l| l.1).count();
    COUNTS[1].fetch_add(1, Relaxed);
    if veg + veg_missing > 0 {
        COUNTS[2].fetch_add(1, Relaxed);
    }
    // A frame that lost indirect work of two vegetation pipelines or more is
    // what is looked for: it is told in full, whatever else was told before
    // (the 200 told of the others are soon used up: what the title's CPU side
    // leaves out varies from frame to frame).
    static TOLD: AtomicU64 = AtomicU64::new(0);
    static TOLD_VEGETATION: AtomicU64 = AtomicU64::new(0);
    let lost = veg >= 2;
    if lost {
        if TOLD_VEGETATION.fetch_add(1, Relaxed) < 100 {
            tracing::warn!(
                "flash watch: VEGETATION LOST in frame {f} (at {:.2} s), event {}, A/B {}: {veg} vegetation pipelines of {}",
                n.ms as f64 / 1e3,
                TOLD_VEGETATION.load(Relaxed),
                crate::ab::label(crate::ab::bits()),
                found.len(),
            );
            by_list(frames, f, &found);
        }
    } else if TOLD.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    if !missing.is_empty() {
        tracing::warn!(
            "flash watch: frame {f} (at {:.2} s): the title issued far less direct work of {} pipelines than in the frames before and after \
             ({veg_missing} vegetation; direct draws and mesh dispatches {} / {} / {}): its CPU side left them out",
            n.ms as f64 / 1e3,
            missing.len(),
            b.direct_draws,
            n.direct_draws,
            a.direct_draws,
        );
        for (d, (label, veg)) in missing.iter().zip(&missing_labels).take(8) {
            tracing::warn!(
                "flash watch:   {}{label}: direct work {} / {} / {}, calls {} / {} / {}",
                if *veg { "[veg] " } else { "" },
                d.work[0],
                d.work[1],
                d.work[2],
                d.execs[0],
                d.execs[1],
                d.execs[2],
            );
        }
    }
    if found.is_empty() {
        return;
    }
    tracing::warn!(
        "flash watch: frame {f} (at {:.2} s): {} pipelines ran far less work than in the frames before and after ({veg} vegetation); \
         mesh groups {} (before {}, after {}), vertex instances {} ({}, {}), dispatch groups {} ({}, {}); \
         lists {} ({} let go of unsubmitted), executions not read {}, records refused by budgets {} ({}, {}), \
         value waits recorded {} ({} met when recorded; before {}/{}, after {}/{})",
        n.ms as f64 / 1e3,
        found.len(),
        n.totals[2],
        b.totals[2],
        a.totals[2],
        n.totals[0],
        b.totals[0],
        a.totals[0],
        n.totals[1],
        b.totals[1],
        a.totals[1],
        n.done,
        n.lost,
        n.unread,
        n.refused,
        b.refused,
        a.refused,
        n.waits[0],
        n.waits[1],
        b.waits[0],
        b.waits[1],
        a.waits[0],
        a.waits[1],
    );
    let jobs = u64::from(crate::indirect::batch::Shape::current().jobs * crate::indirect::batch::SLOT);
    for (d, (label, veg)) in found.iter().zip(&labels).take(if lost { 40 } else { 8 }) {
        tracing::warn!(
            "flash watch:   {}{label} kind {}: work {} / {} / {}, executions {} / {} / {}, empty {} / {} / {}",
            if *veg { "[veg] " } else { "" },
            n.pipes[&d.pipeline].kind,
            d.work[0],
            d.work[1],
            d.work[2],
            d.execs[0],
            d.execs[1],
            d.execs[2],
            d.empty[0],
            d.empty[1],
            d.empty[2],
        );
        // Its executions that ran far less than the same one before or after.
        let mut lost: Vec<(&(usize, u64), &Seen, u64, u64)> = n
            .execs
            .iter()
            .filter(|((p, _), _)| *p == d.pipeline)
            .filter_map(|(key, s)| {
                let (wb, wa) = (b.execs.get(key).map_or(0, |x| x.work), a.execs.get(key).map_or(0, |x| x.work));
                ((s.work as f64) < share() * wb.max(wa) as f64).then_some((key, s, wb, wa))
            })
            .collect();
        lost.sort_by_key(|(key, ..)| key.1);
        let total = lost.len();
        for ((_, at), s, wb, wa) in lost.into_iter().take(12) {
            let place = match s.place {
                Place::Batch { which, at } => format!("batch {}/{} slot {}", which, at / jobs, at % jobs / u64::from(crate::indirect::batch::SLOT)),
                Place::Copied { .. } => "clamped alone".into(),
                Place::Unread => "not read".into(),
            };
            let list = n.lists.get(s.list as usize);
            tracing::warn!(
                "flash watch:     at {at:#x}: ran {} (before {wb}, after {wa}), record {} {} {}, {place}, copy {} ({}), \
                 list {:#x} recorded f{f} submitted f{} ran by f{}, {} executions in {} batches, budget refused {} (largest cost {})",
                s.work,
                s.words[0],
                s.words[1],
                s.words[2],
                s.copy,
                copy_text(s.bits),
                list.map_or(0, |l| l.id),
                list.map_or(0, |l| l.submitted),
                list.map_or(0, |l| l.ran),
                list.map_or(0, |l| l.execs),
                list.map_or(0, |l| l.batches),
                list.map_or(0, |l| l.refused),
                list.map_or(0, |l| l.biggest),
            );
        }
        if total > 12 {
            tracing::warn!("flash watch:     ({} more executions of it ran less)", total - 12);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pipes(list: &[(usize, u32, u32, u64)]) -> HashMap<usize, PipeAgg> {
        list.iter().map(|&(p, kind, execs, work)| (p, PipeAgg { kind, execs, empty: 0, work })).collect()
    }

    #[test]
    fn a_pipeline_that_loses_its_work_for_one_frame_is_flagged() {
        let before = pipes(&[(1, 10, 40, 5000), (2, 10, 40, 5000), (3, 0, 10, 100_000), (4, 10, 40, 10)]);
        // 1 loses its groups with as many executions (a flash); 2 its
        // executions too (moved to another frame); 3 is a draw that keeps
        // most of its work; 4 is too little to judge.
        let now = pipes(&[(1, 10, 40, 300), (2, 10, 4, 300), (3, 0, 10, 70_000), (4, 10, 40, 0)]);
        let after = pipes(&[(1, 10, 40, 4800), (2, 10, 40, 5200), (3, 0, 10, 90_000), (4, 10, 40, 12)]);
        let found = dropped(&before, &now, &after, 0.6);
        assert_eq!(
            found,
            vec![Dropped { pipeline: 1, work: [5000, 300, 4800], execs: [40, 40, 40], empty: [0, 0, 0] }]
        );
        // A drop in one neighbour alone is no flash.
        let later = pipes(&[(1, 10, 40, 300)]);
        assert!(dropped(&before, &now, &later, 0.6).is_empty());
    }

    /// Executions are summed by list and the arguments' host copy, of the
    /// pipelines asked for alone.
    #[test]
    fn executions_are_summed_by_list_and_copy() {
        let seen = |list: u32, copy: u64, work: u64| Seen { work, place: Place::Unread, copy, bits: 0, list, words: [0; 3] };
        let mut frame = FrameAgg::default();
        frame.execs.insert((1, 0x100), seen(0, 7, 10));
        frame.execs.insert((1, 0x120), seen(0, 7, 0));
        frame.execs.insert((1, 0x900), seen(2, 8, 0));
        frame.execs.insert((2, 0x140), seen(0, 7, 99));
        let got: Vec<_> = sums(&frame, &[1]).into_iter().collect();
        assert_eq!(got, vec![((0, 7, 0), (2, 1, 10, 0x100, 0x120)), ((2, 8, 0), (1, 1, 0, 0x900, 0x900))]);
    }

    #[test]
    fn direct_work_the_title_left_out_for_one_frame_is_flagged() {
        let frame = |calls: u64, list: &[(usize, u32, u32, u64)]| FrameAgg { direct: pipes(list), direct_draws: calls, ..FrameAgg::default() };
        let before = frame(1000, &[(1, 10, 30, 3000), (2, 0, 5, 50_000)]);
        let after = frame(1010, &[(1, 10, 30, 2900), (2, 0, 5, 52_000)]);
        // The trees' mesh program not issued at all; the draws kept.
        let now = frame(990, &[(2, 0, 5, 49_000)]);
        let found = not_issued(&before, &now, &after, 0.6);
        assert_eq!(found, vec![Dropped { pipeline: 1, work: [3000, 0, 2900], execs: [30, 0, 30], empty: [0; 3] }]);
        // A frame the CPU side split elsewhere (far fewer calls) says nothing.
        let split = frame(400, &[(2, 0, 5, 49_000)]);
        assert!(not_issued(&before, &split, &after, 0.6).is_empty());
    }

    /// On the host (when the tests have one): records clamped in a batch and
    /// one clamped alone come back as they ran once the list has run, summed
    /// into their frame by pipeline and by execution.
    #[test]
    fn clamped_records_are_read_back_once_the_list_ran() {
        let Some(host) = host() else { return };
        let Ok(list) = host.new_list() else { return };
        let _ = host.log_messages();
        let Some((src, ptr)) = host.shared_buffer(64) else { return };
        // A dispatch of 5 x 2 x 1 groups, an empty one, a mesh dispatch of 7.
        let words: [u32; 9] = [5, 2, 1, 0, 1, 1, 7, 1, 1];
        // SAFETY: a mapped buffer of 64 bytes; nothing runs yet.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr().cast::<u8>(), ptr, 36) };
        let id = 0xf1a5_0000_0000;
        let (pipe, mesh) = (0xf1a5_0001usize, 0xf1a5_0002usize);
        let exec = |pipeline, kind, arguments| Exec { pipeline, kind, stride: 12, arguments, copy: id, bits: 0, place: Place::Unread };
        let (mut table, scratch) = crate::indirect::open_batch(&list, (id, &src), &[]).expect("a batch");
        let a = table.place(id, 0, 2).expect("room");
        let b = table.place(id, 12, 2).expect("room");
        note(&list, exec(pipe, 2, 0x1000), 1, (&scratch, a), true);
        note(&list, exec(pipe, 2, 0x100c), 1, (&scratch, b), true);
        let alone = crate::indirect::bound(&list, (&src, 24), None, (10, 12, 1)).expect("a clamp");
        note(&list, exec(mesh, 10, 0x1018), 1, (&alone, 0), false);
        submitted(&[&list]);
        closing(&list);
        list.close();
        assert_eq!(host.log_messages(), None, "the debug layer found an error");
        host.execute(&[&list]);
        ran(&list);
        list.reset();
        let frames = FRAMES.lock().unwrap_or_else(|e| e.into_inner());
        let f = frames.values().find(|f| f.pipes.contains_key(&pipe)).expect("the frame of the executions");
        assert_eq!(f.pipes[&pipe], PipeAgg { kind: 2, execs: 2, empty: 1, work: 10 });
        assert_eq!(f.pipes[&mesh], PipeAgg { kind: 10, execs: 1, empty: 0, work: 7 });
        assert_eq!((f.execs[&(pipe, 0x1000)].words, f.execs[&(pipe, 0x100c)].work), ([5, 2, 1], 0));
        assert!(matches!(f.execs[&(pipe, 0x1000)].place, Place::Batch { .. }));
        assert!(matches!(f.execs[&(mesh, 0x1018)].place, Place::Copied { .. }));
    }

    #[test]
    fn work_and_names() {
        assert_eq!(work(0, [36, 1000, 7]), 36_000);
        assert_eq!(work(1, [36, 0, 7]), 0);
        assert_eq!(work(2, [4, 2, 3]), 24);
        assert_eq!(work(10, [500, 1, 1]), 500);
        assert_eq!(work(10, [500, 0, 1]), 0);
        let names = parse_names(DEFAULT_NAMES);
        assert!(is_vegetation("mesh MS_SpeedTree_Leaves deadbeef", &names));
        assert!(is_vegetation("pixel PS_FoliageCards 1234", &names));
        assert!(!is_vegetation("mesh MS_Building 1234", &names));
        assert_eq!(parse_names(" Tree, ,GRASS "), vec!["tree".to_string(), "grass".to_string()]);
        assert_eq!(copy_text(0), "plain");
        assert_eq!(copy_text(copy_bits::CARD | copy_bits::PENDING), "card memory, shader writes in flight");
    }
}
