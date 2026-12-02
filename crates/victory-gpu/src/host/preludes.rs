//! Preludes recorded with allocators and lists shared by every host list
//! (`VICTORY_PRELUDE_POOL`, on; `0`: each host list keeps an allocator and a
//! list of its own for its prelude, as before).
//!
//! The driver gives a command allocator 1 MB of command memory (in the PC's
//! memory the card reads, write-combined) when the first list is recorded
//! with it, keeps it through `Reset`, and keeps it for its next allocators
//! when the allocator goes: `tests/allocator_memory.rs` measured 1,024 KB per
//! allocator with one list, 64 KB for each further list on the same
//! allocator, recordings growing in steps of 1 MB, and nothing given back to
//! Windows when they all went. A host list made its prelude's own allocator
//! and list the first time a submission needed one: 2,106 preludes for 2,510
//! lists in play-20261128-120507, at least 2.1 GB of the PC's memory for
//! lists of a few barriers and copies each. (With the title lists' own
//! allocators that is the 4.2 GB of the PC's memory shared with the card
//! that the ledger could not name in play-20261128-034429.)
//!
//! A prelude is recorded when its list is submitted, on the submitting
//! thread, and runs in that submission alone. Here the preludes of one
//! submission are recorded one after another with one allocator, and the
//! allocator and the lists are taken again once that submission has
//! finished (`super::FINISHED`, the rule for resetting an allocator): as
//! many allocators as submissions in flight, as many lists as preludes in
//! flight.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12Device, ID3D12GraphicsCommandList,
};

/// Whether preludes come from the pool (`VICTORY_PRELUDE_POOL`; `0`: not).
/// Read once: a list's prelude is from one place for the whole run.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRELUDE_POOL").is_none_or(|v| v != "0"))
}

/// Allocators and lists of submissions, by the submission's number.
struct Pool {
    /// The allocator the submission being prepared records with.
    current: Option<(u64, ID3D12CommandAllocator)>,
    /// Allocators of earlier submissions, oldest first.
    allocators: VecDeque<(u64, ID3D12CommandAllocator)>,
    /// Closed lists of earlier submissions, oldest first.
    lists: VecDeque<(u64, ID3D12GraphicsCommandList)>,
}

// SAFETY: D3D12 objects are free-threaded; the pool's lock orders who
// takes them.
unsafe impl Send for Pool {}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    current: None,
    allocators: VecDeque::new(),
    lists: VecDeque::new(),
});

fn pool() -> std::sync::MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Allocators and lists made since the start.
static MADE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Takes the first of `queue` if its submission has finished (`finished`:
/// the newest submission of which all before it have finished too).
fn finished_front<T>(queue: &mut VecDeque<(u64, T)>, finished: u64) -> Option<T> {
    match queue.front() {
        Some((submission, _)) if *submission <= finished => queue.pop_front().map(|(_, t)| t),
        _ => None,
    }
}

/// An allocator and an open list for a prelude of submission `submission`,
/// recorded and closed by the caller and handed back with [`recorded`].
/// Every prelude of one submission is recorded with the same allocator, one
/// after another (one thread prepares a submission).
pub(super) fn take(
    device: &ID3D12Device,
    submission: u64,
    finished: u64,
) -> windows::core::Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
    let (allocator, fresh, list) = {
        let mut pool = pool();
        let (allocator, fresh) = match &pool.current {
            Some((s, allocator)) if *s == submission => (Some(allocator.clone()), false),
            _ => {
                if let Some(earlier) = pool.current.take() {
                    pool.allocators.push_back(earlier);
                }
                (finished_front(&mut pool.allocators, finished), true)
            }
        };
        (allocator, fresh, finished_front(&mut pool.lists, finished))
    };
    // SAFETY: an allocator taken again only after its submission finished
    // (or a new one); a list likewise, reset with the allocator this
    // submission records with.
    unsafe {
        let allocator = match allocator {
            Some(allocator) => {
                if fresh {
                    allocator.Reset()?;
                }
                allocator
            }
            None => {
                MADE[0].fetch_add(1, Relaxed);
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?
            }
        };
        if fresh {
            // Another submission's allocator that came in meanwhile waits
            // for its submission like the others (it is never dropped while
            // its lists may run).
            let mut pool = pool();
            if let Some(other) = pool.current.replace((submission, allocator.clone())) {
                pool.allocators.push_back(other);
            }
        }
        let list = match list {
            Some(list) => {
                list.Reset(&allocator, None)?;
                list
            }
            None => {
                MADE[1].fetch_add(1, Relaxed);
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?
            }
        };
        Ok((allocator, list))
    }
}

/// The closed prelude `list` of submission `submission`: taken again once
/// that submission has finished.
pub(super) fn recorded(submission: u64, list: ID3D12GraphicsCommandList) {
    pool().lists.push_back((submission, list));
}

