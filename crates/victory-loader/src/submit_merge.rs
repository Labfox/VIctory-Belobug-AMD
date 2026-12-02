//! The title's submission thread puts its cache-flush list in the same
//! ExecuteCommandListsX call as the lists around it
//! (`VICTORY_TITLE_SUBMIT_MERGE=1`; off without it).
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets): its
//! submission thread (+0x2481e90, started by +0x5caba60) takes records from a
//! ring of 96 (+0x75df2a8, 0x48 bytes each, pushed by +0x1f6330 from the
//! per-queue kicks, +0x50bb280). A record names a queue and a run of entries
//! of 0x50 bytes: type 0 a command list (+8; +0x18 an object told after the
//! submission, with +0x10), type 1 a call, 2 a present, 3 the frame token.
//! Lists in a row go to the queue in one ExecuteCommandListsX (queue slot
//! +0x118) of up to 256 lists. An entry whose byte +0x28 is set wants the
//! queue's cache-flush list first: one of five lists the title records once
//! at start (+0x2478440: a sync that waits, a GPU cache operation, closed),
//! kept at +0x75e7300 by queue. For such an entry the thread submits what it
//! gathered (one call), then the flush list alone (+0x2482660, one call),
//! then goes on gathering from that entry: three calls where one would do,
//! since lists in one call run in order as lists in successive calls do.
//!
//! In both profiles of 2026-11-28 a tenth of the title's submissions come
//! from +0x2482660 (14 of 128 samples of our submit in the diagnostics run,
//! 11 of 138 in the release run), so with the calls before them about a
//! fifth of the 50-60 a frame are cut by these entries. Each call is a part
//! for our line (`VICTORY_JOIN_PARTS`, 8 in `-Fast`, ended 1.6-2.2 groups a
//! frame) and, with `VICTORY_JOIN_SEND`, a full wait of the card between
//! parts where the title asked only for its own flush.
//!
//! The patch: the flag test (`jnz` to the flush of what was gathered at
//! +0x248211b, then `test dil, dil ; jz` to the gathering of a list) becomes a
//! jump to code of ours. For a flagged list entry (type 0) whose queue has a
//! flush list, with room for two more lists and the flush list not gathered
//! already (the same list twice in one call is left to the title's way), it
//! adds the flush list to what is gathered (told-after object: one of ours
//! that does nothing), clears the flag and goes on to gather the entry's list
//! as for any list. Everything else goes where the title's bytes sent it.
//! The registers it uses (r9, r10) hold nothing there; r8 and the flags are
//! set again before any use.
//!
//! The window from the type test to the call of the flush list, and the
//! flush list call's first bytes (its read of +0x75e7300), are compared
//! before anything is written; another build is left alone and said so.

/// Where the pieces are (image offsets).
pub struct Layout {
    /// The bytes compared, from `cmp dil, 1` to the end of the call of the
    /// flush list.
    pub window_at: usize,
    pub window: &'static [u8],
    /// The 7 bytes replaced (`jnz flush ; test dil, dil ; jz add`), as an
    /// offset in the window.
    pub site: usize,
    /// Where the title's branches go: the flush of what is gathered, the
    /// gathering of a list, the rest of the type 1 path.
    pub flush: usize,
    pub add: usize,
    pub rest: usize,
    /// The function that submits the flush list alone and its first bytes.
    pub solo_at: usize,
    pub solo_head: &'static [u8],
    /// The flush lists, by queue, and how many there are.
    pub lists: usize,
    pub queues: u8,
}

