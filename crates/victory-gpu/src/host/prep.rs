//! Submission-time preparation (R2: `VICTORY_SUBMIT_PREP`, live in `VICTORY_AB`).
//!
//! Previously, the lane thread ("victory-submit") did all of a submission's
//! planning, write-watch asking, buffer/texture refreshing, upload fills,
//! snapshots, card copies, and sending one submission at a time while waiting
//! submissions sat behind it in `queue::behind::Lane`.
//!
//! By the D3D12 / GDK rule, bytes read by a submitted command list must be
//! final when the list is submitted (or, behind a wait for a fence or memory
//! value the CPU may meet, when that wait is met). So the moment a submission
//! is **submitted and translated** is the earliest correct time to:
//!
//! 1. **Plan**: finish `aside` heap-pass refreshes (`take_coming`) and fold
//!    each list's deferred steps into a `ListFront`. Valid even behind a wait.
//!    Not the refreshes a list is given **at its turn** (`aside::given`: the
//!    first list of a frame, in the order of the submissions, that picks views
//!    from the heap gets the whole pass's): which list that is nobody knows
//!    before. They change the list's steps, so its fold and its fills made
//!    here are not used (each is of steps of a [`steps_mark`]): it is folded
//!    again, and what that fold has that was not asked is asked then.
//! 2. **Ask**: query the kernel write watch (`watch::ask_early_ranges`) for
//!    write-watched ranges without touching the lane's `JOURNAL.ahead`. Dirty
//!    pages are recorded durably in `JOURNAL.notes`.
//! 3. **Copy**: refresh host copies that no active flight or lane submission
//!    holds (`Shadow::try_early_lock`, `!writes_pending`, not overlapping
//!    unlanded flight writes), and copy safe upload-memory fills
//!    (`Step::Fill`) into their list's own scratch memory. Textures stay with
//!    the lane: a staging buffer's "filled anew" is claimed by the next list
//!    prepared that shows the texture, also one of a submission ahead of this
//!    one, whose upload would take a buffer half filled (a streamed texture's
//!    levels come in while lists that do not read those levels are in the
//!    line) and leave this submission none.
//!
//! At the submission's turn on the lane, only order-dependent work remains:
//! validating against intervening queue wait-floors and our own title-memory
//! writes (landings, title buffer copies, remaps, `Step::Run`), acquiring
//! `FlightGuard`s, installing the validated early ask (and asking only any
//! invalidated or missing ranges), refreshing any flight-held copies, taking
//! snapshots, uploading card buffers, and sending. With the switch off (and
//! not named in `VICTORY_AB`) no copy is held for a flight and nothing notes
//! our own writes ([`wanted`]).
//!
//! **R3 Stage 1 extension point**: [`SubmissionPrep`] / [`PrepResult`] is the
//! shared "ready at submission" object designed so R3 Stage 1's per-submission
//! descriptor table resolution plugs directly into the `Planning` stage.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};
use std::time::Instant;

use super::{HostList, ListFront, Step, join_fronts, list_front, steps_mark, wide_textures};

/// Operating mode of R2 (`VICTORY_SUBMIT_PREP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Disabled (M4 gap is still measured cheaply on `VICTORY_ASYNC_SUBMIT`).
    Off,
    /// Step 1: plan + ask at submit+translated, then re-ask every covered
    /// range at the turn and count/log any pages written in between.
    Check,
    /// Step 2: plan + ask at submit+translated and reuse the early ask at the
    /// turn (no early copies).
    Ask,
    /// Steps 3-4: plan + ask + early copy for copies no flight holds and safe
    /// upload fills.
    Full,
}

/// Active R2 mode (`VICTORY_SUBMIT_PREP`, live in `VICTORY_AB`).
pub(crate) fn mode() -> Mode {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SUBMIT_PREP") {
        return if on { Mode::Full } else { Mode::Off };
    }
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_SUBMIT_PREP").ok().as_deref().map(str::trim) {
        Some("check") | Some("CHECK") => Mode::Check,
        Some("ask") | Some("ASK") => Mode::Ask,
        Some("1") | Some("full") | Some("FULL") | Some("true") => Mode::Full,
        _ => Mode::Off,
    })
}

/// Whether R2 submission-time preparation is active now.
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

/// Whether check mode (re-asking valid early-asked ranges at the turn to count
/// differences against landings / title writes) is active now.
pub(crate) fn check_on() -> bool {
    if mode() == Mode::Check {
        return true;
    }
    static EXTRA: OnceLock<bool> = OnceLock::new();
    *EXTRA.get_or_init(|| crate::switch::on("VICTORY_SUBMIT_PREP_CHECK"))
}

/// Whether the lane reuses early write-watch asks (`Ask` or `Full`).
pub(crate) fn use_ask() -> bool {
    matches!(mode(), Mode::Ask | Mode::Full)
}

/// Whether the prep workers run early copies (`Full`).
pub(crate) fn early_copy() -> bool {
    mode() == Mode::Full
}

/// Whether R2 is on or may come on in this run (`VICTORY_AB` names it): what
/// it needs known about flights and our own writes is then kept all the time,
/// as both outlive a change of the switch. The same answer for the whole run.
pub(crate) fn wanted() -> bool {
    static WANTED: OnceLock<bool> = OnceLock::new();
    *WANTED.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit("VICTORY_SUBMIT_PREP").is_some() {
            return true;
        }
        on()
    })
}

// ---------------------------------------------------------------------------
// Monotonic microsecond clock (M4) and per-queue wait floors.

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Monotonic microseconds since process start (always >= 1).
pub(crate) fn micros_now() -> u64 {
    (EPOCH.elapsed().as_micros() as u64).max(1)
}

/// Per-queue wait-floor generation: bumped whenever a queue passes a wait that
/// the CPU may have met in memory (`queue/behind.rs`, mirroring Port 7).
static FLOOR_NEXT: AtomicU64 = AtomicU64::new(1);
static QUEUE_FLOORS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());

/// Current wait-floor generation for `queue`.
pub(crate) fn queue_floor(queue: usize) -> u64 {
    let floors = QUEUE_FLOORS.lock().unwrap_or_else(|e| e.into_inner());
    floors.iter().find(|f| f.0 == queue).map_or(0, |f| f.1)
}

/// Raises `queue`'s wait floor because `queue` just passed a wait that the CPU
/// may have met in memory. Any earlier `EarlyAsk` / `EarlyCopy` for `queue`
/// captured a smaller floor and will be invalidated at its turn.
pub(crate) fn raise_queue_floor(queue: usize) -> u64 {
    let next = FLOOR_NEXT.fetch_add(1, Ordering::AcqRel) + 1;
    let mut floors = QUEUE_FLOORS.lock().unwrap_or_else(|e| e.into_inner());
    match floors.iter_mut().find(|f| f.0 == queue) {
        Some(f) => f.1 = f.1.max(next),
        None => floors.push((queue, next)),
    }
    next
}

// ---------------------------------------------------------------------------
// M4 gap measurement & R2 counters.

