//! New windows made outside the writer's lock of the windows' table
//! (`VICTORY_WINDOWS_OUTSIDE_LOCK`), and the waits at that table
//! (diagnostics).
//!
//! [`super::loose`] looks a window up under the table's shared lock (the
//! window is there, nearly always) and takes the writer's lock only to put a
//! new one in. It made the new one under that lock too: a host buffer (and
//! one on the card), named, its card side joined; every recording thread
//! that asked for any window meanwhile waited, also for windows that were
//! there. With the switch, a new window is made under a lock of its own
//! ([`making`]), one at a time, and the writer's lock is taken only to put it
//! in. Ported from SandBar-developer (GPL-3.0 as this repository): turning
//! the camera there, waits at the table 66.5 -> 5 ms a frame, frames over
//! 100 ms 4.5 -> 3.2 %, the worst second's p95 210 -> 121 ms (with other
//! locks cut in the same change); standing still, no change in fps.

use std::sync::{Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

use super::Shadow;

/// Whether a new window is made outside the table's writer's lock
/// (`VICTORY_WINDOWS_OUTSIDE_LOCK=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs: a window one way made while
/// the other way made the same is put in once, and the other let go).
pub(super) fn outside() -> bool {
    crate::asked!("VICTORY_WINDOWS_OUTSIDE_LOCK")
}

/// Held while a window is made outside the table's lock ([`outside`]).
static MAKING: Mutex<()> = Mutex::new(());

/// [`MAKING`], taken.
pub(super) fn making() -> MutexGuard<'static, ()> {
    #[cfg(feature = "diagnostics")]
    {
        match MAKING.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let held = MAKING.lock().unwrap_or_else(|e| e.into_inner());
                waited(MAKERS, started);
                held
            }
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        MAKING.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The table's shared lock, for a look by an ask ([`super::loose`]).
pub(super) fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    #[cfg(feature = "diagnostics")]
    {
        match lock.try_read() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let held = lock.read().unwrap_or_else(|e| e.into_inner());
                waited(READERS, started);
                held
            }
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        lock.read().unwrap_or_else(|e| e.into_inner())
    }
}

/// The table's writer's lock, for an ask that puts a window in.
pub(super) fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    #[cfg(feature = "diagnostics")]
    {
        match lock.try_write() {
            Ok(held) => held,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let started = std::time::Instant::now();
                let held = lock.write().unwrap_or_else(|e| e.into_inner());
                waited(WRITERS, started);
                held
            }
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        lock.write().unwrap_or_else(|e| e.into_inner())
    }
}

/// A new window made by `make`, timed (diagnostics) with `held`: whether the
/// table's writer's lock is held meanwhile.
pub(super) fn made(held: bool, make: impl FnOnce() -> Option<std::sync::Arc<Shadow>>) -> Option<std::sync::Arc<Shadow>> {
    #[cfg(feature = "diagnostics")]
    {
        let started = std::time::Instant::now();
        let made = make();
        let at = if held { MADE_HELD } else { MADE_OUTSIDE };
        WAITS[at].add(1);
        WAITS[at + 1].add(started.elapsed().as_micros() as u64);
        made
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = held;
        make()
    }
}

// The counts since the last frame line ([`WAITS`]), each a count and its
// microseconds: asks that waited for the shared lock, for the writer's,
// for [`MAKING`]; windows made under the writer's lock, and outside it.
#[cfg(feature = "diagnostics")]
const READERS: usize = 0;
#[cfg(feature = "diagnostics")]
const WRITERS: usize = 2;
#[cfg(feature = "diagnostics")]
const MAKERS: usize = 4;
#[cfg(feature = "diagnostics")]
const MADE_HELD: usize = 6;
#[cfg(feature = "diagnostics")]
const MADE_OUTSIDE: usize = 8;

/// Indexed by the constants above.
#[cfg(feature = "diagnostics")]
static WAITS: [crate::striped::Striped; 10] = [const { crate::striped::Striped::new() }; 10];

#[cfg(feature = "diagnostics")]
fn waited(at: usize, started: std::time::Instant) {
    WAITS[at].add(1);
    WAITS[at + 1].add(started.elapsed().as_micros() as u64);
}

/// The frame line's: the waits at the windows' table per frame over
/// `frames`, and the windows made and the time making them. Nothing while
/// there was none of either.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let w: [u64; 10] = std::array::from_fn(|i| WAITS[i].take());
    if w.iter().all(|&n| n == 0) {
        return;
    }
    let per = |n: u64| n as f64 / frames;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    tracing::info!(
        "waits at the windows' table per frame (VICTORY_WINDOWS_OUTSIDE_LOCK is {}): {:.1} looks waited {:.2} ms, {:.1} \
         asks for the writer's lock waited {:.2} ms, {:.1} makers waited {:.2} ms; windows made {:.1} in {:.2} ms under \
         the writer's lock, {:.1} in {:.2} ms outside it",
        if outside() { "on" } else { "off" },
        per(w[READERS]),
        ms(w[READERS + 1]),
        per(w[WRITERS]),
        ms(w[WRITERS + 1]),
        per(w[MAKERS]),
        ms(w[MAKERS + 1]),
        per(w[MADE_HELD]),
        ms(w[MADE_HELD + 1]),
        per(w[MADE_OUTSIDE]),
        ms(w[MADE_OUTSIDE + 1]),
    );
}
