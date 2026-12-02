//! Submissions prepared and sent by a thread of ours, in order, instead of by
//! the thread of the title that submits them (`VICTORY_ASYNC_SUBMIT=1`).
//!
//! The idea and the argument are fxceless/victory-fork's, commit f85101b6
//! (GPL-3.0-or-later, as this): a profile had the title's render thread inside
//! `queue::execute` for 202 of 292 ms of a frame while its recording threads
//! and the card stood idle, and the title does nothing with the result of that
//! work: it only has to be done before the lists run, in order. (Here, at
//! 77-79 ms a frame: 58 ms of it in the submit calls, the card idle for 37 ms
//! behind them.) What differs from that commit: one line for all queues, kept
//! in the order of the title's calls; the present stands in it too; nobody but
//! our thread runs what is in it.
//!
//! With the switch a submission's lists are taken from the title's lists (as
//! they are for every flight, `crate::list::detach`) and put in the [`Lane`],
//! with what they wait for, the queues' fence waits and signals, and the
//! presents. [`Lane::serve`], on a thread of ours, takes from it whatever is
//! free to run, the oldest first; within a queue the order is the title's,
//! always. What tells the title that work is done (fence values,
//! bottom-of-pipe writes) is told by the flights as before, when the card has
//! run them: later than the title's call by more than before, never earlier.
//!
//! What the title may do between its submit call and the moment our thread
//! prepares the lists, and why that is all right:
//!
//! - Reset or release the lists and allocators: their host sides, upload
//!   memory and draw state were taken out of them.
//! - Write upload memory, descriptors, constants for later lists: those of
//!   lists submitted are the card's to read until a fence behind them is
//!   reached, on the console as here; no fence behind them is reached before
//!   the lists have run ([`signal`] goes into the line behind them).
//! - Signal, wait, present on the queue: in the line behind them.
//! - Write a fence or a value in memory by the CPU: at once; our thread looks
//!   at what it stands at again ([`wake`], and every millisecond).
//! - Map pages (`CopyPageMappingsBatchX`): at once, as before, where the lists
//!   on the card may be reading them too; the bytes of uploads were read when
//!   the lists were recorded.
//! - Ask for something that has to see earlier submissions done (a read-back,
//!   a fence waited for without an event): [`drain`] first.
//! - Release a texture or a view's memory: what is retired waits for what is
//!   in the line too ([`queued`]).
//!
//! The line is bounded: a present returns when the one before it was shown
//! ([`frames_most`]), and a submission when at most [`runs_most`] are in the
//! line.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::This;

/// One thing in the line: what it stands at, if it does, and what it does.
pub(super) trait Work: Send {
    /// What has to be met before it goes.
    type Ask;
    fn ask(&self) -> Option<Self::Ask>;
    fn met(ask: &Self::Ask) -> bool;
    /// Whether it is a present: everything before it goes first, met or not.
    fn shows(&self) -> bool;
    /// Whether it is a submission.
    fn runs(&self) -> bool;
    /// Whether it stands for other work, which takes its place in the line
    /// once it is free to go ([`Work::unfold`]).
    fn folded(&self) -> bool {
        false
    }
    fn unfold(self) -> Vec<Self>
    where
        Self: Sized,
    {
        vec![self]
    }
    /// Told just before [`Work::unfold`], with the line's lock not held: what
    /// this stands for is let go of by whoever looks at it ahead of its turn
    /// (`crate::host::prep`), which may take until that is done.
    fn before_unfold(&self) {}
    /// Waits until a folded one is free to go.
    fn settle(_: &Self::Ask) {}
    /// Takes `next`, what its queue was given behind it, along to be done with
    /// it; or gives it back. Whether it is a submission that was taken.
    fn take_along(&mut self, next: Self) -> Result<bool, Self>
    where
        Self: Sized,
    {
        Err(next)
    }
    /// Taking along behind a submission ended before [`Work::take_along`]
    /// was asked: its queue had nothing more in the line (`untranslated`
    /// false), or what came next was lists still being translated.
    fn along_ended(_untranslated: bool) {}
    /// Whether this, refused by [`Work::take_along`], is a wait that work of
    /// another queue already in the line may meet ([`Work::meets`]): the
    /// line then looks for it ([`Lane::borrow_plan`]).
    fn borrows(&self) -> bool {
        false
    }
    /// Whether this submission, done before the wait `wait`, meets it.
    fn meets(&self, _wait: &Self) -> bool {
        false
    }
    /// Whether the other queue's entries up to the one that meets a refused
    /// wait are taken along before it (`VICTORY_JOIN_BORROW`); without it
    /// the line only says what it found ([`Work::borrow_seen`]).
    fn borrow_on() -> bool {
        false
    }
    /// A wait of `queue` ended a taking along; `writer`: the other queue
    /// whose `count`-th entry in the line meets it, if one does.
    fn borrow_seen(_queue: usize, _wait: &Self, _writer: Option<(usize, usize)>) {}
    /// [`Work::take_along`] is asked for another queue's entries
    /// (`on`), or no longer: what it refuses meanwhile is not what ended
    /// the taking along.
    fn borrowing(_on: bool) {}
    /// What came of taking another queue's entries along for a refused wait:
    /// whether the wait was taken after them.
    fn borrow_done(_taken: bool) {}
    /// Does it. `forced`: its wait was not met.
    fn go(self, forced: bool);
    /// Renderer port #7 (`crate::port_journal`, from renderer patch #4): a mark taken when an entry is
    /// put in the line (by the thread that puts it, before the line's lock):
    /// the round of the heaps' records begun after that. 0: none.
    fn mark_now() -> u64 {
        0
    }
    /// A mark taken when a wait goes or is taken along (on our thread): a
    /// round that begins after.
    fn mark_later() -> u64 {
        0
    }
    /// Whether what its queue has behind this wait may have been written
    /// only just before the wait was met (by the CPU, which writes, then
    /// meets the wait): it was met in memory. A wait met by a bottom-of-pipe
    /// write of a flight or of the submission it is taken along with is the
    /// card's order, not the CPU's.
    fn raises(&self) -> bool {
        true
    }
    /// Told just before [`Work::go`] of a submission: the highest mark of
    /// what it is made of and of the waits its queue went past.
    fn marked(&mut self, _mark: u64) {}
    /// R2 submission prep: called when `queue` passes a wait that may have
    /// been met by the CPU in memory (`raises() == true`), bumping that
    /// queue's wait floor so earlier submit-time asks on `queue` are re-asked.
    fn prep_wait_passed(_queue: usize) {}
    /// What the line stands at while this is the first entry of its queue
    /// and nothing is free to run, for [`STOOD`]: one of the `STOOD_*`
    /// numbers.
    fn stands(&self) -> usize {
        STOOD_OTHER
    }
}

/// Since the last frame-rate line: microseconds our thread stood with
/// nothing to do, by what the queues' first entries stood at, the lowest
/// number of theirs (nothing in the line: the title had not submitted). The
/// card's line (`crate::host`) counts all of it as the title not having
/// submitted; this says how much of it was the translation of lists.
static STOOD: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const STOOD_EMPTY: usize = 0;
const STOOD_LISTS: usize = 1;
const STOOD_FENCE: usize = 2;
const STOOD_VALUE: usize = 3;
const STOOD_OTHER: usize = 4;

struct Entry<W> {
    number: u64,
    queue: usize,
    what: W,
    /// [`Work::mark_now`] when it was put in the line.
    mark: u64,
}

struct State<W> {
    /// In the order of the title's calls, whatever queue they were made on.
    items: VecDeque<Entry<W>>,
    /// The number the next entry gets.
    next: u64,
    /// The queue whose entry is being done now (it is no longer in `items`;
    /// what that queue is given stays behind it all the same).
    running: Option<usize>,
    /// Times a look at the line was asked for, and the last of them that a
    /// whole look has followed.
    asked: u64,
    served: u64,
    /// Presents and submissions in the line or being done.
    presents: usize,
    runs: usize,
    /// Per queue, the highest [`Work::mark_later`] of the waits it went past:
    /// what is behind a wait may have been written only before the wait was
    /// met, not before it was put in the line.
    floors: Vec<(usize, u64)>,
}

impl<W> State<W> {
    fn floor(&self, queue: usize) -> u64 {
        self.floors.iter().find(|f| f.0 == queue).map_or(0, |f| f.1)
    }

    fn raise(&mut self, queue: usize, mark: u64) {
        match self.floors.iter_mut().find(|f| f.0 == queue) {
            Some(f) => f.1 = f.1.max(mark),
            None => self.floors.push((queue, mark)),
        }
    }
}

/// See the module's text.
pub(super) struct Lane<W: Work> {
    state: Mutex<State<W>>,
    /// Something to look at.
    work: Condvar,
    /// Something was done, or a look at the line ended.
    moved: Condvar,
}

