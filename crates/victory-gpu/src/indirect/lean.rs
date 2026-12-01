//! The indirect executions, counted on the frame line ([`line`]): by kind
//! and by the route they took, why the batches of clamped records end (each
//! new one is a pass of ours between two waits for every earlier shader
//! write, on the card), and with `VICTORY_INDIRECT_TIMES` their CPU time
//! before, in and after the bind. With `VICTORY_INDIRECT_LEAN` ([`on`]),
//! three exact cuts of a call's own work.
//!
//! How the title's `ExecuteIndirect` becomes host work
//! (`list::execute_indirect`, `State::execute_indirect`): each call is one
//! host `ExecuteIndirect` with a command signature of one argument and no
//! root arguments (`host_signature`), reading its record from a scratch
//! buffer the batched clamp fills on the card ([`super::batch`]). The CPU
//! never reads the arguments and never expands a call into draws. The
//! title's signatures hold one argument each, and its calls name one record
//! without a count buffer: in a frame of the city (1 Dec, 19:13, the ops of
//! frame 6277) 4,039 calls, every one `max 1` (2,814 mesh draws, 614
//! dispatches, 342 indexed draws, 269 draws). Per call is per command.
//!
//! Where their time goes (the five recording threads' samples, profile of
//! 1 Dec 00:45): `State::execute_indirect` 38.9 % of them; `bind` under it
//! (through `prepare_for`, or itself for dispatches) 34.2 %, the same work a
//! direct draw does; the call's own 4.7 %: the batch 1.3 (`Table::place`
//! 0.48, opening a batch 0.60), the host `ExecuteIndirect` 0.89 (all of it in
//! the driver), the argument buffer's host copy looked up 0.52 and refreshed
//! 0.39, `HostList::first_use` 0.32, the rest under 0.2 each. With frames
//! of 41.7 ms and some 4,000 calls a frame, a call is about 20 us of a
//! recording thread: 18 binding, 2.4 its own (0.5 of it the driver's
//! `ExecuteIndirect`).
//!
//! What a host command signature that changes root arguments per command
//! could take over: the root argument calls of `bind` (the driver's calls
//! under `bind`, root arguments with the pipeline and heaps, are about 1.5 %
//! of the samples, direct draws included) and the
//! `ExecuteIndirect` calls of a run joined into one. Not the tables: they
//! are made on the CPU, and no indirect argument names a table. Nor did the
//! title give runs to join: of that frame's consecutive calls of one list,
//! 2,624 pairs kept the pipeline and the targets, and every one of them
//! changed user data (a table's address, a root view) and the constants of
//! its fresh tables. So not built: at most about 1.5 us of a call's 20,
//! for per-command root arguments the card then applies.
//!
//! The cuts ([`on`]): a batched execution does not mark the window's use
//! of the list; a mesh execution asks for the pipeline's launch stage only
//! with `VICTORY_MESH_LAUNCH`; a batch's job table is made with room for
//! the jobs a batch usually has ([`ROOM`]). Of the 4.7 % above, they take
//! at most the window's half of `first_use` (about 0.16), the launch-stage
//! lookups (0.08), the stores walk (some of `Stage::translated`'s 0.11) and
//! the table's growth (some of `Table::place`'s 0.48).

#[cfg(feature = "diagnostics")]
use crate::striped::Striped;

/// Whether the indirect executions leave out the work below
/// (`VICTORY_INDIRECT_LEAN=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs: each execution, and each batch's table,
/// asks):
///
/// - A batched execution does not ask `HostList::first_use` about the
///   window's key (the list's lock and a set insert, at every batched
///   execution), nor whether its shaders store (a walk of the pipeline's
///   stages): with a batch the window is dropped already, and both only
///   decide about windows. The mark decides whether a window kept from
///   another host list is dropped at the next windowed execution. A window
///   is only made by an execution that asked first (and so marked the key),
///   so a window of this list is never dropped for want of the mark, and
///   one of another list is dropped all the same: either the batched
///   execution dropped it, or a later one finds the key unmarked.
/// - A mesh execution asks for its pipeline's launch stage (two pipeline
///   lookups, `State::launch_stage`) only with `VICTORY_MESH_LAUNCH`: a host
///   pipeline has a launch stage only then (`pipeline::host`), and the
///   lookups are those `prepare_for` made just before (no pipeline is
///   started by them).
/// - A batch's job table is made with room for [`ROOM`] jobs, so that it
///   does not grow (allocate and move its entries) three or four times as
///   jobs come. The same jobs in the same places.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_INDIRECT_LEAN")
}

