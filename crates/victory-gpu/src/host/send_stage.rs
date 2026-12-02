//! The send stage (`VICTORY_SEND_STAGE=1`; off by default; does nothing
//! without [`super::late`]): the end of a submission sent ahead goes to a
//! thread of its own ("victory-send"), strictly in the order the
//! submissions were prepared.
//!
//! The thread that prepares submissions ("victory-submit") was the frame's
//! limit: 30-38 ms of work a frame in busy scenes while the title waited
//! 13-26 ms at each present and the card stood idle 22-35 ms. The last part
//! of each submission, the wait for the heaps' records (`SyncedHeaps`), the
//! slots that waited for a texture's host copy, `ExecuteCommandLists` per
//! part and the fence's signal, and the landed lists' reset, does not need
//! the submission lock: here it runs beside the preparing of the next
//! submission.
//!
//! What stays with the preparing thread, in order, and why that is enough:
//!
//! - The submission's fence value is given there (`*submitted += 1`) and its
//!   flight joins the line (`LINE`) there, before the next submission is
//!   looked at: that one's `late_blocked`, card-step and stale checks see
//!   what this one declared. The relay and the settling thread wait for a
//!   value with `SetEventOnCompletion`, which is fine for a value not
//!   signalled yet, and every value given out is handed here and signalled
//!   (a job is never dropped; a failed signal ends the run).
//! - Everything else that goes to the drawing queue first waits until what
//!   was handed here is on it ([`drain`]): a settle (and so every
//!   submission waited for, a present waited for, the sweep, a resize), the
//!   sends to copies in the card's memory (`Host::card_before`, so
//!   `QUEUE_ORDER` keeps its meaning: what it numbers goes to the queue
//!   under it, behind every earlier submission), a present sent ahead
//!   (`Host::execute_own` returns only once its copy is on the queue, so
//!   DXGI's Present follows every earlier `ExecuteCommandLists`).
//! - A step of the next submission that writes a heap's title memory first
//!   waits for the round of the heaps' records handed here
//!   ([`before_heap_write`]): that round must not see records written for a
//!   later submission.
//! - The relay's fetch on the drawing queue says which flights it ran behind
//!   by the last value really signalled ([`sent_fence`]), not by the line.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12CommandList;

/// Whether the send stage is on: `VICTORY_SEND_STAGE=1`, submissions are
/// sent ahead ([`super::late`]) and its thread could be started.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var_os("VICTORY_SEND_STAGE").is_some_and(|v| v == "1") {
            return false;
        }
        if !super::late() {
            tracing::info!("VICTORY_SEND_STAGE=1 does nothing: submissions are not sent ahead (VICTORY_LATE_WAIT, VICTORY_RELAY)");
            return false;
        }
        match std::thread::Builder::new().name("victory-send".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    "the end of each submission (the wait for the heaps' records, the lists sent, the landed lists reset) is done by a thread of its own (VICTORY_SEND_STAGE=1)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no thread for the send stage: submissions are sent by the preparing thread (VICTORY_SEND_STAGE=1)");
                false
            }
        }
    })
}

/// What is left of a submission once it is prepared.
pub(super) struct Job {
    /// The round of the heaps' records the lists need; waited for first.
    pub(super) heaps: crate::descriptor::SyncedHeaps,
    /// `crate::port_journal::on()` when it was begun.
    pub(super) heaps_on: bool,
    /// The textures made since the last submission, whose waiting slots are
    /// made before the lists run (`crate::descriptor::take_made_late`).
    pub(super) made: Vec<usize>,
    pub(super) lists: Vec<Option<ID3D12CommandList>>,
    /// Where a part begins in `lists`: each goes in a call of its own.
    pub(super) cuts: Vec<usize>,
    /// The value signalled on the host's fence behind them.
    pub(super) value: u64,
    /// For the timeline.
    #[cfg(feature = "diagnostics")]
    pub(super) stamp: Option<usize>,
}

// SAFETY: D3D12 lists (free-threaded), closed, which nothing records into
// until their submission has run; the rest is plain data.
unsafe impl Send for Job {}

struct Sends {
    jobs: VecDeque<Job>,
    /// Jobs handed so far, and of them done (sent, signalled).
    given: u64,
    done: u64,
}

static SENDS: Mutex<Sends> = Mutex::new(Sends {
    jobs: VecDeque::new(),
    given: 0,
    done: 0,
});
/// Told when a job is handed.
static MORE: Condvar = Condvar::new();
/// Told when a job is done.
static DONE: Condvar = Condvar::new();

/// The last value signalled on the host's fence by this thread (on the
/// queue: everything before it is too).
static SENT_FENCE: AtomicU64 = AtomicU64::new(0);

/// The round of the heaps' records of the last job handed (0: none).
static HANDED_ROUND: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static SENDER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Since the last frame line: jobs; nanoseconds of the thread waiting for
/// the heaps' records, making waiting slots, sending, resetting landed
/// lists; the preparing thread's waits for the jobs before ([`drain`]) and
/// their nanoseconds; its waits for the round handed before a step writes a
/// heap's memory ([`before_heap_write`]) and their nanoseconds.
static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

