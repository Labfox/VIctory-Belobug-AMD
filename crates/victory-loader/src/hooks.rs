//! Title patches for the Series X 1.0.2.1 executable: its watchdog and the
//! longest step its game time takes a frame.
//!
//! Ported from ProjectLeonida/mandy (`d3d12/crates/leonida-loader/src/hooks.rs`,
//! 43489ce3b and 936843f59), which took them from vitutu1/leonida-perf, after
//! ZigZagBoi1/ScarlettPort and kylepelham/El1xr 9372c47f (all GPL-3.0). Only
//! offsets and short byte signatures live here (asset policy: nothing of the
//! title itself). Every patch checks the build's hash and the exact bytes it
//! replaces, and does nothing otherwise.

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// First 16 hex digits of the BLAKE3 of the Series X 1.0.2.1 executable.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// Whether `hash` is the 1.0.2.1 executable's.
pub(crate) fn is_build_1_0_2_1(hash: &blake3::Hash) -> bool {
    hash.to_hex().starts_with(BUILD_1_0_2_1)
}

/// The watchdog switch: on unless `0`.
pub(crate) const NO_WATCHDOG_ENV: &str = "VICTORY_NO_WATCHDOG";

/// Whether the watchdog patches apply, given [`NO_WATCHDOG_ENV`]'s value:
/// always but for `0`, which leaves the title's watchdog alone. The title
/// ends its process (a write to address 0) when its main thread has not
/// advanced for 30 one-second ticks, which a long load or the driver
/// compiling pipelines reaches on a slow GPU; with these it does not.
pub(crate) fn watchdog_disarmed(switch: Option<&str>) -> bool {
    switch.is_none_or(|value| value.trim() != "0")
}

/// One code patch: `rva` must hold exactly `expect` before `new` is written.
struct Patch<'a> {
    what: &'static str,
    rva: usize,
    expect: &'a [u8],
    new: &'a [u8],
}

/// The watchdog thread's two ways of ending the process: the handler it
/// calls (`mov dword ptr [0], imm32`) and, when the handler returns or is
/// unset, a fallback right after the call (`mov dword ptr [0], 0; int3`).
/// Jumping over the whole block returns the loop to its normal path; the
/// second patch makes the handler harmless if something else calls it.
const WATCHDOG: &[Patch<'static>] = &[
    Patch {
        what: "watchdog: skip the call and the fallback fault",
        rva: 0x2215c27,
        // mov rax, [rip + disp32] (the handler pointer)
        expect: &[0x48, 0x8B, 0x05, 0x1A, 0x07, 0xFA, 0x04],
        // jmp +0x18 (to the loop's normal continuation), then NOPs
        new: &[0xEB, 0x18, 0x90, 0x90, 0x90, 0x90, 0x90],
    },
    Patch {
        what: "watchdog: handler's deliberate fault",
        rva: 0x23cf683,
        expect: &[0xC7, 0x04, 0x25, 0, 0, 0, 0, 0x21, 0xD4, 0x8B, 0x4D],
        // an eleven-byte NOP
        new: &[0x66, 0x66, 0x2E, 0x0F, 0x1F, 0x84, 0, 0, 0, 0, 0],
    },
];

/// The watchdog patches whose bytes match, applied: how many.
///
/// # Safety
/// `base` is a mapped image whose original BLAKE3 is `hash`, and none of its
/// code is running yet.
pub(crate) unsafe fn disarm_watchdog(base: usize, hash: &blake3::Hash) -> usize {
    if !is_build_1_0_2_1(hash) {
        return 0;
    }
    WATCHDOG
        .iter()
        // SAFETY: forwarded from this function's contract.
        .filter(|p| unsafe { apply(base, p) })
        .count()
}

/// The longest step the title's game time takes in one frame, in
/// milliseconds (`100`, `125`, `200` or `250`; unset, `0` or `67`: the
/// title's own 1/15 s).
pub(crate) const MAX_STEP_ENV: &str = "VICTORY_SIM_MAX_STEP_MS";

