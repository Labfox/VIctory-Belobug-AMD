//! Diagnostics: what the draws of chosen programs read, against title
//! memory, when their submission goes to the card
//! (`VICTORY_WATCH_DRAW=<text>[,<text>..]`: programs whose container holds
//! one of the texts, e.g. `VS_corona`).
//!
//! The car lights of play-20261127-182610 were bright in one frame and dim
//! in the next, over and over, with and without `-Fast` and with `-Safe`:
//! something the title keeps twice and uses in turns, of which one copy here
//! may not be what the title wrote. When a watched draw is recorded, what it
//! binds is noted with its list ([`bound`], from `draw.rs`): the buffer
//! ranges of the views its tables hold, its root views, vertex and index
//! buffers, constant buffers (those read in place too) and the memory of the
//! textures it samples. Once the submission's refreshes are done
//! ([`submitted`]), each buffer range's copy (its CPU side: what the card
//! reads, or what was sent to the card's side) is compared with title
//! memory, where the title has not changed it since (it waits for the
//! frame's fence before it writes there again). Ranges read in place, and
//! textures, are only hashed: their title bytes are what the card reads (in
//! place) or what the upload had (textures, not compared here).
//!
//! Logged: when a watched shader is first made and a watched draw first
//! recorded; the first ranges found unlike (address, bytes, first word
//! unlike, title and copy); and every 60 frames, whatever was seen, the
//! counts by frame parity: draws, ranges by kind, those unlike title memory,
//! those whose title bytes changed since last seen and of those the ones
//! back to what they were the time before (A, B, A: kept twice), and the
//! ranges read in one parity of frames alone.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use crate::host::HostList;
use crate::shadow::Shadow;

/// The texts asked for.
fn texts() -> &'static [Vec<u8>] {
    static TEXTS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    TEXTS.get_or_init(|| {
        std::env::var("VICTORY_WATCH_DRAW")
            .map(|v| parse(&v))
            .unwrap_or_default()
    })
}

fn parse(spec: &str) -> Vec<Vec<u8>> {
    spec.split(',').map(str::trim).filter(|t| !t.is_empty()).map(|t| t.as_bytes().to_vec()).collect()
}

fn holds(container: &[u8], texts: &[Vec<u8>]) -> bool {
    texts.iter().any(|t| container.windows(t.len()).any(|w| w == t.as_slice()))
}

/// Whether a shader of this container is watched (logged the first time
/// one is, with its stage and hash).
pub(crate) fn watched(container: &[u8], stage: &str, hash: &str) -> bool {
    let on = holds(container, texts());
    if on {
        static TOLD: AtomicU64 = AtomicU64::new(0);
        if TOLD.fetch_add(1, Relaxed) < 8 {
            tracing::info!(stage, hash, "watched draw (VICTORY_WATCH_DRAW): a shader of a watched program was made");
        }
    }
    on
}

/// What a watched draw reads.
#[derive(Clone)]
pub(crate) enum Read {
    /// A range of a copy of title memory: the copy, address, bytes, and
    /// what reads it.
    Copy(Arc<Shadow>, usize, usize, What),
    /// A range the card reads in place: address, bytes, and what reads it
    /// (`VICTORY_WATCH_MOTION` follows these too: a face's controls are
    /// read in place, 2026-11-28).
    InPlace(usize, usize, What),
    /// The memory of a texture: address, bytes.
    Texture(usize, usize),
    /// A texture's view in a descriptor slot of a table the draw reads.
    Slot(Slot),
}

/// A texture slot a watched draw reads through a table.
#[derive(Clone, Copy)]
pub(crate) struct Slot {
    /// The view heap (title object), the slot, the title's record.
    pub(crate) heap: usize,
    pub(crate) index: u32,
    pub(crate) handle: u64,
    /// Where the shader takes it: stage, root parameter, dword in the table.
    pub(crate) entry: (u8, u8, u32),
    /// At the draw: the title record's key, the title slot's, and their
    /// views' resources (`HostHeap::watch_slot`).
    pub(crate) at_draw: [u64; 4],
    /// The host slot the card reads for it: the title's own (a direct
    /// table) or one of the table the draw made afresh (`fresh`).
    pub(crate) read_at: u32,
    pub(crate) fresh: bool,
    /// What that slot held at the draw, judged by its bytes ([`classify`]).
    pub(crate) class_at_draw: usize,
}

/// What the descriptor bytes the card reads (`shown`) are against those of
/// one made now from the title's record (`fresh`): the same (0), nothing
/// (2: all zero, a null view), another (3), not known (4: no view could be
/// made from the record).
pub(crate) fn classify(shown: &[u8], fresh: Option<&[u8]>) -> usize {
    match fresh {
        Some(fresh) if fresh == shown => 0,
        _ if !shown.is_empty() && shown.iter().all(|&b| b == 0) => 2,
        Some(_) => 3,
        None => 4,
    }
}

impl Read {
    fn kind(&self) -> usize {
        match self {
            Read::Copy(..) => 0,
            Read::InPlace(..) => 1,
            Read::Texture(..) => 2,
            Read::Slot(_) => 3,
        }
    }
    fn place(&self) -> (usize, usize) {
        match self {
            Read::Copy(_, a, n, _) | Read::InPlace(a, n, _) | Read::Texture(a, n) => (*a, *n),
            Read::Slot(s) => (s.heap ^ (s.index as usize) << 1, 1),
        }
    }
}

/// What the watched draws of a list read, kept in the list (`HostList`):
/// the frame the list was recorded in, the reads. (Kept by the list's
/// address at first, they were never found: a submission takes the list by
/// value, `crate::list::Detached`, and the address it is submitted from is
/// another. play-20261127-200349: draws recorded, nothing looked at.)
/// With [`stale_level`], the buffer ranges every draw of the list reads
/// ([`stale_bound`]).
#[derive(Default)]
pub(crate) struct Noted(Mutex<(u64, Vec<Read>)>, Mutex<StaleNotes>);

/// Since the summary: watched draws recorded, per parity.
static DRAWS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A watched draw of `list` binds `reads`.
pub(crate) fn bound(list: &HostList, reads: Vec<Read>, what: &str) {
    let frame = crate::frame::current();
    DRAWS[(frame & 1) as usize].fetch_add(1, Relaxed);
    static FIRST: AtomicBool = AtomicBool::new(false);
    if !FIRST.swap(true, Relaxed) {
        let kinds = [0, 1, 2, 3].map(|k| reads.iter().filter(|r| r.kind() == k).count());
        tracing::info!(
            what,
            frame,
            copies = kinds[0],
            in_place = kinds[1],
            textures = kinds[2],
            texture_slots = kinds[3],
            "watched draw (VICTORY_WATCH_DRAW): the first watched draw was recorded"
        );
    }
    list.watched.note(frame, reads);
    // (Here too: a summary saying draws were recorded and nothing looked at
    // is one whose submissions went another way.)
    summary();
}

