//! Diagnostics of what runs on the title's own threads: deliberate delays
//! there, and the cheaper paths of the runtime's calls (victory-hle,
//! `docs/hle-hot-calls.md`) taken. Never for play.
//!
//! Why (round 5 of the CPU work): a delay of 3.41 ms a frame on the thread
//! that prepares our submissions (`VICTORY_PAD_US`) made the frame 0.99 ms
//! longer. About 30% of a saving there reaches the frame; another chain is
//! nearly as long, most likely the title's own threads. These delays put the
//! same question to those threads:
//! - `VICTORY_PAD_TITLE_SUBMIT_US=<us>`: a spin on the title's thread as its
//!   `ExecuteCommandLists` begins, before any work of ours ([`title_submit`]).
//!   With submissions prepared by a thread of ours (`VICTORY_ASYNC_SUBMIT`),
//!   our work is on another thread and the spin is the title's alone;
//!   without, the thread is both the title's and ours, as `VICTORY_PAD_US` is.
//! - `VICTORY_PAD_HLE=<function>:<us>` (victory-hle `pad`): a spin inside one
//!   named function the title calls, ours or the host's.
//!
//! Both: with `VICTORY_AB` naming the variable, the delay asked for (100 us
//! if none is given) and none, phase by phase, as `VICTORY_PAD_US`. Logged
//! every frame-rate line, in ms a frame, with the calls they were in.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Spins for `us` microseconds; the nanoseconds it took.
pub fn spin(us: u64) -> u64 {
    let began = std::time::Instant::now();
    while (began.elapsed().as_micros() as u64) < us {
        std::hint::spin_loop();
    }
    began.elapsed().as_nanos() as u64
}

/// Since the last line: nanoseconds and calls padded in the title's
/// `ExecuteCommandLists`, and in the function `VICTORY_PAD_HLE` names.
static PADDED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The cheaper paths of the runtime's calls (victory-hle) taken since the
/// last line, by [`Fast`].
static FAST: [AtomicU64; FAST_KINDS] = [const { AtomicU64::new(0) }; FAST_KINDS];

/// Which of the runtime's cheaper paths was taken (victory-hle, each behind
/// its own switch).
#[derive(Clone, Copy, Debug)]
pub enum Fast {
    /// `XTaskQueueDispatch` with no time to wait, without the clock or the
    /// condition variable (`VICTORY_HLE_FAST_WAIT`).
    Dispatch,
    /// `SetThreadPriority` on the calling thread with the priority it was
    /// given last, not asked of the system again (`VICTORY_HLE_FAST_THREAD`).
    Priority,
}

const FAST_KINDS: usize = 2;

/// Counts a cheaper path taken.
pub fn fast(kind: Fast) {
    FAST[kind as usize].fetch_add(1, Relaxed);
}

/// The function `VICTORY_PAD_HLE` names, said by victory-hle, for the line.
static HLE_NAMED: OnceLock<&'static str> = OnceLock::new();

/// victory-hle: `VICTORY_PAD_HLE` names `name`.
pub fn hle_pad_named(name: &'static str) {
    let _ = HLE_NAMED.set(name);
}

/// victory-hle: `ns` were spun in the function `VICTORY_PAD_HLE` names.
pub fn hle_padded(ns: u64) {
    PADDED[2].fetch_add(ns, Relaxed);
    PADDED[3].fetch_add(1, Relaxed);
}

/// What `VICTORY_PAD_TITLE_SUBMIT_US` asks for: its value (0, the default),
/// or, with `VICTORY_AB` naming it, 100 or its value, and 0.
fn submit_us() -> u64 {
    static US: OnceLock<u64> = OnceLock::new();
    let us = *US.get_or_init(|| std::env::var("VICTORY_PAD_TITLE_SUBMIT_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    match crate::ab::pick("VICTORY_PAD_TITLE_SUBMIT_US") {
        Some(true) if us == 0 => 100,
        Some(true) => us,
        Some(false) => 0,
        None => us,
    }
}

/// Whether either delay was asked for at all (else no line).
fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        std::env::var_os("VICTORY_PAD_TITLE_SUBMIT_US").is_some() || crate::ab::bit("VICTORY_PAD_TITLE_SUBMIT_US").is_some()
    }) || HLE_NAMED.get().is_some()
}

/// The title's `ExecuteCommandLists` begins on its thread: the delay
/// `VICTORY_PAD_TITLE_SUBMIT_US` asks for, before any work of ours.
pub(crate) fn title_submit() {
    let us = submit_us();
    if us == 0 {
        return;
    }
    let _pad = crate::timeline::span("the title's submit: a delay asked for (VICTORY_PAD_TITLE_SUBMIT_US)");
    PADDED[0].fetch_add(spin(us), Relaxed);
    PADDED[1].fetch_add(1, Relaxed);
}

/// The frame-rate line's part about the title's threads: the delays and the
/// cheaper paths taken, per frame; nothing while none was asked for or taken.
pub(crate) fn line(frames: f64) {
    let p: Vec<u64> = PADDED.iter().map(|n| n.swap(0, Relaxed)).collect();
    let f: Vec<u64> = FAST.iter().map(|n| n.swap(0, Relaxed)).collect();
    if !asked() && f.iter().all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1e-9);
    tracing::info!(
        "the title's threads per frame: {:.2} ms of delay asked for in {:.1} of its ExecuteCommandLists (VICTORY_PAD_TITLE_SUBMIT_US {} us), \
         {:.2} ms in {:.1} calls of {} (VICTORY_PAD_HLE); cheaper runtime calls: {:.1} dispatches with no wait (VICTORY_HLE_FAST_WAIT), \
         {:.1} thread priorities left as they were (VICTORY_HLE_FAST_THREAD)",
        p[0] as f64 / 1e6 / frames,
        p[1] as f64 / frames,
        submit_us(),
        p[2] as f64 / 1e6 / frames,
        p[3] as f64 / frames,
        HLE_NAMED.get().copied().unwrap_or("nothing"),
        f[0] as f64 / frames,
        f[1] as f64 / frames,
    );
}

