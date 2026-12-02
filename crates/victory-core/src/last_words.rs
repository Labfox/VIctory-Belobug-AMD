//! Last words: what ends the process, written to the log file, the crash log
//! and stderr without allocating.
//!
//! The run of 2026-11-27 10:38 ended in the middle of a frame with nothing
//! in either log and no Windows error report, while the PC had 0.3 to 2 GB
//! left to commit for its last 75 seconds (the memory line). When the
//! commit limit is reached every allocation fails: Rust's own answer prints
//! one line to stderr and aborts with a fast fail, which runs no exception
//! handler, and the crash reports of ours format text, so they fail too.
//! Here:
//!
//! - [`out_of_memory`], called by the global allocator when the system
//!   refuses a block, gives back a committed reserve once (so the process
//!   gets a little further, and the failure is written down), and writes
//!   what was asked for and the PC's commit numbers;
//! - a vectored exception handler writes stack overflows and
//!   `STATUS_NO_MEMORY` before anything else sees them (Rust's own stack
//!   overflow handler aborts without a word to the log);
//! - a console handler writes Ctrl+C, Ctrl+Break and the console window
//!   being closed (the process then ends without any handler of ours), so a
//!   run the user stopped is told from one that died.
//!
//! A fast fail (`abort`, `0xc0000409`) and `TerminateProcess` leave no
//! trace inside the process; `scripts/play.ps1` writes the exit code to the
//! log after the run.

use std::path::Path;

/// Writes one line (a timestamp, then `args`) to the log file, the crash
/// log and stderr, without allocating as long as `args` does not.
pub fn note(args: std::fmt::Arguments<'_>) {
    #[cfg(windows)]
    imp::note(args);
    #[cfg(not(windows))]
    eprintln!("{args}");
}

/// Opens the files [`note`] writes to (`VICTORY_LOG_FILE` and `crash_log`),
/// commits the reserve [`out_of_memory`] gives back, and installs the
/// exception and console handlers. Call once, early.
pub fn init(crash_log: Option<&Path>) {
    #[cfg(windows)]
    imp::init(crash_log);
    #[cfg(not(windows))]
    let _ = crash_log;
}

/// The system refused `size` bytes: written down; `true` the first time,
/// once the reserve was given back, so the caller asks again. Never
/// allocates.
pub fn out_of_memory(size: usize) -> bool {
    #[cfg(windows)]
    return imp::out_of_memory(size);
    #[cfg(not(windows))]
    {
        let _ = size;
        false
    }
}