impl Noted {
    /// A watched draw recorded in `frame` reads `reads`.
    fn note(&self, frame: u64, reads: Vec<Read>) {
        let mut entry = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // A list reset unsent: what it noted is of no use.
        if entry.0 + 8 < frame {
            *entry = (frame, Vec::new());
        }
        if entry.1.is_empty() {
            entry.0 = frame;
        }
        add(&mut entry.1, reads);
    }

    /// What was noted, each with the frame the list was recorded in; none
    /// from here on.
    fn take(&self) -> Vec<(u64, Read)> {
        let mut entry = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (frame, reads) = std::mem::take(&mut *entry);
        reads.into_iter().map(|r| (frame, r)).collect()
    }
}

/// `reads` added to `all`, each once.
fn add(all: &mut Vec<Read>, reads: Vec<Read>) {
    for read in reads {
        if all.len() >= 4096 {
            break;
        }
        let place = read.place();
        let same = |r: &Read| {
            r.place() == place
                && match (r, &read) {
                    (Read::Copy(a, ..), Read::Copy(b, ..)) => Arc::ptr_eq(a, b),
                    (a, b) => a.kind() == b.kind(),
                }
        };
        if place.1 > 0 && !all.iter().any(same) {
            all.push(read);
        }
    }
}

/// Since the last summary, by frame parity and kind of read (copies, in
/// place, textures): reads looked at, of them unlike title memory, bytes
/// unlike; reads whose title bytes changed since last seen, and of those
/// the ones back to what they were the time before (A, B, A: kept twice).
static COUNTS: [[[AtomicU64; 5]; 3]; 2] = [const { [const { [const { AtomicU64::new(0) }; 5] }; 3] }; 2];
static TOLD: AtomicU64 = AtomicU64::new(0);

/// Since the last summary, the places read in even and in odd frames.
static BY_PARITY: Mutex<[BTreeSet<(usize, usize)>; 2]> = Mutex::new([BTreeSet::new(), BTreeSet::new()]);

/// The title bytes' hash of each place in the last two frames it was seen:
/// (frame, hash), newest first.
static SEEN: Mutex<Option<HashMap<(usize, usize), [(u64, u64); 2]>>> = Mutex::new(None);

fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// `hash` seen at `frame` for a place last seen as `entry`: (changed since
/// last seen, back to the time before), and the entry from here on. Seen
/// again in the same frame, nothing is counted.
fn track(entry: [(u64, u64); 2], frame: u64, hash: u64) -> (bool, bool, [(u64, u64); 2]) {
    let [last, older] = entry;
    if last.0 == frame {
        return (false, false, [(frame, hash), older]);
    }
    let changed = last.0 != 0 && last.1 != hash;
    let back = changed && older.0 != 0 && older.1 == hash;
    (changed, back, [(frame, hash), last])
}

/// The first byte at which `copy` is not `title`, and how many bytes are not.
fn unlike(title: &[u8], copy: &[u8]) -> Option<(usize, usize)> {
    let at = title.iter().zip(copy).position(|(a, b)| a != b)?;
    Some((at, title.iter().zip(copy).filter(|(a, b)| a != b).count()))
}

/// The refreshes of a submission of `lists` are done: their watched reads
/// are compared with title memory.
pub(crate) fn submitted(lists: &[&HostList]) {
    if stale_level() > 0 {
        let taken: Vec<Stale> = lists.iter().flat_map(|l| l.watched.take_stale()).collect();
        look_stale(taken);
    }
    if texts().is_empty() {
        return;
    }
    let taken: Vec<(u64, Read)> = lists.iter().flat_map(|l| l.watched.take()).collect();
    if !taken.is_empty() {
        look(taken);
    }
    summary();
}

fn look(taken: Vec<(u64, Read)>) {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(HashMap::new);
    let mut by = BY_PARITY.lock().unwrap_or_else(|e| e.into_inner());
    for (frame, read) in taken {
        let parity = (frame & 1) as usize;
        if let Read::Slot(slot) = &read {
            look_slot(frame, slot);
            continue;
        }
        let kind = read.kind();
        let counts = &COUNTS[parity][kind];
        // A copy's range shaders of flights not landed yet may write (an
        // unordered view's, declared by this submission or an earlier one):
        // looked at all the same, the card's bytes left out
        // ([`look_written`]).
        let mut under = false;
        let (from, n) = match &read {
            Read::Copy(shadow, address, len, _) => {
                let Some((_, start, size)) = shadow.watch_view() else {
                    continue;
                };
                let (from, to) = ((*address).max(start as usize), (address + len).min((start + size) as usize));
                if from >= to {
                    continue;
                }
                under = shadow.writes_pending_in(from, to);
                (from, (to - from).min(1 << 20))
            }
            Read::InPlace(a, n, _) => (*a, (*n).min(1 << 20)),
            Read::Texture(a, n) => (*a, (*n).min(64 << 10)),
            Read::Slot(_) => continue,
        };
        let mut title = vec![0u8; n];
        crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, n, false);
        if let Read::Copy(_, _, _, what) | Read::InPlace(_, _, what) = &read
            && motion_on()
        {
            note_motion(frame, what, &title, false);
        }
        if under {
            if let Read::Copy(shadow, _, _, what) = &read {
                look_written(frame, shadow, from, &title, what);
            }
            continue;
        }
        counts[0].fetch_add(1, Relaxed);
        if by[parity].len() < 4096 {
            by[parity].insert((from, n));
        }
        let entry = seen.entry((from, n)).or_insert([(0, 0), (0, 0)]);
        let (changed, back, now) = track(*entry, frame, hash(&title));
        *entry = now;
        counts[3].fetch_add(u64::from(changed), Relaxed);
        counts[4].fetch_add(u64::from(back), Relaxed);
        let Read::Copy(shadow, ..) = &read else { continue };
        let Some((data, start, _)) = shadow.watch_view() else { continue };
        // SAFETY: inside the copy's CPU side (cut to it above).
        let copy = unsafe { std::slice::from_raw_parts(data.add(from - start as usize), n) };
        if let Some((at, bytes)) = unlike(&title, copy) {
            counts[1].fetch_add(1, Relaxed);
            counts[2].fetch_add(bytes as u64, Relaxed);
            let told = TOLD.fetch_add(1, Relaxed);
            if told < 60 || told.is_power_of_two() {
                let word = |b: &[u8]| {
                    let w = at & !3;
                    b.get(w..w + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
                };
                tracing::warn!(
                    frame,
                    parity,
                    copy = shadow.id(),
                    address = format_args!("{from:#x}"),
                    bytes = n,
                    unlike = bytes,
                    first = format_args!("+{at:#x}"),
                    title = format_args!("{:#010x}", word(&title)),
                    held = format_args!("{:#010x}", word(copy)),
                    "watched draw (VICTORY_WATCH_DRAW): a range of a copy it reads is not what title memory holds after the submission's refreshes"
                );
            }
        }
    }
    let frame = crate::frame::current();
    seen.retain(|_, v| v[0].0 + 120 > frame);
}

