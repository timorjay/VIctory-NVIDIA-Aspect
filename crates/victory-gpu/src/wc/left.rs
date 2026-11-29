//! The book of what shaders wrote and left on the card (`crate::wc`,
//! `VICTORY_WC_NO_BACK`): per host copy, the title memory its declared
//! ranges cover, joined, from the submission that ran them until a read
//! brings them back (`VICTORY_WC_BACK_ON_READ`). Plain ranges of title
//! addresses and nothing else, so that it is tested anywhere.

use std::collections::BTreeMap;

/// Ranges of title memory, per host copy (its number, `Shadow::id`): in
/// order and apart within a copy, joined where they touch; two copies may
/// hold the same bytes (a buffer inside a window).
#[derive(Default)]
pub(crate) struct Left {
    copies: BTreeMap<u64, BTreeMap<usize, usize>>,
}

impl Left {
    /// Whether nothing is left anywhere.
    pub(crate) fn is_empty(&self) -> bool {
        self.copies.is_empty()
    }

    /// Whether copy `copy` holds all of `[from, to)`.
    pub(crate) fn holds(&self, copy: u64, from: usize, to: usize) -> bool {
        from >= to || self.copies.get(&copy).and_then(|r| r.range(..=from).next_back()).is_some_and(|(_, &e)| e >= to)
    }

    /// The copies that hold anything.
    pub(crate) fn copies(&self) -> impl Iterator<Item = u64> + '_ {
        self.copies.keys().copied()
    }

    /// Shaders of copy `copy` wrote `[from, to)`, which stays on the card.
    /// Whether that added bytes not held yet (the same ranges are declared
    /// every frame).
    pub(crate) fn add(&mut self, copy: u64, from: usize, to: usize) -> bool {
        if from >= to {
            return false;
        }
        let ranges = self.copies.entry(copy).or_default();
        if let Some((_, &end)) = ranges.range(..=from).next_back()
            && end >= to
        {
            return false;
        }
        // Every range that overlaps or touches it joins it.
        let (mut start, mut end) = (from, to);
        let joined: Vec<(usize, usize)> =
            ranges.range(..=to).rev().take_while(|&(_, &e)| e >= from).map(|(&s, &e)| (s, e)).collect();
        for (s, e) in joined {
            ranges.remove(&s);
            start = start.min(s);
            end = end.max(e);
        }
        ranges.insert(start, end);
        true
    }

    /// `[from, to)` of copy `copy` is back in title memory (or of no
    /// account any more): what is around it stays.
    pub(crate) fn cut(&mut self, copy: u64, from: usize, to: usize) {
        let Some(ranges) = self.copies.get_mut(&copy) else {
            return;
        };
        cut_ranges(ranges, from, to);
        if ranges.is_empty() {
            self.copies.remove(&copy);
        }
    }

    /// `[from, to)` of title memory is let go or given new memory: no copy
    /// holds anything of it there.
    pub(crate) fn cut_everywhere(&mut self, from: usize, to: usize) {
        self.copies.retain(|_, ranges| {
            cut_ranges(ranges, from, to);
            !ranges.is_empty()
        });
    }

    /// Copy `copy` is gone.
    pub(crate) fn forget(&mut self, copy: u64) {
        self.copies.remove(&copy);
    }

    /// The parts of `[from, to)` that copies hold, as (copy, from, to), by
    /// copy and in order.
    pub(crate) fn hits(&self, from: usize, to: usize) -> Vec<(u64, usize, usize)> {
        let mut out = Vec::new();
        if from >= to {
            return out;
        }
        for (&copy, ranges) in &self.copies {
            let first = out.len();
            for (&s, &e) in ranges.range(..to).rev().take_while(|&(_, &e)| e > from) {
                out.push((copy, s.max(from), e.min(to)));
            }
            out[first..].reverse();
        }
        out
    }

    /// Every copy's ranges as one list, in order and joined: what
    /// [`touches`] looks through.
    pub(crate) fn flat(&self) -> Vec<(usize, usize)> {
        let mut all: Vec<(usize, usize)> = self.copies.values().flat_map(|r| r.iter().map(|(&s, &e)| (s, e))).collect();
        all.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::with_capacity(all.len());
        for (s, e) in all {
            match joined.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => joined.push((s, e)),
            }
        }
        joined
    }

    /// The bytes held, all copies together (a byte two hold counts twice).
    #[cfg(any(test, feature = "diagnostics"))]
    pub(crate) fn bytes(&self) -> u64 {
        self.copies.values().flat_map(|r| r.iter()).map(|(&s, &e)| (e - s) as u64).sum()
    }
}

