//! What changed on the CPU's side of copies in the card's memory goes up on
//! a copy queue of its own (`VICTORY_UP_QUEUE=1`; off by default; A/B-able
//! with `VICTORY_AB=<s>,VICTORY_UP_QUEUE`).
//!
//! Without it the drawing queue copies the changed ranges from the PC's
//! memory to the card's side before a submission's lists: in a replay of
//! capture replay5, 269 copies and 76.6 MB, about 5 ms in which the drawing
//! queue does nothing else (PCIe-bound). With it the copy queue brings the
//! same bytes into a buffer of ours in the card's memory as soon as the
//! submission is prepared, while the drawing queue still runs earlier
//! submissions; the drawing queue waits for that copy (a fence) and then
//! copies from our buffer to the card's side, in the card's memory (about
//! 0.2 ms for those 76 MB), at the same place in its order as before. So
//! every list of the submission and of later ones finds the new bytes, and
//! no earlier one does: the card's side is still written only by the
//! drawing queue.
//!
//! With the sends of `send` (`VICTORY_SEND_OWN`, on by default) the bytes are
//! in the submission's own memory in the PC's: that comes up whole, in one
//! copy, and the sends (copies and pairs of offset and word) read it from our
//! buffer instead.
//!
//! The copy queue reads the CPU's side when the drawing queue would have,
//! or earlier, and never before the bytes were put there (it is sent after
//! that). Our buffer and lists belong to the submission's plan
//! (`CardPlan::up`) and come back with it when its submission has run
//! (`Host::card_done`), so they are not written again while in use.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether it is on now (`VICTORY_UP_QUEUE=1`, or its phase of `VICTORY_AB`).
pub(super) fn on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_UP_QUEUE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_UP_QUEUE").is_some_and(|v| v == "1"))
}

/// The most bytes one submission sends this way; more go as before.
const MOST: u64 = 512 << 20;

/// Our buffers are made in sizes of powers of two from this on.
const LEAST: u64 = 4 << 20;

/// Above this our buffers grow in steps of [`STEP`] instead of to the next
/// power of two.
const POW2_UP_TO: u64 = 32 << 20;
const STEP: u64 = 8 << 20;

/// The most bytes our buffers hold in all, of every slot, idle or in use
/// (`VICTORY_UP_QUEUE_KEEP_MB`, 256; `0`: no bound and slots taken as they
/// come, as before). A submission that would need more goes as before.
///
/// Each slot used to keep the biggest buffer it ever needed: with the
/// structure builder (packed structures go up whole; some 1 MB a
/// submission on average, tens of MB at times) sixteen slots held 2,288 MB
/// of the card's memory, the card went over its budget (108%, runs
/// play-20261127-182840 and -183100) and the frame took 100-140 ms instead
/// of 50-80 from the moment it did. Without the builder six slots held
/// 536 MB for 2 MB a frame.
fn keep() -> Option<u64> {
    static KEEP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| {
        let mb = std::env::var("VICTORY_UP_QUEUE_KEEP_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(256);
        (mb > 0).then_some(mb << 20)
    })
}

/// Our buffer's size for `total` bytes (`bounded`: with [`keep`]).
fn bounce_size(total: u64, bounded: bool) -> u64 {
    if !bounded || total <= POW2_UP_TO {
        total.next_power_of_two().max(LEAST)
    } else {
        total.next_multiple_of(STEP)
    }
}

/// Of the idle slots' buffer sizes (`None`: no buffer), the slot to take
/// for `total` bytes: the one with the smallest buffer that holds them;
/// else one without a buffer; else the one with the biggest (it is made
/// again). `None`: there is no idle slot.
fn pick(sizes: &[Option<u64>], total: u64) -> Option<usize> {
    let fits = sizes
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.filter(|&s| s >= total).map(|s| (s, i)))
        .min()
        .map(|(_, i)| i);
    fits.or_else(|| sizes.iter().position(Option::is_none)).or_else(|| {
        sizes
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.map(|s| (s, i)))
            .max()
            .map(|(_, i)| i)
    })
}

/// The idle buffers to let go (places in `idle`, biggest first) so that
/// `need` more bytes stay within `keep` with `held` alive; `None` when
/// letting all of them go is not enough.
fn room(held: u64, need: u64, keep: u64, idle: &[u64]) -> Option<Vec<usize>> {
    let mut order: Vec<usize> = (0..idle.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(idle[i]));
    let mut held = held;
    let mut out = Vec::new();
    for i in order {
        if held + need <= keep {
            break;
        }
        held -= idle[i];
        out.push(i);
    }
    (held + need <= keep).then_some(out)
}