/// Since the last summary, by frame parity, of the watched reads of copies
/// in ranges shaders of flights not landed yet may write (unordered views,
/// which [`look`] once left out): ranges looked at, of them with title bytes
/// the copy the card reads does not have, those bytes, and bytes left out as
/// the card's (it changed them since the snapshot).
static WRITTEN: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];
static WRITTEN_TOLD: AtomicU64 = AtomicU64::new(0);

/// A watched read of `shadow` at `from` (title bytes `title`, read by
/// `what`) lies in a range shaders may write. Bytes of the title's that the
/// copy the card reads lacks are said (`Shadow::unlike_beside_shader_writes`):
/// a CPU write that did not reach a buffer the card reads through an
/// unordered view, such as the face network's controls. With
/// `VICTORY_WATCH_MOTION` the copy's values are followed too, beside the
/// title's.
fn look_written(frame: u64, shadow: &Arc<Shadow>, from: usize, title: &[u8], what: &What) {
    let parity = (frame & 1) as usize;
    let counts = &WRITTEN[parity];
    let Some(found) = shadow.unlike_beside_shader_writes(from, title) else {
        return;
    };
    let Some((data, start, _)) = shadow.watch_view() else { return };
    // SAFETY: inside the copy's CPU side (`unlike_beside_shader_writes`
    // checked the range).
    let copy = unsafe { std::slice::from_raw_parts(data.add(from - start as usize), title.len()) };
    counts[0].fetch_add(1, Relaxed);
    counts[3].fetch_add(found.card as u64, Relaxed);
    if motion_on() {
        note_motion(frame, what, copy, true);
    }
    let Some(at) = found.first else { return };
    counts[1].fetch_add(1, Relaxed);
    counts[2].fetch_add(found.missing as u64, Relaxed);
    let told = WRITTEN_TOLD.fetch_add(1, Relaxed);
    if told >= 60 && !told.is_power_of_two() {
        return;
    }
    let word = |b: &[u8]| {
        let w = at & !3;
        b.get(w..w + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let entry = what.entry.map_or_else(String::new, |(stage, root, dword)| format!("{stage}:{root}:{dword}"));
    tracing::warn!(
        frame,
        parity,
        view = what.kind,
        format = what.format,
        entry,
        copy = shadow.id(),
        address = format_args!("{from:#x}"),
        bytes = title.len(),
        missing = found.missing,
        cards = found.card,
        first = format_args!("+{at:#x}"),
        title = format_args!("{:#010x}", word(title)),
        held = format_args!("{:#010x}", word(copy)),
        story = %shadow.stale_story(from + at),
        "watched draw (VICTORY_WATCH_DRAW): a range it reads through a view shaders may write lacks bytes the title wrote, after the submission's refreshes (bytes the card changed are left out)"
    );
}

/// The first 32 bytes, as hex words.
fn hex(bytes: &[u8]) -> String {
    bytes
        .chunks(4)
        .take(8)
        .map(|w| format!("{:08x}", u32::from_le_bytes([w[0], *w.get(1).unwrap_or(&0), *w.get(2).unwrap_or(&0), *w.get(3).unwrap_or(&0)])))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Since the last summary, by frame parity: texture slots looked at; at
/// the draw, the slot the card reads holding nothing, another descriptor,
/// one not known ([`classify`]); the same at the submission.
static SLOTS: [[AtomicU64; 7]; 2] = [const { [const { AtomicU64::new(0) }; 7] }; 2];
static SLOTS_TOLD: AtomicU64 = AtomicU64::new(0);

/// Since the last summary, per place a shader takes a texture slot from
/// (stage, root parameter, dword): per parity the resources the title's
/// records named, and [looked at, wrong at the draw, wrong at the
/// submission] (wrong: nothing, or another resource).
type Entries = std::collections::BTreeMap<(u8, u8, u32), [(BTreeSet<u64>, [u64; 3]); 2]>;
static ENTRIES: Mutex<Entries> = Mutex::new(std::collections::BTreeMap::new());

fn look_slot(frame: u64, slot: &Slot) {
    let parity = (frame & 1) as usize;
    let heap = crate::descriptor::heap(slot.heap as crate::object::This);
    let Some(host) = heap.host() else { return };
    let now = host.watch_slot(slot.index, slot.handle);
    let (shown, fresh) = host.watch_bytes(slot.read_at, slot.handle);
    let (draw, sent) = (slot.class_at_draw, classify(&shown, fresh.as_deref()));
    let counts = &SLOTS[parity];
    counts[0].fetch_add(1, Relaxed);
    if draw >= 2 {
        counts[draw - 1].fetch_add(1, Relaxed);
    }
    if sent >= 2 {
        counts[sent + 2].fetch_add(1, Relaxed);
    }
    {
        let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() < 512 || entries.contains_key(&slot.entry) {
            let side = &mut entries.entry(slot.entry).or_default()[parity];
            if side.0.len() < 8 {
                side.0.insert(slot.at_draw[2]);
            }
            side.1[0] += 1;
            side.1[1] += u64::from(draw == 2 || draw == 3);
            side.1[2] += u64::from(sent == 2 || sent == 3);
        }
    }
    if draw == 2 || draw == 3 || sent == 2 || sent == 3 {
        let told = SLOTS_TOLD.fetch_add(1, Relaxed);
        if told < 60 || told.is_power_of_two() {
            tracing::warn!(
                frame,
                parity,
                stage = slot.entry.0,
                root = slot.entry.1,
                dword = slot.entry.2,
                slot = slot.index,
                read_at = slot.read_at,
                fresh = slot.fresh,
                at_draw = draw,
                at_submit = sent,
                title_record = format_args!("{:#x}", slot.at_draw[0]),
                title_slot_made_from = format_args!("{:#x}", now[1]),
                title_resource = format_args!("{:#x}", slot.at_draw[2]),
                shown = format_args!("{}", hex(&shown)),
                made_now = format_args!("{}", fresh.as_deref().map_or_else(|| "none".into(), hex)),
                "watched draw (VICTORY_WATCH_DRAW): the descriptor the card reads for a texture slot of it is not one made from the title's record (2: nothing, 3: another)"
            );
        }
    }
}

/// Every 60 frames, whatever was seen.
fn summary() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Relaxed);
    if frame < last + 60 || LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let side = |p: usize| COUNTS[p].each_ref().map(|k| k.each_ref().map(|c| c.swap(0, Relaxed)));
    let (even, odd) = (side(0), side(1));
    let draws = DRAWS.each_ref().map(|d| d.swap(0, Relaxed));
    let only = {
        let mut by = BY_PARITY.lock().unwrap_or_else(|e| e.into_inner());
        let [e, o] = std::mem::take(&mut *by);
        let list = |a: &BTreeSet<(usize, usize)>, b: &BTreeSet<(usize, usize)>| {
            a.difference(b).take(12).map(|(at, n)| format!("{at:#x}+{n:#x}")).collect::<Vec<_>>().join(" ")
        };
        format!("even frames only ({}): {}; odd frames only ({}): {}", e.difference(&o).count(), list(&e, &o), o.difference(&e).count(), list(&o, &e))
    };
    tracing::info!(
        "watched draws (VICTORY_WATCH_DRAW), frames {last}-{frame}: draws recorded even {} odd {}; per kind [copies, in place, textures] of [looked at, unlike title memory, bytes unlike, title bytes changed since last seen, of those back to the time before (A, B, A)]: even frames {even:?}, odd frames {odd:?}",
        draws[0], draws[1]
    );
    tracing::info!("watched draws (VICTORY_WATCH_DRAW), places read in one parity of frames alone: {only}");
    let written = WRITTEN.each_ref().map(|p| p.each_ref().map(|c| c.swap(0, Relaxed)));
    tracing::info!(
        "watched draws (VICTORY_WATCH_DRAW), copies read in ranges shaders may write (unordered views) [looked at, lacking title bytes, bytes lacking, bytes left out as the card's]: even frames {:?}, odd frames {:?}",
        written[0],
        written[1]
    );
    if motion_on() {
        motion_summary(last, frame);
    }
    let slots = SLOTS.each_ref().map(|p| p.each_ref().map(|c| c.swap(0, Relaxed)));
    tracing::info!(
        "watched draws (VICTORY_WATCH_DRAW), texture slots by the descriptor the card reads against one made from the title's record [looked at; at the draw: nothing, another, not known; at the submission: the same three]: even frames {:?}, odd frames {:?}",
        slots[0],
        slots[1]
    );
    let entries = std::mem::take(&mut *ENTRIES.lock().unwrap_or_else(|e| e.into_inner()));
    let line: Vec<String> = entries
        .iter()
        .map(|((stage, root, dword), [e, o])| {
            let res = |s: &BTreeSet<u64>| s.iter().map(|r| format!("{r:#x}")).collect::<Vec<_>>().join("/");
            let turns = !e.0.is_empty() && !o.0.is_empty() && e.0.is_disjoint(&o.0);
            format!(
                "{stage}:{root}:{dword}{} even {} {:?} odd {} {:?}",
                if turns { " IN TURNS" } else { "" },
                res(&e.0),
                e.1,
                res(&o.0),
                o.1
            )
        })
        .take(48)
        .collect();
    tracing::info!(
        "watched draws (VICTORY_WATCH_DRAW), texture slots by where the shader takes them (stage:root parameter:dword; IN TURNS: the title names other resources in even and odd frames), the resources named and [looked at, wrong at the draw, wrong at the submission]: {}",
        line.join("; ")
    );
}

// Motion (`VICTORY_WATCH_MOTION=1`, with `VICTORY_WATCH_DRAW`): how far the
// values a watched program reads through each view of its tables move between
// two summaries (60 frames).
//
// Faces stood still in cutscenes and conversations, with and without `-Safe`.
// A face is the title's face network on the card (the compute graph,
// `CS_FormulaOperation` first, `CS_GatherOperation` last), whose per-vertex
// offsets `CS_BlendshapeTranslationsHSSGraphOutputExtract` adds to the head's
// rest shape before `CS_PedStandardSkinning_11` skins it. In the frame
// recorded on 2026-11-28 the network ran and read and wrote its halves as it
// should, but the values `CS_FormulaOperation` made from the title's controls
// moved by 0.001 on average (0.016 at most) from the frame before: one frame
// cannot tell a face that stands still from one that moves slowly. Over 60
// frames of speech the mouth's controls move by tenths. Each view of a watched
// program is followed by where the program takes it (stage, root parameter,
// dword), whatever address it has in each frame (the title's per-frame
// buffers move): the least and greatest value of each element, as halves for
// views of 16-bit channels, else as 32-bit floats. With the counts of copies
// unlike title memory above it, this tells whether the title's controls stand
// still (the face's animation, on the CPU) or move and are not what the card
// reads (a copy of ours).

/// `VICTORY_WATCH_MOTION=1` (with `VICTORY_WATCH_DRAW` naming programs):
/// the values each table view of a watched program reads are followed.
fn motion_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_WATCH_MOTION").is_some_and(|v| v == "1") && !texts().is_empty();
        if on {
            tracing::info!(
                "watched draws (VICTORY_WATCH_MOTION): the values each table view of a watched program reads are followed, said every 60 frames"
            );
        }
        on
    })
}

