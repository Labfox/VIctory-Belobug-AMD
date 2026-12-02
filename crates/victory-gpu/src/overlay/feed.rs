//! What other crates give the menu, and what the menu asks of them.
//!
//! - Sections of rows: the HLE probes of the title's streaming
//!   (`victory_hle::title_stream`) put their latest look here; the menu's
//!   title tab shows each as rows of a name and a value.
//! - The title's quality levels (`victory_hle::title_settings`): their live
//!   values and whether they can be changed ([`publish_title_settings`]);
//!   the menu's changes wait here ([`request_title_settings`]) until the
//!   title's own settings update takes them on its thread
//!   ([`take_title_settings_request`]), and what came of it is said back
//!   ([`title_settings_outcome`]).
//! - The Cheats tab (`VICTORY_CHEATS`, `victory_hle::title_cheats`): which
//!   cheats the game's code allows ([`publish_cheats`]); a click waits here
//!   ([`request_cheat`]) until one of the title's threads takes it
//!   ([`take_cheat_request`]) and hands it to the game's own task queue, and
//!   what the game did is said back ([`cheat_outcome`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Instant;

struct Section {
    name: &'static str,
    at: Instant,
    rows: Vec<(String, String)>,
}

static SECTIONS: Mutex<Vec<Section>> = Mutex::new(Vec::new());

/// Puts `rows` in place of what section `name` held.
pub fn publish(name: &'static str, rows: Vec<(String, String)>) {
    let mut sections = SECTIONS.lock().unwrap_or_else(|e| e.into_inner());
    let at = Instant::now();
    match sections.iter_mut().find(|s| s.name == name) {
        Some(s) => (s.at, s.rows) = (at, rows),
        None => sections.push(Section { name, at, rows }),
    }
}

/// Each section's name, seconds since it was given, and rows.
pub(crate) fn sections() -> Vec<(&'static str, f32, Vec<(String, String)>)> {
    let sections = SECTIONS.lock().unwrap_or_else(|e| e.into_inner());
    sections.iter().map(|s| (s.name, s.at.elapsed().as_secs_f32(), s.rows.clone())).collect()
}

/// A quality level of the title's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleKnob {
    /// Its name in the title's settings (`directionalShadowQuality`).
    pub name: &'static str,
    /// Its value now, and when the run began.
    pub value: u32,
    pub start: u32,
    /// The highest value offered.
    pub max: u32,
}

/// The title's levels as last read, whether they can be changed (or why
/// not), and when they were read.
#[derive(Clone, Debug)]
pub(crate) struct TitleSettings {
    pub(crate) knobs: Vec<TitleKnob>,
    pub(crate) edit: Result<(), String>,
    pub(crate) at: Instant,
    /// What came of the last change asked for, and when.
    pub(crate) done: Option<(Outcome, String, Instant)>,
    /// The game's settings update as our hook saw it: calls, and seconds
    /// since the last one (`None`: not since the start).
    pub(crate) update: (u64, Option<f32>),
}

/// Where a change asked for stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Asked, not taken by the game yet.
    Waiting,
    /// The game took it and applied it, and the levels read back hold it.
    Applied,
    /// Refused or put back, with the reason in the text.
    Refused,
}

/// Bytes the title's DirectStorage reads delivered since the start
/// (`victory_hle::modules::dstorage`), for the startup card.
static DATA_READ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A DirectStorage request of the title's finished with `bytes`.
#[inline]
pub fn add_data_read(bytes: u64) {
    DATA_READ.fetch_add(bytes, Relaxed);
}

pub(crate) fn data_read() -> u64 {
    DATA_READ.load(Relaxed)
}

