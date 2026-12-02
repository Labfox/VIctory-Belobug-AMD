//! Textures shaders write that the title's own code then reads on the CPU.
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's ocean is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what boats float on; it read memory
//! nothing had written (run rw1, `VICTORY_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and boats sank.
//!
//! For textures of the kinds in `VICTORY_TEXTURE_BACK` (comma-separated
//! `<width>x<height>f<format>`; unset or `1`: the four water formats found by
//! the upstream trace; `0`: none), a list in which shaders write one copies it
//! into a read-back buffer of ours when it closes, and once the list has run
//! the texels are tiled into the texture's title memory in the console's
//! layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// The way of 11:55, on the streaming path of that build
/// (`crate::soft::streaming_1155`, the table of streamed pages off).
mod legacy;

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("VICTORY_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (VICTORY_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    !kinds.is_empty()
        && crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k))
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
struct Ticket {
    owner: usize,
    at: usize,
    end: usize,
    valid: AtomicBool,
}

/// The tickets alive and valid, by where their memory starts (and a number
/// of their own), with the longest span any of them had.
///
/// A list of them, walked whole and pruned of dead ones at every change of
/// mapping, was what the page copier did 7.5 % of its time in the freezes of
/// play-20261127-165235 (`Vec::retain` under `remapped`, called for every
/// page it maps or unmaps): copies waiting to be tiled in hold their tickets,
/// and the list grew. By address, a change looks only at the tickets that
/// may overlap it; a ticket made invalid leaves, and dead ones go as they
/// are met and at every [`PRUNE_EVERY`]th ticket made.
struct Tickets {
    by_at: std::collections::BTreeMap<(usize, u64), Weak<Ticket>>,
    next: u64,
    longest: usize,
}

static TICKETS: Mutex<Tickets> = Mutex::new(Tickets { by_at: std::collections::BTreeMap::new(), next: 0, longest: 0 });
static TRACKING: AtomicBool = AtomicBool::new(false);
const PRUNE_EVERY: u64 = 256;

/// A ticket for title memory `[at, end)` of `owner`: in [`TICKETS`], or in
/// the list of 11:55 on that build's streaming path ([`legacy`]). (Taken in
/// [`Target::new`], one way or the other.)
#[cfg(test)]
fn track(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    if crate::soft::streaming_1155() {
        return legacy::track(owner, at, end);
    }
    track_by_at(owner, at, end)
}

/// [`track`] in [`TICKETS`].
fn track_by_at(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let ticket = Arc::new(Ticket { owner, at, end, valid: AtomicBool::new(true) });
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    tickets.next += 1;
    if tickets.next.is_multiple_of(PRUNE_EVERY) {
        tickets.by_at.retain(|_, weak| weak.upgrade().is_some_and(|t| t.valid.load(Ordering::Relaxed)));
    }
    let id = tickets.next;
    tickets.longest = tickets.longest.max(end.saturating_sub(at));
    tickets.by_at.insert((at, id), Arc::downgrade(&ticket));
    TRACKING.store(true, Ordering::Relaxed);
    ticket
}

/// Makes invalid the tickets in `keys` (by [`Tickets::by_at`]) that `matches`
/// says, and takes them and the dead ones out.
fn invalidate_in(tickets: &mut Tickets, keys: Vec<(usize, u64)>, matches: impl Fn(&Ticket) -> bool) {
    for key in keys {
        let gone = match tickets.by_at.get(&key).and_then(Weak::upgrade) {
            Some(ticket) if matches(&ticket) => {
                ticket.valid.store(false, Ordering::Release);
                true
            }
            Some(_) => false,
            None => true,
        };
        if gone {
            tickets.by_at.remove(&key);
        }
    }
}

pub(crate) fn released(owner: usize) {
    if crate::soft::streaming_1155() {
        return legacy::released(owner);
    }
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    let keys: Vec<(usize, u64)> = tickets.by_at.keys().copied().collect();
    invalidate_in(&mut tickets, keys, |ticket| ticket.owner == owner);
}

pub(crate) fn replaced(at: usize) {
    if crate::soft::streaming_1155() {
        return legacy::replaced(at);
    }
    replaced_by_at(at);
}

/// [`replaced`] in [`TICKETS`].
fn replaced_by_at(at: usize) {
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    let keys: Vec<(usize, u64)> = tickets.by_at.range((at, 0)..=(at, u64::MAX)).map(|(k, _)| *k).collect();
    invalidate_in(&mut tickets, keys, |ticket| ticket.at == at);
}

pub(crate) fn remapped(at: usize, len: usize) {
    if crate::soft::streaming_1155() {
        return legacy::remapped(at, len);
    }
    remapped_by_at(at, len);
}