/// The names of watched programs, by the index [`What::program`] holds.
static PROGRAMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The index of a watched program's name in [`PROGRAMS`] (`u32::MAX` past
/// 256 names).
pub(crate) fn program_index(name: &str) -> u32 {
    let mut names = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = names.iter().position(|n| n == name) {
        return i as u32;
    }
    if names.len() >= 256 {
        return u32::MAX;
    }
    names.push(name.to_owned());
    (names.len() - 1) as u32
}

/// The most bytes of a view whose values are followed.
const MOTION_MOST: usize = 64 << 10;

/// What a view moved by beyond which an element counts as moving.
const MOTION_BY: f32 = 0.05;

/// Whether a DXGI format has 16-bit channels (its values followed as
/// halves): R16G16B16A16, R16G16 and R16 of every kind.
fn sixteen_bit(format: u32) -> bool {
    matches!(format, 9..=14 | 33..=38 | 53..=59)
}

/// `bytes` as halves or as 32-bit floats.
fn values(half: bool, bytes: &[u8]) -> Vec<f32> {
    if half {
        bytes.chunks_exact(2).map(|b| half_to_f32(u16::from_le_bytes([b[0], b[1]]))).collect()
    } else {
        bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
    }
}

/// An IEEE half as a float.
fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = i32::from((h >> 10) & 0x1f);
    let fraction = f32::from(h & 0x3ff);
    sign * match exponent {
        0 => fraction * 2f32.powi(-24),
        31 if fraction == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + fraction / 1024.0) * 2f32.powi(e - 15),
    }
}

/// A value worth following: finite and not huge (huge ones are integers or
/// bits read as floats).
fn usable(v: f32) -> bool {
    v.is_finite() && v.abs() <= 1.0e4
}

/// The most tracks a view is followed in: one per dispatch of the program
/// in a frame (one per face).
const MOTION_TRACKS: usize = 16;

/// The values one table view of a watched program held since the last
/// summary: how it is read, its bytes, and its tracks. A program that runs
/// several times a frame (once per face) reads the view once per run, each
/// at its own place: each look goes to the track whose last values are
/// nearest, of those not yet given one in that frame, so that two faces are
/// not taken for one face that moves.
struct Motion {
    what: What,
    bytes: usize,
    tracks: Vec<Track>,
}

/// The looks at one view that were nearest each other: how many, the frame
/// of the last, its values, and the least and greatest usable value of each
/// element (least above greatest: none yet).
struct Track {
    looks: u64,
    frame: u64,
    last: Vec<f32>,
    least: Vec<f32>,
    most: Vec<f32>,
}

impl Motion {
    fn new(what: What, bytes: usize) -> Motion {
        Motion { what, bytes, tracks: Vec::new() }
    }

