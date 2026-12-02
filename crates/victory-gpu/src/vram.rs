//! The card's memory against the budget the system gives this process now
//! (`VICTORY_VRAM_POLICY`, on; `0`: the rules of before, fixed shares of the
//! budget with the free room of the texture blocks counted as free).
//!
//! The budget is not the card: Windows gives the process what other
//! programs (the desktop, a browser, a chat program) leave, and changes it
//! while the title runs: 15,419 MB at the start of session
//! play-20261127-022645, 11,300 to 11,600 MB a few minutes on. What is in
//! use past it the system moves to the PC's memory, which the card then
//! reads over the bus: the card stands at 100 % and the frame doubles. In
//! that session the card stood at 11,350 to 11,730 MB of 11,350 to 11,520
//! for minutes, while
//! - the blocks of textures held 5,248 MB for 2,526 MB of textures: the
//!   rest holes no block was ever emptied of (pieces were cut from the
//!   first block with room, and textures let go anywhere);
//! - the sweep of textures counted those holes as free room (it took what
//!   is in use less the blocks' free bytes), so by its count the card was at
//!   81 % and it kept every texture for ten minutes;
//! - empty blocks were kept by a fixed share of the budget (64 of them, 4
//!   GiB, under 85 %), whatever the budget had become.
//!
//! The policy aims under a line, [`target_percent`] of the budget as it is
//! now, asked again within a tenth of a second of the system saying it
//! changed ([`budget_changed`]; else once a second):
//! - empty blocks are kept by the room left under the line
//!   (`pool::spares_under`), and let go at once past that;
//! - pieces are cut from the fullest block with room (`pool::fullest_first`),
//!   so sparse blocks drain;
//! - over the line, textures the title fills that nothing holds are let go
//!   ([`plan`], [`drain_order`]): first those that empty a whole block, the
//!   block with the fewest live bytes first, then those with memory of their
//!   own, then the rest, sparse blocks and the least lately used first. They
//!   come back from title memory at their next use;
//! - render targets and depth, which the card writes every frame and cannot
//!   lose, are the last the system moves out ([`keep_first`]).
//!
//! One line every five seconds says how it stands ([`tick`]).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter3;
use windows::core::Interface;

/// Whether the policy is on (`VICTORY_VRAM_POLICY`; `0`: off).
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_VRAM_POLICY")
}

/// Whether the line new textures stop at lies above the line the sweep
/// drains to by eight points (`VICTORY_VRAM_GAP`, on; `0`: both at 90, as in
/// the build that played play-20261128-164643; A/B-able): [`lines_for`].
///
/// With both at 90 the sweep let go only from the very line at which new
/// textures were refused, so a texture that needed room waited until others
/// had been let go for it, and those were wanted again: in
/// play-20261128-164643-fast-softpages (four minutes, the card at 85 to 91 %
/// of the budget once the world was up) 257,313 copies were let go, 112,771
/// of them made again (9.4 GB), and 16,246 passes over the textures picked
/// by index made none for want of room. A margin between what is drained to
/// and what is admitted up to lets the sweep work while new textures still
/// have room.
pub(crate) fn gap_on() -> bool {
    crate::toggled!("VICTORY_VRAM_GAP")
}

/// The least number of points between the two lines ([`lines_for`]). The
/// system's own count moves by some 100 MB between two looks a second apart
/// (1 % of an 11 GB budget), and the sweep takes a second or more to empty
/// and give back a block.
const LEAST_GAP: u64 = 3;

/// The line the sweep drains to and the line new textures stop at, in
/// percent of the budget, by what `VICTORY_VRAM_TARGET_PERCENT` (`target`)
/// and `VICTORY_TEXTURE_ROOM_PERCENT` (`room`) say.
///
/// With `gap` ([`gap_on`]): 85 and 93 unless set (60 to 94, and 50 to 97),
/// and the second at least [`LEAST_GAP`] above the first whatever is set.
/// Without: 90 and 90 unless set, as they are.
fn lines_for(target: Option<u64>, room: Option<u64>, gap: bool) -> (u64, u64) {
    if !gap {
        return (target.map_or(90, |p| p.clamp(60, 98)), room.map_or(90, |p| p.clamp(50, 97)));
    }
    let drain = target.map_or(85, |p| p.clamp(60, 97 - LEAST_GAP));
    (drain, room.map_or(93, |p| p.clamp(50, 97)).max(drain + LEAST_GAP))
}

/// [`lines_for`] with what the environment says.
fn lines() -> (u64, u64) {
    static SET: OnceLock<[Option<u64>; 2]> = OnceLock::new();
    let [target, room] = *SET.get_or_init(|| {
        ["VICTORY_VRAM_TARGET_PERCENT", "VICTORY_TEXTURE_ROOM_PERCENT"]
            .map(|name| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok()))
    });
    lines_for(target, room, gap_on())
}

/// The share of the budget, in percent, the policy keeps what is in use
/// under (`VICTORY_VRAM_TARGET_PERCENT`, 85; 60 to 94). The system's own
/// count moves by some 100 MB between two looks a second apart, and the
/// budget itself by hundreds of MB as other programs take memory: at 90 the
/// card rode at 93-99 % of the budget in the soft-pages sessions of
/// 2026-11-28 (play-20261127-233336, play-20261128-010052), and past it the
/// system moves memory to the PC's.
pub(crate) fn target_percent() -> u64 {
    lines().0
}

/// The share of the budget, in percent, up to which new textures are made
/// (`VICTORY_TEXTURE_ROOM_PERCENT`, 93; 50 to 97, at least [`LEAST_GAP`]
/// above [`target_percent`]): `resource::room`.
pub(crate) fn room_percent() -> u64 {
    lines().1
}

/// From this share of the budget in use, in percent, the overlay shows it
/// amber: past the line new textures stop at, and three points above the
/// line the sweep drains to.
pub(crate) fn warn_percent() -> u64 {
    let (drain, room) = lines();
    room.max(drain + 3)
}

/// The most that may be in use, by the system's count, for new textures to
/// be made still: the line at `percent` of `budget` less the bytes `kept` for
/// card copies and render targets not made yet, with the `free` bytes of the
/// texture blocks that new textures take without any more of the card.
pub(crate) fn admits_to(budget: u64, percent: u64, kept: u64, free: u64) -> u64 {
    (budget / 100 * percent).saturating_sub(kept).saturating_add(free)
}

/// Whether a texture the card had no room for has copies nothing holds let
/// go for it at the next submission (`VICTORY_EVICT_FOR_ROOM`, on; `0`: only
/// by the line, as before): [`want_room`], [`urgent`].
pub(crate) fn evict_for_room() -> bool {
    crate::toggled!("VICTORY_EVICT_FOR_ROOM")
}

/// Bytes of textures the texture pass had no room for since the sweep last
/// looked ([`want_room`]).
static WANTED: AtomicU64 = AtomicU64::new(0);
/// Since the start: sweeps that let go for textures held back ([`urgent`]),
/// the bytes asked for.
pub(crate) static URGENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The texture pass held back a texture of about `bytes` for want of room:
/// the next sweep lets go of as much (at least 64 KiB, at most 1 GiB asked
/// at once) of copies nothing holds, the least lately used first
/// ([`urgent`]), rather than leaving it black until the line's own drain
/// gets to it.
pub(crate) fn want_room(bytes: u64) {
    if !on() || !evict_for_room() {
        return;
    }
    let bytes = bytes.max(64 << 10);
    let _ = WANTED.fetch_update(Relaxed, Relaxed, |w| Some(w.saturating_add(bytes).min(1 << 30)));
}

/// The bytes asked for since the last call ([`want_room`]).
pub(crate) fn take_wanted() -> u64 {
    WANTED.swap(0, Relaxed)
}

/// How long a texture must have been unused for an [`urgent`] sweep (ms; and
/// the sweep's 4 frames).
const URGENT_IDLE_MS: u64 = 500;

