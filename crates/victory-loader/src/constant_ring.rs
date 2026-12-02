//! The title's per-frame constant ring, changed at load (each off without its
//! switch): constant buffers on 256 bytes as D3D12 wants them
//! (`VICTORY_TITLE_CBV_ALIGN`), and a bigger ring (`VICTORY_TITLE_RING_PAGES`).
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets):
//!
//! - **The ring.** One pool of pages (+0x5c5ff00 sizes it: 32 pages of 256 KiB
//!   unless +0xa943914/+0xa943910 say otherwise; +0x1e86440 maps it, CPU and
//!   GPU address the same, base at +0x75df138/+0x75df140, bytes at
//!   +0x75df168; +0x247ac20 builds the pages' records, 0x58 bytes each at
//!   +0x75df1c0) that every graphics and compute context of the title
//!   allocates from, top down: the fast path +0x4d9d9a0 (context +0x12780:
//!   cursor +0x90, bytes left +0x98) takes `(cursor - size) & !(align - 1)`;
//!   with no room, +0x4d9f450 takes another page (+0x49b0, which sleeps 1 ms
//!   at a time while none is free: the card has not finished with them yet).
//!   Draws' descriptor tables come out of it (+0x4d9f400, renderer port 2),
//!   and so do constants: +0x4d9f3e0 (graphics) and +0x4e32420 (compute)
//!   allocate and count the page's users (+0x4d9f420).
//! - **Per-draw constant buffers.** "Set these constants" copies them into the
//!   ring and makes a constant buffer view of the copy (device +0x88, or the
//!   descriptor's bytes directly when the device says so), at
//!   `ring GPU base + offset`, its size rounded up to 16 bytes, into the slot
//!   record a draw's table takes it from (the third loop of the table fillers
//!   +0x4d9efd0 / +0x4eec8e0, renderer port 2). Six places do it, each asking
//!   the ring for 16-byte alignment (`mov r8d, 10h` before the call):
//!   graphics +0x378c0 (bytes given), +0x248d6d0 (bytes from a callback),
//!   +0x4d9f510 (the slot's bytes again when the table is filled); compute
//!   +0x4c100, +0x248d780, +0x4eeccb0. The CBVs a frame of the city binds
//!   (~17,000-23,000 tables) are these.
//!
//! The layer cannot make a D3D12 constant buffer view of a 16-byte aligned
//! address, so it copies each such constant buffer into upload memory of its
//! own and makes the table afresh (renderer port 5 reads them as raw bytes
//! instead). On 256 bytes, the title's own address is a valid view.
//!
//! `VICTORY_TITLE_CBV_ALIGN=256` (or `views`): the six `mov r8d, 10h` become
//! `mov r8d, 100h`. `VICTORY_TITLE_CBV_ALIGN=all`: besides, the two
//! allocation entries (+0x4d9f3e0, +0x4e32420) raise any smaller alignment
//! to 256 (a jump to code of ours: `cmp r8d, 100h ; jae ; mov r8d, 100h`,
//! then the entry's own `push rsi ; sub rsp, 20h`), so constants the title
//! allocates through its context's interface and binds itself (root
//! constant buffers among them, which the layer binds in place when on 256
//! bytes, `draw::root_view`) are on 256 too. Descriptor tables (+0x4d9f400)
//! are left as they are. Memory: each allocation is padded to 256 bytes
//! (~120 bytes on average, ~2.7 MB more a frame for ~23,000 buffers) out of
//! the same ring; when it runs out the title waits for pages, so
//! `VICTORY_TITLE_RING_PAGES` can make it bigger.
//!
//! `VICTORY_TITLE_RING_PAGES=<n>` (32-256): the ring's default 32 pages of
//! 256 KiB (8 MiB) become `n` (the `mov r14d, 20h` of +0x5c5ff00); its
//! page records, the mapping and the pool's buffer follow from that one
//! number.
//!
//! Each site's bytes are compared before anything is written; a site whose
//! bytes differ is left alone and said so (another build of the title).

