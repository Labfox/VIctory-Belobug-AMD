//! The title's streaming as its own counters say (`VICTORY_TITLE_STREAM_PROBE`,
//! on unless `0`): a line every 5 s, from looks at its globals 20 times a
//! second. Reads only; nothing of the title is changed.
//!
//! What the title does (game_scarlett_master.exe 1.0.2.1, image offsets):
//!
//! - **Texture levels.** The main thread makes a job list each frame of the
//!   levels it wants raised or lowered (+0x1b2bc0, +0x43c50a0): at most 512
//!   changes, 128 new textures and 1,024 pages of 64 KiB a list outside
//!   loading screens (+0x3bdd9b0), out of 64 lists (+0x3bddca0, pool at
//!   +0x92a7f50), and only while the levels' pool stays under its limit
//!   (+0x221c0c0: bytes in use +0x98d26d8 against +0x9c3e060, a constant of
//!   6,236 MB set at +0x2479690 for every console but the Series S, which
//!   gets 3,977; the peak at +0x75ddb98; over it, +0x98d26d0 is set and the
//!   list is dropped). The render thread's end of frame (+0x4fd22d0) issues
//!   the lists in order (+0x9c3d808): a list made in a frame that lowered a
//!   level waits two frames (+0x88 of the list against the frame count
//!   +0xa9437ac), and the first list one of whose textures has pages that a
//!   batch not yet seen done writes stops the issuing for the frame
//!   (+0x4fd26e0, the busy marks of +0x71bfab0, cleared when the title finds
//!   the batch done). Issued lists (+0x9c3d818) are retired when their batch
//!   is (+0x121f20), those that lowered a level two frames later
//!   (+0x9c3d828), and go back to the free ones (+0x9c3e110).
//! - **The batch ring.** Sixteen DirectStorage queues, each with a status
//!   array of one entry (+0x28cb7d0): a batch per queue, up to sixteen in
//!   flight (so the arrays' capacity of 1 serializes nothing), and at most
//!   512 MB in flight or reserved (+0x4f2a440: +0x9c3e078 submitted,
//!   +0x78f6970 reserved, +0x78f6968 request slots). +0x9c3e0a8 counts the
//!   batches begun, +0x9c3e0a0 the ones retired (found done by a poll, which
//!   the title makes when it begins a batch scope or retires its lists: no
//!   thread waits for a batch's completion but those that ask to).
//!
//! The line: the title's frames a second; the pool's use, peak and limit and
//! how often the over-limit mark was seen set; the ring's batches begun and
//! retired a second, the most in flight and the most bytes in flight or
//! reserved; the job lists waiting, issued, waiting to be let go and free;
//! and how often the first waiting list was due (its frame passed) yet still
//! the first at the next look with frames gone by: the issuing held up (by a
//! batch not seen done, or the ring's lock or budget).
//!
//! Each global is found through an instruction of the title that names it
//! (its bytes compared, its displacement checked); another build of the
//! title, and the probe stays off and says so.

use std::time::{Duration, Instant};

/// An instruction that addresses a global RIP-relative: its offset in the
/// image, its bytes, where its displacement lies in them, and the global's
/// offset it names.
pub(crate) struct Site {
    pub(crate) at: usize,
    pub(crate) bytes: &'static [u8],
    pub(crate) disp: usize,
    pub(crate) global: usize,
}

impl Site {
    /// The global's offset as the bytes say: the next instruction's offset
    /// plus the displacement.
    pub(crate) fn target(&self) -> Option<usize> {
        let disp = i32::from_le_bytes(self.bytes.get(self.disp..self.disp + 4)?.try_into().ok()?);
        usize::try_from((self.at + self.bytes.len()) as i64 + i64::from(disp)).ok()
    }
}

// The globals (image offsets).
const POOL_USED: usize = 0x98d_26d8;
const POOL_LIMIT: usize = 0x9c3_e060;
const POOL_PEAK: usize = 0x75d_db98;
const POOL_OVER: usize = 0x98d_26d0;
pub(crate) const RING_SUBMITTED: usize = 0x9c3_e078;
pub(crate) const RING_RESERVED: usize = 0x78f_6970;
pub(crate) const RING_SLOTS: usize = 0x78f_6968;
pub(crate) const RING_RETIRED: usize = 0x9c3_e0a0;
const RING_BEGUN: usize = 0x9c3_e0a8;
const LISTS_FREE: usize = 0x9c3_e110;
pub(crate) const LISTS_WAITING: usize = 0x9c3_d808;
pub(crate) const LISTS_ISSUED: usize = 0x9c3_d818;
const LISTS_RETIRING: usize = 0x9c3_d828;
pub(crate) const FRAME: usize = 0xa94_37ac;
const LIST_POOL: usize = 0x92a_7f50;

