//! How long a run of the pass over the textures shaders pick by index
//! (`State::heap_textures`) may take, and what its runs did, for the frame
//! line.
//!
//! The pass runs once a frame inside the translation of the first list
//! with a shader that picks from the heap, on a thread that records the
//! frame, and that list is among the first the frame submits. It is allowed
//! 250 ms (`VICTORY_TEXTURE_STAGE_MS`), three times that with 1,024 slots
//! due (`VICTORY_TEXTURE_CATCHUP`), which a turning camera has much of the
//! time. `VICTORY_TEXTURE_STAGE_SHORT=1` (off by default; `crate::asked!`,
//! so `VICTORY_AB` can flip it in a run) gives it [`span`] instead, 6 ms
//! and more with a backlog, once the world has been drawn for a while
//! ([`world_settled`]); while the world loads, and in its first frames, the
//! pass has the time it always had. A fixed `VICTORY_TEXTURE_STAGE_MS`
//! takes precedence.
//!
//! From ReZOnGithub/VIctory-lap e2bf3ae ("The pass over textures picked by
//! index takes 6 ms of a frame, not up to 750"). Measured there indoors
//! with the camera turning (7 s phases of one run, 91 phases): the old rule
//! against this one +3.21 +-1.54 ms median frame time, +6.97 +-1.76 mean.
//! What it costs: 4,000 to 6,000 slots stay due while the camera turns, the
//! oldest written 15 to 18 frames before (against 500 to 1,000 and 8): a
//! texture that streams in shows about half a second later. In a run where
//! the short time also held while the world loaded, the picture came up
//! with its colours in coarse steps and stayed so: the title makes
//! something of its picked textures once, as the world comes up, and they
//! must be there then; hence the guard.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// `VICTORY_TEXTURE_STAGE_SHORT`: the short time once the world has
/// settled.
pub(super) fn short() -> bool {
    crate::asked!("VICTORY_TEXTURE_STAGE_SHORT")
}

/// How long one run may take with `due` slots due: 6 ms, and a millisecond
/// more for every 1,024 slots past 4,096, 40 ms at most (a scene's first
/// backlog, some 22,000 slots, gets 23).
pub(super) fn span(due: u64) -> std::time::Duration {
    std::time::Duration::from_millis((6 + due.saturating_sub(4096) / 1024).min(40))
}

/// Draws a frame from which it is one of the world's.
const WORLD_DRAWS: u64 = 2000;
/// Frames of the world on end after which it has settled.
const SETTLED_FRAMES: u64 = 120;
/// Frames between two judgments: the pass comes early in one frame's
/// translation and late in another's, so what was drawn between two runs
/// says little of one frame.
const JUDGED_OVER: u64 = 16;

/// Whether the world has been drawn for [`SETTLED_FRAMES`] frames on end
/// (frames of [`WORLD_DRAWS`] draws and more on average, judged
/// [`JUDGED_OVER`] frames at a time), at frame `frame`. Loading screens,
/// menus and videos draw a few dozen things; they, and the world's first
/// frames after them, are not settled. Asked by every run of the pass,
/// whether the switch is on or not, so that it is right when the switch
/// turns on in a run.
pub(super) fn world_settled(frame: u64) -> bool {
    // The frame last judged at (`u64::MAX`: none yet), what had been drawn
    // by then, and the frames of the world on end so far.
    static LAST: std::sync::Mutex<(u64, u64, u64)> = std::sync::Mutex::new((u64::MAX, 0, 0));
    let drawn = super::DRAWN.load();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.0 == u64::MAX {
        *last = (frame, drawn, 0);
        return false;
    }
    let frames = frame.saturating_sub(last.0);
    if frames >= JUDGED_OVER {
        *last = (frame, drawn, settle(last.2, frames, drawn.saturating_sub(last.1)));
    }
    last.2 >= SETTLED_FRAMES
}

/// The frames of the world on end after `frames` more frames in which
/// `drawn` things were drawn, `streak` having come before.
fn settle(streak: u64, frames: u64, drawn: u64) -> u64 {
    if drawn / frames.max(1) >= WORLD_DRAWS {
        streak + frames
    } else {
        0
    }
}

