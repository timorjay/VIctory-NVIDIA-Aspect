//! A submission sent ahead goes to the card from a thread of ours
//! (`VICTORY_SEND_THREAD=1`; off by default; also by `VICTORY_AB`), and the
//! submitting thread goes on to the next one.
//!
//! The tail of a late submission (its `ExecuteCommandLists` calls, the
//! compare, the fence's `Signal`, the card clock's signal) cost the
//! submitting thread 1.9-2.2 ms a frame (run of 2026-11-28). El1xr moved it
//! to a thread of its own (kylepelham/El1xr a8c53e9740, "exec_submit 1.56 ->
//! 0.11 ms"); crbns/victory-tapin d86d0ebb found that the present must wait
//! for that thread first (the device was lost in 5 of 5 starts without the
//! wait, in 0 of 46 runs with it).
//!
//! The rule here is the same as theirs: every other use of the host's
//! drawing queue calls [`drain`] first, which returns when every submission
//! handed over is on the queue. Those uses are the card copies' sync list,
//! the waited copy-back and the waited submission, the relay's fetch on the
//! drawing queue, tile mappings, the up-copy check, `ResizeBuffers` and the
//! present. A fence value is reserved under the submission lock, and the
//! jobs are run in the order they were handed over, so the fence's signals
//! stand on the queue in the order of their values. Everything that waits
//! for a submission waits for its fence value (`SetEventOnCompletion`), which
//! works for a value not signalled yet.
//!
//! A failed `Signal`, or a panic on the thread, ends the run (`fail`): a value
//! never signalled would leave its waiters waiting for ever. With the switch
//! off, a job is run at once on the caller's thread, after [`drain`]: a job
//! never overtakes one handed over while it was on (`VICTORY_AB`).
//!
//! With `VICTORY_CARD_RECORD_SEND` ([`card_rec`]) the thread also records
//! lists of ours: a [`Job::Card`] records and sends the sync list of copies
//! in the card's memory, handed over ahead of its submission's [`Lists`],
//! and a [`Lists`] may carry its compare, recorded before its calls.
//!
//! With `VICTORY_SUBMIT_SPLIT` ([`off_line`]) a [`Lists`] also carries the
//! wait for its round of the heaps' records and the slots that wait for
//! textures, done before its calls.
//!
//! Research 2026-11-28, `docs/cpu-research.md`. Not run in the title yet.

use super::*;
use std::collections::VecDeque;
use std::sync::Condvar;
use std::sync::atomic::AtomicU64;

/// A late submission's calls on the drawing queue.
pub(super) struct Lists {
    /// One `ExecuteCommandLists` each, in order (the parts, then the
    /// compare).
    pub(super) calls: Vec<Vec<Option<ID3D12CommandList>>>,
    /// The host fence's value signalled behind them.
    pub(super) value: u64,
    /// The compare among `calls`, to be recorded before they go to the
    /// queue ([`card_rec`]).
    pub(super) record: Option<card_rec::CheckList>,
    /// The heaps' records the lists wait for, and the slots that wait for
    /// textures, done before the calls (`VICTORY_SUBMIT_SPLIT`, [`off_line`]);
    /// `None`: done by the submitting thread before it handed the lists over.
    pub(super) heaps: Option<off_line::Heaps>,
    /// The slots its steps done on the card fill, made after the heaps'
    /// records and before the calls (`VICTORY_OFF_LINE`, [`off_line`]).
    pub(super) slots: Option<off_line::Slots>,
    /// Preludes among `calls` being recorded on their own thread, waited for
    /// before the calls (`VICTORY_PRELUDE_OFF_LINE`, [`prelude_line`]).
    pub(super) preludes: Vec<prelude_line::Recording>,
    /// When the sending began, and the stamp slot, for the timeline.
    #[cfg(feature = "diagnostics")]
    pub(super) sending: u64,
    #[cfg(feature = "diagnostics")]
    pub(super) stamp: Option<usize>,
}

