//! Host memory for the textures the title fills, and for their staging
//! buffers, cut from blocks made once.
//!
//! Each such texture had an allocation of its own and its staging buffer
//! another. On an RX 7900 XTX an allocation takes about 310 microseconds
//! whatever its size, on one thread (`texture::allocation_costs`), and a
//! texture cut from a block 6: the pass that makes the textures shaders
//! pick by index (`draw.rs` `heap_textures`) got through 350-500 of the
//! 24,000 queued when the world loads in each of its 250 ms turns, some
//! forty seconds of a world without its textures.
//! `VICTORY_TEXTURE_POOL=0` makes every one an allocation of its own again.
//!
//! A piece given back is used again only two seconds later (nothing the card
//! was told before that is still running: Windows resets a card that takes
//! that long over one submission), and by then no list names it (the owners' rule, as for allocations of their own): a
//! texture's piece comes back when the last reference to the host texture
//! goes (an object of ours the texture holds says so), a staging buffer's
//! when the last list that recorded its copy is reset.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Bytes of a block; pieces of more than half of one are not pooled (with
/// blocks made ahead, [`ahead`]: of more than one). Blocks of staging
/// buffers are always this; blocks of textures [`block`].
const BLOCK: u64 = 64 << 20;

/// Bytes of a block of textures (`VICTORY_POOL_BLOCK_MB`: 32; 16 or 64).
///
/// 32 since play-20261128-014226: blocks of 64 MiB held 1,564 MB of holes
/// in 3,968 MB, 1,288 MB of them in blocks under half full, at 94 % of the
/// budget; with 32 and the evacuation (`play.ps1 -Memory`) the same play
/// stood at about 90 %. Textures of more than a block have memory of their
/// own, and a dozen blocks made ahead are half the bytes.
///
/// A block goes back to the system only once its last texture went. In
/// session play-20261127-165235 78 blocks (4,992 MB) held 2,307 MB of
/// textures: 2,556 MB of holes, 2,300 MB of them in blocks under half full,
/// and in five minutes over the policy's line no block was given back. A
/// texture that lives long holds its whole block; in a smaller block it
/// holds less (`tests::smaller_blocks_leave_fewer_holes` models it).
/// Textures larger than a block ([`ahead`] on) have memory of their own.
pub(crate) fn block() -> u64 {
    static SIZE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| block_for(std::env::var("VICTORY_POOL_BLOCK_MB").ok().and_then(|v| v.trim().parse().ok())))
}

/// [`block`] for a setting in MiB: 16, 32 or 64, 32 for anything else.
fn block_for(mb: Option<u64>) -> u64 {
    match mb {
        Some(mb @ (16 | 32 | 64)) => mb << 20,
        _ => 32 << 20,
    }
}

/// [`SPARE_KEPT`] in blocks of `size`: the same bytes (4 GiB).
fn spare_kept(size: u64) -> usize {
    (SPARE_KEPT as u64 * BLOCK / size.max(1)) as usize
}
/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory: run
/// crash-1 held 5.2 GB of them.
const STAGING_KEPT: usize = 8;
/// The same with `crate::vram::trim_idle`: 14 blocks (896 MB) stood in
/// play-20261128-164643-fast-softpages for 74 MB of staging alive and what
/// rested for [`REST`] (some 85 MB uploaded a second).
const STAGING_TRIMMED: usize = 4;

/// How many empty blocks of staging buffers are kept.
fn staging_kept() -> usize {
    if crate::vram::trim_idle() { STAGING_TRIMMED } else { STAGING_KEPT }
}

/// How many are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below 85 % ([`crate::host::keep_freed`]), else [`SPARE`].
/// Asked once a second.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    // Under the commit lines (`crate::commit`): the card's memory counts
    // against the PC's commit as well, so empty blocks go whatever room the
    // card has. Under the low line two blocks of textures stay (instead of
    // up to 64, 2 GB of blocks of 32 MiB) and one of staging buffers (of 8,
    // 512 MB); under the floor none, and none is made ahead ([`Ripe::now`]).
    if crate::commit::low() {
        let pressed = crate::commit::pressed();
        let limit = if pressed { 0 } else { SPARE };
        SPARES.store(limit, Ordering::Relaxed);
        let tick = now();
        if let Ok(mut pool) = TEXTURES.try_lock() {
            pool.reclaim(tick, limit, true);
        }
        if let Ok(mut pool) = STAGING.try_lock() {
            pool.reclaim(tick, usize::from(!pressed), true);
        }
        return;
    }
    if !crate::residency::on() {
        if crate::vram::on() {
            // (`VICTORY_VRAM_POLICY`: as many as half the room left under
            // the line the policy aims for, and those past that let go now,
            // not at the pool's next allocation.)
            if let Ok(mut pool) = TEXTURES.try_lock() {
                let limit = spares_under(memory, crate::host::keep_freed(), pool.empty_blocks(), crate::vram::target_percent(), pool.size);
                SPARES.store(limit, Ordering::Relaxed);
                pool.reclaim(now(), limit, true);
            }
            return;
        }
        SPARES.store(spares(memory, crate::host::keep_freed()), Ordering::Relaxed);
        return;
    }
    // (`VICTORY_RESIDENCY=1`, codec-d/cool_fox c64fc9b4/e94d277a: fewer
    // spares while the system is short of memory, and idle blocks let go now,
    // not at the pool's next allocation.)
    let pressure = crate::residency::pressured();
    let limit = spares(memory, crate::host::keep_freed() && !pressure);
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    if let Ok(mut pool) = TEXTURES.try_lock() {
        pool.reclaim(tick, limit, true);
    }
    if let Ok(mut pool) = STAGING.try_lock() {
        let staging_limit = if crate::residency::critical_commit() {
            0
        } else if pressure {
            1
        } else {
            limit
        };
        pool.reclaim(tick, staging_limit, true);
    }
}

/// Spares are kept while both the card's own memory and its two groups
/// together are under 85 % of their budgets. The two together: on an
/// integrated GPU under vkd3d-proton the "card's own" group is a share of the
/// same PC memory as the other (RADV on a Vega 7: 5,464 MB own and 2,732 MB
/// shared of one 8 GiB limit), so the own group alone never looked full while
/// the kernel refused submissions for want of memory, with up to 64 empty
/// blocks of 64 MB kept (and 12 made ahead). A discrete card's shared group is
/// large and lightly used, so the sum changes little there.
fn spares(memory: Option<[u64; 4]>, keep: bool) -> usize {
    match memory {
        Some([budget, used, shared_budget, shared_used])
            if keep
                && u128::from(used) * 100 < u128::from(budget) * 85
                && u128::from(used + shared_used) * 100 < u128::from(budget + shared_budget) * 85 =>
        {
            SPARE_KEPT
        }
        _ => SPARE,
    }
}