/// Since the last frame line, of the frame's own runs [0] and of the early
/// runs (`State::early_textures`) [1]: runs, nanoseconds, runs stopped by
/// their time, by their bytes; and of the frame's own runs, those with the
/// short time.
#[cfg(feature = "diagnostics")]
static RUNS: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];
#[cfg(feature = "diagnostics")]
static SHORT_RUNS: AtomicU64 = AtomicU64::new(0);
/// Slots whose textures the runs staged since the last frame line.
#[cfg(feature = "diagnostics")]
pub(super) static STAGED: crate::striped::Striped = crate::striped::Striped::new();
/// The frame's last own run: slots due at its start, slots it did not get
/// to, the time it had (microseconds), and whether the world had settled.
#[cfg(feature = "diagnostics")]
static LAST_RUN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// What a run did: an early one or the frame's own, how long it took,
/// whether it had the short time, whether it stopped for want of time
/// (`Some(true)`) or bytes (`Some(false)`), with `due` slots due at its
/// start and `left` of those it took not got to, `allowed` its time and
/// `settled` [`world_settled`]'s answer.
#[cfg(feature = "diagnostics")]
#[allow(clippy::too_many_arguments)]
pub(super) fn ran(
    early: bool,
    took: std::time::Duration,
    short: bool,
    stopped: Option<bool>,
    due: u64,
    left: u64,
    allowed: std::time::Duration,
    settled: bool,
) {
    let runs = &RUNS[usize::from(early)];
    runs[0].fetch_add(1, Ordering::Relaxed);
    runs[1].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    if let Some(by_time) = stopped {
        runs[if by_time { 2 } else { 3 }].fetch_add(1, Ordering::Relaxed);
    }
    if !early {
        if short {
            SHORT_RUNS.fetch_add(1, Ordering::Relaxed);
        }
        for (at, n) in LAST_RUN.iter().zip([due, left, allowed.as_micros() as u64, u64::from(settled)]) {
            at.store(n, Ordering::Relaxed);
        }
    }
}

/// For the frame-rate line: per frame, the runs of the pass, their time,
/// what they staged and how many ran out of time; and how far the queue was
/// behind at the frame's last own run (how long the oldest due slot has
/// waited is in the queue's line).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let take = |n: &AtomicU64| n.swap(0, Ordering::Relaxed) as f64 / frames;
    let [own, early] = RUNS.each_ref().map(|r| r.each_ref().map(take));
    let short_runs = take(&SHORT_RUNS);
    let staged = STAGED.take() as f64 / frames;
    if own[0] + early[0] == 0.0 {
        return;
    }
    let [due, left, allowed, settled] = LAST_RUN.each_ref().map(|n| n.load(Ordering::Relaxed));
    tracing::info!(
        "the pass over textures picked by index per frame: {:.1} runs of the frame's own, {:.2} ms, {:.2} of them stopped by \
         their time and {:.2} by their bytes, {short_runs:.2} with the short time (VICTORY_TEXTURE_STAGE_SHORT is {}); \
         {:.1} early runs, {:.2} ms, {:.2} stopped by their time; {staged:.0} slots staged; the last own run: {due} slots \
         due at its start, {left} it took and did not get to, {:.1} ms allowed, the world {}",
        own[0],
        own[1] / 1e6,
        own[2],
        own[3],
        short(),
        early[0],
        early[1] / 1e6,
        early[2],
        allowed as f64 / 1e3,
        if settled != 0 { "settled" } else { "not settled (loading, or its first frames)" },
    );
}

#[cfg(test)]
mod tests {
    use super::{SETTLED_FRAMES, settle, span};

    #[test]
    fn the_world_settles_after_frames_of_it_on_end() {
        // A loading screen: a few draws a frame.
        assert_eq!(settle(0, 16, 16 * 40), 0);
        // The world: its frames add up.
        assert_eq!(settle(0, 16, 16 * 7000), 16);
        assert_eq!(settle(50, 17, 17 * 2000), 67);
        assert!(settle(SETTLED_FRAMES - 1, 16, 16 * 7000) >= SETTLED_FRAMES);
        // A menu in between: from the start again.
        assert_eq!(settle(500, 16, 16 * 12), 0);
        // No frames passed: nothing divides by zero.
        assert_eq!(settle(3, 0, 0), 0);
    }

    #[test]
    fn a_run_is_short_and_longer_with_a_backlog() {
        let ms = |due| span(due).as_millis();
        assert_eq!(ms(0), 6);
        assert_eq!(ms(4096), 6);
        assert_eq!(ms(4096 + 1024), 7);
        assert_eq!(ms(22_000), 23);
        assert_eq!(ms(1_000_000), 40);
    }
}
