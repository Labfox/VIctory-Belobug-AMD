//! The title's settings update calls code of ours first
//! (`VICTORY_TITLE_SETTINGS_EDIT`, on unless `0`), so that the overlay's
//! menu can change the title's quality levels the title's own way, on the
//! title's own thread.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets;
//! docs/title-menus.md, section 3):
//!
//! - Its settings manager (vtable +0x6194cc0) keeps the current settings
//!   wrapper at +0x848 (0x6f8 bytes; the settings collection at +0x450 of
//!   it, where the quality levels are: `title_quality::KNOBS`).
//! - The request (+0x2244bf0, through the thunk +0x22427f0 in vtable slot
//!   +0x40): `request(manager, wrapper)` compares the wrapper with the
//!   current one; if it differs, it copies it (field by field, its one
//!   string by value) to +0xf40 and sets the flag +0x2488, or, for a change
//!   that must wait, to +0x1638 with the flag +0x248b.
//! - The update (+0xcab420, slot +0x18; called through +0xcab240 from the
//!   game's system updates, +0xcab0f0, and a task registered by +0x22b1ee0),
//!   on the title's
//!   thread: with +0x2488 set it applies +0xf40 (`SetSystemSettingsAndApply`:
//!   the current copy, the ~50 listeners that remake render targets, the
//!   apply function) and clears the flag.
//!
//! The patch: the update's first two instructions (`push rsi ; sub rsp,
//! 20h`, five bytes) become a jump to code of ours that calls the callback
//! with the manager (`rcx`), then runs those instructions and jumps back.
//! The callback (`victory_hle::title_settings`) makes the request there,
//! when the menu has asked for one: on the thread that applies settings,
//! right before it looks at the flag. The update's, the thunk's and the
//! request's first bytes are compared first; another build is left alone
//! and said so (the menu then shows the levels read-only).

use std::sync::OnceLock;

pub use crate::title_quality::Patched;

/// Where the pieces are.
pub struct Layout {
    /// The update function and its first bytes; its first [`PROLOGUE`]
    /// bytes are the ones replaced.
    pub update_at: usize,
    pub update_head: &'static [u8],
    /// The request's thunk (`jmp rel32`, in the vtable) and the request.
    pub thunk_at: usize,
    pub thunk: &'static [u8],
    pub request_at: usize,
    pub request_head: &'static [u8],
}

/// `push rsi ; sub rsp, 20h`.
pub const PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];

/// The manager's vtable and the slots of the update and the request.
///
/// The vtable starts at +0x6194cc0, not +0x6194c50 as first written down:
/// the getter's slot +0x48 (+0x5073a10, which the settings probe finds in
/// the live manager) is at +0x6194d08, the update at +0x6194cd8 (slot
/// +0x18, which the per-frame `jmp [vtable+18h]` of +0xcab240 takes), the
/// request's thunk at +0x6194d00 (slot +0x40). With the old base the
/// request was refused as "not the manager expected" every time.
pub const VTABLE_AT: usize = 0x619_4cc0;
pub const UPDATE_SLOT: usize = 0x18;
pub const REQUEST_SLOT: usize = 0x40;
/// The getter's slot and function (+0x48: `lea rax, [rcx+848h]`).
pub const SETTINGS_OF_SLOT: usize = 0x48;
pub const SETTINGS_OF_AT: usize = 0x507_3a10;
/// The manager's global (the manager is `[[+0xaad3ce0] + 8]`).
pub const MANAGER_AT: usize = 0xaad_3ce0;
/// The function the update calls with +0x2488 set: applies +0xf40 unless
/// a deferred apply waits (`SetSystemSettingsAndApply(manager, +0xf40)`),
/// and the flags.
pub const APPLY_REQUESTED_AT: usize = 0x224_6720;
pub const APPLY_FLAG: usize = 0x2488;
pub const DEFERRED_FLAG: usize = 0x248b;
/// Its bytes: `cmp byte [rcx+248bh], 0 ; jz +1 ; ret ; lea rdx, [rcx+0f40h]
/// ; xor r8d, r8d ; jmp SetSystemSettingsAndApply`.
pub const APPLY_REQUESTED_HEAD: [u8; 21] = [
    0x80, 0xb9, 0x8b, 0x24, 0x00, 0x00, 0x00, 0x74, 0x01, 0xc3, 0x48, 0x8d, 0x91, 0x40, 0x0f, 0x00, 0x00, 0x45, 0x31, 0xc0, 0xe9,
];
/// The current settings wrapper in the manager, its size, and the
/// collection in it.
pub const CURRENT: usize = 0x848;
pub const WRAPPER_LEN: usize = 0x6f8;
pub const COLLECTION: usize = 0x450;

