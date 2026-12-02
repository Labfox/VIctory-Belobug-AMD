//! Our own minidumps, with every thread's stack, beside the crash log.
//!
//! The title's crash handler writes a dump of its own, but only when it
//! crashes, and its hang watchdog (+0x2215a60) crashes on purpose only after
//! 30 s without its heartbeat, by then often with the interesting thread
//! moved on. So:
//! - an unhandled exception writes a `crash` dump ([`write`] from the
//!   unhandled-exception report, ahead of the title's own filter);
//! - [`watch_for_hangs`] writes a `hang` dump once the frames stop for
//!   `VICTORY_HANG_DUMP` seconds (20 by default, 0 off), before the title's
//!   watchdog fires, and again on a later stall (at most [`MAX_HANG_DUMPS`]).
//!
//! `VICTORY_DUMP`: `0`/`off` writes none; `full` the whole committed memory
//! (gigabytes: the title's heaps, to walk its tables afterwards); anything
//! else the default: threads, stacks, handles, the images' data sections
//! (the title's globals) and the memory the stacks point at.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_POINTERS, MINIDUMP_EXCEPTION_INFORMATION, MINIDUMP_TYPE, MiniDumpWithDataSegs,
    MiniDumpWithFullMemory, MiniDumpWithFullMemoryInfo, MiniDumpWithHandleData,
    MiniDumpWithIndirectlyReferencedMemory, MiniDumpWithProcessThreadData, MiniDumpWithThreadInfo,
    MiniDumpWithUnloadedModules, MiniDumpWriteDump,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
};

/// Hang dumps written per process at most.
pub(crate) const MAX_HANG_DUMPS: u32 = 3;

/// The folder dumps go to; none are written until it is set.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Writes our dumps into `dir` (created when the first is written).
pub fn write_dumps_to(dir: PathBuf) {
    let _ = DIR.set(dir);
    // Read the switch now, not first inside an exception filter.
    kind();
}

/// What a dump holds (`VICTORY_DUMP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Off,
    Normal,
    Full,
}

pub(crate) fn kind_from(value: Option<&str>) -> Kind {
    match value.map(str::trim) {
        Some("0" | "off") => Kind::Off,
        Some("full") => Kind::Full,
        _ => Kind::Normal,
    }
}

fn kind() -> Kind {
    static KIND: OnceLock<Kind> = OnceLock::new();
    *KIND.get_or_init(|| kind_from(std::env::var("VICTORY_DUMP").ok().as_deref()))
}

pub(crate) fn dump_type(kind: Kind) -> MINIDUMP_TYPE {
    let normal = MiniDumpWithDataSegs
        | MiniDumpWithHandleData
        | MiniDumpWithIndirectlyReferencedMemory
        | MiniDumpWithProcessThreadData
        | MiniDumpWithThreadInfo
        | MiniDumpWithUnloadedModules
        | MiniDumpWithFullMemoryInfo;
    match kind {
        Kind::Full => normal | MiniDumpWithFullMemory,
        _ => normal,
    }
}

/// `victory-<unix time>-<pid>-<reason>.dmp`.
pub(crate) fn file_name(reason: &str, unix: u64, pid: u32) -> String {
    format!("victory-{unix}-{pid}-{reason}.dmp")
}

/// Writes a dump of this process into the folder set by [`write_dumps_to`]
/// and returns its path, or `None` when dumps are off or it failed.
///
/// # Safety
/// `exception` is null, or the pointers of an exception being dispatched on
/// this thread.
pub(crate) unsafe fn write(reason: &str, exception: *const EXCEPTION_POINTERS) -> Option<PathBuf> {
    let kind = kind();
    if kind == Kind::Off {
        return None;
    }
    let dir = DIR.get()?;
    // SAFETY: forwarded from the caller.
    unsafe { write_to(dir, reason, kind, exception) }
}