/// M4 samples (microseconds between "submitted & translated" and "turn on the
/// lane") gathered since the last frame-rate line.
const M4_SAMPLE_CAP: usize = 4096;
static M4_SAMPLES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// [0]: count, [1]: sum_us, [2]: count >= 2 ms, [3]: max_us.
static M4_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Records one submission's M4 gap (microseconds).
pub(crate) fn record_m4_gap(gap_us: u64) {
    M4_STATS[0].fetch_add(1, Ordering::Relaxed);
    M4_STATS[1].fetch_add(gap_us, Ordering::Relaxed);
    if gap_us >= 2_000 {
        M4_STATS[2].fetch_add(1, Ordering::Relaxed);
    }
    M4_STATS[3].fetch_max(gap_us, Ordering::Relaxed);
    if let Ok(mut samples) = M4_SAMPLES.try_lock()
        && samples.len() < M4_SAMPLE_CAP
    {
        samples.push(gap_us);
    }
}

/// R2 counters since the last frame-rate line.
static R2_STATS: [AtomicU64; 17] = [const { AtomicU64::new(0) }; 17];
pub(crate) const S_QUEUED: usize = 0;
pub(crate) const S_DONE: usize = 1;
pub(crate) const S_CANCELLED: usize = 2;
pub(crate) const S_BEHIND_WAIT: usize = 3;
pub(crate) const S_FLOOR_STALE: usize = 4;
pub(crate) const S_ASK_REUSED: usize = 5;
pub(crate) const S_ASK_MISSING: usize = 6;
pub(crate) const S_ASK_DIRTY_BUCKET: usize = 7;
pub(crate) const S_CHECK_DIFFS: usize = 8;
pub(crate) const S_CHECK_PAGES: usize = 9;
pub(crate) const S_SHADOWS_COPIED: usize = 10;
pub(crate) const S_SHADOWS_HELD: usize = 11;
pub(crate) const S_FILLS_SKIPPED: usize = 12;
pub(crate) const S_FRONTS_REUSED: usize = 13;
pub(crate) const S_LANE_WAIT_NS: usize = 14;
pub(crate) const S_WORKER_US: usize = 15;
pub(crate) const S_PLAN_STALE: usize = 16;