/// The title's game timers step `clamp(real time, 1 / rate, 1/15 s)` a frame
/// (+0x2226040, which the frame's own timer at +0x22264d0 runs; see
/// `crate::frame_rate`): a frame longer than 66.7 ms moves game time
/// 66.7 ms, so below 15 frames a second, and at every hitch longer than that,
/// the world runs slower than the wall clock and the sound. The ceiling is
/// the constant at [`MAX_STEP_TITLE`], loaded in these two places
/// (`vmovss xmm, [rip + disp32]`, the displacement its last four bytes: xmm3
/// in the step, xmm0 in the frame's timer). El1xr's runs measured game time
/// against the wall clock at 0.92 and 0.89 with the title's ceiling and 0.97
/// and 0.98 with 100 ms.
const MAX_STEP_LOADS: [(usize, [u8; 4]); 2] = [(0x2226045, [0xC5, 0xFA, 0x10, 0x1D]), (0x2226833, [0xC5, 0xFA, 0x10, 0x05])];

/// The title's ceiling of a frame's game step: its value and the `.rdata`
/// constant that holds it.
const MAX_STEP_TITLE: (f32, usize) = (1.0 / 15.0, 0x6159ec0);

/// The ceilings that can be asked for: milliseconds, the value, and a
/// constant of the image's `.rdata` that holds it (constants the title has,
/// so nothing is added to the image).
const MAX_STEPS: [(u32, f32, usize); 4] =
    [(100, 0.1, 0x6159dfc), (125, 0.125, 0x615a6b8), (200, 0.2, 0x6159f8c), (250, 0.25, 0x6159ca4)];

/// The ceiling [`MAX_STEP_ENV`] asks for: `Some(None)` for the title's own,
/// `None` if not one of them.
fn parse_max_step(text: &str) -> Option<Option<(u32, f32, usize)>> {
    match text.trim() {
        "" | "0" | "67" => Some(None),
        v => {
            let ms = v.parse::<u32>().ok()?;
            MAX_STEPS.iter().copied().find(|s| s.0 == ms).map(Some)
        }
    }
}

/// A patch whose bytes are computed at load time.
struct OwnedPatch {
    what: &'static str,
    rva: usize,
    expect: Vec<u8>,
    new: Vec<u8>,
}

impl OwnedPatch {
    fn borrowed(&self) -> Patch<'_> {
        Patch { what: self.what, rva: self.rva, expect: &self.expect, new: &self.new }
    }
}

/// The patches that make the title's game step stop at `value` seconds, the
/// constant at `constant`: the title's ceiling and the new one checked to
/// hold their values (the same bytes put back), then the two loads pointed
/// at the new one. Applied all or none ([`apply_all`]).
fn max_step_patches(value: f32, constant: usize) -> Vec<OwnedPatch> {
    let load = |at: usize, op: [u8; 4], target: usize| {
        let disp = (target as i64 - (at as i64 + 8)) as i32;
        [&op[..], &disp.to_le_bytes()].concat()
    };
    let mut patches = vec![
        OwnedPatch {
            what: "game step: the title's longest step is 1/15 s",
            rva: MAX_STEP_TITLE.1,
            expect: MAX_STEP_TITLE.0.to_le_bytes().to_vec(),
            new: MAX_STEP_TITLE.0.to_le_bytes().to_vec(),
        },
        OwnedPatch {
            what: "game step: the constant of the longest step asked for holds it",
            rva: constant,
            expect: value.to_le_bytes().to_vec(),
            new: value.to_le_bytes().to_vec(),
        },
    ];
    for (at, op) in MAX_STEP_LOADS {
        patches.push(OwnedPatch {
            what: "game step: a load of the longest step a frame",
            rva: at,
            expect: load(at, op, MAX_STEP_TITLE.1),
            new: load(at, op, constant),
        });
    }
    patches
}

