//! The pass over the textures shaders pick from the heap
//! (`State::heap_textures`) ahead of the lists, on a thread of ours
//! (`VICTORY_HEAP_PASS_AHEAD=1`; off by default; `crate::asked!`, so
//! `VICTORY_AB` can flip it while the title runs).
//!
//! The pass runs inside a list call on one of the title's recording threads,
//! which are links of the frame's chain of waits: early in a frame
//! (`State::early_textures`) and at the first list with a shader that picks
//! buffers by index (`State::heap_buffers`). At the test spot (run
//! check-slowcalls-20261202-043137) that was "the early texture pass 1.86 ms",
//! "the heap pass 2.18 ms", 4.03 ms a frame in two calls, some 800 slots in
//! all, of which the slot outcomes line gives: the host's own textures 417
//! (0.24 ms), views of no texture 71 (0.36 ms), the same bytes as the host
//! copy 65 (1.02 ms: the texture's memory read whole and hashed,
//! `texture::unchanged`), unchanged at a look again 42 (0.21 ms), read through
//! tables 149 (1.10 ms) and staged 2 (0.74 ms). Only the last two record into
//! the list; the rest end with nothing for it.
//!
//! With the switch, each round of the heaps' records (`descriptor::sync_heaps`,
//! every few milliseconds while the title records and at its submissions, when
//! the slots it wrote become due) wakes `victory-heap-ahead`, which runs the
//! pass over the slots due then without a list (`State::heap_textures_in`
//! with none). What ends without a list is done there and told to the queue as
//! a run in a list would have done it at that moment. A slot whose way needs a
//! list, or uploads anything, is left as it is, still due, for the next run in
//! a list, which does all of it as before: an upload recorded into the list
//! (read through tables, staged) or sent on the copy queue ahead of the lists
//! (`VICTORY_UPLOAD_AHEAD`), a slot shown after an upload or flipped at it, a
//! look again that found the texture changed (left before anything is noted of
//! the change), the card without room (smaller levels made, slots held), a
//! slot past the host heap. Each run in a list stops the run ahead after its
//! slot and waits for it (at most [`WAIT`]), then takes what is due; no run
//! ahead begins while one in a list runs. So the list call is left the slots
//! that need it and those that became due since the last run ahead.
//!
//! Why nothing is stale or out of order:
//! - Nothing is uploaded or sent ahead of the lists, and no staging memory
//!   taken. Uploads are recorded only by runs in lists, into the lists they
//!   went into without the switch, and their bytes are read from title memory
//!   at the list's submission (`Step::Texture`), as before: a texture is
//!   uploaded before a list that samples it runs on the card as it was, and
//!   what the title writes up to its submission is in the upload. A bake's run
//!   (`State::early_textures`) still takes and uploads what it needs; what a
//!   run ahead told of a slot is what a run in a list before the bake would
//!   have told.
//! - Ahead of the lists nothing changes what a host slot shows before the
//!   slot's way is known to need no list: its view is read
//!   (`descriptor::view`), not made, and made (`HostHeap::mirror`) only where
//!   a run in a list would have made it and ended with nothing for the list.
//!   A slot left to a list keeps what it showed until that run makes it.
//! - An outcome told ahead is the one a run in a list would have told had it
//!   run then. Runs already overlap on several threads (the early run, the
//!   frame's own, a bake's), and the queue drops what is told of a write it no
//!   longer holds: a slot the title writes again meanwhile is due again under
//!   its new write, and the next run takes it.
//! - The looks at title memory (a look again's journal or fingerprint, the
//!   whole-texture compare of the same bytes) are made up to some milliseconds
//!   earlier than a run in a list made them. A write after such a look is
//!   found as one after a run in a list is, which never saw the writes between
//!   it and the submission: the mark and print taken at the look
//!   (`recheck_journal::noted`, `RECHECK_FRAMES`) make the next look again
//!   find it, and the runtime's own writes and mappings make the slot due
//!   again (`HostHeap::texture_slots_remapped`, at each run in a list).
//! - What a run in a list does before its slots (the slots made due by the
//!   runtime's mappings, the held ones given room, levels grown, the census,
//!   the card accounting) and the time caps of the frame's runs
//!   (`VICTORY_TEXSPK_PASS_MS`, a bake's budget) are left to the runs in
//!   lists: they run as often as before.
//!
//! What it costs: a run ahead takes the queue's lock to find what is due (a
//! look at every queued slot, which the recording threads take for every slot
//! they note), at most every [`GAP`], and none while more than
//! [`QUEUED_AT_MOST`] slots are queued (a scene's first backlog). A slot left
//! to a list is looked at twice (ahead, then in the list), but only once
//! ahead between two runs in lists.
//!
//! Diagnostics builds count on a frame line ("the pass over textures picked by
//! index ahead of the lists per frame"): runs ahead, their time, slots taken,
//! left to a list and passed over as left before; the runs in lists, their
//! time and slots; the time those waited for the run ahead to stop. The slot
//! outcomes line gets a second line of its own for the runs ahead.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// `VICTORY_HEAP_PASS_AHEAD=1`.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_HEAP_PASS_AHEAD")
}

