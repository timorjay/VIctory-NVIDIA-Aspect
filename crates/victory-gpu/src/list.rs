//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

#[cfg(windows)]
pub(crate) mod groups;
#[cfg(windows)]
pub(crate) mod thin;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Newer titles' lists are larger: the title's state flush
    /// (title+0x32786) copies a pipeline's 32 bytes to +0x544..+0x564 and
    /// tests +0x548, so its layout runs past 0x560. Its size is unknown;
    /// this keeps our fields clear of whatever the title writes there.
    newer: [u32; 256],
    /// Ours, after the console layout: memory handed out by
    /// [`allocate_upload`], kept until the list is reset; the host list the
    /// calls record into (decision 0007), and the draw state the title set.
    uploads: std::sync::Mutex<Vec<Upload>>,
    #[cfg(windows)]
    host: Option<crate::host::HostList>,
    #[cfg(windows)]
    state: std::sync::Mutex<crate::draw::State>,
    /// The parts of the recording before `host`, in order, each closed: the
    /// list is cut at its waits for memory values ([`cut`]).
    #[cfg(windows)]
    earlier: Vec<Part>,
    /// The waits recorded before the first work of `host`: the queue stands
    /// at them before it runs `host`.
    #[cfg(windows)]
    gate: Vec<ValueWait>,
    /// With `VICTORY_THIN=1`, of a list the title has: what it wrote down
    /// ([`thin`]; then there is no `host`).
    #[cfg(windows)]
    thin: thin::Front,
    /// The steps of the recording last submitted, with
    /// `VICTORY_DEFERRED_ROOM=adapt` (else 0): its next host list is one
    /// with room for them, if an idle one has it ([`fresh_list_for`]).
    #[cfg(windows)]
    wanted: usize,
    /// Whether anything may have been recorded into the host list since the
    /// last wait for every earlier shader write that one of the title's
    /// barriers recorded (`crate::barrier_idle`): set by every call that
    /// reaches the host list but the state setters and the dispatches dropped
    /// before they record; true at the start.
    #[cfg(windows)]
    work: std::sync::atomic::AtomicBool,
    /// Whether anything that may write was recorded into the host list
    /// since its last wait for every earlier shader write, and whether one of
    /// the title's is owed (`crate::quiet_waits`).
    #[cfg(windows)]
    quiet: crate::quiet_waits::Quiet,
}

/// One part of a title list cut at its waits: the waits the queue stands
/// at, then the host list that runs once they are met.
#[cfg(windows)]
struct Part {
    waits: Vec<ValueWait>,
    host: crate::host::HostList,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU.
#[cfg(windows)]
fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    may_record(this);
    with_state_quiet(this, f);
}

/// As [`with_state`], for the calls that record but write nothing a later
/// command reads (`crate::quiet_waits`): the state setters that set it on the
/// host list, the title's barriers, and the draws, which say themselves
/// whether they write ([`quiet_draw`]).
#[cfg(windows)]
fn with_state_unwritten<F: FnOnce(&crate::host::HostList, &mut crate::draw::State)>(this: This, f: F) {
    mark_work(this);
    with_state_quiet(this, f);
}

/// A draw with the pipeline bound in `state` is about to be recorded into
/// title list `this`'s host list `list`: it counts as writing if its
/// shaders can store (`crate::quiet_waits::Quiet::draw`).
#[cfg(windows)]
fn quiet_draw(this: This, list: &crate::host::HostList, state: &crate::draw::State) {
    // SAFETY: the title passes one of our lists (not null: it has a host
    // list).
    let quiet = unsafe { &(*this.cast::<List>()).quiet };
    quiet.draw(list, || state.draws_write());
}

/// Whether one of the title's waits for every earlier shader write is
/// recorded into list `this` at its place (`crate::quiet_waits`; else it is
/// owed to the next command that may write).
#[cfg(windows)]
fn quiet_wait(this: This) -> bool {
    if this.is_null() {
        return true;
    }
    // SAFETY: the title passes one of our lists.
    unsafe { &(*this.cast::<List>()).quiet }.wait()
}

/// As [`with_state`], for the calls that set state the host list does not
/// hold (tables, constants, views, the pipeline, buffers) and the dispatches,
/// which say themselves whether they record ([`may_record`]).
#[cfg(windows)]
fn with_state_quiet<F: FnOnce(&crate::host::HostList, &mut crate::draw::State)>(this: This, f: F) {
    let Some(list) = host_list_quiet(this) else { return };
    // (Not every call with `VICTORY_RECORD_SAMPLED`.)
    #[cfg(feature = "diagnostics")]
    let started = crate::copystat::record_begins();
    // (Every call, and its parts, with `VICTORY_SLOW_CALLS`.)
    #[cfg(feature = "diagnostics")]
    let began = crate::slow_calls::begins();
    // SAFETY: the title passes one of our lists.
    let state = unsafe { &(*this.cast::<List>()).state };
    let mut held = {
        let _lock = crate::slow_calls::part(crate::slow_calls::Part::Lock);
        state.lock().unwrap_or_else(|e| e.into_inner())
    };
    f(list, &mut held);
    drop(held);
    // (A call of 50 us or more is counted by its method: `F`, the closure
    // of the method that called.)
    #[cfg(feature = "diagnostics")]
    crate::slow_calls::ended::<F>(started.map(crate::copystat::recorded), began);
}

/// The submission of `lists` has run: each gives its descriptor tables'
/// slots back ([`crate::draw::State::tables_done`]). A list cut at waits
/// keeps them: its state goes with its last part.
#[cfg(windows)]
pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        // SAFETY: the title passes our lists.
        let list = unsafe { &*this.cast::<List>() };
        if list.earlier.is_empty() {
            list.state.lock().unwrap_or_else(|e| e.into_inner()).tables_done();
        }
    }
}

/// The host list behind a title list, if there is a host GPU; from here on
/// until its next barrier it may have commands ([`may_record`]).
#[cfg(windows)]
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    may_record(this);
    host_list_quiet(this)
}

/// Notes that the title list's host list may have commands from here on
/// until the next of the title's barriers (`crate::barrier_idle`), and that
/// they may write (`crate::quiet_waits`: a wait owed is recorded first).
#[cfg(windows)]
fn may_record(this: This) {
    mark_work(this);
    if let Some(host) = host_list_quiet(this) {
        // SAFETY: the title passes one of our lists.
        unsafe { &(*this.cast::<List>()).quiet }.writes(host);
    }
}

/// As [`may_record`], for a call that writes nothing a later command reads
/// ([`with_state_unwritten`]).
#[cfg(windows)]
fn mark_work(this: This) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists.
    let work = unsafe { &(*this.cast::<List>()).work };
    // (Read first: the line stays shared while nothing changes.)
    if !work.load(std::sync::atomic::Ordering::Relaxed) {
        work.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether the title's barrier now is to be recorded into list `this`
/// (`crate::barrier_idle::wanted`); the list has nothing since it after.
#[cfg(windows)]
fn barrier_wanted(this: This) -> bool {
    if this.is_null() {
        return true;
    }
    // SAFETY: the title passes one of our lists.
    let work = unsafe { &(*this.cast::<List>()).work };
    crate::barrier_idle::wanted(work.swap(false, std::sync::atomic::Ordering::Relaxed))
}

/// The host list behind a title list, as [`host_list`], for the calls that
/// do not record.
#[cfg(windows)]
fn host_list_quiet<'a>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our lists.
    unsafe { (*this.cast::<List>()).host.as_ref() }
}

/// The host side of a submitted list, taken from it: a queue that waits
/// for a fence runs it later, and the title may reset the list meanwhile.
/// With it go the upload memory and the dynamic descriptor slots its
/// commands name, kept until it has run.
#[cfg(windows)]
pub(crate) struct Detached {
    host: crate::host::HostList,
    _uploads: Vec<Upload>,
    _state: crate::draw::State,
}

#[cfg(windows)]
impl Detached {
    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }

    /// The dynamic descriptor slots its tables hold until it is let go
    /// (none for a part of a cut list but its last, which has the state).
    pub(crate) fn dynamic_slots(&self) -> u64 {
        self._state.dynamic_slots()
    }
}

/// A host list that has run and waits to be used again, the bytes of
/// upload memory it keeps, since when it waits (ms), and the steps it kept
/// room for (`VICTORY_DEFERRED_ROOM=adapt`; else 0).
#[cfg(windows)]
struct Idle(crate::host::HostList, u64, u64, usize);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
#[cfg(windows)]
unsafe impl Send for Idle {}

/// Host lists that have run, reset and ready to record: the host side of
/// a list a queue held, or of a part of a list cut at a wait, is taken
/// from the title's list at its submission, and the title's list needs
/// another. Each was made new and thrown away after its run: a hundred a
/// frame in gameplay, each two command allocators and two lists, and for
/// four in ten a budget and an argument buffer (run 61: "104 host lists
/// made 21.2 ms" a frame, and the graphics kernel's time to free them).
#[cfg(windows)]
static IDLE: std::sync::Mutex<(Vec<Idle>, u64)> = std::sync::Mutex::new((Vec::new(), 0));

/// Idle host lists in the pool now ([`IDLE`]), for thin lists' line.
#[cfg(windows)]
fn idle_lists() -> usize {
    IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len()
}

/// The most host lists kept idle (128 were too few: flights land several at
/// a time, so lists were thrown away and others made in the same frame, with
/// their preludes and buffers, 12 % of the submitting thread in the opening,
/// profile cpu-1), and the most upload memory they may keep
/// between them (a list keeps scratch chunks over a reset only while lists
/// do not share them, `VICTORY_SCRATCH_POOL=0`).
#[cfg(windows)]
const IDLE_MOST: (usize, u64) = (512, 256 << 20);

/// Seconds a host list waits idle before it is let go, past the
/// [`IDLE_KEEP`] kept anyway (`VICTORY_LIST_IDLE_S`, 30; 0: never, as before).
/// The pool fills to its 512 in the burst of lists made while the world
/// loads and stayed full: lists are taken newest first, so the oldest were
/// never used again, each with its allocators and its prelude's (about
/// 0.76 MB of private memory a list made; list review M-1, item E2).
///
/// With thin lists (`VICTORY_THIN=1`, [`thin`]) never, unless the variable
/// is set ([`idle_ms_for`]).
#[cfg(windows)]
fn idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        idle_ms_for(
            std::env::var("VICTORY_LIST_IDLE_S").ok().as_deref(),
            thin::wanted(),
        )
    })
}

/// [`idle_ms`] from the variable's value (`set`) and whether thin lists are
/// asked for: the value in seconds; unset or unreadable, 30, and with thin
/// lists 0 (never).
///
/// Why not with thin lists, as the memory lines of runs sbadd-thin-r1/r2 of
/// 2026-12-02 read: there the pool held more than [`IDLE_KEEP`] lists, and
/// they went into it together, when a burst of lists came back. Thirty
/// seconds later all those past the 256 waited longer than that at once and
/// were let go in one call, on the thread that resets landed lists and gives
/// them back (the reaper), which gave none back meanwhile; the pool ran dry,
/// and the threads that translate thin lists, which take a host list at
/// each list's first call, made new ones (1.7 to 2.8 ms each, at most 2,000
/// in a few seconds). Those filled the pool together again when they came
/// back, past its 512 the rest were let go, and 30 s later it began anew,
/// each time larger: host lists made 1,250 -> 8,227 in four minutes (1,194
/// in all without thin lists), "made so far" 2,985 upload and 25,899 card
/// buffers (452 and 9,126 without: the new lists' scratch chunks, budgets
/// and argument buffers), the frame rate down to 12-15 fps once every 30 s,
/// and private memory up 300 to 1,000 MB with each round, never given back.
/// Without thin lists the pool never held 256 lists idle that long, and
/// none was let go after the world loaded. Kept, the pool stays within its
/// cap ([`IDLE_MOST`]); `trim_idle_lists` still makes the allocators of
/// lists idle 30 s small.
#[cfg(windows)]
fn idle_ms_for(set: Option<&str>, thin: bool) -> u64 {
    allocator_trim_ms_for(set, thin)
}