/// game_scarlett_master.exe 1.0.2.1.
pub const TITLE: Layout = Layout {
    // PROLOGUE ; cmp dword [rcx+840h], 0 ; mov rsi, rcx
    update_at: 0xca_b420,
    update_head: &[0x56, 0x48, 0x83, 0xec, 0x20, 0x83, 0xb9, 0x40, 0x08, 0x00, 0x00, 0x00, 0x48, 0x89, 0xce],
    // jmp +0x2244bf0
    thunk_at: 0x224_27f0,
    thunk: &[0xe9, 0xfb, 0x23, 0x00, 0x00],
    // push rsi/rdi/rbp/rbx ; sub rsp, 28h ; mov rsi, rcx ; add rcx, 848h ;
    // mov rdi, rdx ; call +0x5925ae0 ; test al, al ; jnz
    request_at: 0x224_4bf0,
    request_head: &[
        0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x89, 0xce, 0x48, 0x81, 0xc1, 0x48, 0x08, 0x00, 0x00, 0x48, 0x89,
        0xd7, 0xe8, 0xd6, 0x0e, 0x6e, 0x03, 0x84, 0xc0, 0x75, 0x61,
    ],
};

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// The stub at `stub`: `push rcx ; sub rsp, 20h ; mov rax, callback ; call
/// rax ; add rsp, 20h ; pop rcx`, the prologue, `jmp` back behind it. (At
/// the update's entry the stack is 8 off 16; the push makes the call's
/// aligned. The update takes only `rcx`.)
fn stub(stub: usize, update: usize, callback: usize) -> Option<Vec<u8>> {
    let mut code = vec![0x51, 0x48, 0x83, 0xec, 0x20, 0x48, 0xb8];
    code.extend((callback as u64).to_le_bytes());
    code.extend([0xff, 0xd0, 0x48, 0x83, 0xc4, 0x20, 0x59]);
    code.extend(PROLOGUE);
    code.push(0xe9);
    let end = stub + code.len() + 4;
    code.extend(rel(end, update + PROLOGUE.len())?);
    Some(code)
}

/// Applies the patch to the image of `size` bytes at `base`: the update
/// calls `callback(manager)` first.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet; `callback` is an
/// `extern "system" fn(*mut u8)` that lives as long as the image.
#[cfg(windows)]
pub unsafe fn apply(base: usize, size: usize, layout: &Layout, callback: usize) -> Patched {
    use crate::constant_ring::{matches, write_code};
    if !layout.update_head.starts_with(&PROLOGUE) || layout.thunk.len() != 5 || layout.thunk[0] != 0xe9 {
        return Patched::Failed("the layout's sites are not the prologue and a jump");
    }
    let jumps_to = (layout.thunk_at + 5) as i64 + i64::from(i32::from_le_bytes(layout.thunk[1..5].try_into().unwrap_or_default()));
    if jumps_to != layout.request_at as i64 {
        return Patched::Failed("the layout's thunk does not jump to the request");
    }
    // SAFETY: as the caller says.
    let same = unsafe {
        [
            matches(base, size, layout.update_at, layout.update_head),
            matches(base, size, layout.thunk_at, layout.thunk),
            matches(base, size, layout.request_at, layout.request_head),
        ]
    };
    for s in same {
        match s {
            Err(why) => return Patched::Failed(why),
            Ok(false) => return Patched::Differs,
            Ok(true) => {}
        }
    }
    let update = base + layout.update_at;
    let Some(stub_at) = crate::console_insn::near(update) else {
        return Patched::Failed("no room for code near the title's");
    };
    let (Some(code), Some(to_stub)) = (stub(stub_at, update, callback), rel(update + 5, stub_at)) else {
        return Patched::Failed("out of reach");
    };
    let mut jump = vec![0xe9];
    jump.extend(to_stub);
    // SAFETY: our own fresh code memory, which nothing runs yet; then the
    // update's two whole instructions (compared above).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub_at as *mut u8, code.len());
        if let Err(why) = write_code(update, &jump) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Whether it is asked for (`VICTORY_TITLE_SETTINGS_EDIT`, on unless `0`).
pub fn asked() -> bool {
    std::env::var_os("VICTORY_TITLE_SETTINGS_EDIT").is_none_or(|v| v != "0")
}

static STATE: OnceLock<Result<(), &'static str>> = OnceLock::new();

/// `None`: not asked for; else whether the update calls our code (or why
/// not).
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
    let done = unsafe { apply(base, size, &TITLE, callback) };
    let site = format_args!("{:#x}", TITLE.update_at);
    let state = match done {
        Patched::Done => {
            tracing::info!(%site, "title settings: the settings update at title+site calls ours first; the overlay's menu can change the quality levels (VICTORY_TITLE_SETTINGS_EDIT)");
            Ok(())
        }
        Patched::Differs => {
            tracing::warn!(%site, "title settings: not patched, the title's bytes there are not the ones expected (another build?); the levels stay read-only");
            Err("the game's settings code is not the one expected (another build?)")
        }
        Patched::Failed(why) => {
            tracing::warn!(%site, why, "title settings: not patched; the levels stay read-only");
            Err(why)
        }
    };
    if state.is_ok() {
        // SAFETY: as the caller says (a read of the image).
        let same = unsafe { crate::constant_ring::matches(base, size, APPLY_REQUESTED_AT, &APPLY_REQUESTED_HEAD) };
        let _ = APPLY_REQUESTED_SAME.set(same == Ok(true));
    }
    let _ = STATE.set(state);
}

