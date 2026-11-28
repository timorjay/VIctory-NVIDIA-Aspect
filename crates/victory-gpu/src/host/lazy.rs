//! Fewer compares of big copies in the card's memory
//! (`VICTORY_LAZY_COMPARE_MB=<MiB>`, off by default; Neo runs it at 64).
//!
//! Ported from ballsimulation's commit f7cc776d (upstream
//! trustno1-coder/VIctory-NVIDIA PR 501), as cherry-picked into
//! KyleS98/VIctory-Neo 8556a378 ("Card copies: big ones compared where
//! written lately, and steps wait only for that"); GPL-3.0, written here for
//! this tree.
//!
//! A copy whose shader writes are declared is compared on the card after
//! every submission, every declared piece. For the constants heap (174 MB)
//! that is 2.2 GB of the card's reads a frame to find about 2.6 MB that
//! shaders wrote (upstream's RTX 4070, Series S, 30 fps cap). With this
//! switch, of a copy at least that large, a submission compares only:
//!
//! - the pieces found written lately ("hot", for `VICTORY_LAZY_HOT`
//!   compares, 64 by default, after the last time one was found written);
//! - the pieces about to be sent up that were left out of a compare since
//!   their last one ("forced": they are not hashed again when sent, so the
//!   compare still sees what shaders wrote there before);
//! - the next `VICTORY_LAZY_SWEEP` pieces (128 by default) of those left
//!   out, in turn, so a piece written for the first time is found within a
//!   sweep of the copy.
//!
//! The other declared pieces are left out and marked pending; their hashes
//! stay as they were, so what shaders wrote there is found when the sweep
//! or a send reaches them. These compares store the hashes they make
//! (mode 2), so a piece the CPU sent up and nothing wrote is not found
//! again. What is found is fetched and merged as before: a merge takes only
//! the bytes that differ from the CPU's side, so a piece found that nothing
//! wrote costs a fetch and nothing else.
//!
//! Measured upstream (RTX 4070, the same walk, by draw band): frame
//! 53.7 -> 50.4, 56.8 -> 54.4, 59.2 -> 57.1, 62.7 -> 58.8 ms; the submitting
//! thread 49.5 -> 45.8 ms, its planning of steps done on the card
//! 7.4 -> 1.7 ms (with [`narrow`]). Neo (3090 Ti, 39 fps): 40.1 and 40.0
//! against 39.4 and 39.0 fps, "the picture the same cell by cell".
//!
//! What it costs the picture (why it is off):
//! - a piece shaders write for the first time (not hot) reaches title
//!   memory only when the sweep or a send reaches it: up to a sweep of the
//!   copy later (174 MB / 64 KiB / 128 is about 21 submissions, a third of
//!   a frame at 64 a frame), and the title's CPU reads its old bytes until
//!   then;
//! - shader bytes in a 4 KiB page that the CPU sends up before the piece's
//!   compare are lost (the send writes the page over them on the card; the
//!   forced compare finds the rest of the piece).
//!
//! Check in the title with `scripts/autotest.ps1` captures at the baseline,
//! `VICTORY_AB=23,VICTORY_LAZY_COMPARE_MB` (and `VICTORY_REFRESH_CHECK=1`).
//!
//! With `VICTORY_AB` naming it, it goes on and off while the title runs:
//! when it goes off, a copy with pieces still pending keeps them out of the
//! hashing after a send and has them all compared at its next submission
//! (declared or sent up), after which it is compared as before.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::shadow::{CardSpan, Shadow};

/// The size set (bytes; 0: none), whether on now or not.
fn size_set() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_LAZY_COMPARE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).min(1 << 20) << 20
    })
}