/// Lets go of what finished submissions left beyond a few (under the commit
/// floor, `crate::commit`). The driver keeps their command memory for its
/// next allocators: what goes is the objects' own memory (some 80 KB a
/// list), and the pool does not stay at the most preludes ever in flight.
pub(super) fn trim(finished: u64) {
    const KEEP_ALLOCATORS: usize = 4;
    const KEEP_LISTS: usize = 64;
    let (allocators, lists) = {
        let mut pool = pool();
        let mut allocators = Vec::new();
        while pool.allocators.len() > KEEP_ALLOCATORS {
            match finished_front(&mut pool.allocators, finished) {
                Some(a) => allocators.push(a),
                None => break,
            }
        }
        let mut lists = Vec::new();
        while pool.lists.len() > KEEP_LISTS {
            match finished_front(&mut pool.lists, finished) {
                Some(l) => lists.push(l),
                None => break,
            }
        }
        (allocators, lists)
    };
    // Freed outside the lock.
    drop((allocators, lists));
}

/// For the memory line: allocators and lists made since the start, and
/// kept now (the current allocator among them).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn counts() -> [u64; 4] {
    let pool = pool();
    [
        MADE[0].load(Relaxed),
        MADE[1].load(Relaxed),
        (pool.allocators.len() + usize::from(pool.current.is_some())) as u64,
        pool.lists.len() as u64,
    ]
}

#[cfg(test)]
mod tests {
    use super::{MADE, finished_front, recorded, take};
    use std::collections::VecDeque;
    use std::sync::atomic::Ordering::Relaxed;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::core::Interface;

    /// On a card: the preludes of six submissions, three each, run one
    /// behind the other with a fence; each submission's three share one
    /// allocator, and what a finished submission left is taken again, so
    /// that two allocators and six lists serve all eighteen. (With the
    /// debug layer, `VICTORY_TEST_D3D_DEBUG`, a reset of something still
    /// running would be an error.)
    #[test]
    fn preludes_share_allocators_and_come_back_once_their_submission_finished() {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain creation.
        unsafe {
            if std::env::var_os("VICTORY_TEST_D3D_DEBUG").is_some() {
                let mut layer: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut layer).is_ok()
                    && let Some(layer) = layer
                {
                    layer.EnableDebugLayer();
                }
            }
            let _ = D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device);
        }
        let Some(device) = device else {
            eprintln!("no adapter: skipped");
            return;
        };
        // Submission numbers no other test uses (the pool is the process's).
        const BASE: u64 = 1 << 40;
        let made = [MADE[0].load(Relaxed), MADE[1].load(Relaxed)];
        // SAFETY: plain object creation; lists recorded, closed and run on
        // this test's queue; the fence is waited for before what ran is
        // counted finished.
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut finished = BASE;
            for submission in BASE + 1..=BASE + 6 {
                let mut lists = Vec::new();
                for _ in 0..3 {
                    let (_, list) = take(&device, submission, finished).unwrap();
                    list.Close().unwrap();
                    recorded(submission, list.clone());
                    lists.push(Some(list.cast::<ID3D12CommandList>().unwrap()));
                }
                queue.ExecuteCommandLists(&lists);
                queue.Signal(&fence, submission).unwrap();
                // One submission behind: the one before has finished.
                let behind = submission - 1;
                if behind > BASE {
                    fence
                        .SetEventOnCompletion(behind, windows::Win32::Foundation::HANDLE::default())
                        .unwrap();
                    finished = behind;
                }
            }
            fence
                .SetEventOnCompletion(BASE + 6, windows::Win32::Foundation::HANDLE::default())
                .unwrap();
            // The debug layer's errors, if it is on.
            if let Ok(info) = device.cast::<ID3D12InfoQueue>() {
                let mut errors = Vec::new();
                for i in 0..info.GetNumStoredMessages() {
                    let mut len = 0usize;
                    let _ = info.GetMessage(i, None, &mut len);
                    let mut bytes = vec![0u64; len.div_ceil(8)];
                    let message = bytes.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    if info.GetMessage(i, Some(message), &mut len).is_ok()
                        && matches!(
                            (*message).Severity,
                            D3D12_MESSAGE_SEVERITY_ERROR | D3D12_MESSAGE_SEVERITY_CORRUPTION
                        )
                    {
                        let text = std::ffi::CStr::from_ptr((*message).pDescription.cast());
                        errors.push(text.to_string_lossy().into_owned());
                    }
                }
                eprintln!("debug layer on: {} errors", errors.len());
                assert!(errors.is_empty(), "{errors:?}");
            }
        }
        let allocators = MADE[0].load(Relaxed) - made[0];
        let lists = MADE[1].load(Relaxed) - made[1];
        assert!(allocators <= 3, "{allocators} allocators made");
        assert!(lists <= 9, "{lists} lists made");
    }

    #[test]
    fn only_what_finished_submissions_left_is_taken_again() {
        let mut queue: VecDeque<(u64, &str)> = VecDeque::from([(3, "a"), (4, "b"), (6, "c")]);
        assert_eq!(finished_front(&mut queue, 2), None);
        assert_eq!(finished_front(&mut queue, 4), Some("a"));
        assert_eq!(finished_front(&mut queue, 4), Some("b"));
        assert_eq!(finished_front(&mut queue, 5), None);
        assert_eq!(queue.len(), 1);
    }
}
