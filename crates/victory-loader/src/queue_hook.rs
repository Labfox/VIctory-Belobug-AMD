//! The title's task-queue function calls code of ours first
//! (`VICTORY_TITLE_QUEUE_HOOK`, on unless `0`), so that the overlay's
//! Cheats tab has a call-in on the threads that have the game's task
//! queues.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets):
//! `+0x2e5b80(phase, closure)` hands a closure to the calling thread's task
//! queue for `phase` (the queue table at +0x1400 of the thread's TLS block,
//! a phase's own queue or the one `+0xab56e40[phase]` names), or runs it at
//! once when the thread has none or is in that phase (bit 0 of
//! +0x1410+phase). About 2,300 places call it, from the game's update and
//! its workers: a thread that calls it is one with the queues, which is
//! what the game's cheats need (`victory_hle::title_cheats`: queue 4). The
//! title's other calls into our layer (its frame wait, its input reading)
//! came from threads without them, and the Cheats tab's clicks waited for
//! good (2026-11-28).
//!
//! The patch: the function's first three instructions (`push r14 ; push
//! rsi ; push rdi ; push rbx`, five bytes) become a jump to code of ours
//! that calls the callback with the same arguments (`ecx`, `rdx`), then runs
//! those instructions and jumps back. The callback costs an atomic load
//! unless a cheat waits. Its first bytes are compared first; another build
//! is left alone and said so.

use std::sync::OnceLock;

pub use crate::title_quality::Patched;

/// The function's offset in the image.
pub const QUEUE_AT: usize = 0x2e_5b80;
/// `push r14 ; push rsi ; push rdi ; push rbx`: the bytes replaced.
pub const PROLOGUE: [u8; 5] = [0x41, 0x56, 0x56, 0x57, 0x53];
/// Its first bytes as compared: the prologue, `sub rsp, 48h ; mov rdi, rdx
/// ; mov eax, [rip+...]`.
pub const HEAD: [u8; 14] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x48, 0x48, 0x89, 0xd7, 0x8b, 0x05];

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// The stub at `stub`: `push rcx ; push rdx ; sub rsp, 28h ; mov rax,
/// callback ; call rax ; add rsp, 28h ; pop rdx ; pop rcx`, the prologue,
/// `jmp` back behind it. (At the entry the stack is 8 off 16; two pushes
/// and 28h make the call's aligned. The function takes `ecx` and `rdx`;
/// `r8`/`r9` are not its arguments.)
fn stub(stub: usize, function: usize, callback: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x51, 0x52, 0x48, 0x83, 0xec, 0x28, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x5a, 0x59]);
    code.extend(PROLOGUE);
    code.push(0xe9);
    let end = stub + code.len() + 4;
    code.extend(rel(end, function + PROLOGUE.len())?);
    Some(code)
}

/// Applies the patch to the image of `size` bytes at `base`, the function
/// at `at`: it calls `callback(phase, closure)` first.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; `callback` is an
/// `extern "system" fn(i32, usize)` that lives as long as the image and
/// does not unwind.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, at: usize, callback: usize) -> Patched {
    use crate::constant_ring::{matches, write_code};
    // SAFETY: as the caller says.
    match unsafe { matches(base, size, at, &HEAD) } {
        Err(why) => return Patched::Failed(why),
        Ok(false) => return Patched::Differs,
        Ok(true) => {}
    }
    let function = base + at;
    let Some(stub_at) = crate::console_insn::near(function) else {
        return Patched::Failed("no room for code near the title's");
    };
    let (Some(code), Some(to_stub)) = (stub(stub_at, function, callback), rel(function + 5, stub_at)) else {
        return Patched::Failed("out of reach");
    };
    let mut jump = vec![0xe9];
    jump.extend(to_stub);
    // SAFETY: our own fresh code memory, which nothing runs yet; then the
    // function's three whole instructions (compared above).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub_at as *mut u8, code.len());
        if let Err(why) = write_code(function, &jump) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Whether it is asked for (`VICTORY_TITLE_QUEUE_HOOK`, on unless `0`).
