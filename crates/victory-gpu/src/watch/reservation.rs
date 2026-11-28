//! How a submission's one asking ([`super::ask_once`]) is cut into kernel
//! calls with [`super::by_reservation`]: by the reservation each range lies
//! in, not by the distance between ranges alone. Pure logic (page numbers in,
//! groups out), so it is tested without Windows; the reservations' ends come
//! from the caller ([`super::reservation`]).
//!
//! After stellarr-studio/kelvaroq patch 0045 (`VICTORY_WATCH_RESERVATION`,
//! GPL-3.0-or-later).

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range). (As `super::AHEAD_GAP`.)
pub(super) const GAP: usize = (8 << 20) / super::PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
pub(super) const MOST: usize = (1 << 30) / super::PAGE;

/// Whether the piece `(start, end)` joins the group `[first, last)` (pages,
/// `start >= first`): within [`GAP`] as before, or further when both are
/// substantial, the gap no longer than the smaller of the two, and the whole
/// within [`MOST`]. Two tiny copies far apart do not walk the page tables of
/// a gigabyte between them; two big ones a little more apart than [`GAP`] are
/// one call, not two.
pub(super) fn can_join(first: usize, last: usize, (start, end): (usize, usize)) -> bool {
    last.max(end) - first <= MOST && start.saturating_sub(last) <= GAP.max((last - first).min(end.saturating_sub(start)))
}

/// One kernel call's worth of a submission's pieces: pages `[first, last)`,
/// the pieces `pieces` of the sorted list, all inside one reservation (when
/// its end was asked), and whether that reservation is private memory (only
/// private memory can be write-watched: a mapped view's asking can only
/// fail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Group {
    pub(super) first: usize,
    pub(super) last: usize,
    pub(super) pieces: std::ops::Range<usize>,
    pub(super) private: bool,
}

/// Cuts `pieces` (page ranges, sorted by start) into [`Group`]s. `bounds(page)`
/// is the end (a page number) of the reservation that holds `page` and
/// whether it is private, `None` if not known; it is asked only where a
/// piece has a neighbour it could join ([`can_join`]): a piece alone is one
/// call whatever the reservation. A group never reaches past the reservation
/// of its first piece, so its asking is not refused for crossing into the
/// next and split by halves, as runs were. Returns the groups and the number
/// of `bounds` questions.
pub(super) fn groups(pieces: &[(usize, usize)], mut bounds: impl FnMut(usize) -> Option<(usize, bool)>) -> (Vec<Group>, u64) {
    let mut groups = Vec::new();
    let mut asked = 0;
    // (No boundary outlives this pass: the title maps and frees memory
    // between submissions.)
    let mut reservation: Option<(usize, bool)> = None;
    let mut i = 0;
    while i < pieces.len() {
        let (first, end) = pieces[i];
        if reservation.is_none_or(|(limit, _)| first >= limit) {
            let neighbour = pieces.get(i + 1).is_some_and(|&next| can_join(first, end, next));
            reservation = if neighbour {
                asked += 1;
                bounds(first)
            } else {
                None
            };
        }
        let (limit, private) = reservation.unwrap_or((end, true));
        let mut last = end;
        let mut n = i + 1;
        while let Some(&next) = pieces.get(n) {
            if last > limit || next.1 > limit || !can_join(first, last, next) {
                break;
            }
            last = last.max(next.1);
            n += 1;
        }
        groups.push(Group { first, last, pieces: i..n, private });
        i = n;
    }
    (groups, asked)
}

