//! Parts of a submission sent in one call (`VICTORY_JOIN_SEND=1`; off by
//! default; needs `VICTORY_JOIN_PARTS`): between two parts, a list of ours
//! with one full wait (everything before done, and seen) stands for the end
//! of an `ExecuteCommandLists` call.
//!
//! The parts the line's thread prepares together ([`super::joins`]) went to
//! the queue in calls of their own, one after the other: each call is a
//! submission of the kernel's, and the card stands idle between two of them.
//! In the run of 2026-11-27 (`-Fast`) 21.8 of a frame's 38 submissions were
//! parts prepared with the one before. Replayed, capture-2's 50 submissions
//! in one call left the card 1.96 ms less idle between them (0.33 ms instead
//! of 2.29, docs/card-time.md); the full waits between them stayed.
//!
//! What a call's end gave and the wait gives too: the part after it starts
//! once all of the part before has run, its writes seen (the title's waits
//! for memory values that cut the parts are met by then, `super::joinable`).
//! What it did not need to give: the fence's signal is behind the last part
//! as before, so what waits for the submission (copies back, the relay) sees
//! the same; every host list ends with its resources in the state it began
//! with (common, or the state the host keeps for it), so no part relies on
//! what states decay to at a call's end.
//!
//! A joint's list is closed once and sent again; one is taken again only
//! once the fence has passed the submission it was last sent with.

use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Host;

/// Since the last frame line: parts sent behind a joint in one call.
pub(super) static STATS: [AtomicU64; 1] = [const { AtomicU64::new(0) }; 1];

struct Joint {
    _allocator: ID3D12CommandAllocator,
    list: ID3D12CommandList,
    /// The fence value of the submission it was last sent with.
    sent: u64,
}

// SAFETY: closed lists and their allocators, which nothing records into
// again; free-threaded D3D12 objects.
unsafe impl Send for Joint {}

static JOINTS: Mutex<Vec<Joint>> = Mutex::new(Vec::new());

/// The most joints kept: some submissions in the air of a few parts each.
const MOST: usize = 256;

/// `n` joints' lists for a submission signalled with `value`, each free
/// (the fence has passed what it was last sent with); new ones are made as
/// needed. `None` if they cannot be made (the parts then go in calls of
/// their own).
pub(super) fn take(host: &Host, n: usize, value: u64) -> Option<Vec<ID3D12CommandList>> {
    // SAFETY: a plain query of our fence.
    let done = unsafe { host.fence.GetCompletedValue() };
    let mut joints = JOINTS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::with_capacity(n);
    for joint in joints.iter_mut() {
        if out.len() == n {
            break;
        }
        if joint.sent <= done {
            joint.sent = value;
            out.push(joint.list.clone());
        }
    }
    while out.len() < n {
        if joints.len() >= MOST {
            // Taken ones go back: free again once this value is reached,
            // which it is if they are not sent (the parts then go in calls
            // of their own, and the signal still follows).
            return None;
        }
        let joint = make(host, value)?;
        out.push(joint.list.clone());
        joints.push(joint);
    }
    Some(out)
}

fn make(host: &Host, value: u64) -> Option<Joint> {
    // SAFETY: plain creation; the list is recorded and closed here.
    unsafe {
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
        super::name(&list, || "victory: joint of parts (a full wait)".to_owned());
        super::place::wait_for_all(host, &list);
        list.Close().ok()?;
        Some(Joint { _allocator: allocator, list: list.cast().ok()?, sent: value })
    }
}

/// For the frame line.
pub(super) fn line(frames: f64) {
    let joined = STATS[0].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames;
    if super::join_send() {
        tracing::info!("parts of submissions sent in the call of the part before, behind a full wait (VICTORY_JOIN_SEND): {joined:.1} per frame");
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    use crate::host::transition;

    /// Three parts in one call behind two joints run in order, each after
    /// the whole of the one before: the second copies what the first
    /// copied, the third what the second did. The debug layer finds nothing
    /// to say of the joints.
    #[test]
    fn parts_in_one_call_run_in_order() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let _ = host.log_messages();
        let (Some((src, src_ptr)), Some(a), Some(b), Some((back, back_ptr))) =
            (host.shared_buffer(256), host.uav_buffer(64 << 10), host.uav_buffer(64 << 10), host.shared_buffer(256))
        else {
            return;
        };
        // SAFETY: mappings of 256 bytes; nothing runs.
        unsafe {
            src_ptr.cast::<u32>().write_volatile(0x5eed);
            back_ptr.cast::<u32>().write_volatile(0);
        }
        let copy = |to: &ID3D12Resource, from: &ID3D12Resource, moves: &[&ID3D12Resource]| -> (ID3D12CommandAllocator, ID3D12CommandList) {
            // SAFETY: plain creation; an open list and live buffers.
            unsafe {
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
                let there: Vec<D3D12_RESOURCE_BARRIER> = moves
                    .iter()
                    .map(|r| {
                        let state = if std::ptr::eq(*r, to) { D3D12_RESOURCE_STATE_COPY_DEST } else { D3D12_RESOURCE_STATE_COPY_SOURCE };
                        transition(r, D3D12_RESOURCE_STATE_COMMON, state)
                    })
                    .collect();
                let back: Vec<D3D12_RESOURCE_BARRIER> = moves
                    .iter()
                    .map(|r| {
                        let state = if std::ptr::eq(*r, to) { D3D12_RESOURCE_STATE_COPY_DEST } else { D3D12_RESOURCE_STATE_COPY_SOURCE };
                        transition(r, state, D3D12_RESOURCE_STATE_COMMON)
                    })
                    .collect();
                if !there.is_empty() {
                    list.ResourceBarrier(&there);
                }
                list.CopyBufferRegion(to, 0, from, 0, 4);
                if !back.is_empty() {
                    list.ResourceBarrier(&back);
                }
                list.Close().unwrap();
                (allocator, list.cast().unwrap())
            }
        };
        let parts = [copy(&a, &src, &[&a]), copy(&b, &a, &[&a, &b]), copy(&back, &b, &[&b])];
        let lists: Vec<Option<ID3D12CommandList>> = parts.iter().map(|p| Some(p.1.clone())).collect();
        let joined = super::STATS[0].load(std::sync::atomic::Ordering::Relaxed);
        // SAFETY: closed lists; a fence of the test's own, waited for.
        unsafe {
            let done = host.fence.GetCompletedValue();
            host.send_parts_as(&lists, vec![1, 2], done, true);
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            host.queue.Signal(&fence, 1).unwrap();
            while fence.GetCompletedValue() < 1 {
                std::thread::yield_now();
            }
        }
        assert!(super::STATS[0].load(std::sync::atomic::Ordering::Relaxed) >= joined + 2, "two joints");
        // SAFETY: the lists have run; a mapping.
        assert_eq!(unsafe { back_ptr.cast::<u32>().read_volatile() }, 0x5eed);
        assert_eq!(host.log_messages(), None, "the debug layer found an error");
        drop(src);
        drop(back);
    }
}