/// Empty blocks kept by the room under the policy's line ([`crate::vram`]):
/// half of what lies between that line (`percent` of the budget the system
/// gives now) and what is in use without the `empty` blocks themselves, at
/// least [`SPARE`] and at most [`SPARE_KEPT`]. The budget falls by 4 GB and
/// more while the title runs (other programs take the card: 15.4 to 11.4 GB
/// in session play-20261127-022645), and 64 empty blocks are 4 GiB of it.
fn spares_under(memory: Option<[u64; 4]>, keep: bool, empty: usize, percent: u64, size: u64) -> usize {
    match memory {
        Some([budget, used, ..]) if keep && budget > 0 => {
            let line = budget / 100 * percent;
            let ours = used.saturating_sub(empty as u64 * size);
            let room = line.saturating_sub(ours);
            ((room / 2 / size.max(1)) as usize).clamp(SPARE, spare_kept(size))
        }
        _ => SPARE,
    }
}

/// Of the live textures that take one piece of 64 KiB for its placement
/// alone: how many, and the bytes they would take placed at multiples of 4
/// KiB ([`small_placement`]). Counted in diagnostics builds.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
static SMALL_AT_64K: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`SMALL_AT_64K`] for the policy's line.
pub(crate) fn small_line() -> String {
    if cfg!(feature = "diagnostics") {
        let [n, tight] = SMALL_AT_64K.each_ref().map(|s| s.load(Ordering::Relaxed));
        format!(
            "{n} textures take {} MB where 4 KiB steps would give them {} MB (VICTORY_POOL_SMALL={})",
            (n * (64 << 10)) >> 20,
            tight >> 20,
            u8::from(small_placement())
        )
    } else {
        "counted in diagnostics builds".into()
    }
}

/// Diagnostics: the bytes a texture of `d` would take placed at a multiple
/// of 4 KiB, if the host would have it there and it took `len` bytes, one
/// 64 KiB piece, for not being; 0 otherwise.
#[cfg(feature = "diagnostics")]
fn tight(device: &ID3D12Device, d: &D3D12_RESOURCE_DESC, len: u64) -> u64 {
    if len != 64 << 10 {
        return 0;
    }
    let small = D3D12_RESOURCE_DESC { Alignment: u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT), ..*d };
    // SAFETY: a plain query of a valid description.
    let info = unsafe { device.GetResourceAllocationInfo(0, &[small]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != small.Alignment { 0 } else { info.SizeInBytes }
}

/// Milliseconds until a piece given back is used again. (It was three
/// frames, a tenth of a second while the title shows a loading screen at 30
/// a second, with up to 18 submissions in the air.)
const REST: u64 = 2500;

fn now() -> u64 {
    crate::host::now_ms()
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_POOL").is_none_or(|v| v != "0"))
}

/// How many blocks of textures are made ahead, so that one has been there
/// for a while when its first piece is taken (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, and new blocks are used at once, as before).
///
/// A page fault of lists already on the card, in a texture made the same
/// tenth of a second as the first piece of a block made for it, lost the
/// device in runs n08 and n11 (2026-11-25): the title gives a slot that
/// those lists read by index a new texture. Why the card does not have the
/// new block's addresses yet is not known (n11 waited for `MakeResident`;
/// `indirect::tests::new_blocks_under_readers` never loses it). A block that
/// every submission begun before its making has left behind ([`Ripe`]) has
/// no such lists: pieces are cut from those first.
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| std::env::var("VICTORY_RIPE_BLOCKS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Submissions begun and finished ([`crate::host::submissions`]), and how
/// many blocks to make ahead (0: every block is ripe at once).
#[derive(Clone, Copy)]
struct Ripe {
    started: u64,
    finished: u64,
    ahead: usize,
}

impl Ripe {
    const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0 };

    fn now() -> Ripe {
        let (started, finished) = crate::host::submissions();
        // Not more than are kept ([`room`]): they would go and be made again.
        Ripe { started, finished, ahead: ahead().min(SPARES.load(Ordering::Relaxed)) }
    }

    fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// The free ranges of a block: start and length, never two that touch.
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]))
    }

    /// The lowest place for `len` bytes at a multiple of `align`. (The
    /// shortest free range that fits instead left as many holes in
    /// `tests::smaller_blocks_leave_fewer_holes`' model: 1.533 bytes for one
    /// of textures against 1.540.)
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size, at) = self.0.iter().find_map(|(&start, &size)| {
            let at = start.next_multiple_of(align);
            (at + len <= start + size).then_some((start, size, at))
        })?;
        self.0.remove(&start);
        if at > start {
            self.0.insert(start, at - start);
        }
        if at + len < start + size {
            self.0.insert(at + len, start + size - at - len);
        }
        Some(at)
    }

    /// The longest free range.
    fn largest(&self) -> u64 {
        self.0.values().copied().max().unwrap_or(0)
    }

    /// Gives a range back; the length of the free range it is part of then.
    fn give(&mut self, mut start: u64, mut len: u64) -> u64 {
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.0.remove(&before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.0.remove(&(start + len)) {
            len += size;
        }
        self.0.insert(start, len);
        len
    }

    fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    block: usize,
    start: u64,
    len: u64,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    since: u64,
    /// Bytes of its pieces taken and not yet free again (those resting
    /// among them).
    held: u64,
    /// No free range is longer (one may be shorter): a block it rules out is
    /// not looked through.
    hint: u64,
    /// Whether its pieces are small ones ([`SMALL`]), set by the first piece
    /// taken from it empty ([`Pool::fullest`]).
    small: Option<bool>,
}

/// Pieces of this many bytes and less are small: with [`Pool::fullest`]
/// they go to blocks of small pieces first, so that the holes big textures
/// leave are not cut up by small ones.
const SMALL: u64 = 256 << 10;

/// What a pool's blocks hold ([`Pool::usage`]), in bytes but for the counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    pub(crate) blocks: usize,
    pub(crate) empty: usize,
    /// Pieces of live textures.
    pub(crate) live: u64,
    /// Pieces given back, not yet free.
    pub(crate) resting: u64,
    /// Free in blocks that hold something: holes.
    pub(crate) holes: u64,
    /// Of those, in blocks under half full (which the policy drains).
    pub(crate) sparse_holes: u64,
    /// What new pieces take without a new block: the empty blocks and the
    /// holes in blocks at least half full.
    pub(crate) usable: u64,
    /// What goes back to the system soon without anything more let go:
    /// blocks with only resting pieces, and empty ones past the spares.
    pub(crate) pending: u64,
    /// Blocks let go since the start.
    pub(crate) released: u64,
    /// Bytes of a block.
    pub(crate) block: u64,
}

impl Usage {
    /// Bytes of all the blocks.
    pub(crate) fn bytes(&self) -> u64 {
        self.blocks as u64 * self.block
    }

    /// Bytes of the empty blocks.
    pub(crate) fn empty_bytes(&self) -> u64 {
        self.empty as u64 * self.block
    }

    /// Holes in percent of the blocks that hold something.
    pub(crate) fn fragmentation(&self) -> u64 {
        let partial = (self.blocks - self.empty) as u64 * self.block;
        (self.holes * 100).checked_div(partial).unwrap_or(0)
    }
}