/// The smallest copy (bytes) taken this way, if on now. With `VICTORY_AB`
/// naming `VICTORY_LAZY_COMPARE_MB`: on (at the size set, or 64 MiB) and
/// off while the title runs.
pub(super) fn min() -> Option<u64> {
    let min = size_set();
    #[cfg(feature = "diagnostics")]
    let min = {
        static BIT: OnceLock<Option<u32>> = OnceLock::new();
        match *BIT.get_or_init(|| crate::ab::bit("VICTORY_LAZY_COMPARE_MB")) {
            Some(bit) if crate::ab::on(bit) => if min == 0 { 64 << 20 } else { min },
            Some(_) => 0,
            None => min,
        }
    };
    (min > 0).then(|| {
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            tracing::info!(
                mb = min >> 20,
                hot = hot_life(),
                sweep = sweep_len(),
                "copies in the card's memory this large are compared only where written lately, before a send, and in a sweep \
                 (VICTORY_LAZY_COMPARE_MB)"
            );
        }
        min
    })
}

fn hot_life() -> u8 {
    static N: OnceLock<u8> = OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_LAZY_HOT").ok().and_then(|v| v.trim().parse().ok()).filter(|&n| n > 0).unwrap_or(64))
}

fn sweep_len() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::env::var("VICTORY_LAZY_SWEEP").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(128))
}

/// Whether what flights may write of such a copy counts, for the steps that
/// wait for flights or are done on the card in their order, as only its
/// pieces written lately (`VICTORY_LAZY_NARROW=1`, with
/// `VICTORY_LAZY_COMPARE_MB`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs: `Line` then uses its narrowed ranges
/// only once every flight in it was joined while on). The skinning passes
/// declare the whole constants heap written; every constant read of it
/// then waited or was done on the card (5.5 ms a frame of planning on the
/// submitting thread upstream). A piece written for the first time is read
/// as the title has it until the sweep finds it, as its write-back is late
/// until then anyway. Refreshes still see every declared write.
pub(super) fn narrow() -> bool {
    let on = min().is_some() && crate::asked!("VICTORY_LAZY_NARROW");
    static TOLD: AtomicBool = AtomicBool::new(false);
    if on && !TOLD.swap(true, Ordering::Relaxed) {
        tracing::info!("flights' writes to big card copies count only where written lately (VICTORY_LAZY_NARROW)");
    }
    on
}

/// Whether `shadow` is compared this way, with `min` from [`min`] (read
/// once per submission, so that all of it sees the same).
pub(super) fn big(shadow: &Shadow, min: Option<u64>) -> bool {
    min.is_some_and(|min| shadow.span().1 >= min)
}

/// Whether a copy was ever compared this way.
pub(super) fn ever() -> bool {
    EVER.load(Ordering::Relaxed)
}

/// Whether `shadow` has pieces left out of a compare that none has
/// reached yet (from while [`min`] was on).
pub(super) fn held(shadow: &Shadow) -> bool {
    if !EVER.load(Ordering::Relaxed) {
        return false;
    }
    STATES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.get(&shadow.id())).is_some_and(|s| s.left > 0)
}

/// Whether [`hold_back`], [`sweep`] and the compare's mode 2 are for
/// `shadow` this submission.
pub(super) fn taken(shadow: &Shadow, min: Option<u64>) -> bool {
    big(shadow, min) || held(shadow)
}

/// Of the title range `[from, to)` of `shadow`: the parts in pieces written
/// lately, as title ranges.
pub(super) fn hot_within(shadow: &Shadow, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
    let start = shadow.span().0 as usize;
    let len = shadow.span().1 as usize;
    let (lo, hi) = (from.max(start) - start, to.min(start + len).saturating_sub(start));
    if lo >= hi {
        return;
    }
    let (first, last) = (shadow.card_piece_of(lo), shadow.card_piece_of(hi - 1));
    let states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = states.as_ref().and_then(|s| s.get(&shadow.id())) else {
        return;
    };
    for piece in first..=last {
        if state.hot.get(piece as usize).is_some_and(|&h| h > 0) {
            let (a, b) = piece_offsets(shadow, piece);
            let (a, b) = (a.max(lo) + start, b.min(hi) + start);
            match out.last_mut() {
                Some(last) if last.1 >= a => last.1 = last.1.max(b),
                _ => out.push((a, b)),
            }
        }
    }
}