/// One submission's: a copy list and our buffer in the card's memory.
pub(super) struct Slot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    bounce: Option<(ID3D12Resource, u64)>,
    /// When its submission came back (`crate::host::now_ms`).
    used: u64,
}

// SAFETY: free-threaded D3D12 objects, used by one submission at a time.
unsafe impl Send for Slot {}

impl Slot {
    /// Our buffer, which holds what went up.
    pub(super) fn bounce(&self) -> Option<&ID3D12Resource> {
        self.bounce.as_ref().map(|b| &b.0)
    }
}

struct Queue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    sent: u64,
    free: Vec<Slot>,
    /// The bytes of our buffers alive, of every slot.
    held: u64,
}

// SAFETY: as `Slot`.
unsafe impl Send for Queue {}

/// `None` inside: none could be made (then nothing goes this way).
static QUEUE: Mutex<Option<Option<Queue>>> = Mutex::new(None);

/// Since the last frame-rate line: submissions, bytes, copies sent this
/// way; submissions that went as before because they were too big or
/// something could not be made; of those, because our buffers would have
/// held more than [`keep`]; idle buffers let go to stay within it.
pub(super) static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Our buffers' bytes alive now (for the line).
static HELD: AtomicU64 = AtomicU64::new(0);

fn make_queue(device: &ID3D12Device) -> Option<Queue> {
    // SAFETY: plain object creation.
    let made = unsafe {
        (|| -> windows::core::Result<Queue> {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                ..Default::default()
            })?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(Queue { queue, fence, sent: 0, free: Vec::new(), held: 0 })
        })()
    };
    match made {
        Ok(q) => {
            super::name(&q.queue, || "copies in the card's memory: up queue".into());
            Some(q)
        }
        Err(e) => {
            tracing::warn!(error = %e, "no copy queue for what goes up to copies in the card's memory: it goes on the drawing queue");
            None
        }
    }
}

fn make_slot(device: &ID3D12Device) -> Option<Slot> {
    // SAFETY: plain object creation.
    unsafe {
        (|| -> windows::core::Result<Slot> {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.Close()?;
            Ok(Slot { allocator, list, bounce: None, used: 0 })
        })()
        .ok()
    }
}

/// One range: the card side, its offset, the CPU side, the bytes.
pub(super) type Range<'a> = (&'a ID3D12Resource, u64, &'a ID3D12Resource, u64);

