//! The ranges of a host copy taken whole (`Shadow::ranged`): the last one and
//! the longest, and with `VICTORY_RANGE_MEMO=1` a memo of more (off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs).
//!
//! After Stas Darevskiy (two commits of 30 Nov 2026: the memo, and its
//! saved count in diagnostics builds only), GPL-3.0 as this repository;
//! adapted to this tree's `ranged`, which is a lock inside `copied`'s, and
//! to its stamps (`VICTORY_REFRESH_STAMPS`, `super::checks`).
//!
//! `copied` notes a page only when a refresh holds all of it (a page held in
//! part "stays stale for the rest"), so a page of one of the title's big
//! buffers whose draws each read a few KB of it is never noted, and is read
//! again at every refresh of such a range, written or not, unless the range
//! is held by one of the two ranges kept. With hundreds of ranges of a copy
//! in a submission those two are taken by others long before the same range
//! is asked for again by the next submission. Upstream (a drive of 30 Nov):
//! "copies 23.3 ms 82.8 MB" a frame while the copies in the card's memory
//! sent up only 17 MB; some 60 MB a frame were read, compared and found as
//! they were, the same bytes up to 19 times a frame. Here the frame line has
//! "copies 13.1 ms 76.8 MB" against 11.4 MB sent up (run newbase-inrun of 2
//! Dec), and the submission's refreshes lie on the frame's chain of waits.
//!
//! The memo is a slot each in a small table of the copy's own
//! ([`SLOTS`]), picked by the hash of the range's ends ([`slot`]), so that a
//! range asked for again is found as taken whole whatever other ranges of
//! the copy were taken in between.
//!
//! Why it is sound: a slot says what the two kept ranges say, with the same
//! proof, that all of the range was in the copy as of that asking; a page of
//! it written since (an asking's note above it) is copied again as before.
//! Nothing takes a copy's notes back (`copied` only grows, and its bytes
//! change only by refreshes and by what shaders write, which `pending` keeps
//! out of these looks as before), so a note that lives long is as good as
//! one that lives short; a slot taken by another range only forgets, which
//! copies as before. A range of a slot dropped with no kept range holding it
//! as late counts `Shadow::ranged_moved` up, as one of the two does, so a
//! copy's stamp that leaned on it is no longer trusted. (With the switch
//! turned off by `VICTORY_AB` the memo is not looked at: a stamp that leaned
//! on it still holds, and says what is so; with `VICTORY_REFRESH_STAMPS=check`
//! such a look may be counted as differing from the journal, as in
//! `super::checks`' notes, never as a stale copy.)
//!
//! What it costs: a slot's three words more for each look, under the same
//! lock; 64 slots of 24 bytes for each copy longer than 4 KiB once the switch
//! has been on at a refresh of it (some 7 MB for 4,400 copies). How to
//! measure: the memo's line (refreshes found to copy nothing by it alone and
//! their MB, MB left out of refreshes that copied) beside "copies ... MB" of
//! the frame line and the submitting thread's refreshes.

use std::sync::atomic::{AtomicU64, Ordering};

/// Whether a copy remembers more of the ranges it took whole than the last
/// one and the longest (`VICTORY_RANGE_MEMO`).
pub(super) fn on() -> bool {
    #[cfg(test)]
    if ON_IN_TEST.get() {
        return true;
    }
    crate::asked!("VICTORY_RANGE_MEMO")
}