impl<W: Work> Lane<W> {
    pub(super) const fn new() -> Self {
        Lane {
            state: Mutex::new(State {
                items: VecDeque::new(),
                next: 0,
                running: None,
                asked: 0,
                served: 0,
                presents: 0,
                runs: 0,
                floors: Vec::new(),
            }),
            work: Condvar::new(),
            moved: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<W>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn put(state: &mut State<W>, queue: usize, what: W, mark: u64) {
        state.presents += usize::from(what.shows());
        state.runs += usize::from(what.runs());
        let number = state.next;
        state.next += 1;
        state.items.push_back(Entry { number, queue, what, mark });
    }

    /// Whether `queue` currently has a wait (fence or memory value) queued in
    /// the line ahead of a newly arriving submission.
    pub(super) fn has_wait(&self, queue: usize) -> bool {
        self.lock()
            .items
            .iter()
            .any(|e| e.queue == queue && e.what.ask().is_some() && !e.what.folded())
    }

    /// Adds to the end of the line, and has it looked at.
    pub(super) fn push(&self, queue: usize, what: impl IntoIterator<Item = W>) {
        let what: Vec<W> = what.into_iter().collect();
        let mark = if what.iter().any(W::runs) { W::mark_now() } else { 0 };
        let mut state = self.lock();
        for what in what {
            Self::put(&mut state, queue, what, mark);
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Adds `what` if `queue` has anything in the line or being done (or
    /// `always`); else does `now`, with nothing of the queue's able to come
    /// in between.
    pub(super) fn push_behind(&self, queue: usize, always: bool, what: W, now: impl FnOnce()) {
        let mut state = self.lock();
        if always || state.running == Some(queue) || state.items.iter().any(|e| e.queue == queue) {
            Self::put(&mut state, queue, what, 0);
        } else {
            now();
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Has the line looked at: something an entry stands at may have moved.
    pub(super) fn wake(&self) {
        let mut state = self.lock();
        if state.items.is_empty() {
            return;
        }
        state.asked += 1;
        drop(state);
        self.work.notify_one();
    }

    /// Waits until everything in the line that is free to run has been done
    /// (what comes in after this call may not be).
    pub(super) fn drain(&self) {
        let folded: Vec<W::Ask> =
            self.lock().items.iter().filter(|e| e.what.folded()).filter_map(|e| e.what.ask()).collect();
        folded.iter().for_each(W::settle);
        let mut state = self.lock();
        if state.items.is_empty() && state.running.is_none() {
            return;
        }
        state.asked += 1;
        let ticket = state.asked;
        self.work.notify_one();
        while state.served < ticket {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until at most `most` presents are in the line.
    pub(super) fn wait_presents(&self, most: usize) {
        let mut state = self.lock();
        while state.presents > most {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until at most `most` submissions are in the line, or what is
    /// left of it stands at something.
    pub(super) fn wait_runs(&self, most: usize) {
        let mut state = self.lock();
        while state.runs > most && state.served < state.asked {
            state = self.moved.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Looks at the line for as long as the process runs.
    fn serve(&self) -> ! {
        loop {
            let (asked, limit) = {
                let mut state = self.lock();
                // What it stands at, if it stands: of the queues' first
                // entries, lists being translated before a fence, before a
                // value in memory, before the rest.
                let standing = (state.asked == state.served).then(|| {
                    let mut seen: Vec<usize> = Vec::new();
                    let mut why = if state.items.is_empty() { STOOD_EMPTY } else { STOOD_OTHER };
                    for e in &state.items {
                        if !seen.contains(&e.queue) {
                            seen.push(e.queue);
                            why = why.min(e.what.stands());
                        }
                    }
                    (why, Instant::now())
                });
                while state.asked == state.served {
                    if state.items.is_empty() {
                        state = self.work.wait(state).unwrap_or_else(|e| e.into_inner());
                    } else {
                        // It stands at something the CPU may write without
                        // a call of ours.
                        let (back, out) =
                            self.work.wait_timeout(state, Duration::from_millis(1)).unwrap_or_else(|e| e.into_inner());
                        state = back;
                        if out.timed_out() {
                            break;
                        }
                    }
                }
                if let Some((why, since)) = standing {
                    STOOD[why].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
                }
                (state.asked, state.next)
            };
            self.look(limit);
            let mut state = self.lock();
            state.served = state.served.max(asked);
            drop(state);
            self.moved.notify_all();
        }
    }

    /// Does what is free to run of the entries before number `limit`.
    pub(super) fn look(&self, limit: u64) {
        while self.step(limit) {}
    }

    /// The parts of `entry`, which stands for them, in place `at`.
    fn unfold(state: &mut State<W>, at: usize, entry: Entry<W>) {
        let (number, queue, runs, mark) = (entry.number, entry.queue, usize::from(entry.what.runs()), entry.mark);
        let parts = entry.what.unfold();
        state.runs -= runs;
        state.runs += parts.iter().filter(|p| p.runs()).count();
        for (i, what) in parts.into_iter().enumerate() {
            state.items.insert(at + i, Entry { number, queue, what, mark });
        }
    }

    /// Puts `entry` back at its place: before the first entry that came
    /// after it, or that is behind it in its own queue (parts of one
    /// submission share its number).
    fn reinsert(state: &mut State<W>, entry: Entry<W>) {
        let at = state
            .items
            .iter()
            .position(|e| e.number > entry.number || (e.number == entry.number && e.queue == entry.queue))
            .unwrap_or(state.items.len());
        state.items.insert(at, entry);
    }

    /// For `wait`, which `queue` stands at: another queue whose entries in
    /// the line, from its first, meet it with a submission
    /// ([`Work::meets`]); that queue and how many of its entries, up to and
    /// with that submission. Only entries before `limit` and before the
    /// first present in the line (a frame's work stays before its present),
    /// none still being translated, at most [`BORROW_DEPTH`] of a queue.
    fn borrow_plan(state: &State<W>, queue: usize, wait: &W, limit: u64) -> Option<(usize, usize)> {
        let present = state.items.iter().take_while(|e| e.number < limit).find(|e| e.what.shows()).map_or(limit, |e| e.number);
        // Per other queue: entries walked, and whether its walk stopped.
        let mut walked: Vec<(usize, usize, bool)> = Vec::new();
        for e in state.items.iter().take_while(|e| e.number < present) {
            if e.queue == queue {
                continue;
            }
            let at = match walked.iter().position(|w| w.0 == e.queue) {
                Some(at) => at,
                None => {
                    walked.push((e.queue, 0, false));
                    walked.len() - 1
                }
            };
            let w = &mut walked[at];
            if w.2 {
                continue;
            }
            if e.what.folded() || w.1 >= BORROW_DEPTH {
                w.2 = true;
                continue;
            }
            w.1 += 1;
            if e.what.runs() && e.what.meets(wait) {
                return Some((e.queue, w.1));
            }
        }
        None
    }

    /// `wait`, of `queue`, was refused by `taking` ([`Work::take_along`]):
    /// says what of another queue in the line would meet it, and with
    /// [`Work::borrow_on`] takes that queue's entries along up to it (each
    /// as [`Work::take_along`] allows, in their queue's order), then the wait
    /// again. `Ok`: the wait was taken; `Err`: it was not (it is given
    /// back; what was taken of the other queue stays taken, in its order).
    /// `runs` and `mark` grow by what was taken.
    fn borrow(&self, taking: &mut W, queue: usize, wait: W, limit: u64, runs: &mut usize, mark: &mut u64) -> Result<(), W> {
        let plan = Self::borrow_plan(&self.lock(), queue, &wait, limit);
        W::borrow_seen(queue, &wait, plan);
        let Some((other, count)) = plan.filter(|_| W::borrow_on()) else {
            return Err(wait);
        };
        W::borrowing(true);
        let mut all = true;
        for _ in 0..count {
            let next = {
                let mut state = self.lock();
                let at = state.items.iter().position(|e| e.queue == other && e.number < limit);
                at.and_then(|at| state.items.remove(at))
            };
            let Some(Entry { number, queue: theirs_queue, what, mark: theirs }) = next else {
                all = false;
                break;
            };
            if what.folded() {
                Self::reinsert(&mut self.lock(), Entry { number, queue: theirs_queue, what, mark: theirs });
                all = false;
                break;
            }
            let waits = what.ask().is_some() && what.raises();
            match taking.take_along(what) {
                Ok(run) => {
                    *runs += usize::from(run);
                    *mark = (*mark).max(theirs);
                    if waits {
                        let later = W::mark_later();
                        self.lock().raise(theirs_queue, later);
                        W::prep_wait_passed(theirs_queue);
                    }
                }
                Err(what) => {
                    Self::reinsert(&mut self.lock(), Entry { number, queue: theirs_queue, what, mark: theirs });
                    all = false;
                    break;
                }
            }
        }
        let back = if all {
            match taking.take_along(wait) {
                Ok(run) => {
                    *runs += usize::from(run);
                    W::borrowing(false);
                    W::borrow_done(true);
                    return Ok(());
                }
                Err(wait) => wait,
            }
        } else {
            wait
        };
        W::borrowing(false);
        W::borrow_done(false);
        Err(back)
    }

    /// Does one entry: the oldest that is the first of its queue and free to
    /// run. Whether there was one. Only one thread calls this.
    fn step(&self, limit: u64) -> bool {
        // Each queue's first entry, oldest first.
        let mut heads: Vec<(u64, usize, Option<W::Ask>, bool)> = Vec::new();
        // Whether one of them stands for others not known yet.
        let mut folded = false;
        {
            let state = self.lock();
            for e in state.items.iter().take_while(|e| e.number < limit) {
                if !heads.iter().any(|h| h.1 == e.queue) {
                    heads.push((e.number, e.queue, e.what.ask(), e.what.shows()));
                    folded |= e.what.folded();
                }
            }
        }
        let Some(&(first, ..)) = heads.first() else {
            return false;
        };
        let ready = heads.iter().find(|(number, _, ask, shows)| match ask {
            Some(ask) => W::met(ask),
            // A present comes behind everything given before it.
            None => !shows || *number == first || !super::forces(),
        });
        let (number, forced) = match ready {
            Some(head) => (head.0, false),
            None => {
                // Nothing is free to run. With a present in the line the
                // oldest goes on regardless: a wait is not kept across
                // frames (`super::present`). (Not while there is work whose
                // parts are not known: it may be what is waited for.)
                if folded {
                    return false;
                }
                let state = self.lock();
                if !super::forces() || !state.items.iter().any(|e| e.number < limit && e.what.shows()) {
                    return false;
                }
                (first, true)
            }
        };
        let mut entry = {
            let mut state = self.lock();
            let Some(at) = state.items.iter().position(|e| e.number == number) else {
                return false;
            };
            let Some(entry) = state.items.remove(at) else {
                return false;
            };
            state.running = Some(entry.queue);
            entry
        };
        let (shows, mut runs) = (entry.what.shows(), usize::from(entry.what.runs()));
        // The highest mark of what it is made of (renderer port #7).
        let mut mark = entry.mark;
        if entry.what.ask().is_some() && !entry.what.folded() && entry.what.raises() {
            // A wait that goes: what its queue has behind it was written
            // before it was met, which is now at the latest.
            let later = W::mark_later();
            self.lock().raise(entry.queue, later);
            W::prep_wait_passed(entry.queue);
        }
        if entry.what.folded() {
            // Its parts take its place: behind everything before it, before
            // everything after it (they share its number; the first of them
            // is found first).
            entry.what.before_unfold();
            let mut state = self.lock();
            state.running = None;
            let at = state.items.iter().position(|e| e.number > entry.number).unwrap_or(state.items.len());
            Self::unfold(&mut state, at, entry);
            drop(state);
            self.moved.notify_all();
            return true;
        }
        // What follows it in its queue, if that can go with it. (Nobody else
        // takes anything out, and what comes in goes to the end.)
        while runs > 0 && !forced {
            let next = {
                let mut state = self.lock();
                let at = state.items.iter().position(|e| e.queue == entry.queue && e.number < limit);
                at.and_then(|at| Some((at, state.items.remove(at)?)))
            };
            let Some((at, next)) = next else {
                W::along_ended(false);
                break;
            };
            // (Back where it was: parts of one submission share a number.)
            if next.what.folded() {
                let free = next.what.ask().is_none_or(|ask| W::met(&ask));
                if free {
                    next.what.before_unfold();
                }
                let mut state = self.lock();
                if free {
                    Self::unfold(&mut state, at, next);
                    continue;
                }
                state.items.insert(at, next);
                drop(state);
                W::along_ended(true);
                break;
            }
            let Entry { number, queue, what, mark: theirs } = next;
            let waits = what.ask().is_some() && what.raises();
            match entry.what.take_along(what) {
                Ok(run) => {
                    runs += usize::from(run);
                    mark = mark.max(theirs);
                    if waits {
                        let later = W::mark_later();
                        self.lock().raise(queue, later);
                        W::prep_wait_passed(queue);
                    }
                }
                Err(what) if what.borrows() => {
                    // A wait: another queue's work in the line may meet it.
                    match self.borrow(&mut entry.what, queue, what, limit, &mut runs, &mut mark) {
                        Ok(()) => {
                            mark = mark.max(theirs);
                            if waits {
                                let later = W::mark_later();
                                self.lock().raise(queue, later);
                                W::prep_wait_passed(queue);
                            }
                        }
                        Err(what) => {
                            // (Entries may have been taken out meanwhile.)
                            Self::reinsert(&mut self.lock(), Entry { number, queue, what, mark: theirs });
                            break;
                        }
                    }
                }
                Err(what) => {
                    self.lock().items.insert(at, Entry { number, queue, what, mark: theirs });
                    break;
                }
            }
        }
        if runs > 0 {
            let floor = self.lock().floor(entry.queue);
            entry.what.marked(mark.max(floor));
        }
        entry.what.go(forced);
        {
            let mut state = self.lock();
            state.running = None;
            state.presents -= usize::from(shows);
            state.runs -= runs;
        }
        self.moved.notify_all();
        true
    }
}

type Recordings = std::sync::Arc<[std::sync::Arc<crate::list::thin::Recording>]>;

/// What the title's queues put in the line.
enum Job {
    /// The queue waits for the fence (its address) to reach the value.
    Wait(usize, u64),
    /// A part of a submission waits for a memory value.
    Value(crate::list::ValueWait),
    /// A submission, or a part of one: the lists' host sides and the order
    /// they run in.
    Run(usize, Vec<crate::list::Detached>, Vec<usize>),
    /// A submission whose lists are being translated ([`crate::list::thin`]):
    /// the parts of it are known when they are; carries its R2 / M4 prep handle.
    Lists(usize, Recordings, std::sync::Arc<crate::host::prep::SubmissionPrep>),
    /// Parts taken along with a submission ([`crate::host::joins`]): where they
    /// begin in the order, and the signals given behind them.
    Joined(usize, Vec<crate::list::Detached>, Vec<usize>, Vec<usize>, Vec<(usize, u64)>),
    /// A signal of the queue's.
    Signal(usize, u64),
    /// A frame is shown: the base texture (and optional overlay plane) and the states their lists leave them in.
    Present(
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
        super::Shown,
    ),
}

// SAFETY: D3D12 objects are free-threaded; a job is touched by whoever put it
// in the line and then, once it is taken out, by our thread alone (the flights
// it becomes are handed to other threads the same way).
unsafe impl Send for Job {}

enum Ask {
    Wait(usize, u64),
    Value(crate::list::ValueWait),
    Lists(Recordings),
}

impl Work for Job {
    type Ask = Ask;

    fn ask(&self) -> Option<Ask> {
        match self {
            &Job::Wait(fence, value) => Some(Ask::Wait(fence, value)),
            Job::Value(wait) => Some(Ask::Value(*wait)),
            Job::Lists(_, lists, _) => Some(Ask::Lists(lists.clone())),
            _ => None,
        }
    }

    fn folded(&self) -> bool {
        matches!(self, Job::Lists(..))
    }

    fn unfold(self) -> Vec<Self> {
        let Job::Lists(queue, recordings, prep) = self else {
            return vec![self];
        };
        let lists: Vec<This> = recordings.iter().map(|r| r.back()).collect();
        let jobs = jobs_of(queue as This, &lists, Some(prep));
        // It stood for one submission not begun.
        let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
        QUEUED.fetch_add(runs, Relaxed);
        QUEUED.fetch_sub(1, Relaxed);
        STATS[RUNS].fetch_add(runs, Relaxed);
        jobs
    }

    fn before_unfold(&self) {
        if let Job::Lists(_, _, prep) = self {
            prep.before_unfold();
        }
    }

    fn settle(ask: &Ask) {
        if let Ask::Lists(recordings) = ask {
            recordings.iter().for_each(|r| r.wait());
        }
    }

    fn mark_now() -> u64 {
        if crate::port_journal::on() { crate::descriptor::round_after_now() } else { 0 }
    }

    fn mark_later() -> u64 {
        // (Asked for now: the round runs while the lane does what is before
        // the part behind the wait.)
        if crate::port_journal::on() { crate::descriptor::round_after_now() } else { 0 }
    }

    fn raises(&self) -> bool {
        // (Without either switch no mark/floor is checked: the memory is not read.)
        if !crate::port_journal::on() && !crate::host::prep::on() {
            return true;
        }
        match self {
            Job::Value(wait) => wait.met(),
            _ => true,
        }
    }

    fn marked(&mut self, mark: u64) {
        crate::port_journal::set_mark(mark);
    }

    fn prep_wait_passed(queue: usize) {
        crate::host::prep::raise_queue_floor(queue);
    }

    fn stands(&self) -> usize {
        match self {
            Job::Lists(..) => STOOD_LISTS,
            Job::Wait(..) => STOOD_FENCE,
            Job::Value(..) => STOOD_VALUE,
            _ => STOOD_OTHER,
        }
    }

    fn met(ask: &Ask) -> bool {
        match ask {
            &Ask::Wait(fence, value) => crate::fence::completed(fence as This) >= value,
            Ask::Value(wait) => super::value_met(wait),
            Ask::Lists(recordings) => recordings.iter().all(|r| r.done()),
        }
    }

    fn shows(&self) -> bool {
        matches!(self, Job::Present(..))
    }

    fn runs(&self) -> bool {
        matches!(self, Job::Run(..) | Job::Joined(..) | Job::Lists(..))
    }

    fn along_ended(untranslated: bool) {
        if crate::host::joins().0 >= 2 {
            JOIN_ENDS[if untranslated { END_UNTRANSLATED } else { END_EMPTY }].fetch_add(1, Relaxed);
        }
    }

    fn borrows(&self) -> bool {
        matches!(self, Job::Value(_))
    }

    fn meets(&self, wait: &Job) -> bool {
        let Job::Value(wait) = wait else {
            return false;
        };
        let (lists, order) = match self {
            Job::Run(_, lists, order) | Job::Joined(_, lists, order, ..) => (lists, order),
            _ => return false,
        };
        // The last of its lists that writes there decides, as for the
        // lists of the submission the wait is taken along with.
        order.iter().rev().any(|&i| crate::host::will_meet(lists[i].host(), wait))
    }

    fn borrow_on() -> bool {
        borrow_on()
    }

    fn borrow_seen(queue: usize, wait: &Job, writer: Option<(usize, usize)>) {
        let Job::Value(wait) = wait else {
            return;
        };
        BORROW[B_SEEN].fetch_add(1, Relaxed);
        if let Some((_, count)) = writer {
            BORROW[B_FOUND].fetch_add(1, Relaxed);
            BORROW[B_ENTRIES].fetch_add(count as u64, Relaxed);
        }
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) < 24 {
            let kind = |q: usize| super::queue(q as This).kind;
            match writer {
                Some((other, count)) => tracing::info!(
                    ?wait,
                    queue = format_args!("{queue:#x}"),
                    kind = kind(queue),
                    writer = format_args!("{other:#x}"),
                    writer_kind = kind(other),
                    entries = count,
                    "a wait for a memory value ended a pass; another queue's part already in the line writes it (VICTORY_JOIN_BORROW=1 takes it along)"
                ),
                None => tracing::info!(
                    ?wait,
                    queue = format_args!("{queue:#x}"),
                    kind = kind(queue),
                    "a wait for a memory value ended a pass; nothing in the line writes it"
                ),
            }
        }
    }

    fn borrowing(on: bool) {
        BORROWING.set(on);
        if on {
            BORROW_STOPPED_AT.set(usize::MAX);
        }
    }

    fn borrow_done(taken: bool) {
        if taken {
            BORROW[B_TAKEN].fetch_add(1, Relaxed);
            // It did not end the pass after all. (The line may have taken
            // the count meanwhile.)
            let _ = JOIN_ENDS[END_VALUE].fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
        } else {
            BORROW[B_STOPPED].fetch_add(1, Relaxed);
            if let Some(stop) = BORROW_STOPS.get(BORROW_STOPPED_AT.get()) {
                stop.fetch_add(1, Relaxed);
            }
        }
    }

    fn take_along(&mut self, next: Job) -> Result<bool, Job> {
        let (most, most_lists) = crate::host::joins();
        if most < 2 {
            return Err(next);
        }
        // Nothing but waits and signals that a submission may follow.
        let (count, lists, signals) = match self {
            Job::Run(_, lists, order) => (1, (&*lists, &*order), &[][..]),
            Job::Joined(_, lists, order, parts, signals) => (1 + parts.len(), (&*lists, &*order), &signals[..]),
            _ => return Err(next),
        };
        let hosts = || lists.1.iter().map(|&i| lists.0[i].host());
        let refused = |why: usize, next: Job| {
            if BORROWING.get() {
                // (Another queue's entries for a wait: the wait ended it.)
                BORROW_STOPPED_AT.set(why);
            } else {
                JOIN_ENDS[why].fetch_add(1, Relaxed);
            }
            Err(next)
        };
        match &next {
            Job::Value(wait) => {
                let met = wait.met()
                    || crate::host::late_met_known(wait) == Some(true)
                    || hosts().any(|list| crate::host::will_meet(list, wait));
                if !met {
                    return refused(END_VALUE, next);
                }
            }
            &Job::Wait(fence, value) => {
                if crate::fence::completed(fence as This) < value && !signals.iter().any(|&(f, v)| f == fence && v >= value) {
                    return refused(END_FENCE, next);
                }
            }
            Job::Signal(..) => {}
            Job::Run(_, more, order) => {
                let runs: Vec<&crate::host::HostList> = order.iter().map(|&i| more[i].host()).collect();
                if count >= most {
                    return refused(END_PARTS, next);
                }
                if lists.1.len() + runs.len() > most_lists {
                    return refused(END_LISTS, next);
                }
                match crate::host::joinable(hosts(), &runs) {
                    Ok(()) => {}
                    Err(crate::host::JoinRefused::CpuStep) => return refused(END_CPU_STEP, next),
                    Err(crate::host::JoinRefused::Reads) => return refused(END_READS, next),
                }
            }
            Job::Present(..) => return refused(END_PRESENT, next),
            Job::Joined(..) | Job::Lists(..) => return refused(END_OTHER, next),
        }
        let taken = std::mem::replace(self, Job::Wait(0, 0));
        let (queue, mut lists, mut order, mut parts, mut signals) = match taken {
            Job::Run(queue, lists, order) => {
                JOIN_MIXED.set(false);
                (queue, lists, order, Vec::new(), Vec::new())
            }
            Job::Joined(queue, lists, order, parts, signals) => (queue, lists, order, parts, signals),
            other => {
                *self = other;
                return Err(next);
            }
        };
        let run = matches!(next, Job::Run(..));
        match next {
            Job::Run(other, more, then) => {
                if other != queue {
                    JOIN_MIXED.set(true);
                }
                parts.push(order.len());
                order.extend(then.into_iter().map(|i| i + lists.len()));
                lists.extend(more);
                STATS[JOINED].fetch_add(1, Relaxed);
            }
            Job::Signal(fence, value) => signals.push((fence, value)),
            _ => {}
        }
        *self = Job::Joined(queue, lists, order, parts, signals);
        Ok(run)
    }

    fn go(self, forced: bool) {
        let began = Instant::now();
        let _doing = crate::timeline::span(match self {
            Job::Run(..) => "the line: a submission",
            Job::Joined(..) => "the line: submissions joined",
            Job::Present(..) => "the line: a present",
            Job::Signal(..) => "the line: a signal",
            _ => "the line: a wait that is met",
        });
        if forced {
            STATS[FORCED].fetch_add(1, Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Forced, 1);
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a queue still stood at a wait at a present: it was not met"));
        }
        match self {
            // (A folded one is unfolded, never done.)
            Job::Wait(..) | Job::Value(..) | Job::Lists(..) => {}
            Job::Run(queue, lists, order) => {
                crate::host::title_queue_kind(super::queue(queue as This).kind);
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || format!("RUN submission of {} lists (its thread's)", order.len()));
                match crate::host::host() {
                    Some(host) => host.execute_late(lists, order),
                    None => drop(lists),
                }
                QUEUED.fetch_sub(1, Relaxed);
            }
            Job::Joined(queue, lists, order, parts, signals) => {
                crate::host::title_queue_kind(if JOIN_MIXED.take() { 1 } else { super::queue(queue as This).kind });
                #[cfg(feature = "diagnostics")]
                crate::capture::op(queue, || {
                    format!("RUN {} parts of submissions in one, {} lists (its thread's)", 1 + parts.len(), order.len())
                });
                match crate::host::host() {
                    Some(host) => host.execute_parts(lists, order, &parts),
                    None => drop(lists),
                }
                // (A part that had no list is one all the same.)
                QUEUED.fetch_sub(1 + parts.len() as u64, Relaxed);
                for (fence, value) in signals {
                    if !crate::host::late_signal(fence, value) {
                        crate::fence::set(fence as This, value);
                    }
                }
            }
            Job::Signal(fence, value) => {
                if !crate::host::late_signal(fence, value) {
                    crate::fence::set(fence as This, value);
                }
            }
            Job::Present(texture, overlay, shown) => {
                if let Some((texture, state)) = texture {
                    // (Where its lists were not translated when the title
                    // presented: the state they left it in.)
                    let state = if state == u32::MAX { texture.state.load(Relaxed) } else { state };
                    let over = overlay.as_ref().map(|(ov, ov_state)| {
                        let st = if *ov_state == u32::MAX { ov.state.load(Relaxed) } else { *ov_state };
                        (&ov.texture, st)
                    });
                    super::show_planes(&texture.texture, state, over, shown);
                }
                QUEUED.fetch_sub(1, Relaxed);
            }
        }
        // (The mark was this submission's alone.)
        crate::port_journal::set_mark(0);
        STATS[BUSY].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
}

static LANE: Lane<Job> = Lane::new();

thread_local! {
    /// Whether the parts joined into the submission being made came from more
    /// than one of the title's queues (the card's stamps, `VICTORY_CARD_SPANS`).
    static JOIN_MIXED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Submissions and presents in the line that have not been given to the host
/// yet.
static QUEUED: AtomicU64 = AtomicU64::new(0);

/// Since the last frame-rate line: submissions put in the line, presents, the
/// times they found things in it (the sum of their numbers) and the most; what
/// threads of the title waited, in microseconds, for room in the line, at a
/// present, and for a drain, and the drains; what our thread worked; waits
/// not met at a present.
static STATS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
const RUNS: usize = 0;
const PRESENTS: usize = 1;
const DEPTH: usize = 2;
const DEEPEST: usize = 3;
const ROOM: usize = 4;
const AT_PRESENT: usize = 5;
const DRAINING: usize = 6;
const DRAINS: usize = 7;
const BUSY: usize = 8;
const FORCED: usize = 9;
/// Parts prepared together with the one before them.
const JOINED: usize = 10;

/// Since the last frame-rate line, with [`crate::host::joins`]: what ended
/// the taking along behind a submission (each prepared pass ends at one).
/// Every pass of the preparing thread asks the write watch, flushes its
/// refreshes, snapshots and sends once: 17.6 passes a frame for 38
/// submissions in the runs of 2026-11-27.
static JOIN_ENDS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
/// Its queue had nothing more in the line.
const END_EMPTY: usize = 0;
/// Lists still being translated came next.
const END_UNTRANSLATED: usize = 1;
/// A wait for a memory value not met, nor met by the parts taken.
const END_VALUE: usize = 2;
/// A fence wait not met, nor signalled by the parts taken.
const END_FENCE: usize = 3;
/// `VICTORY_JOIN_PARTS` parts taken.
const END_PARTS: usize = 4;
/// `VICTORY_JOIN_LISTS` lists taken.
const END_LISTS: usize = 5;
/// The next part has a title buffer copy or a step of ours on the CPU.
const END_CPU_STEP: usize = 6;
/// The next part reads on the CPU what those taken write.
const END_READS: usize = 7;
/// A present.
const END_PRESENT: usize = 8;
/// Anything else.
const END_OTHER: usize = 9;

/// Since the last frame-rate line: waits for memory values that ended a
/// taking along ([`Work::borrow_seen`]), those another queue's part already
/// in the line writes, the entries of that queue up to it (their sum), and
/// with `VICTORY_JOIN_BORROW=1` those taken along after them and those
/// where taking them stopped.
static BORROW: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const B_SEEN: usize = 0;
const B_FOUND: usize = 1;
const B_ENTRIES: usize = 2;
const B_TAKEN: usize = 3;
const B_STOPPED: usize = 4;
/// Of `B_STOPPED`, by what stopped it (the `END_*` numbers).
static BORROW_STOPS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// The most entries of another queue looked at, and taken, for one wait.
const BORROW_DEPTH: usize = 8;

thread_local! {
    /// Another queue's entries are being taken along for a wait
    /// ([`Work::borrowing`]), and what [`Work::take_along`] last refused
    /// meanwhile.
    static BORROWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BORROW_STOPPED_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// Whether a wait for a memory value that ends a taking along takes in the
/// other queue's parts already in the line that write it
/// (`VICTORY_JOIN_BORROW=1`; off by default). On the console the waiting
/// queue stalls until the other queue's bottom-of-pipe write
/// (`WriteValueBottomOfPipeX`) lands; here every title queue goes to the
/// one host queue in the line's order, so doing the writer's part first and
/// then what is behind the wait is one of the orders the console allows.
fn borrow_on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_BORROW") {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_JOIN_BORROW").is_some_and(|v| v == "1");
        if on {
            tracing::info!("a wait for a memory value takes in the other queue's parts already in the line that write it (VICTORY_JOIN_BORROW=1)");
        }
        on
    })
}

/// How many submissions may be in the line when a submit call returns
/// (`VICTORY_SUBMIT_DEPTH`; 64: about two frames of the title's).
fn runs_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("VICTORY_SUBMIT_DEPTH").unwrap_or(64).max(1))
}

/// How many presents may be in the line when a present call returns
/// (`VICTORY_SUBMIT_FRAMES`; 1: the frame before is sent, this one may not be;
/// 0: both are).
fn frames_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| number("VICTORY_SUBMIT_FRAMES").unwrap_or(1))
}

fn number(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.trim().parse().ok()
}

thread_local! {
    /// This is the thread that does what is in the line.
    static OURS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether submissions are prepared by a thread of ours
/// (`VICTORY_ASYNC_SUBMIT=1`; needs flights with the present sent ahead, as
/// the relay has them, and lists cut at their waits).
pub(super) fn on() -> bool {
    // Diagnostics: on and off while the title runs (`crate::ab`).
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ASYNC_SUBMIT") {
        return on && started();
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        (std::env::var_os("VICTORY_ASYNC_SUBMIT").is_some_and(|v| v == "1") || crate::list::thin::wanted()) && started()
    })
}

/// The line is about to be left for the way without it: everything in it is
/// done first. (At a present, by the title's thread that submits.)
#[cfg(feature = "diagnostics")]
pub(super) fn leave() {
    LANE.wait_presents(0);
    LANE.drain();
}

/// Starts the thread, once: whether there is one.
fn started() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !crate::host::late_free_present() || !super::cuts() {
            tracing::warn!("VICTORY_ASYNC_SUBMIT=1 needs the relay and lists cut at their waits: submissions are prepared by the thread that makes them");
            return false;
        }
        let worker = || {
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
            // SAFETY: this thread's own priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            crate::cores::keep_on_fast_cores("victory-submit");
            OURS.set(true);
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| LANE.serve()));
            if ended.is_err() {
                // Nothing would ever be sent again, and the title's thread
                // would stand at its next present for good.
                crate::host::fail(format_args!("the thread that prepares and sends submissions panicked"));
            }
        };
        match std::thread::Builder::new().name("victory-submit".into()).spawn(worker) {
            Ok(_) => {
                tracing::info!(
                    frames = frames_most(),
                    runs = runs_most(),
                    "submissions are prepared and sent by a thread of ours, not by the thread that submits (VICTORY_ASYNC_SUBMIT=1)"
                );
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no thread to prepare submissions: the threads that make them do");
                false
            }
        }
    })
}