/// game_scarlett_master.exe 1.0.2.1.
pub const TITLE: Layout = Layout {
    window_at: 0x248_2101,
    window: &[
        0x40, 0x80, 0xff, 0x01, 0x77, 0x2d, 0x41, 0x8a, 0x44, 0x24, 0x28, 0x45, 0x85, 0xed, 0xb2, 0x01, 0x4c, 0x89, 0xe1, 0x41,
        0x0f, 0x95, 0xc0, 0x44, 0x84, 0xc0, 0x75, 0x20, 0x40, 0x84, 0xff, 0x74, 0x3c, 0x45, 0x85, 0xed, 0x0f, 0x95, 0xc3, 0x48,
        0x39, 0xf5, 0x41, 0x0f, 0x94, 0xc6, 0x44, 0x20, 0xf3, 0xeb, 0x75, 0x45, 0x85, 0xed, 0x48, 0x89, 0xe9, 0x0f, 0x95, 0xc2,
        0x31, 0xc0, 0x45, 0x85, 0xed, 0x0f, 0xb6, 0xd2, 0x48, 0x89, 0xcd, 0x0f, 0x95, 0xc0, 0x48, 0x39, 0xf1, 0x41, 0x0f, 0x94,
        0xc6, 0x0f, 0x45, 0xc2, 0x84, 0xc0, 0x75, 0x64, 0xe9, 0xb0, 0x00, 0x00, 0x00, 0x49, 0x8b, 0x4c, 0x24, 0x08, 0x44, 0x89,
        0xea, 0x41, 0xff, 0xc5, 0x31, 0xdb, 0x41, 0x81, 0xfd, 0x00, 0x01, 0x00, 0x00, 0x0f, 0x93, 0xc3, 0x48, 0x89, 0x8c, 0xd4,
        0x90, 0x01, 0x00, 0x00, 0x49, 0x8b, 0x4c, 0x24, 0x18, 0x48, 0x89, 0x8c, 0xd4, 0x90, 0x09, 0x00, 0x00, 0x49, 0x8b, 0x4c,
        0x24, 0x10, 0x48, 0x89, 0x8c, 0xd4, 0x90, 0x11, 0x00, 0x00, 0x31, 0xc9, 0x45, 0x85, 0xed, 0x0f, 0x95, 0xc1, 0x48, 0x39,
        0xf5, 0x41, 0x0f, 0x94, 0xc6, 0x0f, 0x44, 0xd9, 0x84, 0xc0, 0x74, 0x0c, 0x8a, 0x54, 0x24, 0x37, 0x4c, 0x89, 0xf9, 0xe8,
        0xa7, 0x04, 0x00, 0x00,
    ],
    site: 0x1a,
    flush: 0x248_213d,
    add: 0x248_215e,
    rest: 0x248_2122,
    // sub rsp, 28h ; movzx eax, dl ; lea rdx, [lists] ; mov r9, [token] ;
    // lea r8, [rdx + rax*8].
    solo_at: 0x248_2660,
    solo_head: &[
        0x48, 0x83, 0xec, 0x28, 0x0f, 0xb6, 0xc2, 0x48, 0x8d, 0x15, 0x92, 0x4c, 0x16, 0x05, 0x4c, 0x8b, 0x0d, 0x13, 0xe8, 0x15,
        0x05, 0x4c, 0x8d, 0x04, 0xc2,
    ],
    lists: 0x75e_7300,
    queues: 5,
};

/// The original 7 bytes at the site.
const SITE_BYTES: [u8; 7] = [0x75, 0x20, 0x40, 0x84, 0xff, 0x74, 0x3c];

/// The layout's own consistency: the site's bytes and where its branches go,
/// the call of the solo submission at the window's end, its read of the
/// flush lists.
fn consistent(l: &Layout) -> bool {
    let w = l.window;
    let site_at = l.window_at + l.site;
    let Some(site) = w.get(l.site..l.site + 7) else {
        return false;
    };
    if site != SITE_BYTES {
        return false;
    }
    // jnz rel8 and jz rel8 from the site.
    let jnz_to = site_at + 2 + site[1] as usize;
    let jz_to = site_at + 7 + site[6] as usize;
    if jnz_to != l.flush || jz_to != l.add || site_at + 7 != l.rest {
        return false;
    }
    // The window ends with `call solo`.
    let n = w.len();
    if n < 5 || w[n - 5] != 0xe8 {
        return false;
    }
    let d = i32::from_le_bytes([w[n - 4], w[n - 3], w[n - 2], w[n - 1]]);
    if (l.window_at + n) as i64 + i64::from(d) != l.solo_at as i64 {
        return false;
    }
    // The solo submission's `lea rdx, [rip + d]` names the lists.
    let h = l.solo_head;
    if h.len() < 14 || h[7..10] != [0x48, 0x8d, 0x15] {
        return false;
    }
    let d = i32::from_le_bytes([h[10], h[11], h[12], h[13]]);
    (l.solo_at + 14) as i64 + i64::from(d) == l.lists as i64
}