struct Pool<B> {
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back, and when each may be used again.
    resting: VecDeque<(u64, Piece)>,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
    /// No new block is asked for before this time after one was refused
    /// ([`Pool::grow`]).
    retry_growth_at: u64,
    /// Blocks made ahead are made by a thread of their own ([`ripener`]),
    /// not by the taker under the pool's lock; `wants_ahead`: it is to make
    /// some now.
    grow_aside: bool,
    wants_ahead: bool,
    /// Pieces are cut from the fullest block with room, small ones from
    /// blocks of small ones first ([`fullest_first`]); otherwise from the
    /// first block with room.
    fullest: bool,
    /// Blocks let go since the start.
    released: u64,
    /// Bytes of each of its blocks ([`block`] for textures; set while it
    /// has none).
    size: u64,
}

impl<B: Clone> Pool<B> {
    const fn new(most: usize) -> Pool<B> {
        Pool::sized(most, BLOCK)
    }

    const fn sized(most: usize, size: u64) -> Pool<B> {
        Pool {
            size,
            blocks: Vec::new(),
            resting: VecDeque::new(),
            spare: 0,
            most,
            retry_growth_at: 0,
            grow_aside: false,
            wants_ahead: false,
            fullest: false,
            released: 0,
        }
    }

    /// Empty blocks it holds.
    fn empty_blocks(&self) -> usize {
        self.blocks.iter().flatten().filter(|b| b.free.whole(self.size)).count()
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    fn take(&mut self, len: u64, align: u64, now: u64, make: impl FnMut() -> Option<B>) -> Option<(Piece, B, bool)> {
        self.take_ripe(len, align, now, Ripe::ALL, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty.
    fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        // With blocks made ahead, what would be an allocation of its own (and
        // new when the card first reads it) lies in one of those too.
        if len == 0 || len > if ripe.ahead > 0 { self.size } else { self.size / 2 } {
            return None;
        }
        self.rested(now);
        let mut found = if self.fullest {
            // The fullest first: sparse blocks drain, and go once empty;
            // small pieces to blocks of small ones first, empty blocks last.
            let small = len <= SMALL;
            let mut order: Vec<(bool, bool, std::cmp::Reverse<u64>, usize)> = self
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(i, b)| {
                    let b = b.as_ref()?;
                    (ripe.is(b) && b.hint >= len).then_some((b.held == 0, b.small != Some(small), std::cmp::Reverse(b.held), i))
                })
                .collect();
            order.sort_unstable();
            order.into_iter().find_map(|(.., i)| Some((i, self.cut(i, len, align)?)))
        } else {
            (0..self.blocks.len()).find_map(|i| {
                if !self.blocks[i].as_ref().is_some_and(|b| ripe.is(b)) {
                    return None;
                }
                Some((i, self.cut(i, len, align)?))
            })
        };
        if found.is_none() && ripe.ahead > 0 {
            // The one that has been there the longest.
            let mut unripe: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| Some((b.as_ref()?.made, i))).collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.cut(i, len, align)?)));
        }
        let (i, start) = match found {
            Some(found) => found,
            None => {
                let memory = self.grow(now, &mut make)?;
                let i = self.add(memory, ripe.started);
                (i, self.cut(i, len, align)?)
            }
        };
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
                }
            }
            let empty = self.empty_blocks();
            if empty < ripe.ahead {
                if self.grow_aside {
                    // Made beside, with no lock held ([`ripener`]).
                    self.wants_ahead = true;
                } else if let Some(memory) = self.grow(now, &mut make) {
                    self.add(memory, ripe.started);
                }
            }
        }
        let block = self.blocks[i].as_mut()?;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    /// A new block from `make`, unless one was refused less than 500 ms ago
    /// (codec-d/cool_fox 08e4574d: a refused 64 MiB block is not asked for
    /// again for each small texture; the blocks there are still used).
    fn grow(&mut self, now: u64, make: &mut impl FnMut() -> Option<B>) -> Option<B> {
        if now < self.retry_growth_at {
            return None;
        }
        let block = make();
        if block.is_none() {
            self.retry_growth_at = now.saturating_add(500);
        }
        block
    }

    fn add(&mut self, memory: B, made: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        self.blocks[i] = Some(Block {
            memory,
            free: Ranges::new(self.size),
            used_to: 0,
            made,
            since: crate::host::now_ms(),
            held: 0,
            hint: self.size,
            small: None,
        });
        i
    }

    /// `len` bytes at a multiple of `align` from block `i`, if it has room.
    fn cut(&mut self, i: usize, len: u64, align: u64) -> Option<u64> {
        let block = self.blocks.get_mut(i)?.as_mut()?;
        if block.hint < len {
            return None;
        }
        match block.free.take(len, align) {
            Some(start) => {
                if block.held == 0 {
                    block.small = Some(len <= SMALL);
                }
                block.held += len;
                Some(start)
            }
            None => {
                block.hint = block.free.largest();
                None
            }
        }
    }

    fn give(&mut self, piece: Piece, now: u64) {
        self.resting.push_back((now + REST, piece));
    }

    /// Makes the pieces that rested long enough free, and lets go of empty
    /// blocks past [`SPARE`].
    fn rested(&mut self, now: u64) {
        self.reclaim(now, SPARES.load(Ordering::Relaxed), false);
    }

    /// [`Pool::rested`] with at most `limit` empty blocks kept; `sweep`: the
    /// empty blocks are looked at even if no piece came back.
    fn reclaim(&mut self, now: u64, limit: usize, sweep: bool) {
        let mut any = false;
        while let Some(&(ready, piece)) = self.resting.front()
            && ready <= now
        {
            self.resting.pop_front();
            if let Some(block) = self.blocks[piece.block].as_mut() {
                let joined = block.free.give(piece.start, piece.len);
                block.hint = block.hint.max(joined);
                block.held = block.held.saturating_sub(piece.len);
                if block.held == 0 {
                    block.small = None;
                }
                any |= block.free.whole(self.size);
            }
        }
        // (Without a piece given back too, once there is less room.)
        let most = limit.min(self.most);
        if sweep || any || most < self.spare {
            self.spare = most;
            let mut spare = 0;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(self.size)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                        self.released += 1;
                    }
                }
            }
        }
    }

    fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }

    /// Bytes of live pieces in each block (resting ones not counted), by
    /// block number; 0 for a block let go.
    fn live(&self) -> Vec<u64> {
        let mut live: Vec<u64> = self.blocks.iter().map(|b| b.as_ref().map_or(0, |b| b.held)).collect();
        for &(_, piece) in &self.resting {
            if let Some(l) = live.get_mut(piece.block) {
                *l = l.saturating_sub(piece.len);
            }
        }
        live
    }

    /// The free bytes of blocks at least half full (and of empty ones), and
    /// those of blocks under half full: [`Usage::usable`] and the holes it
    /// leaves out, from the blocks alone (without walking the resting pieces:
    /// for a question asked many times a second).
    fn room_parts(&self) -> (u64, u64) {
        self.blocks.iter().flatten().fold((0, 0), |(usable, sparse), b| match b.held {
            0 => (usable + self.size, sparse),
            held if held >= self.size / 2 => (usable + self.size.saturating_sub(held), sparse),
            held => (usable, sparse + self.size.saturating_sub(held)),
        })
    }

    /// What the blocks hold; `spares`: the empty blocks kept.
    fn usage(&self, spares: usize) -> Usage {
        let live = self.live();
        let mut u = Usage { released: self.released, block: self.size, ..Usage::default() };
        for (block, &l) in self.blocks.iter().zip(&live) {
            let Some(b) = block else { continue };
            u.blocks += 1;
            u.live += l;
            u.resting += b.held - l;
            if b.held == 0 {
                u.empty += 1;
                u.usable += self.size;
                continue;
            }
            let free = self.size.saturating_sub(b.held);
            u.holes += free;
            if b.held >= self.size / 2 {
                u.usable += free;
            } else {
                u.sparse_holes += free;
            }
            if l == 0 {
                u.pending += self.size;
            }
        }
        u.pending += u.empty.saturating_sub(spares) as u64 * self.size;
        u
    }
}

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