    /// One look, in `frame`, at the view's title bytes.
    fn note(&mut self, frame: u64, title: &[u8]) {
        let now = values(sixteen_bit(self.what.format), title);
        let distance = |t: &Track| {
            let (sum, n) = t
                .last
                .iter()
                .zip(&now)
                .filter(|&(&a, &b)| usable(a) && usable(b))
                .fold((0.0f64, 0u32), |(s, n), (&a, &b)| (s + f64::from((a - b).abs()), n + 1));
            if n == 0 { f64::INFINITY } else { sum / f64::from(n) }
        };
        let nearest = self
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.frame != frame)
            .map(|(i, t)| (i, distance(t)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        let i = match nearest {
            Some(i) => i,
            None if self.tracks.len() < MOTION_TRACKS => {
                let n = now.len();
                self.tracks.push(Track { looks: 0, frame, last: Vec::new(), least: vec![f32::INFINITY; n], most: vec![f32::NEG_INFINITY; n] });
                self.tracks.len() - 1
            }
            // More runs in a frame than tracks: the rest are not followed.
            None => return,
        };
        let track = &mut self.tracks[i];
        for (k, &v) in now.iter().enumerate().take(track.least.len()) {
            if usable(v) {
                track.least[k] = track.least[k].min(v);
                track.most[k] = track.most[k].max(v);
            }
        }
        track.looks += 1;
        track.frame = frame;
        track.last = now;
    }
}

impl Track {
    /// Of the elements that held usable values: how many, how many moved by
    /// more than `by`, and the one that moved most (element, least,
    /// greatest).
    fn spread(&self, by: f32) -> (usize, usize, Option<(usize, f32, f32)>) {
        let (mut held, mut moved, mut widest) = (0, 0, None::<(usize, f32, f32)>);
        for (i, (&lo, &hi)) in self.least.iter().zip(&self.most).enumerate() {
            if lo > hi {
                continue;
            }
            held += 1;
            moved += usize::from(hi - lo > by);
            if widest.is_none_or(|(_, a, b)| hi - lo > b - a) {
                widest = Some((i, lo, hi));
            }
        }
        (held, moved, widest)
    }
}

/// The views followed, by (program, stage, root parameter, dword, and
/// whether the values are the card's copy's rather than title memory's).
type Motions = std::collections::BTreeMap<(u32, u8, u8, u32, bool), Motion>;
static MOTIONS: Mutex<Motions> = Mutex::new(std::collections::BTreeMap::new());

/// A watched program's table view (`what`), read by a list recorded in
/// `frame`, holds `title` in title memory (`copy`: in the host copy the card
/// reads, for a view shaders may write, [`look_written`]).
fn note_motion(frame: u64, what: &What, title: &[u8], copy: bool) {
    let Some((stage, root, dword)) = what.entry else {
        return;
    };
    if title.is_empty() || title.len() > MOTION_MOST {
        return;
    }
    let key = (what.program, stage, root, dword, copy);
    let mut all = MOTIONS.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() >= 512 && !all.contains_key(&key) {
        return;
    }
    let m = all.entry(key).or_insert_with(|| Motion::new(*what, title.len()));
    // Another view there (another size or format): followed from here on.
    if m.bytes != title.len() || m.what.format != what.format {
        *m = Motion::new(*what, title.len());
    }
    m.note(frame, title);
}

/// What the views followed moved by in frames `last` to `frame`; they are
/// followed afresh from here on.
fn motion_summary(last: u64, frame: u64) {
    let all = std::mem::take(&mut *MOTIONS.lock().unwrap_or_else(|e| e.into_inner()));
    let names = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for ((program, stage, root, dword, copy), m) in all.iter().take(96) {
        let name = names.get(*program as usize).map_or("?", String::as_str);
        for (number, track) in m.tracks.iter().enumerate() {
            let (held, moved, widest) = track.spread(MOTION_BY);
            let (element, least, most) = widest.unwrap_or((0, 0.0, 0.0));
            tracing::info!(
                program = name,
                entry = format_args!("{stage}:{root}:{dword}"),
                of = if *copy { "the copy the card reads" } else { "title memory" },
                track = number,
                view = m.what.kind,
                format = m.what.format,
                bytes = m.bytes,
                looks = track.looks,
                values = held,
                moved,
                most_moved = format_args!("element {element}: {least:.4} to {most:.4}"),
                "watched draws (VICTORY_WATCH_MOTION), frames {last}-{frame}: the values a view of a watched program read, how many moved by more than {MOTION_BY}"
            );
        }
    }
}

// Stale reads (`VICTORY_STALE_DRAW`): every draw's buffer reads, against title
// memory, at their submission.
//
// A mesh drawn torn into spikes, the rest of the model right (the parked van's
// rear door, play-20261128-022635 with `VICTORY_SOFT_PAGES=1`), is a vertex,
// index or structured buffer read stale, half updated or from the wrong place.
// `VICTORY_REFRESH_CHECK` looks after a refresh that asked the guards, at the
// first 256 bytes of each 64 KiB block, and never where a refresh was said to
// copy nothing without asking (`VICTORY_QUICK_CLEAN`, the journal, ranges
// refreshed in front); `VICTORY_WATCH_DRAW` looks at the reads of programs
// named beforehand. This looks at what every draw and dispatch reads from a
// copy of title memory (vertex and index buffers, the buffer views of its
// tables, its root views), each range once a submission, once the
// submission's refreshes are done, whatever decided them. A range unlike title
// memory twice in a row, its title bytes unchanged between (a refresh came
// between and left the copy as it was), is said with what reads it and what
// decided its refresh. Unlike once is counted only: the title wrote it between
// the refresh and the look.

/// `VICTORY_STALE_DRAW`: 0 (unset) off; `1` the ranges that lie in part in
/// pages the runtime's table shows (`crate::soft`) or in view memory (the
/// title's page pool and its other aliases: `crate::inplace`); `all` every
/// range read from a copy. `VICTORY_STALE_DRAW_KB` (256) is the most compared
/// of a range at a look; a longer one is compared a window at a time, the
/// window moving on after a look that found it alike.
pub(crate) fn stale_level() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let level = match std::env::var("VICTORY_STALE_DRAW").as_deref().map(str::trim) {
            Ok("1") => 1,
            Ok("all" | "2") => 2,
            _ => 0,
        };
        if level > 0 {
            tracing::info!(
                level,
                most_kb = stale_most() >> 10,
                "stale reads (VICTORY_STALE_DRAW): the buffer ranges draws read are compared with title memory at their submission (1: those in the table's pages or in view memory; all: every one)"
            );
        }
        level
    })
}

/// The most bytes of a range compared at a look.
fn stale_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_STALE_DRAW_KB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&kb| kb > 0)
            .unwrap_or(256)
            << 10
    })
}

/// The 64 KiB pages of the runtime's table and of the guards.
const PAGE: usize = 64 << 10;

