//! The title's threads waiting for the card (diagnostics): per frame, how
//! long the title's threads wait for card work, by what they wait with, and
//! how many frames the title keeps in flight. One frame line, "the title's
//! threads waiting for the card".
//!
//! Why: neither shortening the CPU side nor quartering the pixels moved the
//! frame much (1 Dec: 1080p 26.0 fps, 540p 25.4; the recording threads 5-6
//! ms shorter, the frame 0.1-0.8 ms). That is what a chain looks like in
//! which a CPU thread waits for the card and the card for the CPU. The
//! submitting thread's own waits are counted already (the card's clock: 0.0
//! ms stood waiting; no settles in play); the title's own were not.
//!
//! Where a title thread can wait for the card's work (with the launcher's
//! set: the relay, the present sent ahead, `VICTORY_ASYNC_SUBMIT` off, so
//! that the thread that calls `ExecuteCommandLists` is the submitting one):
//! - [`Why::Event`]: an event a fence sets (`SetEventOnCompletion` for a
//!   value not reached), waited for with `WaitForSingleObject(Ex)` or
//!   `WaitForMultipleObjects(Ex)`. Timed by wrappers of those four imports,
//!   bound with `VICTORY_CARD_WAITS=1` (read once, when the title's imports
//!   are bound: [`import`]; off unless asked for, since then every wait of
//!   the title's looks at a short list first). Of its time, the part after
//!   the landing that set the event had begun (`crate::host`'s relay:
//!   copy-back, read-backs, then the telling) is shown apart: the rest is
//!   the card running the work, the relay busy with an earlier landing, or
//!   the work not even submitted yet;
//! - [`Why::Poll`]: a fence's value asked again and again
//!   (`GetCompletedValue`) with the same answer: three asks or more, each
//!   within 2 ms of the one before, ended by the value moving;
//! - [`Why::Blocking`]: a blocking fence wait (`SetEventOnCompletion`
//!   without an event);
//! - [`Why::Settle`]: a settle, the wait of a thread that submits for
//!   flights to land (`crate::host`'s `relay_wait`; those of a blocking
//!   fence wait are in the line above only);
//! - [`Why::Present`]: the host's `Present`, which DXGI holds while the
//!   frames queued reach the swap chain's frame latency (3; or
//!   `VICTORY_FRAME_LATENCY`, whose wait is timed with it), on the title's
//!   thread; [`Why::PresentOffLine`]: on the send thread, with
//!   `VICTORY_PRESENT_OFF_LINE` (it holds the submissions handed over behind
//!   it, not the title).
//!
//! What it cannot see: memory the title reads itself, a bottom-of-pipe value
//! polled in a loop of its own or a fence's value read at its GPU address:
//! only how late such values come is counted (`crate::told`).
//!
//! How many frames are in flight, three ways:
//! - each signal the title puts on a queue, from its `Signal` call until the
//!   fence is set (the title told): milliseconds, and presents in between;
//! - each event wait, by how many presents before the event was asked for
//!   the signal it waits for was put on a queue (not yet, the same frame, 1,
//!   2, 3 or more);
//! - at each present sent ahead, the presents (this one with them) whose copy
//!   to the back buffer has not landed: the frames the card and the relay
//!   still have.

// (What a build without diagnostics keeps is the calls' places and the
// frame latency's wait.)
#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// What a title thread waited for the card with ([`WAITS`]' places).
#[derive(Clone, Copy)]
pub(crate) enum Why {
    Event = 0,
    Poll = 1,
    Blocking = 2,
    Settle = 3,
    Present = 4,
    PresentOffLine = 5,
}

const WHYS: usize = 6;

/// Since the last line, per [`Why`]: waits, microseconds.
#[cfg(feature = "diagnostics")]
static WAITS: [[AtomicU64; 2]; WHYS] = [const { [const { AtomicU64::new(0) }; 2] }; WHYS];