/// How old a host list's command allocator may grow before its reset makes
/// it again (`crate::host`'s `allocator_trim_ms`, `VICTORY_ALLOCATOR_TRIM_S`),
/// from the variable's value (`set`) and whether thin lists are asked for:
/// the value in seconds; unset or unreadable, 30, and with thin lists 0
/// (never). Read the same way as [`idle_ms_for`].
///
/// Why not with thin lists (runs thinfix-thin and thinfix-thintrim of
/// 2026-12-02, 300 s each at the test spot, thin lists with their idle lists
/// kept): with the trim, private memory still grew 728 MB a minute and host
/// lists were made again in bursts every 30-31 s (the circulating lists'
/// allocators were made at the load and come of age together, and with thin
/// lists their resets fall on the threads that translate, behind the title);
/// with it off, 22 MB a minute, no bursts, 30.0 fps median and 29.8 at the
/// lowest 5 % against 29.6 and 26.4. The allocators then stay as large as
/// the largest recording each took, which the memory line showed flat.
#[cfg(windows)]
pub(crate) fn allocator_trim_ms_for(set: Option<&str>, thin: bool) -> u64 {
    match set.and_then(|v| v.trim().parse::<u64>().ok()) {
        Some(s) => s * 1000,
        None if thin => 0,
        None => 30_000,
    }
}

/// Idle host lists kept however long they wait: more than a frame's worth
/// in gameplay, so that none is made again for want of one.
#[cfg(windows)]
const IDLE_KEEP: usize = 256;

/// Lets go of the idle lists that waited longer than [`idle_ms`], oldest
/// first, down to [`IDLE_KEEP`]. Called with the pool held; the lists are
/// dropped by the caller after it is let go.
#[cfg(windows)]
fn idle_too_long(idle: &mut (Vec<Idle>, u64), now: u64) -> Vec<Idle> {
    let ms = idle_ms();
    if ms == 0 || idle.0.len() <= IDLE_KEEP {
        return Vec::new();
    }
    let old = idle.0.iter().take(idle.0.len() - IDLE_KEEP).take_while(|i| now.saturating_sub(i.2) > ms).count();
    let gone: Vec<Idle> = idle.0.drain(..old).collect();
    idle.1 -= gone.iter().map(|i| i.1).sum::<u64>();
    gone
}

/// Whether the host list a submitted list is given for its next reset is
/// left open and marked pristine (on by default; `VICTORY_PRISTINE_LISTS=0`:
/// closed at once, and reset again by the title's Reset, as before). Each
/// such list was closed empty on the title's submitting thread, then reset
/// again by the title's Reset: about a hundred of each a frame (CPU list
/// item 2).
#[cfg(windows)]
fn pristine_lists() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PRISTINE_LISTS") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRISTINE_LISTS").is_none_or(|v| v != "0"))
}

/// A list submitted again without a reset runs nothing: its host list is
/// the empty one its first submission left (as before pristine lists, when
/// it was empty and closed). Said once, to know whether a title does it.
#[cfg(windows)]
fn resubmitted(host: &crate::host::HostList) {
    if host.is_pristine() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("a command list was submitted again without a reset: it runs nothing"));
    }
}

/// Whether host lists that have run are used again (on by default;
/// `VICTORY_LIST_POOL=0`: each is made new and thrown away, as before).
#[cfg(windows)]
fn pools() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIST_POOL").is_none_or(|v| v != "0"))
}

/// A host list open for recording: one that has run, as a title's list is
/// after its reset, or a new one.
#[cfg(windows)]
fn fresh_list() -> Option<crate::host::HostList> {
    fresh_list_for(0)
}

/// What a title list's next host list should have room for, once `host`
/// is submitted: its steps, with `VICTORY_DEFERRED_ROOM=adapt` (else 0).
#[cfg(windows)]
fn wanted(host: &crate::host::HostList) -> usize {
    if crate::host::room::deferred_keep() == crate::host::room::Keep::Adapt { host.steps() } else { 0 }
}

/// The idle lists nearest the top that [`fresh_list_for`] looks at for one
/// whose room fits: more than a frame's lists (about 103 in gameplay), so the
/// one the big recording left is among them. tools/heap-churn, lists taken
/// newest first: the big list's steps grew 2.7 times a round looking at 16,
/// 1.2 at 32, 0.5 at 64 and never at 128 (its whole pool). About 13,000
/// looks a frame, under the pool's lock.
#[cfg(windows)]
const FIT_LOOK: usize = 128;

/// [`fresh_list`] for a title list whose last recording had `wanted` steps:
/// with `VICTORY_DEFERRED_ROOM=adapt`, of the [`FIT_LOOK`] idle lists taken
/// next, the one with the least room for steps that still holds them
/// (`crate::host::room::best_fit`); else, or if none does, the next, as
/// before. Lists are taken newest first and record whatever title list
/// resets next, so without it the room a list kept for a big recording
/// went, most times, to a small one, and the big one grew again.
#[cfg(windows)]
fn fresh_list_for(wanted: usize) -> Option<crate::host::HostList> {
    let idle = {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let len = idle.0.len();
        let from = len.saturating_sub(FIT_LOOK);
        let fit = (wanted > 0 && crate::host::room::deferred_keep() == crate::host::room::Keep::Adapt)
            .then(|| crate::host::room::best_fit(idle.0[from..].iter().map(|i| i.3), wanted))
            .flatten();
        let taken = match fit {
            Some(at) => {
                crate::host::room::fitted();
                Some(idle.0.remove(from + at))
            }
            None => idle.0.pop(),
        };
        if let Some(Idle(_, bytes, ..)) = &taken {
            idle.1 -= bytes;
        }
        taken
    };
    match idle {
        Some(Idle(list, ..)) => Some(list),
        None => crate::host::host().and_then(|h| h.new_list().ok()),
    }
}

/// Whether a submitted title list is given its next host list at its reset
/// (on by default; `VICTORY_LIST_AT_RESET=0`: at its submission, as before).
/// Given at the submission, the host list (one that has run, from the pool,
/// with its allocators as large as the largest recording they took) waited
/// in the title's list until the title reset it: for the run, for a list
/// the title submitted once while loading and never again. At the reset it
/// is taken when the title records again, and the pool lets go of the ones
/// nobody takes ([`idle_too_long`]).
#[cfg(windows)]
fn host_at_reset() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIST_AT_RESET").is_none_or(|v| v != "0"))
}

/// The host list a title list is given for its next recording: one from
/// the pool or new ([`fresh_list`]). The title's next call on its list is a
/// reset, which wants it closed: left open and marked instead (the reset
/// then has nothing to do), unless `VICTORY_PRISTINE_LISTS=0`.
#[cfg(windows)]
fn next_host() -> Option<crate::host::HostList> {
    next_host_for(0)
}

/// [`next_host`] for a title list whose last recording had `wanted` steps
/// ([`fresh_list_for`]).
#[cfg(windows)]
fn next_host_for(wanted: usize) -> Option<crate::host::HostList> {
    let fresh = fresh_list_for(wanted)?;
    if pristine_lists() {
        fresh.leave_pristine();
    } else {
        fresh.close();
    }
    Some(fresh)
}

/// What a submission leaves a title list it takes the host side of: its
/// next host list, or none until its reset ([`host_at_reset`]). `None`
/// outside: no host list could be had, and the list keeps its own.
#[cfg(windows)]
fn successor() -> Option<Option<crate::host::HostList>> {
    if host_at_reset() {
        return Some(None);
    }
    next_host().map(Some)
}

/// A title list was submitted without its host side: submitted again
/// without a reset ([`host_at_reset`]), so it runs nothing, as one with the
/// empty host list of its first submission did. Said once.
#[cfg(windows)]
fn resubmitted_without_host() {
    if host_at_reset() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("a command list was submitted again without a reset: it runs nothing"));
    }
}

/// The host sides of lists whose submission has run (submissions are
/// waited for; `ran` names the ones it ran, by their place in `lists`):
/// what they held is let go, as before, and the host lists are reset and
/// kept for [`fresh_list`].
#[cfg(windows)]
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    if !pools() {
        return;
    }
    if recycle_one_lock() {
        recycle_at_once(lists, ran);
        return;
    }
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        // The descriptor slots and the upload memory its commands named.
        drop(_state);
        drop(_uploads);
        if !ran.contains(&i) || IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len() >= IDLE_MOST.0 {
            continue;
        }
        // As the title's reset does: what the list kept for its commands
        // goes, its allocators stay.
        host.reset();
        let bytes = host.scratch_kept();
        let steps = host.steps_room();
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        if idle.0.len() < IDLE_MOST.0 && idle.1 + bytes <= IDLE_MOST.1 {
            idle.0.push(Idle(host, bytes, crate::host::now_ms(), steps));
            idle.1 += bytes;
        }
    }
    // Those idle too long go, outside the pool's lock.
    let gone = idle_too_long(&mut IDLE.lock().unwrap_or_else(|e| e.into_inner()), crate::host::now_ms());
    drop(gone);
    trim_idle_lists();
}

/// Whether [`recycle`] takes the pool's lock twice a call, where it took it
/// twice for each list that ran and once more: once for the room the pool
/// has, then, with every list reset, once to put them all in and let go of
/// those idle too long. The cap is held to as before (looked at again at the
/// second); the lists that ran are in the pool when all are reset, not one
/// by one. Off by default, `VICTORY_RECYCLE_ONE_LOCK=1` on; also by
/// `VICTORY_AB`. From upstream #1298 (NexiaMoe, open), one part of a set
/// measured as a whole (the submitting thread 45-56 ms -> 32-37 ms on a
/// Ryzen 7 5800X3D); no number of its own for this part. Not measured here.
#[cfg(windows)]
fn recycle_one_lock() -> bool {
    crate::asked!("VICTORY_RECYCLE_ONE_LOCK")
}

/// [`recycle`] with [`recycle_one_lock`].
#[cfg(windows)]
fn recycle_at_once(lists: Vec<Detached>, ran: &[usize]) {
    let mut room = IDLE_MOST.0.saturating_sub(IDLE.lock().unwrap_or_else(|e| e.into_inner()).0.len());
    let mut ready: Vec<Idle> = Vec::with_capacity(ran.len().min(room));
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        // The descriptor slots and the upload memory its commands named.
        drop(_state);
        drop(_uploads);
        if room == 0 || !ran.contains(&i) {
            continue;
        }
        // As the title's reset does: what the list kept for its commands
        // goes, its allocators stay.
        host.reset();
        let bytes = host.scratch_kept();
        let steps = host.steps_room();
        ready.push(Idle(host, bytes, 0, steps));
        room -= 1;
    }
    // What did not fit after all and those idle too long go, outside the
    // pool's lock.
    let now = crate::host::now_ms();
    ready.iter_mut().for_each(|i| i.2 = now);
    let (unfit, gone) = {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let unfit = admit(&mut idle, ready, |i| i.1, IDLE_MOST);
        (unfit, idle_too_long(&mut idle, now))
    };
    drop(unfit);
    drop(gone);
    trim_idle_lists();
}

/// Puts `ready` in `pool` (its entries, and the bytes they keep between
/// them, `bytes` of each) in order while it stays within `most` entries and
/// bytes; what does not fit comes back, to be let go.
fn admit<T>(pool: &mut (Vec<T>, u64), ready: Vec<T>, bytes: impl Fn(&T) -> u64, most: (usize, u64)) -> Vec<T> {
    let mut unfit = Vec::new();
    for entry in ready {
        let b = bytes(&entry);
        if pool.0.len() < most.0 && pool.1 + b <= most.1 {
            pool.0.push(entry);
            pool.1 += b;
        } else {
            unfit.push(entry);
        }
    }
    unfit
}

