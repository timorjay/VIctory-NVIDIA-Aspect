//! Wider opens at a write fault and fewer protection changes when guarding
//! again: the range logic alone, no Windows call ([`super::open_unlocked`],
//! [`super::protect_here`] and [`super::cover`] make the calls).
//!
//! A write fault on a guarded block costs the title's thread an exception's
//! trip through the kernel and the vectored handlers, a change of protection
//! (some 5 us here, one at a time per process), and later, on whoever asks,
//! a change back. A title that fills memory in order faults once a block.
//! Xenia opens up to 256 KiB at a fault where it can (xenia-project/xenia,
//! `src/xenia/gpu/shared_memory.cc`, `SharedMemory::MemoryInvalidationCallback`,
//! the 64 pages of the faulting page's 256 KiB-aligned group, stopping at
//! pages the GPU wrote): a software-rendered title's CPU time went from 3 ms
//! a frame with 64 KiB to 0.7 ms with 256 KiB there. Here the group is
//! [`window`], and what stops the reach is a block that is not read-only by
//! our hand, not alike, or not of the same view ([`reach`]).
//!
//! [`Adapt`]: the width for a region, grown after faults that come one after
//! the other, made smaller again when they do not.

/// The widest open, in blocks (4 MiB of 64 KiB blocks).
pub(super) const MOST: usize = 64;

/// The level [`Adapt`] grows to unless a width is given: 16 blocks, 1 MiB.
pub(super) const ADAPT_LEVEL: u8 = 4;

/// The blocks of a width of `kb` KiB: a power of two from 1 to [`MOST`]
/// (rounded down; 0 and anything under 128 KiB is 1, no widening).
pub(super) fn blocks_of_kb(kb: u64, block: usize) -> usize {
    let blocks = (kb.saturating_mul(1024) / block as u64).clamp(1, MOST as u64) as usize;
    1 << (usize::BITS - 1 - blocks.leading_zeros())
}

/// The level of a width of `blocks` (a power of two): its log2.
pub(super) fn level_of(blocks: usize) -> u8 {
    blocks.max(1).trailing_zeros() as u8
}

/// The `width`-aligned group of blocks `block` lies in, inside `[lo, hi)`
/// (the view's blocks), which holds `block`.
pub(super) fn window(block: usize, width: usize, (lo, hi): (usize, usize)) -> (usize, usize) {
    debug_assert!(width.is_power_of_two() && (lo..hi).contains(&block));
    let start = block & !(width - 1);
    (start.max(lo), start.saturating_add(width).min(hi))
}

/// The blocks of `window` next to `block` that `take` gives, `block`'s own
/// included (it is the caller's already): upwards first, a title's copy goes
/// that way, then downwards, each way up to the first one `take` refuses.
/// `take` is asked for each block once at most, and nothing past a refusal.
pub(super) fn reach(block: usize, (lo, hi): (usize, usize), mut take: impl FnMut(usize) -> bool) -> (usize, usize) {
    let mut end = block + 1;
    while end < hi && take(end) {
        end += 1;
    }
    let mut start = block;
    while start > lo && take(start - 1) {
        start -= 1;
    }
    (start, end)
}

/// `[from, to)`, cut where the views end: `view_end(block)` is the end of
/// the view `block` lies in, `None` if none is known (that block is a piece
/// of its own, done the old way). The pieces in order, each `(from, to,
/// known)`.
pub(super) fn pieces(from: usize, to: usize, mut view_end: impl FnMut(usize) -> Option<usize>) -> Vec<(usize, usize, bool)> {
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        match view_end(at) {
            Some(end) if end > at => {
                let end = end.min(to);
                out.push((at, end, true));
                at = end;
            }
            _ => {
                out.push((at, at + 1, false));
                at += 1;
            }
        }
    }
    out
}

/// Sorted, distinct `blocks` in runs of neighbours `(first, past the last)`
/// that `together(a, b)` lets share a call (a and b neighbours).
pub(super) fn runs(blocks: &[usize], mut together: impl FnMut(usize, usize) -> bool) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for &block in blocks {
        match out.last_mut() {
            Some((_, end)) if *end == block && together(block - 1, block) => *end = block + 1,
            _ => out.push((block, block + 1)),
        }
    }
    out
}

/// What is known of a region's faults, in a word: where the last open ended
/// (its block's low 32 bits), the level of the width (1 << level blocks),
/// faults in a row that came just after the last open, and whether the last
/// one did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) struct Adapt {
    pub(super) end: u32,
    pub(super) level: u8,
    pub(super) hits: u8,
    pub(super) missed: bool,
}

