//! The card's memory in use by every program, beside this process's own
//! (`VICTORY_VRAM_OTHERS`, on; `0`: not looked at).
//!
//! Windows gives the process a budget of the card's memory and changes it
//! while the title runs (`crate::vram`). Session play-20261128-105108-fast-softpages
//! began with 15,419 MB of the RX 9070 XT's 16,191 and fell to 11,810 MB at
//! frame 639, the first world frame, when our own use went from 3,479 to
//! 8,979 MB in five seconds; it then stayed between 11,538 and 11,849 MB.
//! The numbers fit a budget that is the card less a reserve (772 MB at the
//! start) less what other programs hold on the card once the system has to
//! share it: 16,191 - 11,810 = 4,381 MB, and the desktop, a chat program, a
//! browser and a local assistant held 3,699 MB of that card later the same
//! day with the title not running (the system's "GPU Adapter Memory"
//! counter). The budget's later moves of 100 to 300 MB would be theirs. Our
//! memory in the PC's shared with the card does not take from it: it went
//! from 7.3 to 14.1 GB and back to 11.6 GB in that session while the budget
//! stayed within 300 MB. This module's line says, session by session,
//! whether the fit holds: other programs' use beside the budget.
//!
//! What this cannot learn from DXGI (which counts this process alone) it
//! reads from the system's performance counters: the card's memory in use
//! by every program on our adapter, and the programs that hold the most. A
//! thread of its own samples them every five seconds and at once when the
//! budget changes ([`nudge`]), so neither the submitting thread nor the
//! sweep waits for the counters (a sample enumerates every process).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, OnceLock};

/// Whether the other programs' use of the card is looked at
/// (`VICTORY_VRAM_OTHERS`, on; `0`: not).
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_VRAM_OTHERS")
}

/// What the last sample found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sample {
    /// When it was taken (`host::now_ms`).
    pub(crate) at_ms: u64,
    /// The card's memory in use by every program on our adapter, bytes.
    pub(crate) all: u64,
    /// The programs other than this one that hold the most of it, as the
    /// system counts each (memory several programs share counts in each of
    /// them: the desktop's count holds every window's surfaces), by name.
    pub(crate) largest: Vec<(String, u64)>,
}

/// The last sample, if one was taken.
static LAST: Mutex<Option<Sample>> = Mutex::new(None);
/// Asked to sample at once ([`nudge`]), and the sampler's wake-up.
static NUDGED: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
/// The card's memory, bytes (`DXGI_ADAPTER_DESC1::DedicatedVideoMemory`).
static CARD: AtomicU64 = AtomicU64::new(0);

/// How often the sampler looks without being asked.
const EVERY_MS: u64 = 5_000;
/// How many other programs a line names.
const NAMED: usize = 4;

/// Starts the sampler for the adapter of `luid` (its high and low parts)
/// with `card` bytes of its own memory. Once; later calls do nothing.
pub(crate) fn start(luid: (i32, u32), card: u64) {
    static ONCE: OnceLock<()> = OnceLock::new();
    if !on() {
        return;
    }
    ONCE.get_or_init(|| {
        CARD.store(card, Relaxed);
        let instance = luid_instance(luid.0, luid.1);
        let spawned = std::thread::Builder::new().name("victory-vram-others".into()).spawn(move || sampler(&instance));
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "no thread to look at other programs' use of the card (VICTORY_VRAM_OTHERS)");
        }
    });
}

/// The budget changed: the sampler looks at once and says what it found.
pub(crate) fn nudge() {
    let (lock, wake) = &NUDGED;
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
    wake.notify_one();
}