impl Lists {
    /// Puts the lists on the queue and signals the fence behind them.
    fn run(mut self, host: &Host) {
        // What the lists read in the host heaps, first ([`off_line`]).
        if let Some(heaps) = self.heaps.take() {
            heaps.wait();
        }
        if let Some(slots) = self.slots.take() {
            slots.write();
        }
        if let Err(e) = prelude_line::wait_all(std::mem::take(&mut self.preludes)) {
            // As for the compare below.
            // SAFETY: the host's queue and fence.
            let _ = unsafe { host.queue.Signal(&host.fence, self.value) };
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        if let Some(check) = &self.record
            && let Err(e) = check.record(host)
        {
            // Nothing of the submission goes; its value is signalled all
            // the same, for whoever waits for it, and the run ends.
            // SAFETY: the host's queue and fence.
            let _ = unsafe { host.queue.Signal(&host.fence, self.value) };
            fail(format_args!("the compare of host copies in the card's memory could not be recorded ({e})"));
        }
        #[cfg(feature = "diagnostics")]
        card_time::sending(&self.calls);
        // SAFETY: closed lists; the fence is the host's.
        let signalled = unsafe {
            for call in &self.calls {
                host.queue.ExecuteCommandLists(call);
            }
            host.queue.Signal(&host.fence, self.value)
        };
        #[cfg(feature = "diagnostics")]
        crate::timeline::sent(self.sending, self.value, self.stamp);
        host.card_sent();
        if let Err(e) = signalled {
            fail(format_args!("a submission sent ahead could not be followed by a signal ({e})"));
        }
    }
}

/// [`Lists::run`] on the caller's thread, for any host.
pub(super) fn run_on(host: &Host, job: Lists) {
    job.run(host);
}

/// What the thread is handed, in order.
enum Job {
    /// A late submission's calls.
    Lists(Lists),
    /// A sync list of copies in the card's memory to record and put on the
    /// queue ([`card_rec`]).
    Card(card_rec::SyncList),
    /// The card's merge of copies in its memory, behind its plan's sync
    /// list ([`merge`]).
    Merge(merge::Job),
    /// The swap chain's `Present`, behind the present's copy
    /// ([`present_off_line`]).
    Present(Present),
}

/// A swap chain to present, by the thread ([`present_off_line`]).
struct Present(IDXGISwapChain3);

// SAFETY: DXGI's swap chain is free-threaded; while a present is handed over
// nobody else calls it ([`presented`]).
unsafe impl Send for Present {}

/// Whether the host's `Present` is made by the thread, behind the present's
/// copy, instead of by the thread that presents after a [`drain`]
/// (`VICTORY_PRESENT_OFF_LINE=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs: each present decides; only with
/// [`on`]).
///
/// Ported from Biskwit/VIctory-reloaded a82c8c6 ("perf(host): the sender
/// presents, behind its copy", GPL-3.0-or-later; `VICTORY_PRESENT_OFF_LINE`,
/// on there with its split). There the thread that presented waited for the
/// send thread at every present, 1.0-1.4 ms a frame; with this 35.9 -> 35.0
/// and 36.2 -> 35.5 ms a frame in-run over 2 launches, the title's wait at
/// presents 8.4 -> 6.65 ms (i9-12900K + RTX 4090). Here that wait is the
/// [`drain`] before `Present` (crbns/victory-tapin d86d0ebb: without the
/// present's copy on the queue first, the device was lost).
///
/// What holds (theirs, checked against this tree):
/// - The thread presents behind the copy: the copy's submission was handed
///   over first (or was waited for), and the jobs run in order.
/// - One thread at a time calls the swap chain. The thread calls only
///   `Present`; every other call (`GetCurrentBackBufferIndex`, `GetBuffer`,
///   `ResizeBuffers`) is made under the presenter's lock after every present
///   handed over is made ([`presented`], or the [`drain`] before a resize).
///   The panel and the overlay make none.
/// - The back buffer a copy is recorded into is the current one, which moves
///   at a `Present`: that same wait. So at most one present is handed over
///   and not made, and the thread that presents runs at most one present
///   ahead of where `Present` held it before.
/// - The window is windowed (no mode change at a `Present`), pumped by the
///   title's thread or by `victory-window`, neither of which waits for the
///   send thread.
/// - A `Present` that blocks (DXGI's frame latency) holds the send thread as
///   it held the presenting thread before; submissions handed over behind it
///   wait that long.
pub(crate) fn present_off_line() -> bool {
    crate::asked!("VICTORY_PRESENT_OFF_LINE")
}

/// Presents handed to the thread, and made by it.
static PRESENTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Hands `swap_chain`'s `Present` to the thread, behind everything handed
/// over before (the present's copy), with [`present_off_line`]. Whether it
/// was: if not, the caller presents, after a [`drain`].
pub(super) fn present(swap_chain: &IDXGISwapChain3) -> bool {
    if !present_off_line() || !on() || !started() {
        return false;
    }
    PRESENTS[0].fetch_add(1, Ordering::AcqRel);
    hand(Job::Present(Present(swap_chain.clone())));
    true
}

/// Before any call on the swap chain but `Present`: every present handed over
/// is made (with the jobs before it).
pub(super) fn presented() {
    if PRESENTS[0].load(Ordering::Acquire) != PRESENTS[1].load(Ordering::Acquire) {
        drain();
    }
}

/// Presents made by the thread since the start, for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn presents_made() -> u64 {
    PRESENTS[1].load(Ordering::Relaxed)
}