/// What is known of one copy's pieces.
#[derive(Default)]
struct State {
    /// Per piece: compares left while it counts as written lately.
    hot: Vec<u8>,
    /// Per piece: left out of a compare since it was last compared.
    pending: Vec<bool>,
    /// Per piece: pending and sent up without being hashed again.
    forced: Vec<bool>,
    /// Where the sweep goes on.
    cursor: usize,
    /// Pieces pending.
    left: usize,
}

impl State {
    fn sized(&mut self, pieces: usize) {
        if self.hot.len() < pieces {
            self.hot.resize(pieces, 0);
            self.pending.resize(pieces, false);
            self.forced.resize(pieces, false);
        }
    }

    /// Piece `p` is compared now: neither pending nor forced.
    fn compared(&mut self, p: usize) {
        if self.pending[p] {
            self.left -= 1;
        }
        self.pending[p] = false;
        self.forced[p] = false;
    }

    /// Piece `p` is left out of a compare.
    fn left_out(&mut self, p: usize) {
        if !self.pending[p] {
            self.left += 1;
        }
        self.pending[p] = true;
    }

    /// Of `pieces` sent up: those to hash again, in order, each once. The
    /// pending ones keep their hashes and are forced into this
    /// submission's compare.
    fn hold_back(&mut self, pieces: impl IntoIterator<Item = u32>) -> Vec<u32> {
        let mut kept = Vec::new();
        for piece in pieces {
            let p = piece as usize;
            if self.pending.get(p).copied().unwrap_or(false) {
                self.forced[p] = true;
            } else {
                kept.push(piece);
            }
        }
        kept.sort_unstable();
        kept.dedup();
        kept
    }

    /// Of `n` pieces from `first` on, declared: the runs `[i0, i1)` (by
    /// index from `first`) to compare now, the others left out; and how
    /// many of each.
    fn select(&mut self, first: u32, n: u32) -> (Vec<(u32, u32)>, u64, u64) {
        let mut out: Vec<(u32, u32)> = Vec::new();
        let (mut now, mut left) = (0u64, 0u64);
        for i in 0..n {
            let p = (first + i) as usize;
            let Some(&hot) = self.hot.get(p) else {
                continue;
            };
            if hot > 0 || self.forced[p] {
                self.compared(p);
                now += 1;
                match out.last_mut() {
                    Some(last) if last.1 == i => last.1 = i + 1,
                    _ => out.push((i, i + 1)),
                }
            } else {
                self.left_out(p);
                left += 1;
            }
        }
        (out, now, left)
    }

    /// The forced pieces still pending, and the next `most` pending pieces
    /// of the sweep: to compare now, sorted, each once; and how many were
    /// forced and how many swept.
    fn sweep(&mut self, most: usize) -> (Vec<u32>, u64, u64) {
        let n = self.pending.len();
        let mut out = Vec::new();
        for p in 0..n {
            if self.forced[p] {
                self.compared(p);
                out.push(p as u32);
            }
        }
        let forced = out.len() as u64;
        let (mut taken, mut looked) = (0, 0);
        while taken < most && looked < n && self.left > 0 {
            let p = self.cursor % n;
            self.cursor = (p + 1) % n;
            looked += 1;
            if self.pending[p] {
                self.compared(p);
                out.push(p as u32);
                taken += 1;
            }
        }
        out.sort_unstable();
        out.dedup();
        (out, forced, taken as u64)
    }

    /// Of `n` compared pieces from `first` on, those `flagged` (by index
    /// from `first`) were found written: hot again; the others cool by one.
    fn found(&mut self, first: u32, n: u32, life: u8, flagged: impl Fn(u32) -> bool) -> u64 {
        let mut hits = 0;
        for i in 0..n {
            let Some(hot) = self.hot.get_mut((first + i) as usize) else {
                continue;
            };
            if flagged(i) {
                *hot = life;
                hits += 1;
            } else {
                *hot = hot.saturating_sub(1);
            }
        }
        hits
    }
}

static STATES: Mutex<Option<HashMap<u64, State>>> = Mutex::new(None);
/// Whether [`STATES`] ever held a copy.
static EVER: AtomicBool = AtomicBool::new(false);