/// A place of the title's whose 32-bit immediate is changed: the window's
/// offset in the image, the immediate's offset in it, the window's bytes.
pub struct Immediate {
    pub window: usize,
    pub imm: usize,
    pub bytes: &'static [u8],
}

/// The six `mov r8d, 10h ; ... ; call` of the per-draw constant buffers
/// (game_scarlett_master.exe 1.0.2.1, image offsets).
pub const VIEWS: [Immediate; 6] = [
    // +0x378c0 (graphics, bytes given): mov r8d, 10h ; mov edx, esi ; call +0x4d9f3e0
    Immediate { window: 0x378dd, imm: 2, bytes: &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x89, 0xf2, 0xe8, 0xf6, 0x7a, 0xd6, 0x04] },
    // +0x4d9f510 (graphics, table filled): mov r8d, 10h ; mov rcx, r12 ; mov edx, ebx ; call +0x4d9f3e0
    Immediate { window: 0x4d9f530, imm: 2, bytes: &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe1, 0x89, 0xda, 0xe8, 0xa0, 0xfe, 0xff, 0xff] },
    // +0x248d6d0 (graphics, callback): mov r8d, 10h ; mov edx, edi ; call +0x4d9f3e0
    Immediate { window: 0x248d6ed, imm: 2, bytes: &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x89, 0xfa, 0xe8, 0xe6, 0x1c, 0x91, 0x02] },
    // +0x4c100 (compute, bytes given): mov r8d, 10h ; mov edx, esi ; call +0x4e32420
    Immediate { window: 0x4c11d, imm: 2, bytes: &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x89, 0xf2, 0xe8, 0xf6, 0x62, 0xde, 0x04] },
    // +0x4eeccb0 (compute, table filled): mov r8d, 10h ; mov rcx, r12 ; mov edx, esi ; call +0x4e32420
    Immediate { window: 0x4eeccd0, imm: 2, bytes: &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xe1, 0x89, 0xf2, 0xe8, 0x40, 0x57, 0xf4, 0xff] },
    // +0x248d780 (compute, callback): mov r8d, 10h ; mov edx, edi ; call +0x4e32420
    Immediate { window: 0x248d79d, imm: 2, bytes: &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x89, 0xfa, 0xe8, 0x76, 0x4c, 0x9a, 0x02] },
];

/// The ring's page count: `mov rcx, -10000h ; mov r14d, 20h ; mov r15d,
/// 40000h` in +0x5c5ff00.
pub const PAGES: Immediate = Immediate {
    window: 0x5c5ff43,
    imm: 9,
    bytes: &[0x48, 0xc7, 0xc1, 0x00, 0x00, 0xff, 0xff, 0x41, 0xbe, 0x20, 0x00, 0x00, 0x00, 0x41, 0xbf, 0x00, 0x00, 0x04, 0x00],
};

/// An allocation entry of the ring whose alignment is raised: its offset in
/// the image and its bytes (the whole function), whose first five are `push
/// rsi ; sub rsp, 20h`.
pub struct Entry {
    pub at: usize,
    pub bytes: &'static [u8],
}

/// +0x4d9f3e0 (graphics) and +0x4e32420 (compute): `push rsi ; sub rsp, 20h
/// ; call alloc ; mov rcx, rax ; mov rsi, rax ; call count ; mov rax, rsi ;
/// add rsp, 20h ; pop rsi ; ret`.
pub const ENTRIES: [Entry; 2] = [
    Entry {
        at: 0x4d9f3e0,
        bytes: &[
            0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x16, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc1, 0x48, 0x89, 0xc6, 0xe8, 0x2b, 0x00, 0x00, 0x00,
            0x48, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3,
        ],
    },
    Entry {
        at: 0x4e32420,
        bytes: &[
            0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x16, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc1, 0x48, 0x89, 0xc6, 0xe8, 0xeb, 0xcf, 0xf6, 0xff,
            0x48, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3,
        ],
    },
];