/// [`remapped`] in [`TICKETS`].
fn remapped_by_at(at: usize, len: usize) {
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    let end = at.saturating_add(len);
    let mut tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    // Those that start before `end` and late enough to reach past `at`.
    let from = at.saturating_sub(tickets.longest);
    let keys: Vec<(usize, u64)> = tickets.by_at.range((from, 0)..(end, 0)).map(|(k, _)| *k).collect();
    invalidate_in(&mut tickets, keys, |ticket| at < ticket.end && ticket.at < end);
}

/// Copies asked for while a change of mapping was under way, not waited for
/// ([`Target::new`]), since the start.
pub(crate) static AMID_CHANGE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        // On the streaming path of 11:55 (`legacy`): the change of mapping
        // under way is waited for, and held while the ticket is taken.
        if crate::soft::streaming_1155() {
            let _mapping = crate::watch::title_memory_reading();
            let (layout, at, size) = crate::resource::title_texture(resource)?;
            let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
            let ticket = legacy::track(resource as usize, at, end);
            return Some(Self { copy, layout, ticket });
        }
        // The change of mapping under way, if any, is not waited for
        // (`VICTORY_TEXBACK_NOWAIT`, on; 0: waited for, as before). The
        // ticket's place comes from the texture's description, not from what
        // is mapped; a change that told the tickets (`remapped`) before this
        // one was made is one a ticket made just after it (as the waiting did)
        // would not have been told of either, and every change told after is
        // told to this one too (under `TICKETS`). The runtime's changes come
        // thick while an area streams in, and readers wait for a writer that
        // waits for every reader: a fiftieth of the translating threads' wall
        // time, each holding up its list, in the spike of
        // play-20261127-152416 (21:28:49-54, 7 fps). (The first version made
        // such a ticket spent and left the copy out: 38,770 copies in
        // play-20261127-160407, nearly all, the page copier being at work
        // most of the time.)
        let waits = !crate::toggled!("VICTORY_TEXBACK_NOWAIT");
        let changes = crate::watch::changes();
        let reading = crate::watch::title_memory_reading_now().or_else(|| {
            waits.then(|| {
                let _wait = crate::list::thin::timed(crate::list::thin::Cost::Mapping);
                crate::watch::title_memory_reading()
            })
        });
        let (layout, at, size) = crate::resource::title_texture(resource)?;
        let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
        let ticket = track_by_at(resource as usize, at, end);
        if reading.is_none() && (changes % 2 == 1 || crate::watch::changes() != changes) {
            AMID_CHANGE.fetch_add(1, Ordering::Relaxed);
        }
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn owner(&self) -> usize { self.ticket.owner }
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: crate::host::ReadBack,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Back {
    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    let texture = &target.copy.texture;
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels.max(1));
    let subresources = mips * u32::from(desc.DepthOrArraySize.max(1));
    let n = subresources as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        host.device.GetCopyableFootprints(
            &desc,
            0,
            subresources,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        )
    };
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    for (footprint, &rows) in footprints.iter().zip(&rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(rows))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
    }
    let buffer = host.read_back_pooled(total)?;
    let into: &ID3D12Resource = &buffer;
    for (i, footprint) in footprints.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(into) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    Some(Back { buffer, footprints, rows, mips, layout: target.layout, ticket: target.ticket })
}

/// What a texture copied back needs to be tiled into title memory, taken out
/// of the read-back buffer.
struct Landing {
    ticket: Arc<Ticket>,
    layout: victory_formats::texture::Layout,
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    rows: Vec<u32>,
    mips: u32,
    /// The read-back buffer's bytes, as far as the footprints reach.
    linear: Vec<u8>,
}

/// A texture copied back, tiled into a copy of its title bytes without any
/// lock: only the check that its memory was not remapped meanwhile and the
/// write are left, under the mapping lock (`VICTORY_TEXBACK_TILE_FIRST`, on;
/// `0`: read and tiled under the lock, as before). Held for the whole
/// landing, the mapping lock held the page copier up (it takes the page lock,
/// then that one) and the title's threads behind it: holds of status entries
/// for page-mapping copies of 0.6-1.9 s and gameplay that stood (runs
/// play-20261127-1716 to -1745).
struct Tiled {
    ticket: Arc<Ticket>,
    /// The tiled bytes; `None`: tiled under the lock ([`tile_first`] off).
    bytes: Option<Vec<u8>>,
    /// What tiling under the lock needs ([`tile_first`] off).
    landing: Option<Landing>,
}