#[inline]
pub(crate) fn stat_add(which: usize, n: u64) {
    R2_STATS[which].fetch_add(n, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------
// The "ready at submission" object (shared foundation for R2 and R3 Stage 1).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Waiting for thin recordings to finish translating.
    WaitingTranslation,
    /// Enqueued in the prep pool (waiting for a worker).
    Queued,
    /// Worker is reading `HostList`s (`take_coming` + `list_front`).
    Planning,
    /// Worker is no longer touching `r.back()`; running `watch::ask_early_ranges`.
    Asking,
    /// Worker is running early copies for unheld shadows / safe fills.
    Copying,
    /// Worker finished all stages it started.
    Done,
    /// Cancelled before starting `Planning` (lane reached it first).
    Cancelled,
}

enum PrepSource {
    /// `VICTORY_THIN=1`: recordings kept alive while `Planning` inspects their
    /// `back()` lists (`r.done()` is guaranteed true before `Planning` runs).
    Recordings(Arc<[Arc<crate::list::thin::Recording>]>),
    /// `VICTORY_THIN=0`: raw `*const HostList` pointers owned by `Job::Run`'s
    /// `Detached` lists (guaranteed alive because `HostList::drop` and
    /// `Host::submit` call `finish_for_turn` before freeing or recycling).
    Detached(Vec<usize>),
}

// SAFETY: `Recording` is Send+Sync and `HostList` pointers in `Detached` stay
// alive until `finish_for_turn` completes (enforced by `Host::submit` and
// `HostList::drop`).
unsafe impl Send for PrepSource {}

/// One list folded during `Planning`.
pub(super) struct FoldedList {
    pub(super) list_id: usize,
    pub(super) part_index: usize,
    pub(super) front: ListFront,
    pub(super) mark: (usize, usize),
}

/// An upload fill of a list copied early: the place of its step among the
/// list's steps as they were folded (`mark`), and what it read.
#[derive(Clone, Copy)]
pub(super) struct EarlyFill {
    list_id: usize,
    mark: (usize, usize),
    step: usize,
    src: usize,
    len: usize,
}

/// Output produced by [`SubmissionPrep`] for the lane to consume at its turn.
#[derive(Default)]
pub(super) struct PrepResult {
    /// Pre-folded `ListFront`s per `HostList::id()`.
    pub(super) fronts: Vec<FoldedList>,
    /// Part 0's early write-watch asking (if eligible and completed).
    pub(super) early_ask: Option<crate::watch::EarlyAsk>,
    /// Queue wait-floor captured right before `early_ask` began.
    pub(super) wait_floor: u64,
    /// `watch::our_write_gen()` captured before the early fills.
    pub(super) copy_write_gen: u64,
    /// Upload fills copied early.
    pub(super) early_fills: Vec<EarlyFill>,
    // R3 Stage 1 extension point:
    // Per-submission resolved descriptor tables, persistent view holds, and
    // refresh sets computed at submit+translated time belong right here.
}

/// One submission's "ready at submission" preparation handle.
pub(crate) struct SubmissionPrep {
    /// Order number from `queue::behind::Lane` (FIFO priority in the pool).
    pub(crate) seq: u64,
    /// Title queue address this submission belongs to.
    pub(crate) queue: usize,
    /// Monotonic microseconds when submitted AND translated (0 until ready).
    ready_at: AtomicU64,
    /// Ensures M4 gap is recorded once at the lane turn.
    turn_recorded: AtomicBool,
    /// True if this submission entered the queue behind an unmet wait
    /// (planning still runs; early ask/copy is skipped).
    behind_wait: bool,
    /// Set by the lane when this submission reaches its turn (or is dropped)
    /// so the worker stops promptly without stalling the lane.
    stop: AtomicBool,
    /// Source lists to inspect during `Planning`.
    source: Mutex<Option<PrepSource>>,
    /// Lifecycle state + condvar for synchronization with `unfold` / `Host::submit`.
    phase: Mutex<Phase>,
    moved: Condvar,
    /// Completed output (written by worker before `Done`, read by lane after `Done`).
    result: Mutex<PrepResult>,
}

impl SubmissionPrep {
    /// Creates a `SubmissionPrep` for a `VICTORY_THIN=1` submission (`Job::Lists`).
    /// Call [`SubmissionPrep::mark_ready`] once all recordings have `r.done() == true`.
    pub(crate) fn for_recordings(
        seq: u64,
        queue: usize,
        recordings: Option<Arc<[Arc<crate::list::thin::Recording>]>>,
        behind_wait: bool,
    ) -> Arc<Self> {
        // (Nobody would look at them: not kept.)
        let recordings = recordings.filter(|_| wanted());
        Arc::new(Self {
            seq,
            queue,
            ready_at: AtomicU64::new(0),
            turn_recorded: AtomicBool::new(false),
            behind_wait,
            stop: AtomicBool::new(false),
            source: Mutex::new(recordings.map(PrepSource::Recordings)),
            phase: Mutex::new(Phase::WaitingTranslation),
            moved: Condvar::new(),
            result: Mutex::new(PrepResult::default()),
        })
    }

    /// Creates a `SubmissionPrep` for already-translated `Detached` lists (`VICTORY_THIN=0`),
    /// immediately marking it ready and enqueuing it if R2 is enabled.
    pub(crate) fn for_detached(
        seq: u64,
        queue: usize,
        lists: &[crate::list::Detached],
        behind_wait: bool,
    ) -> Arc<Self> {
        let now = micros_now();
        let ptrs: Vec<usize> =
            if wanted() { lists.iter().map(|d| std::ptr::from_ref(d.host()) as usize).collect() } else { Vec::new() };
        let prep = Arc::new(Self {
            seq,
            queue,
            ready_at: AtomicU64::new(now),
            turn_recorded: AtomicBool::new(false),
            behind_wait,
            stop: AtomicBool::new(false),
            source: Mutex::new(Some(PrepSource::Detached(ptrs))),
            phase: Mutex::new(Phase::Queued),
            moved: Condvar::new(),
            result: Mutex::new(PrepResult::default()),
        });
        if on() && !prep.stop.load(Ordering::Relaxed) {
            enqueue(prep.clone());
        } else {
            *prep.phase.lock().unwrap_or_else(|e| e.into_inner()) = Phase::Cancelled;
            *prep.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        prep
    }

    /// Called the instant all recordings of a `Job::Lists` have finished translating.
    /// Records `ready_at` (for M4) and enqueues this submission into the R2 worker pool.
    pub(crate) fn mark_ready(self: &Arc<Self>) {
        let now = micros_now();
        if self
            .ready_at
            .compare_exchange(0, now, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        if !on() || self.stop.load(Ordering::Acquire) {
            let mut p = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            if *p == Phase::WaitingTranslation {
                *p = Phase::Cancelled;
                self.moved.notify_all();
            }
            *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        let should_enqueue = {
            let mut p = self.phase.lock().unwrap_or_else(|e| e.into_inner());
            if *p == Phase::WaitingTranslation {
                *p = Phase::Queued;
                true
            } else {
                false
            }
        };
        if should_enqueue {
            enqueue(self.clone());
        }
    }

    /// Records the M4 gap (`turn - ready_at`) once when this submission reaches
    /// its turn on the lane.
    pub(crate) fn note_turn(&self) {
        if self.turn_recorded.swap(true, Ordering::AcqRel) {
            return;
        }
        // (Not noted ready yet: the lane saw the translation end before the
        // thread that ended it came to say so. No gap, then; from its
        // submission on it would be the time of its translation.)
        let gap = match self.ready_at.load(Ordering::Acquire) {
            0 => 0,
            ready => micros_now().saturating_sub(ready),
        };
        record_m4_gap(gap);
    }

    /// Called for a `Job::Lists` before it is unfolded (`detach` / `detach_parts`
    /// on the recordings' `back()` lists), and not under the line's lock: what
    /// Planning stands at (the heap pass's thread) may wait for a thread that
    /// wants that lock. If the worker is still in `Planning`
    /// (reading `r.back()`), waits only until `Planning` hands off to `Asking`;
    /// if the worker hasn't started yet (`Queued` / `WaitingTranslation`),
    /// cancels it so the lane takes over immediately with zero wait.
    pub(crate) fn before_unfold(&self) {
        let mut p = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        match *p {
            Phase::WaitingTranslation | Phase::Queued => {
                self.stop.store(true, Ordering::Release);
                *p = Phase::Cancelled;
                self.moved.notify_all();
                drop(p);
                *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
                if wanted() {
                    stat_add(S_CANCELLED, 1);
                }
            }
            Phase::Planning => {
                let began = Instant::now();
                while *p == Phase::Planning {
                    p = self.moved.wait(p).unwrap_or_else(|e| e.into_inner());
                }
                stat_add(S_LANE_WAIT_NS, began.elapsed().as_nanos() as u64);
            }
            Phase::Asking | Phase::Copying | Phase::Done | Phase::Cancelled => {}
        }
    }

    /// Called at the start of `Host::submit` (or on `HostList::drop`): signals
    /// the worker to stop starting new optional work and waits until no worker
    /// touches this submission's data.
    pub(crate) fn finish_for_turn(&self) {
        self.stop.store(true, Ordering::Release);
        let mut p = self.phase.lock().unwrap_or_else(|e| e.into_inner());
        match *p {
            Phase::WaitingTranslation | Phase::Queued => {
                *p = Phase::Cancelled;
                self.moved.notify_all();
                drop(p);
                *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
                stat_add(S_CANCELLED, 1);
            }
            Phase::Planning | Phase::Asking | Phase::Copying => {
                let began = Instant::now();
                while matches!(*p, Phase::Planning | Phase::Asking | Phase::Copying) {
                    p = self.moved.wait(p).unwrap_or_else(|e| e.into_inner());
                }
                stat_add(S_LANE_WAIT_NS, began.elapsed().as_nanos() as u64);
            }
            Phase::Done | Phase::Cancelled => {}
        }
    }

    /// Takes a pre-folded `ListFront` for `list` if its `steps_mark` still matches.
    pub(super) fn take_front(&self, list: &HostList) -> Option<ListFront> {
        let mark = steps_mark(&list.deferred().copies);
        self.take_front_of(list.id(), mark)
    }

    /// [`SubmissionPrep::take_front`] of list `id`, whose steps are of `mark` now.
    fn take_front_of(&self, id: usize, mark: (usize, usize)) -> Option<ListFront> {
        let mut res = self.result.lock().unwrap_or_else(|e| e.into_inner());
        let pos = res.fronts.iter().position(|f| f.list_id == id)?;
        if res.fronts[pos].mark != mark {
            stat_add(S_PLAN_STALE, 1);
            res.fronts.swap_remove(pos);
            return None;
        }
        stat_add(S_FRONTS_REUSED, 1);
        Some(res.fronts.swap_remove(pos).front)
    }

    /// Locks the completed result for inspection on the lane (after [`finish_for_turn`]).
    pub(super) fn result(&self) -> std::sync::MutexGuard<'_, PrepResult> {
        self.result.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// ---------------------------------------------------------------------------
// Dedicated FIFO worker pool (`victory-prep-*`).

struct QueuedPrep(Arc<SubmissionPrep>);

impl PartialEq for QueuedPrep {
    fn eq(&self, other: &Self) -> bool {
        self.0.seq == other.0.seq
    }
}
impl Eq for QueuedPrep {}
impl PartialOrd for QueuedPrep {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for QueuedPrep {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.seq.cmp(&other.0.seq)
    }
}

struct Pool {
    /// Min-heap by `SubmissionPrep::seq` so the oldest ready submission is
    /// always prepared first.
    queue: Mutex<BinaryHeap<Reverse<QueuedPrep>>>,
    more: Condvar,
}

static POOL: OnceLock<Pool> = OnceLock::new();

fn threads_count() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("VICTORY_SUBMIT_PREP_THREADS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(4usize)
            .clamp(1, 8)
    })
}

fn pool() -> &'static Pool {
    POOL.get_or_init(|| {
        let count = threads_count();
        for i in 0..count {
            let _ = std::thread::Builder::new().name(format!("victory-prep-{i}")).spawn(worker_loop);
        }
        tracing::info!(
            threads = count,
            mode = ?mode(),
            check = check_on(),
            "submission-time preparation pool started (VICTORY_SUBMIT_PREP)"
        );
        Pool {
            queue: Mutex::new(BinaryHeap::new()),
            more: Condvar::new(),
        }
    })
}

fn enqueue(prep: Arc<SubmissionPrep>) {
    stat_add(S_QUEUED, 1);
    let pool = pool();
    pool.queue.lock().unwrap_or_else(|e| e.into_inner()).push(Reverse(QueuedPrep(prep)));
    pool.more.notify_one();
}

fn worker_loop() {
    crate::cores::keep_helper_on_fast_cores("victory-prep");
    crate::queue::no_drain_here();
    let pool = pool();
    loop {
        let prep = {
            let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(Reverse(QueuedPrep(prep))) = q.pop() {
                    break prep;
                }
                q = pool.more.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_prep(&prep))).is_err() {
            // Ensure no lane thread ever hangs waiting on this prep.
            let mut p = prep.phase.lock().unwrap_or_else(|e| e.into_inner());
            *p = Phase::Done;
            prep.moved.notify_all();
            tracing::warn!(seq = prep.seq, "a submission-prep worker panicked");
        }
    }
}

/// The fills of part 0 that may be copied early (with where each goes): those
/// ahead of its first step that writes title memory.
#[derive(Default)]
struct Fills {
    found: Vec<(EarlyFill, usize)>,
    over: bool,
}

/// What is folded ahead of list `list_id`, whose steps are `steps`; its fills
/// that may be copied early go into `fills`.
fn plan_steps(
    list_id: usize,
    part_index: usize,
    steps: &[Step],
    textures_wide: bool,
    fills: Option<&mut Fills>,
) -> FoldedList {
    let mark = steps_mark(steps);
    if let Some(fills) = fills.filter(|_| part_index == 0) {
        for (step, what) in steps.iter().enumerate() {
            match what {
                Step::Copy(..) | Step::Placed(..) | Step::Run(..) => fills.over = true,
                &Step::Fill(dst, src, len, _) if !fills.over => {
                    fills.found.push((EarlyFill { list_id, mark, step, src, len }, dst));
                }
                _ => {}
            }
        }
    }
    FoldedList { list_id, part_index, front: list_front(steps, textures_wide), mark }
}

/// Runs the `Planning`, `Asking`, and `Copying` stages for one submission.
fn run_prep(prep: &SubmissionPrep) {
    let started = Instant::now();
    // Claim `Queued -> Planning`.
    {
        let mut p = prep.phase.lock().unwrap_or_else(|e| e.into_inner());
        if *p != Phase::Queued || prep.stop.load(Ordering::Acquire) {
            if *p == Phase::Queued {
                *p = Phase::Cancelled;
                prep.moved.notify_all();
            }
            drop(p);
            *prep.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return;
        }
        *p = Phase::Planning;
    }

    let _span = crate::timeline::span("R2 prep: planning");
    let source = prep.source.lock().unwrap_or_else(|e| e.into_inner()).take();
    let textures_wide = wide_textures();
    let do_copy = early_copy() && !prep.behind_wait;

    let mut fronts: Vec<FoldedList> = Vec::new();
    let mut fills = do_copy.then(Fills::default);

    let mut plan_list = |list: &HostList, part_index: usize| {
        list.take_coming_early();
        let deferred = list.deferred();
        fronts.push(plan_steps(list.id(), part_index, &deferred.copies, textures_wide, fills.as_mut()));
    };

    match source {
        Some(PrepSource::Recordings(recordings)) => {
            let lists: Vec<crate::object::This> = recordings.iter().map(|r| r.back()).collect();
            crate::list::for_each_host_part(&lists, |host, part_index| plan_list(host, part_index));
        }
        Some(PrepSource::Detached(ptrs)) => {
            for ptr in ptrs {
                // SAFETY: `Host::submit` and `HostList::drop` wait for `Phase::Done`
                // before recycling or dropping the `HostList`.
                let host = unsafe { &*(ptr as *const HostList) };
                plan_list(host, 0);
            }
        }
        None => {}
    }

    // Extract part-0 ask ranges and copy spans from `fronts` before handing
    // `fronts` to `result` (which allows `unfold` to proceed).
    let part0_fronts: Vec<&ListFront> = fronts.iter().filter(|f| f.part_index == 0).map(|f| &f.front).collect();
    let ask_ranges: Vec<(usize, usize)> = if !prep.behind_wait && crate::watch::once() && !part0_fronts.is_empty() {
        // Gather per-copy spans across part 0's `whole` entries.
        let mut by_copy: super::ByCopy<(usize, usize)> = super::ByCopy::default();
        for front in &part0_fronts {
            for (shadow, from, to) in &front.whole {
                if shadow.asked_ahead() {
                    let key = Arc::as_ptr(shadow) as usize;
                    by_copy
                        .entry(key)
                        .and_modify(|s| {
                            s.0 = s.0.min(*from);
                            s.1 = s.1.max(*to);
                        })
                        .or_insert((*from, *to));
                }
            }
        }
        by_copy.into_values().collect()
    } else {
        Vec::new()
    };

    // Prepare the copy plan (shadow spans) for part 0 while we still have
    // `&fronts`, before storing `fronts` into `result`.
    let copy_spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = if do_copy && !part0_fronts.is_empty() {
        // Build `ListFront` slice references via a quick join over part 0.
        let part0_owned: Vec<ListFront> = fronts
            .iter()
            .filter(|f| f.part_index == 0)
            .map(|f| ListFront {
                copies: f.front.copies.clone(),
                whole: f.front.whole.clone(),
                textures: Vec::new(),
                #[cfg(feature = "diagnostics")]
                exact: Vec::new(),
            })
            .collect();
        let mut spans = join_fronts(&part0_owned, &[]);
        super::longest_first(&mut spans);
        spans
    } else {
        Vec::new()
    };

    {
        let mut res = prep.result.lock().unwrap_or_else(|e| e.into_inner());
        res.fronts = fronts;
    }

    // Done touching `r.back()`: transition `Planning -> Asking` (or `Done`)
    // and wake `unfold` immediately if it was waiting.
    if prep.behind_wait || prep.stop.load(Ordering::Acquire) || !crate::watch::once() {
        if prep.behind_wait {
            stat_add(S_BEHIND_WAIT, 1);
        }
        let mut p = prep.phase.lock().unwrap_or_else(|e| e.into_inner());
        *p = Phase::Done;
        prep.moved.notify_all();
        stat_add(S_DONE, 1);
        stat_add(S_WORKER_US, started.elapsed().as_micros() as u64);
        return;
    }

    {
        let mut p = prep.phase.lock().unwrap_or_else(|e| e.into_inner());
        *p = Phase::Asking;
        prep.moved.notify_all();
    }

    // Stage 2: Early write-watch asking.
    let wait_floor = queue_floor(prep.queue);
    let early_ask = {
        let _asking = crate::timeline::span("R2 prep: early ask");
        crate::watch::ask_early_ranges(&ask_ranges, &prep.stop)
    };
    let covered_for_copy = if do_copy && !prep.stop.load(Ordering::Acquire) {
        Some(early_ask.covered.clone())
    } else {
        None
    };
    {
        let mut res = prep.result.lock().unwrap_or_else(|e| e.into_inner());
        res.wait_floor = wait_floor;
        res.early_ask = Some(early_ask);
    }

    // Stage 3: Early copies (only in `Mode::Full`, only if not stopped).
    if let Some(covered) = covered_for_copy {
        {
            let mut p = prep.phase.lock().unwrap_or_else(|e| e.into_inner());
            *p = Phase::Copying;
        }
        let _copying = crate::timeline::span("R2 prep: early copy");
        let copy_write_gen = crate::watch::our_write_gen();
        let air = super::flying_written_snapshot();
        let mut shadows_copied = 0u64;
        let mut shadows_held = 0u64;
        let mut early_fills = Vec::new();

        crate::watch::with_local_ahead(&covered, || {
            // 3a. Buffer shadows that no active flight holds.
            for (shadow, from, to) in copy_spans {
                if prep.stop.load(Ordering::Relaxed) {
                    break;
                }
                if super::touches(&air, from, to) {
                    shadows_held += 1;
                    continue;
                }
                let Some(_early_lock) = shadow.try_early_lock() else {
                    shadows_held += 1;
                    continue;
                };
                if !shadow.nothing_new(from, to - from) {
                    let copied = shadow.update(from, to - from);
                    if copied > 0 {
                        shadows_copied += 1;
                    }
                }
            }

            // 3b. Safe upload-memory fills (`Step::Fill` into this list's own scratch).
            for (fill, dst) in fills.unwrap_or_default().found {
                if prep.stop.load(Ordering::Relaxed) {
                    break;
                }
                if fill.len == 0 || super::touches(&air, fill.src, fill.src + fill.len) {
                    continue;
                }
                super::copy_mapped(dst as *mut u8, fill.src as *const u8, fill.len, false);
                early_fills.push(fill);
            }
        });

        stat_add(S_SHADOWS_COPIED, shadows_copied);
        stat_add(S_SHADOWS_HELD, shadows_held);
        let mut res = prep.result.lock().unwrap_or_else(|e| e.into_inner());
        res.copy_write_gen = copy_write_gen;
        res.early_fills = early_fills;
    }

    let mut p = prep.phase.lock().unwrap_or_else(|e| e.into_inner());
    *p = Phase::Done;
    prep.moved.notify_all();
    drop(p);
    stat_add(S_DONE, 1);
    stat_add(S_WORKER_US, started.elapsed().as_micros() as u64);
}

// ---------------------------------------------------------------------------
// Lane-side consumption helper: validate early asks across one or more joined
// submissions, install valid covered ranges, and ask only missing ranges.

/// Per-submission validated state on the lane for `Host::submit`.
pub(crate) struct TurnPrep {
    /// Early upload fills `(list_id, step_index)` validated for this turn.
    pub(crate) valid_fills: std::collections::HashSet<(usize, usize)>,
}

/// A list at its turn, as [`Turn::of`] looks at it.
struct TurnList<'a> {
    prep: Option<(Arc<SubmissionPrep>, usize)>,
    id: usize,
    /// Of its steps, as they are now.
    mark: (usize, usize),
    /// Whether a step of it writes title memory.
    writes_title: bool,
    /// Its fold, of its steps as they are now.
    front: &'a ListFront,
}