/// [`MAX_STEP_ENV`] for the 1.0.2.1 executable mapped at `base`: how many
/// places were written.
///
/// # Safety
/// As [`disarm_watchdog`].
pub(crate) unsafe fn max_step(base: usize, hash: &blake3::Hash) -> usize {
    let Ok(text) = std::env::var(MAX_STEP_ENV) else {
        return 0;
    };
    let asked = match parse_max_step(&text) {
        Some(Some(asked)) => asked,
        Some(None) => return 0,
        None => {
            tracing::warn!(text, "{MAX_STEP_ENV} wants 100, 125, 200 or 250 (ms), or 0 for the title's 67");
            return 0;
        }
    };
    // Every image the loader maps comes here (the title's DLLs too); only the
    // 1.0.2.1 executable has the places.
    if !is_build_1_0_2_1(hash) {
        tracing::debug!("{MAX_STEP_ENV}: not the 1.0.2.1 executable; nothing patched");
        return 0;
    }
    let (ms, value, constant) = asked;
    // SAFETY: forwarded from this function's contract.
    let applied = unsafe { apply_all(base, &max_step_patches(value, constant)) };
    tracing::info!(ms, applied, "the longest step the title's game time takes a frame ({MAX_STEP_ENV})");
    applied
}

/// `patches`, all or none: none if any one's bytes are not the expected ones.
///
/// # Safety
/// As [`disarm_watchdog`].
unsafe fn apply_all(base: usize, patches: &[OwnedPatch]) -> usize {
    let there = |p: &OwnedPatch| {
        // SAFETY: the offset is inside the mapped image of this exact build; only read here.
        let now = unsafe { std::slice::from_raw_parts((base + p.rva) as *const u8, p.expect.len()) };
        now == p.expect && p.new.len() == p.expect.len()
    };
    if let Some(missing) = patches.iter().find(|p| !there(p)) {
        tracing::warn!(what = missing.what, "title patches skipped, all that go with it too: the bytes are not the expected ones");
        return 0;
    }
    patches
        .iter()
        // SAFETY: forwarded from this function's contract.
        .filter(|p| unsafe { apply(base, &p.borrowed()) })
        .count()
}

/// Writes `p` if its bytes are the expected ones.
///
/// # Safety
/// As [`disarm_watchdog`].
unsafe fn apply(base: usize, p: &Patch<'_>) -> bool {
    let at = (base + p.rva) as *mut u8;
    // SAFETY: the offset is inside the mapped image of this exact build (.text, or .rdata).
    let now = unsafe { std::slice::from_raw_parts(at, p.expect.len()) };
    if now != p.expect || p.new.len() != p.expect.len() {
        tracing::warn!(what = p.what, "title patch skipped: the bytes are not the expected ones");
        return false;
    }
    let mut old = 0;
    // SAFETY: changing the protection of those bytes only, restored below.
    if unsafe { VirtualProtect(at as _, p.new.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return false;
    }
    // SAFETY: writable now; the bytes are the ones checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(p.new.as_ptr(), at, p.new.len());
        VirtualProtect(at as _, p.new.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as _, p.new.len());
    }
    tracing::info!(what = p.what, "title patch applied");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_watchdog_is_quieted_unless_told_not_to() {
        assert!(watchdog_disarmed(None));
        assert!(watchdog_disarmed(Some("1")));
        assert!(watchdog_disarmed(Some("")));
        assert!(!watchdog_disarmed(Some("0")));
        assert!(!watchdog_disarmed(Some(" 0 ")));
    }

    #[test]
    fn the_longest_step_asked_for() {
        assert_eq!(parse_max_step(""), Some(None));
        assert_eq!(parse_max_step("67"), Some(None));
        assert_eq!(parse_max_step("100").map(|s| s.map(|s| s.0)), Some(Some(100)));
        assert_eq!(parse_max_step("150"), None);
        assert_eq!(parse_max_step("fast"), None);
    }

    /// The loads keep their opcode and point at the constant asked for,
    /// relative to the next instruction (eight bytes on).
    #[test]
    fn the_step_loads_point_at_the_constant_asked_for() {
        let patches = max_step_patches(0.1, 0x6159dfc);
        assert_eq!(patches.len(), 4);
        for p in &patches[2..] {
            assert_eq!(p.expect[..4], p.new[..4]);
            let disp = |b: &[u8]| i32::from_le_bytes(b[4..8].try_into().unwrap()) as i64;
            assert_eq!(p.rva as i64 + 8 + disp(&p.expect), MAX_STEP_TITLE.1 as i64);
            assert_eq!(p.rva as i64 + 8 + disp(&p.new), 0x6159dfc);
        }
    }
}