/// The page ranges a group's answer stands for (sorted pieces of one kernel
/// call), added to `kept`: pieces that overlap, touch or lie within [`GAP`]
/// of each other are one range, as the runs of the old asking ahead were
/// (the pages between were asked and noted too); across a longer gap they
/// stay apart, so a refresh of a range in it that the submission did not
/// name still asks for itself.
pub(super) fn keep(kept: &mut Vec<(usize, usize)>, pieces: &[(usize, usize)]) {
    let Some(&(mut from, mut to)) = pieces.first() else {
        return;
    };
    for &(start, end) in &pieces[1..] {
        if start <= to.saturating_add(GAP) {
            to = to.max(end);
        } else {
            kept.push((from, to));
            (from, to) = (start, end);
        }
    }
    kept.push((from, to));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reservations `[start, end)` (pages), private or not, as a lookup.
    fn table(list: &[(usize, usize, bool)]) -> impl FnMut(usize) -> Option<(usize, bool)> + '_ {
        move |page| list.iter().find(|r| r.0 <= page && page < r.1).map(|r| (r.1, r.2))
    }

    #[test]
    fn ranges_close_together_in_one_reservation_are_one_group() {
        let pieces = [(10, 12), (13, 20), (20 + GAP, 21 + GAP)];
        let (g, asked) = groups(&pieces, table(&[(0, 1000, true)]));
        assert_eq!(g, [Group { first: 10, last: 21 + GAP, pieces: 0..3, private: true }]);
        assert_eq!(asked, 1);
    }

    #[test]
    fn a_group_stops_at_its_reservation_end() {
        // Two reservations side by side: two calls, neither refused.
        let pieces = [(10, 12), (14, 16), (101, 103), (104, 106)];
        let (g, asked) = groups(&pieces, table(&[(0, 100, true), (100, 200, true)]));
        assert_eq!(g.iter().map(|g| (g.first, g.last, g.pieces.clone())).collect::<Vec<_>>(), [(10, 16, 0..2), (101, 106, 2..4)]);
        assert_eq!(asked, 2);
    }

    #[test]
    fn substantial_neighbours_join_across_a_longer_gap() {
        let big = 4 * GAP;
        let pieces = [(0, big), (big + 2 * GAP, 2 * big + 2 * GAP)];
        let (g, _) = groups(&pieces, table(&[(0, 10 * big, true)]));
        assert_eq!(g.len(), 1);
        // Two tiny ones as far apart do not.
        let tiny = [(0, 1), (1 + 2 * GAP, 2 + 2 * GAP)];
        let (g, asked) = groups(&tiny, table(&[(0, 10 * big, true)]));
        assert_eq!(g.len(), 2);
        assert_eq!(asked, 0, "no neighbour to join: no question");
    }

    #[test]
    fn no_group_is_larger_than_the_most_one_asking_covers() {
        let pieces = [(0, MOST - 1), (MOST - 1, MOST + 5)];
        let (g, _) = groups(&pieces, table(&[(0, 4 * MOST, true)]));
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn a_view_is_a_group_of_its_own_that_is_not_private() {
        let pieces = [(5, 6), (7, 8), (9, 10)];
        let (g, _) = groups(&pieces, table(&[(0, 50, false)]));
        assert_eq!(g, [Group { first: 5, last: 10, pieces: 0..3, private: false }]);
    }

    #[test]
    fn a_piece_crossing_its_reservation_cannot_hide_one_inside_it() {
        // Kelvaroq's case: (0, 3) crosses the end of a two-page reservation,
        // (1, 2) lies in it; the second is asked by itself.
        let pieces = [(0, 3), (1, 2)];
        let (g, _) = groups(&pieces, table(&[(0, 2, true)]));
        assert_eq!(g.iter().map(|g| (g.first, g.last)).collect::<Vec<_>>(), [(0, 3), (1, 2)]);
    }

    #[test]
    fn an_unknown_reservation_leaves_each_piece_alone() {
        let pieces = [(0, 2), (3, 4), (3, 4)];
        let (g, asked) = groups(&pieces, |_| None);
        assert_eq!(g.iter().map(|g| (g.first, g.last, g.pieces.clone())).collect::<Vec<_>>(), [(0, 2, 0..1), (3, 4, 1..3)]);
        assert_eq!(asked, 2);
    }

    #[test]
    fn every_piece_is_in_exactly_one_group_within_its_span() {
        // A walk over many shapes: each piece once, inside its group, groups in order.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |m: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % m as u64) as usize
        };
        for _ in 0..500 {
            let mut pieces: Vec<(usize, usize)> = (0..next(40))
                .map(|_| {
                    let a = next(4 * GAP);
                    (a, a + 1 + next(3 * GAP))
                })
                .collect();
            pieces.sort_unstable();
            let cut = 1 + next(6 * GAP);
            // Reservations of `cut` pages side by side, every third a view.
            let (g, _) = groups(&pieces, |p| Some(((p / cut + 1) * cut, p / cut % 3 != 0)));
            let mut at = 0;
            for group in &g {
                assert_eq!(group.pieces.start, at);
                assert!(group.pieces.end > at);
                for &(a, b) in &pieces[group.pieces.clone()] {
                    assert!(group.first <= a && b <= group.last);
                }
                assert_eq!(group.first, pieces[group.pieces.start].0);
                if group.pieces.len() > 1 {
                    assert!(group.last <= (group.first / cut + 1) * cut, "a group crossed its reservation");
                    assert!(group.last - group.first <= MOST);
                }
                at = group.pieces.end;
            }
            assert_eq!(at, pieces.len());
        }
    }

    #[test]
    fn kept_ranges_join_only_what_the_old_runs_joined() {
        let mut kept = Vec::new();
        keep(&mut kept, &[(1, 3), (2, 6), (6, 7), (7 + GAP, 8 + GAP), (9 + 3 * GAP, 10 + 3 * GAP)]);
        assert_eq!(kept, [(1, 8 + GAP), (9 + 3 * GAP, 10 + 3 * GAP)]);
        keep(&mut kept, &[]);
        assert_eq!(kept.len(), 2);
    }
}