/// The jobs a batch's table has room for from the start with the switch: a
/// batch served some 22 executions in the player's session of 1 Dec (about
/// 4,000 executions and a median of 185 clamp passes a frame).
pub(crate) const ROOM: usize = 32;

/// Why a batch ended: the next execution opens another (a pass of ours
/// between two waits for every earlier shader write, on the card).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Another host list (a new one after a cut, or this one after its
    /// reset).
    List,
    /// A draw whose shaders can store to buffers.
    Stored,
    /// The title waited after dispatches (`VICTORY_INDIRECT_BATCH=2`).
    Waited,
    /// A dispatch (`VICTORY_INDIRECT_BATCH=1`).
    Dispatched,
    /// A buffer was copied to.
    Copied,
    /// Its table had no room for another job.
    Full,
    /// The record is in an argument buffer the pass does not read (it reads
    /// [`super::batch::SOURCES`]).
    Source,
    /// The record's offset could not be named (past 4 GiB, or not on 4
    /// bytes).
    Other,
}

/// The routes an execution that ran took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Route {
    /// Its record from the open batch, or a batch it opened.
    Batched,
    /// From the window clamped ahead (`VICTORY_INDIRECT_WINDOW`).
    Window,
    /// Clamped alone, or as the first of a window.
    Clamped,
    /// Launched by the pipeline's stage (`VICTORY_MESH_LAUNCH`).
    Launched,
}

#[cfg(feature = "diagnostics")]
static CALLS: [Striped; 6] = [const { Striped::new() }; 6];
#[cfg(feature = "diagnostics")]
static ROUTES: [Striped; 4] = [const { Striped::new() }; 4];
#[cfg(feature = "diagnostics")]
static ENDS: [Striped; 8] = [const { Striped::new() }; 8];
/// Batches opened, jobs added, executions that read a job another asked
/// for, calls whose pipeline the host list had already, window marks and
/// launch-stage lookups the switch left out.
#[cfg(feature = "diagnostics")]
static MORE: [Striped; 6] = [const { Striped::new() }; 6];
/// Nanoseconds of calls that ran: before the bind, binding, after it
/// ([`Times`]).
#[cfg(feature = "diagnostics")]
static NANOS: [Striped; 3] = [const { Striped::new() }; 3];
#[cfg(feature = "diagnostics")]
static TIMED: Striped = Striped::new();

