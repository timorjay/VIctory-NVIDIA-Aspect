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

/// Whether every page of `[first, last)` was asked about after `mark` and
/// after the floors there (pieces of `piece` pages): only then may a
/// submission queued at `mark` take the journal's word for it. 0: no mark.
pub(super) fn serves(stamps: &Stamps, floors: &Floors, first: usize, last: usize, mark: u64, piece: usize) -> bool {
    if mark == 0 || first >= last {
        return false;
    }
    stamps.above(first, last, mark.max(floors.of(first, last, piece)))
}

/// How many rounds of [`Wanted::round`] a piece is asked about after a
/// submission last had to ask it itself (lap's 400: some 0.8 s at a round
/// every 2 ms).
pub(super) const WANTED_ROUNDS: u32 = 400;

/// Pieces (of a piece's pages) submissions with a mark had to ask the kernel
/// about themselves lately, and the rounds left to ask about them ahead of
/// the next such submission (VIctory-lap 3dc581c's `WANTED`, `want`,
/// `ask_wanted`).
#[derive(Default)]
pub(super) struct Wanted(BTreeMap<usize, u32>);

impl Wanted {
    pub(super) const fn new() -> Wanted {
        Wanted(BTreeMap::new())
    }

    /// A submission asked pages `[first, last)` itself.
    pub(super) fn want(&mut self, first: usize, last: usize, piece: usize) {
        if first >= last {
            return;
        }
        // (So many, and they are all forgotten: wanting is only a hint.)
        if self.0.len() >= FLOORS_MOST {
            self.0.clear();
        }
        for p in first / piece..last.div_ceil(piece) {
            self.0.insert(p, WANTED_ROUNDS);
        }
    }

    /// A piece the kernel does not watch: not asked about again.
    pub(super) fn forget(&mut self, piece: usize) {
        self.0.remove(&piece);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// One round: every piece has a round less, and those left, in runs of
    /// pieces `[first, last)` that lie at most `gap` pieces apart and span at
    /// most `most` pieces, as a submission's own asking joins them.
    pub(super) fn round(&mut self, gap: usize, most: usize) -> Vec<(usize, usize)> {
        self.0.retain(|_, left| {
            *left -= 1;
            *left > 0
        });
        runs(self.0.keys().copied(), gap, most)
    }
}

/// Pieces in order as runs `[first, last)`: the next joins while it begins
/// at most `gap` after the run's end and the run stays `most` long at most.
pub(super) fn runs(pieces: impl IntoIterator<Item = usize>, gap: usize, most: usize) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for p in pieces {
        match out.last_mut() {
            Some((first, last)) if p <= *last + gap && p + 1 - *first <= most => *last = (*last).max(p + 1),
            _ => out.push((p, p + 1)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A floor raised after an asking keeps that asking from serving a mark
    /// below it there, and only there; one raised everywhere keeps it from
    /// serving any; an asking after the floor serves again.
    #[test]
    fn our_own_writes_keep_older_askings_from_serving() {
        const P: usize = 32;
        let mut s = Stamps::new();
        let mut f = Floors::new();
        // Queued at 5; pages 0..96 asked at 8 (three pieces).
        s.put(0, 96, 8);
        assert!(serves(&s, &f, 0, 96, 5, P));
        assert!(!serves(&s, &f, 0, 96, 0, P), "no mark: asked");
        assert!(!serves(&s, &f, 0, 97, 5, P), "page 96 was never asked");
        // A landing writes page 40 after that asking: the floor there is 9.
        f.raise(40, 41, P, 9);
        assert!(!serves(&s, &f, 32, 64, 5, P), "the asking at 8 is older than the write");
        assert!(serves(&s, &f, 0, 32, 5, P) && serves(&s, &f, 64, 96, 5, P), "other pieces are not held");
        assert!(!serves(&s, &f, 0, 96, 5, P), "a range over the written piece is not served");
        // Asked again after the write: it serves there. (A range's floor is
        // its highest piece's: over all three pieces the askings at 8 are
        // older than it.)
        s.put(32, 64, 10);
        assert!(serves(&s, &f, 32, 64, 5, P));
        assert!(!serves(&s, &f, 0, 96, 5, P));
        // A step of ours that did not say where: every piece.
        f.raise_all(11);
        assert!(!serves(&s, &f, 0, 32, 5, P) && !serves(&s, &f, 64, 96, 5, P));
        s.put(0, 96, 12);
        assert!(serves(&s, &f, 0, 96, 5, P));
        // A mark above the asking: not served, whatever the floors.
        assert!(!serves(&s, &f, 0, 96, 12, P));
    }

    /// Too many pieces with floors: they go into the floor of everything,
    /// so nothing is served that was not asked after the highest of them.
    #[test]
    fn floors_too_many_are_kept_as_one() {
        let mut f = Floors::new();
        for p in 0..FLOORS_MOST {
            f.raise(p, p + 1, 1, p as u64 + 1);
        }
        assert_eq!(f.of(0, 1, 1), 1);
        // One more: folded.
        f.raise(FLOORS_MOST, FLOORS_MOST + 1, 1, 3);
        assert_eq!(f.of(0, 1, 1), FLOORS_MOST as u64, "the highest of those forgotten, everywhere");
        assert_eq!(f.of(FLOORS_MOST, FLOORS_MOST + 1, 1), FLOORS_MOST as u64);
        // A write across two pieces raises both.
        let mut f = Floors::new();
        f.raise(30, 34, 32, 7);
        assert_eq!((f.of(0, 32, 32), f.of(32, 64, 32), f.of(64, 96, 32)), (7, 7, 0));
        // An empty range says the floor of everything.
        assert_eq!(f.of(5, 5, 32), 0);
    }

    /// What submissions asked themselves is asked so many rounds, joined as
    /// a submission's asking joins it; a piece the kernel does not watch is
    /// dropped.
    #[test]
    fn wanted_pieces_are_asked_for_a_while_in_runs() {
        let mut w = Wanted::new();
        assert!(w.is_empty());
        // Pages 0..64 (pieces 0, 1), 200..201 (piece 6), 1000 (piece 31).
        w.want(0, 64, 32);
        w.want(200, 201, 32);
        w.want(1000, 1001, 32);
        assert_eq!(w.round(3, 16), [(0, 2), (6, 7), (31, 32)]);
        assert_eq!(w.round(3, 16).len(), 3);
        // A larger gap joins the first two; a short most splits a long run.
        let mut j = Wanted::new();
        j.want(0, 64, 32);
        j.want(200, 201, 32);
        assert_eq!(j.round(4, 100), [(0, 7)]);
        assert_eq!(runs([0, 1, 6], 5, 100), [(0, 7)]);
        assert_eq!(runs([0, 1, 2, 3], 0, 2), [(0, 2), (2, 4)]);
        w.forget(31);
        assert_eq!(w.round(3, 16), [(0, 2), (6, 7)]);
        // Rounds run out; wanting again starts them over.
        for _ in 4..WANTED_ROUNDS {
            assert!(!w.round(3, 16).is_empty());
        }
        assert!(w.round(3, 16).is_empty() && w.is_empty());
        w.want(0, 1, 32);
        assert_eq!(w.round(3, 16), [(0, 1)]);
    }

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