static TITLE: Mutex<Option<TitleSettings>> = Mutex::new(None);
static REQUEST: Mutex<Option<Vec<(&'static str, u32)>>> = Mutex::new(None);
static PENDING: AtomicBool = AtomicBool::new(false);
/// When the waiting request was asked for.
static ASKED: Mutex<Option<Instant>> = Mutex::new(None);
/// What came of the last request before the levels were first published.
static OUTCOME: Mutex<Option<(Outcome, String, Instant)>> = Mutex::new(None);

/// The title's quality levels as read now; `edit`: whether the menu can
/// change them (`Err`: why not, shown in the menu); `update`: the game's
/// settings update's calls and seconds since its last.
pub fn publish_title_settings(knobs: Vec<TitleKnob>, edit: Result<(), String>, update: (u64, Option<f32>)) {
    let mut title = TITLE.lock().unwrap_or_else(|e| e.into_inner());
    let done = OUTCOME.lock().unwrap_or_else(|e| e.into_inner()).clone();
    *title = Some(TitleSettings { knobs, edit, at: Instant::now(), done, update });
}

/// What came of the change asked for, for the menu (and the log, by the
/// caller).
pub fn title_settings_outcome(outcome: Outcome, text: String) {
    let at = Instant::now();
    *OUTCOME.lock().unwrap_or_else(|e| e.into_inner()) = Some((outcome, text.clone(), at));
    if let Some(title) = TITLE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        title.done = Some((outcome, text, at));
    }
}

/// How long the waiting request has waited.
pub fn title_settings_request_age() -> Option<std::time::Duration> {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).map(|t| t.elapsed())
}

/// A function of the HLE side's that may take a waiting request on the
/// title's thread ([`title_thread_point`]).
static TITLE_THREAD_POINT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Sets what [`title_thread_point`] runs.
pub fn set_title_thread_point(f: fn()) {
    let _ = TITLE_THREAD_POINT.set(f);
}

/// The title called into our layer (its frame wait, its input reading):
/// with a request waiting, the HLE side may take it here, on this thread.
#[inline]
pub fn title_thread_point() {
    if PENDING.load(Relaxed)
        && let Some(f) = TITLE_THREAD_POINT.get()
    {
        f();
    }
    if (CHEAT_PENDING.load(Relaxed) || CHEAT_TICKING.load(Relaxed))
        && let Some(f) = CHEAT_THREAD_POINT.get()
    {
        f();
    }
}

/// A cheat of the menu's Cheats tab (`VICTORY_CHEATS`). The HLE side
/// (`victory_hle::title_cheats`) makes it with the game's own functions, on
/// the game's update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cheat {
    /// The player's health back to full.
    Heal,
    /// No wanted level.
    ClearWanted,
    /// One star more.
    WantedUp,
    /// One star less.
    WantedDown,
    /// The player's vehicle repaired.
    RepairVehicle,
    /// The next weather.
    NextWeather,
    /// The clock moved on to this hour (0-23), as the game skips time.
    SetHour(u8),
    /// One of the game's own cheat vehicles spawned in front of the player:
    /// the index in [`CHEAT_VEHICLES`].
    SpawnVehicle(u8),
    /// Cash added to the player's inventory by the game's own reward path.
    AddCash,
    /// God mode turned on (`true`) or off: the player's health refilled on
    /// the game's update while on.
    GodMode(bool),
}

/// The game's cheat vehicles the Cheats tab spawns: the number of the
/// game's dormant cheat (7-15; 12 spawns the same model as 7 and is left
/// out) and what the menu calls it. The model names are not in the game's
/// code (64-bit model hashes only, `victory_hle::title_cheats`).
pub const CHEAT_VEHICLES: [(u8, &str); 8] =
    [(7, "No. 7"), (8, "No. 8"), (9, "No. 9"), (10, "No. 10"), (11, "No. 11"), (13, "No. 13"), (14, "No. 14"), (15, "No. 15")];

impl Cheat {
    /// Each kind of cheat once (a time of day stands for all hours).
    pub const ALL: [Cheat; 10] = [
        Cheat::Heal,
        Cheat::ClearWanted,
        Cheat::WantedUp,
        Cheat::WantedDown,
        Cheat::RepairVehicle,
        Cheat::NextWeather,
        Cheat::SetHour(0),
        Cheat::SpawnVehicle(0),
        Cheat::AddCash,
        Cheat::GodMode(false),
    ];