/// Text into a fixed buffer, cut at its end.
struct Line {
    bytes: [u8; 1024],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Line {
            bytes: [0; 1024],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl std::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let room = self.bytes.len() - self.len;
        let n = s.len().min(room);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    use super::Line;
    use std::fmt::Write as _;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
    use windows_sys::Win32::Foundation::{
        EXCEPTION_STACK_OVERFLOW, HANDLE, INVALID_HANDLE_VALUE, STATUS_NO_MEMORY,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_ALWAYS, WriteFile,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, SetConsoleCtrlHandler,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_POINTERS,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION,
        PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::SystemInformation::GetSystemTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

    /// The log file and the crash log, opened for appending (0: none).
    static FILES: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
    /// The committed reserve given back at the first failure (0: none).
    static RESERVE: AtomicUsize = AtomicUsize::new(0);
    /// Its bytes (`VICTORY_RESERVE_MB`, 64 by default; 0: none).
    static RESERVE_BYTES: AtomicUsize = AtomicUsize::new(0);
    /// Failures written down so far; after a few, only every 1,024th.
    static FAILURES: AtomicU32 = AtomicU32::new(0);
    /// Exceptions written down by the vectored handler.
    static EXCEPTIONS: AtomicU32 = AtomicU32::new(0);

    fn open_append(path: &Path) -> usize {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: a terminated path; plain flags.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_APPEND_DATA,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            0
        } else {
            h as usize
        }
    }

    pub(super) fn init(crash_log: Option<&Path>) {
        if let Some(log) = std::env::var_os("VICTORY_LOG_FILE").filter(|v| !v.is_empty()) {
            FILES[0].store(open_append(Path::new(&log)), Relaxed);
        }
        if let Some(crash) = crash_log {
            FILES[1].store(open_append(crash), Relaxed);
        }
        let mb = std::env::var("VICTORY_RESERVE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(64);
        if mb > 0 && RESERVE.load(Relaxed) == 0 {
            let bytes = mb << 20;
            // SAFETY: a fresh block of our own, committed (it counts against
            // the commit limit whether touched or not).
            let at = unsafe {
                VirtualAlloc(
                    std::ptr::null(),
                    bytes,
                    MEM_RESERVE | MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            if !at.is_null() {
                RESERVE_BYTES.store(bytes, Relaxed);
                RESERVE.store(at as usize, Relaxed);
            }
        }
        // SAFETY: handlers that only write to handles opened above.
        unsafe {
            AddVectoredExceptionHandler(1, Some(on_exception));
            SetConsoleCtrlHandler(Some(on_console), 1);
        }
    }

    fn write_all(handle: usize, bytes: &[u8]) {
        if handle == 0 || handle == INVALID_HANDLE_VALUE as usize {
            return;
        }
        let mut written = 0u32;
        // SAFETY: an open handle and our own bytes.
        unsafe {
            WriteFile(
                handle as HANDLE,
                bytes.as_ptr(),
                bytes.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
    }

    pub(super) fn note(args: std::fmt::Arguments<'_>) {
        let mut line = Line::new();
        // SAFETY: plain data, filled in next.
        let mut t = unsafe { std::mem::zeroed() };
        // SAFETY: fills a SYSTEMTIME.
        unsafe { GetSystemTime(&mut t) };
        let _ = write!(
            line,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}000Z ERROR victory_core::last_words: ",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
        );
        let _ = line.write_fmt(args);
        let _ = line.write_str("\n");
        for file in &FILES {
            write_all(file.load(Relaxed), line.as_bytes());
        }
        // SAFETY: the process's stderr, if any.
        let err = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        write_all(err as usize, line.as_bytes());
    }

    /// The PC's commit (in use, limit) and ours (private bytes), in MB.
    fn commit() -> (u64, u64, u64) {
        // SAFETY: plain data the calls fill in.
        let mut p: PERFORMANCE_INFORMATION = unsafe { std::mem::zeroed() };
        p.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
        // SAFETY: a sized structure.
        unsafe { K32GetPerformanceInfo(&mut p, p.cb) };
        let mut c = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: our own process and a sized structure.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
        let page = p.PageSize.max(1) as u64;
        (
            (p.CommitTotal as u64 * page) >> 20,
            (p.CommitLimit as u64 * page) >> 20,
            (c.PagefileUsage as u64) >> 20,
        )
    }

    pub(super) fn out_of_memory(size: usize) -> bool {
        let n = FAILURES.fetch_add(1, Relaxed);
        let reserve = RESERVE.swap(0, Relaxed);
        if reserve != 0 {
            // SAFETY: our own block, released once (swapped out above).
            unsafe { VirtualFree(reserve as *mut _, 0, MEM_RELEASE) };
        }
        if n < 16 || n.is_multiple_of(1024) {
            let (used, limit, ours) = commit();
            note(format_args!(
                "the system refused {size} bytes (failure {}, thread {}): the PC's commit {used} MB of {limit} MB, \
                 ours {ours} MB private; {}. When the commit limit is reached, allocations fail and the process \
                 ends: close other programs, or give Windows' page file room to grow",
                n + 1,
                // SAFETY: no preconditions.
                unsafe { GetCurrentThreadId() },
                if reserve != 0 {
                    "our reserve given back, asked again"
                } else {
                    "no reserve left"
                },
            ));
        }
        reserve != 0
    }

    /// `module+offset` of `at`, or its address, into `line`.
    fn locate(line: &mut Line, at: usize) {
        let mut module = std::ptr::null_mut();
        // SAFETY: looks up the module holding `at`; no reference taken.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                at as *const u16,
                &mut module,
            )
        };
        if found == 0 {
            let _ = write!(line, "{at:#x}");
            return;
        }
        let mut path = [0u16; 260];
        // SAFETY: a loaded module and the buffer's length.
        let len =
            unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) } as usize;
        let name = &path[..len.min(path.len())];
        let from = name
            .iter()
            .rposition(|&c| c == u16::from(b'\\'))
            .map_or(0, |i| i + 1);
        for &c in &name[from..] {
            let _ = line.write_char(if c < 0x80 { c as u8 as char } else { '?' });
        }
        let _ = write!(line, "+{:#x}", at - module as usize);
    }

    unsafe extern "system" fn on_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
        const CONTINUE_SEARCH: i32 = 0;
        // SAFETY: the system passes the exception being dispatched.
        let record = unsafe { &*(*info).ExceptionRecord };
        let code = record.ExceptionCode;
        if code != EXCEPTION_STACK_OVERFLOW && code != STATUS_NO_MEMORY {
            return CONTINUE_SEARCH;
        }
        if EXCEPTIONS.fetch_add(1, Relaxed) >= 8 {
            return CONTINUE_SEARCH;
        }
        let mut at = Line::new();
        locate(&mut at, record.ExceptionAddress as usize);
        let what = if code == EXCEPTION_STACK_OVERFLOW {
            "a stack overflow"
        } else {
            "STATUS_NO_MEMORY"
        };
        let place = std::str::from_utf8(at.as_bytes()).unwrap_or("?");
        // SAFETY: no preconditions.
        let thread = unsafe { GetCurrentThreadId() };
        note(format_args!(
            "{what} ({:#010x}) on thread {thread} at {place}",
            code as u32
        ));
        CONTINUE_SEARCH
    }