/// What the entry's first five bytes are.
const ENTRY_HEAD: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];

/// The alignment constant buffers are given.
pub const CBV_ALIGN: u32 = 256;

/// What `VICTORY_TITLE_CBV_ALIGN` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// Neither: the title as it is.
    Off,
    /// The six per-draw constant buffer places.
    Views,
    /// Those, and every constant allocation of the ring.
    All,
}

/// `256`/`views`/`1`/`on` → [`Align::Views`], `all` → [`Align::All`];
/// `0`/`off`/`16` → [`Align::Off`]. `None` for anything else.
pub fn parse_align(spec: &str) -> Option<Align> {
    match spec.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "16" => Some(Align::Off),
        "1" | "on" | "256" | "views" => Some(Align::Views),
        "all" => Some(Align::All),
        _ => None,
    }
}

/// `VICTORY_TITLE_RING_PAGES=<n>`, 32 to 256 pages of 256 KiB. `None` for
/// anything else.
pub fn parse_pages(spec: &str) -> Option<u32> {
    spec.trim().parse::<u32>().ok().filter(|n| (32..=256).contains(n))
}

/// The bytes at `window` with its immediate replaced by `value`.
pub fn with_immediate(site: &Immediate, value: u32) -> Vec<u8> {
    let mut out = site.bytes.to_vec();
    out[site.imm..site.imm + 4].copy_from_slice(&value.to_le_bytes());
    out
}

/// The code at `stub` for the entry at `at`: alignment raised to
/// [`CBV_ALIGN`], the entry's first two instructions, back to `at + 5`.
/// The flags are clobbered: dead at a function's entry.
#[cfg(windows)]
fn entry_stub(at: usize, stub: usize) -> Option<Vec<u8>> {
    let a = CBV_ALIGN.to_le_bytes();
    let mut out = vec![0x41, 0x81, 0xf8, a[0], a[1], a[2], a[3]]; // cmp r8d, 256
    out.extend([0x73, 0x06]); // jae past the mov
    out.extend([0x41, 0xb8, a[0], a[1], a[2], a[3]]); // mov r8d, 256
    out.extend(ENTRY_HEAD); // push rsi ; sub rsp, 20h
    let back = crate::console_insn::jump(stub + out.len(), at + ENTRY_HEAD.len())?;
    out.extend(back);
    Some(out)
}

/// What became of a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    /// Its bytes are not the ones expected: left alone.
    Differs,
    /// Outside the image, no room for code near it, or Windows refused.
    Failed(&'static str),
}

/// Writes `code` at `at` (title code, made writable for it and put back).
///
/// # Safety
/// `at..at + code.len()` is mapped code no thread runs yet.
#[cfg(windows)]
pub(crate) unsafe fn write_code(at: usize, code: &[u8]) -> Result<(), &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut old = 0;
    // SAFETY: as the caller says.
    unsafe {
        if VirtualProtect(at as *const _, code.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return Err("Windows would not make it writable");
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, code.len());
        VirtualProtect(at as *const _, code.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const _, code.len());
    }
    Ok(())
}

/// The title's bytes at `offset` of the image, if they are `bytes`.
///
/// # Safety
/// The image of `size` bytes at `base` is mapped.
#[cfg(windows)]
pub(crate) unsafe fn matches(base: usize, size: usize, offset: usize, bytes: &[u8]) -> Result<bool, &'static str> {
    if offset.checked_add(bytes.len()).is_none_or(|end| end > size) {
        return Err("outside the image");
    }
    // SAFETY: inside the mapped image (checked above).
    Ok(unsafe { std::slice::from_raw_parts((base + offset) as *const u8, bytes.len()) } == bytes)
}