/// The most idle lists looked at by one [`recycle`] ([`trim_idle_lists`]):
/// each may make an allocator, with the pool held.
#[cfg(windows)]
const IDLE_TRIMS: usize = 8;

/// Gives the idle lists that waited 30 s or more a fresh allocator if theirs
/// took a recording and is 30 s old (`HostList::trim_idle`), a few each
/// call, round the pool from the bottom (the oldest), in their places. A
/// list the trim left unfit is let go.
#[cfg(windows)]
fn trim_idle_lists() {
    const WAITED_MS: u64 = 30_000;
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let now = crate::host::now_ms();
    let mut unfit = Vec::new();
    {
        let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
        let len = idle.0.len();
        if len == 0 {
            return;
        }
        let mut i = NEXT.load(std::sync::atomic::Ordering::Relaxed) % len;
        let mut looked = 0;
        while i < idle.0.len() && looked < IDLE_TRIMS {
            if now.saturating_sub(idle.0[i].2) >= WAITED_MS {
                looked += 1;
                if !idle.0[i].0.trim_idle() {
                    let gone = idle.0.remove(i);
                    idle.1 -= gone.1;
                    unfit.push(gone);
                    continue;
                }
            }
            i += 1;
        }
        NEXT.store(if i >= idle.0.len() { 0 } else { i }, std::sync::atomic::Ordering::Relaxed);
    }
    // (Let go outside the pool's lock.)
    drop(unfit);
}

/// A wait for a memory value recorded into list `this`, with waits cut
/// into lists (`crate::queue::cuts`). On the console the queue runs the
/// list up to the wait, stands there until the value is in memory, and
/// runs on; the list's bottom-of-pipe writes before the wait are done by
/// then, and other queues may be waiting for exactly those. So the
/// recording is cut here: the host list so far is closed and kept as a
/// part of its own ([`Part`]), the title's calls record into a new host
/// list from here on, and the wait stands before that one. A submission
/// then gives the queue the parts in order ([`detach_parts`]).
///
/// A wait before any work (the first call after a reset, or a wait right
/// after another) cuts nothing: it joins the waits before the current
/// host list.
/// shortcut: a bottom-of-pipe write is done when its part has run, not at
/// its place in the part: a queue waiting for it starts later than on the
/// console, never earlier, and nothing can wait for itself that way (a
/// part has no wait after its first work).
#[cfg(windows)]
fn cut(this: This, wait: ValueWait) {
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = fresh_list() else {
        // shortcut: without a new host list the wait stands before the part
        // it was recorded in.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("no host list for the part after a wait: the wait moves to the part's start"));
        list.gate.push(wait);
        return;
    };
    // (A wait owed goes into the part it was asked in.)
    list.quiet.ends(current);
    current.close();
    // (A new host list: its first barrier is recorded.)
    list.work.store(true, std::sync::atomic::Ordering::Relaxed);
    list.quiet.fresh();
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::info!(parts = list.earlier.len() + 2, "a list is cut at a wait for a memory value");
    }
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
    }
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
    }
}

/// Whether list `this` recorded a wait for a memory value (with waits cut
/// into lists).
#[cfg(windows)]
pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: one of our lists, closed and submitted: nothing records
    // into it.
    let list = unsafe { &*this.cast::<List>() };
    !list.earlier.is_empty() || !list.gate.is_empty()
}

/// What a queue is given for submitted lists that were cut at their waits:
/// the waits it stands at, the host lists it runs once they are met, and
/// the order those run in.
#[cfg(windows)]
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

/// Takes the host sides of the submitted `lists`, part by part ([`cut`]),
/// and leaves each list a new, closed host list for its next reset, as
/// [`detach`] does. What comes back is in the order the queue runs it: a
/// new entry starts at every part that has waits; host lists without
/// waits join the entry before them. The list's upload memory and draw
/// state (its dynamic descriptor slots) go with its last part, which runs
/// last.
/// shortcut: a list the submission names a second time runs again only if
/// it has one part and that part is in the entry being filled; otherwise
/// the second naming is dropped (logged once).
#[cfg(windows)]
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    // The lists taken: where its one host list is (entry, place), or none
    // for a list of several parts.
    let mut seen: Vec<(This, Option<(usize, usize)>)> = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(&(_, at)) = seen.iter().find(|(t, _)| *t == this) {
            match at {
                Some((entry, place)) if entry + 1 == parts.len() => parts[entry].2.push(place),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!("a list named twice by a submission that waits for memory values runs once")
                    });
                }
            }
            continue;
        }
        let Some(fresh) = successor() else {
            continue;
        };
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(host) = std::mem::replace(&mut list.host, fresh) else {
            resubmitted_without_host();
            continue;
        };
        resubmitted(&host);
        list.wanted = wanted(&host);
        let earlier = std::mem::take(&mut list.earlier);
        let gate = std::mem::take(&mut list.gate);
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let state = std::mem::take(&mut *list.state.lock().unwrap_or_else(|e| e.into_inner()));
        let single = earlier.is_empty() && gate.is_empty();
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: Default::default(),
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
            },
        ));
        let mut last = None;
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            last = Some((entry, place));
        }
        seen.push((this, if single { last } else { None }));
    }
    // (The first entry is empty if the first list begins with a wait.)
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

/// Takes the host sides of submitted lists (each once, however often the
/// submission names it) and leaves each list a new, closed host list for
/// its next reset: what was taken, and which of them run in what order.
#[cfg(windows)]
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    let mut taken: Vec<(This, Detached)> = Vec::new();
    let mut order = Vec::new();
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(i) = taken.iter().position(|(t, _)| *t == this) {
            order.push(i);
            continue;
        }
        let Some(fresh) = successor() else {
            continue;
        };
        let list = this.cast_mut().cast::<List>();
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let (host, uploads, state) = unsafe {
            let Some(host) = std::mem::replace(&mut (*list).host, fresh) else {
                resubmitted_without_host();
                continue;
            };
            resubmitted(&host);
            (*list).wanted = wanted(&host);
            let uploads =
                std::mem::take(&mut *(*list).uploads.lock().unwrap_or_else(|e| e.into_inner()));
            let state =
                std::mem::take(&mut *(*list).state.lock().unwrap_or_else(|e| e.into_inner()));
            (host, uploads, state)
        };
        order.push(taken.len());
        taken.push((
            this,
            Detached {
                host,
                _uploads: uploads,
                _state: state,
            },
        ));
    }
    (taken.into_iter().map(|(_, d)| d).collect(), order)
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

/// Lists start open, as in D3D12.
pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list(kind, allocator, pipeline, iid, out)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "console command list");
    new_list(desc.kind, allocator, pipeline, iid, out)
}

/// `pipeline` is the list's initial pipeline (null: none), bound until the
/// title sets another, as after a reset.
fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command list");
    #[cfg(windows)]
    if thin::on() {
        let mut list = boxed(kind, pipeline, true);
        list.thin.begin(kind, pipeline);
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    object::hand_out(LIST, boxed(kind, pipeline, false), iid, &LIST_IIDS, out)
}

/// A list; with `thin` one whose calls are written down (it has no host list).
fn boxed(kind: u32, pipeline: This, thin: bool) -> Box<List> {
    #[cfg(not(windows))]
    let _ = thin;
    let list = Box::new(List {
        object: match (crate::device::newer(), thin) {
            (true, false) => Object::new(&NEWER_LIST_FUNCTIONS),
            (false, false) => Object::new(&LIST_FUNCTIONS),
            #[cfg(windows)]
            (true, true) => Object::new(&NEWER_THIN_FUNCTIONS),
            #[cfg(windows)]
            (false, true) => Object::new(&THIN_FUNCTIONS),
            #[cfg(not(windows))]
            _ => Object::new(&LIST_FUNCTIONS),
        },
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        #[cfg(windows)]
        host: crate::host::host().filter(|_| !thin).and_then(|h| match h.new_list() {
            Ok(list) => Some(list),
            Err(e) => {
                tracing::warn!(error = %e, "no host command list");
                None
            }
        }),
        #[cfg(windows)]
        state: {
            let mut state = crate::draw::State::default();
            state.set_pipeline(pipeline);
            std::sync::Mutex::new(state)
        },
        #[cfg(windows)]
        earlier: Vec::new(),
        #[cfg(windows)]
        gate: Vec::new(),
        #[cfg(windows)]
        thin: Default::default(),
        #[cfg(windows)]
        wanted: 0,
        #[cfg(windows)]
        work: std::sync::atomic::AtomicBool::new(true),
        #[cfg(windows)]
        quiet: Default::default(),
    });
    #[cfg(not(windows))]
    let _ = pipeline;
    list
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}
/// Nothing is recorded, so there is nothing to free.
extern "system" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}
extern "system" fn list_type(this: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*this.cast::<List>()).kind }
}
/// Diagnostics: microseconds the title's recording thread spends doing
/// nothing in each `Close` of a command list (`VICTORY_PAD_CLOSE_US=<us>`; 0,
/// the default; with `VICTORY_AB` naming it, 20 or the variable's value, and
/// 0). As `VICTORY_PAD_US` for the submitting thread: if the frame grows by
/// about what one recording thread was delayed, the title's recording is the
/// limit. The figure is on the frame line beside `VICTORY_PAD_US`'s
/// ([`PADDED_CLOSE`], all threads). Never for play.
#[cfg(feature = "diagnostics")]
fn pad_close() {
    static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let us = *US.get_or_init(|| std::env::var("VICTORY_PAD_CLOSE_US").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    let us = match crate::ab::pick("VICTORY_PAD_CLOSE_US") {
        Some(true) if us == 0 => 20,
        Some(true) => us,
        Some(false) => 0,
        None => us,
    };
    if us == 0 {
        return;
    }
    let began = std::time::Instant::now();
    while (began.elapsed().as_micros() as u64) < us {
        std::hint::spin_loop();
    }
    PADDED_CLOSE.fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Since the last frame-rate line: nanoseconds of [`pad_close`], all threads.
#[cfg(feature = "diagnostics")]
pub(crate) static PADDED_CLOSE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

extern "system" fn close(this: This) -> HRESULT {
    let _called = crate::timeline::span("the title's Close");
    // (Timed whole with `VICTORY_SLOW_CALLS`: the list-call timing leaves
    // this call out, and most of the others timed so.)
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Close);
    #[cfg(feature = "diagnostics")]
    pad_close();
    #[cfg(windows)]
    if let Some(host) = host_list(this) {
        host.close();
    }
    // The unused end of the list's block of dynamic slots goes back
    // (`VICTORY_LIST_BLOCKS`; looked at only once a list took a block).
    #[cfg(windows)]
    if !this.is_null() && crate::draw::LIST_BLOCKS_EVER.load(std::sync::atomic::Ordering::Relaxed) {
        // SAFETY: the title passes one of our lists.
        let state = unsafe { &(*this.cast::<List>()).state };
        state.lock().unwrap_or_else(|e| e.into_inner()).closed();
    }
    S_OK
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let _called = crate::timeline::span("the title's list Reset");
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Reset);
    // A wait recorded and never submitted goes with the recording.
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|&(list, _)| list != this as usize);
    // Every submission of the list has run (submissions are waited for).
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // The parts of a recording that was cut and never submitted go with it
    // (a submission takes the parts it runs).
    #[cfg(windows)]
    {
        // SAFETY: the title passes one of our lists, and neither records
        // into it nor submits it during its reset.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.earlier.clear();
        list.gate.clear();
        // (Nothing owed goes into the recording given up.)
        list.quiet.fresh();
        // Its submission took its host list and left none
        // ([`host_at_reset`]): the one it records into from here.
        if list.host.is_none() && host_at_reset() && crate::host::host().is_some() {
            list.host = next_host_for(list.wanted);
        }
    }
    #[cfg(windows)]
    with_state(this, |host, state| {
        host.reset();
        state.reset(pipeline);
    });
    crate::pipeline::bound(pipeline);
    #[cfg(not(windows))]
    let _ = this;
    S_OK
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far).
#[cfg(windows)]
fn host_barrier(list: &crate::host::HostList, b: &Barrier) -> Option<Barrier> {
    use windows::core::Interface;
    let host = |r: This| crate::resource::host_resource(r).map(|h| h.as_raw().cast_const().cast());
    match b.kind {
        0 => {
            // A split barrier's first half: its second half transitions.
            const BEGIN_ONLY: u32 = 1;
            if b.flags & BEGIN_ONLY != 0 {
                #[cfg(feature = "diagnostics")]
                crate::barrier_census::add(crate::barrier_census::C::TitleSplit, 1);
                return None;
            }
            // shortcut: whole resources, from the state the list tracked
            // (`HostList::transition`); subresources are not told apart.
            let wanted = crate::host::texture_state(b.last as u32);
            let moved = list.transition(b.first, wanted);
            #[cfg(feature = "diagnostics")]
            crate::barrier_census::add(
                if moved.is_some() {
                    crate::barrier_census::C::TitleMoved
                } else {
                    crate::barrier_census::C::TitleThere
                },
                1,
            );
            let (texture, before) = moved?;
            Some(Barrier {
                kind: 0,
                flags: 0,
                first: texture.as_raw().cast_const().cast(),
                second: 0xffff_ffff | (u64::from(before) << 32),
                last: u64::from(crate::host::legal_state(texture, wanted)),
            })
        }
        1 => Some(Barrier {
            first: if b.first.is_null() {
                b.first
            } else {
                host(b.first)?
            },
            second: if b.second == 0 {
                0
            } else {
                host(b.second as This)? as u64
            },
            ..*b
        }),
        // UAV barriers can make more than one ([`uav_barriers`]).
        _ => None,
    }
}

