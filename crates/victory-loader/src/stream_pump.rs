//! The title's texture level streaming retires what is done before it issues
//! more (`VICTORY_TITLE_PUMP_RETIRE=1`; off without it).
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets): at
//! the end of each frame the render thread runs the texture level pump
//! (+0x4fd22d0, from +0x11fd60). It goes through the waiting job lists in
//! order (+0x9c3d808), and before it issues one it asks of each of the
//! list's textures whether pages it covers are being written by a batch not
//! yet seen done (+0x4fd26e0: the busy marks of +0x71bfab0, set when a batch
//! is submitted, +0xe88f0, cleared only when a poll finds it done, +0xe8960
//! / +0x4f65820); the first list that touches such a page stops the issuing
//! for the frame. Only after that loop does it retire (+0x121f20: polls the
//! batch ring, retires the lists whose batch is done, which also makes their
//! raised levels visible).
//!
//! A list issued at the end of frame N is submitted microseconds before that
//! retire, so its batch is never done by then; under the console's hardware
//! decompression it is nearly done, under ours (the batch's reads on our
//! workers, a few milliseconds) it is not either. At the end of frame N + 1
//! the next list, if it touches the same pages (successive levels of a
//! texture, small textures that share a 64 KiB page), finds them still busy
//! — the batch is done but nobody has looked — and waits for frame N + 2:
//! two frames a list, at 10 to 30 frames a second here, instead of one.
//!
//! The patch: the pump's first read of the waiting lists (`mov rax,
//! [waiting]` at +0x4fd22fa, right after it takes its lock) becomes a call
//! of code of ours that runs that same retire (+0x121f20, which the pump
//! runs under the same lock further on; it takes the ring's lock only if
//! free and does nothing otherwise) and then does the read. Volatile
//! registers are dead there (a call just returned). The retire at the end of
//! the pump stays.
//!
//! The site's bytes and the retire's first bytes are compared before
//! anything is written; another build of the title is left alone and said
//! so.
//!
//! **With a callback** ([`Asked`]) the stub calls code of ours in its place,
//! which may poll the batch ring also when no list is issued (the retire
//! returns at once then, and nobody looks at the batch that holds up the
//! first waiting list), wait a bounded time for the ring's lock, count, and
//! then run the retire (victory-hle's `title_pump`). A second site, the
//! entry of the job list maker (+0x1b2bc0, once a frame on the main thread,
//! in the middle of the render thread's frame), may poll the ring too
//! (`VICTORY_TITLE_POLL_MID=1`): the ring is polled by whichever of its three
//! users gets its lock (the render thread, the model streamer, a third
//! thread), so a poll under that lock is not bound to a thread. Lists are
//! not retired nor issued there: those change what the render thread records
//! from, and only its end of frame does that. What a callback calls is
//! compared as well ([`CALLED`]).

/// Where the pieces are: the window compared around the site, the site's
/// offset in it (a 7-byte `mov rax, [rip + d]` of the waiting lists), the
/// retire and its first bytes, the waiting lists' global.
pub struct Layout {
    pub window_at: usize,
    pub window: &'static [u8],
    pub site: usize,
    pub retire_at: usize,
    pub retire_head: &'static [u8],
    pub waiting: usize,
}

/// game_scarlett_master.exe 1.0.2.1.
pub const TITLE: Layout = Layout {
    // lea rcx, [lock] ; mov r14, 1ffffffffffffff8h ; call +0x4b40 (lock) ;
    // mov rax, [waiting] ; test rax, rax ; jz.
    window_at: 0x4fd_22e4,
    window: &[
        0x48, 0x8d, 0x0d, 0x55, 0xbd, 0xc6, 0x04, 0x49, 0xbe, 0xf8, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x1f, 0xe8, 0x46, 0x28,
        0x03, 0xfb, 0x48, 0x8b, 0x05, 0x07, 0xb5, 0xc6, 0x04, 0x48, 0x85, 0xc0, 0x0f, 0x84, 0x00, 0x01, 0x00, 0x00,
    ],
    site: 0x16,
    // push r15 .. rbx ; sub rsp, 38h ; cmp qword [issued], 0 ; jz.
    retire_at: 0x12_1f20,
    retire_head: &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x38, 0x48, 0x83, 0x3d, 0xe0,
        0xb8, 0xb1, 0x09, 0x00,
    ],
    waiting: 0x9c3_d808,
};