/// `rel32` from the end of an instruction at `end` to `to`.
fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// Our code at `stub` (absolute addresses: `flush`, `add`, `rest` in the
/// title, the flush lists at `lists`). It ends with 24 bytes of data: the
/// told-after object that does nothing (its vtable's first slot a `ret`).
fn stub_code(stub: usize, flush: usize, add: usize, rest: usize, lists: usize, queues: u8) -> Option<Vec<u8>> {
    let mut c: Vec<u8> = Vec::new();
    // Local forward branches (rel8), patched once their target is known.
    let mut to_orig: Vec<usize> = Vec::new();
    let short = |c: &mut Vec<u8>, op: u8, list: &mut Vec<usize>| {
        c.extend([op, 0]);
        list.push(c.len() - 1);
    };
    c.extend([0x84, 0xc0]); // test al, al
    short(&mut c, 0x74, &mut to_orig); // jz orig: not flagged
    c.extend([0x40, 0x84, 0xff]); // test dil, dil
    short(&mut c, 0x75, &mut to_orig); // jnz orig: a call entry
    c.extend([0x41, 0x81, 0xfd, 0xfe, 0x00, 0x00, 0x00]); // cmp r13d, 254
    short(&mut c, 0x77, &mut to_orig); // ja orig: no room for two
    c.extend([0x44, 0x0f, 0xb6, 0x4c, 0x24, 0x37]); // movzx r9d, byte [rsp+37h]: the queue
    c.extend([0x41, 0x83, 0xf9, queues.checked_sub(1)?]); // cmp r9d, queues - 1
    short(&mut c, 0x77, &mut to_orig); // ja orig
    c.extend([0x49, 0xba]); // mov r10, lists
    c.extend((lists as u64).to_le_bytes());
    c.extend([0x4f, 0x8b, 0x14, 0xca]); // mov r10, [r10 + r9*8]
    c.extend([0x4d, 0x85, 0xd2]); // test r10, r10
    short(&mut c, 0x74, &mut to_orig); // jz orig: no flush list
    c.extend([0x45, 0x31, 0xc9]); // xor r9d, r9d
    let scan = c.len();
    c.extend([0x45, 0x39, 0xe9]); // cmp r9d, r13d
    c.extend([0x73, 0]); // jae add_it
    let to_add_it = c.len() - 1;
    c.extend([0x4e, 0x39, 0x94, 0xcc, 0x90, 0x01, 0x00, 0x00]); // cmp [rsp + r9*8 + 190h], r10
    short(&mut c, 0x74, &mut to_orig); // je orig: gathered already
    c.extend([0x41, 0xff, 0xc1]); // inc r9d
    let back = scan as i64 - (c.len() as i64 + 2);
    c.extend([0xeb, i8::try_from(back).ok()? as u8]); // jmp scan
    let add_it = c.len();
    c[to_add_it] = u8::try_from(add_it - (to_add_it + 1)).ok()?;
    c.extend([0x45, 0x89, 0xe9]); // mov r9d, r13d
    c.extend([0x4e, 0x89, 0x94, 0xcc, 0x90, 0x01, 0x00, 0x00]); // mov [rsp + r9*8 + 190h], r10: the list
    let obj_imm = c.len() + 2;
    c.extend([0x49, 0xba]); // mov r10, object (patched below)
    c.extend([0u8; 8]);
    c.extend([0x4e, 0x89, 0x94, 0xcc, 0x90, 0x09, 0x00, 0x00]); // mov [rsp + r9*8 + 990h], r10: told after
    c.extend([0x45, 0x31, 0xd2]); // xor r10d, r10d
    c.extend([0x4e, 0x89, 0x94, 0xcc, 0x90, 0x11, 0x00, 0x00]); // mov [rsp + r9*8 + 1190h], r10
    c.extend([0x41, 0xff, 0xc5]); // inc r13d
    c.extend([0x31, 0xc0]); // xor eax, eax: the flag is done with
    c.push(0xe9); // jmp add
    c.extend(rel(stub + c.len() + 4, add)?);
    let orig = c.len();
    for at in to_orig {
        c[at] = u8::try_from(orig - (at + 1)).ok()?;
    }
    // The title's own branches.
    c.extend([0x44, 0x84, 0xc0]); // test al, r8b
    c.extend([0x0f, 0x85]); // jnz flush
    c.extend(rel(stub + c.len() + 4, flush)?);
    c.extend([0x40, 0x84, 0xff]); // test dil, dil
    c.extend([0x0f, 0x84]); // jz add
    c.extend(rel(stub + c.len() + 4, add)?);
    c.push(0xe9); // jmp rest
    c.extend(rel(stub + c.len() + 4, rest)?);
    // Data: the object (its vtable is the next word), the vtable (its first
    // slot the `ret` after it), the `ret`.
    while !c.len().is_multiple_of(8) {
        c.push(0xcc);
    }
    let obj = stub + c.len();
    c.extend(((obj + 8) as u64).to_le_bytes());
    c.extend(((obj + 16) as u64).to_le_bytes());
    c.push(0xc3);
    c[obj_imm..obj_imm + 8].copy_from_slice(&(obj as u64).to_le_bytes());
    Some(c)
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
    use crate::constant_ring::{matches, write_code};
    // (The whole layout's consistency is a test of `TITLE`; here only that
    // the bytes replaced are the three instructions expected.)
    if layout.window.get(layout.site..layout.site + 7) != Some(&SITE_BYTES[..]) {
        return Patched::Failed("the layout's site is not the flag test");
    }
    // SAFETY: as the caller says.
    match unsafe { (matches(base, size, layout.window_at, layout.window), matches(base, size, layout.solo_at, layout.solo_head)) } {
        (Err(why), _) | (_, Err(why)) => return Patched::Failed(why),
        (Ok(true), Ok(true)) => {}
        _ => return Patched::Differs,
    }
    let at = base + layout.window_at + layout.site;
    let Some(stub) = crate::console_insn::near(at) else {
        return Patched::Failed("no room for code near the title's");
    };
    let Some(code) =
        stub_code(stub, base + layout.flush, base + layout.add, base + layout.rest, base + layout.lists, layout.queues)
    else {
        return Patched::Failed("out of reach");
    };
    let Some(jump) = crate::console_insn::jump(at, stub) else {
        return Patched::Failed("out of reach");
    };
    let mut site = jump.to_vec();
    site.extend([0x66, 0x90]); // a 2-byte nop: the 7 bytes of the three instructions
    // SAFETY: our own fresh code memory, which nothing runs yet; then the
    // site's 7 bytes (three whole instructions, compared above; no branch
    // of the title's lands inside them: the next instruction, +0x2482122, is
    // where the type 1 path goes on).
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        if let Err(why) = write_code(at, &site) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Reads the switch and applies the patch if asked, saying what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    if !std::env::var_os("VICTORY_TITLE_SUBMIT_MERGE").is_some_and(|v| v != "0") {
        return;
    }
    // SAFETY: as the caller says.
    let done = if consistent(&TITLE) { unsafe { apply(base, size, &TITLE) } } else { Patched::Failed("the layout is not consistent") };
    let site = format_args!("{:#x}", TITLE.window_at + TITLE.site);
    match done {
        Patched::Done => {
            println!("submissions: the title's cache-flush lists go in the same call as the lists around them");
            tracing::info!(%site, "submissions: the title's submission thread at title+site patched to put its cache-flush list in the call of the lists around it (VICTORY_TITLE_SUBMIT_MERGE)");
        }
        Patched::Differs => {
            println!("submissions: the title's submission thread not patched (another build of the title?)");
            tracing::warn!(%site, "submissions: the title's submission thread not patched, its bytes there are not the ones expected (another build?)");
        }
        Patched::Failed(why) => tracing::warn!(%site, why, "submissions: the title's submission thread not patched"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_layout_is_consistent() {
        assert!(consistent(&TITLE));
        // The flag is read from the entry's byte +0x28 (`mov al, [r12+28h]`)
        // and the queue byte from [rsp+37h] (`mov dl, [rsp+37h]` before the call).
        let w = TITLE.window;
        assert_eq!(&w[6..11], &[0x41, 0x8a, 0x44, 0x24, 0x28]);
        assert_eq!(&w[w.len() - 12..w.len() - 8], &[0x8a, 0x54, 0x24, 0x37]);
        // The gathering stores at [rsp + rdx*8 + 190h / 990h / 1190h].
        let add = TITLE.add - TITLE.window_at;
        assert_eq!(&w[add + 25..add + 29], &[0x8c, 0xd4, 0x90, 0x01]);
        assert_eq!(&w[add + 38..add + 42], &[0x8c, 0xd4, 0x90, 0x09]);
        assert_eq!(&w[add + 51..add + 55], &[0x8c, 0xd4, 0x90, 0x11]);
        // A layout whose branches go elsewhere is refused.
        assert!(!consistent(&Layout { add: TITLE.add + 1, ..TITLE }));
        assert!(!consistent(&Layout { lists: TITLE.lists + 8, ..TITLE }));
    }

    #[test]
    fn the_stub_reaches_the_title() {
        let (stub, flush, add, rest) = (0x10_0000usize, 0x20_0000usize, 0x20_0100usize, 0x20_0200usize);
        let code = stub_code(stub, flush, add, rest, 0x30_0000, 5).unwrap();
        // The tail: test al, r8b ; jnz flush ; test dil, dil ; jz add ; jmp rest, then data.
        let tail = code.iter().rposition(|&b| b == 0xe9).unwrap();
        let target = |end: usize| (stub + end) as i64 + i64::from(i32::from_le_bytes(code[end - 4..end].try_into().unwrap()));
        assert_eq!(target(tail + 5), rest as i64);
        assert_eq!(&code[tail - 18..tail - 15], &[0x44, 0x84, 0xc0]);
        assert_eq!(target(tail - 9), flush as i64);
        assert_eq!(target(tail), add as i64);
        assert!(stub_code(stub, 1 << 40, add, rest, 0, 5).is_none());
        assert!(stub_code(stub, flush, add, rest, 0, 0).is_none());
    }

    /// What the harness hands the patched site and gets back.
    #[repr(C)]
    struct State {
        al: u8,
        r8b: u8,
        dil: u8,
        queue: u8,
        r13: u32,
        lists: [u64; 256],
        told: [u64; 256],
        with: [u64; 256],
    }

    /// The harness at `at`: `fn(&mut State) -> u32`, the target reached (1
    /// flush, 2 add, 3 rest); it sets the registers and the stack as the
    /// title's loop has them, jumps to `site`, and the targets at `targets`
    /// (0x100 apart) write them back.
    fn harness(at: usize, site: usize, targets: usize) -> (Vec<u8>, Vec<u8>) {
        let mut h = vec![0x53, 0x55, 0x56, 0x57, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57]; // push rbx .. r15
        h.extend([0x48, 0x81, 0xec, 0x08, 0x1a, 0x00, 0x00]); // sub rsp, 1a08h
        h.extend([0x48, 0x89, 0xcb]); // mov rbx, rcx
        h.extend([0x48, 0x8d, 0x73, 0x08]); // lea rsi, [rbx+8]
        h.extend([0x48, 0x8d, 0xbc, 0x24, 0x90, 0x01, 0x00, 0x00]); // lea rdi, [rsp+190h]
        h.extend([0xb9, 0x00, 0x18, 0x00, 0x00, 0xf3, 0xa4]); // mov ecx, 1800h ; rep movsb
        h.extend([0x0f, 0xb6, 0x43, 0x03, 0x88, 0x44, 0x24, 0x37]); // movzx eax, byte [rbx+3] ; mov [rsp+37h], al
        h.extend([0x44, 0x8b, 0x6b, 0x04]); // mov r13d, [rbx+4]
        h.extend([0x8a, 0x03, 0x44, 0x8a, 0x43, 0x01, 0x40, 0x8a, 0x7b, 0x02]); // mov al, [rbx] ; mov r8b, [rbx+1] ; mov dil, [rbx+2]
        h.extend([0x44, 0x84, 0xc0]); // test al, r8b
        h.push(0xe9);
        h.extend(rel(at + h.len() + 4, site).unwrap());
        // Targets: mov r11d, k ; jmp common (at targets + 0x300).
        let mut t = vec![0xccu8; 0x400];
        for k in 0..3usize {
            let o = k * 0x100;
            t[o..o + 6].copy_from_slice(&[0x41, 0xbb, k as u8 + 1, 0, 0, 0]);
            t[o + 6] = 0xe9;
            t[o + 7..o + 11].copy_from_slice(&rel(targets + o + 11, targets + 0x300).unwrap());
        }
        let common: &[u8] = &[
            0x44, 0x89, 0x6b, 0x04, // mov [rbx+4], r13d
            0x88, 0x03, // mov [rbx], al
            0x48, 0x8d, 0xb4, 0x24, 0x90, 0x01, 0x00, 0x00, // lea rsi, [rsp+190h]
            0x48, 0x8d, 0x7b, 0x08, // lea rdi, [rbx+8]
            0xb9, 0x00, 0x18, 0x00, 0x00, 0xf3, 0xa4, // mov ecx, 1800h ; rep movsb
            0x44, 0x89, 0xd8, // mov eax, r11d
            0x48, 0x81, 0xc4, 0x08, 0x1a, 0x00, 0x00, // add rsp, 1a08h
            0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5f, 0x5e, 0x5d, 0x5b, 0xc3,
        ];
        t[0x300..0x300 + common.len()].copy_from_slice(common);
        (h, t)
    }

    #[cfg(windows)]
    #[test]
    fn flagged_lists_gather_the_flush_list() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // A fake image: the site's 7 bytes at 0x1000, the targets at 0x2000
        // (flush), 0x2100 (add), 0x2200 (rest), the flush lists at 0x3000.
        let layout = Layout {
            window_at: 0x1000,
            window: &SITE_BYTES,
            site: 0,
            flush: 0x2000,
            add: 0x2100,
            rest: 0x2200,
            solo_at: 0x1100,
            solo_head: &[0xc3],
            lists: 0x3000,
            queues: 5,
        };
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let image = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!image.is_null());
            let base = image as usize;
            std::ptr::copy_nonoverlapping(SITE_BYTES.as_ptr(), image.add(0x1000), 7);
            image.add(0x1100).write(0xc3);
            let (h, t) = harness(base + 0x400, base + 0x1000, base + 0x2000);
            std::ptr::copy_nonoverlapping(h.as_ptr(), image.add(0x400), h.len());
            std::ptr::copy_nonoverlapping(t.as_ptr(), image.add(0x2000), t.len());
            let flush_lists = image.add(0x3000).cast::<u64>();
            for q in 0..5 {
                flush_lists.add(q).write(0xf100 + q as u64);
            }
            flush_lists.add(2).write(0); // queue 2 has none
            let run: extern "system" fn(*mut State) -> u32 = std::mem::transmute(image.add(0x400));
            let fresh = |al: u8, dil: u8, queue: u8, r13: u32| {
                let mut s = Box::new(State { al, r8b: u8::from(r13 != 0), dil, queue, r13, lists: [0; 256], told: [0; 256], with: [0; 256] });
                for k in 0..r13 as usize {
                    s.lists[k] = 0x1000 + k as u64;
                    s.told[k] = 0x2000 + k as u64;
                    s.with[k] = 0x3000 + k as u64;
                }
                s
            };
            assert_eq!(apply(base, 0x10000, &layout), Patched::Done);
            // Not flagged: as before (a list is gathered, a call goes on).
            let mut s = fresh(0, 0, 1, 3);
            assert_eq!(run(&mut *s), 2);
            assert_eq!((s.r13, s.lists[3]), (3, 0));
            let mut s = fresh(0, 1, 1, 3);
            assert_eq!(run(&mut *s), 3);
            // A flagged list: the queue's flush list joins what is gathered,
            // the flag is done with, the entry's list is gathered after it.
            let mut s = fresh(1, 0, 1, 3);
            assert_eq!(run(&mut *s), 2);
            assert_eq!((s.r13, s.al, s.lists[3], s.with[3]), (4, 0, 0xf101, 0));
            assert_eq!(&s.lists[..3], &[0x1000, 0x1001, 0x1002]);
            // The told-after object does nothing when told: `call [[obj]]`.
            let obj = s.told[3] as *const *const usize;
            let told: extern "system" fn(*const *const usize, u64) = std::mem::transmute(**obj);
            told(obj, 0);
            // Nothing gathered yet: the same.
            let mut s = fresh(1, 0, 4, 0);
            assert_eq!(run(&mut *s), 2);
            assert_eq!((s.r13, s.lists[0]), (1, 0xf104));
            // The flush list gathered already: flushed first, as before.
            let mut s = fresh(1, 0, 1, 3);
            s.lists[1] = 0xf101;
            assert_eq!(run(&mut *s), 1);
            assert_eq!(s.r13, 3);
            // A flagged call, a queue without a flush list, a queue past the
            // lists, no room: as before.
            for (al, dil, queue, r13, to) in [(1, 1, 1, 2, 1), (1, 1, 1, 0, 3), (1, 0, 2, 3, 1), (1, 0, 7, 3, 1), (1, 0, 7, 0, 2), (1, 0, 1, 255, 1)] {
                let mut s = fresh(al, dil, queue, r13);
                assert_eq!(run(&mut *s), to, "al {al} dil {dil} queue {queue} r13 {r13}");
                assert_eq!((s.r13, s.al), (r13, al));
            }
            // 254 gathered: room for both.
            let mut s = fresh(1, 0, 0, 254);
            assert_eq!(run(&mut *s), 2);
            assert_eq!((s.r13, s.lists[254]), (255, 0xf100));
            // Bytes no longer the expected ones: left alone.
            assert_eq!(apply(base, 0x10000, &layout), Patched::Differs);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