#[cfg(test)]
thread_local! {
    /// [`on`], for what this thread does.
    pub(super) static ON_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Slots of a copy's memo.
const SLOTS: usize = 64;

/// The smallest copy given a memo: one of a 4 KiB page or less is held whole
/// by its pages' notes.
const SMALL: u64 = 4096;

/// A copy's ranges taken whole (from, past the end, the asking after which
/// it was): the last and the longest, and the memo ([`on`]; empty until the
/// switch is on at a refresh of the copy).
#[derive(Default)]
pub(super) struct Ranged {
    kept: [(usize, usize, u64); 2],
    memo: Vec<(usize, usize, u64)>,
}

/// The memo's slot of `[from, to)` among `slots` (a power of two).
fn slot(from: usize, to: usize, slots: usize) -> usize {
    let h = (from as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (to as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    ((h ^ (h >> 29)) as usize) & (slots - 1)
}

impl Ranged {
    /// The latest asking after which a range that holds `[from, to)` was
    /// taken whole: as the two kept say it, and as the memo's slot of the
    /// range says it (0: none, or the switch is off).
    pub(super) fn holding(&self, from: usize, to: usize) -> (u64, u64) {
        let held = |r: &(usize, usize, u64)| if r.0 <= from && to <= r.1 { r.2 } else { 0 };
        let kept = self.kept.iter().map(held).max().unwrap_or(0);
        let memo = if self.memo.is_empty() || !on() { 0 } else { held(&self.memo[slot(from, to, self.memo.len())]) };
        (kept, memo)
    }

    /// All of `[from, to)` is in the copy (of `len` bytes) as of asking
    /// `now`: it is the last range kept, the longest if it is, and with the
    /// switch on in its slot of the memo. If a range dropped from either is
    /// held by none left as late, `moved` is counted up first (with
    /// `armed`, `super::checks::stamps_armed`: a stamp asked from then on
    /// finds it moved).
    pub(super) fn took(&mut self, from: usize, to: usize, now: u64, len: u64, armed: bool, moved: &AtomicU64) {
        let mut next = self.kept;
        next[0] = (from, to, now);
        if to - from >= next[1].1 - next[1].0 {
            next[1] = (from, to, now);
        }
        let memo = on() && len > SMALL;
        if memo && self.memo.is_empty() {
            self.memo = vec![(0, 0, 0); SLOTS];
            #[cfg(feature = "diagnostics")]
            SAVED[MEMOS].fetch_add(1, Ordering::Relaxed);
        }
        let k = slot(from, to, SLOTS);
        if armed {
            let mut dropped = super::checks::ranged_dropped(&self.kept, &next);
            if memo {
                let was = self.memo[k];
                let holds = |e: &(usize, usize, u64)| e.0 <= was.0 && was.1 <= e.1 && e.2 >= was.2;
                dropped |= was.2 != 0 && !holds(&(from, to, now)) && !next.iter().any(holds);
            }
            if dropped {
                moved.fetch_add(1, Ordering::SeqCst);
            }
        }
        self.kept = next;
        if memo {
            self.memo[k] = (from, to, now);
        }
    }
}

/// Since the last line ([`line`]): looks ([`super::Shadow::nothing_new`])
/// found to copy nothing by the memo alone (the two kept would have had them
/// copy), their bytes, bytes of refreshes that copied something that the
/// memo kept from being read again; and copies given a memo since the start.
#[cfg(feature = "diagnostics")]
static SAVED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
const LOOKS: usize = 0;
#[cfg(feature = "diagnostics")]
const LOOK_BYTES: usize = 1;
#[cfg(feature = "diagnostics")]
const KEPT_BYTES: usize = 2;
#[cfg(feature = "diagnostics")]
const MEMOS: usize = 3;

/// A look at `bytes` found nothing new by the memo alone.
#[cfg(feature = "diagnostics")]
pub(super) fn look_saved(bytes: usize) {
    SAVED[LOOKS].fetch_add(1, Ordering::Relaxed);
    SAVED[LOOK_BYTES].fetch_add(bytes as u64, Ordering::Relaxed);
}

/// A refresh that copied left out `bytes` by the memo alone.
#[cfg(feature = "diagnostics")]
pub(super) fn kept_saved(bytes: usize) {
    if bytes != 0 {
        SAVED[KEPT_BYTES].fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// The memo's line, per frame, while the switch is on or `VICTORY_AB` names
/// it, or it saved anything. (Looks made in batches under one read of the
/// journal, `VICTORY_NOTHING_NEW_BATCH`, are not counted.)
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [looks, look_bytes, kept] = [LOOKS, LOOK_BYTES, KEPT_BYTES].map(|i| SAVED[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if !on() && crate::ab::bit("VICTORY_RANGE_MEMO").is_none() && looks == 0.0 && kept == 0.0 {
        return;
    }
    tracing::info!(
        "ranges of host copies known as taken whole by the memo alone per frame (VICTORY_RANGE_MEMO is {}): {looks:.0} refreshes \
         found to copy nothing ({:.1} MB not read again), {:.1} MB more left out of refreshes that copied; {} copies with a memo \
         since the start",
        if on() { "on" } else { "off" },
        look_bytes / 1e6,
        kept / 1e6,
        SAVED[MEMOS].load(Ordering::Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the switch off the two kept ranges alone answer; with it on, a
    /// range taken before others is still found, until its slot is taken by
    /// another range; a copy of a page or less has no memo.
    #[test]
    fn the_memo_holds_ranges_the_two_forget() {
        let moved = AtomicU64::new(1);
        let mut r = Ranged::default();
        // The last and the longest: `long`, then `c` last.
        let (a, long, c) = ((100, 200), (1000, 3000), (5000, 5010));
        for (k, (from, to)) in [a, long, c].into_iter().enumerate() {
            r.took(from, to, 5 + k as u64, 1 << 20, false, &moved);
        }
        assert_eq!(r.holding(a.0, a.1), (0, 0), "forgotten by the two");
        assert_eq!(r.holding(long.0, long.1), (6, 0), "the longest");
        assert_eq!(r.holding(c.0 + 2, c.1 - 2), (7, 0), "the last holds what lies in it");
        ON_IN_TEST.set(true);
        r.took(a.0, a.1, 8, 1 << 20, false, &moved);
        r.took(c.0, c.1, 9, 1 << 20, false, &moved);
        let lost = slot(c.0, c.1, SLOTS) == slot(a.0, a.1, SLOTS);
        assert_eq!(r.holding(a.0, a.1), (0, if lost { 0 } else { 8 }), "the memo, but for a slot taken since");
        let mut small = Ranged::default();
        small.took(0, 4096, 3, 4096, false, &moved);
        small.took(10, 20, 4, 4096, false, &moved);
        small.took(30, 40, 5, 4096, false, &moved);
        assert_eq!(small.holding(0, 4096), (3, 0), "no memo for a page or less");
        ON_IN_TEST.set(false);
        assert_eq!(r.holding(a.0, a.1), (0, 0), "switched off: not looked at");
    }

    /// A range dropped from the memo with none kept holding it as late counts
    /// the copy's ranges moved; the same range taken again later does not.
    #[test]
    fn a_range_dropped_from_the_memo_is_counted() {
        ON_IN_TEST.set(true);
        let moved = AtomicU64::new(1);
        let mut r = Ranged::default();
        // Two ranges of one slot, and a long range of another slot that
        // holds neither.
        let a = (0, 32);
        let b = (1..10_000usize)
            .map(|n| (n * 64, n * 64 + 32))
            .find(|&(from, to)| slot(from, to, SLOTS) == slot(a.0, a.1, SLOTS))
            .expect("two ranges of one slot");
        let long = (1..10_000usize)
            .map(|n| ((1 << 30) + n * 64, (1 << 30) + n * 64 + (1 << 20)))
            .find(|&(from, to)| slot(from, to, SLOTS) != slot(a.0, a.1, SLOTS))
            .expect("a range of another slot");
        r.took(a.0, a.1, 5, 1 << 20, true, &moved);
        // (Dropped from the two here, and counted: held by the memo still.)
        r.took(long.0, long.1, 6, 1 << 20, true, &moved);
        let before = moved.load(Ordering::SeqCst);
        r.took(b.0, b.1, 7, 1 << 20, true, &moved);
        assert!(moved.load(Ordering::SeqCst) > before, "the first range is gone from the memo");
        let before = moved.load(Ordering::SeqCst);
        r.took(b.0, b.1, 8, 1 << 20, true, &moved);
        assert_eq!(moved.load(Ordering::SeqCst), before, "the same range again, later: held");
        ON_IN_TEST.set(false);
    }
}