/// The job lists: 64 of 0x98 bytes; the next at +0, the frame a list is due
/// at +0x88.
pub(crate) const LISTS: usize = 64;
const LIST_BYTES: usize = 0x98;
pub(crate) const LIST_DUE: usize = 0x88;

const SITES: [Site; 15] = [
    // +0x221c0c0 (the pool's reserve): add rsi, [used] ; mov rax, [limit] ;
    // cmp [peak], rsi ; mov byte [over], 1.
    Site { at: 0x221_c0d5, bytes: &[0x48, 0x03, 0x35, 0xfc, 0x65, 0x6b, 0x07], disp: 3, global: POOL_USED },
    Site { at: 0x221_c0dc, bytes: &[0x48, 0x8b, 0x05, 0x7d, 0x1f, 0xa2, 0x07], disp: 3, global: POOL_LIMIT },
    Site { at: 0x221_c0ef, bytes: &[0x48, 0x39, 0x35, 0xa2, 0x1a, 0x3c, 0x05], disp: 3, global: POOL_PEAK },
    Site { at: 0x221_c101, bytes: &[0xc6, 0x05, 0xc8, 0x65, 0x6b, 0x07, 0x01], disp: 2, global: POOL_OVER },
    // +0x4f2a440 (the ring's budget): mov rax, [submitted] ; mov rdx,
    // [reserved] ; lock add [slots], edi.
    Site { at: 0x4f2_a45d, bytes: &[0x48, 0x8b, 0x05, 0x14, 0x3c, 0xd1, 0x04], disp: 3, global: RING_SUBMITTED },
    Site { at: 0x4f2_a476, bytes: &[0x48, 0x8b, 0x15, 0xf3, 0xc4, 0x9c, 0x02], disp: 3, global: RING_RESERVED },
    Site { at: 0x4f2_a48c, bytes: &[0xf0, 0x01, 0x3d, 0xd5, 0xc4, 0x9c, 0x02], disp: 3, global: RING_SLOTS },
    // +0x65c0 (retire): mov rax, [retired] ; +0x1940c0: mov rax, [begun].
    Site { at: 0x65f4, bytes: &[0x48, 0x8b, 0x05, 0xa5, 0x7a, 0xc3, 0x09], disp: 3, global: RING_RETIRED },
    Site { at: 0x194_0c0, bytes: &[0x48, 0x8b, 0x05, 0xe1, 0x9f, 0xaa, 0x09], disp: 3, global: RING_BEGUN },
    // +0x20cf700 (a free list taken): mov rsi, [free].
    Site { at: 0x20c_f715, bytes: &[0x48, 0x8b, 0x35, 0xf4, 0xe9, 0xb6, 0x07], disp: 3, global: LISTS_FREE },
    // +0x4fd22d0 (the issuing), its end: mov rax, [issued] ; or rax,
    // [waiting] ; cmp qword [retiring], 0. (Not its start, which
    // `VICTORY_TITLE_PUMP_RETIRE` changes.)
    Site { at: 0x4fd_25aa, bytes: &[0x48, 0x8b, 0x05, 0x67, 0xb2, 0xc6, 0x04], disp: 3, global: LISTS_ISSUED },
    Site { at: 0x4fd_25b1, bytes: &[0x48, 0x0b, 0x05, 0x50, 0xb2, 0xc6, 0x04], disp: 3, global: LISTS_WAITING },
    Site { at: 0x4fd_25bc, bytes: &[0x48, 0x83, 0x3d, 0x64, 0xb2, 0xc6, 0x04, 0x00], disp: 3, global: LISTS_RETIRING },
    // The same, its frame test: mov ecx, [frame].
    Site { at: 0x4fd_2321, bytes: &[0x8b, 0x0d, 0x85, 0x14, 0x97, 0x05], disp: 2, global: FRAME },
    // +0x3bddca0 (the lists made): mov [pool], rax.
    Site { at: 0x3bd_e1ab, bytes: &[0x48, 0x89, 0x05, 0x9e, 0x9d, 0x6c, 0x05], disp: 3, global: LIST_POOL },
];