    /// A number for passing through the game's task queue: the kind in the
    /// low byte, its value (an hour, a vehicle, on or off) above it.
    pub fn code(self) -> u32 {
        match self {
            Cheat::Heal => 0,
            Cheat::ClearWanted => 1,
            Cheat::WantedUp => 2,
            Cheat::WantedDown => 3,
            Cheat::RepairVehicle => 4,
            Cheat::NextWeather => 5,
            Cheat::SetHour(h) => 6 | u32::from(h % 24) << 8,
            Cheat::SpawnVehicle(i) => 7 | u32::from(i) << 8,
            Cheat::AddCash => 8,
            Cheat::GodMode(on) => 9 | u32::from(on) << 8,
        }
    }

    pub fn from_code(code: u32) -> Option<Cheat> {
        match code & 0xff {
            6 => Some(Cheat::SetHour(((code >> 8) % 24) as u8)),
            7 => ((code >> 8) < CHEAT_VEHICLES.len() as u32).then_some(Cheat::SpawnVehicle((code >> 8) as u8)),
            9 if code >> 8 <= 1 => Some(Cheat::GodMode(code >> 8 == 1)),
            kind if code >> 8 == 0 => Cheat::ALL.get(kind as usize).copied().filter(|c| !c.has_value()),
            _ => None,
        }
    }

    /// The cheat without its value (what availability and outcomes are
    /// kept by).
    pub fn kind(self) -> Cheat {
        match self {
            Cheat::SetHour(_) => Cheat::SetHour(0),
            Cheat::SpawnVehicle(_) => Cheat::SpawnVehicle(0),
            Cheat::GodMode(_) => Cheat::GodMode(false),
            c => c,
        }
    }

    /// Whether the cheat carries a value (its code has bits above the kind).
    fn has_value(self) -> bool {
        matches!(self, Cheat::SetHour(_) | Cheat::SpawnVehicle(_) | Cheat::GodMode(_))
    }

    /// What the menu calls it.
    pub fn label(self) -> &'static str {
        match self {
            Cheat::Heal => "Heal",
            Cheat::ClearWanted => "Clear wanted level",
            Cheat::WantedUp => "Wanted level +1",
            Cheat::WantedDown => "Wanted level −1",
            Cheat::RepairVehicle => "Repair vehicle",
            Cheat::NextWeather => "Next weather",
            Cheat::SetHour(_) => "Time of day",
            Cheat::SpawnVehicle(_) => "Spawn a cheat vehicle",
            Cheat::AddCash => "Add cash",
            Cheat::GodMode(_) => "God mode",
        }
    }
}

/// What the HLE side said of each cheat (whether the game's functions are
/// the ones expected), and what came of the ones asked for.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cheats {
    /// `None`: not checked yet.
    pub(crate) each: Option<Vec<(Cheat, Result<(), String>)>>,
    /// The last outcome of each cheat asked for, and when.
    pub(crate) done: Vec<(Cheat, Outcome, String, Instant)>,
}

static CHEATS: Mutex<Cheats> = Mutex::new(Cheats { each: None, done: Vec::new() });
/// The cheats asked for and not taken yet, oldest first, with when.
static CHEAT_QUEUE: Mutex<std::collections::VecDeque<(Cheat, Instant)>> = Mutex::new(std::collections::VecDeque::new());
static CHEAT_PENDING: AtomicBool = AtomicBool::new(false);
/// A function of the HLE side's that may take waiting cheats on the title's
/// thread ([`title_thread_point`]).
static CHEAT_THREAD_POINT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();
/// Whether the HLE side wants [`title_thread_point`] even with no cheat
/// waiting (god mode refills the health on the game's update while on).
static CHEAT_TICKING: AtomicBool = AtomicBool::new(false);
/// Whether god mode is on, as the HLE side last made it (what the menu's
/// button shows).
static GOD_MODE: AtomicBool = AtomicBool::new(false);
/// At most this many cheats wait (more clicks while the game is busy are
/// refused, not stacked).
const CHEAT_QUEUE_MAX: usize = 4;

