//! Which page ranges were asked about after which asking number
//! (`VICTORY_ASK_SHARED`, [`super::ask_shared`]), and the floors our own
//! writes put under those numbers. The bookkeeping alone, no Windows call.
//!
//! Ported from ReZOnGithub/VIctory-lap 3dc581ca238f8d877a8d98106e9c88f6e43dedad
//! (`Stamps`, `FLOORS`, `ASK_FLOOR`), on c40337295c7d7b943915c415bd6092a22efc62b3
//! (`VICTORY_ASK_MARKS`), GPL-3.0 as this.

use std::collections::BTreeMap;

/// So many ranges kept, and they are forgotten (forgetting says less: a
/// range not known as asked is asked).
const MOST: usize = 1 << 14;

/// Page ranges and the number taken before the last kernel asking about each
/// whose pages are noted: by first page, (last page, number), the ranges
/// apart.
#[derive(Default)]
pub(super) struct Stamps(BTreeMap<usize, (usize, u64)>);

impl Stamps {
    pub(super) const fn new() -> Stamps {
        Stamps(BTreeMap::new())
    }

    /// Pages `[first, last)` were asked about after number `stamp`. What it
    /// overlaps takes its number, lower or not: a lower one says less.
    pub(super) fn put(&mut self, first: usize, last: usize, stamp: u64) {
        if first >= last {
            return;
        }
        if self.0.len() >= MOST {
            self.0.clear();
        }
        // Those that begin before `last` and end after `first`: the ranges
        // are apart, so their ends are in the order of their beginnings.
        let over: Vec<(usize, (usize, u64))> =
            self.0.range(..last).rev().take_while(|(_, (end, _))| *end > first).map(|(&a, &v)| (a, v)).collect();
        for (a, (end, s)) in over {
            self.0.remove(&a);
            if a < first {
                self.0.insert(a, (first, s));
            }
            if end > last {
                self.0.insert(last, (end, s));
            }
        }
        self.0.insert(first, (last, stamp));
    }

    /// Whether every page of `[first, last)` was asked about after `above`.
    pub(super) fn above(&self, first: usize, last: usize, above: u64) -> bool {
        let mut at = first;
        while at < last {
            match self.0.range(..=at).next_back() {
                Some((_, &(end, s))) if end > at && s > above => at = end,
                _ => return false,
            }
        }
        true
    }
}

/// So many pieces with floors, and they are all raised into the one of
/// everything (losing a floor would say more than is known).
const FLOORS_MOST: usize = 1 << 16;

/// By piece (of `piece` pages): a number taken after we last wrote title
/// memory there without noting it in the journal; and the floor of
/// everything, for what we wrote without saying where.
pub(super) struct Floors {
    pieces: BTreeMap<usize, u64>,
    all: u64,
}

impl Floors {
    pub(super) const fn new() -> Floors {
        Floors { pieces: BTreeMap::new(), all: 0 }
    }

    /// We wrote pages `[first, last)` (pieces of `piece` pages); `floor` was
    /// taken after the bytes were in.
    pub(super) fn raise(&mut self, first: usize, last: usize, piece: usize, floor: u64) {
        if first >= last {
            return;
        }
        if self.pieces.len() >= FLOORS_MOST {
            let most = self.pieces.values().copied().max().unwrap_or(0);
            self.all = self.all.max(most);
            self.pieces.clear();
        }
        for p in first / piece..last.div_ceil(piece) {
            let at = self.pieces.entry(p).or_insert(0);
            *at = (*at).max(floor);
        }
    }

    /// We wrote somewhere; `floor` was taken after.
    pub(super) fn raise_all(&mut self, floor: u64) {
        self.all = self.all.max(floor);
    }

    /// The floor of pages `[first, last)`.
    pub(super) fn of(&self, first: usize, last: usize, piece: usize) -> u64 {
        if first >= last {
            return self.all;
        }
        self.pieces.range(first / piece..last.div_ceil(piece)).map(|(_, &f)| f).max().unwrap_or(0).max(self.all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_above_a_number_only_where_every_page_was_asked_after_it() {
        let mut s = Stamps::new();
        s.put(10, 20, 5);
        s.put(20, 30, 7);
        assert!(s.above(10, 30, 4));
        assert!(!s.above(10, 30, 5));
        assert!(s.above(20, 30, 6));
        assert!(!s.above(9, 12, 0), "page 9 was never asked");
        assert!(!s.above(25, 31, 0));
        // A later asking of a part takes its number there, lower or not.
        s.put(15, 25, 3);
        assert!(!s.above(10, 30, 4));
        assert!(s.above(10, 15, 4) && s.above(25, 30, 6));
        assert!(s.above(15, 25, 2) && !s.above(15, 25, 3));
        // Inside one: split around it.
        s.put(16, 17, 9);
        assert!(s.above(16, 17, 8) && s.above(15, 16, 2) && s.above(17, 25, 2));
        assert!(!s.above(15, 17, 3));
    }

    /// Against a page-by-page model, at random.
    #[test]
    fn stamps_say_what_a_page_by_page_record_says() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        let mut s = Stamps::new();
        let mut model = [0u64; 200];
        for n in 1..3000u64 {
            let a = below(190);
            let b = a + 1 + below(10);
            let stamp = n / 2 + below(4) as u64;
            s.put(a, b, stamp);
            model[a..b].iter_mut().for_each(|m| *m = stamp);
            let (a, b) = (below(195), 0);
            let b = (a + 1 + below(6) + b).min(200);
            let above = (n / 2).saturating_sub(below(8) as u64);
            assert_eq!(s.above(a, b, above), model[a..b].iter().all(|&m| m > above), "[{a}, {b}) above {above}");
        }
    }

    #[test]
    fn floors_go_up_by_piece_and_for_everything() {
        let mut f = Floors::new();
        assert_eq!(f.of(0, 100, 32), 0);
        f.raise(40, 41, 32, 9);
        assert_eq!(f.of(0, 32, 32), 0);
        assert_eq!(f.of(32, 64, 32), 9);
        assert_eq!(f.of(0, 33, 32), 9);
        f.raise(40, 41, 32, 4);
        assert_eq!(f.of(32, 64, 32), 9, "never down");
        f.raise_all(6);
        assert_eq!(f.of(0, 32, 32), 6);
        assert_eq!(f.of(32, 64, 32), 9);
    }
}