pub fn asked() -> bool {
    std::env::var_os("VICTORY_TITLE_QUEUE_HOOK").is_none_or(|v| v != "0")
}

static STATE: OnceLock<Result<(), &'static str>> = OnceLock::new();

/// `None`: not asked for; else whether the function calls our code (or why
/// not). Its first [`PROLOGUE`] bytes are then a jump.
pub fn hooked() -> Option<Result<(), &'static str>> {
    STATE.get().copied()
}

/// Reads the switch and applies the patch if asked, saying what was done.
///
/// # Safety
/// As [`apply`].
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize, callback: usize) {
    if !asked() {
        return;
    }
    // SAFETY: as the caller says.
    let done = unsafe { apply(base, size, QUEUE_AT, callback) };
    let site = format_args!("{QUEUE_AT:#x}");
    let state = match done {
        Patched::Done => {
            tracing::info!(%site, "title queue: the task-queue function at title+site calls ours first; the Cheats tab is taken on threads with the game's queues (VICTORY_TITLE_QUEUE_HOOK)");
            Ok(())
        }
        Patched::Differs => {
            tracing::warn!(%site, "title queue: not patched, the title's bytes there are not the ones expected (another build?)");
            Err("the game's task-queue code is not the one expected (another build?)")
        }
        Patched::Failed(why) => {
            tracing::warn!(%site, why, "title queue: not patched");
            Err(why)
        }
    };
    let _ = STATE.set(state);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_calls_then_goes_on() {
        let code = stub(0x1000, 0x5000, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(&code[..8], &[0x51, 0x52, 0x48, 0x83, 0xec, 0x28, 0x48, 0xb8]);
        assert_eq!(u64::from_le_bytes(code[8..16].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(&code[24..29], &PROLOGUE);
        let end = 0x1000 + code.len();
        assert_eq!(end as i64 + i64::from(i32::from_le_bytes(code[30..34].try_into().unwrap())), 0x5005);
        assert!(HEAD.starts_with(&PROLOGUE));
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_function_calls_ours_with_its_arguments() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static PHASE: AtomicUsize = AtomicUsize::new(0);
        static CLOSURE: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn ours(phase: i32, closure: usize) {
            PHASE.store(phase as usize, SeqCst);
            CLOSURE.store(closure, SeqCst);
        }
        // A fake function of the same head that returns ecx + rdx after it
        // (`HEAD` up to `mov rdi, rdx`, then `lea eax, [rcx+rdi] ; add rsp,
        // 48h ; pop rbx ; pop rdi ; pop rsi ; pop r14 ; ret`; the head's
        // last two bytes, a rip-relative load's start, are written after
        // the code where nothing runs them).
        let mut function = HEAD[..12].to_vec();
        function.extend([0x8d, 0x04, 0x39, 0x48, 0x83, 0xc4, 0x48, 0x5b, 0x5f, 0x5e, 0x41, 0x5e, 0xc3]);
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let at = 0x100;
            std::ptr::copy_nonoverlapping(function.as_ptr(), image.add(at), function.len());
            let run: extern "system" fn(i32, usize) -> u32 = std::mem::transmute(image.add(at));
            assert_eq!(run(3, 4), 7);
            // (The comparison wants the head's 14 bytes: put the last two
            // where they are compared, then the rest of the fake back.)
            let mut compared = HEAD.to_vec();
            compared.extend(&function[14..]);
            std::ptr::copy_nonoverlapping(compared.as_ptr(), image.add(at), compared.len());
            assert_eq!(apply(image as usize, 0x10000, at, ours as usize), Patched::Done);
            // The fake's own bytes from 12 on again (behind the jump).
            std::ptr::copy_nonoverlapping(function[12..].as_ptr(), image.add(at + 12), function.len() - 12);
            assert_eq!(run(5, 0x40), 0x45, "ours ran first, the function after with its arguments");
            assert_eq!(PHASE.load(SeqCst), 5);
            assert_eq!(CLOSURE.load(SeqCst), 0x40);
            assert_eq!(apply(image as usize, 0x10000, at, ours as usize), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