static TEXTURES: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE_KEPT));
static STAGING: Mutex<Pool<Upload>> = Mutex::new(Pool::new(STAGING_KEPT));

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    let pool = lock(&TEXTURES);
    (pool.blocks() as u64 * pool.size).saturating_sub(HELD.load(Ordering::Relaxed))
}

/// For the memory line, where the texture blocks' bytes are, in bytes:
/// held by textures; free in empty blocks; free in blocks that hold a
/// texture (holes), and of that, in holes under 1 MiB (each too small for
/// most textures: what alignment and small textures leave); resting (given
/// back, used again after [`REST`]); then counts: blocks, empty blocks, holes
/// in blocks that hold a texture, and the pieces textures hold.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn census() -> [u64; 9] {
    let pool = lock(&TEXTURES);
    let mut out = [0u64; 9];
    out[0] = HELD.load(Ordering::Relaxed);
    for block in pool.blocks.iter().flatten() {
        out[5] += 1;
        if block.free.whole(BLOCK) {
            out[1] += BLOCK;
            out[6] += 1;
            continue;
        }
        for &size in block.free.0.values() {
            out[2] += size;
            out[7] += 1;
            if size < 1 << 20 {
                out[3] += size;
            }
        }
    }
    out[4] = pool.resting.iter().map(|(_, piece)| piece.len).sum();
    out[8] = PIECES.load(Ordering::Relaxed);
    out
}

/// Pieces textures hold now.
static PIECES: AtomicU64 = AtomicU64::new(0);

/// For the memory line: blocks of textures and of staging buffers, in MiB.
pub(crate) fn memory() -> [u64; 2] {
    [lock(&TEXTURES).blocks() as u64 * (block() >> 20), lock(&STAGING).blocks() as u64 * (BLOCK >> 20)]
}

/// Bytes of a block of textures.
pub(crate) fn block_bytes() -> u64 {
    block()
}

/// What the blocks of textures hold now ([`Usage`]).
pub(crate) fn usage() -> Usage {
    lock(&TEXTURES).usage(SPARES.load(Ordering::Relaxed))
}

/// [`Usage::usable`] and the holes of the blocks under half full beside it:
/// pieces are cut from those too when no fuller block has room
/// (`Pool::take_ripe`), so a texture that fits there takes no new memory
/// of the card.
pub(crate) fn room_parts() -> (u64, u64) {
    lock(&TEXTURES).room_parts()
}

/// Bytes of live textures in each block of textures, by block number.
pub(crate) fn live_by_block() -> Vec<u64> {
    lock(&TEXTURES).live()
}

/// Which block of textures each pooled texture lies in, by its address as a
/// COM object (an entry goes when its piece is given back, [`release`]).
static WHERE: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, usize>>> = std::sync::LazyLock::new(Default::default);

/// The block of textures `texture` lies in; `None`: not in one.
pub(crate) fn block_of(texture: &ID3D12Resource) -> Option<usize> {
    WHERE.lock().unwrap_or_else(|e| e.into_inner()).get(&(texture.as_raw() as usize)).copied()
}

/// Whether pieces are cut from the fullest block with room
/// (`VICTORY_POOL_FULLEST`, on; `0`: from the first with room, as before).
/// The first with room left the holes that textures let go of leave spread
/// over every block, and no block empty: 5,248 MB of blocks for 2,526 MB of
/// textures in session play-20261127-022645, while the card stood over the
/// budget the system gave.
fn fullest_first() -> bool {
    crate::toggled!("VICTORY_POOL_FULLEST")
}

/// Part of a block of mapped upload memory, back in the pool when dropped.
pub(crate) struct StagingPiece(Piece);

impl Drop for StagingPiece {
    fn drop(&mut self) {
        lock(&STAGING).give(self.0, now());
    }
}

/// `bytes` of upload memory, all zeros: the buffer it lies in, where in
/// that buffer, and its mapping. `None`: not pooled.
pub(crate) fn staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !on() {
        return None;
    }
    let _taken = crate::list::thin::timed(crate::list::thin::Cost::Staging);
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let mut pool = lock(&STAGING);
    pool.fullest = fullest_first();
    pool.most = staging_kept();
    let (piece, memory, again) = pool.take(bytes, 512, now(), || {
        // (`VICTORY_RESIDENCY=1`: no new block for a texture picked by index
        // while commit is short; those a draw samples now still get one.)
        let speculative = crate::texture::PICKING.get().is_some() && !crate::texture::BAKING.get();
        if speculative && !crate::residency::allow_staging_growth(false) {
            return None;
        }
        let (buffer, data) = host.upload_buffer(BLOCK)?;
        crate::host::name(&buffer, || "staging of textures (a block)".into());
        Some(Upload(buffer, data))
    })?;
    drop(pool);
    let owned = StagingPiece(piece);
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { memory.1.add(piece.start as usize) };
    if again {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, memory.0, piece.start, data))
}

/// An object the host texture holds and releases when it goes: its piece
/// is free then.
#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    piece: Piece,
    /// The texture's address as a COM object ([`WHERE`]).
    texture: usize,
    /// What it adds to [`SMALL_AT_64K`] while it lives (0: not counted).
    tight: u64,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            {
                let mut at = WHERE.lock().unwrap_or_else(|e| e.into_inner());
                if at.get(&gone.texture) == Some(&gone.piece.block) {
                    at.remove(&gone.texture);
                }
            }
            if gone.tight != 0 {
                SMALL_AT_64K[0].fetch_sub(1, Ordering::Relaxed);
                SMALL_AT_64K[1].fetch_sub(gone.tight, Ordering::Relaxed);
            }
            HELD.fetch_sub(gone.piece.len, Ordering::Relaxed);
            PIECES.fetch_sub(1, Ordering::Relaxed);
            lock(&TEXTURES).give(gone.piece, now());
        }
        left
    }
}