/// Whether a texture copied back is tiled in on a thread of its own when the
/// runtime is changing a mapping (`VICTORY_TEXBACK_ASIDE`, on; `0`: the relay
/// waits for the mapping, as before). The relay landed every flight behind
/// that wait: in a frame of 9.4 fps it stood 3.4 s of 5 s in it, the
/// submitting thread waited for the relay and the card ran dry (profile of
/// 2026-11-27 16:37, run play-20261127-163312).
fn aside() -> bool {
    crate::toggled!("VICTORY_TEXBACK_ASIDE")
}

/// Landings waiting for the mapping lock, in order.
static WAITING: Mutex<std::collections::VecDeque<Tiled>> = Mutex::new(std::collections::VecDeque::new());
static WAITING_MOVED: std::sync::Condvar = std::sync::Condvar::new();
/// Landings handed to that thread since the start.
static ASIDE: AtomicU64 = AtomicU64::new(0);
/// Landings that replaced an older one of the same texture still waiting.
static SUPERSEDED: AtomicU64 = AtomicU64::new(0);

/// For the page copier's line (`victory_hle`'s xmem): copies of textures
/// waiting to be tiled in now, those handed to the waiting thread and those
/// that replaced an older copy of their texture since the start, and the
/// tickets kept now.
pub fn waiting_now() -> [u64; 4] {
    let waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner()).len() as u64;
    let tickets = TICKETS.lock().unwrap_or_else(|e| e.into_inner()).by_at.len() as u64;
    [waiting, ASIDE.load(Ordering::Relaxed), SUPERSEDED.load(Ordering::Relaxed), tickets]
}

/// Once the list has run, tile its texels back into the same title allocation.
pub(crate) fn land(back: &Back) {
    // On the streaming path of 11:55: landed by the relay, as then.
    if crate::soft::streaming_1155() {
        return legacy::land(back);
    }
    let Some(landing) = take(back).and_then(tile) else { return };
    if !aside() {
        let asking = std::time::Instant::now();
        let mapping = crate::watch::title_memory_reading();
        crate::land::count(crate::land::stat::TEXBACK_WAIT_US, asking.elapsed().as_micros() as u64);
        return land_now(&landing, mapping);
    }
    // In order: none goes ahead of those already waiting.
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    if waiting.is_empty()
        && let Some(mapping) = crate::watch::title_memory_reading_now()
    {
        drop(waiting);
        return land_now(&landing, mapping);
    }
    // Only the newest copy of a texture is worth tiling in: one still waiting
    // for the same texture is replaced in its place, and those whose memory
    // changed meanwhile go. (They piled up behind a mapping lock the page
    // copier takes again and again, each holding its ticket and its texels.)
    waiting.retain(|w| w.ticket.valid.load(Ordering::Relaxed));
    let owner = landing.ticket.owner;
    match waiting.iter_mut().find(|w| w.ticket.owner == owner) {
        Some(older) => {
            *older = landing;
            SUPERSEDED.fetch_add(1, Ordering::Relaxed);
        }
        None => waiting.push_back(landing),
    }
    drop(waiting);
    WAITING_MOVED.notify_one();
    let n = ASIDE.fetch_add(1, Ordering::Relaxed) + 1;
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-texback".into()).spawn(lander);
    });
    if n == 1 || n.is_power_of_two() {
        tracing::info!(
            aside = n,
            "texture readbacks tiled in by a thread of their own while a mapping changes (VICTORY_TEXBACK_ASIDE)"
        );
    }
}

/// The thread that lands what waited for a mapping change.
fn lander() {
    loop {
        let landing = {
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(landing) = waiting.pop_front() {
                    break landing;
                }
                waiting = WAITING_MOVED.wait(waiting).unwrap_or_else(|e| e.into_inner());
            }
        };
        let asking = std::time::Instant::now();
        let mapping = crate::watch::title_memory_reading();
        crate::land::count(crate::land::stat::TEXBACK_WAIT_US, asking.elapsed().as_micros() as u64);
        land_now(&landing, mapping);
    }
}

/// The bytes of `back` taken out of its read-back buffer (ours: no lock).
fn take(back: &Back) -> Option<Landing> {
    let reach = back
        .footprints
        .iter()
        .zip(&back.rows)
        .map(|(f, &rows)| f.Offset as usize + f.Footprint.RowPitch as usize * rows as usize * f.Footprint.Depth as usize)
        .max()?;
    let mut data = std::ptr::null_mut();
    // SAFETY: our read-back buffer, written by the list that has run; the
    // footprints lie in it (checked when the copy was recorded).
    let linear = unsafe {
        if back.buffer.Map(0, None, Some(&mut data)).is_err() || data.is_null() {
            return None;
        }
        let linear = std::slice::from_raw_parts(data.cast::<u8>(), reach).to_vec();
        back.buffer.Unmap(0, None);
        linear
    };
    Some(Landing {
        ticket: back.ticket.clone(),
        layout: back.layout.clone(),
        footprints: back.footprints.clone(),
        rows: back.rows.clone(),
        mips: back.mips,
        linear,
    })
}