/// Of the event waits since the last line: microseconds after the landing
/// that set their event had begun.
#[cfg(feature = "diagnostics")]
static EVENT_LANDING: AtomicU64 = AtomicU64::new(0);

/// How far back the signal an event wait waited for was made ([`back`]):
/// not on a queue yet, this frame, 1, 2, 3 or more presents before.
const BACKS: usize = 5;

/// Since the last line, per [`BACKS`] place: event waits, microseconds.
#[cfg(feature = "diagnostics")]
static BACK: [[AtomicU64; 2]; BACKS] = [const { [const { AtomicU64::new(0) }; 2] }; BACKS];

/// Since the last line, the title's queue signals told: how many,
/// microseconds from the `Signal` call to the set, presents in between,
/// the most presents in between.
#[cfg(feature = "diagnostics")]
static TOLD: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Since the last line, presents sent ahead: how many, the frames not landed
/// at each (summed), the most.
#[cfg(feature = "diagnostics")]
static DEPTH: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Events asked for and not set yet (a wait looks at the list only if there are any).
#[cfg(feature = "diagnostics")]
static ASKED: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "diagnostics")]
fn add(why: Why, us: u64) {
    let w = &WAITS[why as usize];
    w[0].fetch_add(1, Relaxed);
    w[1].fetch_add(us, Relaxed);
}

/// `VICTORY_CARD_WAITS=1`: the title's waits are wrapped ([`import`]).
#[cfg(feature = "diagnostics")]
fn wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_WAITS").is_some_and(|v| v == "1"))
}

/// The place in [`BACKS`] of a signal made at present `made` (`None`: not
/// made yet) when `now` presents were made.
fn back(made: Option<u64>, now: u64) -> usize {
    match made {
        None => 0,
        Some(made) => 1 + now.saturating_sub(made).min(BACKS as u64 - 2) as usize,
    }
}

#[cfg(feature = "diagnostics")]
mod state {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard};
    use std::time::Instant;

    /// A signal the title put on a queue, not set yet.
    pub(super) struct Sig {
        pub(super) fence: usize,
        pub(super) value: u64,
        pub(super) at: Instant,
        /// Presents made by then.
        pub(super) present: u64,
    }

    /// An event asked for (its handle), and how far back its signal was.
    pub(super) struct Asked {
        pub(super) event: usize,
        pub(super) back: usize,
    }

    /// An event set: when, and when the landing that set it began.
    pub(super) struct Set {
        pub(super) event: usize,
        pub(super) at: Instant,
        pub(super) landing: Option<Instant>,
    }

    pub(super) struct State {
        pub(super) sigs: VecDeque<Sig>,
        pub(super) asked: Vec<Asked>,
        pub(super) set: VecDeque<Set>,
    }

    /// Kept at most (the oldest go first): a frame has some 21 signals.
    pub(super) const MOST: usize = 256;

    static STATE: Mutex<State> = Mutex::new(State { sigs: VecDeque::new(), asked: Vec::new(), set: VecDeque::new() });

    pub(super) fn state() -> MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(feature = "diagnostics")]
std::thread_local! {
    /// On the thread that lands flights: when the landing under way began.
    static LANDING: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    /// This thread's spins on fence values ([`polled`]), up to four fences.
    static SPINS: std::cell::RefCell<[Option<Spin>; 4]> = const { std::cell::RefCell::new([None; 4]) };
}

/// A thread asking a fence for its value again and again.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Spin {
    fence: usize,
    value: u64,
    first: Instant,
    last: Instant,
    asks: u32,
}