/// Whether textures of 64 KiB and less are placed at multiples of 4 KiB in
/// their block, where the host allows it (`VICTORY_POOL_SMALL=1`; otherwise
/// at multiples of 64 KiB, as every other texture).
///
/// The two device losses of the night of 2026-11-25 with the pool in the
/// report (runs steps-ab2 and start-3) faulted in the same kind of texture:
/// 256x256, block-compressed, 7 levels, placed at a 4 KiB multiple that is no
/// 64 KiB one (offsets 0x406000 and 0x3fe6000 of their blocks), never used
/// before, read by the card the moment its slot was made; the descriptor's
/// base of both lies 0xa000 into the piece, on a 64 KiB multiple, and its
/// first level of 32 KiB from there ends 0x2000 past the piece. Why the card
/// faulted there is not proven; textures at 64 KiB multiples have none of
/// that, for some memory (at most 60 KiB a small texture).
fn small_placement() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_POOL_SMALL") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_SMALL").is_some_and(|v| v != "0"))
}

/// Diagnostics: whether the card reads a pooled texture inside the piece it
/// was placed in. A block's address is taken as the lowest of its textures'
/// descriptor bases less their pieces' starts (a texture's first level may
/// lie past its piece's start, never before it); a texture whose first level
/// the card would read from past its piece's end is said loudly.
#[cfg(feature = "diagnostics")]
fn where_the_card_reads(heap: &ID3D12Heap, texture: &ID3D12Resource, piece: Piece) {
    static BLOCKS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
    static SAID: AtomicU64 = AtomicU64::new(0);
    let Some(base) = crate::book::address(texture) else { return };
    let Some(seen) = base.checked_sub(piece.start) else { return };
    let raw = heap.as_raw() as usize;
    let block = {
        let mut blocks = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        match blocks.iter_mut().find(|b| b.0 == raw) {
            Some(b) => {
                b.1 = b.1.min(seen);
                b.1
            }
            None => {
                if blocks.len() >= 4096 {
                    blocks.remove(0);
                }
                blocks.push((raw, seen));
                seen
            }
        }
    };
    let into = base - block - piece.start;
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    // The first level's bytes, as a copy would have them.
    let mut level = 0u64;
    if let Some(host) = crate::host::made_host() {
        // SAFETY: plain query of a valid description.
        unsafe { host.device.GetCopyableFootprints(&desc, 0, 1, 0, None, None, None, Some(&raw mut level)) };
    }
    if into + level > piece.len {
        let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 50 || n.is_power_of_two() {
            // (Debug only: it assumes a texture's address is its block's
            // start and its piece's offset, which this driver does not
            // keep: 56 false alarms in run pool-1.)
            tracing::debug!(
                times = n,
                base = format_args!("{base:#x}"),
                piece_start = format_args!("{:#x}", piece.start),
                piece_len = format_args!("{:#x}", piece.len),
                into = format_args!("{into:#x}"),
                first_level_bytes = format_args!("{level:#x}"),
                width = desc.Width,
                height = desc.Height,
                levels = desc.MipLevels,
                format = desc.Format.0,
                "POOL: the card reads a pooled texture's first level past the end of the piece it was placed in"
            );
        }
    }
    // Every placement offset and where the first level lies, a few of them.
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    if into > 0 && SHOWN.fetch_add(1, Ordering::Relaxed) < 40 {
        tracing::info!(
            into = format_args!("{into:#x}"),
            piece_start = format_args!("{:#x}", piece.start),
            piece_len = format_args!("{:#x}", piece.len),
            width = desc.Width,
            height = desc.Height,
            levels = desc.MipLevels,
            format = desc.Format.0,
            alignment = desc.Alignment,
            "pool: a texture's first level lies past its piece's start"
        );
    }
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let raw = texture.as_raw() as usize;
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        while recent.front().is_some_and(|r| r.1 + 1000 < now) {
            recent.pop_front();
        }
        recent.push_back((raw, now));
    }
    let begun = crate::host::submissions().0;
    NEWEST_BEGUN.fetch_max(begun, Ordering::Relaxed);
    let mut unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    let finished = crate::host::submissions().1;
    // Those every submission begun before them has left behind are no
    // one's concern any more (and a raw pointer may come again).
    unseen.retain(|_, b| *b > finished);
    unseen.insert(raw, begun);
}

/// Pooled textures made while submissions begun before them may still run:
/// the submissions begun when each was made.
static UNSEEN: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, u64>>> = std::sync::LazyLock::new(Default::default);
/// The newest of those numbers (nothing to look up once it has finished).
static NEWEST_BEGUN: AtomicU64 = AtomicU64::new(0);

/// Whether a texture was made in a block while a submission begun before
/// it may still run ([`begun_before`]).
pub(crate) fn any_unseen() -> bool {
    NEWEST_BEGUN.load(Ordering::Relaxed) > crate::host::submissions().1
}

/// The submissions begun when `texture` was made in a block, if one of
/// those may still be on the card: lists already sent then must not find it
/// in a slot they read by index ([`crate::descriptor::host::show_new_later`]).
/// Every device loss with the pool in the report (runs n08, n11, n15,
/// steps-ab2, start-3 and the user's play-1125-2107) was a page fault at the
/// first byte of a texture made that very millisecond, its title slot
/// changed "at once" while lists sent before it read that slot by index.
pub(crate) fn begun_before(texture: &ID3D12Resource) -> Option<u64> {
    if !any_unseen() {
        return None;
    }
    let finished = crate::host::submissions().1;
    let raw = texture.as_raw() as usize;
    let unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    unseen.get(&raw).copied().filter(|&begun| begun > finished)
}

/// Makes `texture` give `piece` back when the last reference to it goes
/// (`tight`: [`SMALL_AT_64K`]).
fn give_back_with(texture: &ID3D12Resource, piece: Piece, tight: u64) {
    const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);
    let at = texture.as_raw() as usize;
    WHERE.lock().unwrap_or_else(|e| e.into_inner()).insert(at, piece.block);
    let made = Box::into_raw(Box::new(Reclaim { methods: &RECLAIM.0, references: AtomicU32::new(1), piece, texture: at, tight }));
    if tight != 0 {
        SMALL_AT_64K[0].fetch_add(1, Ordering::Relaxed);
        SMALL_AT_64K[1].fetch_add(tight, Ordering::Relaxed);
    }
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the texture takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if texture.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the piece stays taken, nothing is reused
            // under a texture that may be alive.
            std::mem::forget(object);
        }
    }
}

/// A new block of texture memory, resident and mapped into the card's address
/// space; `None` if the host refused.
fn texture_block(device: &ID3D12Device) -> Option<ID3D12Heap> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: block(),
        Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        crate::residency::allocation_error(&e);
        tracing::warn!(error = %e, "no block of texture memory");
    }
    if let Some(h) = &heap
        && let Err(e) = crate::host::resident(device, h).and_then(|()| crate::host::mapped(device))
    {
        tracing::warn!(error = %e, "a block of texture memory is not resident");
        return None;
    }
    if let Some(h) = &heap {
        static SLOT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        crate::ledger::note(h, crate::ledger::slot_in(&SLOT, "blocks of textures", true), block(), || "a block of textures".into());
    }
    heap
}