/// What the callback calls (image offset, first bytes): the ring's scope
/// begin, its retire of finished batches, its scope end, the job entry's test
/// for busy pages, and the address of a texture's first level.
pub const CALLED: [(usize, &[u8]); 5] = [
    // push r14 .. rbx ; sub rsp, 20h ; mov ebp, [rsp+70h] ; mov edi, edx ;
    // mov rsi, rcx ; mov [rcx], r9d ; mov word [rcx+4], 0 ; test edx, edx.
    (
        0x5_4df0,
        &[
            0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x6c, 0x24, 0x70, 0x89, 0xd7, 0x48, 0x89, 0xce,
            0x44, 0x89, 0x09, 0x66, 0xc7, 0x41, 0x04, 0x00, 0x00, 0x85, 0xd2,
        ],
    ),
    // sub rsp, 28h ; mov al, [oldest] ; cmp al, ffh ; je.
    (0x65c0, &[0x48, 0x83, 0xec, 0x28, 0x8a, 0x05, 0xf4, 0x7a, 0xc3, 0x09, 0x3c, 0xff, 0x74, 0x26]),
    // sub rsp, 28h ; cmp byte [rcx+4], 1 ; jne ; cmp byte [rcx+5], 1 ; je ;
    // lea rcx, [lock].
    (
        0x504_98a0,
        &[
            0x48, 0x83, 0xec, 0x28, 0x80, 0x79, 0x04, 0x01, 0x75, 0x16, 0x80, 0x79, 0x05, 0x01, 0x74, 0x16, 0x48, 0x8d, 0x0d,
            0x89, 0xd0, 0x8a, 0x02,
        ],
    ),
    // push r15 .. rbx ; sub rsp, 28h ; mov eax, edx ; shr rdx, 3dh ; mov
    // rsi, rcx ; and al, 7.
    (
        0x4fd_26e0,
        &[
            0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd0, 0x48, 0xc1, 0xea, 0x3d, 0x48,
            0x89, 0xce, 0x24, 0x07,
        ],
    ),
    // sub rsp, 28h ; call ; mov rcx, [pool].
    (0x4fd_2940, &[0x48, 0x83, 0xec, 0x28, 0xe8, 0x37, 0x00, 0x00, 0x00, 0x48, 0x8b, 0x0d, 0x80, 0xb1, 0xe4, 0x04]),
];

/// Where the pump's issuing ends, whatever ended it (+0x4fd240a): its call of
/// the retire, and the bytes around it: `mov rax, [waiting] ; test rax, rax ;
/// setne cl ; test bl, cl ; jne (the next list) ; call retire ; mov r15,
/// [retiring]`.
pub const ISSUED_AT: usize = 0x4fd_23f5;
pub const ISSUED_WINDOW: [u8; 33] = [
    0x48, 0x8b, 0x05, 0x0c, 0xb4, 0xc6, 0x04, 0x48, 0x85, 0xc0, 0x0f, 0x95, 0xc1, 0x84, 0xcb, 0x0f, 0x85, 0x10, 0xff, 0xff, 0xff,
    0xe8, 0x11, 0xfb, 0x14, 0xfb, 0x4c, 0x8b, 0x3d, 0x12, 0xb4, 0xc6, 0x04,
];
/// The call's offset in them.
const ISSUED_SITE: usize = 21;

/// The job list maker and its first bytes: `push rsi ; push rbx ; sub rsp,
/// 38h` (6 bytes, replaced), then `cmp word [...], 0`.
pub const MAKER_AT: usize = 0x1b_2bc0;
pub const MAKER_HEAD: [u8; 14] = [0x56, 0x53, 0x48, 0x83, 0xec, 0x38, 0x66, 0x83, 0x3d, 0xe6, 0xfa, 0x71, 0x09, 0x00];
/// How many of them the jump replaces.
const MAKER_PROLOGUE: usize = 6;