/// What of the preparation of a turn's lists still holds.
#[derive(Default)]
struct Turn {
    /// Page ranges asked early, and what asked them still stands.
    covered: Vec<(usize, usize)>,
    /// Byte ranges to ask at the turn.
    missing: Vec<(usize, usize)>,
    fills: std::collections::HashSet<(usize, usize)>,
    /// Whether any of the lists was asked about early.
    any: bool,
}

impl Turn {
    /// `whole`: what the lists refresh of each copy, joined ([`super::join_whole`]):
    /// what is brought up to date in front of the steps, and asked about.
    /// `air`: what flights in the air may write; `reuse_fills`: whether fills
    /// copied early are used.
    fn of(
        lists: &[TurnList],
        whole: &[(&Arc<crate::shadow::Shadow>, usize, usize)],
        air: &[(usize, usize)],
        reuse_fills: bool,
    ) -> Turn {
        const PAGE: usize = crate::watch::PAGE;
        let mut turn = Turn::default();
        // The preparations of the lists, each once, and whether what each
        // asked still stands (its queue went past no wait met in memory).
        let mut preps: Vec<&Arc<SubmissionPrep>> = Vec::new();
        for (prep, _) in lists.iter().filter_map(|l| l.prep.as_ref()) {
            if !preps.iter().any(|p| Arc::ptr_eq(p, prep)) {
                preps.push(prep);
            }
        }
        let made: Vec<(std::sync::MutexGuard<'_, PrepResult>, bool)> = preps
            .iter()
            .map(|prep| {
                let res = prep.result();
                let stands = res.wait_floor == queue_floor(prep.queue);
                if res.early_ask.is_some() && !stands {
                    stat_add(S_FLOOR_STALE, 1);
                }
                (res, stands)
            })
            .collect();
        // Asked early, of the preparation at that place.
        let asked = |at: usize| made[at].0.early_ask.as_ref().filter(|_| made[at].1);
        // (Pages asked by `early`, and nothing of ours written there since.)
        let holds = |early: &crate::watch::EarlyAsk, from: usize, to: usize| {
            let (first, last) = (from / PAGE, to.div_ceil(PAGE));
            if !early.holds(first, last) {
                return false;
            }
            let clean = crate::watch::our_direct_writes_clean(first, last, early.our_write_gen);
            if !clean {
                stat_add(S_ASK_DIRTY_BUCKET, 1);
            }
            clean
        };
        // Per copy: whether every list that refreshes it was asked about, what
        // it refreshes of it, after it was submitted. (An asking for an earlier
        // submission does not do: the title wrote what the later one reads.)
        let mut copies: super::ByCopy<bool> = Default::default();
        let mut fills_of = vec![false; preps.len()];
        // Whether an earlier list of the turn has a step that writes title memory.
        let mut saw_title_write = false;
        for list in lists {
            let at = list.prep.as_ref().and_then(|(prep, _)| preps.iter().position(|p| Arc::ptr_eq(p, prep)));
            // (What stands behind a wait in its lists is not asked early.)
            let front_part = list.prep.as_ref().is_some_and(|(_, part)| *part == 0);
            let early = at.filter(|_| front_part).and_then(asked);
            turn.any |= early.is_some();
            for (shadow, from, to) in list.front.whole.iter().filter(|w| w.0.asked_ahead()) {
                let good = early.is_some_and(|early| crate::watch::skipped_by_kernel(*from, *to) || holds(early, *from, *to));
                *copies.entry(Arc::as_ptr(shadow) as usize).or_insert(true) &= good;
            }
            if let (Some(at), Some(_), true, false) = (at, early, reuse_fills, saw_title_write)
                && !std::mem::replace(&mut fills_of[at], true)
            {
                let res = &made[at].0;
                for fill in &res.early_fills {
                    // (By the list's steps as they were: one that was given
                    // refreshes since has other fills at those places.)
                    let same = lists.iter().any(|l| l.id == fill.list_id && l.mark == fill.mark);
                    if same
                        && !super::touches(air, fill.src, fill.src + fill.len)
                        && crate::watch::our_any_writes_clean(fill.src, fill.src + fill.len, res.copy_write_gen)
                    {
                        turn.fills.insert((fill.list_id, fill.step));
                    }
                }
            }
            // Lists behind one that writes title memory do not take fills made
            // before that write.
            saw_title_write |= list.writes_title;
        }
        for &(shadow, from, to) in whole.iter().filter(|w| w.0.asked_ahead()) {
            if crate::watch::skipped_by_kernel(from, to) {
                continue;
            }
            // (The span is asked about at once, as `ask_once` would: one
            // asking has to hold all of it.)
            let good = copies.get(&(Arc::as_ptr(shadow) as usize)).is_some_and(|good| *good)
                && (0..preps.len()).filter_map(asked).any(|early| holds(early, from, to));
            match good {
                true => turn.covered.push((from / PAGE, to.div_ceil(PAGE))),
                false => turn.missing.push((from, to)),
            }
        }

        // Any range present in `missing` (a later joined part needed it without
        // its own valid EarlyAsk, or a bucket was dirtied) MUST NOT remain in
        // `covered` - otherwise `j.ahead` could claim it was covered before
        // `missing` is asked.
        turn.covered = subtract_missing(std::mem::take(&mut turn.covered), &turn.missing);
        turn
    }
}

impl TurnPrep {
    /// Validates `early_ask` and `early_fills` across all `runs` (each list
    /// carrying its `(Arc<SubmissionPrep>, part_index)`), installs the
    /// validated early ask ranges on the lane, and asks the kernel only for
    /// ranges that were missing or invalidated. `folded`: the lists' folds, of
    /// their steps as they are at the turn.
    ///
    /// Returns `None` if R2 ask reuse is off (in which case the caller runs
    /// `watch::ask_once(&ranges)` as before; check mode still runs its
    /// verification pass first!).
    pub(super) fn apply_for_turn(
        runs: &[&HostList],
        folded: &[ListFront],
        whole: &[(&Arc<crate::shadow::Shadow>, usize, usize)],
        air: &[(usize, usize)],
    ) -> Option<TurnPrep> {
        let cur_mode = mode();
        if cur_mode == Mode::Off {
            return None;
        }
        let check = check_on();
        let reuse_ask = use_ask();
        let reuse_copy = early_copy();


        let lists: Vec<TurnList> = runs
            .iter()
            .zip(folded)
            .map(|(list, front)| {
                let deferred = list.deferred();
                TurnList {
                    prep: list.prep(),
                    id: list.id(),
                    mark: steps_mark(&deferred.copies),
                    writes_title: deferred.copies.iter().any(|s| matches!(s, Step::Copy(..) | Step::Placed(..) | Step::Run(..))),
                    front,
                }
            })
            .collect();
        let Turn { covered: valid_covered, missing: missing_ranges, fills: valid_fills, any } = Turn::of(&lists, whole, air, reuse_copy);
        if !any {
            return None;
        }

        if !reuse_ask {
            // `Mode::Check`: verify `valid_covered` against the kernel at the
            // turn and still perform the full `all_ranges` ask on the lane.
            let all_ranges: Vec<(usize, usize)> = whole.iter().filter(|w| w.0.asked_ahead()).map(|w| (w.1, w.2)).collect();
            let stats = crate::watch::install_early_and_ask(&valid_covered, &all_ranges, true);
            stat_add(S_ASK_REUSED, stats.reused_ranges);
            stat_add(S_ASK_MISSING, stats.missing_ranges);
            stat_add(S_CHECK_DIFFS, stats.check_diffs);
            stat_add(S_CHECK_PAGES, stats.check_pages);
            return Some(TurnPrep { valid_fills });
        }

        let stats = crate::watch::install_early_and_ask(&valid_covered, &missing_ranges, check);
        stat_add(S_ASK_REUSED, stats.reused_ranges);
        stat_add(S_ASK_MISSING, stats.missing_ranges);
        stat_add(S_CHECK_DIFFS, stats.check_diffs);
        stat_add(S_CHECK_PAGES, stats.check_pages);
        Some(TurnPrep { valid_fills })
    }
}

/// Removes any page range in `valid_covered` that overlaps any byte range in
/// `missing_ranges`, returning sorted, merged page ranges.
/// (Both joined first: a list that was given the heap pass's refreshes has
/// some 4,300 missing ranges, and each covered one is compared only with those
/// near it.)
fn subtract_missing(valid_covered: Vec<(usize, usize)>, missing_ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let merged = crate::watch::merge_page_ranges(valid_covered);
    if missing_ranges.is_empty() {
        return merged;
    }
    let miss = missing_ranges
        .iter()
        .filter(|r| r.0 < r.1)
        .map(|&(s, e)| (s / crate::watch::PAGE, e.div_ceil(crate::watch::PAGE)))
        .collect();
    let miss = crate::watch::merge_page_ranges(miss);
    let mut out = Vec::with_capacity(merged.len());
    for (mut from, to) in merged {
        let near = miss.partition_point(|m| m.1 <= from);
        for &(mf, ml) in &miss[near..] {
            if mf >= to {
                break;
            }
            if mf > from {
                out.push((from, mf));
            }
            from = from.max(ml);
            if from >= to {
                break;
            }
        }
        if from < to {
            out.push((from, to));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Frame-rate log line (M4 + R2).

pub(crate) fn line(frames: f64) {
    let f = frames.max(1.0);
    let m4_count = M4_STATS[0].swap(0, Ordering::Relaxed);
    let m4_sum = M4_STATS[1].swap(0, Ordering::Relaxed);
    let m4_ge2 = M4_STATS[2].swap(0, Ordering::Relaxed);
    let m4_max = M4_STATS[3].swap(0, Ordering::Relaxed);
    let mut samples = std::mem::take(&mut *M4_SAMPLES.lock().unwrap_or_else(|e| e.into_inner()));
    if m4_count > 0 {
        samples.sort_unstable();
        let mean_ms = m4_sum as f64 / m4_count as f64 / 1000.0;
        let median_ms = samples.get(samples.len() / 2).copied().unwrap_or(0) as f64 / 1000.0;
        let p90_ms = samples.get(samples.len() * 9 / 10).copied().unwrap_or(0) as f64 / 1000.0;
        let max_ms = m4_max as f64 / 1000.0;
        let pct_ge2 = 100.0 * m4_ge2 as f64 / m4_count as f64;
        tracing::info!(
            "M4 submit+translated -> turn gap: {:.1} submissions/frame, mean {mean_ms:.2} ms, median {median_ms:.2}, p90 {p90_ms:.2}, max {max_ms:.2} ({pct_ge2:.0}% >= 2 ms)",
            m4_count as f64 / f
        );
    }

    let s: [u64; 17] = std::array::from_fn(|i| R2_STATS[i].swap(0, Ordering::Relaxed));
    if !wanted() && s[S_QUEUED] == 0 {
        return;
    }
    tracing::info!(
        "R2 submission prep (VICTORY_SUBMIT_PREP={:?}, check={}) per frame: queued {:.1}, done {:.1}, cancelled {:.1}, behind wait {:.1}, \
         floor stale {:.1}; fronts reused {:.1} (stale {:.1}); ask ranges reused {:.1}, missing {:.1}, dirty bucket {:.1}; \
         check diffs {:.2} ({:.1} pages); early copies: shadows {:.1} (held {:.1}), fills skipped {:.1}; \
         lane waited {:.2} ms, workers {:.2} ms",
        mode(),
        check_on(),
        s[S_QUEUED] as f64 / f,
        s[S_DONE] as f64 / f,
        s[S_CANCELLED] as f64 / f,
        s[S_BEHIND_WAIT] as f64 / f,
        s[S_FLOOR_STALE] as f64 / f,
        s[S_FRONTS_REUSED] as f64 / f,
        s[S_PLAN_STALE] as f64 / f,
        s[S_ASK_REUSED] as f64 / f,
        s[S_ASK_MISSING] as f64 / f,
        s[S_ASK_DIRTY_BUCKET] as f64 / f,
        s[S_CHECK_DIFFS] as f64 / f,
        s[S_CHECK_PAGES] as f64 / f,
        s[S_SHADOWS_COPIED] as f64 / f,
        s[S_SHADOWS_HELD] as f64 / f,

        s[S_FILLS_SKIPPED] as f64 / f,
        s[S_LANE_WAIT_NS] as f64 / 1e6 / f,
        s[S_WORKER_US] as f64 / 1e3 / f,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_missing_removes_overlapping_page_ranges() {
        let p = crate::watch::PAGE;
        // Covered pages [0..10) and [20..30); missing bytes inside pages [3..5) and [25..35).
        let got = subtract_missing(vec![(0, 10), (20, 30)], &[(3 * p + 12, 4 * p + 64), (25 * p, 35 * p)]);
        assert_eq!(got, vec![(0, 3), (5, 10), (20, 25)]);
    }

    #[test]
    fn subtract_missing_merges_and_handles_empty() {
        assert_eq!(subtract_missing(vec![(5, 10), (1, 6), (20, 20)], &[]), vec![(1, 10)]);
    }

    /// Write-watched title memory of a test's own, let go at its end.
    struct Memory(usize);

    impl Memory {
        fn new(len: usize) -> Memory {
            use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
            const MEM_WRITE_WATCH: u32 = 0x20_0000;
            // SAFETY: an allocation of the test's own.
            let at = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) };
            assert!(!at.is_null());
            Memory(at as usize)
        }
    }

    impl Drop for Memory {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            // SAFETY: the allocation made above.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    /// A preparation that is done, with what `made` left.
    fn done(queue: usize, made: PrepResult) -> Arc<SubmissionPrep> {
        let prep = SubmissionPrep::for_recordings(1, queue, None, false);
        *prep.phase.lock().unwrap() = Phase::Done;
        *prep.result.lock().unwrap() = made;
        prep
    }

    /// A list is folded, asked about and one of its fills copied early. At its
    /// turn it is given the heap pass's refreshes (`HostList::take_given`):
    /// the fold used must have them, they must be asked about, and no fill is
    /// left out for one that stood at another place of the list.
    #[test]
    fn a_list_given_refreshes_at_its_turn_is_folded_again_and_they_are_asked_about() {
        let _one = crate::watch::one_test_at_a_time();
        const PAGE: usize = crate::watch::PAGE;
        let title = Memory::new(64 * PAGE);
        let (own, scene) = (title.0, title.0 + 32 * PAGE);
        let mut side = vec![0u8; 8 * PAGE];
        let shadow = |at: usize, data: *mut u8| crate::shadow::Shadow::unbacked(at as u64, data, 4 * PAGE as u64, false);
        let drawn = shadow(own, side.as_mut_ptr());
        // SAFETY: inside `side`.
        let picked = shadow(scene, unsafe { side.as_mut_ptr().add(4 * PAGE) });
        let (list, queue) = (0x1234, 0xdead_0010usize);
        let mut steps = vec![
            Step::Fill(0x100, own + 60 * PAGE, 16, None),
            Step::Refresh(drawn.clone(), own, PAGE),
            Step::Fill(0x200, own + 61 * PAGE, 16, None),
        ];
        let mut fills = Fills::default();
        let folded = plan_steps(list, 0, &steps, false, Some(&mut fills));
        let early_fills: Vec<EarlyFill> = fills.found.iter().map(|f| f.0).collect();
        assert_eq!(early_fills.iter().map(|f| f.step).collect::<Vec<_>>(), [0, 2]);
        let early_ask = crate::watch::ask_early_ranges(&[(own, own + PAGE)], &AtomicBool::new(false));
        let prep = done(
            queue,
            PrepResult {
                fronts: vec![folded],
                early_ask: Some(early_ask),
                wait_floor: queue_floor(queue),
                copy_write_gen: crate::watch::our_write_gen(),
                early_fills,
            },
        );
        fn turn<'a>(prep: &Arc<SubmissionPrep>, list: usize, steps: &[Step], front: &'a ListFront) -> TurnList<'a> {
            TurnList { prep: Some((prep.clone(), 0)), id: list, mark: steps_mark(steps), writes_title: false, front }
        }

        // The pass's refreshes, in front of all the others.
        super::super::put_among(&mut steps, 0, &[(picked.clone(), scene as u64, (scene + PAGE) as u64)]);
        let front = prep.take_front_of(list, steps_mark(&steps)).unwrap_or_else(|| list_front(&steps, false));
        assert!(
            front.whole.iter().any(|w| Arc::ptr_eq(&w.0, &picked) && (w.1, w.2) == (scene, scene + PAGE)),
            "the fold used does not have what the list was given"
        );
        let spans = join_fronts(std::slice::from_ref(&front), &[]);
        assert!(spans.iter().any(|s| Arc::ptr_eq(&s.0, &picked)), "nor the refreshes in front of the steps");
        let at_turn = Turn::of(&[turn(&prep, list, &steps, &front)], &super::super::join_whole(std::slice::from_ref(&front)), &[], true);
        assert!(at_turn.missing.contains(&(scene, scene + PAGE)), "what it was given is not asked about: {:?}", at_turn.missing);
        assert!(!at_turn.covered.iter().any(|r| r.0 * PAGE < scene + PAGE && scene < r.1 * PAGE));
        assert!(at_turn.any, "what was asked early is still good");
        // (Place 2 is the refresh now, and the fill that stood there is 3.)
        assert!(at_turn.fills.is_empty(), "fills of the list as it was: {:?}", at_turn.fills);
    }

    /// The same with nothing given: all of it is used. (Another thread of the
    /// process may note a write of ours in the same buckets: some tries.)
    #[test]
    fn a_list_given_nothing_is_taken_as_prepared() {
        let _one = crate::watch::one_test_at_a_time();
        const PAGE: usize = crate::watch::PAGE;
        let title = Memory::new(64 * PAGE);
        let mut side = vec![0u8; 4 * PAGE];
        let drawn = crate::shadow::Shadow::unbacked(title.0 as u64, side.as_mut_ptr(), 4 * PAGE as u64, false);
        let (list, queue) = (0x5678, 0xdead_0011usize);
        let mut steps =
            vec![Step::Refresh(drawn.clone(), title.0, PAGE), Step::Fill(0x100, title.0 + 60 * PAGE, 16, None)];
        let good = (0..50).any(|_| {
            let mut fills = Fills::default();
            let folded = plan_steps(list, 0, &steps, false, Some(&mut fills));
            let early_ask = crate::watch::ask_early_ranges(&[(title.0, title.0 + PAGE)], &AtomicBool::new(false));
            let prep = done(
                queue,
                PrepResult {
                    fronts: vec![folded],
                    early_ask: Some(early_ask),
                    wait_floor: queue_floor(queue),
                    copy_write_gen: crate::watch::our_write_gen(),
                    early_fills: fills.found.iter().map(|f| f.0).collect(),
                },
            );
            super::super::put_among(&mut steps, 0, &[]);
            let front = prep.take_front_of(list, steps_mark(&steps)).expect("the fold made ahead");
            let lists = |air: &[(usize, usize)]| {
                let list = TurnList {
                    prep: Some((prep.clone(), 0)),
                    id: list,
                    mark: steps_mark(&steps),
                    writes_title: false,
                    front: &front,
                };
                Turn::of(&[list], &super::super::join_whole(std::slice::from_ref(&front)), air, true)
            };
            let turn = lists(&[]);
            let all = turn.missing.is_empty()
                && turn.covered == [(title.0 / PAGE, title.0 / PAGE + 1)]
                && turn.fills.contains(&(list, 1));
            // A flight in the air may write what the fill read.
            let under = lists(&[(title.0 + 60 * PAGE, title.0 + 61 * PAGE)]);
            assert!(under.fills.is_empty());
            // The queue went past a wait met in memory: nothing holds.
            raise_queue_floor(queue);
            let past = lists(&[]);
            assert!(!past.any && past.covered.is_empty() && past.fills.is_empty());
            assert_eq!(past.missing, [(title.0, title.0 + PAGE)]);
            all
        });
        assert!(good, "nothing of what was prepared was ever used");
    }

    /// What the heap pass found for a list that picks views of the heap is
    /// left for its turn; of any other list it is taken when it is prepared.
    #[test]
    fn the_pass_of_a_list_that_picks_is_left_for_its_turn() {
        assert!(super::super::given_at_the_turn(Some((0x7000, 3))));
        assert!(!super::super::given_at_the_turn(None));
    }

    /// A list that writes title memory ahead of another one of its turn: the
    /// fills copied early for that one read what stood there before, whether
    /// the first was prepared or is a list of ours.
    #[test]
    fn no_early_fill_is_used_behind_a_list_that_writes_title_memory() {
        let _one = crate::watch::one_test_at_a_time();
        const PAGE: usize = crate::watch::PAGE;
        let title = Memory::new(8 * PAGE);
        let queue = 0xdead_0012usize;
        let fill = EarlyFill { list_id: 2, mark: (1, 2), step: 0, src: title.0, len: 16 };
        let prep = done(
            queue,
            PrepResult {
                early_ask: Some(crate::watch::ask_early_ranges(&[], &AtomicBool::new(false))),
                wait_floor: queue_floor(queue),
                copy_write_gen: crate::watch::our_write_gen(),
                early_fills: vec![fill],
                ..Default::default()
            },
        );
        let front = ListFront::default();
        let ours = TurnList { prep: None, id: 1, mark: (0, 0), writes_title: true, front: &front };
        let its = TurnList { prep: Some((prep, 0)), id: 2, mark: (1, 2), writes_title: false, front: &front };
        assert!(Turn::of(&[ours, its], &[], &[], true).fills.is_empty());
    }

    /// A copy is filled ahead of a turn or held for a submission, never both:
    /// a submission waits for the filling, and while one holds it, or shaders
    /// may be writing it, nothing is filled.
    #[test]
    fn a_copy_is_filled_early_only_while_no_submission_holds_it() {
        let mut room = vec![0u8; 4096];
        let copy = crate::shadow::Shadow::unbacked(0x10_0000, room.as_mut_ptr(), 4096, true);
        let filling = copy.try_early_lock().expect("nobody holds it");
        assert!(copy.try_early_lock().is_none());
        assert!(copy.try_acquire_flight_now().is_none());
        let held = Arc::new(AtomicBool::new(false));
        let waits = std::thread::spawn({
            let (copy, held) = (copy.clone(), held.clone());
            move || {
                let guard = copy.acquire_flight();
                held.store(true, Ordering::SeqCst);
                guard
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!held.load(Ordering::SeqCst), "held while it is filled");
        drop(filling);
        let first = waits.join().unwrap();
        let second = copy.try_acquire_flight_now().expect("held by several submissions");
        assert!(copy.try_early_lock().is_none());
        drop(first);
        assert!(copy.try_early_lock().is_none(), "one of two let go");
        copy.writing(0x10_0000, 16);
        drop(second);
        assert!(copy.try_early_lock().is_none(), "shaders may be writing it");
    }

    #[test]
    fn queue_floor_is_monotonic_and_per_queue() {
        let q1 = 0xdead_0001usize;
        let q2 = 0xdead_0002usize;
        let f1_a = raise_queue_floor(q1);
        let f2_a = raise_queue_floor(q2);
        assert!(f2_a > f1_a);
        assert_eq!(queue_floor(q1), f1_a);
        assert_eq!(queue_floor(q2), f2_a);
        let f1_b = raise_queue_floor(q1);
        assert!(f1_b > f2_a);
        assert_eq!(queue_floor(q1), f1_b);
        assert_eq!(queue_floor(q2), f2_a);
    }

    #[test]
    fn fifo_heap_orders_submissions_by_lowest_seq_first() {
        let mut heap: BinaryHeap<Reverse<QueuedPrep>> = BinaryHeap::new();
        for seq in [42, 7, 19, 3, 100] {
            heap.push(Reverse(QueuedPrep(SubmissionPrep::for_recordings(seq, 1, None, false))));
        }
        let popped: Vec<u64> = std::iter::from_fn(|| heap.pop().map(|r| r.0.0.seq)).collect();
        assert_eq!(popped, vec![3, 7, 19, 42, 100]);
    }

    #[test]
    fn prep_cancel_and_turn_note_are_idempotent_and_non_blocking() {
        let prep = SubmissionPrep::for_recordings(1, 0x100, None, false);
        // Cancelling before translation finishes does not block and sets Cancelled.
        prep.before_unfold();
        assert_eq!(*prep.phase.lock().unwrap(), Phase::Cancelled);
        // Marking ready after cancel stays Cancelled.
        prep.mark_ready();
        assert_eq!(*prep.phase.lock().unwrap(), Phase::Cancelled);
        // `finish_for_turn` and `note_turn` are idempotent.
        prep.finish_for_turn();
        let before = M4_STATS[0].load(Ordering::Relaxed);
        prep.note_turn();
        prep.note_turn();
        assert_eq!(M4_STATS[0].load(Ordering::Relaxed), before + 1);
    }
}