/// `plan` with `wanted` bytes asked for by textures held back
/// ([`want_room`]): it drains at least that much, of copies unused for
/// [`URGENT_IDLE_MS`] (and four frames) that nothing holds. Evict before
/// refusing: a copy nothing holds comes back from title memory at its next
/// use; a texture held back is a surface without its texture now.
pub(crate) fn urgent(plan: Plan, wanted: u64) -> Plan {
    if wanted == 0 {
        return plan;
    }
    let most = if plan.drain && !plan.empties_only { plan.most.max(wanted) } else { wanted };
    Plan { idle_ms: plan.idle_ms.min(URGENT_IDLE_MS), most, drain: true, empties_only: false }
}

/// What the sweep of textures the title fills is to do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    /// How long a texture must have been unused to go (ms; and 4 frames).
    pub(crate) idle_ms: u64,
    /// At most this many bytes go (as [`drain_order`] counts them).
    pub(crate) most: u64,
    /// Over the line: in [`drain_order`]'s order, not the oldest first.
    pub(crate) drain: bool,
    /// Only textures that empty their block (and that nothing holds) go:
    /// [`evacuation`].
    pub(crate) empties_only: bool,
}

/// Whether sparse blocks of textures are emptied under the line too
/// (`VICTORY_POOL_EVACUATE`, on; `0`: off): [`evacuation`]. It lets go only
/// of copies nothing holds and nothing used for five seconds, which come
/// back from title memory at their next use; it was `-Memory`'s alone.
pub(crate) fn evacuate_on() -> bool {
    crate::toggled!("VICTORY_POOL_EVACUATE")
}

/// Whether the copies in sparse blocks that a slot or a list holds are moved
/// into fuller blocks from 80 % of the budget (`VICTORY_POOL_REPACK`, on;
/// `0`: off): [`repack_order`].
///
/// In play-20261128-014226 the blocks held 3,968 MB, 1,564 MB of it holes,
/// 1,288 MB of those in blocks under half full; the 26 sparse blocks' 339 MB
/// of textures were all held by a slot or a list, so neither the drain nor
/// the evacuation could empty one. Such a copy is replaced as a copy with
/// more levels is (`resource::want_level`): the new one is cut from the
/// fullest block with room (`pool::fullest_first`), takes the old one's
/// levels on the card when title memory still holds what it was filled from
/// (`VICTORY_KEEP_LEVELS`) or is filled from title memory, and the slots
/// that show the old one show it until then. The old one goes when the last
/// slot and list let it go, and its block with it.
pub(crate) fn repack_on() -> bool {
    crate::toggled!("VICTORY_POOL_REPACK")
}

/// Since the start: copies moved out of sparse blocks ([`repack_order`]),
/// their bytes, and the blocks so emptied.
pub(crate) static REPACKED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A copy the repacking could move: its title texture, its block, its bytes,
/// and whether it can be moved (a placed texture the title fills, that the
/// host never copied into, not made level by level).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Movable {
    pub(crate) at: usize,
    pub(crate) block: usize,
    pub(crate) bytes: u64,
    pub(crate) movable: bool,
}

/// Which copies to move now, from 80 % of the budget with at least four
/// blocks' worth of holes in blocks under half full (`sparse_holes`, blocks
/// of `block` bytes; `live`: each block's live bytes): the copies of whole
/// blocks under half full every live byte of which can be moved, the block
/// with the fewest live bytes first, up to `most` bytes moved; and how many
/// blocks that empties. Moving costs a copy on the card and the old one's
/// memory until its slots show the new one, so a look moves a little.
pub(crate) fn repack_order(
    copies: &[Movable],
    live: &[u64],
    block: u64,
    budget: u64,
    used: u64,
    sparse_holes: u64,
    most: u64,
) -> (Vec<usize>, u64) {
    if budget == 0 || u128::from(used) * 100 < u128::from(budget) * 80 || sparse_holes < 4 * block {
        return (Vec::new(), 0);
    }
    let mut movable = vec![0u64; live.len()];
    let mut fixed = vec![false; live.len()];
    for c in copies {
        if c.block < live.len() {
            if c.movable {
                movable[c.block] += c.bytes;
            } else {
                fixed[c.block] = true;
            }
        }
    }
    let mut blocks: Vec<usize> = (0..live.len())
        .filter(|&b| live[b] > 0 && live[b] < block / 2 && !fixed[b] && movable[b] >= live[b])
        .collect();
    blocks.sort_unstable_by_key(|&b| (live[b], b));
    let (mut moved, mut emptied, mut chosen) = (0u64, 0u64, Vec::new());
    for b in blocks {
        if moved > 0 && moved + live[b] > most {
            break;
        }
        moved += live[b];
        emptied += 1;
        chosen.extend(copies.iter().filter(|c| c.block == b && c.movable).map(|c| c.at));
    }
    (chosen, emptied)
}

/// Under the line, from 80 % of the budget, with at least four blocks'
/// worth of holes in blocks under half full (`sparse_holes`, blocks of
/// `block` bytes): the textures of whole sparse blocks that nothing holds
/// and nothing used for five seconds go, up to four blocks a look (a block
/// goes back to the system once its pieces have rested). They come back
/// from title memory at their next use, in fuller blocks (`pool`'s fullest
/// first). Over the line [`plan`] drains, emptying blocks first already.
///
/// In session play-20261127-165235 the blocks held 2,300 MB of holes in
/// blocks under half full with 2,307 MB of textures, and none was given
/// back in five minutes. `pool::tests::smaller_blocks_leave_fewer_holes`
/// models what emptying two such blocks four times a second would give,
/// were nothing in them held; the census of sparse blocks in the ledger's
/// line (`resource::block_census`) says how much of them nothing holds.
pub(crate) fn evacuation(budget: u64, used: u64, sparse_holes: u64, block: u64, percent: u64) -> Option<Plan> {
    let line = budget / 100 * percent;
    if budget == 0 || used > line || u128::from(used) * 100 < u128::from(budget) * 80 || sparse_holes < 4 * block {
        return None;
    }
    Some(Plan { idle_ms: 5_000, most: (sparse_holes / 2).min(4 * block), drain: true, empties_only: true })
}

/// Since the start: textures let go to empty sparse blocks ([`evacuation`])
/// and their bytes.
pub(crate) static EVACUATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// [`Plan`] for the card's `budget` and what is in `used` (both as the
/// system counts them), with `usable` bytes of the texture blocks that new
/// textures take without a new block (`pool::Usage::usable`), `kept` bytes
/// kept for card copies and render targets not made yet, and `pending` bytes
/// of blocks going back to the system already (`pool::Usage::pending`).
///
/// Over the line ([`target_percent`] of the budget, `kept` counted as used):
/// what is over less what is pending goes, of what has been unused for a
/// second from 95 % of the budget and for 2.5 s below. Under it the rule of
/// before (`host::vram_keep`) with only the usable room counted free: holes
/// in sparse blocks are memory the system counts, not room.
pub(crate) fn plan(budget: u64, used: u64, usable: u64, kept: u64, pending: u64, percent: u64) -> Plan {
    if budget == 0 {
        return Plan { idle_ms: 5_000, most: u64::MAX, drain: false, empties_only: false };
    }
    let line = budget / 100 * percent;
    let wanted = used.saturating_add(kept);
    if wanted > line {
        let idle_ms = if u128::from(used) * 100 >= u128::from(budget) * 95 { 1_000 } else { 2_500 };
        return Plan { idle_ms, most: (wanted - line).saturating_sub(pending), drain: true, empties_only: false };
    }
    let (idle_ms, most) = crate::host::vram_keep(budget, used.saturating_sub(usable).saturating_add(kept));
    Plan { idle_ms, most, drain: false, empties_only: false }
}

/// Whether the sweep goes by what the title itself has let go
/// (`VICTORY_VRAM_TITLE_FREES`, on; `0`: by blocks and age alone, as before;
/// A/B-able): [`Backing`] first, then age before blocks ([`drain_order`]),
/// and the levels of copies that the title let go of while slots hold the
/// rest ([`shrink_order`]).
///
/// The title owns residency (docs/xbox-api-notes.md): it takes a level's
/// pages out of a texture's memory when it lets go of it, and gives them to
/// the next. In play-20261128-164643-fast-softpages it held 3,036 MB of
/// texture levels while the blocks held 3,380 MB of copies, and of 257,313
/// copies the sweep let go of by blocks and age 112,771 were made again.
pub(crate) fn title_frees() -> bool {
    crate::toggled!("VICTORY_VRAM_TITLE_FREES")
}