/// The last sample ([`start`]), if any.
pub(crate) fn last() -> Option<Sample> {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The counters' name for our adapter's instance, as in
/// `luid_0x00000000_0x0001462E_phys_0` (compared without case).
fn luid_instance(high: i32, low: u32) -> String {
    format!("luid_0x{:08x}_0x{low:08x}_phys_0", high as u32)
}

/// The process id of a "GPU Process Memory" instance on our adapter
/// (`pid_25204_luid_..._phys_0`), or `None` for another adapter.
fn instance_pid(name: &str, instance: &str) -> Option<u32> {
    let name = name.to_ascii_lowercase();
    let rest = name.strip_prefix("pid_")?;
    let (pid, luid) = rest.split_once('_')?;
    (luid == instance).then(|| pid.parse().ok()).flatten()
}

/// Of `(pid, bytes)`, the `n` largest other than `own`, largest first.
fn largest_others(mut all: Vec<(u32, u64)>, own: u32, n: usize) -> Vec<(u32, u64)> {
    all.retain(|&(pid, bytes)| pid != own && bytes > 0);
    all.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    all.truncate(n);
    all
}

/// What the line says of the other programs: the card's memory in use by
/// all of them less ours (both as the system counts them; never below
/// zero), and what the card less that leaves as the most a budget of ours
/// could be.
fn others_of(all: u64, ours: u64, card: u64) -> (u64, u64) {
    let others = all.saturating_sub(ours);
    (others, card.saturating_sub(others))
}

/// The line for the policy's five-second line (`crate::vram::tick`) and for
/// a budget change, with `budget` and `ours` (the card's memory in use by
/// this process) as DXGI says them now.
pub(crate) fn line(sample: &Sample, budget: u64, ours: u64) -> String {
    let mb = |b: u64| b >> 20;
    let card = CARD.load(Relaxed);
    let (others, room) = others_of(sample.all, ours, card);
    let largest: Vec<String> = sample
        .largest
        .iter()
        .map(|(name, bytes)| format!("{name} {} MB", mb(*bytes)))
        .collect();
    format!(
        "the card's memory by every program (VICTORY_VRAM_OTHERS), {} ms ago: {} MB of the card's {} MB in use, {} MB of it ours, so other programs about {} MB; the card less theirs {} MB, our budget {} MB ({} MB under that); the others that hold the most, as the system counts each (memory they share counts in each): {}",
        crate::host::now_ms().saturating_sub(sample.at_ms),
        mb(sample.all),
        mb(card),
        mb(ours),
        mb(others),
        mb(room),
        mb(budget),
        mb(room.saturating_sub(budget)),
        if largest.is_empty() {
            "none named".to_owned()
        } else {
            largest.join(", ")
        },
    )
}

/// The sampler's loop: every [`EVERY_MS`], or at once when nudged, in which
/// case it says what it found.
fn sampler(instance: &str) {
    let Some(mut query) = Query::open() else {
        tracing::warn!(
            "the system's counters of the card's memory cannot be read (VICTORY_VRAM_OTHERS)"
        );
        return;
    };
    let mut names: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
    // SAFETY: no arguments.
    let own = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
    loop {
        let nudged = {
            let (lock, wake) = &NUDGED;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let (mut guard, _) = wake
                .wait_timeout_while(guard, std::time::Duration::from_millis(EVERY_MS), |n| !*n)
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        let Some((adapters, processes)) = query.sample() else {
            continue;
        };
        let all = adapters
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(instance))
            .map(|&(_, b)| b)
            .sum();
        let pids: Vec<(u32, u64)> = processes
            .iter()
            .filter_map(|(name, bytes)| instance_pid(name, instance).map(|pid| (pid, *bytes)))
            .collect();
        if names.len() > 4096 {
            names.clear();
        }
        let largest = largest_others(pids, own, NAMED)
            .into_iter()
            .map(|(pid, bytes)| {
                (
                    names
                        .entry(pid)
                        .or_insert_with(|| process_name(pid))
                        .clone(),
                    bytes,
                )
            })
            .collect();
        let sample = Sample {
            at_ms: crate::host::now_ms(),
            all,
            largest,
        };
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(sample.clone());
        if nudged
            && let Some([budget, ours, ..]) = crate::host::host().and_then(|h| h.video_memory())
        {
            tracing::info!("after the budget's change: {}", line(&sample, budget, ours));
        }
    }
}

/// The file name of process `pid`'s program, or `pid <n>` if it cannot be
/// asked (gone, or not ours to ask).
fn process_name(pid: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    // SAFETY: a plain query of another process's image name, into our own
    // buffer of the length given; the handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return format!("pid {pid}");
        }
        let mut buffer = [0u16; 520];
        let mut len = buffer.len() as u32;
        let ok =
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut len)
                != 0;
        CloseHandle(handle);
        if !ok {
            return format!("pid {pid}");
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        path.rsplit(['\\', '/']).next().unwrap_or(&path).to_owned()
    }
}

/// An open query of the two counters, owned by the sampler's thread.
struct Query {
    query: windows_sys::Win32::System::Performance::PDH_HQUERY,
    adapters: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
    processes: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
}