/// The barriers on host resources `b` makes, pushed to `out`: none if it
/// names a resource the host GPU does not have (buffers so far), one per
/// twin for a UAV barrier on a depth texture ([`uav_barriers`]).
#[cfg(windows)]
fn host_barriers(list: &crate::host::HostList, b: &Barrier, out: &mut Vec<Barrier>) {
    if b.kind == 2 {
        uav_barriers(b, out);
    } else {
        out.extend(host_barrier(list, b));
    }
}

/// The host barriers of UAV barrier `b`: `b` itself for one on every
/// resource; for a depth texture, one on each twin its shaders write (the
/// host gives the depth texture no unordered access); else one on the
/// resource's host copy. A texture with a stencil plane has two twins, the
/// stencil plane's and the depth plane's, and the title's barrier is on the
/// whole texture, so it is on both: left on the first alone, nothing waited
/// for what shaders wrote to the depth plane (a title's tiled lighting
/// writes its material classes there, and the pass after it could read
/// them half written or the frame before's). From VIctory-Neo d533ce6d
/// (sub-north/Subsystem 664d7ec6).
#[cfg(windows)]
fn uav_barriers(b: &Barrier, out: &mut Vec<Barrier>) {
    use windows::core::Interface;
    if b.first.is_null() {
        out.push(*b);
        return;
    }
    let on = |r: &windows::Win32::Graphics::Direct3D12::ID3D12Resource| Barrier {
        first: r.as_raw().cast_const().cast(),
        ..*b
    };
    match crate::resource::twin_resource(b.first) {
        Some(twin) => {
            out.push(on(twin));
            out.extend(crate::resource::twin_plane_resource(b.first).map(on));
        }
        None => out.extend(crate::resource::host_resource(b.first).map(on)),
    }
}

/// The host textures a UAV barrier on `resource` is recorded on, as their
/// addresses: what [`barrier`] records, for tests.
#[cfg(all(test, windows))]
pub(crate) fn uav_barrier_targets(resource: This) -> Vec<usize> {
    let b = Barrier {
        kind: 2,
        flags: 0,
        first: resource,
        second: 0,
        last: 0,
    };
    let mut out = Vec::new();
    uav_barriers(&b, &mut out);
    out.iter().map(|b| b.first as usize).collect()
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

/// Returns the console's barrier "actions" (none).
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Barrier);
    // (Its transitions write nothing: `crate::quiet_waits`.)
    #[cfg(windows)]
    mark_work(this);
    #[cfg(windows)]
    if let Some(list) = host_list_quiet(this)
        && !barriers.is_null()
    {
        if count > 0 {
            with_state_unwritten(this, |_, state| state.synced());
        }
        // SAFETY: the title passes `count` barriers.
        let barriers = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        #[cfg(feature = "diagnostics")]
        {
            use crate::barrier_census::{C, add};
            add(C::TitleCalls, 1);
            add(C::TitleAlias, barriers.iter().filter(|b| b.kind == 1).count() as u64);
            add(C::TitleUav, barriers.iter().filter(|b| b.kind == 2).count() as u64);
        }
        let mut host: Vec<Barrier> = Vec::with_capacity(barriers.len());
        for b in barriers {
            host_barriers(list, b, &mut host);
        }
        // Buffers have host copies, not resources the barrier can name:
        // a barrier on one waits for every shader write before it (with
        // nothing that writes since the last, owed to the next write:
        // `crate::quiet_waits`).
        if barriers.iter().any(|b| {
            b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
        }) {
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
                crate::barrier_census::add(crate::barrier_census::C::TitleBuffers, 1);
            }
            if quiet_wait(this) {
                host.push(UAV_BARRIER);
            }
        }
        if !host.is_empty() {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
            // SAFETY: the same layout; borrowed resource pointers, never
            // released through this slice.
            let host = unsafe {
                std::slice::from_raw_parts(
                    host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                    host.len(),
                )
            };
            // SAFETY: an open list and live resources.
            unsafe { list.list.ResourceBarrier(host) };
        }
    }
    0
}

/// What a use of a title texture is, for the barrier census
/// (`crate::barrier_census`): a draw's render target or depth target, a
/// shader's read or write, a copy's or resolve's side, a host upload into it.
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Use {
    Target,
    Depth,
    Read,
    Write,
    Copy,
    Resolve,
    Upload,
}

#[cfg(all(windows, feature = "diagnostics"))]
impl Use {
    pub(crate) const ALL: [Use; 7] = [
        Use::Target,
        Use::Depth,
        Use::Read,
        Use::Write,
        Use::Copy,
        Use::Resolve,
        Use::Upload,
    ];
}

/// Moves a title texture's host copy to `state` in the list, if needed, for
/// a use of kind `how` (counted in diagnostics builds).
#[cfg(windows)]
pub(crate) fn ensure_state_as(list: &crate::host::HostList, resource: This, state: u32, how: Use) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
    let _states = crate::slow_calls::part(crate::slow_calls::Part::States);
    let moved = list.transition(resource, state);
    #[cfg(feature = "diagnostics")]
    crate::barrier_census::used(how, moved.is_some());
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
    if let Some((texture, before)) = moved {
        let state = crate::host::legal_state(texture, state);
        let barrier = crate::host::transition(texture, State(before as i32), State(state as i32));
        // SAFETY: an open list and a live texture.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
    }
}

#[cfg(windows)]
const COPY_DEST: u32 = 0x400;
#[cfg(windows)]
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
#[cfg(windows)]
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copy outside its buffer");
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { data.add(offset as usize) })
}

/// A copy of title memory that `list` records: on the card at its place in
/// the list ([`crate::host::HostList::place_copy`]), or at submission.
#[cfg(windows)]
fn buffer_copy(this: This, list: &crate::host::HostList, to: *mut u8, from: *const u8, len: usize) {
    if len == 0 {
        return;
    }
    if list.place_copy(to as usize, from as usize, len) {
        with_state(this, |_, state| state.copied());
    } else if !list.read_back_stored(to as usize, from as usize, len) {
        list.defer_copy(to, from, len);
    }
}

/// Buffer to buffer: both are host memory, copied at submission.
extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Copy);
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
    {
        buffer_copy(this, list, to, from, len as usize);
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_offset, src, src_offset, len);
}

/// Whether one of two resources is a target in a stand-in format and the
/// other is not ([`crate::resource::target_format`]): their texels differ
/// in size, so the host cannot copy between them (logged once).
#[cfg(windows)]
fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copy between a stand-in target and title-format texels skipped")
        });
    }
    unlike
}