/// The bytes the site has: `mov rax, [rip + d]`, `d` to `waiting`.
fn site_reads_waiting(layout: &Layout) -> bool {
    let s = &layout.window[layout.site..];
    if s.len() < 7 || s[..3] != [0x48, 0x8b, 0x05] {
        return false;
    }
    let d = i32::from_le_bytes([s[3], s[4], s[5], s[6]]);
    (layout.window_at + layout.site + 7) as i64 + i64::from(d) == layout.waiting as i64
}

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// Our code at `stub`: `sub rsp, 28h ; call retire ; add rsp, 28h ; mov rax,
/// [waiting] ; ret` (the stack as the call found it: aligned after the
/// `sub`, with the callee's shadow space).
fn stub_code(stub: usize, retire: usize, waiting: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0xe8];
    code.extend(rel(stub + 9, retire)?);
    code.extend([0x48, 0x83, 0xc4, 0x28, 0x48, 0x8b, 0x05]);
    code.extend(rel(stub + 20, waiting)?);
    code.push(0xc3);
    Some(code)
}

/// The same with a callback of ours in the retire's place: `sub rsp, 28h ;
/// mov rax, callback ; call rax ; add rsp, 28h ; mov rax, [waiting] ; ret`.
fn callback_stub(stub: usize, callback: usize, waiting: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0x48, 0x8b, 0x05]);
    code.extend(rel(stub + code.len() + 4, waiting)?);
    code.push(0xc3);
    Some(code)
}

/// The job list maker's: `push rcx ; sub rsp, 20h ; mov rax, callback ; call
/// rax ; add rsp, 20h ; pop rcx`, its prologue, `jmp` back behind it (the
/// function takes `ecx` only; at its entry the stack is 8 off 16, the push
/// aligns it).
fn maker_stub(stub: usize, function: usize, callback: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x51, 0x48, 0x83, 0xec, 0x20, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x20, 0x59]);
    code.extend(&MAKER_HEAD[..MAKER_PROLOGUE]);
    code.push(0xe9);
    code.extend(rel(stub + code.len() + 4, function + MAKER_PROLOGUE)?);
    Some(code)
}

/// Where the issuing ends: `sub rsp, 28h ; mov rax, callback ; call rax ; add
/// rsp, 28h ; jmp retire` (the pump's own call of the retire, which returns to
/// the pump; volatile registers are dead at a call without arguments).
fn issued_stub(stub: usize, callback: usize, retire: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x48, 0x83, 0xec, 0x28, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28, 0xe9]);
    code.extend(rel(stub + code.len() + 4, retire)?);
    Some(code)
}

/// What is to be run of ours: `pump` in the pump's site, `issued` where its
/// issuing ends, `maker` at the entry of the job list maker.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asked {
    pub pump: Option<extern "system" fn()>,
    pub issued: Option<extern "system" fn()>,
    pub maker: Option<extern "system" fn()>,
}

/// What became of the patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// The bytes are not the ones expected: left alone.
    Differs,
    Failed(&'static str),
}

/// Applies the patch to the image of `size` bytes at `base`.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, layout: &Layout) -> Patched {
    // SAFETY: as the caller says.
    unsafe { apply_pump(base, size, layout, None) }
}