/// Since the last line: pieces compared (hot or forced in a declared span;
/// forced outside one; swept), left out, found written.
static STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn with<R>(shadow: &Shadow, f: impl FnOnce(&mut State) -> R) -> R {
    let pieces = pieces_of(shadow);
    let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    EVER.store(true, Ordering::Relaxed);
    let state = states.get_or_insert_with(HashMap::new).entry(shadow.id()).or_default();
    state.sized(pieces);
    f(state)
}

/// How many pieces the copy has (piece 0 holds offset 0).
fn pieces_of(shadow: &Shadow) -> usize {
    let len = shadow.span().1 as usize;
    if len == 0 { 0 } else { shadow.card_piece_of(len - 1) as usize + 1 }
}

/// The offsets of the copy's piece `piece`.
fn piece_offsets(shadow: &Shadow, piece: u32) -> (usize, usize) {
    let full = shadow.card_run(0, usize::MAX);
    shadow.card_piece(&full, piece - full.first)
}

/// Contiguous runs of the sorted, unique `pieces`, as spans of the copy.
fn runs_of(shadow: &Shadow, pieces: &[u32]) -> Vec<CardSpan> {
    runs_of_pieces(pieces)
        .into_iter()
        .filter_map(|(a, b)| {
            let (lo, hi) = (piece_offsets(shadow, a).0, piece_offsets(shadow, b - 1).1);
            (lo < hi).then(|| shadow.card_run(lo, hi))
        })
        .collect()
}

/// Contiguous runs `[a, b)` of the sorted, unique `pieces`.
fn runs_of_pieces(pieces: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &p in pieces {
        match out.last_mut() {
            Some(last) if last.1 == p => last.1 = p + 1,
            _ => out.push((p, p + 1)),
        }
    }
    out
}

/// The hash passes after a send: of `runs`, the pending pieces are left
/// out (and forced into this submission's compare).
pub(super) fn hold_back(shadow: &Shadow, runs: Vec<CardSpan>) -> Vec<CardSpan> {
    let kept = with(shadow, |state| state.hold_back(runs.iter().flat_map(|run| run.first..run.first + run.pieces)));
    runs_of(shadow, &kept)
}

/// Of a declared `span` of the copy: the runs `[i0, i1)` of its pieces (by
/// index in the span) to compare now; the others are marked pending.
pub(super) fn select(shadow: &Shadow, span: &CardSpan) -> Vec<(u32, u32)> {
    let (out, now, left) = with(shadow, |state| state.select(span.first, span.pieces));
    STATS[0].fetch_add(now, Ordering::Relaxed);
    STATS[3].fetch_add(left, Ordering::Relaxed);
    out
}

/// A declared `span` of a copy [`held`] but no longer compared this way is
/// compared whole: its pieces are no longer pending.
pub(super) fn compared_whole(shadow: &Shadow, span: &CardSpan) {
    with(shadow, |state| {
        for p in span.first..span.first + span.pieces {
            if (p as usize) < state.pending.len() {
                state.compared(p as usize);
            }
        }
    });
}

/// After the declared spans: the copy's forced pieces still pending, and the
/// next pending pieces of the sweep (all of them when the copy is no longer
/// [`big`]), as spans to compare now.
pub(super) fn sweep(shadow: &Shadow, all: bool) -> Vec<CardSpan> {
    let (pieces, forced, swept) = with(shadow, |state| state.sweep(if all { usize::MAX } else { sweep_len() }));
    STATS[1].fetch_add(forced, Ordering::Relaxed);
    STATS[2].fetch_add(swept, Ordering::Relaxed);
    runs_of(shadow, &pieces)
}

/// A compared span of the copy: which of its pieces were found written
/// (`flagged`, by index in the span).
pub(super) fn found(shadow: &Shadow, span: &CardSpan, flagged: impl Fn(u32) -> bool) {
    let hits = with(shadow, |state| state.found(span.first, span.pieces, hot_life(), flagged));
    STATS[4].fetch_add(hits, Ordering::Relaxed);
}