/// Sends `ranges` (card side, offset, CPU side, bytes; the same offset on
/// both sides) up on the copy queue into our buffer and makes the drawing
/// queue wait for that; then `record` gets, for each range, our buffer and
/// the range's offset in it, to copy from there on the drawing queue.
/// `None`: nothing was sent (too many bytes, or nothing could be made); the
/// caller copies as before.
///
/// # Safety
/// Live buffers, the ranges lie in them; the CPU's sides hold the bytes to
/// send; `drawing` is the queue the lists that read the card sides go to.
pub(super) unsafe fn send(
    host: &super::Host,
    drawing: &ID3D12CommandQueue,
    ranges: &[Range<'_>],
    mut record: impl FnMut(usize, &ID3D12Resource, u64),
) -> Option<Slot> {
    let total: u64 = ranges.iter().map(|r| r.3.next_multiple_of(256)).sum();
    if total == 0 || total > MOST {
        STATS[3].fetch_add(1, Relaxed);
        return None;
    }
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(q) = guard.get_or_insert_with(|| make_queue(&host.device)).as_mut() else {
        STATS[3].fetch_add(1, Relaxed);
        return None;
    };
    let keep = keep();
    if keep.is_some_and(|keep| bounce_size(total, true) > keep) {
        STATS[3].fetch_add(1, Relaxed);
        STATS[4].fetch_add(1, Relaxed);
        return None;
    }
    let taken = match keep {
        // As before: the slot given back last.
        None => q.free.pop(),
        Some(_) => {
            let sizes: Vec<Option<u64>> = q.free.iter().map(|s| s.bounce.as_ref().map(|b| b.1)).collect();
            pick(&sizes, total).map(|i| q.free.swap_remove(i))
        }
    };
    let Some(mut slot) = taken.or_else(|| make_slot(&host.device)) else {
        STATS[3].fetch_add(1, Relaxed);
        return None;
    };
    if slot.bounce.as_ref().is_none_or(|b| b.1 < total) {
        let size = bounce_size(total, keep.is_some());
        if let Some((_, old)) = slot.bounce.take() {
            q.held -= old;
        }
        if let Some(keep) = keep {
            // (Idle slots' buffers are not in use: their submissions ran.)
            let idle: Vec<(usize, u64)> = q
                .free
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.bounce.as_ref().map(|b| (i, b.1)))
                .collect();
            let sizes: Vec<u64> = idle.iter().map(|&(_, s)| s).collect();
            let Some(go) = room(q.held, size, keep, &sizes) else {
                q.free.push(slot);
                HELD.store(q.held, Relaxed);
                STATS[3].fetch_add(1, Relaxed);
                STATS[4].fetch_add(1, Relaxed);
                return None;
            };
            for i in go {
                if let Some((_, gone)) = q.free[idle[i].0].bounce.take() {
                    q.held -= gone;
                    STATS[5].fetch_add(1, Relaxed);
                }
            }
        }
        let Some(made) = host.uav_buffer(size) else {
            q.free.push(slot);
            HELD.store(q.held, Relaxed);
            STATS[3].fetch_add(1, Relaxed);
            return None;
        };
        super::name(&made, || format!("copies in the card's memory: what goes up, {} MB", size >> 20));
        slot.bounce = Some((made, size));
        q.held += size;
        HELD.store(q.held, Relaxed);
    }
    let (bounce, _) = slot.bounce.clone()?;
    // SAFETY: the slot's last submission has run (it came back with its
    // plan); the caller's for the buffers.
    let recorded = unsafe {
        (|| -> windows::core::Result<()> {
            slot.allocator.Reset()?;
            slot.list.Reset(&slot.allocator, None)?;
            let mut at = 0u64;
            for &(_, offset, cpu, bytes) in ranges {
                slot.list.CopyBufferRegion(&bounce, at, cpu, offset, bytes);
                at += bytes.next_multiple_of(256);
            }
            slot.list.Close()?;
            q.queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&slot.list)?)]);
            q.sent += 1;
            q.queue.Signal(&q.fence, q.sent)?;
            Ok(())
        })()
    };
    if let Err(e) = recorded {
        // (Nothing waits for a copy that was not sent.)
        tracing::warn!(error = %e, "what goes up to copies in the card's memory could not go on the copy queue: as before");
        q.free.push(slot);
        STATS[3].fetch_add(1, Relaxed);
        return None;
    }
    // SAFETY: a fence of ours that the copy queue signals.
    if let Err(e) = unsafe { drawing.Wait(&q.fence, q.sent) } {
        // The drawing queue cannot be made to wait: wait here, so that
        // what follows still finds the bytes.
        tracing::warn!(error = %e, "the drawing queue could not wait for the up queue: waited on the CPU");
        // SAFETY: as above; a null event waits until the value is reached.
        let _ = unsafe { q.fence.SetEventOnCompletion(q.sent, windows::Win32::Foundation::HANDLE::default()) };
    }
    let mut at = 0u64;
    for (i, r) in ranges.iter().enumerate() {
        record(i, &bounce, at);
        at += r.3.next_multiple_of(256);
    }
    STATS[0].fetch_add(1, Relaxed);
    STATS[1].fetch_add(ranges.iter().map(|r| r.3).sum::<u64>(), Relaxed);
    STATS[2].fetch_add(ranges.len() as u64, Relaxed);
    Some(slot)
}

/// A plan's slot, back once its submission has run.
pub(super) fn give_back(mut slot: Slot) {
    slot.used = super::now_ms();
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(q)) = guard.as_mut() {
        q.free.push(slot);
    }
}

/// Lets go of idle slots' buffers nothing sent through for a while, past 32
/// MB of them (`crate::vram::trim_idle`): each is as big as the most a
/// submission of its slot ever sent.
pub(super) fn trim() {
    let mut guard = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(q)) = guard.as_mut() else { return };
    let now = super::now_ms();
    let things: Vec<(u64, u64)> =
        q.free.iter().map(|s| (s.bounce.as_ref().map_or(0, |b| b.1), now.saturating_sub(s.used))).collect();
    // (Idle slots' buffers are not in use: their submissions ran.)
    for i in crate::vram::idle_beyond(&things, 32 << 20) {
        if let Some((_, gone)) = q.free[i].bounce.take() {
            q.held -= gone;
            crate::vram::TRIMMED[0].fetch_add(gone, Relaxed);
        }
    }
    HELD.store(q.held, Relaxed);
}