/// Submissions in the line that the host has not begun
/// (`crate::host::retire` waits for them too).
pub(super) fn queued() -> u64 {
    QUEUED.load(Relaxed)
}

/// Something a queue may stand at moved.
pub(super) fn wake() {
    LANE.wake();
}

/// This thread does work the line waits for.
pub(super) fn no_drain_here() {
    OURS.set(true);
}

/// Before something that has to see the submissions made so far sent: they
/// are, as far as they are free to run. Not on our own thread, which is
/// inside one of them.
pub(super) fn drain() {
    if OURS.get() {
        return;
    }
    let began = Instant::now();
    LANE.drain();
    STATS[DRAINING].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    STATS[DRAINS].fetch_add(1, Relaxed);
}

/// Monotonic submission sequence for R2 prep FIFO ordering.
static PREP_SEQ: AtomicU64 = AtomicU64::new(1);

/// A submission of `lists` to queue `this`.
pub(super) fn submit(this: This, lists: &[This]) {
    let queue = this as usize;
    let seq = PREP_SEQ.fetch_add(1, Relaxed);
    let behind_wait = LANE.has_wait(queue);
    if crate::list::thin::on() {
        let recordings = crate::list::thin::submitted(lists);
        if recordings.is_empty() {
            return;
        }
        let claimable = recordings.iter().all(|r| r.claim_prep());
        let prep = crate::host::prep::SubmissionPrep::for_recordings(
            seq,
            queue,
            claimable.then(|| recordings.clone()),
            behind_wait,
        );
        let left = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(recordings.len()));
        for r in recordings.iter() {
            let left = left.clone();
            let prep = prep.clone();
            r.on_done(move || {
                if left.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1 {
                    prep.mark_ready();
                }
            });
        }
        let before = QUEUED.fetch_add(1, Relaxed);
        STATS[DEPTH].fetch_add(before, Relaxed);
        STATS[DEEPEST].fetch_max(before + 1, Relaxed);
        LANE.push(queue, [Job::Lists(queue, recordings, prep)]);
        room(before + 1);
        return;
    }
    let jobs = jobs_of(this, lists, None);
    // Attach R2 / M4 prep to the un-waited front `Job::Run` (if any).
    if let Some(Job::Run(_, taken, _)) = jobs.first() {
        let prep = crate::host::prep::SubmissionPrep::for_detached(seq, queue, taken, behind_wait);
        for d in taken {
            d.host().set_prep(prep.clone(), 0);
        }
    }
    let runs = jobs.iter().filter(|j| j.runs()).count() as u64;
    let before = QUEUED.fetch_add(runs, Relaxed);
    STATS[RUNS].fetch_add(runs, Relaxed);
    STATS[DEPTH].fetch_add(before, Relaxed);
    STATS[DEEPEST].fetch_max(before + runs, Relaxed);
    LANE.push(queue, jobs);
    room(before + runs);
}