impl Query {
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::Performance::{
            PdhAddEnglishCounterW, PdhCloseQuery, PdhOpenQueryW,
        };
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (adapters_path, processes_path) = (
            wide("\\GPU Adapter Memory(*)\\Dedicated Usage"),
            wide("\\GPU Process Memory(*)\\Dedicated Usage"),
        );
        // SAFETY: a query of our own and counters added to it, with paths
        // that live across the calls; closed again if a counter fails.
        unsafe {
            let mut query = std::ptr::null_mut();
            if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                return None;
            }
            let (mut adapters, mut processes) = (std::ptr::null_mut(), std::ptr::null_mut());
            if PdhAddEnglishCounterW(query, adapters_path.as_ptr(), 0, &mut adapters) != 0
                || PdhAddEnglishCounterW(query, processes_path.as_ptr(), 0, &mut processes) != 0
            {
                PdhCloseQuery(query);
                return None;
            }
            Some(Self {
                query,
                adapters,
                processes,
            })
        }
    }

    /// Every instance of both counters now: (name, bytes).
    #[allow(clippy::type_complexity)]
    fn sample(&mut self) -> Option<(Vec<(String, u64)>, Vec<(String, u64)>)> {
        use windows_sys::Win32::System::Performance::PdhCollectQueryData;
        // SAFETY: our own open query.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        Some((read_array(self.adapters)?, read_array(self.processes)?))
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: our own open query, closed once.
        unsafe {
            windows_sys::Win32::System::Performance::PdhCloseQuery(self.query);
        }
    }
}

/// Every instance of a wildcard counter after a collection, as bytes.
fn read_array(
    counter: windows_sys::Win32::System::Performance::PDH_HCOUNTER,
) -> Option<Vec<(String, u64)>> {
    use windows_sys::Win32::System::Performance::{
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_LARGE, PDH_MORE_DATA, PdhGetFormattedCounterArrayW,
    };
    let (mut size, mut count) = (0u32, 0u32);
    // SAFETY: asking the size first, with no buffer.
    let first = unsafe {
        PdhGetFormattedCounterArrayW(
            counter,
            PDH_FMT_LARGE,
            &mut size,
            &mut count,
            std::ptr::null_mut(),
        )
    };
    if first != PDH_MORE_DATA || size == 0 {
        return (first == 0).then(Vec::new);
    }
    // (In u64s: the items begin the buffer and hold 8-byte values.)
    let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
    let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
    // SAFETY: a buffer of at least `size` bytes, aligned for the items;
    // the names PDH writes lie within it.
    if unsafe { PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut size, &mut count, items) }
        != 0
    {
        return None;
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        // SAFETY: `count` items were written at the buffer's start.
        let item = unsafe { &*items.add(i) };
        // (0: valid data; 1: new data.)
        if item.FmtValue.CStatus > 1 || item.szName.is_null() {
            continue;
        }
        // SAFETY: a NUL-terminated name inside the buffer.
        let name = unsafe {
            let mut len = 0;
            while *item.szName.add(len) != 0 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, len))
        };
        // SAFETY: asked for as a 64-bit value.
        let value = unsafe { item.FmtValue.Anonymous.largeValue };
        out.push((name, value.max(0) as u64));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn instances_of_our_adapter_name_their_process() {
        let ours = luid_instance(0, 0x1462e);
        assert_eq!(ours, "luid_0x00000000_0x0001462e_phys_0");
        // The system writes the hex digits in either case.
        assert_eq!(
            instance_pid("pid_25204_luid_0x00000000_0x0001462E_phys_0", &ours),
            Some(25204)
        );
        assert_eq!(
            instance_pid("pid_4760_luid_0x00000000_0x00016c67_phys_0", &ours),
            None
        );
        assert_eq!(
            instance_pid("luid_0x00000000_0x0001462e_phys_0", &ours),
            None
        );
        assert_eq!(
            instance_pid("pid_x_luid_0x00000000_0x0001462e_phys_0", &ours),
            None
        );
        // A high part with its top bit set.
        assert_eq!(luid_instance(-1, 7), "luid_0xffffffff_0x00000007_phys_0");
    }

    #[test]
    fn the_largest_others_leave_us_out() {
        let all = vec![
            (1, 100),
            (2, 4_400),
            (3, 0),
            (9, 16_000),
            (4, 950),
            (5, 830),
        ];
        assert_eq!(
            largest_others(all, 9, 3),
            vec![(2, 4_400), (4, 950), (5, 830)]
        );
    }

    #[test]
    fn what_other_programs_hold_against_the_budget() {
        // Session play-20261128-105108: the card 16,191 MB; were 13,680 MB
        // in use by all, 9,299 of it ours, the others' 4,381 MB leave the
        // budget of 11,810 it fell to.
        let (others, room) = others_of(13_680 * MB, 9_299 * MB, 16_191 * MB);
        assert_eq!((others, room), (4_381 * MB, 11_810 * MB));
        // Counts taken a moment apart: never below zero.
        assert_eq!(others_of(5 * MB, 6 * MB, 16_191 * MB), (0, 16_191 * MB));
    }
}