/// What the title has of the memory a copy was filled from: the levels the
/// copy holds, not all of the texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Backing {
    /// None of it is mapped: the title let go of the texture. The copy can
    /// never be shown again as it is.
    Gone,
    /// Pages of it show something else, or were written, since the copy was
    /// last used: what the copy holds is not what is there.
    Changed,
    /// The largest levels are not mapped, smaller ones are: the title let go
    /// of those levels.
    Partly,
    /// All there as it was, or nothing is known of it.
    Held,
}

/// Textures of less title memory than this share the 64 KiB pages a change
/// is told by with others: a change says nothing of one of them.
const OWN_PAGES: u64 = 64 << 10;

/// What the title has of the `bytes` of title memory a copy was filled from:
/// `mapped` of them are mapped (`crate::texture::mapped_bytes`); its pages
/// were last changed at frame `changed` (`crate::soft::texture_pages`), and
/// the copy last used at frame `used`.
pub(crate) fn backing(bytes: u64, mapped: u64, changed: Option<u64>, used: u64) -> Backing {
    if bytes == 0 {
        Backing::Held
    } else if mapped == 0 {
        Backing::Gone
    } else if bytes >= OWN_PAGES && changed.is_some_and(|at| at > used) {
        Backing::Changed
    } else if mapped < bytes {
        Backing::Partly
    } else {
        Backing::Held
    }
}

/// Since the start: textures let go by the sweep of each [`Backing`] with
/// [`title_frees`], and their bytes.
pub(crate) static LET_GO_AS: [[AtomicU64; 2]; 4] = [const { [const { AtomicU64::new(0) }; 2] }; 4];

/// Since the start: copies made again without the levels the title let go
/// of ([`shrink_order`]) and the bytes of those levels.
pub(crate) static SHRUNK: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A copy with levels the title let go of: its title texture, its bytes, and
/// the bytes it would take without those levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Excess {
    pub(crate) at: usize,
    pub(crate) bytes: u64,
    pub(crate) without: u64,
}

/// How long what a look finds of a copy must stand for another look to act
/// on it ([`settled`]), and after which it is forgotten unless found again.
const SETTLED_MS: u64 = 1_000;
const FORGET_MS: u64 = 30_000;

/// Of the copies `found` with levels the title let go of, each with the first
/// level it still views, those found so by an earlier look at least
/// [`SETTLED_MS`] before `now` (ms), with the same level; `seen` keeps since
/// when.
pub(crate) fn settled(
    seen: &mut std::collections::HashMap<usize, (u32, u64)>,
    found: &[(Excess, u32)],
    now: u64,
) -> Vec<Excess> {
    seen.retain(|_, &mut (_, since)| now.saturating_sub(since) < FORGET_MS);
    let mut out = Vec::new();
    for &(excess, base) in found {
        match seen.get(&excess.at) {
            Some(&(was, since)) if was == base => {
                if now.saturating_sub(since) >= SETTLED_MS {
                    out.push(excess);
                }
            }
            _ => {
                seen.insert(excess.at, (base, now));
            }
        }
    }
    out
}

/// Which copies a slot or a list holds are made again without the levels the
/// title let go of, over the policy's line: those that give back the most
/// first, until `most` bytes are given back or the new copies come to
/// `make` (both copies are there until the slots show the new one); none
/// that gives back less than 64 KiB, or less than half of what it takes (a
/// level is three quarters of the copy that begins with it).
pub(crate) fn shrink_order(copies: &[Excess], most: u64, make: u64) -> Vec<usize> {
    let mut worth: Vec<&Excess> = copies
        .iter()
        .filter(|c| c.without < c.bytes && c.bytes - c.without >= (64 << 10).max(c.bytes / 2))
        .collect();
    worth.sort_unstable_by_key(|c| (std::cmp::Reverse(c.bytes - c.without), c.at));
    let (mut given, mut made, mut chosen) = (0u64, 0u64, Vec::new());
    for c in worth {
        if given >= most || (made > 0 && made + c.without > make) {
            break;
        }
        given += c.bytes - c.without;
        made += c.without.max(1);
        chosen.push(c.at);
    }
    chosen
}

/// A texture the sweep could let go: its title texture (`at`), the block of
/// textures it lies in, its bytes, how long ago it was last used (tenths of
/// a second), and what the title has of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub(crate) at: usize,
    pub(crate) block: Option<usize>,
    pub(crate) bytes: u64,
    pub(crate) idle: u64,
    pub(crate) backing: Backing,
}

/// How long a copy has been unused, in steps: over a minute first, then over
/// fifteen seconds, over five, and the rest.
fn age_step(idle: u64) -> u8 {
    match idle {
        600.. => 0,
        150.. => 1,
        50.. => 2,
        _ => 3,
    }
}

/// The order in which `candidates` go over the line, and what each gives
/// back as counted against [`Plan::most`]: `live` is each block's bytes of
/// live textures (`pool::live_by_block`), `block` a block's size.
///
/// 1. Those of blocks they empty (every live byte of the block among the
///    candidates), the block with the fewest live bytes first: each gives
///    its share of the whole block.
/// 2. Those with memory of their own (no block): their bytes.
/// 3. The rest, by how full their block is (in eighths), then the least
///    lately used first: their bytes. They give nothing back to the system
///    at once, but their holes take new textures in place of new blocks.
///
/// With `empties_only` ([`evacuation`]) only the first.
///
/// With `title` ([`title_frees`]) what the title let go of goes first
/// whatever block it lies in ([`Backing`], in that order); and of what it
/// holds, those unused the longest ([`age_step`]), and the order above only
/// among those of one age, the copies of a block they empty all of the age
/// of the one used last. By blocks first, a copy unused for three seconds in
/// a sparse block went before one unused for minutes in a full one, and came
/// back.
pub(crate) fn drain_order(candidates: &[Candidate], live: &[u64], block: u64, empties_only: bool, title: bool) -> Vec<(usize, u64)> {
    let mut evictable = vec![0u64; live.len()];
    for c in candidates {
        if let Some(e) = c.block.and_then(|b| evictable.get_mut(b)) {
            *e += c.bytes;
        }
    }
    let empties = |b: usize| live.get(b).is_some_and(|&l| l > 0 && evictable[b] >= l);
    // The least time any of a block's candidates has been unused.
    let mut youngest = vec![u64::MAX; live.len()];
    for c in candidates {
        if let Some(y) = c.block.and_then(|b| youngest.get_mut(b)) {
            *y = (*y).min(c.idle);
        }
    }
    // (The longest unused first.)
    let old = |c: &Candidate| std::cmp::Reverse(c.idle);
    type Key = ((Backing, u8), (u8, u64, usize, std::cmp::Reverse<u64>));
    let mut keyed: Vec<(Key, usize, u64)> = candidates
        .iter()
        .map(|c| {
            let (place, idle, gives) = match c.block {
                Some(b) if empties(b) => {
                    let share = (u128::from(c.bytes) * u128::from(block) / u128::from(live[b])) as u64;
                    ((0, live[b], b, old(c)), youngest[b], share)
                }
                None => ((1, 0, 0, old(c)), c.idle, c.bytes),
                Some(b) => {
                    let eighths = live.get(b).map_or(0, |&l| l.saturating_mul(8) / block.max(1));
                    ((2, eighths, 0, old(c)), c.idle, c.bytes)
                }
            };
            // What the title let go of, whatever its age and place.
            let first = match c.backing {
                _ if !title => (Backing::Held, 0),
                Backing::Held => (Backing::Held, age_step(idle)),
                let_go => (let_go, 0),
            };
            ((first, place), c.at, gives)
        })
        .collect();
    if empties_only {
        keyed.retain(|k| k.0.1.0 == 0);
    }
    keyed.sort_unstable_by_key(|k| k.0);
    keyed.into_iter().map(|(_, at, credit)| (at, credit)).collect()
}

/// Since the start: textures let go by the sweep and their bytes; of them,
/// over the line, and their bytes.
static LET_GO: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The sweep of textures let go of `n` textures of `bytes`; `drain`: over
/// the line.
pub(crate) fn let_go(n: u64, bytes: u64, drain: bool) {
    LET_GO[0].fetch_add(n, Relaxed);
    LET_GO[1].fetch_add(bytes, Relaxed);
    if drain {
        LET_GO[2].fetch_add(n, Relaxed);
        LET_GO[3].fetch_add(bytes, Relaxed);
    }
}