/// Copies left out because both sides were one host texture
/// ([`copy_resource`], [`copy_texture_region`]), since the start.
#[cfg(windows)]
pub(crate) static SELF_COPIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    #[cfg(windows)]
    {
        let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Copy);
        let Some(list) = host_list(this) else {
            return;
        };
        if let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        ) {
            if unlike(dst, src) {
                return;
            }
            // Two title textures over the same memory have one host
            // texture between them: the copy would be of that texture onto
            // itself, which the host does not allow, and it would change
            // nothing. It was recorded all the same, with the texture left
            // in the source state as the copy's destination (run 205's
            // debug layer: "CopyResource with its destination in the
            // COPY_SOURCE state", 37 times, a 2560x1440 depth texture).
            // Only the two state changes and the copy are left out: what
            // is noted of the textures stays as it was. After
            // triippywhale 6e502b3b.
            let same = windows::core::Interface::as_raw(to) == windows::core::Interface::as_raw(from);
            // A source the title fills itself is uploaded first (upstream
            // PR #671): a copy read whatever the host texture held.
            if crate::texture::title_written(from) {
                crate::texture::upload(list, src, from);
            }
            // Depth textures shaders also write: what they wrote, first.
            list.twin_use(dst, false, true);
            list.twin_use(src, false, false);
            // A destination made level by level gets its levels' memory
            // ahead of this list (`crate::tiles`).
            crate::texture::card_writes(list, dst, to, None);
            crate::texture::host_written(dst);
            crate::texture::host_write_listed(list, dst);
            if same {
                SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::info!(
                        ?dst,
                        ?src,
                        "a copy between two title textures that share one host texture is left out: the first one"
                    );
                });
                return;
            }
            ensure_state_as(list, dst, COPY_DEST, Use::Copy);
            ensure_state_as(list, src, COPY_SOURCE, Use::Copy);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
            // SAFETY: an open list and live textures.
            unsafe { list.list.CopyResource(to, from) };
        } else if let (Some((to, a)), Some((from, b))) = (
            crate::resource::buffer_bytes(dst),
            crate::resource::buffer_bytes(src),
        ) {
            buffer_copy(this, list, to, from, a.min(b) as usize);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, src);
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission. Texture to buffer (read back) is not done
/// yet.
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
        use windows::core::Interface;
        const FOOTPRINT: u32 = 1;
        let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Copy);
        // SAFETY: the title passes both locations (null is tolerated).
        let (Some(list), Some(&dst), Some(&src)) =
            (host_list(this), unsafe { dst.as_ref() }, unsafe {
                src.as_ref()
            })
        else {
            return;
        };
        let Some(to) = crate::resource::host_resource(dst.resource) else {
            // Texture to buffer: a read back. The list copies the texels
            // into a host buffer of ours; once it has run they go to the
            // title's buffer (`HostList::defer_read_back`).
            // The title reads two tiny float targets back every frame (5x1
            // and 1x1 RGBA32F, 80 and 16 bytes: run 90), and read a buffer
            // nobody wrote. `VICTORY_READ_BACK=0` leaves them unmade, as
            // before.
            static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let made = read_back(list, dst, x, y, z, src, source_box);
            if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
                static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                    return;
                }
                let source = crate::resource::host_resource(src.resource).map(|r| {
                    // SAFETY: a live resource.
                    let d = unsafe { r.GetDesc() };
                    format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
                });
                tracing::info!(
                    copies = n,
                    made = ?made,
                    source = ?source,
                    source_kind = src.kind,
                    destination_kind = dst.kind,
                    destination_offset = dst.footprint.offset,
                    destination_bytes = ?dst.footprint.bytes(),
                    "a texture to buffer copy (a read back)"
                );
            }
            return;
        };
        if unlike(dst.resource, src.resource) {
            return;
        }
        let mut from = src;
        // Both sides are the same subresource of one host texture (set below).
        let mut same = false;
        let _upload; // keeps the source alive while this call records it
        #[cfg(feature = "diagnostics")]
        let mut read = None;
        if src.kind == FOOTPRINT {
            let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
                return;
            };
            let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
                return;
            };
            let buffer = match list.place_source(data as usize, bytes as usize) {
                // What shaders wrote to it, at this place of the list.
                Some(buffer) => buffer,
                None => {
                    let Some((buffer, staging)) = list.upload(host, bytes) else {
                        return;
                    };
                    // The list owns this mapped D3D12 upload buffer. Wine can
                    // report its address as MEM_FREE, so use the host-upload
                    // path.
                    list.defer_fill_buffer(&buffer, staging, data, bytes as usize);
                    buffer
                }
            };
            from.resource = buffer.as_raw().cast_const().cast();
            from.footprint.offset = 0;
            #[cfg(feature = "diagnostics")]
            {
                // SAFETY: a live buffer.
                read = Some((unsafe { buffer.GetGPUVirtualAddress() }, bytes));
            }
            _upload = buffer;
        } else {
            let Some(texture) = crate::resource::host_resource(src.resource) else {
                return;
            };
            // The same subresource of one host texture on both sides (two
            // title textures over one memory): not a copy the host allows.
            // The states and the copy are left out below; the rest is
            // noted as before.
            same = texture.as_raw() == to.as_raw()
                && src.kind != FOOTPRINT
                && dst.kind != FOOTPRINT
                && src.footprint.offset as u32 == dst.footprint.offset as u32;
            list.twin_use(src.resource, false, false);
            if crate::texture::title_written(texture) {
                crate::texture::upload(list, src.resource, texture);
            }
            if !same {
                ensure_state_as(list, src.resource, COPY_SOURCE, Use::Copy);
            }
            from.resource = texture.as_raw().cast_const().cast();
        }
        // A depth texture shaders also write: what they wrote, first (the
        // source above too).
        list.twin_use(dst.resource, false, true);
        // The first copy into a texture of the title's: what it does not
        // write is zeros, as in a texture that was an allocation of its own
        // (`VICTORY_COPY_OVER_TITLE=title`: what title memory holds, which
        // may be another texture's: specks on the waitress's forehead were
        // left in run n04). (The host
        // copy is cut from a block and held whatever lay there, and no
        // upload is made once a copy wrote it: the atlas the title copies
        // its baked decorations into, a 2048x2048 BC3 texture of which a
        // bake writes 256x256 at most, was drawn over a character's face
        // with other textures' bytes wherever nothing was baked, runs n01 and
        // textures-1.)
        static OVER: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
        let over = *OVER.get_or_init(|| match std::env::var("VICTORY_COPY_OVER_TITLE").as_deref() {
            Ok("0") => 0,
            Ok("title") => 1,
            _ => 2,
        });
        if over != 0 && crate::texture::title_written(to) && !crate::texture::host_wrote(dst.resource as usize) {
            // One a list uploaded, or a draw sampled, holds the title's.
            if over == 2 && !list.used(dst.resource as usize) && !crate::texture::is_staged(dst.resource) {
                if let Some(host) = crate::host::host() {
                    ensure_state_as(list, dst.resource, COPY_DEST, Use::Copy);
                    let _ = list.first_use(dst.resource as usize);
                    crate::texture::zeros(list, host, to);
                }
            } else {
                crate::texture::upload(list, dst.resource, to);
            }
            // (Done before the title's copy writes over it.)
            if list.used(dst.resource as usize) {
                ensure_state_as(list, dst.resource, COPY_SOURCE, Use::Copy);
            }
        }
        // A destination made level by level gets the level's memory ahead
        // of this list (`crate::tiles`): the title's bake copies each level
        // of its result into a block-compressed texture of that kind, and
        // a copy into a level without memory is dropped.
        crate::texture::card_writes(list, dst.resource, to, Some(dst.footprint.offset as u32));
        crate::texture::host_written(dst.resource);
        crate::texture::host_write_listed(list, dst.resource);
        if same {
            SELF_COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        ensure_state_as(list, dst.resource, COPY_DEST, Use::Copy);
        let mut to_location = dst;
        to_location.resource = to.as_raw().cast_const().cast();
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        #[cfg(feature = "diagnostics")]
        {
            let text = || {
                // SAFETY: a live texture; the box is the title's or null.
                let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
                format!(
                    "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                    dst.resource,
                    d.Width,
                    d.Height,
                    d.Format.0,
                    dst.kind,
                    src.resource,
                    src.kind,
                    (src.kind == FOOTPRINT).then_some(src.footprint)
                )
            };
            match read {
                Some(range) => list.note_read(text, range),
                None => list.note_op(text),
            }
        }
        const _: () =
            assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        // SAFETY: an open list; both locations in the host's layout, naming
        // live resources; the box is the title's (same layout).
        unsafe {
            list.list.CopyTextureRegion(
                (&raw const to_location).cast(),
                x,
                y,
                z,
                (&raw const from).cast(),
                host_box,
            )
        };
    }
    #[cfg(not(windows))]
    let _ = (this, dst, x, y, z, src, source_box);
}

/// Records a texture to buffer copy (a read back) of [`copy_texture_region`]
/// into `list`, or says why not.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)] // the method's own arguments
fn read_back(
    list: &crate::host::HostList,
    dst: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_READ_BACK").is_none_or(|v| v != "0")) {
        return Err("switched off");
    }
    if dst.kind != FOOTPRINT || src.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    if (x, y, z) != (0, 0, 0) {
        return Err("a destination corner other than the footprint's");
    }
    let host = crate::host::host().ok_or("no host")?;
    let (footprint, [size, row, rows, pitch]) = dst.footprint.host_rows().ok_or("an unknown format")?;
    // The title's buffer holds every row at its own pitch.
    let bytes = pitch * (rows - 1) + row;
    let data = buffer_range(dst.resource, dst.footprint.offset, bytes).ok_or("a destination outside its buffer")?;
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    let buffer = host.read_back_buffer(size).ok_or("no read-back buffer")?;
    // As a texture source of any copy: what shaders wrote to a depth twin
    // and what the title wrote itself first, then the state.
    list.twin_use(src.resource, false, false);
    if crate::texture::title_written(texture) {
        crate::texture::upload(list, src.resource, texture);
    }
    ensure_state_as(list, src.resource, COPY_SOURCE, Use::Copy);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {rows} rows of {row} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, dst.footprint.offset
        )
    });
    // SAFETY: an open list; both locations in the host's layout (asserted
    // in `copy_texture_region`), naming a live texture and our buffer, which
    // the list keeps until it is reset; the box is the title's.
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.defer_read_back(buffer, data, [row as usize, rows as usize, pitch as usize]);
    Ok(())
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Copy);
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_resource(dst),
            crate::resource::host_resource(src),
        )
    {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOLVE_MODE_AVERAGE, ID3D12GraphicsCommandList1,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::Interface;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        // Depth textures shaders also write: what they wrote, first.
        list.twin_use(dst, false, true);
        list.twin_use(src, false, false);
        // As for a copy (`crate::tiles`).
        crate::texture::card_writes(list, dst, to, Some(dst_sub));
        ensure_state_as(list, dst, RESOLVE_DEST, Use::Resolve);
        ensure_state_as(list, src, RESOLVE_SOURCE, Use::Resolve);
        crate::texture::host_written(dst);
        crate::texture::host_write_listed(list, dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        // SAFETY: an open list and live textures; the region is inside both.
        unsafe {
            let (a, b) = (to.GetDesc(), from.GetDesc());
            let format = if crate::resource::stands_in(dst) { a.Format } else { DXGI_FORMAT(format as i32) };
            if (a.Width, a.Height) == (b.Width, b.Height) {
                list.list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format);
            } else if let Ok(list1) = list.list.cast::<ID3D12GraphicsCommandList1>() {
                // The console clips a larger source to the destination.
                let rect = RECT {
                    left: 0,
                    top: 0,
                    right: a.Width.min(b.Width) as i32,
                    bottom: a.Height.min(b.Height) as i32,
                };
                list1.ResolveSubresourceRegion(
                    to,
                    dst_sub,
                    0,
                    0,
                    from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                );
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (this, dst, dst_sub, src, src_sub, format);
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Clear);
        let (Some(list), Some(record)) = (host_list(this), crate::descriptor::rtv_record(handle))
        else {
            return;
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return;
        };
        // SAFETY: the title passes four floats (null is tolerated).
        let Some(color) = (unsafe { color.as_ref() }) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const RENDER_TARGET: u32 = 0x4;
        let rtv = host.rtv(Some(texture), record.desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            if let Some((_, before)) = list.transition(record.resource, RENDER_TARGET) {
                use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES as State;
                list.list.ResourceBarrier(&[crate::host::transition(
                    texture,
                    State(before as i32),
                    State(RENDER_TARGET as i32),
                )]);
            }
            list.list.ClearRenderTargetView(rtv, color, rects);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, handle, color, count, rects);
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
        let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Clear);
        let (Some(list), Some(record)) = (host_list(this), crate::descriptor::dsv_record(handle))
        else {
            return;
        };
        let (Some(texture), Some(host)) = (
            crate::resource::host_resource(record.resource),
            crate::host::host(),
        ) else {
            return;
        };
        let rects = (count > 0 && !rects.is_null()).then(|| {
            // SAFETY: the title passes `count` rectangles, laid out as the host's.
            unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
        });
        const DEPTH_WRITE: u32 = 0x10;
        // A depth texture shaders also write: what they wrote, first (the
        // clear may be of one slice or of some rectangles).
        list.twin_use(record.resource, false, true);
        ensure_state_as(list, record.resource, DEPTH_WRITE, Use::Depth);
        if crate::resource::depth_and_unordered(record.resource) {
            crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let dsv = host.dsv(texture, record.depth_desc().as_ref());
        // SAFETY: an open list, a fresh view of a live texture.
        unsafe {
            list.list
                .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(flags as i32 & 3), depth, stencil, rects)
        };
    }
    #[cfg(not(windows))]
    let _ = (this, handle, flags, depth, stencil, count, rects);
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (if mapped).
extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Copy);
    #[cfg(windows)]
    if let Some(list) = host_list(this)
        && dst != 0
        && src != 0
    {
        let len = len as usize;
        if list.place_copy(dst as usize, src as usize, len) {
            with_state(this, |_, state| state.copied());
            return;
        }
        // As a buffer copy is (`VICTORY_MEMORY_COPY_STEP=1`): a step that
        // tells the write watch where it wrote, so the submission's one
        // asking stands and only the textures it overlaps are due again. As
        // a step of ours (unset), every later flush of the submission asked
        // the kernel again and every texture was due again (list review
        // SP-2). Its copy takes the mapped parts of both ranges, where the
        // step of ours took nothing unless both were wholly committed.
        if memory_copy_step() {
            list.defer_copy(dst as *mut u8, src as *const u8, len);
            return;
        }
        list.defer(move || {
            // (Its source is not known before the step runs: counted only,
            // `VICTORY_WC_READS`; `VICTORY_MEMORY_COPY_STEP=1` makes it a
            // copy that `VICTORY_WC_BACK_ON_READ` brings back for.)
            crate::wc::seen_at(crate::wc::Read::Copy, src as usize, len);
            if crate::texture::committed(src as *const u8, len)
                && crate::texture::committed(dst as *const u8, len)
            {
                // SAFETY: both ranges are committed title memory.
                unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
            }
            // (`VICTORY_ASK_SHARED`: what this step wrote, and nothing else.)
            crate::watch::run_wrote(dst as usize, len);
        });
    }
    #[cfg(not(windows))]
    let _ = (this, dst, src, len);
}