/// `n` bytes at `address` of our own process, if they can be read.
fn peek(address: usize, n: usize) -> Option<u64> {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if n > 8 || address == 0 {
        return None;
    }
    let mut value = [0u8; 8];
    // SAFETY: the kernel copies at most eight bytes into `value`, and fails
    // where there is nothing to read.
    let ok = unsafe {
        ReadProcessMemory(GetCurrentProcess(), address as *const _, value.as_mut_ptr().cast(), n, std::ptr::null_mut())
    };
    (ok != 0).then(|| u64::from_le_bytes(value))
}

/// Whether every site's bytes are the title's (the first that is not, if one).
fn verify(base: usize) -> Result<(), usize> {
    for site in SITES.iter().chain(&crate::title_pump::SITES) {
        let same = site.bytes.iter().enumerate().all(|(i, &b)| peek(base + site.at + i, 1) == Some(u64::from(b)));
        if !same || site.target() != Some(site.global) {
            return Err(site.at);
        }
    }
    Ok(())
}

/// One look.
#[derive(Clone, Copy, Default)]
struct Look {
    frame: u64,
    used: u64,
    limit: u64,
    peak: u64,
    over: bool,
    in_flight: i64,
    reserved: i64,
    begun: u64,
    retired: u64,
    waiting: Option<usize>,
    issued: Option<usize>,
    retiring: Option<usize>,
    free: Option<usize>,
    /// The first waiting list and the frame it is due at.
    first: u64,
    first_due: u64,
}

/// The lists of the chain at `head`, if every one lies in the pool at `pool`
/// (racy reads: a list moved meanwhile ends the walk as unknown).
fn chain(head: u64, pool: u64) -> Option<usize> {
    let mut at = head;
    for n in 0..=LISTS {
        if at == 0 {
            return Some(n);
        }
        let offset = at.checked_sub(pool)? as usize;
        if offset >= LISTS * LIST_BYTES || !offset.is_multiple_of(LIST_BYTES) {
            return None;
        }
        at = peek(at as usize, 8)?;
    }
    None
}

fn look(base: usize) -> Option<Look> {
    let g = |offset: usize, n: usize| peek(base + offset, n);
    let pool = g(LIST_POOL, 8)?;
    let first = g(LISTS_WAITING, 8)?;
    Some(Look {
        frame: g(FRAME, 4)?,
        used: g(POOL_USED, 8)?,
        limit: g(POOL_LIMIT, 8)?,
        peak: g(POOL_PEAK, 8)?,
        over: g(POOL_OVER, 1)? != 0,
        in_flight: g(RING_SUBMITTED, 8)? as i64,
        reserved: g(RING_RESERVED, 8)? as i64,
        begun: g(RING_BEGUN, 8)?,
        retired: g(RING_RETIRED, 8)?,
        waiting: chain(first, pool),
        issued: g(LISTS_ISSUED, 8).and_then(|h| chain(h, pool)),
        retiring: g(LISTS_RETIRING, 8).and_then(|h| chain(h, pool)),
        free: g(LISTS_FREE, 8).and_then(|h| chain(h, pool)),
        first,
        first_due: if first == 0 { 0 } else { peek(first as usize + LIST_DUE, 4).unwrap_or(0) },
    })
}

/// What the looks of a window add up to.
#[derive(Default)]
struct Window {
    looks: u64,
    over: u64,
    near_limit: u64,
    max_used: u64,
    max_out: u64,
    max_bytes: i64,
    waiting: (u64, usize),
    issued: (u64, usize),
    retiring: u64,
    min_free: Option<usize>,
    /// Looks at which the first waiting list was due at the look before and
    /// still first, frames having gone by; those frames; looks at which it
    /// was not due yet.
    held: u64,
    held_frames: u64,
    not_due: u64,
}