impl Job {
    fn run(self, host: &Host) {
        match self {
            Job::Present(present) => {
                let _presenting = crate::timeline::span("the host's Present (VICTORY_PRESENT_OFF_LINE)");
                // SAFETY: our swap chain; nobody else calls it meanwhile.
                let _ = crate::cardwait::presenting(true, || unsafe { present.0.Present(0, DXGI_PRESENT(0)) });
                PRESENTS[1].fetch_add(1, Ordering::AcqRel);
            }
            Job::Lists(job) => {
                let _sending = crate::timeline::span("sending a submission (VICTORY_SEND_THREAD)");
                job.run(host);
            }
            Job::Card(job) => {
                let _recording = crate::timeline::span("copies in the card's memory: the list (VICTORY_CARD_RECORD_SEND)");
                job.run(host);
            }
            Job::Merge(job) => {
                let _recording = crate::timeline::span("copies in the card's memory: the card's merge (VICTORY_CARD_RECORD_SEND)");
                job.run(host);
            }
        }
    }
}

/// What is handed over and not on the queue yet.
#[derive(Default)]
struct Sends {
    jobs: VecDeque<Job>,
    /// The thread is running one.
    busy: bool,
}

/// [`Sends`], the word that there is a job, and the word that all are done.
static SENDS: (Mutex<Sends>, Condvar, Condvar) =
    (Mutex::new(Sends { jobs: VecDeque::new(), busy: false }), Condvar::new(), Condvar::new());

/// Jobs handed over and not done: a [`drain`] with nothing to wait for reads
/// this alone.
static OPEN: AtomicU64 = AtomicU64::new(0);