/// Whether `[from, to)` touches one of `flat` ([`Left::flat`]).
pub(crate) fn touches(flat: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = flat.partition_point(|r| r.1 <= from);
    flat.get(at).is_some_and(|r| r.0 < to)
}

/// The bytes of `[from, to)` that `flat` ([`Left::flat`]) holds.
pub(crate) fn bytes_in(flat: &[(usize, usize)], from: usize, to: usize) -> u64 {
    if from >= to {
        return 0;
    }
    let first = flat.partition_point(|r| r.1 <= from);
    flat[first..].iter().take_while(|r| r.0 < to).map(|r| (r.1.min(to) - r.0.max(from)) as u64).sum()
}

/// `[from, to)` taken out of `ranges` (in order, apart).
fn cut_ranges(ranges: &mut BTreeMap<usize, usize>, from: usize, to: usize) {
    if from >= to {
        return;
    }
    let hit: Vec<(usize, usize)> = ranges.range(..to).rev().take_while(|&(_, &e)| e > from).map(|(&s, &e)| (s, e)).collect();
    for (s, e) in hit {
        ranges.remove(&s);
        if s < from {
            ranges.insert(s, from);
        }
        if e > to {
            ranges.insert(to, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(left: &Left, copy: u64) -> Vec<(usize, usize)> {
        left.copies.get(&copy).map_or_else(Vec::new, |r| r.iter().map(|(&s, &e)| (s, e)).collect())
    }

    #[test]
    fn ranges_of_one_copy_join_where_they_touch() {
        let mut left = Left::default();
        assert!(left.add(1, 0x1000, 0x2000));
        assert!(left.add(1, 0x3000, 0x4000));
        // Already held: nothing new.
        assert!(!left.add(1, 0x1000, 0x2000));
        assert!(!left.add(1, 0x1800, 0x1900));
        assert!(!left.add(1, 0x500, 0x500));
        assert_eq!(of(&left, 1), [(0x1000, 0x2000), (0x3000, 0x4000)]);
        // Touching the first, then over the gap: one range.
        assert!(left.add(1, 0x2000, 0x2800));
        assert_eq!(of(&left, 1), [(0x1000, 0x2800), (0x3000, 0x4000)]);
        assert!(left.add(1, 0x800, 0x3000));
        assert_eq!(of(&left, 1), [(0x800, 0x4000)]);
        // Over its end only.
        assert!(left.add(1, 0x3800, 0x5000));
        assert_eq!(of(&left, 1), [(0x800, 0x5000)]);
        assert_eq!(left.bytes(), 0x4800);
    }

    #[test]
    fn copies_are_kept_apart() {
        let mut left = Left::default();
        left.add(1, 0x1000, 0x3000);
        left.add(2, 0x2000, 0x4000);
        assert_eq!(of(&left, 1), [(0x1000, 0x3000)]);
        assert_eq!(of(&left, 2), [(0x2000, 0x4000)]);
        assert_eq!(left.flat(), [(0x1000, 0x4000)]);
        assert_eq!(left.hits(0x2800, 0x3800), [(1, 0x2800, 0x3000), (2, 0x2800, 0x3800)]);
        // Back for one copy only: the other still holds the bytes.
        left.cut(1, 0x1000, 0x3000);
        assert!(of(&left, 1).is_empty());
        assert!(touches(&left.flat(), 0x2000, 0x2001));
        assert!(!touches(&left.flat(), 0x1000, 0x2000));
        left.forget(2);
        assert!(left.is_empty());
    }

    #[test]
    fn a_read_brings_back_what_it_reads_and_no_more() {
        let mut left = Left::default();
        left.add(7, 0x10_0000, 0x20_0000);
        left.cut(7, 0x14_0000, 0x14_1000);
        assert_eq!(of(&left, 7), [(0x10_0000, 0x14_0000), (0x14_1000, 0x20_0000)]);
        // Over a hole and both sides.
        assert_eq!(left.hits(0x13_f000, 0x14_2000), [(7, 0x13_f000, 0x14_0000), (7, 0x14_1000, 0x14_2000)]);
        left.cut(7, 0x13_f000, 0x14_2000);
        assert_eq!(of(&left, 7), [(0x10_0000, 0x13_f000), (0x14_2000, 0x20_0000)]);
        // Written again by a later submission: whole again.
        assert!(left.add(7, 0x10_0000, 0x20_0000));
        assert_eq!(of(&left, 7), [(0x10_0000, 0x20_0000)]);
        // Cuts at the very ends.
        left.cut(7, 0x0, 0x10_1000);
        left.cut(7, 0x1f_f000, 0x30_0000);
        assert_eq!(of(&left, 7), [(0x10_1000, 0x1f_f000)]);
        left.cut(7, 0x10_1000, 0x1f_f000);
        assert!(left.is_empty());
    }

    #[test]
    fn memory_let_go_goes_from_every_copy() {
        let mut left = Left::default();
        left.add(1, 0x1000, 0x9000);
        left.add(2, 0x4000, 0x6000);
        left.add(3, 0xa000, 0xb000);
        left.cut_everywhere(0x3000, 0x7000);
        assert_eq!(of(&left, 1), [(0x1000, 0x3000), (0x7000, 0x9000)]);
        assert!(of(&left, 2).is_empty());
        assert_eq!(of(&left, 3), [(0xa000, 0xb000)]);
        assert_eq!(left.flat(), [(0x1000, 0x3000), (0x7000, 0x9000), (0xa000, 0xb000)]);
    }

    #[test]
    fn touches_looks_at_the_joined_list() {
        let flat = [(0x1000, 0x2000), (0x4000, 0x5000)];
        assert!(!touches(&flat, 0x0, 0x1000));
        assert!(touches(&flat, 0x0, 0x1001));
        assert!(touches(&flat, 0x1fff, 0x4000));
        assert!(!touches(&flat, 0x2000, 0x4000));
        assert!(touches(&flat, 0x4fff, 0x9000));
        assert!(!touches(&flat, 0x5000, 0x9000));
        assert!(!touches(&flat, 0x1800, 0x1800));
        assert!(!touches(&[], 0, usize::MAX));
    }

    /// Against a byte map: random adds and cuts over a few copies.
    #[test]
    fn the_book_matches_bytes_kept_one_by_one() {
        const N: usize = 512;
        let mut seed = 0x1234_5678u64;
        let mut random = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let mut left = Left::default();
        let mut bytes = [[false; N]; 3];
        for _ in 0..4000 {
            let copy = random(3);
            let from = random(N);
            let to = (from + random(64)).min(N);
            match random(4) {
                0 | 1 => {
                    let new = bytes[copy][from..to].iter().any(|b| !b);
                    assert_eq!(left.holds(copy as u64, from, to), !new);
                    assert_eq!(left.add(copy as u64, from, to), new);
                    bytes[copy][from..to].fill(true);
                }
                2 => {
                    left.cut(copy as u64, from, to);
                    bytes[copy][from..to].fill(false);
                }
                _ => {
                    left.cut_everywhere(from, to);
                    for b in &mut bytes {
                        b[from..to].fill(false);
                    }
                }
            }
            for c in 0..3 {
                let held: Vec<(usize, usize)> = of(&left, c as u64);
                // Apart and joined: no two touch.
                assert!(held.windows(2).all(|w| w[0].1 < w[1].0));
                for at in 0..N {
                    assert_eq!(held.iter().any(|&(s, e)| s <= at && at < e), bytes[c][at]);
                }
            }
            let (a, b) = (random(N), random(N));
            let (a, b) = (a.min(b), a.max(b));
            let hits = left.hits(a, b);
            for at in a..b {
                for c in 0..3 {
                    assert_eq!(hits.iter().any(|&(k, s, e)| k == c as u64 && s <= at && at < e), bytes[c][at]);
                }
            }
            let any = (a..b).any(|at| bytes.iter().any(|c| c[at]));
            assert_eq!(touches(&left.flat(), a, b), any);
            let held = (a..b).filter(|&at| bytes.iter().any(|c| c[at])).count() as u64;
            assert_eq!(bytes_in(&left.flat(), a, b), held);
        }
    }
}