/// Whether blocks of textures made ahead are made by a thread of their own
/// ([`ripener`]; `VICTORY_POOL_RIPENER=0`: by the taker, under the pool's
/// lock, as before). Making one (64 MiB, made resident, its mapping waited
/// for) took every thread that wanted a texture meanwhile, while the title
/// streamed.
fn ripener_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_RIPENER").is_none_or(|v| v != "0"))
}

/// The ripener is to make blocks of textures ahead.
fn ripen(device: &ID3D12Device) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let device = device.clone();
    STARTED.call_once(move || {
        if let Err(e) = std::thread::Builder::new().name("victory-ripener".into()).spawn(move || ripener(device)) {
            tracing::warn!(error = %e, "no thread to make texture blocks ahead");
        }
    });
    let (wanted, woken) = &RIPEN;
    *lock(wanted) = true;
    woken.notify_one();
}

/// Asked to make blocks ahead, and woken when it is.
static RIPEN: (Mutex<bool>, std::sync::Condvar) = (Mutex::new(false), std::sync::Condvar::new());

/// Makes blocks of textures until as many are empty as [`Ripe`] asks for,
/// each with no lock held, then put in under the pool's lock.
fn ripener(device: ID3D12Device) {
    let (wanted, woken) = &RIPEN;
    loop {
        {
            let mut asked = lock(wanted);
            while !*asked {
                asked = woken.wait(asked).unwrap_or_else(|e| e.into_inner());
            }
            *asked = false;
        }
        loop {
            let ripe = Ripe::now();
            {
                let pool = lock(&TEXTURES);
                if pool.empty_blocks() >= ripe.ahead || now() < pool.retry_growth_at {
                    break;
                }
            }
            let block = texture_block(&device);
            let mut pool = lock(&TEXTURES);
            match block {
                // (Made after the submissions begun by now: ripe once they
                // are done, as for the taker's.)
                Some(block) => {
                    pool.add(block, Ripe::now().started);
                    drop(pool);
                    let n = RIPENED.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        tracing::info!("blocks of textures made ahead beside the takers (VICTORY_POOL_RIPENER): {n}");
                    }
                }
                None => {
                    pool.retry_growth_at = now().saturating_add(500);
                    break;
                }
            }
        }
    }
}