/// Waits for room in the line, with `queued` submissions in it.
fn room(queued: u64) {
    if queued > runs_most() as u64 {
        let began = Instant::now();
        let _waiting = crate::timeline::span("a submission waits for room in the line");
        LANE.wait_runs(runs_most());
        STATS[ROOM].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
    }
}

/// What a submission of `lists` is in the line.
fn jobs_of(this: This, lists: &[This], prep: Option<std::sync::Arc<crate::host::prep::SubmissionPrep>>) -> Vec<Job> {
    let queue = this as usize;
    // In one piece up to the first list that waits for a memory value, as
    // `super::submit_cut` runs them; the rest part by part.
    let first = lists.iter().position(|&l| crate::list::cut_list(l)).unwrap_or(lists.len());
    #[cfg(feature = "diagnostics")]
    crate::capture::op(queue, || {
        let named: Vec<String> = lists
            .iter()
            .map(|&l| match crate::list::host_list(l) {
                Some(h) => format!("{:#x}", std::ptr::from_ref(h) as usize),
                None => format!("title {l:?}"),
            })
            .collect();
        format!(
            "SUBMIT queue kind {} lists {named:?} to the line (the first {first} in one piece)",
            super::queue(this).kind
        )
    });
    let mut jobs: Vec<Job> = Vec::new();
    let mut part_idx = 0usize;
    if first > 0 {
        let (taken, order) = crate::list::detach(&lists[..first]);
        if let Some(prep) = &prep {
            for d in &taken {
                d.host().set_prep(prep.clone(), part_idx);
            }
        }
        jobs.push(Job::Run(queue, taken, order));
    }
    if first < lists.len() {
        for (waits, taken, order) in crate::list::detach_parts(&lists[first..]) {
            if !waits.is_empty() {
                part_idx += 1;
            }
            if let Some(prep) = &prep {
                for d in &taken {
                    d.host().set_prep(prep.clone(), part_idx);
                }
            }
            jobs.extend(waits.into_iter().map(Job::Value));
            jobs.push(Job::Run(queue, taken, order));
        }
    }
    jobs
}