/// An execution reached `State::execute_indirect`: of the title's `kind`
/// (PC numbering), one record without a count buffer (`one`).
pub(crate) fn called(kind: u32, one: bool) {
    #[cfg(feature = "diagnostics")]
    {
        let at = match kind {
            0 => 0,
            1 => 1,
            2 => 2,
            10 => 3,
            _ => 4,
        };
        CALLS[at].add(1);
        if one {
            CALLS[5].add(1);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (kind, one);
}

/// An execution ran by `route`; `kept`: the host list had its pipeline.
pub(crate) fn ran(route: Route, kept: bool) {
    #[cfg(feature = "diagnostics")]
    {
        ROUTES[route as usize].add(1);
        if kept {
            MORE[3].add(1);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (route, kept);
}

/// A batch ended, for `why`.
pub(crate) fn ended(why: Ended) {
    #[cfg(feature = "diagnostics")]
    ENDS[why as usize].add(1);
    #[cfg(not(feature = "diagnostics"))]
    let _ = why;
}

/// A batch was opened.
pub(crate) fn opened() {
    #[cfg(feature = "diagnostics")]
    MORE[0].add(1);
}

/// A batch's table took an execution: as a job of its own, or one another
/// execution asked for already (`shared`).
pub(crate) fn placed(shared: bool) {
    #[cfg(feature = "diagnostics")]
    MORE[if shared { 2 } else { 1 }].add(1);
    #[cfg(not(feature = "diagnostics"))]
    let _ = shared;
}

/// The switch left out a window mark (`false`) or a launch-stage lookup
/// (`true`).
pub(crate) fn left_out(launch: bool) {
    #[cfg(feature = "diagnostics")]
    MORE[if launch { 5 } else { 4 }].add(1);
    #[cfg(not(feature = "diagnostics"))]
    let _ = launch;
}

/// Whether executions are timed in three parts (`VICTORY_INDIRECT_TIMES=1`;
/// off by default; read once): four clock reads a call, some 0.1 us.
fn timed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_INDIRECT_TIMES"))
}

/// The clock of one execution ([`timed`]): its start, the bind's start and
/// end. Noted only for executions that ran.
pub(crate) struct Times([Option<std::time::Instant>; 3]);

impl Times {
    pub(crate) fn start() -> Times {
        let now = (cfg!(feature = "diagnostics") && timed()).then(std::time::Instant::now);
        Times([now, None, None])
    }

    /// The bind begins (`0`) or ends (`1`).
    pub(crate) fn mark(&mut self, at: usize) {
        if self.0[0].is_some() {
            self.0[at + 1] = Some(std::time::Instant::now());
        }
    }

    /// The execution ran.
    pub(crate) fn done(&self) {
        #[cfg(feature = "diagnostics")]
        if let [Some(start), Some(bind), Some(bound)] = self.0 {
            let now = std::time::Instant::now();
            let ns = |a: std::time::Instant, b: std::time::Instant| b.saturating_duration_since(a).as_nanos() as u64;
            NANOS[0].add(ns(start, bind));
            NANOS[1].add(ns(bind, bound));
            NANOS[2].add(ns(bound, now));
            TIMED.add(1);
        }
    }
}

/// For the frame-rate line (`draw::bind_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let per = |s: &Striped| s.take() as f64 / frames;
    let [draws, indexed, dispatches, mesh, other, one] = CALLS.each_ref().map(per);
    let [batched, window, clamped, launched] = ROUTES.each_ref().map(per);
    let [list, stored, waited, dispatched, copied, full, source, odd] = ENDS.each_ref().map(per);
    let [opened, jobs, shared, kept, marks, lookups] = MORE.each_ref().map(per);
    let timed = TIMED.take() as f64;
    let us = NANOS.each_ref().map(|s| s.take() as f64 / 1000.0 / timed.max(1.0));
    let calls = draws + indexed + dispatches + mesh + other;
    if calls == 0.0 {
        return;
    }
    let ran = batched + window + clamped + launched;
    tracing::info!(
        "indirect executions per frame (VICTORY_INDIRECT_LEAN {}): {calls:.0} calls ({draws:.0} draws, {indexed:.0} indexed, \
         {dispatches:.0} dispatches, {mesh:.0} mesh, {other:.0} other), {one:.0} of one record without a count buffer; \
         ran {ran:.0}: {batched:.0} from a batch, {window:.0} from a window, {clamped:.0} clamped \
         alone, {launched:.0} launched by the card; {kept:.0} with the pipeline the host list had; {opened:.1} batches \
         opened ({jobs:.0} records clamped, {shared:.0} executions reading a record another asked for), the one before \
         ended by: another host list {list:.1}, a draw that stores {stored:.1}, the title's wait after dispatches \
         {waited:.1}, a dispatch {dispatched:.1}, a copy {copied:.1}, a full table {full:.1}, an argument buffer it does \
         not read {source:.1}, other {odd:.1}; left out: {marks:.0} window marks, {lookups:.0} launch-stage lookups",
        if on() { "on" } else { "off" }
    );
    if timed > 0.0 {
        tracing::info!(
            "indirect executions' CPU time (VICTORY_INDIRECT_TIMES, {:.0} timed a frame): {:.2} us a call before the bind, \
             {:.2} binding, {:.2} after it (the host ExecuteIndirect and what follows)",
            timed / frames,
            us[0],
            us[1],
            us[2]
        );
    }
}