/// The longest one run ahead takes (some 800 slots took 3.7 ms in lists at
/// the test spot); a run in a list stops it sooner. It holds the heaps' list
/// for reading meanwhile (`descriptor::with_heap`), which a heap made or let
/// go waits for, as for the heap's buffer pass beside the lists.
pub(super) const SPAN: Duration = Duration::from_millis(8);
/// The least time from the end of a run ahead to the start of the next.
const GAP: Duration = Duration::from_millis(4);
/// The longest a run in a list waits for the run ahead to stop (it stops
/// after the slot it is at, some microseconds); past it both run, as runs on
/// two recording threads may.
const WAIT: Duration = Duration::from_millis(1);
/// Queued slots (at the last run in a list) past which nothing runs ahead.
const QUEUED_AT_MOST: u64 = 16_384;
/// Slots left to a list that the thread ahead remembers at most.
const LEFT_AT_MOST: usize = 1 << 16;

/// The title heap the last run in a list worked on (its address; 0: none).
static HEAP: AtomicUsize = AtomicUsize::new(0);
/// Set by a run in a list: the run ahead stops after its slot.
static STOP: AtomicBool = AtomicBool::new(false);
/// Runs in lists begun: the slots left to them are forgotten ahead.
static RUNS_IN_LISTS: AtomicU64 = AtomicU64::new(0);

/// Whose turn it is.
struct Turns {
    /// A run ahead is under way.
    running: bool,
    /// Runs in lists under way.
    in_lists: u32,
    /// A round of the heaps' records ended since the thread last looked.
    woken: bool,
}

static TURNS: Mutex<Turns> = Mutex::new(Turns { running: false, in_lists: 0, woken: false });
static TURN: Condvar = Condvar::new();
/// Whether `victory-heap-ahead` was made (asked at the first wake with the
/// switch on).
static THREAD: OnceLock<bool> = OnceLock::new();

fn turns() -> MutexGuard<'static, Turns> {
    TURNS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Since the last frame line: runs ahead, their nanoseconds, those stopped
/// by a run in a list, slots they took, left to a list, passed over as left
/// before; runs in lists (with the thread made), their nanoseconds, slots
/// they took, those that waited for a run ahead, nanoseconds waited, waits
/// given up after [`WAIT`].
#[cfg(feature = "diagnostics")]
static STATS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
#[cfg(feature = "diagnostics")]
const RUNS: usize = 0;
#[cfg(feature = "diagnostics")]
const RUN_NS: usize = 1;
#[cfg(feature = "diagnostics")]
const STOPPED: usize = 2;
#[cfg(feature = "diagnostics")]
const TAKEN: usize = 3;
#[cfg(feature = "diagnostics")]
const LEFT: usize = 4;
#[cfg(feature = "diagnostics")]
const PASSED_OVER: usize = 5;
#[cfg(feature = "diagnostics")]
const LIST_RUNS: usize = 6;
#[cfg(feature = "diagnostics")]
const LIST_NS: usize = 7;
#[cfg(feature = "diagnostics")]
const LIST_TAKEN: usize = 8;
#[cfg(feature = "diagnostics")]
const WAITS: usize = 9;
#[cfg(feature = "diagnostics")]
const WAIT_NS: usize = 10;
#[cfg(feature = "diagnostics")]
const GAVE_UP: usize = 11;

