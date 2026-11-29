//! The switches of the cheaper paths of calls the title makes on its own
//! threads (`docs/hle-hot-calls.md`), one per family of calls, each off
//! unless asked for, and the count of each path taken (diagnostics, in the
//! frame-rate line: `victory_gpu::titlecalls`).

/// A switch that is off unless its variable is set and not `0`, read once;
/// with `VICTORY_AB` naming it (diagnostics builds), on and off while the
/// title runs. As victory-gpu's `asked!`, for this crate.
macro_rules! asked {
    ($name:literal) => {{
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            static BIT: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
            match BIT.get_or_init(|| match victory_gpu::switch_bit($name) {
                Some(bit) => Err(bit),
                None => Ok(std::env::var_os($name).is_some_and(|v| v != "0")),
            }) {
                Ok(on) => *on,
                Err(bit) => victory_gpu::switch_on(*bit),
            }
        }
        #[cfg(not(all(windows, feature = "diagnostics")))]
        {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| std::env::var_os($name).is_some_and(|v| v != "0"))
        }
    }};
}
pub(crate) use asked;

/// A cheaper path taken, for the count.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Fast {
    /// `VICTORY_HLE_FAST_WAIT`.
    Dispatch,
    /// `VICTORY_HLE_FAST_THREAD`.
    Priority,
}

/// Counts `kind` for the frame-rate line; nothing without diagnostics.
#[inline(always)]
pub(crate) fn taken(kind: Fast) {
    #[cfg(all(windows, feature = "diagnostics"))]
    victory_gpu::titlecalls::fast(match kind {
        Fast::Dispatch => victory_gpu::titlecalls::Fast::Dispatch,
        Fast::Priority => victory_gpu::titlecalls::Fast::Priority,
    });
    #[cfg(not(all(windows, feature = "diagnostics")))]
    let _ = kind;
}

/// An enqueue of DirectStorage with `VICTORY_DSTORAGE_BATCH`: one that took
/// no scheduler's lock (`avoided`), or one that took it to look at its lane
/// again; for the frame-rate line, nothing without diagnostics.
#[inline(always)]
pub(crate) fn dstorage(avoided: bool) {
    #[cfg(all(windows, feature = "diagnostics"))]
    victory_gpu::titlecalls::dstorage(avoided);
    #[cfg(not(all(windows, feature = "diagnostics")))]
    let _ = avoided;
}

/// A task queue's or async call's path, for the count (`modules::xasync`).
/// Each is behind its own switch, but for [`TaskPath::Threaded`], the way
/// taken without `VICTORY_XTASK_TIMER`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum TaskPath {
    /// A look, filing or removal of an async call in its block's shard
    /// (`VICTORY_XASYNC_SHARDS`).
    Shard,
    /// An `XAsyncBegin` that filed its call under one lock of its shard.
    ShardBegin,
    /// A delayed callback timed by the one timer thread (`VICTORY_XTASK_TIMER`).
    Timed,
    /// A delayed callback given a thread of its own (without the switch).
    Threaded,
    /// A submit that took the queue's monitors without copying them
    /// (`VICTORY_XTASK_MONITORS_ARC`).
    MonitorsShared,
    /// A submit to a queue with no monitors, which took no lock for them.
    MonitorsNone,
    /// The process queue taken without its lock (`VICTORY_XTASK_LEAN`).
    ProcessQueue,
    /// A wait on a block already finished, answered from the block.
    StatusDone,
    /// A wait that found no call on a pending block and waited for its
    /// status (`VICTORY_XASYNC_WAIT_GONE`), and one still pending after it.
    GoneWaited,
    GoneStillPending,
}

/// Counts a task-queue path for the frame-rate line; nothing without
/// diagnostics.
#[inline(always)]
pub(crate) fn task(kind: TaskPath) {
    #[cfg(all(windows, feature = "diagnostics"))]
    victory_gpu::titlecalls::task(match kind {
        TaskPath::Shard => victory_gpu::titlecalls::Task::Shard,
        TaskPath::ShardBegin => victory_gpu::titlecalls::Task::ShardBegin,
        TaskPath::Timed => victory_gpu::titlecalls::Task::Timed,
        TaskPath::Threaded => victory_gpu::titlecalls::Task::Threaded,
        TaskPath::MonitorsShared => victory_gpu::titlecalls::Task::MonitorsShared,
        TaskPath::MonitorsNone => victory_gpu::titlecalls::Task::MonitorsNone,
        TaskPath::ProcessQueue => victory_gpu::titlecalls::Task::ProcessQueue,
        TaskPath::StatusDone => victory_gpu::titlecalls::Task::StatusDone,
        TaskPath::GoneWaited => victory_gpu::titlecalls::Task::GoneWaited,
        TaskPath::GoneStillPending => victory_gpu::titlecalls::Task::GoneStillPending,
    });
    #[cfg(not(all(windows, feature = "diagnostics")))]
    let _ = kind;
}