/// The event the system sets when it changes the budget (a raw handle; 0:
/// none).
static EVENT: AtomicUsize = AtomicUsize::new(0);
/// Budget changes the system said, since the start.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Whether buffers of ours that nothing needed for a while go back to the
/// system (`VICTORY_TRIM_IDLE`, on; `0`: kept, as before; A/B-able): the
/// spares each maker kept at the most it ever needed at once
/// ([`idle_beyond`], [`Spare`]). At the end of
/// play-20261128-164643-fast-softpages, with the card at 89 % of its budget
/// and its sweep letting textures go, they were
/// - of the card's memory 248 MB of buffers what goes up is copied through
///   (`host::upq`; one of 216 MB, for the megabyte or two a submission
///   sends), 257 MB of buffers views of targets in another format are copied
///   through (`texture::alias`), and up to 64 MB of spare batch buffers;
/// - of the PC's memory 584 MB of what submissions send (`host::send`; one
///   buffer of 512 MB), and 896 MB of staging blocks for 74 MB of staging.
pub(crate) fn trim_idle() -> bool {
    crate::toggled!("VICTORY_TRIM_IDLE")
}

/// How long something of ours must have been unused to go ([`trim_idle`]).
pub(crate) const TRIM_AFTER_MS: u64 = 10_000;

/// Of `things` (bytes, and how long each has been unused in ms), those to
/// let go: unused for [`TRIM_AFTER_MS`] or longer, the biggest first, until
/// all that is left comes to `keep` bytes or less.
pub(crate) fn idle_beyond(things: &[(u64, u64)], keep: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..things.len()).filter(|&i| things[i].1 >= TRIM_AFTER_MS).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(things[i].0));
    let mut left: u64 = things.iter().map(|t| t.0).sum();
    let mut go = Vec::new();
    for i in order {
        if left <= keep {
            break;
        }
        left -= things[i].0;
        go.push(i);
    }
    go
}

/// The spares of something interchangeable that nobody needed lately: the
/// fewest there were at any taking since they were last asked about.
pub(crate) struct Spare {
    fewest: usize,
    since: u64,
}

impl Spare {
    pub(crate) const fn new() -> Spare {
        Spare { fewest: usize::MAX, since: 0 }
    }

    /// One is taken (or given back): `left` spares are there after it.
    pub(crate) fn left(&mut self, left: usize) {
        self.fewest = self.fewest.min(left);
    }

    /// At `now` (ms), with `have` spares: how many of them were never needed
    /// in the last [`TRIM_AFTER_MS`]; 0 if that has not passed since they were
    /// last asked about.
    pub(crate) fn unneeded(&mut self, have: usize, now: u64) -> usize {
        let first = self.since == 0;
        if !first && now < self.since.saturating_add(TRIM_AFTER_MS) {
            return 0;
        }
        self.since = now.max(1);
        let fewest = std::mem::replace(&mut self.fewest, have);
        if first { 0 } else { fewest.min(have) }
    }
}

/// Since the start: bytes of the card's memory and of the PC's given back
/// for being unused ([`trim_idle`]).
pub(crate) static TRIMMED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether this process reserves the local video memory Windows offers
/// (`VICTORY_VRAM_RESERVE`, on; `0`: off). Calling
/// `IDXGIAdapter3::SetVideoMemoryReservation` tells WDDM VidMM our minimum
/// working set so background apps cannot trim our budget below it and idle
/// background allocations are demoted out of VRAM first.
pub(crate) fn reserve_on() -> bool {
    crate::toggled!("VICTORY_VRAM_RESERVE")
}

/// Target local VRAM reservation in bytes, or `None` when the current
/// reservation is already close enough to `available` (within 64 MiB and not
/// above it).
fn reservation_target(available: u64, current: u64) -> Option<u64> {
    if available == 0 {
        return None;
    }
    if current == 0 || current > available || available.abs_diff(current) >= (64 << 20) {
        Some(available)
    } else {
        None
    }
}

/// Last local VRAM reservation asked for, in bytes.
static RESERVED: AtomicU64 = AtomicU64::new(0);

/// Reserves up to `AvailableForReservation` on the local VRAM segment
/// (`VICTORY_VRAM_RESERVE`, on). Safe to call at startup and on budget changes.
pub(crate) fn reserve(adapter: &IDXGIAdapter3) -> Option<u64> {
    if !reserve_on() {
        return None;
    }
    use windows::Win32::Graphics::Dxgi::{DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO};
    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
    // SAFETY: plain query on a live adapter.
    unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info) }.ok()?;
    let want = match reservation_target(info.AvailableForReservation, info.CurrentReservation) {
        Some(w) => w,
        None => return Some(info.CurrentReservation),
    };
    // SAFETY: `want <= info.AvailableForReservation` on a live adapter.
    match unsafe { adapter.SetVideoMemoryReservation(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, want) } {
        Ok(()) => {
            let prev = RESERVED.swap(want, Relaxed);
            if prev == 0 || prev.abs_diff(want) >= (256 << 20) {
                tracing::info!(
                    reserved_mb = want >> 20,
                    budget_mb = info.Budget >> 20,
                    "reserved local video memory (VICTORY_VRAM_RESERVE)"
                );
            }
            Some(want)
        }
        Err(e) => {
            static WARNED: OnceLock<()> = OnceLock::new();
            WARNED.get_or_init(|| {
                tracing::warn!(error = %e, want_mb = want >> 20, "could not reserve local video memory (VICTORY_VRAM_RESERVE)");
            });
            None
        }
    }
}

/// Asks the system to set an event of ours whenever it changes the budget
/// of the card's memory (`IDXGIAdapter3::RegisterVideoMemoryBudgetChangeNotificationEvent`):
/// [`budget_changed`] then says so within the sweep's next look.
pub(crate) fn watch(adapter: &IDXGIAdapter3) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        reserve(adapter);
        // (What other programs hold of the card, which the budget leaves
        // out: `crate::others`.)
        // SAFETY: a plain query of a live adapter's description.
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            crate::others::start((desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart), desc.DedicatedVideoMemory as u64);
        }
        // SAFETY: a plain unnamed auto-reset event, kept for the process's
        // life, and handed to a live adapter.
        unsafe {
            let event = match windows::Win32::System::Threading::CreateEventW(None, false, false, windows::core::PCWSTR::null()) {
                Ok(event) => event,
                Err(e) => {
                    tracing::warn!(error = %e, "no event for the card's budget changes");
                    return;
                }
            };
            match adapter.RegisterVideoMemoryBudgetChangeNotificationEvent(event) {
                Ok(_) => {
                    EVENT.store(event.0 as usize, Relaxed);
                    tracing::info!("the system says when it changes the card's budget (VICTORY_VRAM_POLICY)");
                }
                Err(e) => tracing::warn!(error = %e, "the system does not say when it changes the card's budget"),
            }
        }
    });
}

/// Whether the system changed the budget since the last asking ([`watch`]).
pub(crate) fn budget_changed() -> bool {
    let event = EVENT.load(Relaxed);
    if event == 0 || !on() {
        return false;
    }
    // SAFETY: our own event, never closed.
    let set = unsafe {
        windows::Win32::System::Threading::WaitForSingleObject(windows::Win32::Foundation::HANDLE(event as *mut _), 0)
            == windows::Win32::Foundation::WAIT_OBJECT_0
    };
    if set {
        CHANGES.fetch_add(1, Relaxed);
    }
    set
}

/// Whether render targets, depth and textures the card writes are the last
/// the system moves out of the card's memory (`VICTORY_VRAM_PRIORITY`, on;
/// `0`: all of the same priority, as before).
fn priority_on() -> bool {
    crate::toggled!("VICTORY_VRAM_PRIORITY")
}