impl Window {
    fn add(&mut self, now: &Look, before: Option<&Look>) {
        self.looks += 1;
        self.over += u64::from(now.over);
        self.near_limit += u64::from(now.limit > 0 && now.used * 100 >= now.limit * 98);
        self.max_used = self.max_used.max(now.used);
        self.max_out = self.max_out.max(now.begun.saturating_sub(now.retired));
        self.max_bytes = self.max_bytes.max(now.in_flight + now.reserved);
        if let Some(n) = now.waiting {
            self.waiting.0 += n as u64;
            self.waiting.1 = self.waiting.1.max(n);
        }
        if let Some(n) = now.issued {
            self.issued.0 += n as u64;
            self.issued.1 = self.issued.1.max(n);
        }
        self.retiring += now.retiring.unwrap_or(0) as u64;
        if let Some(n) = now.free {
            self.min_free = Some(self.min_free.map_or(n, |m| m.min(n)));
        }
        if now.first != 0 {
            if now.frame < now.first_due {
                self.not_due += 1;
            } else if let Some(before) = before
                && before.first == now.first
                && before.frame >= before.first_due
                && now.frame > before.frame
            {
                self.held += 1;
                self.held_frames += now.frame - before.frame;
            }
        }
    }

    /// What the line says, as rows for the overlay's menu.
    fn publish(&self, start: &Look, end: &Look, seconds: f64) {
        let mb = |b: u64| b >> 20;
        let share = |n: u64| n as f64 * 100.0 / self.looks.max(1) as f64;
        let mean = |sum: u64| sum as f64 / self.looks.max(1) as f64;
        let rows = vec![
            ("Title frames".to_owned(), format!("{:.1} a second", end.frame.wrapping_sub(start.frame) as f64 / seconds)),
            (
                "Texture level pool".to_owned(),
                format!("{} MB in use (most {}, peak {}) of {} MB", mb(end.used), mb(self.max_used), mb(end.peak), mb(end.limit)),
            ),
            (
                "Over the limit".to_owned(),
                format!("mark set at {:.0}% of looks, within 2% at {:.0}%", share(self.over), share(self.near_limit)),
            ),
            (
                "Batch ring".to_owned(),
                format!(
                    "{:.1} begun/s, {:.1} retired/s, at most {} in flight, {} MB in flight or reserved",
                    end.begun.wrapping_sub(start.begun) as f64 / seconds,
                    end.retired.wrapping_sub(start.retired) as f64 / seconds,
                    self.max_out,
                    self.max_bytes.max(0) as u64 >> 20
                ),
            ),
            (
                "Job lists".to_owned(),
                format!(
                    "{:.1} waiting (most {}), {:.1} issued (most {}), {:.1} to let go, at least {} free of 64",
                    mean(self.waiting.0),
                    self.waiting.1,
                    mean(self.issued.0),
                    self.issued.1,
                    mean(self.retiring),
                    self.min_free.map_or_else(|| "?".to_string(), |n| n.to_string())
                ),
            ),
            (
                "First list".to_owned(),
                format!(
                    "due yet held at {:.0}% of looks ({} frames), not due yet at {:.0}%",
                    share(self.held),
                    self.held_frames,
                    share(self.not_due)
                ),
            ),
        ];
        victory_gpu::overlay::feed::publish("Title streaming (VICTORY_TITLE_STREAM_PROBE)", rows);
    }

    fn line(&self, start: &Look, end: &Look, seconds: f64) {
        let mb = |b: u64| b >> 20;
        let share = |n: u64| n as f64 * 100.0 / self.looks.max(1) as f64;
        let mean = |sum: u64| sum as f64 / self.looks.max(1) as f64;
        tracing::info!(
            "title streaming (VICTORY_TITLE_STREAM_PROBE): {:.1} title frames/s; texture level pool {} MB in use (most {}, peak {}) of {} MB, \
             over-limit mark set at {:.0}% of looks, within 2% of the limit at {:.0}%; batch ring {:.1} batches begun/s and {:.1} retired/s, \
             at most {} in flight, at most {} MB in flight or reserved (limit 512); job lists: {:.1} waiting (most {}), {:.1} issued (most {}), \
             {:.1} to let go, at least {} free of 64; the first waiting list due yet held at {:.0}% of looks ({} frames), not due yet at {:.0}%",
            end.frame.wrapping_sub(start.frame) as f64 / seconds,
            mb(end.used),
            mb(self.max_used),
            mb(end.peak),
            mb(end.limit),
            share(self.over),
            share(self.near_limit),
            end.begun.wrapping_sub(start.begun) as f64 / seconds,
            end.retired.wrapping_sub(start.retired) as f64 / seconds,
            self.max_out,
            self.max_bytes.max(0) as u64 >> 20,
            mean(self.waiting.0),
            self.waiting.1,
            mean(self.issued.0),
            self.issued.1,
            mean(self.retiring),
            self.min_free.map_or_else(|| "?".to_string(), |n| n.to_string()),
            share(self.held),
            self.held_frames,
            share(self.not_due),
        );
    }
}