/// Whether `CopyMemoryToMemoryX` is deferred as a buffer copy is
/// ([`copy_memory`]; `VICTORY_MEMORY_COPY_STEP=1`, also by `VICTORY_AB`).
#[cfg(windows)]
fn memory_copy_step() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_MEMORY_COPY_STEP") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_MEMORY_COPY_STEP").is_some_and(|v| v == "1"))
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX(x, y, z, flags)`: a dispatch with console flags, of which the
/// host follows one: the counts are threads, not groups (`draw.rs`
/// `THREAD_DIMENSIONS`; the ray-tracing structure builder dispatches this way).
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    count_dispatch();
    #[cfg(windows)]
    with_state_quiet(this, |list, s| {
        if !s.drops_early() {
            may_record(this);
        }
        s.dispatch(list, x, y, z, flags)
    });
    #[cfg(not(windows))]
    let _ = (this, x, y, z, flags);
}

/// `BeginQuery`/`EndQuery(heap, type, index)`: queries are answered when
/// resolved.
extern "system" fn query_mark(_: This, _heap: This, _kind: u32, _index: u32) {}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Timestamps
/// (type 2) are the GPU clock then; occlusion counts (0) say a million
/// samples passed and binary occlusion (1) visible, so nothing is culled
/// by a query.
/// shortcut: no query runs on the host GPU; results are plausible values,
/// not measured ones (time spans come out as the submission's length).
extern "system" fn resolve_queries(
    this: This,
    _heap: This,
    kind: u32,
    _first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    const OCCLUSION: u32 = 0;
    const BINARY: u32 = 1;
    const TIMESTAMP: u32 = 2;
    const PIPELINE_STATISTICS: u32 = 3;
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    let Some(end) = offset.checked_add(u64::from(count) * bytes) else {
        return;
    };
    if end > size {
        return;
    }
    for i in 0..u64::from(count) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            defer_write(this, at as u64, what, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table(f)
};

extern "system" fn set_pipeline(this: This, pipeline: This) {
    crate::pipeline::bound(pipeline);
    // (Its draws are looked at anew: `crate::quiet_waits`.)
    #[cfg(windows)]
    if !this.is_null() {
        // SAFETY: the title passes one of our lists.
        unsafe { &(*this.cast::<List>()).quiet }.pipeline();
    }
    #[cfg(windows)]
    with_state_quiet(this, |_, state| state.set_pipeline(pipeline));
    #[cfg(not(windows))]
    let _ = this;
}

/// Pipeline syncs: waits for earlier work and cache flushes, at the top or
/// bottom of the pipe `(flags, control, address, size)`. The host orders
/// nothing between dispatches by itself: what shaders wrote is waited for
/// here as at the title's barriers (the ray-tracing structure builder has
/// no other wait between its stages).
/// (Arguments may be what earlier shaders wrote from here on:
/// `State::synced`.)
extern "system" fn sync(this: This, flags: u32, control: u32, address: u64, size: u64) {
    #[cfg(windows)]
    {
        let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Barrier);
        with_state_quiet(this, |_, state| state.synced());
        if let Some(list) = host_list_quiet(this) {
            use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
            #[cfg(feature = "diagnostics")]
            {
                // The shapes of the title's calls, each once.
                static SEEN: std::sync::Mutex<Vec<(u32, u32, bool)>> = std::sync::Mutex::new(Vec::new());
                let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
                let shape = (flags, control, address == 0);
                if seen.len() < 64 && !seen.contains(&shape) {
                    seen.push(shape);
                    tracing::info!(
                        flags = format_args!("{flags:#x}"),
                        control = format_args!("{control:#x}"),
                        address = format_args!("{address:#x}"),
                        size = format_args!("{size:#x}"),
                        "a pipeline sync"
                    );
                }
                crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
                if crate::barrier_census::on() {
                    crate::barrier_census::sync(flags, control);
                }
                // Timing only: `VICTORY_BARRIER_TEST=syncs` (bit 2).
                if crate::copystat::barrier_test() & 4 != 0 {
                    return;
                }
            }
            // (Nothing recorded since the last such wait: none needed,
            // with `VICTORY_BARRIER_IDLE`; nothing that writes: owed to the
            // next write, with `VICTORY_QUIET_WAITS`.)
            if barrier_wanted(this) && quiet_wait(this) {
                // SAFETY: the same layout; no resource named.
                let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
                // SAFETY: an open list.
                unsafe { list.list.ResourceBarrier(&[barrier]) };
            }
        }
    }
    let _ = (this, flags, control, address, size);
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

#[cfg(windows)]
use crate::upload::Upload;

/// The memory of [`allocate_upload`] where no host GPU reads it by address.
#[cfg(not(windows))]
struct Upload(Vec<u8>);

#[cfg(not(windows))]
impl Upload {
    fn new(len: usize) -> Option<Upload> {
        Some(Upload(vec![0; len]))
    }
    fn start(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions there (and wrote through our old
/// `E_NOTIMPL` as a pointer).
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    at
}

/// Part 3's P9. Newer lists' 0x470 `OMSetSampleMaskX(mask)`, from the title's
/// state flush: which samples of each pixel of a 2x2 quad the draws after it
/// may write, 16 bits a pixel. The title fades between an object's levels of
/// detail with it: the two levels are drawn with complementary masks, a pixel
/// of each quad more every few frames. Ignored, both levels drew every pixel
/// (expected to be the plants and trees that flicker between levels; not
/// confirmed in a run yet).
///
/// The host's targets have one sample, so a pixel is kept by its sample 0 bit
/// (`victory_shader::emit::quad_pixels`). A host pipeline's sample mask is per
/// sample and the same for every pixel, so a draw under a mask that leaves
/// pixels out takes its pipeline's masked twin, whose pixel shader discards
/// them by a dword of its root constants (`victory_shader::emit::USER_PIXEL_MASK`,
/// `crate::draw::State::set_sample_mask`); the twin is made on the first such
/// draw, and the title's pipeline draws every pixel until it is there. Draws
/// without a pixel shader (depth only) are not masked. The first mask that
/// leaves pixels out is logged. `VICTORY_SAMPLE_MASK=0`: ignored, as before
/// ([`crate::pipeline::sample_mask_on`]).
///
/// From trustno1-coder/VIctory-NVIDIA 0938dd9 ("Sample mask: masked draws
/// discard the pixels OMSetSampleMaskX leaves out") with another fork's corrections (both GPL-3.0): the masked pixel shader reads the
/// position from the row the vertex or mesh shader writes it in, and the twin
/// follows the formats of the bound targets as the title's pipeline does.
extern "system" fn sample_mask_x(this: This, mask: u64) {
    if !crate::pipeline::sample_mask_on() {
        return;
    }
    #[cfg(windows)]
    with_state_quiet(this, |_, s| s.set_sample_mask(mask));
    #[cfg(not(windows))]
    let _ = this;
    use std::sync::atomic::{AtomicBool, Ordering};
    static SEEN: AtomicBool = AtomicBool::new(false);
    if victory_shader::emit::quad_pixels(mask).is_some() && !SEEN.swap(true, Ordering::Relaxed) {
        tracing::info!(
            mask = format_args!("{mask:#018x}"),
            "a sample mask that leaves pixels out: draws under it discard those pixels (VICTORY_SAMPLE_MASK=0: ignored)"
        );
    }
}

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth order and shading rate hints): any arguments,
/// nothing returned.
extern "system" fn ignored_state(_: This) {}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
#[cfg(windows)]
mod state {
    use super::{This, with_state_quiet, with_state_unwritten};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "system" fn topology(this: This, topology: u32) {
        with_state_unwritten(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        // (Through the draw state, which keeps them for the host list
        // that continues this one after a cut: `State::replay`.)
        with_state_unwritten(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        with_state_unwritten(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        with_state_unwritten(this, |list, s| {
            // SAFETY: the title passes four floats or null.
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        with_state_unwritten(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
        with_state_unwritten(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_state_quiet(this, |_, s| s.set_heaps(items(heaps, count)));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        with_state_quiet(this, |_, s| s.set_table(true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        with_state_quiet(this, |_, s| s.set_table(false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_state_quiet(this, |_, s| s.set_constants(true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_state_quiet(this, |_, s| s.set_constants(false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_state_quiet(this, |_, s| {
            s.set_constants(true, slot, items(values, count), offset)
        });
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        with_state_quiet(this, |_, s| {
            s.set_constants(false, slot, items(values, count), offset)
        });
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        with_state_quiet(this, |_, s| s.set_view(true, slot, address));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        with_state_quiet(this, |_, s| s.set_view(false, slot, address));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        // SAFETY: the title passes a view or null.
        with_state_quiet(this, |_, s| s.set_index_buffer(unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        with_state_quiet(this, |_, s| {
            if views.is_null() {
                s.clear_vertex_buffers(start, count);
            } else {
                s.set_vertex_buffers(start, items(views, count));
            }
        });
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size (128 bytes).
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let handles: Vec<u64> = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            (0..u64::from(count)).map(|i| first + 128 * i).collect()
        } else {
            items(handles, count).to_vec()
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        with_state_unwritten(this, |list, s| s.set_targets(list, &handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state_unwritten(this, |list, s| {
            super::quiet_draw(this, list, s);
            s.draw(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        super::count_dispatch();
        with_state_quiet(this, |list, s| {
            if !s.drops_early() {
                super::may_record(this);
            }
            s.dispatch(list, x, y, z, 0)
        });
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, "a mesh dispatch with y or z groups"));
        }
        with_state_unwritten(this, |list, s| {
            super::quiet_draw(this, list, s);
            s.dispatch_mesh(list, x)
        });
    }
    /// `DispatchMeshX(x, flags, records, payload)`: `x` groups; `flags` 1
    /// launches the amplification stage, which writes its records (for a
    /// later indirect call) at `records` and its payload at `payload`; 0
    /// launches the mesh stage (a mesh stage may read a payload there).
    /// shortcut: an amplification launch (`records` not 0) is dropped, with a
    /// warning the first time; the title has no amplification stage. Its
    /// flags and payload are not used.
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        super::count_draw();
        if indirect != 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("mesh dispatches that launch an amplification stage dropped"));
            return;
        }
        with_state_unwritten(this, |list, s| {
            super::quiet_draw(this, list, s);
            s.dispatch_mesh(list, x)
        });
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::count_draw();
        with_state_unwritten(this, |list, s| {
            super::quiet_draw(this, list, s);
            s.draw_indexed(list, indices, instances, first, base, first_instance)
        });
    }
}

/// Without a host GPU every draw state call is ignored.
#[cfg(not(windows))]
mod state {
    pub(super) use super::dispatch;
    pub(super) use super::draw;
    pub(super) use super::draw as draw_indexed;
    pub(super) use super::draw as dispatch_mesh;
    pub(super) use super::draw as dispatch_mesh_x;
    pub(super) use super::ignored_state as blend_factor;
    pub(super) use super::ignored_state as compute_constant;
    pub(super) use super::ignored_state as compute_constants;
    pub(super) use super::ignored_state as compute_table;
    pub(super) use super::ignored_state as compute_view;
    pub(super) use super::ignored_state as graphics_constant;
    pub(super) use super::ignored_state as graphics_constants;
    pub(super) use super::ignored_state as graphics_table;
    pub(super) use super::ignored_state as graphics_view;
    pub(super) use super::ignored_state as heaps;
    pub(super) use super::ignored_state as index_buffer;
    pub(super) use super::ignored_state as scissors;
    pub(super) use super::ignored_state as stencil_ref;
    pub(super) use super::ignored_state as depth_bounds;
    pub(super) use super::ignored_state as targets;
    pub(super) use super::ignored_state as topology;
    pub(super) use super::ignored_state as vertex_buffers;
    pub(super) use super::ignored_state as viewports;
}

fn count_draw() {
    DRAWS.add(1);
}

/// Draws of the kinds the host does not run yet (indirect, mesh), and
/// dispatches, counted per frame for the log.
/// shortcut: dropped until their shaders translate (decision 0007).
#[cfg(not(windows))]
extern "system" fn draw(_: This) {
    count_draw();
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (title+0x2479466, 2026-11-24)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`).
/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    count_draw();
    let Some((stride, args)) = crate::signature::layout(signature) else {
        return;
    };
    let address = crate::resource::buffer_bytes(arguments).map(|(p, _)| p as u64 + offset);
    let counter = crate::resource::buffer_bytes(count).map(|(p, _)| p as u64 + count_offset);
    let mut ran = false;
    // Dropped on purpose before it recorded anything (a skipped shader, the
    // structure builder off): counted under its reason already.
    #[cfg(all(windows, feature = "diagnostics"))]
    let mut dropped_early = false;
    #[cfg(windows)]
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        with_state_quiet(this, |list, s| {
            let early = s.drops_early();
            #[cfg(feature = "diagnostics")]
            {
                dropped_early = early;
            }
            if !early {
                if kind == DISPATCH {
                    may_record(this);
                } else {
                    // (A draw writes only if its shaders store:
                    // `crate::quiet_waits`.)
                    mark_work(this);
                    quiet_draw(this, list, s);
                }
            }
            ran = s.execute_indirect(list, (kind, stride, max), address, counter);
        });
    } else {
        #[cfg(all(windows, feature = "diagnostics"))]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if ran {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // (With `VICTORY_DROPS_QUICK`: not the lock of the signatures seen, for
    // each of the ray-tracing list's some thousand a frame.)
    #[cfg(all(windows, feature = "diagnostics"))]
    if dropped_early && crate::pipeline::drops_quick() {
        return;
    }
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::info!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution dropped (first time for this signature)"
        );
    }
}