/// Textures given the high priority ([`keep_first`]), and those refused.
static KEPT_FIRST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Makes `object` (a render target, depth or a texture the card writes) one
/// of the last the system moves out of the card's memory when it has to
/// (`ID3D12Device1::SetResidencyPriority`, high). Textures the title fills
/// stay at the normal priority: they can be read over the bus a while, and
/// the policy lets them go first.
pub(crate) fn keep_first(device: &ID3D12Device, object: &ID3D12Resource) {
    if !on() || !priority_on() {
        return;
    }
    let (Ok(device), Ok(pageable)) = (device.cast::<ID3D12Device1>(), object.cast::<ID3D12Pageable>()) else {
        return;
    };
    let objects = [Some(pageable)];
    let priorities = [D3D12_RESIDENCY_PRIORITY_HIGH];
    // SAFETY: one live object and one priority.
    let set = unsafe { device.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
    KEPT_FIRST[usize::from(set.is_err())].fetch_add(1, Relaxed);
}

/// What the policy's line says of "the rest" (`rest` bytes of the `used`
/// the system counts, past the classes the line names): how much of it the
/// ledger notes as other objects of ours (`noted`: every byte of the card's
/// memory it notes, the classes' among them) and how much nobody notes.
///
/// At the end of play-20261128-105108-fast-softpages the rest was 2,816 MB:
/// the ledger noted 8,318 MB of the 10,205 in use, so 1,887 MB was nobody's
/// (the driver, pipelines, the host lists' command memory, descriptor heaps
/// before they were noted) and about 930 MB were buffers of ours the
/// classes leave out (indirect batches 289 MB, alias copies 257 MB, the up
/// queue's bounce buffer 256 MB, per-list budget words 109 MB). The one
/// "rest" figure could not tell those apart.
fn rest_split(rest: u64, used: u64, noted: Option<u64>) -> String {
    let Some(noted) = noted else {
        return "the ledger is off (VICTORY_VRAM_LEDGER=0): no split".to_owned();
    };
    let nobodys = used.saturating_sub(noted).min(rest);
    format!(
        "of it {} MB other objects of ours the ledger notes, by maker in its line; {} MB noted by nobody: the driver, pipelines, command memory",
        (rest - nobodys) >> 20,
        nobodys >> 20
    )
}

/// Once a second (the sweep): counts the looks over the budget and over the
/// line, and every five seconds says where the card's memory goes.
pub(crate) fn tick(memory: Option<[u64; 4]>) {
    if !on() {
        return;
    }
    // Looks; over the budget; over the line.
    static LOOKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    // At the line before: when, textures let go and their bytes, of them
    // over the line and their bytes, blocks let go, budget changes, looks.
    static BEFORE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
    let Some([budget, used, _, shared]) = memory else { return };
    let line = budget / 100 * target_percent();
    LOOKS[0].fetch_add(1, Relaxed);
    LOOKS[1].fetch_add(u64::from(used > budget), Relaxed);
    LOOKS[2].fetch_add(u64::from(used > line), Relaxed);
    let now = crate::host::now_ms();
    let last = BEFORE[0].load(Relaxed);
    if now < last + 5_000 || BEFORE[0].compare_exchange(last, now, Relaxed, Relaxed).is_err() {
        return;
    }
    let u = crate::pool::usage();
    let looks = LOOKS.each_ref().map(|l| l.load(Relaxed));
    let counts = [
        LET_GO[0].load(Relaxed),
        LET_GO[1].load(Relaxed),
        LET_GO[2].load(Relaxed),
        LET_GO[3].load(Relaxed),
        u.released,
        CHANGES.load(Relaxed),
        looks[0],
        looks[1],
        looks[2],
    ];
    let mut since = [0u64; 9];
    for ((s, &c), before) in since.iter_mut().zip(&counts).zip(&BEFORE[1..]) {
        *s = c.saturating_sub(before.swap(c, Relaxed));
    }
    let mb = |b: u64| b >> 20;
    let all_textures = crate::resource::HOST_TEXTURES[1].load(Relaxed);
    let filled = crate::resource::KINDS[1].load(Relaxed);
    let targets = all_textures.saturating_sub(filled);
    let blocks = u.bytes();
    let outside = filled.saturating_sub(u.live) + crate::tiles::given_total();
    let [buffers, bvh] = crate::shadow::vram_breakdown();
    // (With what was measured around the swap chain and the upscaler's
    // contexts, `crate::ledger::measured`.)
    let measured = crate::ledger::measured_total().max(0) as u64;
    // (Saturating: counts that tests' threads move at once can wrap.)
    let known = [targets, blocks, outside, buffers, bvh, measured].into_iter().fold(0u64, u64::saturating_add);
    let percent = |part: u64| (part * 100).checked_div(budget).unwrap_or(0);
    let rest = used.saturating_sub(known);
    let rest_parts = rest_split(rest, used, crate::ledger::on().then(|| crate::ledger::totals()[0]));
    tracing::info!(
        "video memory policy (VICTORY_VRAM_POLICY): budget {} MB, aiming under {} MB ({}%; new textures made up to {}%, VICTORY_VRAM_GAP={}), in use {} MB ({}% of the budget), {} MB of the PC's shared with the card; ours: render targets, depth and textures the card writes {} MB; blocks of textures {} MB ({} of textures, {} given back and resting, {} empty blocks kept of {} {} MB, holes {} MB = {}% of the blocks in use, {} MB of them in blocks under half full); textures the title fills outside blocks {} MB; buffers' copies in the card's memory {} MB, ray tracing arenas {} MB, swap chain and upscaler contexts as measured {} MB; the rest (driver, pipelines, descriptor heaps, the layer's other buffers...) {} MB ({}); in the last {} looks: {} over the budget, {} over the line; {} textures let go {} MB, {} of them {} MB over the line, {} blocks given back to the system, {} budget changes said; textures kept first by residency priority (VICTORY_VRAM_PRIORITY): {} ({} refused)",
        mb(budget),
        mb(line),
        target_percent(),
        room_percent(),
        u8::from(gap_on()),
        mb(used),
        percent(used),
        mb(shared),
        mb(targets),
        mb(blocks),
        mb(u.live),
        mb(u.resting),
        u.empty,
        u.blocks,
        mb(u.empty_bytes()),
        mb(u.holes),
        u.fragmentation(),
        mb(u.sparse_holes),
        mb(outside),
        mb(buffers),
        mb(bvh),
        mb(measured),
        mb(rest),
        rest_parts,
        since[6],
        since[7],
        since[8],
        since[0],
        mb(since[1]),
        since[2],
        mb(since[3]),
        since[4],
        since[5],
        KEPT_FIRST[0].load(Relaxed),
        KEPT_FIRST[1].load(Relaxed),
    );
    let again = crate::descriptor::AGAIN_KINDS.each_ref().map(|a| a.load(Relaxed));
    let small = crate::draw::HEAP_TEXTURES_SMALL.each_ref().map(|a| a.load(Relaxed));
    let pressed = crate::resource::PRESSED.each_ref().map(|a| a.load(Relaxed));
    tracing::info!(
        "residency (VICTORY_VRAM_POLICY), since the start: textures whose view was written into a slot again or into many (VICTORY_WAITING_AGAIN): made {} the title fills {} MB, {} targets {} MB (VICTORY_WAITING_AGAIN_WRITES=1, VICTORY_WAITING_AGAIN_TARGETS=1); left waiting for a recorded command that writes them (their copy would hold nothing yet): {} targets slots only read {} MB of title memory, {} targets a slot writes {} MB, of all those {} made later by a pass; blocks of textures repacked (VICTORY_POOL_REPACK): {} copies {} MB moved into fuller blocks, {} sparse blocks so emptied; textures the card had no room for: {} made at a few levels {} MB (VICTORY_FULL_SMALL_KB), {} made due again for their levels once it had room; {} sweeps let go of copies nothing holds for {} MB asked by textures held back (VICTORY_EVICT_FOR_ROOM); {} slots showed the stand-in rather than another texture while the card had no room (VICTORY_FULL_STANDIN); copies made with fewer levels than their view shows for the card's pressure (512 from halfway between the line drained to and the one new textures stop at, or with VICTORY_LEVELS_MIDWAY=0 from the former): {} at most 1,024 texels a side, {} at 512, {} at 256, {} by VICTORY_TEXTURE_MAX",
        again[0],
        mb(again[1]),
        again[2],
        mb(again[3]),
        again[4],
        mb(again[5]),
        again[6],
        mb(again[7]),
        again[8],
        REPACKED[0].load(Relaxed),
        mb(REPACKED[1].load(Relaxed)),
        REPACKED[2].load(Relaxed),
        small[0],
        mb(small[1]),
        small[2],
        URGENT[0].load(Relaxed),
        mb(URGENT[1].load(Relaxed)),
        crate::descriptor::host::UNKEPT_FULL.load(Relaxed),
        pressed[0],
        pressed[1],
        pressed[2],
        pressed[3],
    );
    // (`VICTORY_VRAM_OTHERS`: what other programs hold of the card, the
    // budget's other side.)
    if let Some(sample) = crate::others::last() {
        tracing::info!("{}", crate::others::line(&sample, budget, used));
    }
    // (`VICTORY_VRAM_LEDGER`: what keeps the textures of sparse blocks in
    // them, and every object by what made it, `crate::ledger`.)
    if crate::ledger::on() {
        let c = crate::resource::BLOCK_CENSUS.each_ref().map(|c| c.load(Relaxed));
        let [local, shared_noted] = crate::ledger::totals();
        tracing::info!(
            "blocks of textures under half full (VICTORY_VRAM_LEDGER): {} of {} MiB, their textures {} MB held by a slot or a list or copied into (the sweep never lets those go), {} MB used within a second, {} MB idle; {} of those blocks hold nothing held ({} MB of holes the sweep could give back by letting their textures go), the census walked {} ms; emptied under the line (VICTORY_POOL_EVACUATE=1, {}): {} textures {} MB since the start; of the card's memory in use, {} MB is not noted by the ledger (the driver, pipelines, descriptor heaps, swap chain, what the layer makes elsewhere), and of the PC's memory shared with the card {} MB (the command allocators of the host lists among it: what each list's longest recording took, kept while the list lives)",
            c[0],
            u.block >> 20,
            mb(c[1]),
            mb(c[2]),
            mb(c[3]),
            c[4],
            mb(c[5]),
            c[6],
            if evacuate_on() { "on" } else { "off" },
            EVACUATED[0].load(Relaxed),
            mb(EVACUATED[1].load(Relaxed)),
            mb(used.saturating_sub(local)),
            mb(shared.saturating_sub(shared_noted)),
        );
        if let Some(line) = crate::ledger::line() {
            tracing::info!("{line}");
        }
        let [waits, us, longest] = crate::resource::TEXTURES_WAITED.each_ref().map(|n| n.load(Relaxed));
        tracing::info!(
            "the table of title textures (the sweep's looks hold it, a texture made or released takes it), since the start: waited for {waits} times, {} ms in all, the longest {longest} us",
            us / 1000
        );
        tracing::info!(
            "buffers of ours given back as nothing needed them for {} s (VICTORY_TRIM_IDLE={}), since the start: {} MB of the card's memory, {} MB of the PC's; alive now of what views in another format are copied through: {} in {} buffers, of small textures placed at 64 KiB: {}",
            TRIM_AFTER_MS / 1000,
            u8::from(trim_idle()),
            mb(TRIMMED[0].load(Relaxed)),
            mb(TRIMMED[1].load(Relaxed)),
            format_args!("{} MB", mb(crate::texture::through_bytes().1)),
            crate::texture::through_bytes().0,
            crate::pool::small_line(),
        );
        let [idle, idle_bytes, free, free_bytes] = crate::shadow::windows_idle(30_000);
        tracing::info!(
            "windows of title memory unused for 30 s: {} {} MB, of them {} {} MB held by no list and no slot (let go after VICTORY_WINDOW_IDLE_S={} s while the windows come to more than {} MB); so let go since the start: {}, of them asked for again {} (their buffers made in {} ms in all, the longest {} us, the copy from title memory not counted)",
            idle,
            mb(idle_bytes),
            free,
            mb(free_bytes),
            crate::shadow::window_idle_s(),
            mb(crate::shadow::WINDOWS_MANY),
            crate::shadow::RULED_COUNTS[0].load(Relaxed),
            crate::shadow::RULED_COUNTS[1].load(Relaxed),
            crate::shadow::RULED_COUNTS[2].load(Relaxed) / 1000,
            crate::shadow::RULED_COUNTS[3].load(Relaxed),
        );
        let [windows, window_bytes, tails, grid] = crate::shadow::window_trim();
        tracing::info!(
            "windows of title memory outside buffers (the PC's memory the card reads through them): {} alive {} MB; of that, tails (VICTORY_WINDOW_TAILS=1) would leave out about {} MB below the lowest ask of the windows asked for without a length, and a 1 MiB grid (VICTORY_WINDOW_KB=1024) about {} MB outside the asks of the others",
            windows,
            mb(window_bytes),
            mb(tails),
            mb(grid),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn levels_are_given_up_when_two_looks_a_second_apart_agree() {
        let mut seen = std::collections::HashMap::new();
        let a = Excess { at: 1, bytes: 8, without: 2 };
        let b = Excess { at: 2, bytes: 8, without: 2 };
        assert_eq!(settled(&mut seen, &[(a, 1)], 10_000), []);
        assert_eq!(settled(&mut seen, &[(a, 1), (b, 1)], 10_999), []);
        assert_eq!(settled(&mut seen, &[(a, 1), (b, 1)], 11_000), [a]);
        // Another level is another finding: from then on.
        assert_eq!(settled(&mut seen, &[(b, 2)], 12_000), []);
        assert_eq!(settled(&mut seen, &[(b, 2)], 13_000), [b]);
        // Found long ago is found no more.
        assert_eq!(settled(&mut seen, &[(a, 1)], 50_000), []);
    }

    /// What new textures are admitted up to must lie above what the sweep
    /// drains to, whatever is set and whatever is kept for targets (256 MB
    /// once a world is up, up to 3 GB before): both count the same `kept`.
    /// At a use in between, textures are made and the sweep lets go.
    #[test]
    fn new_textures_have_room_above_the_line_the_sweep_drains_to() {
        let between = |budget: u64, kept: u64, (drain, room): (u64, u64)| {
            let admits = admits_to(budget, room, kept, 0);
            // The last byte that is admitted, and one a point of the budget
            // lower: the sweep is at work at both.
            [admits.saturating_sub(1), admits.saturating_sub(budget / 100)]
                .into_iter()
                .all(|used| plan(budget, used, 0, kept, 0, drain).drain && plan(budget, used, 0, kept, 0, drain).most > 0)
        };
        for budget in [4_096 * MB, 8_192 * MB, 11_354 * MB, 15_419 * MB, 24_576 * MB] {
            for kept in [0, 256 * MB, 1_024 * MB, 3_072 * MB] {
                assert!(between(budget, kept, lines_for(None, None, true)), "{budget} {kept}");
                for target in [0, 60, 85, 90, 95, 98, 200] {
                    for room in [0, 50, 85, 90, 93, 97, 200] {
                        let lines = lines_for(Some(target), Some(room), true);
                        assert!(lines.1 >= lines.0 + LEAST_GAP, "{target} {room}: {lines:?}");
                        assert!(between(budget, kept, lines), "{budget} {kept} {target} {room}: {lines:?}");
                    }
                }
            }
            // The two lines at 90, of before: the sweep is idle at every use
            // at which a texture is admitted.
            assert!(!between(budget, 256 * MB, lines_for(None, None, false)));
            assert!(!between(budget, 256 * MB, lines_for(Some(90), Some(88), false)));
        }
        assert_eq!(lines_for(None, None, true), (85, 93));
        assert_eq!(lines_for(None, None, false), (90, 90));
    }

    #[test]
    fn under_the_line_the_rule_of_before_with_only_usable_room_free() {
        // 10,000 MB of 15,000: under 90 %; with 3,000 usable, 7,000 by the
        // rule of before: under 85 %, kept ten minutes.
        let p = plan(15_000 * MB, 10_000 * MB, 3_000 * MB, 0, 0, 90);
        assert_eq!(p, Plan { idle_ms: 600_000, most: u64::MAX, drain: false, empties_only: false });
        // Holes in sparse blocks are not usable: 13,000 is past 85 % of
        // 15,000, under the line of 13,500.
        let p = plan(15_000 * MB, 13_000 * MB, 0, 0, 0, 90);
        assert!(!p.drain);
        assert_eq!(p.idle_ms, 5_000);
        assert_eq!(p.most, 13_000 * MB - 15_000 * MB / 100 * 80);
    }

    #[test]
    fn over_the_line_what_is_over_goes_less_what_is_going() {
        // Session play-20261127-022645: 11,728 MB in use of 11,353 MB, 228
        // kept for targets; the line is 10,217.
        let budget = 11_353 * MB;
        let line = budget / 100 * 90;
        let p = plan(budget, 11_728 * MB, 2_000 * MB, 228 * MB, 0, 90);
        assert!(p.drain);
        assert_eq!(p.idle_ms, 1_000);
        assert_eq!(p.most, 11_728 * MB + 228 * MB - line);
        // Blocks going back already count against it.
        let q = plan(budget, 11_728 * MB, 0, 228 * MB, 512 * MB, 90);
        assert_eq!(q.most, p.most - 512 * MB);
        // Pending past what is over: nothing more goes.
        assert_eq!(plan(budget, 10_300 * MB, 0, 0, 4_096 * MB, 90).most, 0);
        // Over the line but under 95 %: 2.5 s unused.
        assert_eq!(plan(budget, 10_500 * MB, 0, 0, 0, 90).idle_ms, 2_500);
    }

    #[test]
    fn the_line_follows_the_budget_as_it_falls() {
        // The same use, the budget taken from 15,419 to 11,400 MB by other
        // programs: from keeping everything to draining.
        let used = 11_000 * MB;
        assert!(!plan(15_419 * MB, used, 0, 0, 0, 90).drain);
        let p = plan(11_400 * MB, used, 0, 0, 0, 90);
        assert!(p.drain);
        assert_eq!(p.most, used - 11_400 * MB / 100 * 90);
        // No budget known: the old five seconds, no limit.
        assert_eq!(plan(0, used, 0, 0, 0, 90), Plan { idle_ms: 5_000, most: u64::MAX, drain: false, empties_only: false });
    }

    #[test]
    fn blocks_that_empty_go_first_then_own_memory_then_the_sparsest() {
        const BLOCK: u64 = 64 * MB;
        // (`used`: a moment; the higher the later.)
        let c = |at, block, bytes, used: u64| Candidate { at, block, bytes, idle: 1_000 - used, backing: Backing::Held };
        // Block 0: 10 MB live, all of it candidates (empties). Block 1: 40 MB
        // live, 8 MB candidates. Block 2: 4 MB live, all candidates.
        // Block 3: 60 MB live, 1 MB candidate.
        let live = [10 * MB, 40 * MB, 4 * MB, 60 * MB];
        let candidates = [
            c(1, Some(0), 6 * MB, 50),
            c(2, Some(0), 4 * MB, 10),
            c(3, Some(1), 8 * MB, 5),
            c(4, None, 2 * MB, 70),
            c(5, Some(2), 4 * MB, 90),
            c(6, None, 3 * MB, 20),
            c(7, Some(3), MB, 1),
        ];
        let order = drain_order(&candidates, &live, BLOCK, false, false);
        let ats: Vec<usize> = order.iter().map(|o| o.0).collect();
        // Block 2 (4 MB live) before block 0 (10 MB), the older first in a
        // block; then own memory, older first; then block 1 (5 eighths)
        // before block 3 (7 eighths).
        assert_eq!(ats, [5, 2, 1, 6, 4, 3, 7]);
        // A block emptied gives back the whole of it, in shares.
        assert_eq!(order[0].1, BLOCK);
        assert!(BLOCK - (order[1].1 + order[2].1) < 2);
        assert_eq!(order[3].1, 3 * MB);
        assert_eq!(order[5].1, 8 * MB);
        // Evacuating: only those that empty their block.
        let order = drain_order(&candidates, &live, BLOCK, true, false);
        assert_eq!(order.iter().map(|o| o.0).collect::<Vec<_>>(), [5, 2, 1]);
    }

    #[test]
    fn what_is_unused_for_long_goes_the_biggest_first() {
        let long = TRIM_AFTER_MS;
        let things = [(216 * MB, long + 1), (8 * MB, long), (16 * MB, 40), (512 * MB, long - 1)];
        // What was needed lately stays, however big.
        assert_eq!(idle_beyond(&things, 0), [0, 1]);
        assert_eq!(idle_beyond(&things, 540 * MB), [0]);
        assert_eq!(idle_beyond(&things, 752 * MB), Vec::<usize>::new());
        assert_eq!(idle_beyond(&[], 0), Vec::<usize>::new());
    }

    #[test]
    fn spares_nobody_took_in_a_while_are_unneeded() {
        let mut spare = Spare::new();
        // The first asking begins the count.
        assert_eq!(spare.unneeded(64, 1_000), 0);
        // 64 there, 50 taken at most at once, all given back.
        spare.left(14);
        spare.left(64);
        assert_eq!(spare.unneeded(64, 5_000), 0, "not long enough");
        assert_eq!(spare.unneeded(64, 11_000), 14);
        // Nothing taken since: all of the 50 left.
        assert_eq!(spare.unneeded(50, 21_000), 50);
        // All taken at once: none to spare.
        spare.left(0);
        assert_eq!(spare.unneeded(50, 31_000), 0);
    }

    /// What the title let go of goes before anything it holds: gone, then
    /// changed, then partly there; and of what it holds the longest unused,
    /// not what lies in the sparsest block.
    #[test]
    fn what_the_title_let_go_of_goes_first() {
        use Backing::*;
        const BLOCK: u64 = 32 * MB;
        // Block 0 full (30 MB), block 1 sparse (4 MB, all of it candidates),
        // block 2 at 10 MB of which 2 MB are candidates.
        let live = [30 * MB, 4 * MB, 10 * MB];
        let c = |at, block: Option<usize>, bytes, idle, backing| Candidate { at, block, bytes, idle, backing };
        let candidates = [
            c(1, Some(1), 4 * MB, 30, Held),
            c(2, Some(0), MB, 3_000, Held),
            c(3, Some(0), MB, 30, Partly),
            c(4, None, MB, 40, Changed),
            c(5, Some(0), MB, 26, Gone),
            c(6, Some(2), 2 * MB, 200, Held),
            c(7, None, MB, 60, Held),
        ];
        let ats = |title| drain_order(&candidates, &live, BLOCK, false, title).into_iter().map(|o| o.0).collect::<Vec<_>>();
        assert_eq!(ats(true), [5, 4, 3, 2, 6, 7, 1]);
        // As before: what empties a block, then memory of its own, then the
        // sparsest block, whatever the title has of it.
        assert_eq!(ats(false), [1, 7, 4, 6, 2, 3, 5]);
        // A block that empties is as old as the copy of it used last.
        let candidates = [
            c(1, Some(1), 2 * MB, 9_000, Held),
            c(2, Some(1), 2 * MB, 30, Held),
            c(3, None, MB, 200, Held),
        ];
        let order = drain_order(&candidates, &live, BLOCK, false, true);
        assert_eq!(order.iter().map(|o| o.0).collect::<Vec<_>>(), [3, 1, 2]);
        // Emptying sparse blocks takes those of blocks that empty alone.
        let order = drain_order(&candidates, &live, BLOCK, true, true);
        assert_eq!(order.iter().map(|o| o.0).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn a_copy_is_backed_by_what_the_title_has_mapped_now() {
        use Backing::*;
        assert_eq!(backing(MB, 0, None, 10), Gone);
        assert_eq!(backing(MB, 0, Some(50), 10), Gone);
        // Its pages changed after the copy was last used, or before.
        assert_eq!(backing(MB, MB, Some(11), 10), Changed);
        assert_eq!(backing(MB, MB, Some(10), 10), Held);
        assert_eq!(backing(MB, MB / 4, Some(11), 10), Changed);
        // The largest level's pages taken out.
        assert_eq!(backing(MB, MB / 4, Some(9), 10), Partly);
        assert_eq!(backing(MB, MB, None, 10), Held);
        // A small texture shares its pages with others: their changes are
        // not its own. Nothing known of its memory: kept.
        assert_eq!(backing(32 << 10, 32 << 10, Some(11), 10), Held);
        assert_eq!(backing(32 << 10, 0, Some(11), 10), Gone);
        assert_eq!(backing(0, 0, Some(11), 10), Held);
    }

    #[test]
    fn copies_lose_the_levels_the_title_let_go_of_the_largest_first() {
        let e = |at, bytes, without| Excess { at, bytes, without };
        let copies = [
            e(1, 1_398_102, 349_526),
            e(2, 5_592_405, 1_398_102),
            // A level whose loss gives back little, and one that gives
            // nothing (or whose other levels are not smaller): left.
            e(3, 43_690, 10_922),
            e(4, 4 * MB, 3 * MB),
            e(5, MB, MB),
            e(6, MB, 2 * MB),
        ];
        assert_eq!(shrink_order(&copies, u64::MAX, u64::MAX), [2, 1]);
        // Enough given back by the first; or no room for both new copies.
        assert_eq!(shrink_order(&copies, MB, u64::MAX), [2]);
        assert_eq!(shrink_order(&copies, u64::MAX, 1_500_000), [2]);
        // The first always, however little may be made.
        assert_eq!(shrink_order(&copies, u64::MAX, 0), [2]);
        assert_eq!(shrink_order(&copies, 0, u64::MAX), Vec::<usize>::new());
    }

    #[test]
    fn sparse_blocks_are_evacuated_only_between_80_percent_and_the_line() {
        const BLOCK: u64 = 64 * MB;
        let budget = 12_978 * MB;
        // Session play-20261127-165235's holes, at 85 % of the budget.
        let used = budget / 100 * 85;
        let p = evacuation(budget, used, 2_300 * MB, BLOCK, 90).unwrap();
        assert_eq!(p, Plan { idle_ms: 5_000, most: 4 * BLOCK, drain: true, empties_only: true });
        // Few holes: half of them.
        assert_eq!(evacuation(budget, used, 5 * BLOCK, BLOCK, 90).unwrap().most, 5 * BLOCK / 2);
        // Under four blocks of holes, under 80 %, over the line (the drain's
        // part), or no budget known: nothing.
        assert_eq!(evacuation(budget, used, 3 * BLOCK, BLOCK, 90), None);
        assert_eq!(evacuation(budget, budget / 100 * 79, 2_300 * MB, BLOCK, 90), None);
        assert_eq!(evacuation(budget, budget / 100 * 91, 2_300 * MB, BLOCK, 90), None);
        assert_eq!(evacuation(0, used, 2_300 * MB, BLOCK, 90), None);
    }

    #[test]
    fn textures_held_back_make_the_sweep_let_go_of_as_much_at_once() {
        // Nothing asked: the plan as it is.
        let keep = Plan { idle_ms: 600_000, most: u64::MAX, drain: false, empties_only: false };
        assert_eq!(urgent(keep, 0), keep);
        // Under the line: what was asked, of copies unused for half a second.
        assert_eq!(urgent(keep, 40 * MB), Plan { idle_ms: URGENT_IDLE_MS, most: 40 * MB, drain: true, empties_only: false });
        // Over the line already: the more of the two.
        let drain = Plan { idle_ms: 1_000, most: 300 * MB, drain: true, empties_only: false };
        assert_eq!(urgent(drain, 40 * MB).most, 300 * MB);
        assert_eq!(urgent(drain, 900 * MB).most, 900 * MB);
        assert_eq!(urgent(drain, 40 * MB).idle_ms, URGENT_IDLE_MS);
        // Evacuating sparse blocks: replaced by the drain for what was asked.
        let evacuate = Plan { idle_ms: 5_000, most: 256 * MB, drain: true, empties_only: true };
        assert_eq!(urgent(evacuate, 40 * MB), Plan { idle_ms: URGENT_IDLE_MS, most: 40 * MB, drain: true, empties_only: false });
    }

    #[test]
    fn whole_sparse_blocks_are_moved_the_emptiest_first_from_80_percent() {
        const BLOCK: u64 = 32 * MB;
        let m = |at, block, bytes, movable| Movable { at, block, bytes, movable };
        // Block 0: 10 MB live, all movable. Block 1: 4 MB, movable. Block 2:
        // 6 MB, one copy that cannot move. Block 3: 20 MB (over half full).
        // Block 4: 8 MB, of which only 5 MB is among the copies (a texture
        // the title does not fill holds the rest).
        let live = [10 * MB, 4 * MB, 6 * MB, 20 * MB, 8 * MB];
        let copies = [
            m(1, 0, 6 * MB, true),
            m(2, 0, 4 * MB, true),
            m(3, 1, 4 * MB, true),
            m(4, 2, 5 * MB, true),
            m(5, 2, MB, false),
            m(6, 3, 20 * MB, true),
            m(7, 4, 5 * MB, true),
        ];
        let budget = 11_768 * MB;
        let used = budget / 100 * 94;
        let (order, emptied) = repack_order(&copies, &live, BLOCK, budget, used, 1_288 * MB, 64 * MB);
        assert_eq!((order, emptied), (vec![3, 1, 2], 2));
        // Up to `most`: the first block always, then what fits.
        let (order, emptied) = repack_order(&copies, &live, BLOCK, budget, used, 1_288 * MB, 8 * MB);
        assert_eq!((order, emptied), (vec![3], 1));
        // Under 80 %, or few holes: nothing.
        assert_eq!(repack_order(&copies, &live, BLOCK, budget, budget / 100 * 79, 1_288 * MB, 64 * MB).0, Vec::<usize>::new());
        assert_eq!(repack_order(&copies, &live, BLOCK, budget, used, 3 * BLOCK, 64 * MB).0, Vec::<usize>::new());
    }

    #[test]
    fn the_rest_is_split_into_ours_and_nobodys() {
        // The end of play-20261128-105108-fast-softpages: 10,205 MB in use,
        // 2,816 MB of it the rest, 8,318 MB noted by the ledger.
        let line = rest_split(2_816 * MB, 10_205 * MB, Some(8_318 * MB));
        assert!(line.starts_with("of it 929 MB other objects of ours"), "{line}");
        assert!(line.contains("1887 MB noted by nobody"), "{line}");
        // Counts taken a moment apart: nobody's never more than the rest.
        let line = rest_split(100 * MB, 10_205 * MB, Some(8_318 * MB));
        assert!(line.starts_with("of it 0 MB"), "{line}");
        assert!(rest_split(MB, MB, None).contains("no split"));
    }

    #[test]
    fn a_block_with_a_texture_held_is_not_counted_as_emptied() {
        const BLOCK: u64 = 64 * MB;
        let candidate = |at, block, bytes| Candidate { at, block: Some(block), bytes, idle: 100, backing: Backing::Held };
        let order = drain_order(&[candidate(1, 0, 5 * MB)], &[6 * MB], BLOCK, false, false);
        assert_eq!(order, [(1, 5 * MB)]);
        // A block number the snapshot does not have: as a partial one.
        let order = drain_order(&[candidate(2, 9, MB)], &[6 * MB], BLOCK, false, true);
        assert_eq!(order, [(2, MB)]);
    }

    #[test]
    fn reservation_target_updates_when_needed() {
        assert_eq!(reservation_target(0, 0), None);
        assert_eq!(reservation_target(8000 * MB, 0), Some(8000 * MB));
        // Within 64 MiB and not exceeding available: no redundant call.
        assert_eq!(reservation_target(8000 * MB, 7960 * MB), None);
        // Exceeds available: shrink down to available.
        assert_eq!(reservation_target(7500 * MB, 8000 * MB), Some(7500 * MB));
        // Grew by >= 64 MiB: grow reservation.
        assert_eq!(reservation_target(8200 * MB, 8000 * MB), Some(8200 * MB));
    }

    #[test]
    fn reserves_local_vram_on_host_adapter() {
        let Some(host) = crate::host::host() else { return };
        if let Some([own, _]) = host.video_memory_groups() {
            eprintln!(
                "local VRAM: budget={} MB, used={} MB, available_for_reservation={} MB, reserved={} MB",
                own[0] >> 20,
                own[1] >> 20,
                own[2] >> 20,
                own[3] >> 20,
            );
            assert!(own[3] > 0, "CurrentReservation should be non-zero after Host init");
        }
    }
}