/// Blocks of textures the ripener made.
static RIPENED: AtomicU64 = AtomicU64::new(0);

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused.
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it
    // (the top mip is 64 KiB at most) and [`small_placement`] says so: 64 KiB
    // each otherwise.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = if small_placement() { u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) } else { 0 };
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment {
        d.Alignment = 0;
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let taken = {
        let mut pool = lock(&TEXTURES);
        if pool.size != block() && pool.blocks() == 0 {
            pool.size = block();
            pool.most = spare_kept(pool.size);
        }
        pool.grow_aside = ripener_on();
        pool.fullest = fullest_first();
        let taken = pool.take_ripe(info.SizeInBytes, info.Alignment.max(1), now(), Ripe::now(), || texture_block(device));
        if std::mem::take(&mut pool.wants_ahead) {
            drop(pool);
            ripen(device);
        }
        taken
    };
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let (piece, heap, again) = taken?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of
    // it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            PIECES.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            let tight = tight(device, &d, piece.len);
            #[cfg(not(feature = "diagnostics"))]
            let tight = 0;
            give_back_with(&made, piece, tight);
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                where_the_card_reads(&heap, &made, piece);
                crate::book::block(&heap, &made, piece.start, block());
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        _ => {
            lock(&TEXTURES).give(piece, now());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_block_is_not_retried_for_each_small_upload() {
        let mut pool: Pool<u32> = Pool::new(2);
        let calls = std::cell::Cell::new(0);
        let refuse = || {
            calls.set(calls.get() + 1);
            None
        };
        for size in [704008, 179720, 179720, 24080, 48648, 524288, 89616, 351760] {
            assert!(pool.take(size, 512, 12, refuse).is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(pool.take(24080, 512, 1012, || Some(1)).is_some());
    }

    #[test]
    fn budget_tick_reclaims_idle_blocks_without_reusing_live_or_resting_pieces() {
        let mut pool = Pool::new(STAGING_KEPT);
        let (held, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        let (resting, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(2)).unwrap();
        pool.give(resting, 0);
        for i in 0..12 {
            pool.add(i, 0);
        }
        pool.reclaim(0, SPARE_KEPT, true);
        assert_eq!(pool.blocks(), STAGING_KEPT + 1);
        pool.reclaim(REST - 1, SPARE, true);
        assert_eq!(pool.blocks(), SPARE + 1);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 1);
        assert!(pool.resting.is_empty());
        pool.give(held, REST);
        pool.reclaim(2 * REST, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        assert_eq!(spares(Some([100, 84, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([100, 85, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([100, 10, 0, 0]), false), SPARE);
        assert_eq!(spares(None, true), SPARE);
    }

    #[test]
    fn empty_blocks_are_kept_by_the_room_under_the_line() {
        const MB: u64 = 1 << 20;
        // 15,419 MB budget, 8,000 MB in use with 10 empty blocks: the line
        // is 13,877 MB, room 13,877 - 7,360 = 6,517 MB, half of it 50 blocks.
        assert_eq!(spares_under(Some([15_419 * MB, 8_000 * MB, 0, 0]), true, 10, 90, BLOCK), 50);
        // Plenty of room: no more than before.
        assert_eq!(spares_under(Some([24_000 * MB, 1_000 * MB, 0, 0]), true, 0, 90, BLOCK), SPARE_KEPT);
        // The budget fell to 11,353 MB with 11,728 in use: the fewest.
        assert_eq!(spares_under(Some([11_353 * MB, 11_728 * MB, 0, 0]), true, 0, 90, BLOCK), SPARE);
        // The empty blocks themselves are not what fills the card: 40 of
        // them (2,560 MB) at 11,000 MB in use leave 1,777 MB of room.
        assert_eq!(spares_under(Some([11_353 * MB, 11_000 * MB, 0, 0]), true, 40, 90, BLOCK), 13);
        assert_eq!(spares_under(Some([100, 10, 0, 0]), false, 0, 90, BLOCK), SPARE);
        assert_eq!(spares_under(None, true, 0, 90, BLOCK), SPARE);
    }

    /// Fills `n` blocks with pieces of `len`, gives back the pieces of
    /// `freed(block, index)`, lets them rest; the pieces still held.
    fn spread(pool: &mut Pool<u32>, n: usize, len: u64, freed: impl Fn(usize, usize) -> bool) -> Vec<Piece> {
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let per = (BLOCK / len) as usize;
        let mut held = Vec::new();
        for _ in 0..n * per {
            held.push(pool.take(len, 65536, 0, make).unwrap().0);
        }
        assert_eq!(pool.blocks(), n);
        let mut index = vec![0usize; n];
        held.retain(|p| {
            let i = index[p.block];
            index[p.block] += 1;
            if freed(p.block, i) {
                pool.give(*p, 0);
                false
            } else {
                true
            }
        });
        pool.reclaim(REST, n, true);
        held
    }

    #[test]
    fn the_fullest_block_with_room_is_cut_from_first() {
        let len = BLOCK / 16;
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        pool.fullest = true;
        // Block 0 keeps 2 of 16 pieces, block 1 12, block 2 8.
        let keep = [2, 12, 8];
        let held = spread(&mut pool, 3, len, |b, i| i >= keep[b]);
        assert_eq!(held.len(), 22);
        let live = pool.live();
        assert_eq!(live, [2 * len, 12 * len, 8 * len]);
        // The four holes of block 1 first, then block 2's.
        for _ in 0..4 {
            assert_eq!(pool.take(len, 65536, REST, || None).unwrap().0.block, 1);
        }
        assert_eq!(pool.take(len, 65536, REST, || None).unwrap().0.block, 2);
        // The first with room instead: block 0.
        let mut first: Pool<u32> = Pool::new(SPARE_KEPT);
        spread(&mut first, 3, len, |b, i| i >= keep[b]);
        assert_eq!(first.take(len, 65536, REST, || None).unwrap().0.block, 0);
    }

    #[test]
    fn a_sparse_block_drains_and_goes_while_new_pieces_go_elsewhere() {
        let len = BLOCK / 16;
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        pool.fullest = true;
        // Two blocks half full, holes everywhere: the old way's spread.
        let mut held = spread(&mut pool, 2, len, |_, i| i % 2 == 1);
        // Block 0's pieces go one by one while as many new ones come: with
        // the fullest first none lands in block 0, which empties and goes
        // (no spares kept).
        let old: Vec<Piece> = held.iter().copied().filter(|p| p.block == 0).collect();
        held.retain(|p| p.block != 0);
        let mut now = REST;
        for p in old {
            pool.give(p, now);
            now += REST;
            pool.reclaim(now, 0, true);
            let (q, _, _) = pool.take(len, 65536, now, || Some(9)).unwrap();
            assert_ne!(q.block, 0, "a new piece in the block that drains");
            held.push(q);
        }
        assert!(pool.blocks[0].is_none());
        assert_eq!(pool.released, 1);
        // Everything is in one full block: no hole left over.
        let u = pool.usage(0);
        assert_eq!((u.blocks, u.live, u.empty), (1, 16 * len, 0));
        assert_eq!(u.holes, 0);
    }

    #[test]
    fn small_pieces_keep_to_blocks_of_small_ones() {
        let build = |fullest: bool| {
            let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
            pool.fullest = fullest;
            pool.add(1, 0);
            pool.add(2, 0);
            // Block 0 of big pieces, full; then a small piece: the empty
            // block 1, which becomes one of small pieces.
            let half = pool.take(BLOCK / 2, 65536, 0, || None).unwrap().0;
            assert_eq!(pool.take(BLOCK / 2, 65536, 0, || None).unwrap().0.block, 0);
            let small = pool.take(SMALL, 65536, 0, || None).unwrap().0;
            assert_eq!((half.block, small.block), (0, 1));
            // Half of block 0 back: it is fuller than block 1, with room.
            pool.give(half, 0);
            pool.reclaim(REST, SPARE_KEPT, true);
            pool
        };
        let mut pool = build(true);
        // A small piece keeps to the block of small ones, the big block
        // fuller as it is; a big one to the big block.
        assert_eq!(pool.take(65536, 65536, REST, || None).unwrap().0.block, 1);
        assert_eq!(pool.take(BLOCK / 4, 65536, REST, || None).unwrap().0.block, 0);
        // Before: the first with room.
        let mut first = build(false);
        assert_eq!(first.take(65536, 65536, REST, || None).unwrap().0.block, 0);
    }

    /// A streaming world in blocks of `size`: textures of 64 KiB to 21 MiB
    /// (most small, as the title's) come while some go, about 2.4 GB alive;
    /// three in ten stay to the end, the rest live a while. The memory the
    /// blocks (and textures of memory of their own) take for each byte of
    /// textures alive, over the second half. With `evacuate`, four times a
    /// second (at a thousand events a second) the textures of up to that
    /// many blocks under a quarter full are let go and made again at once
    /// (what letting them go does, were none of them held: they come back
    /// in fuller blocks).
    fn streamed(size: u64, seed: u64, evacuate: usize) -> f64 {
        let mut rng = seed;
        let mut next = move || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            rng >> 33
        };
        let mut pool: Pool<u32> = Pool::sized(spare_kept(size), size);
        pool.fullest = true;
        // Alive: when it goes (u64::MAX: never), the piece or own bytes.
        let mut alive: Vec<(u64, Result<Piece, u64>)> = Vec::new();
        let (mut live, mut own) = (0u64, 0u64);
        let target = 2400u64 << 20;
        let (mut sum, mut looks) = (0f64, 0u64);
        const EVENTS: u64 = 40_000;
        for now in 0..EVENTS {
            // What is due goes.
            let mut i = 0;
            while i < alive.len() {
                if alive[i].0 <= now {
                    let (_, gone) = alive.swap_remove(i);
                    match gone {
                        Ok(p) => {
                            live -= p.len;
                            pool.give(p, now);
                        }
                        Err(bytes) => {
                            live -= bytes;
                            own -= bytes;
                        }
                    }
                } else {
                    i += 1;
                }
            }
            pool.reclaim(now, SPARE, false);
            if evacuate > 0 && now % 250 == 0 {
                let counts = pool.live();
                let mut sparse: Vec<(u64, usize)> =
                    counts.iter().enumerate().filter(|&(_, &l)| l > 0 && l < size / 4).map(|(b, &l)| (l, b)).collect();
                sparse.sort_unstable();
                for &(_, b) in sparse.iter().take(evacuate) {
                    for entry in &mut alive {
                        if let Ok(p) = entry.1
                            && p.block == b
                        {
                            pool.give(p, now);
                            let made = std::cell::Cell::new(0u32);
                            entry.1 = match pool.take(p.len, 65536, now, || {
                                made.set(made.get() + 1);
                                Some(made.get())
                            }) {
                                Some((q, _, _)) => Ok(q),
                                None => {
                                    own += p.len;
                                    Err(p.len)
                                }
                            };
                        }
                    }
                }
            }
            while live < target {
                let r = next() % 100;
                let len = match r {
                    0..60 => (1 + next() % 16) * 65536,
                    60..90 => (1 + next() % 4) << 20,
                    90..98 => (4 + next() % 5) << 20,
                    _ => (8 + next() % 14) << 20,
                };
                let ends = if next() % 10 < 3 { u64::MAX } else { now + 200 + next() % 8000 };
                let made = std::cell::Cell::new(0u32);
                let piece = pool.take(len, 65536, now, || {
                    made.set(made.get() + 1);
                    Some(made.get())
                });
                match piece {
                    Some((p, _, _)) => alive.push((ends, Ok(p))),
                    None => {
                        own += len;
                        alive.push((ends, Err(len)));
                    }
                }
                live += len;
            }
            if now >= EVENTS / 2 && now % 100 == 0 {
                sum += (pool.blocks() as u64 * size + own) as f64 / live as f64;
                looks += 1;
            }
        }
        sum / looks as f64
    }

    #[test]
    fn smaller_blocks_leave_fewer_holes() {
        let mut by = Vec::new();
        for evacuate in [0, 2] {
            for size in [64 << 20, 32 << 20, 16 << 20] {
                let mean = (1..=3).map(|seed| streamed(size, seed, evacuate)).sum::<f64>() / 3.0;
                println!(
                    "blocks of {} MiB, up to {evacuate} evacuated a look: {:.3} bytes of the card for each byte of textures alive",
                    size >> 20,
                    mean
                );
                by.push(mean);
            }
        }
        assert!(by[1] < by[0] && by[2] < by[1], "{by:?}");
        assert!(by[3] < by[0], "{by:?}");
    }

    #[test]
    fn the_block_size_is_one_of_three() {
        assert_eq!(block_for(None), 32 << 20);
        assert_eq!(block_for(Some(32)), 32 << 20);
        assert_eq!(block_for(Some(16)), 16 << 20);
        assert_eq!(block_for(Some(64)), 64 << 20);
        assert_eq!(block_for(Some(48)), 32 << 20);
        assert_eq!(block_for(Some(8)), 32 << 20);
        assert_eq!(spare_kept(BLOCK), SPARE_KEPT);
        assert_eq!(spare_kept(32 << 20), 2 * SPARE_KEPT);
        // The room kept as spares is bytes: twice the blocks of half the size.
        const MB: u64 = 1 << 20;
        assert_eq!(spares_under(Some([15_419 * MB, 8_000 * MB, 0, 0]), true, 20, 90, 32 * MB), 101);
    }

    #[test]
    fn usage_counts_holes_resting_and_what_goes_back_soon() {
        let len = BLOCK / 16;
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        pool.fullest = true;
        // Block 0: 12 pieces (dense), block 1: 2 pieces (sparse), block 2:
        // one, given back and resting.
        let keep = [12, 2, 1];
        let held = spread(&mut pool, 3, len, |b, i| i >= keep[b]);
        let last = *held.iter().find(|p| p.block == 2).unwrap();
        pool.give(last, REST);
        pool.add(5, 0);
        let u = pool.usage(0);
        assert_eq!(u.blocks, 4);
        assert_eq!(u.empty, 1);
        assert_eq!(u.live, 14 * len);
        assert_eq!(u.resting, len);
        assert_eq!(u.holes, 4 * len + 14 * len + 15 * len);
        assert_eq!(u.sparse_holes, 14 * len + 15 * len);
        assert_eq!(u.usable, BLOCK + 4 * len);
        assert_eq!(pool.room_parts(), (u.usable, u.sparse_holes));
        // Block 2 (only resting) and the empty block past no spares.
        assert_eq!(u.pending, 2 * BLOCK);
        assert_eq!(pool.usage(1).pending, BLOCK);
        assert_eq!(u.fragmentation(), (33 * len) * 100 / (3 * BLOCK));
    }

    #[test]
    fn a_block_too_cut_up_is_passed_over_and_found_again_once_joined() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        pool.fullest = true;
        let len = BLOCK / 4;
        let pieces: Vec<Piece> = (0..4).map(|_| pool.take(len, 65536, 0, || Some(1)).unwrap().0).collect();
        // Two holes of a quarter, apart: half the block free, no half in one.
        pool.give(pieces[0], 0);
        pool.give(pieces[2], 0);
        pool.reclaim(REST, 0, true);
        assert!(pool.take(BLOCK / 2, 65536, REST, || None).is_none());
        assert!(pool.blocks[0].as_ref().unwrap().hint < BLOCK / 2);
        // Joined with its neighbour: found again.
        pool.give(pieces[1], REST);
        pool.reclaim(2 * REST, 0, true);
        let (p, _, again) = pool.take(BLOCK / 2, 65536, 2 * REST, || None).unwrap();
        assert_eq!((p.block, p.start, again), (0, 0, true));
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let (p, _, again) = pool.take(65536 * (1 + i % 7), 65536, 0, make).unwrap();
            assert!(!again);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        // Given back at 10: not used again before 10 + REST.
        let first = taken[0];
        pool.give(first, 10);
        let (p, _, _) = pool.take(first.len, 65536, 10 + REST - 1, make).unwrap();
        assert_ne!((p.block, p.start), (first.block, first.start));
        let (q, _, again) = pool.take(first.len, 65536, 10 + REST, make).unwrap();
        assert_eq!((q.block, q.start, again), (first.block, first.start, true));
        // Everything back: the empty blocks past the spare ones go.
        for p in taken.drain(1..).chain([p, q]) {
            pool.give(p, 20);
        }
        pool.rested(20 + REST);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        // Too big for a block, and a block that cannot be made.
        assert!(pool.take(BLOCK, 65536, 30, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE);
        assert!(none.take(65536, 65536, 0, || None).is_none());
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, ripe, make).unwrap().1;
        // Nothing runs: at once, and two are made ahead, one a time.
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        // 4 is made while submission 5 runs.
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        // None is ripe: the oldest; it is ripe once 5 has finished.
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        // A whole block's worth too.
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, at(8, 7), make).unwrap().1, 5);
        // Off: the first with room, whatever its age, none ahead.
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, make).unwrap().1, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, make).is_none());
    }

    /// A texture placed in a heap holds no reference to it that its count
    /// shows (this host, 2026-11-25: 1 before placing, 1 with the texture):
    /// the pool must not count on one, and does not (a block goes only with
    /// every piece back and rested, [`Pool::rested`]). Said here, and the
    /// count is the same again once the texture went.
    #[test]
    fn a_placed_texture_holds_its_heap() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: 1 << 20,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.unwrap();
        let heap = heap.unwrap();
        let before = crate::host::references(&heap);
        let texture_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a live heap, a valid description.
        unsafe { host.device.CreatePlacedResource(&heap, 0, &texture_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.unwrap();
        let made = made.unwrap();
        let held = crate::host::references(&heap);
        println!("heap references: {before} before placing, {held} with a texture in it");
        assert!(held >= before);
        drop(made);
        assert_eq!(crate::host::references(&heap), before);
    }

    /// A pooled texture's piece comes back when its last reference goes, not
    /// before; its staging piece begins as zeros.
    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        let resting = || lock(&TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data) = staging(host, 4096).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&STAGING).rested(u64::MAX);
            let (_piece, _, _, data) = staging(host, 4096).unwrap();
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // SAFETY: plain query.
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }
}