/// Starts the probe for the image at `base`, unless switched off.
pub(crate) fn start(base: usize) {
    // On unless `0`, as `victory_gpu::toggled!` switches are (whose A/B
    // half is the GPU crate's own).
    if base == 0 || std::env::var_os("VICTORY_TITLE_STREAM_PROBE").is_some_and(|v| v == "0") {
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-title-stream".into()).spawn(move || run(base));
    });
}

fn run(base: usize) {
    if let Err(at) = verify(base) {
        tracing::info!(
            site = format_args!("{at:#x}"),
            "title streaming probe off: the title's bytes there are not the ones expected (another build?)"
        );
        return;
    }
    // Until the title has made its lists (its streaming started).
    let mut start = loop {
        std::thread::sleep(Duration::from_secs(1));
        if let Some(look) = look(base).filter(|l| l.limit != 0 && peek(base + LIST_POOL, 8).is_some_and(|p| p != 0)) {
            break look;
        }
    };
    let mut began = Instant::now();
    let mut window = Window::default();
    let mut before: Option<Look> = None;
    let mut published = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let Some(now) = look(base) else { continue };
        window.add(&now, before.as_ref());
        before = Some(now);
        let seconds = began.elapsed().as_secs_f64();
        // The overlay's menu: the window so far, every second.
        if published.elapsed() >= Duration::from_secs(1) && seconds >= 0.5 {
            window.publish(&start, &now, seconds);
            published = Instant::now();
        }
        if seconds >= 5.0 {
            // Said while the title streams or wants to (quiet in menus).
            if now.begun != start.begun || now.waiting.is_some_and(|n| n > 0) {
                window.line(&start, &now, seconds);
                if let Some(pump) = crate::title_pump::line() {
                    tracing::info!("title pump (VICTORY_TITLE_PUMP_POLL, VICTORY_TITLE_PUMP_WHY): {pump}");
                }
            }
            start = now;
            began = Instant::now();
            window = Window::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_site_names_its_global() {
        for site in &SITES {
            assert_eq!(site.target(), Some(site.global), "{:#x}", site.at);
        }
    }

    #[test]
    fn chains_are_walked_in_the_pool_only() {
        // Three lists in a pool of ours: 0 -> 2 -> 1 -> end.
        let mut pool = vec![0u8; LISTS * LIST_BYTES];
        let base = pool.as_mut_ptr() as u64;
        let at = |i: usize| base + (i * LIST_BYTES) as u64;
        pool[..8].copy_from_slice(&at(2).to_le_bytes());
        pool[2 * LIST_BYTES..2 * LIST_BYTES + 8].copy_from_slice(&at(1).to_le_bytes());
        assert_eq!(chain(at(0), base), Some(3));
        assert_eq!(chain(0, base), Some(0));
        // Off the pool, or not on a list's start: unknown.
        assert_eq!(chain(at(0) + 8, base), None);
        assert_eq!(chain(base + (LISTS * LIST_BYTES) as u64, base), None);
        // A loop: unknown.
        pool[LIST_BYTES..LIST_BYTES + 8].copy_from_slice(&at(0).to_le_bytes());
        assert_eq!(chain(at(0), base), None);
    }

    #[test]
    fn a_due_first_list_that_stays_is_held() {
        let mut w = Window::default();
        let a = Look { frame: 10, first: 0x1000, first_due: 9, ..Look::default() };
        let b = Look { frame: 12, ..a };
        let c = Look { frame: 13, first: 0x2000, first_due: 20, ..a };
        w.add(&a, None);
        w.add(&b, Some(&a));
        w.add(&c, Some(&b));
        assert_eq!((w.held, w.held_frames, w.not_due), (1, 2, 1));
    }
}