/// What reads a range of a copy: the kind of view, the vertex buffer slot,
/// the stride (of a vertex buffer, or of a structured view's elements) and
/// the format (of an index buffer or a typed view). For a watched program's
/// table view, also where the shader takes it (stage, root parameter, dword
/// in the table) and the program ([`program_index`]), by which
/// `VICTORY_WATCH_MOTION` follows its values from frame to frame.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct What {
    pub(crate) kind: &'static str,
    pub(crate) slot: u32,
    pub(crate) stride: u32,
    pub(crate) format: u32,
    pub(crate) entry: Option<(u8, u8, u32)>,
    pub(crate) program: u32,
}

impl What {
    pub(crate) fn of(kind: &'static str) -> What {
        What { kind, ..What::default() }
    }

    /// A view of a descriptor table's.
    pub(crate) fn of_view(view: &crate::descriptor::View) -> What {
        use crate::descriptor::View;
        if let View::Constant(..) = view {
            return What::of("constant buffer view");
        }
        let unordered = matches!(view, View::Unordered(..) | View::Placed(true, ..));
        match crate::descriptor::host::view_elements(view) {
            Some((stride, raw, format)) => What {
                kind: match (unordered, raw, stride > 0) {
                    (false, true, _) => "raw SRV",
                    (false, false, true) => "structured SRV",
                    (false, false, false) => "typed SRV",
                    (true, true, _) => "raw UAV",
                    (true, false, true) => "structured UAV",
                    (true, false, false) => "typed UAV",
                },
                stride,
                format,
                ..What::default()
            },
            None => What::of(if unordered { "UAV" } else { "SRV" }),
        }
    }

    /// The same, taken by a watched program at `entry` (stage, root
    /// parameter, dword in the table).
    pub(crate) fn at(self, entry: (u8, u8, u32), program: u32) -> What {
        What { entry: Some(entry), program, ..self }
    }
}

/// A range a draw reads, for the stale check: the copy, address, bytes, what
/// reads it, the pipeline (title object) and the frame it was recorded in.
pub(crate) struct Stale {
    shadow: Arc<Shadow>,
    address: usize,
    len: usize,
    what: What,
    pipeline: usize,
    frame: u64,
}

/// What a list's draws read, for the stale check: each range once.
#[derive(Default)]
pub(crate) struct StaleNotes {
    frame: u64,
    reads: Vec<Stale>,
    seen: std::collections::HashSet<(usize, usize, usize)>,
}

/// The most ranges a list notes.
const STALE_MOST_NOTES: usize = 1 << 15;

/// A draw or dispatch of `list` with `pipeline` reads `reads` (the copies'
/// ranges among them are noted).
pub(crate) fn stale_bound(list: &HostList, reads: &[Read], pipeline: usize) {
    let frame = crate::frame::current();
    let mut notes = list.watched.1.lock().unwrap_or_else(|e| e.into_inner());
    // A list reset unsent: what it noted is of no use.
    if notes.frame + 8 < frame {
        *notes = StaleNotes::default();
    }
    if notes.reads.is_empty() {
        notes.frame = frame;
    }
    for read in reads {
        let Read::Copy(shadow, address, len, what) = read else { continue };
        if notes.reads.len() >= STALE_MOST_NOTES {
            break;
        }
        if *len > 0 && notes.seen.insert((Arc::as_ptr(shadow) as usize, *address, *len)) {
            notes.reads.push(Stale { shadow: shadow.clone(), address: *address, len: *len, what: *what, pipeline, frame });
        }
    }
}

impl Noted {
    /// The ranges noted for the stale check; none from here on.
    fn take_stale(&self) -> Vec<Stale> {
        std::mem::take(&mut *self.1.lock().unwrap_or_else(|e| e.into_inner())).reads
    }
}

/// What the stale check knows of a range from its last look: the title
/// bytes' hash, whether the copy was unlike them, how many looks in a row it
/// was with the title bytes unchanged, the look's submission and frame, and
/// the window looked at.
#[derive(Clone, Copy, Default)]
struct StaleSeen {
    hash: u64,
    unlike: bool,
    row: u32,
    submission: u64,
    frame: u64,
    window: usize,
}

impl StaleSeen {
    /// The window of a range of `windows` to look at now: the same while the
    /// copy is unlike, else the next.
    fn window(&self, windows: usize) -> usize {
        if self.submission == 0 || windows <= 1 {
            0
        } else if self.unlike {
            self.window.min(windows - 1)
        } else {
            (self.window + 1) % windows
        }
    }

    /// The looks in a row the copy is unlike title memory, with this one
    /// (`unlike`, title bytes `hash` in `window`, at `submission`): one more
    /// than before if the last look was unlike too, of the same window and
    /// title bytes, at an earlier submission (a refresh came between); 1 if
    /// it is unlike only now; 0 if alike.
    fn row(&self, unlike: bool, hash: u64, window: usize, submission: u64) -> u32 {
        if !unlike {
            0
        } else if self.unlike && self.submission != 0 && self.submission != submission && self.window == window && self.hash == hash {
            self.row + 1
        } else if self.unlike && self.submission == submission && self.window == window && self.hash == hash {
            // Read twice in one submission: as it was.
            self.row
        } else {
            1
        }
    }
}

static STALE_SEEN: Mutex<Option<HashMap<(u64, usize, usize), StaleSeen>>> = Mutex::new(None);
static STALE_SUBMISSIONS: AtomicU64 = AtomicU64::new(0);
/// Since the summary: ranges looked at, of them unlike title memory, of
/// those found stale (unlike twice in a row, title bytes unchanged), bytes
/// compared; ranges left out (not in the table's pages nor view memory, at
/// level 1); of those looked at, ranges under shader writes not landed yet
/// (compared beside the bytes the card changed).
static STALE_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static STALE_TOLD: AtomicU64 = AtomicU64::new(0);