/// Sets the immediate of each of `sites` in the image of `size` bytes at
/// `base` to `value`. What became of each, said in the log too as `what`.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply_immediates(base: usize, size: usize, sites: &[Immediate], value: u32, what: &str) -> Vec<Patched> {
    sites
        .iter()
        .map(|site| {
            // SAFETY: as the caller says.
            let done = match unsafe { matches(base, size, site.window, site.bytes) } {
                Err(why) => Patched::Failed(why),
                Ok(false) => Patched::Differs,
                Ok(true) => {
                    let code = &with_immediate(site, value)[site.imm..site.imm + 4];
                    // SAFETY: the immediate's 4 bytes, inside the window just compared.
                    match unsafe { write_code(base + site.window + site.imm, code) } {
                        Ok(()) => Patched::Done,
                        Err(why) => Patched::Failed(why),
                    }
                }
            };
            log(what, site.window, done);
            done
        })
        .collect()
}

/// Raises the alignment each of `entries` is asked for to [`CBV_ALIGN`].
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply_entries(base: usize, size: usize, entries: &[Entry]) -> Vec<Patched> {
    let mut room: Option<(usize, usize)> = None;
    entries
        .iter()
        .map(|entry| {
            let done = (|| {
                if !entry.bytes.starts_with(&ENTRY_HEAD) {
                    return Patched::Failed("not an entry of the expected form");
                }
                // SAFETY: as the caller says.
                match unsafe { matches(base, size, entry.at, entry.bytes) } {
                    Err(why) => return Patched::Failed(why),
                    Ok(false) => return Patched::Differs,
                    Ok(true) => {}
                }
                let at = base + entry.at;
                if room.is_none() {
                    room = crate::console_insn::near(at).map(|place| (place, 0));
                }
                let Some((place, used)) = room.as_mut() else {
                    return Patched::Failed("no room for code near the title's");
                };
                let stub = *place + *used;
                let (Some(body), Some(jump)) = (entry_stub(at, stub), crate::console_insn::jump(at, stub)) else {
                    return Patched::Failed("out of reach");
                };
                if *used + body.len() > crate::console_insn::STUBS_LEN {
                    return Patched::Failed("no room for code near the title's");
                }
                // SAFETY: our own code memory, which nothing runs yet; then the
                // entry's first five bytes (two whole instructions, compared).
                unsafe {
                    std::ptr::copy_nonoverlapping(body.as_ptr(), stub as *mut u8, body.len());
                    if let Err(why) = write_code(at, &jump) {
                        return Patched::Failed(why);
                    }
                }
                *used += body.len().next_multiple_of(16);
                Patched::Done
            })();
            log("constant allocation entry (alignment at least 256)", entry.at, done);
            done
        })
        .collect()
}

#[cfg(windows)]
fn log(what: &str, offset: usize, done: Patched) {
    let site = format_args!("{offset:#x}");
    match done {
        Patched::Done => tracing::info!(%site, "constant ring: the title's {what} at title+site patched"),
        Patched::Differs => tracing::warn!(%site, "constant ring: {what} not patched, the title's bytes there are not the ones expected (another build?)"),
        Patched::Failed(why) => tracing::warn!(%site, why, "constant ring: {what} not patched"),
    }
}