/// The frame-rate line's (diagnostics): what the lazy compares did per
/// frame since the last.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [hot, forced, swept, left, found] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if min().is_none() && hot + forced + swept + found == 0.0 {
        return;
    }
    let (hot_now, held) = STATES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), |s| {
        (s.values().map(|s| s.hot.iter().filter(|&&h| h > 0).count()).sum::<usize>(), s.values().map(|s| s.left).sum::<usize>())
    });
    tracing::info!(
        "lazy compares of copies in the card's memory per frame: {hot:.0} pieces compared as written lately, {forced:.0} before a \
         send, {swept:.0} in the sweep; {left:.0} left out; {found:.0} found written; now {hot_now} written lately, {held} pending \
         (VICTORY_LAZY_COMPARE_MB is {}, VICTORY_LAZY_NARROW {})",
        min().map_or(0, |m| m >> 20),
        if narrow() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::{State, runs_of_pieces};

    fn state(pieces: usize) -> State {
        let mut s = State::default();
        s.sized(pieces);
        s
    }

    /// Every declared piece is compared now or left pending, and the sweep
    /// reaches every pending one within a turn of the copy.
    #[test]
    fn declared_pieces_are_compared_now_or_swept_later() {
        let mut s = state(10);
        s.hot[3] = 1;
        let (runs, now, left) = s.select(2, 5);
        assert_eq!(runs, vec![(1, 2)]);
        assert_eq!((now, left), (1, 4));
        assert_eq!(s.left, 4);
        let mut swept = Vec::new();
        for _ in 0..10 {
            swept.extend(s.sweep(1).0);
        }
        swept.sort_unstable();
        assert_eq!(swept, vec![2, 4, 5, 6]);
        assert_eq!(s.left, 0);
    }

    /// A pending piece sent up is not hashed again, and is compared in the
    /// same submission: in the declared span if it is in one, else by the
    /// sweep, before any other pending piece.
    #[test]
    fn pending_pieces_sent_up_keep_their_hashes_and_are_compared() {
        let mut s = state(8);
        s.select(0, 8);
        assert_eq!(s.left, 8);
        let hashed = s.hold_back([1, 2, 2, 9]);
        assert_eq!(hashed, vec![9]);
        let (runs, _, _) = s.select(0, 2);
        assert_eq!(runs, vec![(1, 2)]);
        let (swept, forced, taken) = s.sweep(0);
        assert_eq!((swept, forced, taken), (vec![2], 1, 0));
        assert!(!s.forced.iter().any(|&f| f));
        assert_eq!(s.left, 6);
    }

    /// With everything asked of the sweep (the switch gone off) nothing is
    /// left pending.
    #[test]
    fn a_whole_sweep_leaves_nothing_pending() {
        let mut s = state(300);
        s.select(0, 300);
        s.cursor = 123;
        let (swept, _, taken) = s.sweep(usize::MAX);
        assert_eq!(taken, 300);
        assert_eq!(swept, (0..300).collect::<Vec<u32>>());
        assert_eq!(s.left, 0);
        assert!(!s.pending.iter().any(|&p| p));
    }

    /// A piece found written is hot for `life` compares, then cools.
    #[test]
    fn found_pieces_stay_hot_for_their_life() {
        let mut s = state(4);
        assert_eq!(s.found(1, 2, 2, |i| i == 0), 1);
        assert_eq!(s.hot, vec![0, 2, 0, 0]);
        s.found(1, 1, 2, |_| false);
        s.found(1, 1, 2, |_| false);
        assert_eq!(s.hot[1], 0);
        let (runs, _, left) = s.select(0, 4);
        assert!(runs.is_empty());
        assert_eq!(left, 4);
    }

    #[test]
    fn piece_runs_are_contiguous() {
        assert_eq!(runs_of_pieces(&[]), vec![]);
        assert_eq!(runs_of_pieces(&[0, 1, 2, 5, 7, 8]), vec![(0, 3), (5, 6), (7, 9)]);
    }
}