fn look_stale(taken: Vec<Stale>) {
    let level = stale_level();
    let submission = STALE_SUBMISSIONS.fetch_add(1, Relaxed) + 1;
    let most = stale_most();
    let mut held = STALE_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = held.get_or_insert_with(HashMap::new);
    let mut title = Vec::new();
    for s in taken {
        let Some((data, start, size)) = s.shadow.watch_view() else { continue };
        let start = start as usize;
        let (from, to) = (s.address.max(start), (s.address + s.len).min(start + size as usize));
        if from >= to {
            continue;
        }
        // Under shader writes not landed yet (an unordered view's range):
        // looked at too, the bytes the card changed left out.
        let under = s.shadow.writes_pending_in(from, to);
        let table = crate::soft::any(from, to);
        let view = crate::inplace::cover(from, to - from) != crate::inplace::Cover::None;
        if level < 2 && !table && !view {
            STALE_COUNTS[4].fetch_add(1, Relaxed);
            continue;
        }
        let entry = seen.entry((s.shadow.id(), from, to - from)).or_default();
        let window = entry.window((to - from).div_ceil(most));
        let lo = from + window * most;
        let n = most.min(to - lo);
        title.clear();
        title.resize(n, 0);
        crate::host::copy_mapped(title.as_mut_ptr(), lo as *const u8, n, false);
        // SAFETY: inside the copy's CPU side (cut to it above).
        let copy = unsafe { std::slice::from_raw_parts(data.add(lo - start), n) };
        STALE_COUNTS[0].fetch_add(1, Relaxed);
        STALE_COUNTS[3].fetch_add(n as u64, Relaxed);
        STALE_COUNTS[5].fetch_add(u64::from(under), Relaxed);
        let hash = hash(&title);
        let found = if under {
            s.shadow.unlike_beside_shader_writes(lo, &title).and_then(|u| u.first.map(|at| (at, u.missing)))
        } else {
            unlike(&title, copy)
        };
        let row = entry.row(found.is_some(), hash, window, submission);
        *entry = StaleSeen { hash, unlike: found.is_some(), row, submission, frame: s.frame, window };
        let Some((at, bytes)) = found else { continue };
        STALE_COUNTS[1].fetch_add(1, Relaxed);
        if row < 2 {
            continue;
        }
        if row == 2 {
            STALE_COUNTS[2].fetch_add(1, Relaxed);
        }
        if row != 2 && !row.is_power_of_two() {
            continue;
        }
        let told = STALE_TOLD.fetch_add(1, Relaxed);
        if told >= 64 && !told.is_power_of_two() {
            continue;
        }
        tell_stale(&s, (from, to), (lo, &title, copy), (at, bytes), row, table, view);
    }
    let frame = crate::frame::current();
    if seen.len() > 1 << 18 {
        seen.retain(|_, v| v.frame + 600 > frame);
    }
    drop(held);
    stale_summary();
}