fn sends() -> std::sync::MutexGuard<'static, Sends> {
    SENDS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hands the end of a submission to the thread; called under the
/// submission lock, so jobs come in the order of their fence values.
pub(super) fn hand(job: Job) {
    if let Some(round) = job.heaps.round() {
        HANDED_ROUND.fetch_max(round, Ordering::AcqRel);
    }
    let mut s = sends();
    s.jobs.push_back(job);
    s.given += 1;
    drop(s);
    MORE.notify_one();
}

/// Waits until every job handed so far is on the queue. Nothing if the
/// stage is off, or on its own thread.
pub(super) fn drain() {
    if !on() || SENDER.get() {
        return;
    }
    let mut s = sends();
    if s.done == s.given {
        return;
    }
    let target = s.given;
    let began = std::time::Instant::now();
    let _waiting = crate::timeline::span("waiting for the send stage");
    while s.done < target {
        s = DONE.wait(s).unwrap_or_else(|e| e.into_inner());
    }
    drop(s);
    STATS[5].fetch_add(1, Ordering::Relaxed);
    STATS[6].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// A step of the submission being prepared is about to write title memory
/// of a heap of descriptors (or may): the round handed with the submission
/// before it reads the title's records, and must not see these.
pub(super) fn before_heap_write() {
    if !on() {
        return;
    }
    let round = HANDED_ROUND.load(Ordering::Acquire);
    let began = std::time::Instant::now();
    if crate::descriptor::wait_round(round) {
        STATS[7].fetch_add(1, Ordering::Relaxed);
        STATS[8].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// The last value of the host's fence known to be on the drawing queue.
pub(super) fn sent_fence() -> u64 {
    SENT_FENCE.load(Ordering::Acquire)
}

fn worker() {
    crate::cores::keep_on_fast_cores("victory-send");
    SENDER.set(true);
    let Some(host) = super::host() else {
        return;
    };
    loop {
        let job = {
            let mut s = sends();
            loop {
                if let Some(job) = s.jobs.pop_front() {
                    break job;
                }
                s = MORE.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let value = job.value;
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| send(host, job))).is_err() {
            super::fail(format_args!("the send stage panicked sending the submission of fence value {value} (VICTORY_SEND_STAGE=1)"));
        }
        let mut s = sends();
        s.done += 1;
        drop(s);
        DONE.notify_all();
        let landing = std::time::Instant::now();
        let _landing = crate::timeline::span("send stage: landed lists reset and given back");
        super::land();
        STATS[4].fetch_add(landing.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

fn send(host: &super::Host, job: Job) {
    let Job {
        heaps,
        heaps_on,
        made,
        lists,
        cuts,
        value,
        #[cfg(feature = "diagnostics")]
        stamp,
    } = job;
    STATS[0].fetch_add(1, Ordering::Relaxed);
    let mut stage = crate::timeline::span("send stage: waiting for the heaps' records");
    let began = std::time::Instant::now();
    drop(heaps);
    let waited = began.elapsed().as_nanos() as u64;
    crate::port_journal::heaps_waited(waited, heaps_on);
    STATS[1].fetch_add(waited, Ordering::Relaxed);
    stage.next("send stage: slots that waited for a texture");
    let making = std::time::Instant::now();
    crate::descriptor::make_waiting_of(made);
    STATS[2].fetch_add(making.elapsed().as_nanos() as u64, Ordering::Relaxed);
    stage.next("send stage: sending");
    let sending_began = std::time::Instant::now();
    #[cfg(feature = "diagnostics")]
    let sending = crate::timeline::ticks();
    // SAFETY: closed lists; the fence is ours, and its values are given in
    // the order the jobs come.
    let signalled = unsafe {
        host.send_parts(&lists, cuts, value);
        host.queue.Signal(&host.fence, value)
    };
    if let Err(e) = signalled {
        super::fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
    }
    SENT_FENCE.store(value, Ordering::Release);
    super::awake::sent(&host.device);
    #[cfg(feature = "diagnostics")]
    crate::timeline::sent(sending, value, stamp);
    host.card_sent();
    STATS[3].fetch_add(sending_began.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// For the split of the preparing on the frame line: empty when the stage
/// is off (the line stays as it was).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(super) fn split_text(frames: f64) -> String {
    if !on() {
        return String::new();
    }
    let s: Vec<f64> = STATS.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1e6 / frames;
    format!(
        "; the send stage (VICTORY_SEND_STAGE=1), a thread of its own: {:.1} submissions, {:.1} ms waiting for the heaps' records, \
         {:.1} making slots that waited for a texture, {:.1} sending the lists, {:.1} resetting landed lists; the submitting thread waited \
         for it {:.1} times ({:.1} ms), and for its round of the heaps' records before a step wrote a heap {:.1} times ({:.1} ms)",
        s[0] / frames,
        ms(1),
        ms(2),
        ms(3),
        ms(4),
        s[5] / frames,
        ms(6),
        s[7] / frames,
        ms(8),
    )
}