    unsafe extern "system" fn on_console(kind: u32) -> i32 {
        let what = match kind {
            0 => "Ctrl+C",
            1 => "Ctrl+Break",
            2 => "the console window was closed",
            5 => "the user logs off",
            6 => "Windows shuts down",
            _ => "a console event",
        };
        note(format_args!(
            "{what} (console event {kind}): the process ends now"
        ));
        // Not handled: the system's own handler ends the process.
        0
    }
}

#[cfg(test)]
mod tests {
    use super::Line;
    use std::fmt::Write as _;

    #[test]
    fn a_line_is_cut_at_its_end() {
        let mut line = Line::new();
        for _ in 0..200 {
            let _ = write!(line, "{:08}", 12345678);
        }
        assert_eq!(line.as_bytes().len(), 1024);
        assert!(line.as_bytes().iter().all(u8::is_ascii_digit));
    }

    /// A refused allocation is written to the crash log with the commit
    /// numbers; the reserve is given back once.
    #[cfg(windows)]
    #[test]
    fn a_refused_allocation_is_written_down() {
        let dir = tempfile::tempdir().unwrap();
        let crash = dir.path().join("crashes.log");
        super::init(Some(&crash));
        super::note(format_args!("a note {}", 7));
        let first = super::out_of_memory(12345);
        let second = super::out_of_memory(678);
        let text = std::fs::read_to_string(&crash).unwrap();
        assert!(
            text.contains("ERROR victory_core::last_words: a note 7\n"),
            "{text}"
        );
        assert!(
            text.contains("the system refused 12345 bytes (failure 1"),
            "{text}"
        );
        assert!(text.contains("our reserve given back"), "{text}");
        assert!(
            text.contains("the system refused 678 bytes (failure 2"),
            "{text}"
        );
        assert!(text.contains("no reserve left"), "{text}");
        assert!(first && !second);
    }
}