/// Sets what [`title_thread_point`] runs while a cheat waits.
pub fn set_cheat_thread_point(f: fn()) {
    let _ = CHEAT_THREAD_POINT.set(f);
}

/// Whether [`title_thread_point`] calls the HLE side's function on every
/// call of the title's, not only while a cheat waits.
pub fn set_cheat_ticking(on: bool) {
    CHEAT_TICKING.store(on, Relaxed);
}

/// God mode is on or off now (the HLE side made it so).
pub fn set_god_mode(on: bool) {
    GOD_MODE.store(on, Relaxed);
}

/// Whether god mode is on.
pub fn god_mode() -> bool {
    GOD_MODE.load(Relaxed)
}

/// Whether the Cheats tab is on (`VICTORY_CHEATS`, else the menu's saved
/// choice; off by default).
pub fn cheats_enabled() -> bool {
    crate::live::CHEATS.get()
}

/// Whether each cheat can be made (`Err`: why not, shown in the menu).
pub fn publish_cheats(each: Vec<(Cheat, Result<(), String>)>) {
    CHEATS.lock().unwrap_or_else(|e| e.into_inner()).each = Some(each);
}

pub(crate) fn cheats() -> Cheats {
    CHEATS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// What the menu was told of `cheat` last.
pub fn last_cheat_outcome(cheat: Cheat) -> Option<(Outcome, String)> {
    cheats().done.iter().find(|d| d.0.kind() == cheat.kind()).map(|d| (d.1, d.2.clone()))
}

/// What came of a cheat asked for, for the menu (and the log, by the
/// caller).
pub fn cheat_outcome(cheat: Cheat, outcome: Outcome, text: String) {
    let mut cheats = CHEATS.lock().unwrap_or_else(|e| e.into_inner());
    cheats.done.retain(|d| d.0.kind() != cheat.kind());
    cheats.done.push((cheat, outcome, text, Instant::now()));
}

/// The menu asks for `cheat` (a click). Refused when the tab is off, when
/// the HLE side said it cannot be made, or when too many wait.
pub(crate) fn request_cheat(cheat: Cheat) {
    let refused = |why: &str| cheat_outcome(cheat, Outcome::Refused, why.to_owned());
    if !cheats_enabled() {
        return refused("Cheats are off (Switches, Overlay, Cheats tab).");
    }
    match cheats().each.as_ref().and_then(|each| each.iter().find(|e| e.0 == cheat.kind()).map(|e| e.1.clone())) {
        Some(Ok(())) => {}
        Some(Err(why)) => return refused(&why),
        None => return refused("Not checked yet: the game's code is compared once it is loaded."),
    }
    let mut queue = CHEAT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    // A second click on the same kind replaces the value (another hour).
    if let Some(waiting) = queue.iter_mut().find(|q| q.0.kind() == cheat.kind()) {
        waiting.0 = cheat;
        return;
    }
    if queue.len() >= CHEAT_QUEUE_MAX {
        drop(queue);
        return refused("The game has not taken the last ones yet; try again in a moment.");
    }
    queue.push_back((cheat, Instant::now()));
    CHEAT_PENDING.store(true, Relaxed);
    drop(queue);
    tracing::info!(cheat = cheat.label(), "menu: cheat asked for (made by the game's own functions on its update)");
    cheat_outcome(cheat, Outcome::Waiting, "Asked; waiting for one of the game's threads.".to_owned());
}

/// Whether a cheat waits (one load: the title's threads ask often).
#[inline]
pub fn cheats_pending() -> bool {
    CHEAT_PENDING.load(Relaxed)
}

/// Whether the HLE side wants a call on one of the title's threads: a
/// cheat waits, or god mode is on (two atomic loads: the title's
/// task-queue hook asks on every call).
#[inline]
pub fn cheat_wants_thread() -> bool {
    CHEAT_PENDING.load(Relaxed) || CHEAT_TICKING.load(Relaxed)
}

/// How long the oldest waiting cheat has waited.
pub fn cheat_request_age() -> Option<std::time::Duration> {
    CHEAT_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).front().map(|q| q.1.elapsed())
}