/// Applies the job list maker's patch, the function at `at`.
///
/// # Safety
/// As [`apply`]; `callback` does not unwind.
#[cfg(windows)]
unsafe fn apply_maker(base: usize, size: usize, at: usize, callback: extern "system" fn()) -> Patched {
    use crate::constant_ring::{matches, write_code};
    // SAFETY: as the caller says.
    match unsafe { matches(base, size, at, &MAKER_HEAD) } {
        Err(why) => return Patched::Failed(why),
        Ok(false) => return Patched::Differs,
        Ok(true) => {}
    }
    let function = base + at;
    let Some(stub) = crate::console_insn::near(function) else {
        return Patched::Failed("no room for code near the title's");
    };
    let (Some(code), Some(to_stub)) = (maker_stub(stub, function, callback as usize), rel(function + 5, stub)) else {
        return Patched::Failed("out of reach");
    };
    let mut jump = vec![0xe9];
    jump.extend(to_stub);
    jump.push(0x90);
    // SAFETY: our own fresh code memory, which nothing runs yet; then the
    // function's three whole instructions (compared above).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        if let Err(why) = write_code(function, &jump) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Has the call at `window[site]` (at `at` in the image) go to `callback`
/// first; `retire` is what it calls.
///
/// # Safety
/// As [`apply`]; `callback` does not unwind.
#[cfg(windows)]
unsafe fn apply_issued(base: usize, size: usize, at: usize, window: &[u8], site: usize, retire: usize, callback: extern "system" fn()) -> Patched {
    use crate::constant_ring::{matches, write_code};
    let call = window.get(site..site + 5).filter(|c| c[0] == 0xe8);
    let calls = call.map(|c| (at + site + 5) as i64 + i64::from(i32::from_le_bytes([c[1], c[2], c[3], c[4]])));
    if calls != Some(retire as i64) {
        return Patched::Failed("the window's site is not a call of the retire");
    }
    // SAFETY: as the caller says.
    match unsafe { matches(base, size, at, window) } {
        Err(why) => return Patched::Failed(why),
        Ok(false) => return Patched::Differs,
        Ok(true) => {}
    }
    let site = base + at + site;
    let Some(stub) = crate::console_insn::near(site) else {
        return Patched::Failed("no room for code near the title's");
    };
    let (Some(code), Some(to_stub)) = (issued_stub(stub, callback as usize, base + retire), rel(site + 5, stub)) else {
        return Patched::Failed("out of reach");
    };
    let mut call = vec![0xe8];
    call.extend(to_stub);
    // SAFETY: our own fresh code memory, which nothing runs yet; then the
    // site's call (one whole instruction, compared above).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        if let Err(why) = write_code(site, &call) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// [`apply`], with `callback` in the retire's place if one is given.
///
/// # Safety
/// As [`apply`]; `callback` does not unwind.
#[cfg(windows)]
unsafe fn apply_pump(base: usize, size: usize, layout: &Layout, callback: Option<extern "system" fn()>) -> Patched {
    use crate::constant_ring::{matches, write_code};
    if !site_reads_waiting(layout) {
        return Patched::Failed("the layout's site is not a read of the waiting lists");
    }
    // SAFETY: as the caller says.
    match unsafe { (matches(base, size, layout.window_at, layout.window), matches(base, size, layout.retire_at, layout.retire_head)) } {
        (Err(why), _) | (_, Err(why)) => return Patched::Failed(why),
        (Ok(true), Ok(true)) => {}
        _ => return Patched::Differs,
    }
    let at = base + layout.window_at + layout.site;
    let Some(stub) = crate::console_insn::near(at) else {
        return Patched::Failed("no room for code near the title's");
    };
    let code = match callback {
        None => stub_code(stub, base + layout.retire_at, base + layout.waiting),
        Some(callback) => callback_stub(stub, callback as usize, base + layout.waiting),
    };
    let Some(code) = code else {
        return Patched::Failed("out of reach");
    };
    let Some(to_stub) = rel(at + 5, stub) else {
        return Patched::Failed("out of reach");
    };
    let mut call = vec![0xe8];
    call.extend(to_stub);
    call.extend([0x66, 0x90]); // a 2-byte nop: the 7 bytes of the read
    // SAFETY: our own fresh code memory, which nothing runs yet; then the
    // site's 7 bytes (one whole instruction, compared above).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        if let Err(why) = write_code(at, &call) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Whether the title's retire is to run first (`VICTORY_TITLE_PUMP_RETIRE`,
/// off without it).
pub fn retire_asked() -> bool {
    std::env::var_os("VICTORY_TITLE_PUMP_RETIRE").is_some_and(|v| v != "0")
}

/// Whether what a callback calls is there: else the first piece that is not.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped.
#[cfg(windows)]
unsafe fn called_there(base: usize, size: usize) -> Result<(), usize> {
    match CALLED.iter().find(|(at, head)| {
        // SAFETY: as the caller says.
        let same = unsafe { crate::constant_ring::matches(base, size, *at, head) };
        same != Ok(true)
    }) {
        Some((at, _)) => Err(*at),
        None => Ok(()),
    }
}

/// Applies what `asked` names and the switch asks for, saying what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet; the callbacks do not unwind.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize, asked: Asked) {
    let mut asked = asked;
    if asked.pump.is_some() || asked.maker.is_some() || asked.issued.is_some() {
        // SAFETY: as the caller says.
        if let Err(at) = unsafe { called_there(base, size) } {
            let site = format_args!("{at:#x}");
            tracing::warn!(%site, "texture streaming: no calls of ours put in the title's level pump, its bytes at title+site are not the ones expected (another build?)");
            asked = Asked::default();
        }
    }
    if let Some(maker) = asked.maker {
        let site = format_args!("{MAKER_AT:#x}");
        // SAFETY: as the caller says.
        match unsafe { apply_maker(base, size, MAKER_AT, maker) } {
            Patched::Done => tracing::info!(%site, "texture streaming: the title's job list maker at title+site polls the batch ring first (VICTORY_TITLE_POLL_MID)"),
            other => tracing::warn!(%site, ?other, "texture streaming: job list maker not patched"),
        }
    }
    if let Some(issued) = asked.issued {
        let site = format_args!("{:#x}", ISSUED_AT + ISSUED_SITE);
        // SAFETY: as the caller says.
        match unsafe { apply_issued(base, size, ISSUED_AT, &ISSUED_WINDOW, ISSUED_SITE, TITLE.retire_at, issued) } {
            Patched::Done => tracing::info!(%site, "texture streaming: the title's level pump at title+site calls code of ours where its issuing ends (VICTORY_TITLE_PUMP_WHY)"),
            other => tracing::warn!(%site, ?other, "texture streaming: the end of the level pump's issuing not patched"),
        }
    }
    if let Some(pump) = asked.pump {
        let site = format_args!("{:#x}", TITLE.window_at + TITLE.site);
        // SAFETY: as the caller says.
        match unsafe { apply_pump(base, size, &TITLE, Some(pump)) } {
            Patched::Done => {
                let retire = retire_asked();
                tracing::info!(%site, retire, "texture streaming: the title's level pump at title+site calls code of ours first (VICTORY_TITLE_PUMP_POLL, VICTORY_TITLE_PUMP_WAIT_US, VICTORY_TITLE_PUMP_WHY; then its retire: VICTORY_TITLE_PUMP_RETIRE)");
            }
            other => tracing::warn!(%site, ?other, "texture streaming: level pump not patched"),
        }
        return;
    }
    if !retire_asked() {
        return;
    }
    // SAFETY: as the caller says.
    let done = unsafe { apply(base, size, &TITLE) };
    let site = format_args!("{:#x}", TITLE.window_at + TITLE.site);
    match done {
        Patched::Done => {
            println!("texture streaming: the title's level pump retires finished batches before it issues more");
            tracing::info!(%site, "texture streaming: the title's level pump at title+site patched to retire what is done first (VICTORY_TITLE_PUMP_RETIRE)");
        }
        Patched::Differs => {
            println!("texture streaming: level pump not patched (another build of the title?)");
            tracing::warn!(%site, "texture streaming: level pump not patched, the title's bytes there are not the ones expected (another build?)");
        }
        Patched::Failed(why) => tracing::warn!(%site, why, "texture streaming: level pump not patched"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_layout_is_consistent() {
        assert!(site_reads_waiting(&TITLE));
        // The call before the site is the pump's lock (+0x4b40).
        let w = TITLE.window;
        let d = i32::from_le_bytes([w[0x12], w[0x13], w[0x14], w[0x15]]);
        assert_eq!(w[0x11], 0xe8);
        assert_eq!((TITLE.window_at + 0x16) as i64 + i64::from(d), 0x4b40);
        // The retire's first test is of the issued lists (+0x9c3d818).
        let h = TITLE.retire_head;
        let d = i32::from_le_bytes([h[19], h[20], h[21], h[22]]);
        assert_eq!((TITLE.retire_at + 24) as i64 + i64::from(d), 0x9c3_d818);
    }

    #[test]
    fn the_stub_calls_then_reads() {
        let code = stub_code(0x1000, 0x2000, 0x3000).unwrap();
        assert_eq!(code.len(), 21);
        assert_eq!(&code[..5], &[0x48, 0x83, 0xec, 0x28, 0xe8]);
        assert_eq!(0x1000 + 9 + i64::from(i32::from_le_bytes(code[5..9].try_into().unwrap())), 0x2000);
        assert_eq!(0x1000 + 20 + i64::from(i32::from_le_bytes(code[16..20].try_into().unwrap())), 0x3000);
        assert_eq!(code[20], 0xc3);
        assert!(stub_code(0, 1 << 40, 0).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_read_and_the_maker_call_ours_first() {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static PUMPED: AtomicU32 = AtomicU32::new(0);
        static MADE: AtomicU32 = AtomicU32::new(0);
        // Through a format, so that a stack out of line faults.
        extern "system" fn pump() {
            PUMPED.fetch_add(format!("{:?}", 1.5f64).len() as u32 / 3, Relaxed);
        }
        extern "system" fn maker() {
            MADE.fetch_add(format!("{:?}", 1.5f64).len() as u32 / 3, Relaxed);
        }
        // The fake image of the test below.
        static READ: [u8; 8] = [0x48, 0x8b, 0x05, 0xf9, 0x06, 0x00, 0x00, 0xc3];
        static RETIRE: [u8; 7] = [0xff, 0x05, 0xfa, 0x06, 0x00, 0x00, 0xc3];
        let layout = Layout { window_at: 0x100, window: &READ, site: 0, retire_at: 0x200, retire_head: &RETIRE, waiting: 0x800 };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(READ.as_ptr(), image.add(0x100), READ.len());
            std::ptr::copy_nonoverlapping(RETIRE.as_ptr(), image.add(0x200), RETIRE.len());
            image.add(0x800).cast::<u64>().write(0x1234);
            // The title's site lies inside a function (the stack on 16
            // there): `call 100h ; ret` at 0x220 gives the same.
            let entry: [u8; 6] = [0xe8, 0xdb, 0xfe, 0xff, 0xff, 0xc3];
            std::ptr::copy_nonoverlapping(entry.as_ptr(), image.add(0x220), entry.len());
            assert_eq!(apply_pump(image as usize, 0x10000, &layout, Some(pump)), Patched::Done);
            let read: extern "system" fn() -> u64 = std::mem::transmute(image.add(0x220));
            assert_eq!(read(), 0x1234);
            assert_eq!(PUMPED.load(Relaxed), 1);
            assert_eq!(image.add(0x900).cast::<u32>().read(), 0, "the retire is the callback's to run");

            // The maker: its head, `lea eax, [rcx+1]`, its epilogue.
            let mut body = MAKER_HEAD.to_vec();
            body.extend([0x8d, 0x41, 0x01, 0x48, 0x83, 0xc4, 0x38, 0x5b, 0x5e, 0xc3]);
            std::ptr::copy_nonoverlapping(body.as_ptr(), image.add(0x300), body.len());
            // Another build first: one byte off, nothing written.
            image.add(0x300).write(0x57);
            assert_eq!(apply_maker(image as usize, 0x10000, 0x300, maker), Patched::Differs);
            assert_eq!(image.add(0x300).read(), 0x57);
            image.add(0x300).write(0x56);
            assert_eq!(apply_maker(image as usize, 0x10000, 0x300, maker), Patched::Done);
            // The `cmp` after the prologue reads outside the fake image: a
            // jump over it.
            image.add(0x306).write(0xeb);
            image.add(0x307).write(0x06);
            let make: extern "system" fn(u32) -> u32 = std::mem::transmute(image.add(0x300));
            assert_eq!(make(41), 42, "its argument came through");
            assert_eq!(MADE.load(Relaxed), 1);
            assert_eq!(apply_maker(image as usize, 0x10000, 0x300, maker), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn what_a_callback_calls_is_told_from_another_build() {
        let mut image = vec![0u8; 0x510_0000];
        for (at, head) in CALLED {
            image[at..at + head.len()].copy_from_slice(head);
        }
        // SAFETY: the vector's own bytes.
        unsafe {
            assert_eq!(called_there(image.as_ptr() as usize, image.len()), Ok(()));
            image[CALLED[3].0 + 2] ^= 1;
            assert_eq!(called_there(image.as_ptr() as usize, image.len()), Err(CALLED[3].0));
            assert_eq!(called_there(image.as_ptr() as usize, 0x1000), Err(CALLED[0].0));
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_retires_call_comes_to_ours_first() {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static ENDED: AtomicU32 = AtomicU32::new(0);
        extern "system" fn ended() {
            ENDED.fetch_add(format!("{:?}", 1.5f64).len() as u32 / 3, Relaxed);
        }
        // The title's own site calls the title's retire.
        let w = ISSUED_WINDOW;
        let s = ISSUED_SITE;
        let to = (ISSUED_AT + s + 5) as i64 + i64::from(i32::from_le_bytes([w[s + 1], w[s + 2], w[s + 3], w[s + 4]]));
        assert_eq!((w[s], to), (0xe8, TITLE.retire_at as i64));
        // At 0x100 `sub rsp, 28h ; call 200h ; add rsp, 28h ; ret`; at 0x200
        // `inc dword [0x900] ; mov eax, 7 ; ret`.
        let site: [u8; 14] = [0x48, 0x83, 0xec, 0x28, 0xe8, 0xf7, 0, 0, 0, 0x48, 0x83, 0xc4, 0x28, 0xc3];
        let retire: [u8; 12] = [0xff, 0x05, 0xfa, 0x06, 0, 0, 0xb8, 7, 0, 0, 0, 0xc3];
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            std::ptr::copy_nonoverlapping(site.as_ptr(), image.add(0x100), site.len());
            std::ptr::copy_nonoverlapping(retire.as_ptr(), image.add(0x200), retire.len());
            let run: extern "system" fn() -> u32 = std::mem::transmute(image.add(0x100));
            assert!(matches!(apply_issued(base, 0x10000, 0x100, &site, 3, 0x200, ended), Patched::Failed(_)));
            assert!(matches!(apply_issued(base, 0x10000, 0x100, &site, 4, 0x208, ended), Patched::Failed(_)));
            let mut other = site;
            other[13] = 0x90;
            assert_eq!(apply_issued(base, 0x10000, 0x100, &other, 4, 0x200, ended), Patched::Differs);
            assert_eq!((run(), ENDED.load(Relaxed)), (7, 0));
            assert_eq!(apply_issued(base, 0x10000, 0x100, &site, 4, 0x200, ended), Patched::Done);
            assert_eq!(run(), 7, "and the retire's own answer");
            assert_eq!(run(), 7);
            assert_eq!((ENDED.load(Relaxed), image.add(0x900).cast::<u32>().read()), (2, 3));
            assert_eq!(apply_issued(base, 0x10000, 0x100, &site, 4, 0x200, ended), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_read_retires_first() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // A fake image: at 0x100 `mov rax, [0x800] ; ret`; at 0x200 the
        // retire, `inc dword [0x900] ; ret`.
        static READ: [u8; 8] = [0x48, 0x8b, 0x05, 0xf9, 0x06, 0x00, 0x00, 0xc3];
        static RETIRE: [u8; 7] = [0xff, 0x05, 0xfa, 0x06, 0x00, 0x00, 0xc3];
        let layout = Layout { window_at: 0x100, window: &READ, site: 0, retire_at: 0x200, retire_head: &RETIRE, waiting: 0x800 };
        assert!(site_reads_waiting(&layout));
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(READ.as_ptr(), image.add(0x100), READ.len());
            std::ptr::copy_nonoverlapping(RETIRE.as_ptr(), image.add(0x200), RETIRE.len());
            image.add(0x800).cast::<u64>().write(0x1234);
            let read: extern "system" fn() -> u64 = std::mem::transmute(image.add(0x100));
            assert_eq!(read(), 0x1234);
            assert_eq!(image.add(0x900).cast::<u32>().read(), 0);
            assert_eq!(apply(image as usize, 0x10000, &layout), Patched::Done);
            assert_eq!(read(), 0x1234);
            assert_eq!(read(), 0x1234);
            assert_eq!(image.add(0x900).cast::<u32>().read(), 2, "the retire ran before each read");
            // Bytes no longer the expected ones: left alone.
            assert_eq!(apply(image as usize, 0x10000, &layout), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