/// Says a stale range: what reads it, where, and what decided its refresh.
fn tell_stale(s: &Stale, (from, to): (usize, usize), (lo, title, copy): (usize, &[u8], &[u8]), (at, bytes): (usize, usize), row: u32, table: bool, view: bool) {
    let address = lo + at;
    let page = address / PAGE;
    let piece = |b: &[u8]| {
        let a = (page * PAGE).max(lo) - lo;
        let e = ((page + 1) * PAGE).min(lo + b.len()) - lo;
        b[a..e].iter().all(|&x| x == 0)
    };
    let word = |b: &[u8]| {
        let w = at & !3;
        b.get(w..w + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let pages = from / PAGE..to.div_ceil(PAGE);
    let table_pages = pages.clone().filter(|p| crate::soft::any(p * PAGE, p * PAGE + 1)).count();
    let views: Vec<String> = crate::inplace::pages_of(page * PAGE)
        .into_iter()
        .map(|other| format!("{other:#x}:{}", crate::watch::block_state(other)))
        .collect();
    let (_, stamp_frame) = crate::soft::texture_pages(page * PAGE, PAGE);
    let program = crate::pipeline::host_pipeline(s.pipeline as crate::object::This).map_or_else(|| "?".to_string(), |p| p.name.clone());
    let (_, start, _) = s.shadow.watch_view().unwrap_or((std::ptr::null(), 0, 0));
    let offset = s.address.saturating_sub(start as usize);
    tracing::warn!(
        program,
        recorded_frame = s.frame,
        frame = crate::frame::current(),
        view = s.what.kind,
        slot = s.what.slot,
        stride = s.what.stride,
        format = s.what.format,
        address = format_args!("{:#x}", s.address),
        bytes = s.len,
        offset_in_copy = format_args!("{offset:#x}"),
        offset_mod_16 = offset % 16,
        offset_mod_stride = if s.what.stride > 0 { offset % s.what.stride as usize } else { 0 },
        looks_in_a_row = row,
        unlike = bytes,
        first_unlike = format_args!("{address:#x}"),
        title_word = format_args!("{:#010x}", word(title)),
        copy_word = format_args!("{:#010x}", word(copy)),
        title_zeros = piece(title),
        copy_zeros = piece(copy),
        in_table_pages = table,
        in_view_memory = view,
        table_pages = format_args!("{table_pages} of {}", pages.len()),
        page_in_table = crate::soft::any(page * PAGE, page * PAGE + 1),
        stamp = ?crate::soft::stamp_of(page),
        stamp_frame = ?stamp_frame,
        here = %crate::watch::block_state(page * PAGE),
        views = ?views,
        copy = %s.shadow.stale_story(address),
        "stale reads (VICTORY_STALE_DRAW): a buffer range a draw reads is unlike title memory after its submission's refreshes, twice or more in a row with the title bytes unchanged: the copy missed a change"
    );
}

/// Every 300 frames, what the stale check saw.
fn stale_summary() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let frame = crate::frame::current();
    let last = LAST.load(Relaxed);
    if frame < last + 300 || LAST.compare_exchange(last, frame, Relaxed, Relaxed).is_err() {
        return;
    }
    let c = STALE_COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    tracing::info!(
        "stale reads (VICTORY_STALE_DRAW), frames {last}-{frame}: {} buffer ranges looked at ({:.1} MB compared), {} unlike title memory once (the title wrote them since the refresh), {} stale (unlike twice in a row, title bytes unchanged); left out: {} not in the table's pages nor view memory; {} of those looked at lie under shader writes not landed yet (the bytes the card changed left out)",
        c[0],
        c[3] as f64 / 1e6,
        c[1],
        c[2],
        c[4],
        c[5]
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_stale_when_unlike_twice_with_its_title_bytes_unchanged() {
        let first = StaleSeen::default();
        // Never looked at: the first window; unlike once.
        assert_eq!(first.window(4), 0);
        assert_eq!(first.row(true, 7, 0, 1), 1);
        let once = StaleSeen { hash: 7, unlike: true, row: 1, submission: 1, frame: 10, window: 0 };
        // Unlike still, the same window: looked at again.
        assert_eq!(once.window(4), 0);
        // Again unlike at a later submission, title unchanged: stale.
        assert_eq!(once.row(true, 7, 0, 2), 2);
        // The same submission: nothing came between.
        assert_eq!(once.row(true, 7, 0, 1), 1);
        // The title wrote it since: once again.
        assert_eq!(once.row(true, 8, 0, 2), 1);
        // Alike.
        assert_eq!(once.row(false, 7, 0, 2), 0);
        // Alike last time: the window moves on, round.
        let alike = StaleSeen { unlike: false, window: 3, submission: 5, ..once };
        assert_eq!(alike.window(4), 0);
        assert_eq!(StaleSeen { window: 1, ..alike }.window(4), 2);
        assert_eq!(alike.window(1), 0);
    }

    #[test]
    fn halves_read_as_floats() {
        assert_eq!(half_to_f32(0x3c00), 1.0);
        assert_eq!(half_to_f32(0xc000), -2.0);
        assert_eq!(half_to_f32(0x3555), 0.333_251_95);
        assert_eq!(half_to_f32(0x0001), 2f32.powi(-24));
        assert!(half_to_f32(0x7c00).is_infinite());
        assert!(half_to_f32(0x7e00).is_nan());
    }

    #[test]
    fn a_views_motion_is_the_spread_of_each_element() {
        // R16G16B16A16_UINT (12): followed as halves.
        let what = What { format: 12, ..What::default() }.at((0, 4, 32), 0);
        let halves = |v: [u16; 4]| v.iter().flat_map(|h| h.to_le_bytes()).collect::<Vec<u8>>();
        let mut m = Motion::new(what, 8);
        // 0.5 and 1.0 stand still, the third goes from 0 to 0.25 and back,
        // the fourth is an integer index (a NaN as a half): never usable.
        m.note(1, &halves([0x3800, 0x3c00, 0x0000, 0x7e01]));
        m.note(2, &halves([0x3800, 0x3c00, 0x3400, 0x7e01]));
        m.note(3, &halves([0x3800, 0x3c00, 0x0000, 0x7e01]));
        assert_eq!(m.tracks.len(), 1);
        assert_eq!(m.tracks[0].looks, 3);
        assert_eq!(m.tracks[0].spread(MOTION_BY), (3, 1, Some((2, 0.0, 0.25))));
        // As floats (R32_FLOAT, 41): one element.
        let mut f = Motion::new(What { format: 41, ..What::default() }, 4);
        f.note(1, &2.0f32.to_le_bytes());
        f.note(2, &2.01f32.to_le_bytes());
        assert_eq!(f.tracks[0].spread(MOTION_BY).1, 0);
    }

    #[test]
    fn two_runs_a_frame_are_two_tracks_that_stand_still() {
        // Two faces, each still, read by two runs of the program a frame,
        // in either order: neither moves.
        let mut m = Motion::new(What { format: 41, ..What::default() }, 4);
        for (frame, order) in [(1, [0.0f32, 1.0]), (2, [1.0, 0.0]), (3, [0.0, 1.0])] {
            for v in order {
                m.note(frame, &v.to_le_bytes());
            }
        }
        assert_eq!(m.tracks.len(), 2);
        for t in &m.tracks {
            assert_eq!(t.looks, 3);
            assert_eq!(t.spread(MOTION_BY).1, 0);
        }
    }

    #[test]
    fn sixteen_bit_formats_are_known() {
        assert!(sixteen_bit(10) && sixteen_bit(12) && sixteen_bit(34) && sixteen_bit(54) && sixteen_bit(57));
        assert!(!sixteen_bit(2) && !sixteen_bit(28) && !sixteen_bit(41) && !sixteen_bit(42));
    }

    #[test]
    fn programs_are_found_by_text_in_their_container() {
        let texts = parse(" VS_corona, PS_corona ,");
        assert_eq!(texts.len(), 2);
        assert!(holds(b"....VS_corona\0...", &texts));
        assert!(holds(b"PS_corona", &texts));
        assert!(!holds(b"VS_coron", &texts));
        assert!(!holds(b"", &texts));
    }

    #[test]
    fn a_place_kept_twice_and_used_in_turns_is_back_every_other_time() {
        let mut e = [(0, 0), (0, 0)];
        // First sight: nothing to compare with.
        let (c, b, n) = track(e, 10, 1);
        assert!(!c && !b);
        e = n;
        // Seen again the same frame: not counted.
        let (c, b, n) = track(e, 10, 1);
        assert!(!c && !b);
        e = n;
        // A, B, A, B: changed each time, back from the third on.
        let (c, b, n) = track(e, 11, 2);
        assert!(c && !b);
        e = n;
        let (c, b, n) = track(e, 12, 1);
        assert!(c && b);
        e = n;
        let (c, b, _) = track(e, 13, 2);
        assert!(c && b);
        // A, A: unchanged.
        let (c, b, _) = track([(5, 7), (4, 7)], 6, 7);
        assert!(!c && !b);
    }

    #[test]
    fn reads_noted_by_a_list_are_looked_at_when_it_is_submitted_and_a_double_buffer_shows() {
        // Title memory the card reads in place: one place the title writes
        // A, B, A in three frames, one it leaves alone.
        let mut turns = vec![1u8; 256];
        let still = vec![7u8; 256];
        let (a, b) = (turns.as_ptr() as usize, still.as_ptr() as usize);
        let before = COUNTS.each_ref().map(|p| p[1].each_ref().map(|c| c.load(Relaxed)));
        // A list's notes, in a list that its submission takes by value
        // (as `crate::list::Detached` takes the host list): moved, they are
        // found where the list is when it is submitted.
        struct List {
            _other: [u64; 4],
            watched: Noted,
        }
        for (frame, byte) in [(100u64, 1u8), (101, 2), (102, 1)] {
            turns.fill(byte);
            let list = List { _other: [0; 4], watched: Noted::default() };
            // The same read twice in one list is noted once.
            list.watched.note(frame, vec![Read::InPlace(a, 256, What::default()), Read::InPlace(a, 256, What::default())]);
            list.watched.note(frame, vec![Read::InPlace(b, 256, What::default())]);
            let sent = Box::new(list);
            let taken = sent.watched.take();
            assert_eq!(taken.len(), 2);
            assert!(taken.iter().all(|(f, _)| *f == frame));
            assert!(sent.watched.take().is_empty());
            look(taken);
        }
        // Noted frames ago and never sent: let go at the next note.
        let stale = Noted::default();
        stale.note(10, vec![Read::InPlace(a, 256, What::default())]);
        stale.note(30, vec![Read::InPlace(b, 256, What::default())]);
        assert_eq!(stale.take().iter().map(|(f, r)| (*f, r.place())).collect::<Vec<_>>(), vec![(30, (b, 256))]);
        let after = COUNTS.each_ref().map(|p| p[1].each_ref().map(|c| c.load(Relaxed)));
        let d = |p: usize, k: usize| after[p][k] - before[p][k];
        // Looked at: two places in frames 100 and 102 (even), two in 101.
        assert_eq!((d(0, 0), d(1, 0)), (4, 2));
        // Changed since last seen: the place in turns, in 101 and in 102;
        // back to the time before: in 102.
        assert_eq!((d(1, 3), d(0, 3), d(0, 4), d(1, 4)), (1, 1, 1, 0));
        drop(still);
    }

    #[test]
    fn a_slot_is_judged_by_its_descriptor_bytes_against_one_made_from_the_record() {
        let made = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(classify(&made, Some(&made)), 0);
        assert_eq!(classify(&[0; 8], Some(&made)), 2);
        assert_eq!(classify(&[0; 8], None), 2);
        assert_eq!(classify(&[9; 8], Some(&made)), 3);
        assert_eq!(classify(&[9; 8], None), 4);
        assert_eq!(hex(&[1, 0, 0, 0, 0xff, 0, 0, 0]), "00000001 000000ff");
    }

    #[test]
    fn unlike_bytes_are_found_and_counted() {
        assert_eq!(unlike(&[1, 2, 3, 4], &[1, 2, 3, 4]), None);
        assert_eq!(unlike(&[1, 2, 3, 4], &[1, 9, 3, 8]), Some((1, 2)));
    }
}
