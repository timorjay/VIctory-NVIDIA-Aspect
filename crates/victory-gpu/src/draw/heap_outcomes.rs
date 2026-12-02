//! What the pass over textures picked by index (`State::heap_textures`) did
//! with each slot it took, and how long that took, for the frame line
//! (diagnostics builds; nothing is kept in others).
//!
//! The pass takes about 1.9 ms of a frame of its own and 0.7 ms early at
//! the test spot with some 240 slots due and one or two staged (run
//! newbase-inrun-20261202-012442), so most of its time goes to slots that
//! end with nothing to upload. The stage-time line gives the runs' time,
//! not where it goes. Here each slot's time, from its turn to the next
//! slot's, goes to how it ended: found unchanged by a look again
//! (`RECHECK_FRAMES`: its fingerprint the same), its memory not mapped,
//! waiting for more of it to be mapped, refused or held for want of room on
//! the card, a texture the host writes itself, no texture behind the view,
//! the same bytes its host copy holds, one draws read through a table,
//! uploaded ahead of the lists, staged. Apart from those: the looks again
//! that found the texture changed (it is then uploaded, and ends as one of
//! the last ones), and the time in fingerprints (the looks again and the
//! fingerprint taken after an upload), which is what asking the write
//! journal instead would save.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// How a slot the pass took ended.
#[derive(Clone, Copy)]
pub(super) enum Outcome {
    /// Looked at again: its fingerprint (or the write journal) found it as
    /// it was uploaded.
    Unchanged = 0,
    /// Its memory not mapped (streamed out, or not in yet).
    Unmapped = 1,
    /// Partly mapped, no more of it than at its last upload.
    Waiting = 2,
    /// Refused, or held back, for want of room on the card.
    NoRoom = 3,
    /// A texture the host renders to or writes: nothing to bring up to date.
    HostsOwn = 4,
    /// No texture behind the view.
    NoTexture = 5,
    /// Its host copy holds these very bytes.
    Same = 6,
    /// Draws read it through a table and upload it themselves.
    Tabled = 7,
    /// Its first upload sent ahead of the lists.
    Ahead = 8,
    /// Detiled and uploaded.
    Staged = 9,
    /// Ahead of the lists (`super::heap_ahead`): its way needs a list; left,
    /// still due, to the next run in one.
    Left = 10,
}

#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 11;

#[cfg(feature = "diagnostics")]
const NAMES: [&str; OUTCOMES] = [
    "unchanged at a look again",
    "not mapped",
    "waiting for more of it mapped",
    "no room on the card",
    "the host's own",
    "no texture",
    "the same bytes",
    "read through tables",
    "sent ahead",
    "staged",
    "left to a run in a list",
];

/// Since the last frame line, of the runs in lists [0] and of those ahead of
/// the lists [1] (`super::heap_ahead`), per outcome: slots, nanoseconds; then
/// slots that ended before an outcome was told (the pass out of time or
/// bytes, the device gone, the run ahead stopped) and their nanoseconds.
#[cfg(feature = "diagnostics")]
static SLOTS: [[[AtomicU64; 2]; OUTCOMES + 1]; 2] =
    [const { [const { [const { AtomicU64::new(0) }; 2] }; OUTCOMES + 1] }; 2];

/// Since the last frame line: looks again that found the texture changed;
/// fingerprints taken and their nanoseconds.
#[cfg(feature = "diagnostics")]
static PRINTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// One run's slots, each timed from its turn to the next one's.
pub(super) struct Slots {
    #[cfg(feature = "diagnostics")]
    began: Option<std::time::Instant>,
    #[cfg(feature = "diagnostics")]
    outcome: Option<Outcome>,
    /// A run ahead of the lists: counted apart.
    #[cfg(feature = "diagnostics")]
    ahead: bool,
}