/// Reads the switches and applies what they ask for, saying what was done.
///
/// # Safety
/// The image of `size` bytes at `base` stays mapped and no thread runs its
/// code yet.
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    let count = |done: &[Patched]| done.iter().filter(|d| **d == Patched::Done).count();
    if let Ok(spec) = std::env::var("VICTORY_TITLE_CBV_ALIGN") {
        match parse_align(&spec) {
            None => eprintln!("VIctory: VICTORY_TITLE_CBV_ALIGN={spec}: expected 256 (or views), all, or 0"),
            Some(Align::Off) => {}
            Some(align) => {
                // SAFETY: as the caller says.
                let views = unsafe { apply_immediates(base, size, &VIEWS, CBV_ALIGN, "per-draw constant buffer allocation (16 -> 256 bytes)") };
                let entries = if align == Align::All {
                    // SAFETY: as the caller says.
                    unsafe { apply_entries(base, size, &ENTRIES) }
                } else {
                    Vec::new()
                };
                let (v, e) = (count(&views), count(&entries));
                println!(
                    "constant ring: constant buffers on {CBV_ALIGN} bytes: {v} of {} per-draw places{}",
                    VIEWS.len(),
                    if align == Align::All { format!(", {e} of {} allocation entries", ENTRIES.len()) } else { String::new() }
                );
                tracing::info!(views = v, entries = e, ?align, "constant ring: the title's constant buffers on 256 bytes (VICTORY_TITLE_CBV_ALIGN)");
            }
        }
    }
    if let Ok(spec) = std::env::var("VICTORY_TITLE_RING_PAGES") {
        match parse_pages(&spec) {
            None => eprintln!("VIctory: VICTORY_TITLE_RING_PAGES={spec}: expected 32 to 256 pages of 256 KiB"),
            Some(pages) => {
                // SAFETY: as the caller says.
                let done = unsafe { apply_immediates(base, size, std::slice::from_ref(&PAGES), pages, "constant ring page count") };
                let mib = pages / 4;
                if count(&done) == 1 {
                    println!("constant ring: {pages} pages of 256 KiB ({mib} MiB, the title's own 8 MiB)");
                    tracing::info!(pages, mib, "constant ring: the title's ring made bigger (VICTORY_TITLE_RING_PAGES)");
                } else {
                    println!("constant ring: page count not patched (another build of the title?)");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches() {
        assert_eq!(parse_align("256"), Some(Align::Views));
        assert_eq!(parse_align(" Views "), Some(Align::Views));
        assert_eq!(parse_align("1"), Some(Align::Views));
        assert_eq!(parse_align("all"), Some(Align::All));
        assert_eq!(parse_align("0"), Some(Align::Off));
        assert_eq!(parse_align("off"), Some(Align::Off));
        assert_eq!(parse_align("16"), Some(Align::Off));
        assert_eq!(parse_align("512"), None);
        assert_eq!(parse_pages("64"), Some(64));
        assert_eq!(parse_pages("32"), Some(32));
        assert_eq!(parse_pages("16"), None);
        assert_eq!(parse_pages("257"), None);
        assert_eq!(parse_pages("lots"), None);
    }

    /// Each window is `mov r8d, 10h`, then the call of the ring's constant
    /// allocation (+0x4d9f3e0 for graphics, +0x4e32420 for compute) ends it.
    #[test]
    fn the_sites_ask_for_16_bytes_then_allocate() {
        // Graphics, graphics, graphics, compute, compute, compute.
        let targets = [ENTRIES[0].at, ENTRIES[0].at, ENTRIES[0].at, ENTRIES[1].at, ENTRIES[1].at, ENTRIES[1].at];
        for (site, wanted) in VIEWS.iter().zip(targets) {
            assert_eq!(&site.bytes[..6], &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00]);
            assert_eq!(site.imm, 2);
            let n = site.bytes.len();
            assert_eq!(site.bytes[n - 5], 0xe8, "{:#x}", site.window);
            let rel = i32::from_le_bytes(site.bytes[n - 4..].try_into().unwrap());
            let target = (site.window + n) as i64 + i64::from(rel);
            assert_eq!(target, wanted as i64, "{:#x}", site.window);
        }
        let patched = with_immediate(&VIEWS[0], CBV_ALIGN);
        assert_eq!(&patched[..6], &[0x41, 0xb8, 0x00, 0x01, 0x00, 0x00]);
        assert_eq!(&patched[6..], &VIEWS[0].bytes[6..]);
        // The page count: mov r14d, 20h between the two others.
        assert_eq!(&PAGES.bytes[PAGES.imm - 2..PAGES.imm + 4], &[0x41, 0xbe, 0x20, 0, 0, 0]);
        assert_eq!(&with_immediate(&PAGES, 64)[PAGES.imm..PAGES.imm + 4], &[64, 0, 0, 0]);
        for entry in &ENTRIES {
            assert!(entry.bytes.starts_with(&ENTRY_HEAD));
            // call +0x4d9f400 / +0x4e32440: the allocation itself, 0x20 on.
            let rel = i32::from_le_bytes(entry.bytes[6..10].try_into().unwrap());
            assert_eq!(entry.at as i64 + 10 + i64::from(rel), entry.at as i64 + 0x20);
        }
    }

    #[cfg(windows)]
    #[test]
    fn alignment_raised_and_others_left_alone() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: fresh memory of our own, written and run inside it.
        unsafe {
            let place = VirtualAlloc(std::ptr::null(), 0x10000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!place.is_null());
            let put = |at: usize, bytes: &[u8]| std::ptr::copy_nonoverlapping(bytes.as_ptr(), place.add(at), bytes.len());
            // An immediate site: mov r8d, 10h ; mov eax, r8d ; ret.
            let imm_fn: &[u8] = &[0x41, 0xb8, 0x10, 0x00, 0x00, 0x00, 0x44, 0x89, 0xc0, 0xc3];
            put(0x100, imm_fn);
            put(0x200, imm_fn);
            let mut other = imm_fn.to_vec();
            other[2] = 0x20;
            put(0x300, &other);
            let sites = [
                Immediate { window: 0x100, imm: 2, bytes: imm_fn },
                Immediate { window: 0x300, imm: 2, bytes: imm_fn },
                Immediate { window: 0xfffc, imm: 2, bytes: imm_fn },
            ];
            let done = apply_immediates(place as usize, 0x10000, &sites, CBV_ALIGN, "test");
            assert_eq!(done[..2], [Patched::Done, Patched::Differs]);
            assert!(matches!(done[2], Patched::Failed(_)));
            let f: extern "system" fn() -> u32 = std::mem::transmute(place.add(0x100));
            assert_eq!(f(), 256);
            let f: extern "system" fn() -> u32 = std::mem::transmute(place.add(0x200));
            assert_eq!(f(), 16, "not a site: as it was");
            let f: extern "system" fn() -> u32 = std::mem::transmute(place.add(0x300));
            assert_eq!(f(), 32, "bytes differ: as it was");

            // An entry: push rsi ; sub rsp, 20h ; mov eax, r8d ; add rsp, 20h ; pop rsi ; ret.
            let entry_fn: &[u8] = &[0x56, 0x48, 0x83, 0xec, 0x20, 0x44, 0x89, 0xc0, 0x48, 0x83, 0xc4, 0x20, 0x5e, 0xc3];
            put(0x400, entry_fn);
            let mut wrong = entry_fn.to_vec();
            wrong[4] = 0x28;
            put(0x500, &wrong);
            let entries = [Entry { at: 0x400, bytes: entry_fn }, Entry { at: 0x500, bytes: entry_fn }];
            let done = apply_entries(place as usize, 0x10000, &entries);
            assert_eq!(done, [Patched::Done, Patched::Differs]);
            let f: extern "system" fn(u64, u64, u32) -> u32 = std::mem::transmute(place.add(0x400));
            assert_eq!(f(0, 0, 16), 256);
            assert_eq!(f(0, 0, 1), 256);
            assert_eq!(f(0, 0, 256), 256);
            assert_eq!(f(0, 0, 0x1000), 0x1000, "larger alignments are kept");
            assert_eq!(std::slice::from_raw_parts(place.add(0x500), wrong.len()), &wrong[..]);
            VirtualFree(place.cast(), 0, MEM_RELEASE);
        }
    }
}