/// Since the last line: the title's DirectStorage enqueues that took no
/// scheduler's lock, and those that took it to look at their lane again
/// (victory-hle, `VICTORY_DSTORAGE_BATCH`).
static DSTORAGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// victory-hle: an enqueue with `VICTORY_DSTORAGE_BATCH`, `avoided` if it
/// took no scheduler's lock.
pub fn dstorage(avoided: bool) {
    DSTORAGE[usize::from(!avoided)].fetch_add(1, Relaxed);
}

/// The frame-rate line's part about the title's I/O calls: kernel reads into
/// title memory that took no guards' lock (`VICTORY_IO_UNLOCKED`), and
/// DirectStorage enqueues that took no scheduler's lock
/// (`VICTORY_DSTORAGE_BATCH`), per frame; nothing while neither is on or
/// counted.
pub(crate) fn io_line(frames: f64) {
    let (io, io_on) = crate::watch::io_unlocked_counts();
    let d: Vec<u64> = DSTORAGE.iter().map(|n| n.swap(0, Relaxed)).collect();
    if !io_on && io.iter().all(|&n| n == 0) && d.iter().all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1e-9);
    tracing::info!(
        "the title's I/O per frame: {:.1} kernel reads into title memory without the guards' lock ({:.2} MB), {:.1} the locked way \
         after all (VICTORY_IO_UNLOCKED {}); {:.1} DirectStorage enqueues without the scheduler's lock, {:.1} with it \
         (VICTORY_DSTORAGE_BATCH)",
        io[0] as f64 / frames,
        io[1] as f64 / 1e6 / frames,
        io[2] as f64 / frames,
        if io_on { "on" } else { "off" },
        d[0] as f64 / frames,
        d[1] as f64 / frames,
    );
}

/// Since the last line: the task queues' and async calls' paths taken
/// (victory-hle `modules::xasync`), by [`Task`].
static TASKS: [AtomicU64; TASK_KINDS] = [const { AtomicU64::new(0) }; TASK_KINDS];

/// A path of the task queues and async calls (victory-hle), each but
/// [`Task::Threaded`] behind its own switch.
#[derive(Clone, Copy, Debug)]
pub enum Task {
    /// A look, filing or removal of an async call in its block's shard, not
    /// in the one map every call shares (`VICTORY_XASYNC_SHARDS`).
    Shard,
    /// An `XAsyncBegin` that filed its call under one lock, not two.
    ShardBegin,
    /// A delayed callback timed by the one timer thread (`VICTORY_XTASK_TIMER`).
    Timed,
    /// A delayed callback given a thread of its own (the switch off).
    Threaded,
    /// A submit that took the queue's monitors as a shared list, not a copy
    /// (`VICTORY_XTASK_MONITORS_ARC`).
    MonitorsShared,
    /// A submit to a queue with no monitors, which took no lock for them
    /// (the same switch).
    MonitorsNone,
    /// The process queue taken without its lock (`VICTORY_XTASK_LEAN`).
    ProcessQueue,
    /// A wait on an async block already finished, answered from the block
    /// without a look for its call (the same switch).
    StatusDone,
    /// A wait that found no call on a block still pending and waited for its
    /// status to be stored (`VICTORY_XASYNC_WAIT_GONE`): each one a wait that
    /// would have answered `E_PENDING` without waiting.
    GoneWaited,
    /// The same, still pending after 5 ms (a block never begun).
    GoneStillPending,
}

const TASK_KINDS: usize = 10;

/// victory-hle: counts a task-queue path taken.
pub fn task(kind: Task) {
    TASKS[kind as usize].fetch_add(1, Relaxed);
}

/// The frame-rate line's part about the title's task queues and async calls
/// (victory-hle): the cheaper paths taken, and the delayed callbacks given a
/// thread each (what `VICTORY_XTASK_TIMER` saves), per frame; nothing while
/// none was counted.
pub(crate) fn task_line(frames: f64) {
    let t: Vec<u64> = TASKS.iter().map(|n| n.swap(0, Relaxed)).collect();
    if t.iter().all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1e-9);
    tracing::info!(
        "the title's task queues per frame: {:.1} async-call looks in a shard, {:.1} begins under one lock (VICTORY_XASYNC_SHARDS); \
         {:.1} delayed callbacks timed by one thread (VICTORY_XTASK_TIMER), {:.1} given a thread each; {:.1} submits with the \
         monitors shared, {:.1} with none to call (VICTORY_XTASK_MONITORS_ARC); {:.1} process queues without its lock, {:.1} waits \
         on finished blocks answered at once (VICTORY_XTASK_LEAN); {:.2} waits that found no call and waited for the status, {:.2} \
         still pending after (VICTORY_XASYNC_WAIT_GONE)",
        t[0] as f64 / frames,
        t[1] as f64 / frames,
        t[2] as f64 / frames,
        t[3] as f64 / frames,
        t[4] as f64 / frames,
        t[5] as f64 / frames,
        t[6] as f64 / frames,
        t[7] as f64 / frames,
        t[8] as f64 / frames,
        t[9] as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spin_lasts_at_least_what_was_asked() {
        assert!(spin(200) >= 200_000);
        assert!(spin(0) < 1_000_000);
    }
}