/// Indirect executions dropped since the last call.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    DISPATCHES.add(1);
}
#[cfg(not(windows))]
extern "system" fn dispatch(_: This) {
    count_dispatch();
}
/// Draws recorded since the start (never reset: [`take_counts`] keeps its own
/// mark, so that [`draws_so_far`] can be read beside it).
static DRAWS: crate::striped::Striped = crate::striped::Striped::new();
static DRAWS_TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DISPATCHES: crate::striped::Striped = crate::striped::Striped::new();

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    // (Each slot only grows, so a later sum is never below an earlier one.)
    let draws = DRAWS.load();
    let since = draws.saturating_sub(DRAWS_TAKEN.swap(draws, std::sync::atomic::Ordering::Relaxed));
    (since, DISPATCHES.take())
}

/// Draws recorded since the start (`driver_background` tells the world
/// from loading screens and menus by them).
#[cfg(windows)]
pub(crate) fn draws_so_far() -> u64 {
    DRAWS.load()
}

/// A GPU wait for a memory value: the list's commands after it run when
/// the 32 or 64 bits at `address` compare as asked with `reference`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    wide: bool,
}

impl ValueWait {
    /// Whether the memory holds what is waited for now.
    /// shortcut: the comparison codes are taken to be the comparison
    /// functions' (1 never .. 8 always, value against reference); one not
    /// known counts as met, and so does memory that is not mapped.
    ///
    /// The value is read through the kernel, which reports memory that is
    /// not there instead of faulting (as the copies of title memory are
    /// read, `crate::host::copy_mapped`). Asking Windows first whether the
    /// memory is committed (`VirtualQuery`) walks the page tables to the
    /// end of the region: the title keeps these values in a 1.1 GB
    /// allocation (0xd00000000), where one question took about 8 ms, and a
    /// queue asks at every submission and every signal, for each queue that
    /// stands at a wait (the title has five queues). That was
    /// 1.0-2.2 s of every cutscene frame on the thread that submits (runs
    /// 36-49: "between its submissions ... kernel"; 47 of 110 looks at
    /// that thread in run 49 found it in this question).
    /// `VICTORY_WAIT_ASK=1` asks first, as before.
    pub(crate) fn met(&self) -> bool {
        #[cfg(all(windows, feature = "diagnostics"))]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(all(windows, feature = "diagnostics"))]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let bytes = if self.wide { 8 } else { 4 };
        if self.address == 0 {
            return true;
        }
        static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ASK.get_or_init(|| std::env::var_os("VICTORY_WAIT_ASK").is_some_and(|v| v == "1"))
            && !crate::texture::committed(self.address as *const u8, bytes)
        {
            return true;
        }
        // (A value a shader wrote and left on the card reads old: counted,
        // `VICTORY_WC_READS`.)
        crate::wc::seen_at(crate::wc::Read::Wait, self.address as usize, bytes);
        // The low `bytes` bytes; the rest stays zero.
        let mut raw = [0u8; 8];
        if !crate::host::read_into(self.address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    /// Where the value waited for is: address and bytes.
    #[cfg(windows)]
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.wide { 8 } else { 4 })
    }

    /// Whether the wait is met with `value` at its address (its low half
    /// for a 32-bit wait).
    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let (value, reference) = if self.wide {
            (value, self.reference)
        } else {
            (value & 0xFFFF_FFFF, self.reference & 0xFFFF_FFFF)
        };
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

/// The waits lists recorded since their last reset, by list.
static VALUE_WAITS: std::sync::Mutex<Vec<(usize, ValueWait)>> = std::sync::Mutex::new(Vec::new());

/// The waits of the submitted `lists` that are not met yet (taken from
/// them): what the console's GPU would stop at. The title orders work
/// between its queues this way (the title: the compute queue's
/// lighting passes wait for a value the graphics queue's depth pass writes
/// at the bottom of the pipe; run at once, they read a cleared depth
/// buffer and nothing was lit).
/// shortcut: a wait holds its whole list (and submission) back, not only
/// the commands after it.
pub(crate) fn unmet_waits(lists: &[This]) -> Vec<ValueWait> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut unmet = Vec::new();
    waits.retain(|&(list, wait)| {
        if !lists.iter().any(|&l| l as usize == list) {
            return true;
        }
        if !wait.met() {
            unmet.push(wait);
        }
        false
    });
    unmet
}

/// The waits each of the submitted `lists` recorded (taken from them),
/// met or not, at the list's first place in the submission.
#[cfg(windows)]
pub(crate) fn waits_by_list(lists: &[This]) -> Vec<Vec<ValueWait>> {
    let mut waits = VALUE_WAITS.lock().unwrap_or_else(|e| e.into_inner());
    let mut by = vec![Vec::new(); lists.len()];
    waits.retain(|&(list, wait)| {
        match lists.iter().position(|&l| l as usize == list) {
            Some(i) => {
                by[i].push(wait);
                false
            }
            None => true,
        }
    });
    by
}

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, wide: bool) {
    let wait = ValueWait {
        address,
        comparison,
        reference,
        wide,
    };
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
        tracing::info!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            wide,
            met = wait.met(),
            "a list waits for a memory value"
        );
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} wide {wide} met {}",
                wait.met()
            )
        });
    }
    // The list is cut here, and the wait stands before what follows.
    #[cfg(windows)]
    if crate::queue::cuts() {
        cut(this, wait);
        return;
    }
    VALUE_WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((this as usize, wait));
}
extern "system" fn wait_value(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, false);
}
extern "system" fn wait_value64(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, true);
}

/// The enhanced barriers `(group count, groups)`: buffer, texture and
/// global barriers with layouts instead of states. Every host use of a
/// title texture (clears, copies) moves its host copy to the state it needs
/// first, so only their ordering matters: one barrier on every shader
/// write (the title's buffer barriers order compute passes), or with
/// `VICTORY_GROUPS_NOTHING_BEFORE` / `VICTORY_GROUPS_SCOPED` what the
/// barriers' own scopes ask for ([`groups`], [`groups_recorded`]).
extern "system" fn barrier_groups(this: This, count: u32, given: *const u8) {
    // Diagnostics: counted (and left out under `VICTORY_BARRIER_TEST=groups`,
    // `groups_recorded`).
    #[cfg(all(windows, feature = "diagnostics"))]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
    }
    #[cfg(windows)]
    let _whole = crate::slow_calls::whole(crate::slow_calls::Method::Barrier);
    #[cfg(windows)]
    if count > 0
        && let Some(list) = host_list_quiet(this)
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
        with_state_quiet(this, |_, state| state.synced());
        // (Nothing recorded since the last such wait: none needed, with
        // `VICTORY_BARRIER_IDLE`; the ray-tracing structure builder's
        // stages, dropped while it is off, leave the title's groups between
        // them back to back.)
        if !barrier_wanted(this) {
            return;
        }
        if groups_recorded(list, count, given) {
            return;
        }
        // (Nothing that writes since the last one recorded: owed to the
        // next write, with `VICTORY_QUIET_WAITS`.)
        if !quiet_wait(this) {
            return;
        }
        #[cfg(feature = "diagnostics")]
        crate::barrier_census::add(crate::barrier_census::C::GroupsFull, 1);
        // SAFETY: the same layout; no resource named.
        let barrier = unsafe { std::mem::transmute::<Barrier, D3D12_RESOURCE_BARRIER>(UAV_BARRIER) };
        // SAFETY: an open list.
        unsafe { list.list.ResourceBarrier(&[barrier]) };
    }
    #[cfg(not(windows))]
    let _ = (this, count, given);
}