/// A signal of queue `this`: behind what it has in the line; if that is
/// nothing, behind the flights in the air, or now.
pub(super) fn signal(this: This, fence: This, value: u64) {
    let fence = fence as usize;
    LANE.push_behind(this as usize, false, Job::Signal(fence, value), || {
        if !crate::host::late_signal(fence, value) {
            crate::fence::set(fence as This, value);
        }
    });
}

/// Queue `this` waits for `fence`: nothing if it has nothing in the line and
/// the fence is there already.
pub(super) fn wait(this: This, fence: This, value: u64) {
    let always = crate::fence::completed(fence) < value;
    LANE.push_behind(this as usize, always, Job::Wait(fence as usize, value), || {});
}

/// A present on queue `this` of `texture`, in the state the lists recorded so
/// far leave it in.
pub(super) fn present(
    this: This,
    texture: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    overlay: Option<(std::sync::Arc<crate::resource::HostTexture>, u32)>,
    shown: super::Shown,
) {
    QUEUED.fetch_add(1, Relaxed);
    STATS[PRESENTS].fetch_add(1, Relaxed);
    LANE.push(this as usize, [Job::Present(texture, overlay, shown)]);
    let began = Instant::now();
    let _waiting = crate::timeline::span("a present waits for the one before it to be sent");
    LANE.wait_presents(frames_most());
    STATS[AT_PRESENT].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
}