/// Faults in a row after the last open that make the width double.
pub(super) const HITS: u8 = 2;

impl Adapt {
    pub(super) fn unpack(word: u64) -> Adapt {
        Adapt { end: word as u32, level: (word >> 32 & 0xf) as u8, hits: (word >> 36 & 0x7) as u8, missed: word >> 39 & 1 != 0 }
    }

    pub(super) fn pack(self) -> u64 {
        u64::from(self.end) | u64::from(self.level & 0xf) << 32 | u64::from(self.hits & 0x7) << 36 | u64::from(self.missed) << 39
    }

    /// The width for a fault now, in blocks.
    pub(super) fn width(self, most: u8) -> usize {
        1 << self.level.min(most)
    }

    /// Whether a fault at `block` follows the last open: at its end, or
    /// within one width past it (a writer that skips a block it does not
    /// change).
    fn follows(self, block: usize) -> bool {
        let ahead = (block as u32).wrapping_sub(self.end);
        (ahead as usize) < self.width(u8::MAX).max(1)
    }

    /// After a fault at `block` that opened `[opened.0, opened.1)`: the
    /// next state, and +1 if the width grew, -1 if it shrank. Two misses in
    /// a row halve the width (one, another writer in the region between two
    /// of a copy's faults, does not); [`HITS`] faults in a row that follow
    /// double it, up to `most`.
    pub(super) fn after(self, block: usize, opened: (usize, usize), most: u8) -> (Adapt, i8) {
        let mut next = Adapt { end: opened.1 as u32, ..self };
        let mut moved = 0;
        if self.follows(block) {
            next.missed = false;
            next.hits = self.hits + 1;
            if next.hits >= HITS {
                next.hits = 0;
                if self.level < most {
                    next.level = self.level + 1;
                    moved = 1;
                }
            }
        } else {
            next.hits = 0;
            next.missed = true;
            if self.missed && self.level > 0 {
                next.level = self.level - 1;
                next.missed = false;
                moved = -1;
            }
        }
        if next.level > most {
            next.level = most;
            moved = -1;
        }
        (next, moved)
    }
}

