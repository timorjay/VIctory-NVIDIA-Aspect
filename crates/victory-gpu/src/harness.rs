//! The `harness` feature: what `scripts\autotest.ps1` needs from a build
//! without `diagnostics`, so that a plain release build can be measured the
//! same way as the diagnostics build. Only when the world is shown
//! ([`world_for`], read by the scripted keys in victory-hle's gameinput); the
//! frame line, the pipelines left to make and the rest are written by any
//! build. Nothing else of the diagnostics build comes with it: its counters,
//! captures and the like are what a comparison of the two builds measures.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Draws a frame of the title's world runs at least (as `capture`'s).
const WORLD_DRAWS: u64 = 500;

/// Milliseconds after [`since_start`]'s start at which the frames began to
/// run [`WORLD_DRAWS`] each without a break; `u64::MAX`: the last one did not.
static STEADY_FROM: AtomicU64 = AtomicU64::new(u64::MAX);

fn since_start() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// A frame was presented; `drawn`: draws run on the host since the start.
pub(crate) fn frame_drew(drawn: u64) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let before = LAST.swap(drawn, Relaxed);
    let now = since_start();
    if drawn.saturating_sub(before) < WORLD_DRAWS {
        STEADY_FROM.store(u64::MAX, Relaxed);
    } else if STEADY_FROM.load(Relaxed) == u64::MAX {
        STEADY_FROM.store(now, Relaxed);
    }
}

/// How long every frame has run [`WORLD_DRAWS`] or more, up to the last one
/// presented: zero at the start screen, videos, menus and loading screens.
pub(crate) fn world_for() -> std::time::Duration {
    let from = STEADY_FROM.load(Relaxed);
    if from == u64::MAX {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_millis(since_start().saturating_sub(from))
}