/// For the frame-rate line.
pub(super) fn line(frames: f64) {
    let [subs, bytes, copies, before, kept, gone] = [0, 1, 2, 3, 4, 5].map(|i| STATS[i].swap(0, Relaxed) as f64 / frames);
    if subs + before > 0.0 {
        let bound = match keep() {
            Some(keep) => format!("at most {} MB (VICTORY_UP_QUEUE_KEEP_MB)", keep >> 20),
            None => "unbounded (VICTORY_UP_QUEUE_KEEP_MB=0)".into(),
        };
        tracing::info!(
            "copies in the card's memory brought up on a copy queue per frame (VICTORY_UP_QUEUE): {subs:.1} submissions, \
             {copies:.0} ranges, {:.1} MB; {before:.1} submissions sent up on the drawing queue (too big, or nothing to send with), \
             {kept:.2} of them to keep our buffers within their bound; our buffers {} MB, {bound}; {gone:.2} idle ones let go",
            bytes / 1048576.0,
            HELD.load(Relaxed) >> 20
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn sizes_are_powers_of_two_then_steps() {
        assert_eq!(bounce_size(1, true), LEAST);
        assert_eq!(bounce_size(5 * MB, true), 8 * MB);
        assert_eq!(bounce_size(32 * MB, true), 32 * MB);
        assert_eq!(bounce_size(33 * MB, true), 40 * MB);
        assert_eq!(bounce_size(130 * MB, true), 136 * MB);
        // Unbounded: as before.
        assert_eq!(bounce_size(130 * MB, false), 256 * MB);
    }

    #[test]
    fn the_smallest_buffer_that_holds_it_is_taken() {
        let sizes = [Some(256 * MB), Some(8 * MB), None, Some(16 * MB)];
        assert_eq!(pick(&sizes, 6 * MB), Some(1));
        assert_eq!(pick(&sizes, 10 * MB), Some(3));
        assert_eq!(pick(&sizes, 100 * MB), Some(0));
        // None holds it: a slot without a buffer, then the biggest.
        assert_eq!(pick(&sizes, 300 * MB), Some(2));
        assert_eq!(pick(&[Some(8 * MB), Some(16 * MB)], 300 * MB), Some(1));
        assert_eq!(pick(&[], MB), None);
    }

    #[test]
    fn idle_buffers_go_biggest_first_to_stay_within_the_bound() {
        // 200 alive, idle among them 64, 8 and 100; 80 more within 256.
        assert_eq!(room(200 * MB, 80 * MB, 256 * MB, &[64 * MB, 8 * MB, 100 * MB]), Some(vec![2]));
        // It fits already.
        assert_eq!(room(100 * MB, 80 * MB, 256 * MB, &[64 * MB]), Some(vec![]));
        // 200 in use: 80 more cannot fit.
        assert_eq!(room(240 * MB, 80 * MB, 256 * MB, &[8 * MB, 32 * MB]), None);
        // Both go.
        assert_eq!(room(240 * MB, 56 * MB, 256 * MB, &[8 * MB, 32 * MB]), Some(vec![1, 0]));
    }

    #[test]
    fn sixteen_slots_with_spikes_stay_within_the_bound() {
        // Every fourth submission sends 130 MB, the others 1 MB, over 16
        // idle slots: the buffers alive never pass the bound (unbounded,
        // each slot kept its biggest: 16 x 256 MB).
        let keep = 256 * MB;
        let mut slots: Vec<Option<u64>> = vec![None; 16];
        let mut held = 0u64;
        for round in 0..64 {
            let total = if round % 4 == 0 { 130 * MB } else { MB };
            let i = pick(&slots, total).unwrap();
            if slots[i].is_none_or(|s| s < total) {
                let size = bounce_size(total, true);
                if let Some(old) = slots[i].take() {
                    held -= old;
                }
                let idle: Vec<(usize, u64)> = slots
                    .iter()
                    .enumerate()
                    .filter(|&(j, _)| j != i)
                    .filter_map(|(j, s)| s.map(|s| (j, s)))
                    .collect();
                let sizes: Vec<u64> = idle.iter().map(|&(_, s)| s).collect();
                for g in room(held, size, keep, &sizes).unwrap() {
                    held -= slots[idle[g].0].take().unwrap();
                }
                slots[i] = Some(size);
                held += size;
            }
            assert!(held <= keep, "round {round}: {} MB", held / MB);
        }
    }
}