/// The slot of the region `block` lies in (4 MiB regions; `slots` a power
/// of two).
pub(super) fn slot(block: usize, slots: usize) -> usize {
    (((block >> 6) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize & (slots - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: usize = 64 << 10;

    #[test]
    fn widths_are_powers_of_two_of_blocks() {
        assert_eq!(blocks_of_kb(0, B), 1);
        assert_eq!(blocks_of_kb(64, B), 1);
        assert_eq!(blocks_of_kb(127, B), 1);
        assert_eq!(blocks_of_kb(128, B), 2);
        assert_eq!(blocks_of_kb(256, B), 4);
        assert_eq!(blocks_of_kb(300, B), 4);
        assert_eq!(blocks_of_kb(1 << 30, B), MOST);
        assert_eq!(level_of(1), 0);
        assert_eq!(level_of(16), 4);
    }

    #[test]
    fn the_window_is_aligned_and_inside_the_view() {
        assert_eq!(window(13, 4, (0, 100)), (12, 16));
        assert_eq!(window(12, 4, (0, 100)), (12, 16));
        assert_eq!(window(13, 4, (13, 100)), (13, 16), "the view begins in the group");
        assert_eq!(window(13, 4, (10, 14)), (12, 14), "and ends in it");
        assert_eq!(window(13, 1, (0, 100)), (13, 14));
    }

    #[test]
    fn the_reach_stops_at_the_first_refusal_each_way() {
        let mut asked = Vec::new();
        let got = reach(13, (12, 16), |b| {
            asked.push(b);
            b != 15
        });
        assert_eq!(got, (12, 15));
        assert_eq!(asked, vec![14, 15, 12], "nothing past 15 upwards, then down");
        let mut asked = Vec::new();
        assert_eq!(
            reach(13, (8, 16), |b| {
                asked.push(b);
                b != 11
            }),
            (12, 16)
        );
        assert_eq!(asked, vec![14, 15, 12, 11], "nothing under 11");
        assert_eq!(reach(13, (13, 14), |_| panic!("no other block in the window")), (13, 14));
    }

    #[test]
    fn a_reach_with_nothing_given_is_the_block() {
        assert_eq!(reach(5, (4, 8), |_| false), (5, 6));
    }

    #[test]
    fn runs_are_cut_at_views() {
        // Views [0, 3), [3, 4), then unknown 4, then [5, 9).
        let end = |b: usize| match b {
            0..3 => Some(3),
            3 => Some(4),
            5..9 => Some(9),
            _ => None,
        };
        assert_eq!(pieces(1, 8, end), vec![(1, 3, true), (3, 4, true), (4, 5, false), (5, 8, true)]);
        assert_eq!(pieces(2, 2, end), vec![]);
    }

    #[test]
    fn neighbours_share_a_call_where_allowed() {
        assert_eq!(runs(&[1, 2, 3, 5, 6, 9], |_, _| true), vec![(1, 4), (5, 7), (9, 10)]);
        assert_eq!(runs(&[1, 2, 3], |a, _| a != 1), vec![(1, 2), (2, 4)]);
        assert_eq!(runs(&[], |_, _| true), vec![]);
    }

    #[test]
    fn the_state_packs_into_a_word() {
        for a in [Adapt::default(), Adapt { end: u32::MAX, level: 6, hits: 1, missed: true }, Adapt { end: 7, level: 15, hits: 7, missed: false }] {
            assert_eq!(Adapt::unpack(a.pack()), a);
        }
    }

    /// A fault at `block`: the width the state gives, the window opened in
    /// one view with every block given that is not `open` already, and the
    /// state after.
    fn fault_in(a: Adapt, block: usize, most: u8, open: &mut std::collections::BTreeSet<usize>) -> (Adapt, (usize, usize), i8) {
        let opened = reach(block, window(block, a.width(most), (0, 1 << 20)), |b| !open.contains(&b));
        open.extend(opened.0..opened.1);
        let (next, moved) = a.after(block, opened, most);
        (next, opened, moved)
    }

    fn fault(a: Adapt, block: usize, most: u8) -> (Adapt, (usize, usize), i8) {
        fault_in(a, block, most, &mut Default::default())
    }

    #[test]
    fn a_writer_in_order_widens_the_open_up_to_the_most() {
        let mut a = Adapt::default();
        let mut block = 1000;
        let mut faults = 0;
        let mut widths = Vec::new();
        let mut open = std::collections::BTreeSet::new();
        while block < 1000 + 256 {
            let (next, opened, _) = fault_in(a, block, 4, &mut open);
            assert_eq!(opened.0, block, "the blocks before were opened already");
            widths.push(opened.1 - opened.0);
            block = opened.1;
            a = next;
            faults += 1;
        }
        assert_eq!(a.level, 4);
        assert!(faults < 40, "{faults} faults for 256 blocks: {widths:?}");
        assert_eq!(*widths.iter().max().unwrap(), 16);
    }

    #[test]
    fn faults_here_and_there_narrow_it_again() {
        let mut a = Adapt { end: 500, level: 4, hits: 0, missed: false };
        let mut at = 7;
        let mut moves = Vec::new();
        for _ in 0..12 {
            // Every fault far from the last open.
            at = (at * 7919 + 13) % 100_000 + 10_000;
            let (next, _, moved) = fault(a, at, 4);
            moves.push(moved);
            a = next;
        }
        assert_eq!(a.level, 0, "{moves:?}");
        assert_eq!(moves.iter().filter(|&&m| m == -1).count(), 4);
    }

    #[test]
    fn one_miss_between_faults_in_order_keeps_the_width() {
        let a = Adapt { end: 100, level: 3, hits: 0, missed: false };
        let (a, _, moved) = fault(a, 5000, 4);
        assert_eq!((a.level, moved), (3, 0));
        let (a, _, moved) = fault(a, a.end as usize, 4);
        assert_eq!((a.level, a.missed, moved), (3, false, 0));
    }

    #[test]
    fn a_gap_of_less_than_a_width_still_follows() {
        let a = Adapt { end: 100, level: 2, hits: 1, missed: false };
        let (next, moved) = a.after(103, (103, 104), 4);
        assert_eq!((next.level, moved), (3, 1));
        let (next, _) = a.after(104, (104, 105), 4);
        assert_eq!(next.level, 2, "a full width past the end does not");
        assert!(next.missed);
    }

    #[test]
    fn a_lower_most_brings_the_level_down() {
        let a = Adapt { end: 100, level: 5, hits: 0, missed: false };
        assert_eq!(a.width(2), 4);
        let (next, moved) = a.after(100, (100, 104), 2);
        assert_eq!((next.level, moved), (2, -1));
    }

    #[test]
    fn regions_spread_over_slots() {
        let used: std::collections::BTreeSet<usize> = (0..256).map(|r| slot(r << 6, 1024)).collect();
        assert!(used.len() > 200, "{}", used.len());
        assert_eq!(slot(5 << 6, 1024), slot((5 << 6) + 63, 1024), "one slot a region");
    }
}