/// [`barrier_groups`]' wait, when it is not the UAV barrier on everything:
/// true if the call is done, with nothing recorded (no barrier names an
/// earlier stage, `VICTORY_GROUPS_NOTHING_BEFORE`) or one global barrier of
/// the barriers' scopes (`VICTORY_GROUPS_SCOPED`, `_EXACT`; [`groups`]).
/// Diagnostics builds read every call, for the barrier census, and leave the
/// wait out under `VICTORY_BARRIER_TEST=groups` (timing only).
#[cfg(windows)]
fn groups_recorded(list: &crate::host::HostList, count: u32, given: *const u8) -> bool {
    use groups::Order;
    let (nothing, scoped) = (groups::nothing_before(), groups::scoped());
    // Diagnostics builds read the groups for the census by shape
    // (`VICTORY_BARRIER_CENSUS`) and for `VICTORY_BARRIER_TEST=groups` only
    // when asked: on the recording threads, every call.
    #[cfg(feature = "diagnostics")]
    let (census, test) = (crate::barrier_census::on(), crate::copystat::barrier_test() & 1 != 0);
    #[cfg(not(feature = "diagnostics"))]
    let (census, test) = (false, false);
    if !census && !test && !nothing && scoped.is_none() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    let mut seen = Vec::new();
    // SAFETY: the title passes `count` groups (or none at all from a thin
    // list's stream, `thin`: read as not read).
    let folded = unsafe {
        groups::fold(count, given, |_kind, _scopes, _layouts| {
            #[cfg(feature = "diagnostics")]
            if census {
                seen.push((_kind, _scopes, _layouts));
            }
        })
    };
    #[cfg(feature = "diagnostics")]
    {
        if census {
            crate::barrier_census::groups(&seen, folded.order(true));
        }
        if test {
            return true;
        }
    }
    match folded.order(scoped.unwrap_or(true)) {
        Order::Nothing if nothing => {
            #[cfg(feature = "diagnostics")]
            crate::barrier_census::add(crate::barrier_census::C::GroupsNone, 1);
            true
        }
        Order::Scoped(s) if scoped.is_some() => {
            // SAFETY: an open list.
            let done = unsafe { groups::record_scoped(&list.list, s) };
            #[cfg(feature = "diagnostics")]
            crate::barrier_census::add(
                if done {
                    crate::barrier_census::C::GroupsScoped
                } else {
                    crate::barrier_census::C::GroupsNoEnhanced
                },
                1,
            );
            done
        }
        Order::Unknown(why) => {
            let _ = why;
            false
        }
        _ => false,
    }
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: done when the list has run, as the GPU would. Flag 1 writes the
/// GPU timestamp instead (64-bit form), flag 2 the system timestamp.
/// (`flush` is not decoded: counted by shape in diagnostics builds,
/// `crate::told`, plan item M4.)
extern "system" fn write32(this: This, address: u64, value: u32, flush: u32, flags: u32) {
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::told::write_called(32, flush, flags);
    let _ = (flush, flags);
    defer_write(this, address, Written::Value(u64::from(value)), 4);
    value_written(this, address, u64::from(value));
}
extern "system" fn write64(this: This, address: u64, value: u64, flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    #[cfg(all(windows, feature = "diagnostics"))]
    crate::told::write_called(64, flush, flags);
    let _ = flush;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    defer_write(this, address, what, 8);
    if let Written::Value(value) = what {
        value_written(this, address, value);
    }
}

/// The title wrote a value at the bottom of the pipe (not a timestamp, not
/// a query result): listed (diagnostics), and with `VICTORY_CUT_WRITES=1`
/// the host list is cut right behind it, so that the value is stored when
/// the card has run the list up to there, as on the console, and not when
/// the whole list has run. Lists of other queues wait for these values
/// (the title: the compute list that builds the depth pyramid
/// waits for one, and the meshlet culling of the same frame reads that
/// pyramid). Off by default: every such write then ends a host list, and
/// each part is a submission of its own.
fn value_written(this: This, address: u64, value: u64) {
    #[cfg(windows)]
    {
        if address == 0 || this.is_null() {
            return;
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = value;
        #[cfg(feature = "diagnostics")]
        if let Some(host) = host_list(this) {
            crate::capture::op(std::ptr::from_ref(host) as usize, || {
                format!("WRITE VALUE at {address:#x} value {value:#x}")
            });
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_CUT_WRITES").is_some_and(|v| v == "1"))
            || !crate::queue::cuts()
        {
            return;
        }
        // SAFETY: the title passes one of our lists; a list is recorded by
        // one thread at a time and is not submitted while it records.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(current) = list.host.as_ref() else {
            return;
        };
        let Some(fresh) = fresh_list() else {
            return;
        };
        // (A wait owed goes into the part it was asked in.)
        list.quiet.ends(current);
        current.close();
        // (A new host list: its first barrier is recorded.)
        list.work.store(true, std::sync::atomic::Ordering::Relaxed);
        list.quiet.fresh();
        if let Some(done) = list.host.replace(fresh) {
            // The part so far keeps its waits; nothing stands before the
            // next one but this part itself.
            let waits = std::mem::take(&mut list.gate);
            list.earlier.push(Part { waits, host: done });
        }
        if let Some(host) = list.host.as_ref() {
            list.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replay(host);
        }
    }
    #[cfg(not(windows))]
    let _ = (this, address, value);
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    #[cfg(windows)]
    if let Some(list) = host_list(this) {
        list.defer_write(address as *mut u8, what, bytes);
        return;
    }
    let _ = this;
    // Without a host GPU nothing runs later: write now.
    what.write(address as *mut u8, bytes);
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 52] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_view as *const ()),       // 0x158 SRV
    (44, state::graphics_view as *const ()),      // 0x160 SRV
    (45, state::compute_view as *const ()),       // 0x168 UAV
    (46, state::graphics_view as *const ()),      // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, state::depth_bounds as *const ()),       // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait_value as *const ()),                // 0x238, 32 bits
    (72, wait_value64 as *const ()),              // 0x240, 64 bits
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, ignored_state as *const ()),            // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, query_mark as *const ()),             // 0xe0 BeginQuery
    (29, query_mark as *const ()),             // 0xe8 EndQuery
    (30, resolve_queries as *const ()),        // 0xf0
    (78, dispatch_x as *const ()),             // 0x270
    (98, state::dispatch_mesh_x as *const ()), // 0x310
    (99, driver_hint as *const ()),            // 0x318
    // Pipeline syncs at the top and bottom of the pipe, 0x408 and 0x410.
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists have two more methods in the console part of the
/// base list, after the clears (0x198/0x1a0 as before) and before
/// ExecuteIndirect, which moved from 0x1d8 to 0x1e8: every slot from 0x1d8
/// on is two later (taken here as starting exactly at 0x1d8). Inferred from
/// The title's call shapes: ExecuteIndirect 0x1e8, bottom-of-pipe
/// writes 0x238/0x240, waits 0x248/0x250, depth bounds 0x230, shading rate
/// 0x3f0/0x400, syncs 0x418/0x420, ResetX 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have. 0x490: the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (title+0x95e0 builds them). 0x470:
/// `OMSetSampleMaskX(u64)`, called from the title's state flush
/// ([`sample_mask_x`], part 3's P9). 0x4a0: [`allocate_upload`].
const NEWER_METHODS: [(usize, *const ()); 3] = [
    (142, sample_mask_x as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));
/// Of lists whose calls are written down.
#[cfg(windows)]
static THIN_FUNCTIONS: Table<160> = Table(thin::table(false));
#[cfg(windows)]
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin::table(true));

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::slot;

    /// The frame line's draws since the last line, with the running total
    /// (`driver_background`'s) left as it was.
    #[cfg(windows)]
    #[test]
    fn taking_the_counts_leaves_the_total_running() {
        let before = draws_so_far();
        let _ = take_counts();
        for _ in 0..3 {
            count_draw();
        }
        let (taken, _) = take_counts();
        // (Other tests may record draws meanwhile: at least ours.)
        assert!(taken >= 3, "the draws since the last take: {taken}");
        assert!(draws_so_far() >= before + 3, "taking the counts does not reset the total");
    }

    /// [`recycle_one_lock`]'s one putting in keeps to the pool's cap on
    /// entries and on bytes, in order, and gives back what does not fit.
    #[test]
    fn lists_put_in_at_once_keep_to_the_cap() {
        let mut pool: (Vec<(u32, u64)>, u64) = (vec![(0, 10)], 10);
        let unfit = admit(&mut pool, vec![(1, 20), (2, 30), (3, 5), (4, 1)], |e| e.1, (4, 50));
        // 10 + 20 = 30, 30 more would be 60: out; 5 in (35), then the pool is full.
        assert_eq!(pool.0, [(0, 10), (1, 20), (3, 5), (4, 1)]);
        assert_eq!(pool.1, 36);
        assert_eq!(unfit, [(2, 30)]);
        let unfit = admit(&mut pool, vec![(5, 0)], |e| e.1, (4, 50));
        assert_eq!(unfit, [(5, 0)]);
        assert!(admit(&mut pool, Vec::new(), |e| e.1, (4, 50)).is_empty());
        let mut empty: (Vec<(u32, u64)>, u64) = (Vec::new(), 0);
        assert!(admit(&mut empty, (0..512).map(|i| (i, 1)).collect(), |e| e.1, IDLE_MOST).is_empty());
        assert_eq!(admit(&mut empty, vec![(512, 0)], |e| e.1, IDLE_MOST), [(512, 0)]);
        assert_eq!((empty.0.len(), empty.1), (512, 512));
    }

    /// Idle host lists are let go after 30 s unless the variable says
    /// otherwise; with thin lists never, unless it is set.
    #[cfg(windows)]
    #[test]
    fn idle_lists_wait_30_s_and_with_thin_lists_are_kept() {
        assert_eq!(idle_ms_for(None, false), 30_000);
        assert_eq!(idle_ms_for(Some("x"), false), 30_000);
        assert_eq!(idle_ms_for(Some(" 5 "), false), 5_000);
        assert_eq!(idle_ms_for(Some("0"), false), 0);
        assert_eq!(idle_ms_for(None, true), 0);
        assert_eq!(idle_ms_for(Some("x"), true), 0);
        assert_eq!(idle_ms_for(Some("30"), true), 30_000);
    }

    /// The allocators' trim: 30 s, or the value asked for; with thin lists
    /// never unless asked for.
    #[test]
    fn allocators_are_made_again_at_30_s_and_with_thin_lists_never() {
        assert_eq!(allocator_trim_ms_for(None, false), 30_000);
        assert_eq!(allocator_trim_ms_for(Some("0"), false), 0);
        assert_eq!(allocator_trim_ms_for(None, true), 0);
        assert_eq!(allocator_trim_ms_for(Some("30"), true), 30_000);
    }

    /// Part 3's P9: newer lists' 0x470 is `OMSetSampleMaskX`
    /// ([`sample_mask_x`]); older lists have nothing of it. A list whose calls
    /// are written down records it, in order with the draws it is for.
    #[test]
    fn the_sample_mask_is_slot_142_of_newer_lists() {
        let ours = sample_mask_x as *const ();
        // (0x470 / 8.)
        assert_eq!(NEWER_LIST_FUNCTIONS.0[142], ours);
        assert!(LIST_FUNCTIONS.0.iter().all(|&f| f != ours));
        #[cfg(windows)]
        {
            assert_ne!(NEWER_THIN_FUNCTIONS.0[142], ours);
            assert_ne!(NEWER_THIN_FUNCTIONS.0[142], ignored_state as *const ());
            assert!(THIN_FUNCTIONS.0.iter().all(|&f| f != ours));
        }
    }

    #[test]
    fn every_inline_command_falls_back_to_the_table() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        let hr = create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list);
        assert_eq!(hr, S_OK);
        // What the title's inline draw checks: put < draw limit.
        // SAFETY: the list is 0x560 bytes.
        let (put, draw_limit, api_limit) = unsafe {
            let at = |o: usize| list.cast::<u8>().add(o).cast::<u64>().read();
            (at(0x18), at(0x28), at(0x30))
        };
        assert!(put >= draw_limit && put >= api_limit);
        // The console's ID3D12GraphicsCommandList6, as the title asks.
        let mut same = null;
        assert_eq!(list_query(list, &LIST_IIDS[7], &mut same), S_OK);
        assert_eq!(same, list);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x10)(list), 1);
        assert_eq!(slot::<extern "system" fn(This) -> u32>(list, 0x40)(list), 0);
        assert_eq!(
            slot::<extern "system" fn(This) -> HRESULT>(list, 0x48)(list),
            S_OK
        );
        // List-owned upload memory: aligned, writable, gone at reset.
        let p = allocate_upload(list, 40, 0x100);
        assert!(!p.is_null() && (p as usize).is_multiple_of(0x100));
        // SAFETY: 40 bytes were handed out.
        unsafe { p.write_bytes(0xab, 40) };
        assert!(allocate_upload(list, 8, 0x30).is_null(), "not a power of two");
        assert_eq!(reset(list, allocator, null), S_OK);
        // SAFETY: the list is ours.
        assert!(unsafe { &(*list.cast::<List>()).uploads }.lock().unwrap().is_empty());
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        assert_eq!(release(list), 0);
        assert_eq!(release(allocator), 0);
    }

    /// An offset near `u64::MAX` must not overflow and write outside the
    /// query destination buffer.
    #[test]
    fn resolve_queries_rejects_overflowing_offset() {
        let null = std::ptr::null();
        let mut allocator = null;
        assert_eq!(
            create_allocator(null, 0, &ALLOCATOR_IIDS[0], &mut allocator),
            S_OK
        );
        let mut list = null;
        assert_eq!(
            create_list(null, 0, 0, allocator, null, &LIST_IIDS[1], &mut list),
            S_OK
        );
        let buffer = crate::resource::test_buffer(64);
        // Used to overflow `offset + count * 8` (panic in debug, wrap in release).
        resolve_queries(list, null, 0, 0, 2, buffer, u64::MAX - 8);
        let release = |o: This| slot::<extern "system" fn(This) -> u32>(o, 0x10)(o);
        for object in [buffer, list, allocator] {
            assert_eq!(release(object), 0);
        }
    }
}