impl Slots {
    /// For a run in a list, or ahead of the lists (`ahead`).
    pub(super) fn new(_ahead: bool) -> Slots {
        Slots {
            #[cfg(feature = "diagnostics")]
            began: None,
            #[cfg(feature = "diagnostics")]
            outcome: None,
            #[cfg(feature = "diagnostics")]
            ahead: _ahead,
        }
    }

    /// The next slot's turn: the last one's time goes to how it ended.
    #[inline]
    pub(super) fn turn(&mut self) {
        #[cfg(feature = "diagnostics")]
        {
            let now = std::time::Instant::now();
            self.close(now);
            self.began = Some(now);
        }
    }

    /// The slot being looked at ended so.
    #[inline]
    pub(super) fn ended(&mut self, _outcome: Outcome) {
        #[cfg(feature = "diagnostics")]
        {
            self.outcome = Some(_outcome);
        }
    }

    /// The run is over: the last slot's time is counted.
    #[inline]
    pub(super) fn done(&mut self) {
        #[cfg(feature = "diagnostics")]
        {
            self.close(std::time::Instant::now());
            self.began = None;
        }
    }

    #[cfg(feature = "diagnostics")]
    fn close(&mut self, now: std::time::Instant) {
        let Some(began) = self.began else { return };
        let at = self.outcome.take().map_or(OUTCOMES, |o| o as usize);
        let slots = &SLOTS[usize::from(self.ahead)][at];
        slots[0].fetch_add(1, Ordering::Relaxed);
        slots[1].fetch_add((now - began).as_nanos() as u64, Ordering::Relaxed);
    }
}

/// A look again found the texture changed: it is uploaded again.
#[inline]
pub(super) fn recheck_changed() {
    #[cfg(feature = "diagnostics")]
    PRINTS[0].fetch_add(1, Ordering::Relaxed);
}

/// `crate::texture::fingerprint` of `[at, at + len)`, timed.
pub(super) fn fingerprint(at: u64, len: u64) -> u64 {
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    let print = crate::texture::fingerprint(at, len);
    #[cfg(feature = "diagnostics")]
    {
        PRINTS[1].fetch_add(1, Ordering::Relaxed);
        PRINTS[2].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    print
}

/// For the frame line, when the pass took any slot: per outcome, slots and
/// milliseconds a frame; those of the runs ahead of the lists on a line of
/// their own.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    use std::fmt::Write;
    let per = |n: u64| n as f64 / frames.max(1e-9);
    let take = |runs: &[[AtomicU64; 2]; OUTCOMES + 1]| -> Vec<[u64; 2]> {
        runs.iter().map(|s| [s[0].swap(0, Ordering::Relaxed), s[1].swap(0, Ordering::Relaxed)]).collect()
    };
    let [taken, ahead] = SLOTS.each_ref().map(take);
    let [changed, prints, print_ns] = std::array::from_fn(|i| PRINTS[i].swap(0, Ordering::Relaxed));
    let text = |taken: &[[u64; 2]]| {
        let mut text = String::new();
        for (i, &[slots, ns]) in taken.iter().enumerate() {
            if slots == 0 {
                continue;
            }
            let name = NAMES.get(i).copied().unwrap_or("left when the run stopped");
            let _ = write!(text, "{}{name} {:.1} ({:.3} ms)", if text.is_empty() { "" } else { ", " }, per(slots), per(ns) / 1e6);
        }
        text
    };
    if taken.iter().any(|t| t[0] != 0) || prints != 0 {
        tracing::info!(
            "the pass over textures picked by index, its slots by outcome per frame: {}; looks again that found the \
             texture changed {:.1}; fingerprints {:.1} ({:.3} ms)",
            text(&taken),
            per(changed),
            per(prints),
            per(print_ns) / 1e6,
        );
    }
    if ahead.iter().any(|t| t[0] != 0) {
        tracing::info!(
            "the pass over textures picked by index ahead of the lists (VICTORY_HEAP_PASS_AHEAD), its slots by outcome per \
             frame: {}",
            text(&ahead),
        );
    }
}