/// The oldest cheat asked for, once.
pub fn take_cheat_request() -> Option<Cheat> {
    let mut queue = CHEAT_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let taken = queue.pop_front().map(|q| q.0);
    if queue.is_empty() {
        CHEAT_PENDING.store(false, Relaxed);
    }
    taken
}

/// The cheats that wait, each said refused with `why` (the tab was turned
/// off before the game took them).
pub fn drop_cheat_requests(why: &str) {
    while let Some(cheat) = take_cheat_request() {
        cheat_outcome(cheat, Outcome::Refused, why.to_owned());
    }
}

pub(crate) fn title_settings() -> Option<TitleSettings> {
    TITLE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The menu asks for these levels (name, value); a request not taken yet
/// is replaced.
pub(crate) fn request_title_settings(changes: Vec<(&'static str, u32)>) {
    tracing::info!(?changes, "menu: the title's quality levels asked for (applied by the title's next settings update)");
    *REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = Some(changes);
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    PENDING.store(true, Relaxed);
    title_settings_outcome(Outcome::Waiting, "Asked; waiting for the game's settings update to take it.".to_owned());
}

/// The menu's "Force apply": the waiting change may be made at the next
/// call of the title's into our layer on any of its threads (its frame
/// wait, its input reading), not only on the thread its settings update
/// last ran on. In the game that update runs while loading only, and that
/// thread never calls into ours afterwards: a change waited for ever.
static FORCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The menu forces the waiting change ([`FORCE`]).
pub(crate) fn force_title_settings() {
    if PENDING.load(Relaxed) {
        tracing::info!("menu: the waiting change of the title's quality levels is forced (made at the title's next call into ours, on its frame or input thread)");
        FORCE.store(true, Relaxed);
        title_settings_outcome(Outcome::Waiting, "Forced; making it at the game's next frame.".to_owned());
    }
}

/// Whether the waiting change is forced ([`FORCE`]).
pub fn title_settings_forced() -> bool {
    FORCE.load(Relaxed)
}

/// Whether a change waits (one load: the title's settings update asks
/// every frame).
#[inline]
pub fn title_settings_pending() -> bool {
    PENDING.load(Relaxed)
}

/// The change asked for, once.
pub fn take_title_settings_request() -> Option<Vec<(&'static str, u32)>> {
    if !PENDING.swap(false, Relaxed) {
        return None;
    }
    FORCE.store(false, Relaxed);
    *ASKED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    REQUEST.lock().unwrap_or_else(|e| e.into_inner()).take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_is_replaced() {
        publish("test section", vec![("a".into(), "1".into())]);
        publish("test section", vec![("b".into(), "2".into())]);
        let all = sections();
        let found: Vec<_> = all.iter().filter(|s| s.0 == "test section").collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].2, vec![("b".to_string(), "2".to_string())]);
    }

    #[test]
    fn a_request_is_taken_once() {
        request_title_settings(vec![("localShadowQuality", 2)]);
        request_title_settings(vec![("localShadowQuality", 3)]);
        assert!(title_settings_pending());
        assert_eq!(take_title_settings_request(), Some(vec![("localShadowQuality", 3)]));
        assert_eq!(take_title_settings_request(), None);
        // (One test: the request is shared.) Forcing needs a waiting
        // change, and taking it ends the force.
        force_title_settings();
        assert!(!title_settings_forced());
        request_title_settings(vec![("hairQuality", 1)]);
        force_title_settings();
        assert!(title_settings_forced());
        assert_eq!(take_title_settings_request(), Some(vec![("hairQuality", 1)]));
        assert!(!title_settings_forced());
    }

    use super::last_cheat_outcome as last_outcome;

    /// (One test: the queue is shared.) A click is refused while the tab is
    /// off, before the HLE side checked the game's code, and for a cheat it
    /// said cannot be made; otherwise it waits once (a second click on the
    /// same is not stacked) and is taken once, oldest first; at most
    /// `CHEAT_QUEUE_MAX` wait; turning the tab off refuses what waits.
    #[test]
    fn a_cheat_is_asked_for_once_and_only_when_it_can_be() {
        for (i, c) in Cheat::ALL.iter().enumerate() {
            assert_eq!(Cheat::from_code(c.code()), Some(*c));
            assert_eq!(c.code() as usize, i);
        }
        assert_eq!(Cheat::from_code(99), None);
        assert_eq!(Cheat::from_code(Cheat::SetHour(20).code()), Some(Cheat::SetHour(20)));
        assert_eq!(Cheat::from_code(Cheat::SetHour(25).code()), Some(Cheat::SetHour(1)));
        assert_eq!(Cheat::from_code(0x105), None);
        assert_eq!(Cheat::SetHour(7).kind(), Cheat::SetHour(0));
        assert_eq!(Cheat::from_code(Cheat::SpawnVehicle(7).code()), Some(Cheat::SpawnVehicle(7)));
        assert_eq!(Cheat::from_code(Cheat::SpawnVehicle(8).code()), None);
        assert_eq!(Cheat::from_code(Cheat::GodMode(true).code()), Some(Cheat::GodMode(true)));
        assert_eq!(Cheat::from_code(0x209), None);
        assert_eq!(Cheat::from_code(0x108), None);
        assert_eq!(Cheat::SpawnVehicle(3).kind(), Cheat::SpawnVehicle(0));
        assert_eq!(Cheat::GodMode(true).kind(), Cheat::GodMode(false));

        crate::live::CHEATS.store(false);
        request_cheat(Cheat::Heal);
        assert!(!cheats_pending());
        assert_eq!(last_outcome(Cheat::Heal).unwrap().0, Outcome::Refused);

        crate::live::CHEATS.store(true);
        request_cheat(Cheat::Heal);
        assert!(!cheats_pending());
        assert!(last_outcome(Cheat::Heal).unwrap().1.starts_with("Not checked yet"));

        let mut each: Vec<_> = Cheat::ALL.iter().map(|c| (*c, Ok(()))).collect();
        each[Cheat::NextWeather.code() as usize].1 = Err("Not available: another build.".to_owned());
        publish_cheats(each);
        request_cheat(Cheat::NextWeather);
        assert!(!cheats_pending());
        assert_eq!(last_outcome(Cheat::NextWeather), Some((Outcome::Refused, "Not available: another build.".to_owned())));

        request_cheat(Cheat::ClearWanted);
        request_cheat(Cheat::Heal);
        request_cheat(Cheat::ClearWanted);
        assert!(cheats_pending());
        assert!(cheat_request_age().is_some());
        assert_eq!(last_outcome(Cheat::Heal).unwrap().0, Outcome::Waiting);
        assert_eq!(take_cheat_request(), Some(Cheat::ClearWanted));
        assert!(cheats_pending());
        assert_eq!(take_cheat_request(), Some(Cheat::Heal));
        assert!(!cheats_pending());
        assert_eq!(take_cheat_request(), None);

        // Another hour before the game took the first: the later one.
        request_cheat(Cheat::SetHour(8));
        request_cheat(Cheat::SetHour(21));
        assert_eq!(last_outcome(Cheat::SetHour(0)).unwrap().0, Outcome::Waiting);
        assert_eq!(take_cheat_request(), Some(Cheat::SetHour(21)));
        assert_eq!(take_cheat_request(), None);

        for c in [Cheat::Heal, Cheat::ClearWanted, Cheat::WantedUp, Cheat::WantedDown, Cheat::RepairVehicle] {
            request_cheat(c);
        }
        assert_eq!(last_outcome(Cheat::RepairVehicle).unwrap().0, Outcome::Refused);
        crate::live::CHEATS.store(false);
        drop_cheat_requests("Cheats were turned off.");
        assert!(!cheats_pending());
        assert_eq!(last_outcome(Cheat::WantedDown), Some((Outcome::Refused, "Cheats were turned off.".to_owned())));
    }
}