/// [`write`] into `dir`, of `kind`.
///
/// # Safety
/// See [`write`].
pub(crate) unsafe fn write_to(
    dir: &std::path::Path,
    reason: &str,
    kind: Kind,
    exception: *const EXCEPTION_POINTERS,
) -> Option<PathBuf> {
    use std::os::windows::io::AsRawHandle;
    std::fs::create_dir_all(dir).ok()?;
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // SAFETY: plain queries.
    let (pid, tid) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let path = dir.join(file_name(reason, unix, pid));
    let file = std::fs::File::create(&path).ok()?;
    let info = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: tid,
        ExceptionPointers: exception.cast_mut(),
        ClientPointers: 0,
    };
    let info_ptr = if exception.is_null() { std::ptr::null() } else { &raw const info };
    // SAFETY: our own process and an open file; `info` lives across the call.
    let ok = unsafe {
        MiniDumpWriteDump(
            GetCurrentProcess(),
            pid,
            file.as_raw_handle(),
            dump_type(kind),
            info_ptr,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    drop(file);
    if ok == 0 {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(path)
}

/// When progress has stood still long enough for a hang dump.
pub(crate) struct Stall {
    after: Duration,
    last: u64,
    since: Instant,
    dumped: bool,
    dumps: u32,
}

impl Stall {
    pub(crate) fn new(after: Duration, now: Instant) -> Self {
        Self { after, last: 0, since: now, dumped: false, dumps: 0 }
    }

    /// Takes the progress counter's value at `now`; true once per stall of
    /// `after` (and never before progress began, nor after
    /// [`MAX_HANG_DUMPS`] dumps).
    pub(crate) fn tick(&mut self, progress: u64, now: Instant) -> bool {
        if progress != self.last {
            self.last = progress;
            self.since = now;
            self.dumped = false;
            return false;
        }
        if progress == 0
            || self.dumped
            || self.dumps >= MAX_HANG_DUMPS
            || now.duration_since(self.since) < self.after
        {
            return false;
        }
        self.dumped = true;
        self.dumps += 1;
        true
    }
}

/// `VICTORY_HANG_DUMP`: seconds without progress before a hang dump; 0 off.
pub(crate) fn hang_after(value: Option<&str>) -> Option<Duration> {
    let seconds = value.and_then(|v| v.trim().parse::<f64>().ok()).unwrap_or(20.0);
    (seconds > 0.0).then(|| Duration::try_from_secs_f64(seconds).ok()).flatten()
}

/// Starts a thread that writes a `hang` dump (and says so in the crash log)
/// when `progress` (the frames begun) stops moving for `VICTORY_HANG_DUMP`
/// seconds. Does nothing when dumps are off.
pub fn watch_for_hangs(progress: fn() -> u64) {
    let Some(after) = hang_after(std::env::var("VICTORY_HANG_DUMP").ok().as_deref()) else {
        return;
    };
    if kind() == Kind::Off || DIR.get().is_none() {
        return;
    }
    let spawned = std::thread::Builder::new().name("victory-hang-watch".into()).spawn(move || {
        let mut stall = Stall::new(after, Instant::now());
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let frame = progress();
            if !stall.tick(frame, Instant::now()) {
                continue;
            }
            // SAFETY: no exception: a dump of the threads as they are.
            let path = unsafe { write("hang", std::ptr::null()) };
            let text = match path {
                Some(path) => format!(
                    "VIctory: no frame begun for {:.0} s (still frame {frame}): every thread's stack in {}",
                    after.as_secs_f64(),
                    path.display()
                ),
                None => format!(
                    "VIctory: no frame begun for {:.0} s (still frame {frame}); the dump could not be written",
                    after.as_secs_f64()
                ),
            };
            tracing::warn!("{text}");
            crate::crash::log_crash(&text);
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "hang watch thread not started");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_off_full_and_default() {
        assert_eq!(kind_from(None), Kind::Normal);
        assert_eq!(kind_from(Some("0")), Kind::Off);
        assert_eq!(kind_from(Some(" off ")), Kind::Off);
        assert_eq!(kind_from(Some("full")), Kind::Full);
        assert_eq!(kind_from(Some("1")), Kind::Normal);
        assert_ne!(dump_type(Kind::Full) & MiniDumpWithFullMemory, 0);
        assert_eq!(dump_type(Kind::Normal) & MiniDumpWithFullMemory, 0);
        assert_ne!(dump_type(Kind::Normal) & MiniDumpWithDataSegs, 0);
    }

    #[test]
    fn hang_seconds_default_to_20_and_0_is_off() {
        assert_eq!(hang_after(None), Some(Duration::from_secs(20)));
        assert_eq!(hang_after(Some("5")), Some(Duration::from_secs(5)));
        assert_eq!(hang_after(Some("0")), None);
        assert_eq!(hang_after(Some("-3")), None);
        assert_eq!(hang_after(Some("junk")), Some(Duration::from_secs(20)));
        assert_eq!(hang_after(Some("1e30")), None);
    }

    #[test]
    fn a_stall_dumps_once_after_its_time_and_again_after_progress() {
        let t0 = Instant::now();
        let s = |n| t0 + Duration::from_secs(n);
        let mut stall = Stall::new(Duration::from_secs(20), t0);
        // Before the first frame: never.
        assert!(!stall.tick(0, s(30)));
        assert!(!stall.tick(5, s(31)));
        assert!(!stall.tick(5, s(50)));
        assert!(stall.tick(5, s(51)));
        assert!(!stall.tick(5, s(80)), "once per stall");
        // Frames again, then a second stall.
        assert!(!stall.tick(6, s(81)));
        assert!(!stall.tick(6, s(100)));
        assert!(stall.tick(6, s(101)));
        assert!(!stall.tick(7, s(102)));
        assert!(stall.tick(7, s(122)));
        // No more than MAX_HANG_DUMPS.
        assert!(!stall.tick(8, s(123)));
        assert!(!stall.tick(8, s(200)));
    }

    #[test]
    fn a_dump_of_this_process_is_written_with_its_threads() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = std::sync::Arc::new(std::sync::Barrier::new(2));
        let other = blocked.clone();
        let waiter = std::thread::spawn(move || other.wait());
        // SAFETY: no exception.
        let path = unsafe { write_to(dir.path(), "test", Kind::Normal, std::ptr::null()) }
            .expect("dump written");
        blocked.wait();
        waiter.join().unwrap();
        assert!(path.file_name().unwrap().to_string_lossy().ends_with("-test.dmp"));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"MDMP");
        // The stream directory names a thread list (stream type 3).
        let streams = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let at = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let types: Vec<u32> = (0..streams)
            .map(|i| u32::from_le_bytes(bytes[at + 12 * i..at + 12 * i + 4].try_into().unwrap()))
            .collect();
        assert!(types.contains(&3), "{types:?}");
    }
}