/// The title put a signal of `fence` to `value` on a queue.
#[inline]
pub(crate) fn signalled(fence: usize, value: u64) {
    #[cfg(feature = "diagnostics")]
    {
        let present = crate::queue::presented();
        let mut s = state::state();
        if s.sigs.len() >= state::MOST {
            s.sigs.pop_front();
        }
        s.sigs.push_back(state::Sig { fence, value, at: Instant::now(), present });
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (fence, value);
}

/// The title asked for `event` once `fence` reaches `value`, which it has not.
#[inline]
pub(crate) fn event_asked(fence: usize, value: u64, event: usize) {
    #[cfg(feature = "diagnostics")]
    {
        let now = crate::queue::presented();
        let mut s = state::state();
        // The first signal on a queue that gets the fence there.
        let made = s.sigs.iter().find(|sig| sig.fence == fence && sig.value >= value).map(|sig| sig.present);
        if s.asked.len() >= state::MOST {
            s.asked.remove(0);
        }
        s.asked.push(state::Asked { event, back: back(made, now) });
        ASKED.store(s.asked.len(), Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (fence, value, event);
}

/// `fence` was set to `value`, which set `events` (those the title asked
/// for).
#[inline]
pub(crate) fn reached(fence: usize, value: u64, events: &[usize]) {
    #[cfg(feature = "diagnostics")]
    {
        let (now, presents, landing) = (Instant::now(), crate::queue::presented(), LANDING.with(std::cell::Cell::get));
        let mut s = state::state();
        s.sigs.retain(|sig| {
            if sig.fence != fence || sig.value > value {
                return true;
            }
            let frames = presents.saturating_sub(sig.present);
            TOLD[0].fetch_add(1, Relaxed);
            TOLD[1].fetch_add(now.saturating_duration_since(sig.at).as_micros() as u64, Relaxed);
            TOLD[2].fetch_add(frames, Relaxed);
            TOLD[3].fetch_max(frames, Relaxed);
            false
        });
        for &event in events {
            if let Some(i) = s.asked.iter().position(|a| a.event == event) {
                s.asked.remove(i);
            }
            if s.set.len() >= state::MOST {
                s.set.pop_front();
            }
            s.set.push_back(state::Set { event, at: now, landing });
        }
        ASKED.store(s.asked.len(), Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (fence, value, events);
}

/// This thread lands flights from `began` on (`None`: the landing is over):
/// the events it sets meanwhile were set by that landing.
#[inline]
pub(crate) fn landing(began: Option<Instant>) {
    #[cfg(feature = "diagnostics")]
    LANDING.with(|l| l.set(began));
    #[cfg(not(feature = "diagnostics"))]
    let _ = began;
}

/// The title asked `fence` for its value, which is `value`.
#[inline]
pub(crate) fn polled(fence: usize, value: u64) {
    #[cfg(feature = "diagnostics")]
    {
        const GAP: std::time::Duration = std::time::Duration::from_millis(2);
        const LEAST_US: u64 = 20;
        let now = Instant::now();
        SPINS.with(|spins| {
            let mut spins = spins.borrow_mut();
            let slot = spins.iter().position(|s| s.is_some_and(|s| s.fence == fence)).unwrap_or_else(|| {
                // A free place, or the one asked longest ago.
                (0..spins.len()).min_by_key(|&i| spins[i].map(|s| s.last)).unwrap_or(0)
            });
            if let Some(spin) = &mut spins[slot]
                && spin.fence == fence
                && now.saturating_duration_since(spin.last) < GAP
            {
                if spin.value == value {
                    spin.asks += 1;
                    spin.last = now;
                    return;
                }
                let us = now.saturating_duration_since(spin.first).as_micros() as u64;
                if value > spin.value && spin.asks >= 3 && us >= LEAST_US {
                    add(Why::Poll, us);
                }
            }
            spins[slot] = Some(Spin { fence, value, first: now, last: now, asks: 1 });
        });
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (fence, value);
}

/// A title thread waited `us` for a blocking fence wait.
#[inline]
pub(crate) fn blocking(us: u64) {
    #[cfg(feature = "diagnostics")]
    add(Why::Blocking, us);
    #[cfg(not(feature = "diagnostics"))]
    let _ = us;
}

/// A thread that submits waited `us` for flights to land; `fence`: for a
/// blocking fence wait (counted as that).
#[inline]
pub(crate) fn settled(fence: bool, us: u64) {
    #[cfg(feature = "diagnostics")]
    if !fence {
        add(Why::Settle, us);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (fence, us);
}

/// The host's `Present`, `present`, after the wait of the swap chain's frame
/// latency (`VICTORY_FRAME_LATENCY`, `crate::host::latency`); timed, both, as
/// the title's ([`Why::Present`]) or, `off_line`, the send thread's.
#[inline]
pub(crate) fn presenting<T>(off_line: bool, present: impl FnOnce() -> T) -> T {
    #[cfg(feature = "diagnostics")]
    let began = Instant::now();
    crate::host::latency::wait();
    let done = present();
    #[cfg(feature = "diagnostics")]
    add(if off_line { Why::PresentOffLine } else { Why::Present }, began.elapsed().as_micros() as u64);
    #[cfg(not(feature = "diagnostics"))]
    let _ = off_line;
    done
}

/// A present's copy went to the card as flight `number` (0: it was waited
/// for).
#[inline]
pub(crate) fn present_flown(number: u64) {
    #[cfg(feature = "diagnostics")]
    {
        static FLOWN: std::sync::Mutex<[u64; 8]> = std::sync::Mutex::new([0; 8]);
        if number == 0 {
            return;
        }
        let finished = crate::host::submissions().1;
        let ahead = {
            let mut flown = FLOWN.lock().unwrap_or_else(|e| e.into_inner());
            flown.rotate_right(1);
            flown[0] = number;
            flown.iter().filter(|&&n| n > finished).count() as u64
        };
        DEPTH[0].fetch_add(1, Relaxed);
        DEPTH[1].fetch_add(ahead, Relaxed);
        DEPTH[2].fetch_max(ahead, Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = number;
}

/// What the title's import `name`, at `address`, is bound to: with
/// `VICTORY_CARD_WAITS=1` its waits on objects are ours, which time those
/// on an event a fence will set ([`Why::Event`]).
pub fn import(name: &str, address: usize) -> usize {
    #[cfg(feature = "diagnostics")]
    if let Some(ours) = wrapped(name, address) {
        return ours;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = name;
    address
}

/// [`import`]: our wrapper of `name`, if it is one of the four and wanted.
#[cfg(feature = "diagnostics")]
fn wrapped(name: &str, address: usize) -> Option<usize> {
    let (i, ours) = match name {
        "WaitForSingleObject" => (0, wrappers::one as *const () as usize),
        "WaitForSingleObjectEx" => (1, wrappers::one_ex as *const () as usize),
        "WaitForMultipleObjects" => (2, wrappers::many as *const () as usize),
        "WaitForMultipleObjectsEx" => (3, wrappers::many_ex as *const () as usize),
        _ => return None,
    };
    if !wanted() || address == 0 {
        return None;
    }
    // (The same function under another module's name: bound once.)
    match wrappers::REAL[i].compare_exchange(0, address, Relaxed, Relaxed) {
        Ok(_) => Some(ours),
        Err(real) => (real == address).then_some(ours),
    }
}

/// The event among `handles` that a fence will set, if a wait on them is a
/// wait for the card: its handle and [`BACKS`] place.
#[cfg(feature = "diagnostics")]
fn watched(handles: &[usize]) -> Option<(usize, usize)> {
    if ASKED.load(Relaxed) == 0 {
        return None;
    }
    let s = state::state();
    s.asked.iter().find(|a| handles.contains(&a.event)).map(|a| (a.event, a.back))
}

/// A wait from `began` on `event` (at [`BACKS`] place `back`) is over.
#[cfg(feature = "diagnostics")]
fn ended((event, back): (usize, usize), began: Instant) {
    let end = Instant::now();
    let us = end.saturating_duration_since(began).as_micros() as u64;
    add(Why::Event, us);
    BACK[back][0].fetch_add(1, Relaxed);
    BACK[back][1].fetch_add(us, Relaxed);
    let landing = {
        let s = state::state();
        s.set.iter().rev().find(|set| set.event == event && set.at >= began).and_then(|set| set.landing)
    };
    if let Some(landing) = landing {
        EVENT_LANDING.fetch_add(end.saturating_duration_since(landing.max(began)).as_micros() as u64, Relaxed);
    }
}

#[cfg(feature = "diagnostics")]
mod wrappers {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    type Handle = *mut c_void;
    type One = unsafe extern "system" fn(Handle, u32) -> u32;
    type OneEx = unsafe extern "system" fn(Handle, u32, i32) -> u32;
    type Many = unsafe extern "system" fn(u32, *const Handle, i32, u32) -> u32;
    type ManyEx = unsafe extern "system" fn(u32, *const Handle, i32, u32, i32) -> u32;

    /// The functions the title's imports were bound to before: those of
    /// [`super::import`]'s names, in its order.
    pub(super) static REAL: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

    /// Runs `wait` as a wait on `handles`, timed if it is one for the card;
    /// what the caller may ask `GetLastError` about stays.
    fn timed(handles: &[usize], wait: impl FnOnce() -> u32) -> u32 {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        let Some(watched) = super::watched(handles) else {
            return wait();
        };
        let began = std::time::Instant::now();
        let result = wait();
        // SAFETY: plain queries of this thread's own.
        unsafe {
            let error = GetLastError();
            super::ended(watched, began);
            SetLastError(error);
        }
        result
    }

    /// The handles of a multiple-object wait (up to 64, as the system takes).
    ///
    /// # Safety
    /// `handles` points at `count` handles, or is null.
    unsafe fn listed<'a>(count: u32, handles: *const Handle) -> &'a [usize] {
        if handles.is_null() {
            return &[];
        }
        // SAFETY: as the caller says; a handle is a pointer-sized integer.
        unsafe { std::slice::from_raw_parts(handles.cast::<usize>(), count.min(64) as usize) }
    }

    pub(super) unsafe extern "system" fn one(handle: Handle, ms: u32) -> u32 {
        // SAFETY: the function the import was bound to, of this type.
        let real = unsafe { std::mem::transmute::<usize, One>(REAL[0].load(Relaxed)) };
        // SAFETY: the caller's own call.
        timed(&[handle as usize], || unsafe { real(handle, ms) })
    }

    pub(super) unsafe extern "system" fn one_ex(handle: Handle, ms: u32, alertable: i32) -> u32 {
        // SAFETY: as above.
        let real = unsafe { std::mem::transmute::<usize, OneEx>(REAL[1].load(Relaxed)) };
        // SAFETY: the caller's own call.
        timed(&[handle as usize], || unsafe { real(handle, ms, alertable) })
    }

    pub(super) unsafe extern "system" fn many(count: u32, handles: *const Handle, all: i32, ms: u32) -> u32 {
        // SAFETY: as above.
        let real = unsafe { std::mem::transmute::<usize, Many>(REAL[2].load(Relaxed)) };
        // SAFETY: the caller passes `count` handles.
        let listed = unsafe { listed(count, handles) };
        // SAFETY: the caller's own call.
        timed(listed, || unsafe { real(count, handles, all, ms) })
    }

    pub(super) unsafe extern "system" fn many_ex(count: u32, handles: *const Handle, all: i32, ms: u32, alertable: i32) -> u32 {
        // SAFETY: as above.
        let real = unsafe { std::mem::transmute::<usize, ManyEx>(REAL[3].load(Relaxed)) };
        // SAFETY: the caller passes `count` handles.
        let listed = unsafe { listed(count, handles) };
        // SAFETY: the caller's own call.
        timed(listed, || unsafe { real(count, handles, all, ms, alertable) })
    }
}

/// For the frame line: the waits per frame since the last one.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let take = |a: &AtomicU64| a.swap(0, Relaxed) as f64;
    let w: Vec<[f64; 2]> = WAITS.iter().map(|w| [take(&w[0]) / frames, take(&w[1]) / 1000.0 / frames]).collect();
    let b: Vec<[f64; 2]> = BACK.iter().map(|b| [take(&b[0]) / frames, take(&b[1]) / 1000.0 / frames]).collect();
    let landing = take(&EVENT_LANDING) / 1000.0 / frames;
    let told = TOLD.each_ref().map(take);
    let depth = DEPTH.each_ref().map(take);
    let mean = |sum: f64, n: f64| if n > 0.0 { sum / n } else { 0.0 };
    let [event, poll, blocking, settle, present, off_line] = [0, 1, 2, 3, 4, 5].map(|i| w[i]);
    tracing::info!(
        "the title's threads waiting for the card per frame: fence events {:.2} ms in {:.1} waits (VICTORY_CARD_WAITS is {}), \
         {:.2} ms of it after the landing that told them had begun; by the presents between the signal waited for and \
         the ask: not on a queue yet {:.2} ms, the same frame {:.2}, 1 {:.2}, 2 {:.2}, 3 or more {:.2}; spins on fence values \
         {:.2} ms in {:.1}; blocking fence waits {:.2} ms in {:.1}; settles {:.2} ms in {:.1}; the host's Present {:.2} ms \
         (send thread {:.2}){}. Frames in flight: {:.1} queue signals told a frame, {:.2} ms after the title's Signal \
         ({:.2} presents later, at most {:.0}); at a present sent ahead {:.2} frames not landed (at most {:.0})",
        event[1],
        event[0],
        if wanted() { "on" } else { "off: not counted" },
        landing,
        b[0][1],
        b[1][1],
        b[2][1],
        b[3][1],
        b[4][1],
        poll[1],
        poll[0],
        blocking[1],
        blocking[0],
        settle[1],
        settle[0],
        present[1],
        off_line[1],
        crate::host::latency::frames().map_or(String::new(), |n| format!(", the swap chain's frame latency {n} (VICTORY_FRAME_LATENCY)")),
        told[0] / frames,
        mean(told[1], told[0]) / 1000.0,
        mean(told[2], told[0]),
        told[3],
        mean(depth[1], depth[0]),
        depth[2],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_are_placed_by_presents_back() {
        assert_eq!(back(None, 7), 0);
        assert_eq!(back(Some(7), 7), 1, "the same frame");
        assert_eq!(back(Some(6), 7), 2);
        assert_eq!(back(Some(5), 7), 3);
        assert_eq!(back(Some(4), 7), 4, "3 or more");
        assert_eq!(back(Some(0), 70), 4);
        assert_eq!(back(Some(9), 7), 1, "made after: as the same frame");
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn spins_are_counted_when_the_value_moves() {
        let before = WAITS[Why::Poll as usize][0].load(Relaxed);
        // Another fence between the asks keeps its own place.
        for _ in 0..4 {
            polled(0x1000, 5);
            polled(0x2000, 9);
        }
        // (Awake: a sleep may take longer than the 2 ms between asks.)
        let spun = Instant::now();
        while spun.elapsed() < std::time::Duration::from_micros(100) {
            std::hint::spin_loop();
        }
        polled(0x1000, 6);
        assert_eq!(WAITS[Why::Poll as usize][0].load(Relaxed), before + 1);
        // Asked once more and then moved: not a spin.
        polled(0x3000, 1);
        polled(0x3000, 2);
        assert_eq!(WAITS[Why::Poll as usize][0].load(Relaxed), before + 1);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn signals_are_told_with_their_frames() {
        let fence = 0xdead_0000;
        signalled(fence, 3);
        signalled(fence, 4);
        event_asked(fence, 4, 0xe0e0);
        let told = TOLD[0].load(Relaxed);
        reached(fence, 4, &[0xe0e0]);
        // (Other tests' queue signals may be told meanwhile.)
        assert!(TOLD[0].load(Relaxed) >= told + 2);
        let s = state::state();
        assert!(!s.asked.iter().any(|a| a.event == 0xe0e0));
        assert!(s.set.iter().any(|set| set.event == 0xe0e0));
        assert!(!s.sigs.iter().any(|sig| sig.fence == fence));
    }
}
