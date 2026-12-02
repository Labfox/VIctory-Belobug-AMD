//! Diagnostics: the card's time in the ray-tracing dispatches, in an
//! ordinary run (`VICTORY_RT_STAMPS=1`). The timing run
//! (`VICTORY_GPU_TIMING`) times every command but runs each list on its own
//! and waits for it, so it is slow and not the frame the game plays; these
//! are two timestamps around each dispatch of a program that reads title
//! memory by address (`crate::memory`): the structure builder's stages and
//! the programs that walk the structures. Read when the list is reset (it
//! has run), summed, and written every five seconds per frame, with the
//! costliest programs.
//!
//! A dispatch's time is from the end of what ran before it to its own end
//! (timestamps are written when the work before them is done), as the
//! timing run's commands are: with the builder's waits between its stages
//! that is its own time; a trace that overlaps the draws before it counts
//! only its tail.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use super::{HostList, host};

/// Pairs of timestamps per list; dispatches past them are not timed.
const PAIRS: u32 = 1024;

/// Whether the stamps are asked for (`VICTORY_RT_STAMPS=1`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_RT_STAMPS"))
}

/// What a timed dispatch runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A stage of the structure builder.
    Builder,
    /// A program that reads title memory by address (walks structures).
    Traces,
}

/// A list's timestamps, made when it first times a dispatch.
struct Made {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
}

/// Per host list: its timestamps and what each pair timed.
#[derive(Default)]
pub(crate) struct Noted {
    made: OnceLock<Option<Made>>,
    marks: Mutex<Vec<(Kind, Arc<str>)>>,
}

impl Noted {
    fn made(&self) -> Option<&Made> {
        self.made
            .get_or_init(|| {
                let host = host()?;
                let mut heap: Option<ID3D12QueryHeap> = None;
                // SAFETY: plain object creation.
                unsafe {
                    host.device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC {
                                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                                Count: 2 * PAIRS,
                                NodeMask: 0,
                            },
                            &mut heap,
                        )
                        .ok()?;
                }
                let back = host.read_back_buffer(u64::from(2 * PAIRS) * 8)?;
                Some(Made { heap: heap?, back })
            })
            .as_ref()
    }
}

/// What the stamps read add up to since the last line.
#[derive(Default)]
struct Sums {
    /// Per kind: dispatches and ticks.
    kinds: [(u64, u64); 2],
    /// Per program: its kind, dispatches and ticks.
    programs: HashMap<Arc<str>, (Kind, u64, u64)>,
    /// Lists whose stamps were read; pairs not written (a list reset
    /// without having run).
    lists: u64,
    unwritten: u64,
    /// Dispatches past [`PAIRS`] in a list, not timed.
    untimed: u64,
}

struct Lines {
    sums: Sums,
    since: std::time::Instant,
    frame: u64,
    ticks_per_ms: f64,
}

static LINES: Mutex<Option<Lines>> = Mutex::new(None);

/// The names programs are summed under, by pipeline.
static NAMES: Mutex<Option<HashMap<usize, Arc<str>>>> = Mutex::new(None);

/// The name `p` is summed under: its program's name in its container, or
/// the pipeline's (made once per pipeline).
pub(crate) fn name_of(key: usize, make: impl FnOnce() -> String) -> Arc<str> {
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    names
        .get_or_insert_with(HashMap::new)
        .entry(key)
        .or_insert_with(|| make().into())
        .clone()
}

impl HostList {
    /// A timestamp ahead of a dispatch of `kind` about to be recorded (with
    /// the stamps on); the place to pass to [`HostList::rt_end`] after it.
    pub(crate) fn rt_begin(&self, kind: Kind, name: Arc<str>) -> Option<u32> {
        let made = self.rt.made()?;
        let mut marks = self.rt.marks.lock().unwrap_or_else(|e| e.into_inner());
        let at = marks.len() as u32;
        if at >= PAIRS {
            let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(l) = lines.as_mut() {
                l.sums.untimed += 1;
            }
            return None;
        }
        // SAFETY: an open list and our query heap.
        unsafe { self.list.EndQuery(&made.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * at) };
        marks.push((kind, name));
        Some(at)
    }

    /// The timestamp behind the dispatch [`HostList::rt_begin`] placed at `at`.
    pub(crate) fn rt_end(&self, at: Option<u32>) {
        let (Some(at), Some(made)) = (at, self.rt.made.get().and_then(Option::as_ref)) else {
            return;
        };
        // SAFETY: an open list and our query heap.
        unsafe { self.list.EndQuery(&made.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * at + 1) };
    }

    /// At the list's close: the stamps go to the read-back buffer.
    pub(super) fn rt_close(&self) {
        let n = self.rt.marks.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
        let Some(made) = self.rt.made.get().and_then(Option::as_ref) else {
            return;
        };
        if n == 0 {
            return;
        }
        // SAFETY: an open list, our heap and read-back buffer.
        unsafe {
            self.list
                .ResolveQueryData(&made.heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2 * n, &made.back, 0)
        };
    }