/// For the frame-rate line.
pub(super) fn line(frames: f64) {
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
    let ms = |i: usize| s[i] / 1000.0 / frames;
    tracing::info!(
        "submissions prepared by a thread of ours, per frame (VICTORY_ASYNC_SUBMIT): {:.1} in {:.1} presents, {:.1} in the line \
         when one was added (at most {:.0}); that thread worked {:.1} ms; threads of the title waited {:.1} ms for room in the \
         line, {:.1} ms at presents, {:.1} ms in {:.1} drains; waits not met at a present {:.2}; {:.1} of the \
         submissions were prepared together with the one before them (VICTORY_JOIN_PARTS)",
        s[RUNS] / frames,
        s[PRESENTS] / frames,
        s[DEPTH] / s[RUNS].max(1.0),
        s[DEEPEST],
        ms(BUSY),
        ms(ROOM),
        ms(AT_PRESENT),
        ms(DRAINING),
        s[DRAINS] / frames,
        s[FORCED] / frames,
        s[JOINED] / frames
    );
    if crate::host::joins().0 >= 2 {
        let e: Vec<f64> = JOIN_ENDS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
        let (most, most_lists) = crate::host::joins();
        tracing::info!(
            "what ended the parts prepared together, per frame: nothing more of the queue in the line {:.1}, lists not \
             translated yet {:.1}, a wait for a memory value not met {:.1}, a fence wait not met {:.1}, {most} parts \
             (VICTORY_JOIN_PARTS) {:.1}, {most_lists} lists (VICTORY_JOIN_LISTS) {:.1}, a buffer copy or a step of ours on the CPU \
             {:.1}, CPU reads of what the parts before write {:.1}, a present {:.1}, other {:.1}",
            e[END_EMPTY],
            e[END_UNTRANSLATED],
            e[END_VALUE],
            e[END_FENCE],
            e[END_PARTS],
            e[END_LISTS],
            e[END_CPU_STEP],
            e[END_READS],
            e[END_PRESENT],
            e[END_OTHER],
        );
        let b: Vec<f64> = BORROW.iter().map(|s| s.swap(0, Relaxed) as f64).collect();
        let stops: Vec<f64> = BORROW_STOPS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
        tracing::info!(
            "waits for memory values that ended a pass, per frame: {:.1}; of them written by another queue's part already in \
             the line {:.1} ({:.1} of its entries up to it on average); taken along after those entries (VICTORY_JOIN_BORROW=1) \
             {:.1}, stopped {:.1} (by a wait not met {:.1}, a fence {:.1}, {most} parts {:.1}, {most_lists} lists {:.1}, a step \
             on the CPU {:.1}, CPU reads {:.1})",
            b[B_SEEN] / frames,
            b[B_FOUND] / frames,
            b[B_ENTRIES] / b[B_FOUND].max(1.0),
            b[B_TAKEN] / frames,
            b[B_STOPPED] / frames,
            stops[END_VALUE],
            stops[END_FENCE],
            stops[END_PARTS],
            stops[END_LISTS],
            stops[END_CPU_STEP],
            stops[END_READS],
        );
        let r = crate::host::join_reads_take().map(|n| n as f64 / frames);
        tracing::info!(
            "parts not prepared with those before them for a step of theirs on the CPU that reads what those write, per frame, \
             by the step: a fill of upload memory {:.1}, a texture's upload {:.1}, a buffer copy {:.1}, a copy at its place \
             {:.1}, what a copy at its place writes {:.1}",
            r[0],
            r[1],
            r[2],
            r[3],
            r[4]
        );
    }
    let stood: Vec<f64> = STOOD.iter().map(|s| s.swap(0, Relaxed) as f64 / 1000.0 / frames).collect();
    tracing::info!(
        "the line's thread stood with nothing free to run, per frame: {:.1} ms with nothing in the line (the title had not \
         submitted), {:.1} ms at lists not yet translated (VICTORY_THIN), {:.1} ms at a queue's fence, {:.1} ms at a value in \
         memory, {:.1} ms at something else",
        stood[STOOD_EMPTY],
        stood[STOOD_LISTS],
        stood[STOOD_FENCE],
        stood[STOOD_VALUE],
        stood[STOOD_OTHER]
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    type Log = Arc<Mutex<Vec<String>>>;

    /// A job of a test: what it stands at, and what it does.
    enum T {
        /// Stands until the fence has the value.
        Wait(usize, u64),
        Run(&'static str, Log),
        /// Runs once the gate is open: a submission that takes long.
        Slow(&'static str, Log, Arc<(Mutex<bool>, Condvar)>),
        Signal(usize, u64, Log),
        Present(&'static str, Log),
        /// Takes others of its kind, waits that are met, and signals along.
        Group(Vec<&'static str>, Log, Vec<(usize, u64)>),
        /// A wait for a memory value: met in a group that has a part of that
        /// name (it writes it); free to go alone otherwise.
        Value(&'static str),
        /// Stands for a group of that name; the line it is in.
        Folded(&'static str, Log, Arc<Lane<T>>),
    }

    impl Work for T {
        type Ask = (usize, u64);
        fn ask(&self) -> Option<(usize, u64)> {
            match self {
                &T::Wait(fence, value) => Some((fence, value)),
                _ => None,
            }
        }
        fn met(ask: &(usize, u64)) -> bool {
            crate::fence::completed(ask.0 as This) >= ask.1
        }
        fn shows(&self) -> bool {
            matches!(self, T::Present(..))
        }
        fn runs(&self) -> bool {
            matches!(self, T::Run(..) | T::Slow(..) | T::Group(..) | T::Folded(..))
        }
        fn folded(&self) -> bool {
            matches!(self, T::Folded(..))
        }
        fn unfold(self) -> Vec<T> {
            match self {
                T::Folded(name, log, _) => vec![T::Group(vec![name], log, Vec::new())],
                other => vec![other],
            }
        }
        fn before_unfold(&self) {
            if let T::Folded(name, log, lane) = self {
                let free = lane.state.try_lock().is_ok();
                log.lock().unwrap().push(format!("{name} {}", if free { "free" } else { "under the line's lock" }));
            }
        }
        fn take_along(&mut self, next: T) -> Result<bool, T> {
            let T::Group(names, _, signals) = self else {
                return Err(next);
            };
            match next {
                T::Group(more, ..) if names.len() < 3 => {
                    names.extend(more);
                    Ok(true)
                }
                T::Wait(f, v) if crate::fence::completed(f as This) >= v || signals.contains(&(f, v)) => Ok(false),
                T::Signal(f, v, _) => {
                    signals.push((f, v));
                    Ok(false)
                }
                T::Value(label) if names.contains(&label) => Ok(false),
                other => Err(other),
            }
        }
        fn borrows(&self) -> bool {
            matches!(self, T::Value(_))
        }
        fn meets(&self, wait: &T) -> bool {
            matches!((self, wait), (T::Group(names, ..), T::Value(label)) if names.contains(label))
        }
        fn borrow_on() -> bool {
            BORROW_HERE.get()
        }
        fn borrow_seen(queue: usize, _wait: &T, writer: Option<(usize, usize)>) {
            SEEN.with(|s| s.borrow_mut().push((queue, writer)));
        }
        fn borrow_done(taken: bool) {
            DONE.with(|d| d.borrow_mut().push(taken));
        }
        fn go(self, forced: bool) {
            match self {
                T::Value(_) | T::Folded(..) => {}
                T::Wait(..) => {
                    if forced {
                        FORCED_HERE.with(|f| f.set(f.get() + 1));
                    }
                }
                T::Run(name, log) | T::Present(name, log) => log.lock().unwrap().push(name.into()),
                T::Slow(name, log, gate) => {
                    let mut open = gate.0.lock().unwrap();
                    while !*open {
                        open = gate.1.wait(open).unwrap();
                    }
                    log.lock().unwrap().push(name.into());
                }
                T::Signal(fence, value, log) => {
                    log.lock().unwrap().push(format!("signal {value}"));
                    crate::fence::set(fence as This, value);
                }
                T::Group(names, log, signals) => {
                    log.lock().unwrap().push(names.join("+"));
                    for (fence, value) in signals {
                        crate::fence::set(fence as This, value);
                    }
                }
            }
        }
        fn mark_now() -> u64 {
            NOW.get()
        }
        fn mark_later() -> u64 {
            LATER.get()
        }
        fn marked(&mut self, mark: u64) {
            let name = match self {
                T::Run(name, _) | T::Slow(name, ..) => name.to_string(),
                T::Group(names, ..) => names.join("+"),
                _ => "?".into(),
            };
            MARKS.with(|m| m.borrow_mut().push((name, mark)));
        }
        fn prep_wait_passed(queue: usize) {
            PREP_FLOORS.with(|p| p.borrow_mut().push(queue));
        }
    }

    thread_local! {
        static FORCED_HERE: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        /// What [`Work::mark_now`] and [`Work::mark_later`] give in a test.
        static NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static LATER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        /// The marks submissions were done with, by name.
        static MARKS: std::cell::RefCell<Vec<(String, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        /// Queues that passed a `raises()` wait (`Work::prep_wait_passed`).
        static PREP_FLOORS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
        /// [`Work::borrow_on`] in a test, and what the line said of the
        /// waits that ended a taking along and of the borrowings.
        static BORROW_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static SEEN: std::cell::RefCell<Vec<(usize, Option<(usize, usize)>)>> = const { std::cell::RefCell::new(Vec::new()) };
        static DONE: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// What is prepared ahead is waited for before its parts take its place,
    /// alone in the line or behind a submission that takes it along, and not
    /// under the line's lock: what that waits for may wait for a thread that
    /// wants it.
    #[test]
    fn who_waits_for_a_folded_one_does_not_hold_the_line() {
        let log: Log = Default::default();
        let lane = Arc::new(Lane::new());
        lane.push(1, [T::Folded("a", log.clone(), lane.clone()), T::Folded("b", log.clone(), lane.clone())]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["a free", "b free", "a+b"]);
    }

    /// A wait for a memory value that ends a taking along: the line finds
    /// the other queue's part that writes it, and with the switch takes that
    /// queue's entries along up to it, then the wait and what follows; the
    /// other queue's order is kept, a frame's present is not passed, and
    /// what cannot be taken stays at its place.
    #[test]
    fn a_wait_takes_in_the_other_queues_part_that_writes_it() {
        let log: Log = Default::default();
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        let fill = |lane: &Lane<T>| {
            lane.push(1, [part("a"), T::Value("wX"), part("b")]);
            lane.push(2, [part("c"), part("wX"), part("d")]);
        };
        // Without the switch: said, not taken.
        BORROW_HERE.set(false);
        let lane = Lane::new();
        fill(&lane);
        look(&lane);
        assert_eq!(SEEN.take(), [(1, Some((2, 2)))]);
        assert!(DONE.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c+wX+d"]);
        log.lock().unwrap().clear();
        // With it: the other queue's entries up to the writer, the wait, then
        // the rest of the queue (three parts at most in a group here).
        BORROW_HERE.set(true);
        let lane = Lane::new();
        fill(&lane);
        look(&lane);
        assert_eq!(SEEN.take(), [(1, Some((2, 2)))]);
        assert_eq!(DONE.take(), [true]);
        assert_eq!(*log.lock().unwrap(), ["a+c+wX", "b", "d"]);
        let state = lane.lock();
        assert_eq!((state.runs, state.items.len()), (0, 0));
        drop(state);
        log.lock().unwrap().clear();
        // Nothing writes it: said, and the queue goes on alone.
        let lane = Lane::new();
        lane.push(1, [part("a"), T::Value("wY"), part("b")]);
        lane.push(2, [part("c")]);
        look(&lane);
        assert_eq!(SEEN.take(), [(1, None)]);
        assert!(DONE.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c"]);
        log.lock().unwrap().clear();
        // The writer is behind a present: not looked at.
        let lane = Lane::new();
        lane.push(1, [part("a"), T::Value("wX"), part("b")]);
        lane.push(2, [T::Present("present", log.clone()), part("wX")]);
        look(&lane);
        assert_eq!(SEEN.take(), [(1, None)]);
        assert_eq!(*log.lock().unwrap(), ["a", "b", "present", "wX"]);
        log.lock().unwrap().clear();
        // The other queue stands at a fence before the writer: taking stops
        // there, the wait is not taken, every entry stays at its place.
        let f = fence();
        let lane = Lane::new();
        lane.push(1, [part("a"), T::Value("wX"), part("b")]);
        lane.push(2, [T::Wait(f, 9), part("wX")]);
        let limit = lane.lock().next;
        lane.look(limit);
        assert_eq!(SEEN.take(), [(1, Some((2, 2)))]);
        assert_eq!(DONE.take(), [false]);
        assert_eq!(*log.lock().unwrap(), ["a", "b"]);
        crate::fence::set(f as This, 9);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["a", "b", "wX"]);
        let state = lane.lock();
        assert_eq!((state.runs, state.items.len()), (0, 0));
        drop(state);
        log.lock().unwrap().clear();
        // Taken part way (the group is full before the writer): what was
        // taken stays taken, the rest at its place, in the queue's order.
        let lane = Lane::new();
        lane.push(1, [part("a"), part("a2"), T::Value("wX"), part("b")]);
        lane.push(2, [part("c"), part("wX")]);
        look(&lane);
        assert_eq!(DONE.take(), [false]);
        SEEN.take();
        assert_eq!(*log.lock().unwrap(), ["a+a2+c", "b", "wX"]);
        BORROW_HERE.set(false);
    }

    /// Renderer port #7: a submission is done with the mark taken when it
    /// was put in the line, or, behind a wait of its queue, at least the one
    /// taken when that wait went (what is behind a wait may be written only
    /// before it is met); one taken along with others, the highest of all.
    #[test]
    fn a_submission_needs_what_was_written_before_it_and_its_queues_waits() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        NOW.set(5);
        lane.push(1, [run("a")]);
        NOW.set(6);
        lane.push(1, [T::Wait(f, 1), run("b")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("a".to_string(), 5)], "b stands at its wait");
        // The wait is met later; what b reads may have been written just
        // before that.
        LATER.set(9);
        crate::fence::set(f as This, 1);
        look(&lane);
        assert_eq!(MARKS.take(), [("b".to_string(), 9)]);
        // Another queue went past no wait; this one did, for good.
        NOW.set(7);
        lane.push(2, [run("c")]);
        NOW.set(3);
        lane.push(1, [run("d")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("c".to_string(), 7), ("d".to_string(), 9)]);
        // Taken along: a met wait between two parts raises them both.
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        NOW.set(10);
        LATER.set(12);
        lane.push(3, [part("x"), T::Wait(f, 1), part("y")]);
        look(&lane);
        assert_eq!(MARKS.take(), [("x+y".to_string(), 12)]);
        // A present is no submission: it is told no mark.
        lane.push(3, [T::Present("present", log.clone())]);
        look(&lane);
        assert!(MARKS.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c", "d", "x+y", "present"]);
    }

    fn fence() -> usize {
        let mut f = std::ptr::null();
        assert_eq!(crate::fence::create(std::ptr::null(), 0, 0, &crate::fence::FENCE_IIDS[0], &mut f), super::super::S_OK);
        f as usize
    }

    fn value(f: usize) -> u64 {
        crate::fence::completed(f as This)
    }

    fn look(lane: &Lane<T>) {
        let limit = lane.lock().next;
        lane.look(limit);
    }

    /// A queue's order is kept, a wait for another queue's signal holds only
    /// what is behind it on its own queue, and the oldest goes first.
    #[test]
    fn queues_keep_their_order_and_wait_for_each_others_fences() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        // The compute queue waits for what the graphics queue signals later.
        lane.push(2, [T::Wait(f, 1), run("compute")]);
        lane.push(1, [run("draw 1")]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("the queue is not empty"));
        lane.push(1, [run("draw 2")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw 1", "signal 1", "compute", "draw 2"]);
        assert_eq!(value(f), 1);
        // Nothing in the line: a signal is at once.
        let mut done = false;
        lane.push_behind(1, false, T::Signal(f, 2, log.clone()), || done = true);
        assert!(done);
    }

    /// A submission takes what follows it in its queue along, up to what it
    /// cannot take, which stays at its place; the counts come out even.
    #[test]
    fn submissions_take_those_behind_them_along() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let part = |name| T::Group(vec![name], log.clone(), Vec::new());
        lane.push(1, [part("a"), T::Wait(f, 0), part("b")]);
        lane.push(2, [part("other queue"), T::Wait(f, 1), part("behind a's signal")]);
        lane.push(1, [T::Signal(f, 1, log.clone()), T::Wait(f, 1), part("c"), part("d")]);
        lane.push(1, [T::Wait(f, 9), part("held"), T::Present("present", log.clone()), part("next frame")]);
        // What came after the look was asked for is not touched.
        let limit = lane.lock().next;
        lane.push(1, [part("later")]);
        lane.look(limit);
        assert_eq!(
            *log.lock().unwrap(),
            ["a+b+c", "other queue+behind a's signal", "d", "held", "present", "next frame"],
            "{:?}",
            lane.lock().items.len()
        );
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "later");
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    /// A wait that nothing meets holds its queue until a present, which
    /// comes behind everything given before it and before what comes after.
    #[test]
    fn a_present_goes_behind_everything_before_it_met_or_not() {
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        lane.push(2, [T::Wait(f, 9), run("held")]);
        lane.push(1, [run("draw")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw"], "the wait holds its queue and no other");
        lane.push(1, [T::Present("present", log.clone())]);
        lane.push(1, [run("next frame")]);
        lane.push(2, [T::Wait(f, 10), run("held again")]);
        look(&lane);
        assert_eq!(*log.lock().unwrap(), ["draw", "held", "present", "next frame"]);
        assert_eq!(FORCED_HERE.get(), 1);
        // The second wait is met by a signal of the CPU.
        crate::fence::set(f as This, 10);
        look(&lane);
        assert_eq!(log.lock().unwrap().last().unwrap(), "held again");
        assert_eq!(FORCED_HERE.get(), 1);
        let state = lane.lock();
        assert_eq!((state.presents, state.runs, state.items.len()), (0, 0, 0));
    }

    /// With the thread: a fence behind a submission is not reached before the
    /// submission has been done, presents hold the title back a frame later,
    /// and a drain comes back when everything was done.
    #[test]
    fn the_title_goes_on_and_is_told_in_order() {
        let lane: &'static Lane<T> = Box::leak(Box::new(Lane::new()));
        std::thread::spawn(|| lane.serve());
        let log: Log = Default::default();
        let f = fence();
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        lane.push(1, [T::Slow("slow", log.clone(), gate.clone())]);
        lane.push_behind(1, false, T::Signal(f, 1, log.clone()), || panic!("behind the submission"));
        lane.push(1, [T::Present("present 1", log.clone())]);
        // One present may be in the line: this returns with it there.
        lane.wait_presents(1);
        assert_eq!(value(f), 0);
        assert!(log.lock().unwrap().is_empty());
        // A fence behind a submission being done (no longer in the line).
        while lane.lock().running.is_none() {
            std::thread::yield_now();
        }
        lane.push(1, [T::Run("second", log.clone())]);
        lane.push(1, [T::Present("present 2", log.clone())]);
        let opener = {
            let gate = gate.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                *gate.0.lock().unwrap() = true;
                gate.1.notify_all();
            })
        };
        lane.wait_presents(1);
        assert!(value(f) == 1, "the first frame was done");
        lane.drain();
        assert_eq!(*log.lock().unwrap(), ["slow", "signal 1", "present 1", "second", "present 2"]);
        opener.join().unwrap();
        // A wait the CPU meets without telling anybody; a drain does not
        // stand at it.
        lane.push(1, [T::Wait(f, 5), T::Run("after the wait", log.clone())]);
        lane.drain();
        assert_eq!(log.lock().unwrap().len(), 5);
        lane.wait_runs(0);
        crate::fence::set(f as This, 5);
        while log.lock().unwrap().len() < 6 {
            std::thread::yield_now();
        }
    }

    /// R2 wait-floor and `has_wait`: a queued wait is visible per queue, and
    /// passing a `raises()` wait notifies `prep_wait_passed` for that queue alone.
    #[test]
    fn r2_wait_floor_raises_per_queue_and_has_wait_tracks_queued_waits() {
        PREP_FLOORS.take();
        let lane = Lane::new();
        let log: Log = Default::default();
        let f = fence();
        let run = |name| T::Run(name, log.clone());
        assert!(!lane.has_wait(1));
        lane.push(1, [T::Wait(f, 1), run("behind_wait")]);
        lane.push(2, [run("other_queue")]);
        assert!(lane.has_wait(1));
        assert!(!lane.has_wait(2));
        look(&lane);
        assert!(lane.has_wait(1), "wait is still unmet");
        assert!(PREP_FLOORS.take().is_empty());
        assert_eq!(*log.lock().unwrap(), ["other_queue"]);

        crate::fence::set(f as This, 1);
        look(&lane);
        assert!(!lane.has_wait(1));
        assert_eq!(PREP_FLOORS.take(), [1]);
        assert_eq!(*log.lock().unwrap(), ["other_queue", "behind_wait"]);
    }
}