static STALE: AtomicU64 = AtomicU64::new(0);

/// A copy dropped because its title memory changed.
fn stale() {
    let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
    if skipped.is_power_of_two() {
        tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
    }
}

/// Whether the reading and tiling happen before the mapping lock ([`Tiled`]).
fn tile_first() -> bool {
    crate::toggled!("VICTORY_TEXBACK_TILE_FIRST")
}

/// `landing` tiled into a copy of its title bytes, without any lock; or,
/// without [`tile_first`], kept to be tiled under the lock.
fn tile(landing: Landing) -> Option<Tiled> {
    if !landing.ticket.valid.load(Ordering::Acquire) {
        stale();
        return None;
    }
    let ticket = landing.ticket.clone();
    if !tile_first() {
        return Some(Tiled { ticket, bytes: None, landing: Some(landing) });
    }
    let bytes = tile_bytes(&landing)?;
    Some(Tiled { ticket, bytes: Some(bytes), landing: None })
}

/// Reads the title bytes the subresources do not cover and tiles the
/// read-back texels over them. (Read without the lock when tiled first: a
/// remap meanwhile invalidates the ticket, which is looked at again before
/// the write.)
fn tile_bytes(landing: &Landing) -> Option<Vec<u8>> {
    let (at, end) = (landing.ticket.at, landing.ticket.end);
    let mut tiled = vec![0u8; end - at];
    if !crate::host::read_into(at as *const u8, &mut tiled) {
        return None;
    }
    for (i, (footprint, &rows)) in landing.footprints.iter().zip(&landing.rows).enumerate() {
        let (mip, slice) = (i as u32 % landing.mips, i as u32 / landing.mips);
        let f = footprint.Footprint;
        let pitch = f.RowPitch as usize;
        let len = pitch * rows as usize * f.Depth as usize;
        let linear = landing.linear.get(footprint.Offset as usize..footprint.Offset as usize + len)?;
        if let Err(e) = landing.layout.tile(&mut tiled, mip, slice, linear, pitch, pitch * rows as usize) {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(?e, mip, slice, "a texture copied back could not be tiled"));
            return None;
        }
    }
    Some(tiled)
}

/// Writes `tiled` into title memory, the mapping held (`_mapping`): looked at
/// again and written under the tickets' lock, which every invalidation
/// takes, so none slips between.
fn land_now(tiled: &Tiled, _mapping: crate::watch::Reading) {
    static COPIED: AtomicU64 = AtomicU64::new(0);
    let late;
    let bytes = match (&tiled.bytes, &tiled.landing) {
        (Some(bytes), _) => bytes,
        (None, Some(landing)) => {
            if !landing.ticket.valid.load(Ordering::Acquire) {
                return stale();
            }
            let Some(bytes) = tile_bytes(landing) else { return };
            late = bytes;
            &late
        }
        (None, None) => return,
    };
    let at = tiled.ticket.at;
    let ticket_guard = TICKETS.lock().unwrap_or_else(|e| e.into_inner());
    if !tiled.ticket.valid.load(Ordering::Acquire) {
        drop(ticket_guard);
        return stale();
    }
    crate::host::copy_mapped(at as *mut u8, bytes.as_ptr(), bytes.len(), true);
    drop(ticket_guard);
    let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
    if copied == 1 || copied.is_multiple_of(128) {
        tracing::info!(copied, bytes = bytes.len(), "texture readback landed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000);
        let next = track(92, 0x2000, 0x3000);
        let far = track(93, 0x4000, 0x5000);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000).valid.load(Ordering::Acquire));
    }

    /// A change in the middle of a long texture's memory, far past where it
    /// starts, finds it; tickets made invalid or dropped leave the index.
    #[test]
    fn a_change_finds_a_ticket_that_starts_long_before() {
        let long = track_by_at(95, 0x10_0000, 0x90_0000);
        let other = track_by_at(96, 0x95_0000, 0x96_0000);
        remapped_by_at(0x80_0000, 0x1000);
        assert!(!long.valid.load(Ordering::Acquire));
        assert!(other.valid.load(Ordering::Acquire));
        let key = |t: &Arc<Ticket>| TICKETS.lock().unwrap().by_at.values().any(|w| w.upgrade().is_some_and(|x| Arc::ptr_eq(&x, t)));
        assert!(!key(&long));
        assert!(key(&other));
        drop(other);
        remapped_by_at(0x95_0000, 0x1000);
        assert!(TICKETS.lock().unwrap().by_at.range((0x95_0000, 0)..=(0x95_0000, u64::MAX)).next().is_none());
    }
}