#[cfg(feature = "diagnostics")]
fn count(what: usize, n: u64) {
    STATS[what].fetch_add(n, Ordering::Relaxed);
}

thread_local! {
    /// On the thread ahead: the slots (slot, write) left to a run in a list,
    /// and [`RUNS_IN_LISTS`] when they were left.
    static LEFT_SLOTS: std::cell::RefCell<(u64, std::collections::HashSet<(u32, u64)>)> =
        std::cell::RefCell::new((0, std::collections::HashSet::new()));
}

/// A round of the heaps' records is over: with the switch on, the thread
/// ahead (made at the first) runs the pass over what is due now. Nothing
/// waits for it here.
pub(crate) fn wake() {
    if !on() || HEAP.load(Ordering::Relaxed) == 0 {
        return;
    }
    if !*THREAD.get_or_init(start) {
        return;
    }
    turns().woken = true;
    TURN.notify_all();
}

fn start() -> bool {
    match std::thread::Builder::new().name("victory-heap-ahead".into()).spawn(work) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "no thread for the texture pass ahead of the lists: it stays in the lists");
            false
        }
    }
}

fn work() {
    crate::cores::keep_many_on_fast_cores("victory-heap-ahead");
    let mut last: Option<Instant> = None;
    loop {
        {
            let mut turns = turns();
            while !turns.woken {
                turns = TURN.wait(turns).unwrap_or_else(|e| e.into_inner());
            }
            turns.woken = false;
        }
        if let Some(gap) = last.and_then(|at| GAP.checked_sub(at.elapsed())) {
            std::thread::sleep(gap);
        }
        let at = HEAP.load(Ordering::Relaxed);
        if !on() || at == 0 || super::HEAP_TEXTURES_QUEUE[0].load(Ordering::Relaxed) > QUEUED_AT_MOST {
            continue;
        }
        {
            let mut turns = turns();
            if turns.in_lists > 0 {
                continue;
            }
            turns.running = true;
            STOP.store(false, Ordering::Relaxed);
        }
        // A run in a list may wait for this one (`VICTORY_HELPER_PRIORITY`).
        crate::cores::helper_priority_now();
        forget_left();
        #[cfg(feature = "diagnostics")]
        let began = Instant::now();
        // (However it ends, the runs in lists go on.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ahead = crate::timeline::span("beside: the texture pass ahead of the lists");
            crate::descriptor::with_heap(at, |heap| {
                if let Some(host) = heap.host() {
                    super::State::heap_textures_in(None, heap, host);
                }
            })
        }));
        #[cfg(feature = "diagnostics")]
        {
            count(RUNS, 1);
            count(RUN_NS, began.elapsed().as_nanos() as u64);
            if STOP.load(Ordering::Relaxed) {
                count(STOPPED, 1);
            }
        }
        last = Some(Instant::now());
        turns().running = false;
        TURN.notify_all();
    }
}

/// Ahead: the slots left before the last run in a list began are forgotten
/// (that run took them).
fn forget_left() {
    let runs = RUNS_IN_LISTS.load(Ordering::Relaxed);
    LEFT_SLOTS.with_borrow_mut(|(seen, left)| {
        if *seen != runs {
            *seen = runs;
            left.clear();
        }
    });
}

/// Ahead: whether the run ahead is to stop (a run in a list waits).
pub(super) fn stopped() -> bool {
    STOP.load(Ordering::Relaxed)
}

/// Ahead: whether slot `index` as handed out with `write` was left to a run
/// in a list by an earlier run ahead (it is passed over).
pub(super) fn left_before(index: u32, write: u64) -> bool {
    let left = LEFT_SLOTS.with_borrow(|(_, left)| left.contains(&(index, write)));
    #[cfg(feature = "diagnostics")]
    if left {
        count(PASSED_OVER, 1);
    }
    left
}