    /// At the list's reset (it has run): the stamps are read and summed.
    pub(super) fn rt_ran(&self) {
        let marks = std::mem::take(&mut *self.rt.marks.lock().unwrap_or_else(|e| e.into_inner()));
        let Some(made) = self.rt.made.get().and_then(Option::as_ref) else {
            return;
        };
        if marks.is_empty() {
            return;
        }
        let n = 2 * marks.len();
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE { Begin: 0, End: n * 8 };
        // SAFETY: a read-back buffer the list resolved into, and that has
        // run; the words are cleared so a list reset without running again
        // reads none.
        let stamps: Vec<u64> = unsafe {
            if made.back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return;
            }
            let words = std::slice::from_raw_parts_mut(data.cast::<u64>(), n);
            let read = words.to_vec();
            words.fill(0);
            made.back.Unmap(0, Some(&range));
            read
        };
        add(&marks, &stamps);
    }
}

/// Adds a list's pairs of `stamps` for `marks`, and writes the line when it
/// is time.
fn add(marks: &[(Kind, Arc<str>)], stamps: &[u64]) {
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    let l = match lines.as_mut() {
        Some(l) => l,
        None => {
            let ticks_per_ms = host()
                // SAFETY: a live queue.
                .and_then(|h| unsafe { h.queue.GetTimestampFrequency() }.ok())
                .map_or(1e5, |f| f as f64 / 1000.0);
            lines.insert(Lines {
                sums: Sums::default(),
                since: std::time::Instant::now(),
                frame: crate::frame::current(),
                ticks_per_ms,
            })
        }
    };
    sum(&mut l.sums, marks, stamps);
    if l.since.elapsed() < std::time::Duration::from_secs(5) {
        return;
    }
    let frame = crate::frame::current();
    let frames = frame.saturating_sub(l.frame).max(1) as f64;
    let sums = std::mem::take(&mut l.sums);
    let text = line(&sums, frames, l.ticks_per_ms);
    l.since = std::time::Instant::now();
    l.frame = frame;
    drop(lines);
    tracing::info!("{text}");
}

/// Adds one list's pairs.
fn sum(s: &mut Sums, marks: &[(Kind, Arc<str>)], stamps: &[u64]) {
    s.lists += 1;
    for ((kind, name), pair) in marks.iter().zip(stamps.chunks_exact(2)) {
        let (start, end) = (pair[0], pair[1]);
        if start == 0 || end < start {
            s.unwritten += 1;
            continue;
        }
        let ticks = end - start;
        let k = &mut s.kinds[usize::from(*kind == Kind::Traces)];
        k.0 += 1;
        k.1 += ticks;
        let p = s.programs.entry(name.clone()).or_insert((*kind, 0, 0));
        p.1 += 1;
        p.2 += ticks;
    }
}

/// The line for `s` over `frames` frames.
fn line(s: &Sums, frames: f64, ticks_per_ms: f64) -> String {
    let ms = |ticks: u64| ticks as f64 / ticks_per_ms / frames;
    let per = |n: u64| n as f64 / frames;
    let mut programs: Vec<(&Arc<str>, &(Kind, u64, u64))> = s.programs.iter().collect();
    programs.sort_by(|a, b| b.1.2.cmp(&a.1.2).then_with(|| a.0.cmp(b.0)));
    let top: Vec<String> = programs
        .iter()
        .take(12)
        .map(|(name, (kind, n, ticks))| {
            let k = if *kind == Kind::Builder { "builder" } else { "reads" };
            format!("{name} ({k}) {:.2} ms in {:.1}", ms(*ticks), per(*n))
        })
        .collect();
    format!(
        "ray tracing on the card per frame (VICTORY_RT_STAMPS): the structure builder {:.2} ms in {:.1} dispatches, \
         programs reading structures by address {:.2} ms in {:.1}; costliest: {}; ({:.1} lists read, {:.1} pairs not written, \
         {:.1} dispatches past {PAIRS} in a list not timed)",
        ms(s.kinds[0].1),
        per(s.kinds[0].0),
        ms(s.kinds[1].1),
        per(s.kinds[1].0),
        if top.is_empty() { "none".to_owned() } else { top.join(", ") },
        per(s.lists),
        per(s.unwritten),
        per(s.untimed),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_add_up_by_kind_and_program() {
        let builder: Arc<str> = "CS_Refit".into();
        let trace: Arc<str> = "CS_RaytraceVBuffer".into();
        let mut l = Sums::default();
        let marks = [
            (Kind::Builder, builder.clone()),
            (Kind::Traces, trace.clone()),
            (Kind::Builder, builder.clone()),
            (Kind::Traces, trace.clone()),
        ];
        // 100 ticks, 300, 50, and one never written.
        let stamps = [1000, 1100, 1200, 1500, 1500, 1550, 0, 0];
        sum(&mut l, &marks, &stamps);
        assert_eq!(l.kinds, [(2, 150), (1, 300)]);
        assert_eq!(l.unwritten, 1);
        // 100 ticks a millisecond, over one frame.
        let text = line(&l, 1.0, 100.0);
        assert!(text.contains("builder 1.50 ms in 2.0 dispatches"), "{text}");
        assert!(text.contains("by address 3.00 ms in 1.0"), "{text}");
        // The costliest first.
        let at = |s: &str| text.find(s).unwrap();
        assert!(at("CS_RaytraceVBuffer (reads) 3.00 ms") < at("CS_Refit (builder) 1.50 ms"), "{text}");
    }
}