/// Since the last frame-rate line: jobs handed to the thread, jobs run on the
/// caller's thread, [`drain`]s that waited, and their nanoseconds.
#[cfg(feature = "diagnostics")]
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`STATS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn stats() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| STATS[i].swap(0, Ordering::Relaxed))
}

/// Whether a late submission's sending is handed to the thread now.
pub(crate) fn on() -> bool {
    // The recorder hooks the queue's `ExecuteCommandLists` and takes its
    // snapshot at the call (`crate::replay::record`).
    static RECORDING: OnceLock<bool> = OnceLock::new();
    crate::asked!("VICTORY_SEND_THREAD")
        && !*RECORDING.get_or_init(|| std::env::var_os("VICTORY_RECORD").is_some_and(|v| !v.is_empty()))
}

/// Puts `job` on the host's drawing queue: by the thread with [`on`], else
/// at once (behind whatever was handed over before).
pub(super) fn send(host: &'static Host, job: Lists) {
    if !on() || !started() {
        drain();
        #[cfg(feature = "diagnostics")]
        STATS[1].fetch_add(1, Ordering::Relaxed);
        job.run(host);
        return;
    }
    #[cfg(feature = "diagnostics")]
    STATS[0].fetch_add(1, Ordering::Relaxed);
    hand(Job::Lists(job));
}

/// Records a sync list of copies in the card's memory and puts it on the
/// queue: by the thread with [`on`], ahead of whatever is handed over after
/// it, else at once (behind whatever was handed over before).
pub(super) fn send_card(host: &'static Host, job: card_rec::SyncList) {
    if !on() || !started() {
        drain();
        card_rec::counted(true);
        job.run(host);
        return;
    }
    card_rec::counted(false);
    hand(Job::Card(job));
}

/// Records the card's merge of copies in its memory and puts it on the queue,
/// as [`send_card`] does a sync list (handed over right behind it).
pub(super) fn send_merge(host: &'static Host, job: merge::Job) {
    if !on() || !started() {
        drain();
        job.run(host);
        return;
    }
    hand(Job::Merge(job));
}

/// Hands `job` to the thread.
fn hand(job: Job) {
    OPEN.fetch_add(1, Ordering::AcqRel);
    let mut sends = SENDS.0.lock().unwrap_or_else(|e| e.into_inner());
    sends.jobs.push_back(job);
    drop(sends);
    SENDS.1.notify_one();
}

/// Returns when every job handed over is on the queue. Every use of the
/// host's drawing queue but a late submission's sending calls it first. It
/// takes no lock of the host's, so it may be called holding any.
pub(crate) fn drain() {
    if OPEN.load(Ordering::Acquire) == 0 {
        return;
    }
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let _drain = crate::timeline::span("waiting for the send thread");
    let mut sends = SENDS.0.lock().unwrap_or_else(|e| e.into_inner());
    while !sends.jobs.is_empty() || sends.busy {
        sends = SENDS.2.wait(sends).unwrap_or_else(|e| e.into_inner());
    }
    drop(sends);
    #[cfg(feature = "diagnostics")]
    {
        STATS[2].fetch_add(1, Ordering::Relaxed);
        STATS[3].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// Whether the thread runs (made at the first ask).
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let Some(host) = host() else {
            return false;
        };
        std::thread::Builder::new().name("victory-send".into()).spawn(move || serve(host)).is_ok()
    })
}

fn serve(host: &'static Host) {
    crate::cores::keep_on_fast_cores("victory-send");
    {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        // SAFETY: the calling thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    }
    let served = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            let job = {
                let mut sends = SENDS.0.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(job) = sends.jobs.pop_front() {
                        sends.busy = true;
                        break job;
                    }
                    sends = SENDS.1.wait(sends).unwrap_or_else(|e| e.into_inner());
                }
            };
            job.run(host);
            let mut sends = SENDS.0.lock().unwrap_or_else(|e| e.into_inner());
            sends.busy = false;
            OPEN.fetch_sub(1, Ordering::AcqRel);
            let idle = sends.jobs.is_empty();
            drop(sends);
            if idle {
                SENDS.2.notify_all();
            }
        }
    }));
    if served.is_err() {
        fail(format_args!("the thread that sends submissions to the card panicked"));
    }
}

#[cfg(test)]
mod tests {
    /// With nothing handed over, a drain returns at once (it is called on
    /// every use of the queue).
    #[test]
    fn a_drain_with_nothing_handed_over_returns() {
        super::drain();
    }
}