static APPLY_REQUESTED_SAME: OnceLock<bool> = OnceLock::new();

/// Whether the function that applies a requested change (+0x2246720) is
/// the one expected (compared at load): the fallback may call it.
pub fn apply_requested_known() -> bool {
    APPLY_REQUESTED_SAME.get().copied().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The slots as the image has them (read in Ghidra): the update at
    /// +0x6194cd8, the request's thunk at +0x6194d00, the getter at
    /// +0x6194d08.
    #[test]
    fn the_vtable_slots_are_the_images() {
        assert_eq!(VTABLE_AT + UPDATE_SLOT, 0x619_4cd8);
        assert_eq!(VTABLE_AT + REQUEST_SLOT, 0x619_4d00);
        assert_eq!(VTABLE_AT + SETTINGS_OF_SLOT, 0x619_4d08);
        assert_eq!(&APPLY_REQUESTED_HEAD[2..4], &(DEFERRED_FLAG as u16).to_le_bytes());
        assert_eq!(&APPLY_REQUESTED_HEAD[13..17], &0xf40u32.to_le_bytes());
    }

    #[test]
    fn the_title_layout_is_consistent() {
        assert!(TITLE.update_head.starts_with(&PROLOGUE));
        let to = TITLE.thunk_at as i64 + 5 + i64::from(i32::from_le_bytes(TITLE.thunk[1..5].try_into().unwrap()));
        assert_eq!(to, TITLE.request_at as i64);
        // The request starts by comparing with the current wrapper.
        assert_eq!(&TITLE.request_head[11..18], &[0x48, 0x81, 0xc1, 0x48, 0x08, 0x00, 0x00]);
        assert_eq!(u32::from_le_bytes(TITLE.request_head[14..18].try_into().unwrap()) as usize, CURRENT);
        const { assert!(COLLECTION + 0x2a8 <= WRAPPER_LEN) };
    }

    #[test]
    fn the_stub_calls_then_goes_on() {
        let code = stub(0x1000, 0x5000, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(&code[..7], &[0x51, 0x48, 0x83, 0xec, 0x20, 0x48, 0xb8]);
        assert_eq!(u64::from_le_bytes(code[7..15].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(&code[22..27], &PROLOGUE);
        let end = 0x1000 + code.len();
        assert_eq!(end as i64 + i64::from(i32::from_le_bytes(code[28..32].try_into().unwrap())), 0x5005);
    }

    #[cfg(windows)]
    #[test]
    fn the_patched_update_calls_ours_with_the_manager() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        extern "system" fn ours(manager: *mut u8) {
            // (Writes over what the update reads: it must see it after.)
            // SAFETY: the test's manager.
            unsafe { manager.add(0x10).cast::<u32>().write(7) };
            SEEN.store(manager as usize, SeqCst);
        }
        // A fake image: at 0x100 an update of the same head that returns
        // [rcx+10h] (`push rsi ; sub rsp, 20h ; cmp dword [rcx+840h], 0 ;
        // mov rsi, rcx ; mov eax, [rsi+10h] ; add rsp, 20h ; pop rsi ; ret`),
        // at 0x200 the thunk to 0x2c0, at 0x2c0 the request's head.
        let mut update = TITLE.update_head.to_vec();
        update.extend([0x8b, 0x46, 0x10, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3]);
        let thunk = [0xe9, 0xbb, 0x00, 0x00, 0x00];
        let layout = Layout {
            update_at: 0x100,
            update_head: TITLE.update_head,
            thunk_at: 0x200,
            thunk: Box::leak(Box::new(thunk)),
            request_at: 0x2c0,
            request_head: TITLE.request_head,
        };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(update.as_ptr(), image.add(0x100), update.len());
            std::ptr::copy_nonoverlapping(thunk.as_ptr(), image.add(0x200), thunk.len());
            std::ptr::copy_nonoverlapping(TITLE.request_head.as_ptr(), image.add(0x2c0), TITLE.request_head.len());
            let manager = image.add(0x4000);
            let run: extern "system" fn(*mut u8) -> u32 = std::mem::transmute(image.add(0x100));
            assert_eq!(run(manager), 0);
            let callback: extern "system" fn(*mut u8) = ours;
            assert_eq!(apply(image as usize, 0x10000, &layout, callback as usize), Patched::Done);
            assert_eq!(run(manager), 7, "ours ran first, the update after");
            assert_eq!(SEEN.load(SeqCst), manager as usize);
            assert_eq!(apply(image as usize, 0x10000, &layout, callback as usize), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