/// Ahead: slot `index` (handed out with `write`) needs a list; it stays due,
/// untold, for the next run in a list.
pub(super) fn leave(index: u32, write: u64) {
    LEFT_SLOTS.with_borrow_mut(|(_, left)| {
        if left.len() < LEFT_AT_MOST {
            left.insert((index, write));
        }
    });
    #[cfg(feature = "diagnostics")]
    count(LEFT, 1);
}

/// Ahead: the run took `n` slots from the queue.
pub(super) fn took(_n: usize) {
    #[cfg(feature = "diagnostics")]
    count(TAKEN, _n as u64);
}

/// A run of the pass in a list, from after the run ahead stopped (or
/// [`WAIT`] passed) until it ends; nothing runs ahead meanwhile.
pub(super) struct ListRun {
    /// Counted in [`Turns::in_lists`] (the thread ahead was made).
    counted: bool,
    #[cfg(feature = "diagnostics")]
    began: Instant,
    #[cfg(feature = "diagnostics")]
    taken: u64,
}

impl ListRun {
    /// A run in a list over the title heap `heap` begins.
    pub(super) fn begin(heap: &crate::descriptor::Heap) -> ListRun {
        if on() {
            HEAP.store(std::ptr::from_ref(heap) as usize, Ordering::Relaxed);
        }
        // (Never made: nothing ran ahead; else also with the switch turned
        // off since, for a run ahead may still be under way.)
        let counted = THREAD.get().is_some_and(|&made| made);
        if counted {
            RUNS_IN_LISTS.fetch_add(1, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            let asked = Instant::now();
            let mut turns = turns();
            turns.in_lists += 1;
            if turns.running {
                STOP.store(true, Ordering::Relaxed);
                let (back, _waited) =
                    TURN.wait_timeout_while(turns, WAIT, |t| t.running).unwrap_or_else(|e| e.into_inner());
                turns = back;
                #[cfg(feature = "diagnostics")]
                {
                    count(WAITS, 1);
                    count(WAIT_NS, asked.elapsed().as_nanos() as u64);
                    if _waited.timed_out() {
                        count(GAVE_UP, 1);
                    }
                }
            }
            drop(turns);
        }
        ListRun {
            counted,
            #[cfg(feature = "diagnostics")]
            began: Instant::now(),
            #[cfg(feature = "diagnostics")]
            taken: 0,
        }
    }

    /// The run took `n` slots from the queue.
    pub(super) fn took(&mut self, _n: usize) {
        #[cfg(feature = "diagnostics")]
        {
            self.taken = _n as u64;
        }
    }
}

impl Drop for ListRun {
    fn drop(&mut self) {
        if !self.counted {
            return;
        }
        {
            let mut turns = turns();
            turns.in_lists = turns.in_lists.saturating_sub(1);
        }
        #[cfg(feature = "diagnostics")]
        {
            count(LIST_RUNS, 1);
            count(LIST_NS, self.began.elapsed().as_nanos() as u64);
            count(LIST_TAKEN, self.taken);
        }
    }
}

/// For the frame line, with the switch on or anything counted.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let s: [f64; 12] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1e-9));
    if !on() && s.iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(
        "the pass over textures picked by index ahead of the lists per frame (VICTORY_HEAP_PASS_AHEAD is {}): {:.1} runs on \
         victory-heap-ahead, {:.2} ms, {:.2} of them stopped by a run in a list; {:.1} slots taken, {:.1} left to a run in a \
         list, {:.1} passed over as left before; the runs in lists: {:.1}, {:.2} ms, {:.1} slots taken; {:.2} of them waited \
         for the run ahead to stop, {:.3} ms, {:.2} gave up after {} ms",
        if on() { "on" } else { "off" },
        s[RUNS],
        s[RUN_NS] / 1e6,
        s[STOPPED],
        s[TAKEN],
        s[LEFT],
        s[PASSED_OVER],
        s[LIST_RUNS],
        s[LIST_NS] / 1e6,
        s[LIST_TAKEN],
        s[WAITS],
        s[WAIT_NS] / 1e6,
        s[GAVE_UP],
        WAIT.as_millis(),
    );
}
