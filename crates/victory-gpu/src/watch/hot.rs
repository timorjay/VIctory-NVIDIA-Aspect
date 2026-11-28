//! Hot pages: the 64 KiB pages of write-watched memory found written at
//! every asking that covered them, and what an asking leaves out of its
//! kernel call for them (`VICTORY_WATCH_HOT`, [`super::watch_hot`]). The
//! bookkeeping alone, no Windows call: [`super::ask_cold`] does the asking.
//!
//! The rule is Box64's "hot page" (src/custommem.c `CheckHotPage`,
//! NEVERCLEAN: a page that faults again and again is no longer protected)
//! and KVM's manual dirty-log protect (`KVM_DIRTY_LOG_INITIALLY_SET`: what
//! is taken for written is not armed), as research report 19 (P1) has it
//! for write watch: a page written at each of the last [`Hot::streak`]
//! askings is noted written at every asking, its kernel bit is never reset
//! (so nothing the title writes to it is lost: the bit stays set until it
//! is asked again), and every [`PROBE_EVERY`] askings it is asked twice, to
//! see whether the title still writes it.

use std::collections::BTreeMap;

/// A hot page left out this many askings in a row is asked again: the first
/// answer holds what the title wrote in all of them, the second says whether
/// it still writes the page at every asking.
pub(super) const PROBE_EVERY: u32 = 16;

/// The 4 KiB parts a run of hot pages inside a range must have been found
/// written for the asking to be split around it, one kernel call more: a
/// call that resets costs 30-70 microseconds whatever its range, each part
/// found written and reset some 1.4 (report 19 §0 and §6: 50 / 1.4 = 36).
/// A run at an end of the range is left out for nothing: no call more.
pub(super) const SPLIT_PARTS: u32 = 36;

/// The parts a page must have been found written at its last answer to be
/// left out: a page left out is noted written whole (the parts the title
/// writes may move, and none written may be missed), and copying a 4 KiB
/// part into write-combined staging costs about 1 microsecond where its
/// reset costs 1.4, so a page of fewer than 7 of its 16 parts written at
/// each asking is cheaper asked.
pub(super) const HOT_PARTS: u32 = 8;

/// 64 KiB pages in the 2 MiB pieces of `VICTORY_ASK_EARLY`.
pub(super) const PIECE: usize = 32;

/// So many pages followed, and the streaks are forgotten (an asking finds
/// them again).
const MOST: usize = 1 << 20;

/// A page found written at the last asking that covered it.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Hot {
    /// The parts its last answer had (a bit each, the first answer of a probe
    /// not counted: that holds what was left out).
    pub(super) parts: u16,
    /// Askings in a row that found it written, or noted it so.
    pub(super) streak: u32,
    /// Askings in a row it was left out of.
    pub(super) cut: u32,
    /// Asked again after [`PROBE_EVERY`] left out: the next answer decides.
    pub(super) probing: bool,
}

impl Hot {
    /// Whether an asking may leave it out, after `after` askings in a row.
    pub(super) fn cuttable(&self, after: u32) -> bool {
        self.streak >= after && !self.probing && self.cut < PROBE_EVERY && self.parts.count_ones() >= HOT_PARTS
    }
}

/// What an asking of a range does: the ranges it asks the kernel about, in
/// order, and the hot pages it leaves out, in order; the parts those were
/// found written at their last answers (the resets left out).
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) ask: Vec<(usize, usize)>,
    pub(super) cut: Vec<usize>,
    pub(super) parts: u32,
}

/// What an answer did to the bookkeeping, for the frame line.
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Seen {
    /// Parts the kernel found written, and of those, of pages that were
    /// found so at `after` askings in a row or more before.
    pub(super) parts: u64,
    pub(super) hot_parts: u64,
    /// Hot pages asked again ([`PROBE_EVERY`]), and those dropped.
    pub(super) probes: u64,
    pub(super) dropped: u64,
    /// Streaks that ended, by length ([`bucket`]).
    pub(super) ended: [u64; BUCKETS],
}

/// The streak lengths counted: 1, 2, 3-4, 5-8, 9-16, 17-64, 65 or more.
pub(super) const BUCKETS: usize = 7;

/// Of a streak's length, its bucket.
pub(super) fn bucket(streak: u32) -> usize {
    match streak {
        0 | 1 => 0,
        2 => 1,
        3..=4 => 2,
        5..=8 => 3,
        9..=16 => 4,
        17..=64 => 5,
        _ => 6,
    }
}

/// The pages followed, by number, and by 2 MiB piece the pages written at
/// one asking and not at the next (`VICTORY_ASK_EARLY_ONCE`).
#[derive(Default)]
pub(super) struct HotPages {
    pub(super) pages: BTreeMap<usize, Hot>,
    pub(super) once: BTreeMap<usize, u32>,
}

impl HotPages {
    pub(super) const fn new() -> HotPages {
        HotPages { pages: BTreeMap::new(), once: BTreeMap::new() }
    }

    /// How pages `[first, last)` are asked about: with `cut`, the hot pages
    /// ([`Hot::cuttable`] after `after`) are left out where that saves more
    /// than it costs ([`SPLIT_PARTS`]); else all of it, in one call.
    pub(super) fn plan(&self, first: usize, last: usize, after: u32, cut: bool) -> Plan {
        let mut plan = Plan::default();
        if first >= last {
            return plan;
        }
        if !cut {
            plan.ask.push((first, last));
            return plan;
        }
        // Runs of hot pages, and their parts.
        let mut runs: Vec<(usize, usize, u32)> = Vec::new();
        for (&page, hot) in self.pages.range(first..last) {
            if !hot.cuttable(after) {
                continue;
            }
            let parts = hot.parts.count_ones();
            match runs.last_mut() {
                Some(run) if run.1 == page => {
                    run.1 += 1;
                    run.2 += parts;
                }
                _ => runs.push((page, page + 1, parts)),
            }
        }
        let mut at = first;
        for (from, to, parts) in runs {
            // At an end of what is left no call more; inside it one more.
            if from == at || to == last || parts >= SPLIT_PARTS {
                if at < from {
                    plan.ask.push((at, from));
                }
                plan.cut.extend(from..to);
                plan.parts += parts;
                at = to;
            }
        }
        if at < last {
            plan.ask.push((at, last));
        }
        plan
    }

    /// An asking asked the kernel about `asked` (page ranges, in order) and
    /// was told `found` (pages in order, each once, with their parts), and
    /// left out `cut` (as noted written). A page asked and not found ends its
    /// streak; one found goes on with it, or begins one.
    pub(super) fn answered(&mut self, asked: &[(usize, usize)], found: &[(usize, u16)], cut: &[usize], after: u32) -> Seen {
        let mut seen = Seen::default();
        if self.pages.len() >= MOST {
            self.pages.clear();
        }
        for page in cut {
            if let Some(hot) = self.pages.get_mut(page) {
                hot.cut += 1;
                hot.streak = hot.streak.saturating_add(1);
            }
        }
        for &(a, b) in asked {
            let here = &found[found.partition_point(|f| f.0 < a)..found.partition_point(|f| f.0 < b)];
            let gone: Vec<usize> =
                self.pages.range(a..b).filter(|(p, _)| here.binary_search_by_key(*p, |f| f.0).is_err()).map(|(&p, _)| p).collect();
            for page in gone {
                let Some(hot) = self.pages.remove(&page) else { continue };
                seen.ended[bucket(hot.streak)] += 1;
                if hot.streak >= after {
                    seen.dropped += 1;
                }
                if hot.streak == 1 {
                    *self.once.entry(page / PIECE).or_default() += 1;
                }
            }
            for &(page, parts) in here {
                let hot = self.pages.entry(page).or_default();
                let n = u64::from(parts.count_ones());
                seen.parts += n;
                if hot.streak >= after {
                    seen.hot_parts += n;
                }
                if hot.probing {
                    // Written since the probe's first answer: still hot.
                    hot.probing = false;
                    hot.parts = parts;
                } else if hot.cut >= PROBE_EVERY {
                    // Left out so long: this answer holds all of that.
                    hot.probing = true;
                    seen.probes += 1;
                } else {
                    hot.parts = parts;
                }
                hot.cut = 0;
                hot.streak = hot.streak.saturating_add(1);
            }
        }
        seen
    }

    /// What title memory shows in pages `[first, last)` changed (mapped,
    /// unmapped, freed): their streaks are another memory's.
    pub(super) fn forget(&mut self, first: usize, last: usize) {
        if first >= last {
            return;
        }
        let gone: Vec<usize> = self.pages.range(first..last).map(|(&p, _)| p).collect();
        for page in gone {
            self.pages.remove(&page);
        }
    }

    /// Whether piece `piece` holds a page found written `after` askings in a
    /// row or more.
    pub(super) fn piece_hot(&self, piece: usize, after: u32) -> bool {
        self.pages.range(piece * PIECE..(piece + 1) * PIECE).any(|(_, hot)| hot.streak >= after)
    }

    /// For `VICTORY_ASK_EARLY_ONCE`: the pieces most of whose pages were
    /// written at one asking and not at the next, `min` of them or more, at
    /// most `most`, the most first, none holding a hot page; with `halve`,
    /// the counts are halved first (the early thread's every 64th round).
    pub(super) fn once_pieces(&mut self, most: usize, min: u32, after: u32, halve: bool) -> Vec<usize> {
        if halve {
            self.once.retain(|_, n| {
                *n /= 2;
                *n > 0
            });
        }
        let mut best: Vec<(u32, usize)> =
            self.once.iter().filter(|&(&piece, &n)| n >= min && !self.piece_hot(piece, after)).map(|(&p, &n)| (n, p)).collect();
        best.sort_unstable_by(|a, b| b.cmp(a));
        best.into_iter().take(most).map(|(_, p)| p).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFTER: u32 = 8;
    const ALL: u16 = u16::MAX;

    /// The pages `pages` asked about in `[first, last)` at one asking each
    /// time, written whole each time: the plan, and the answer as the kernel
    /// would give it (a page left out is not reset, so it is not asked).
    fn ask(h: &mut HotPages, first: usize, last: usize, written: &[usize], cut: bool) -> Plan {
        let plan = h.plan(first, last, AFTER, cut);
        let found: Vec<(usize, u16)> = written
            .iter()
            .copied()
            .filter(|p| plan.ask.iter().any(|&(a, b)| (a..b).contains(p)))
            .map(|p| (p, ALL))
            .collect();
        h.answered(&plan.ask, &found, &plan.cut, AFTER);
        plan
    }

    #[test]
    fn a_page_is_hot_after_so_many_askings_in_a_row() {
        let mut h = HotPages::new();
        for n in 1..AFTER {
            let plan = ask(&mut h, 0, 10, &[0], true);
            assert_eq!(plan.ask, vec![(0, 10)]);
            assert!(plan.cut.is_empty());
            assert_eq!(h.pages[&0].streak, n);
        }
        ask(&mut h, 0, 10, &[0], true);
        // Found at 8 in a row: left out at the next, at the range's start,
        // for no call more.
        let plan = ask(&mut h, 0, 10, &[0], true);
        assert_eq!(plan, Plan { ask: vec![(1, 10)], cut: vec![0], parts: 16 });
    }

    #[test]
    fn an_asking_that_does_not_find_it_ends_its_streak() {
        let mut h = HotPages::new();
        for _ in 0..AFTER - 1 {
            ask(&mut h, 0, 4, &[2], true);
        }
        let seen = h.answered(&[(0, 4)], &[], &[], AFTER);
        assert!(!h.pages.contains_key(&2));
        assert_eq!(seen.ended[bucket(AFTER - 1)], 1);
        assert_eq!(seen.dropped, 0);
        // Asked once again: a streak of one, and it ends at the next.
        ask(&mut h, 0, 4, &[2], true);
        ask(&mut h, 0, 4, &[], true);
        assert_eq!(h.once.get(&0), Some(&1));
        // Not asked about at all: the streak stands.
        for _ in 0..AFTER {
            ask(&mut h, 0, 4, &[3], true);
        }
        ask(&mut h, 10, 20, &[], true);
        assert_eq!(h.pages[&3].streak, AFTER);
    }

    #[test]
    fn a_hot_page_inside_a_range_is_left_out_only_when_that_pays() {
        let mut h = HotPages::new();
        // One hot page in the middle: 16 parts, under SPLIT_PARTS.
        for _ in 0..AFTER {
            ask(&mut h, 0, 10, &[5], true);
        }
        let plan = h.plan(0, 10, AFTER, true);
        assert_eq!(plan.ask, vec![(0, 10)]);
        assert!(plan.cut.is_empty());
        // Three in a row, 48 parts: split.
        let mut h = HotPages::new();
        for _ in 0..AFTER {
            ask(&mut h, 0, 10, &[4, 5, 6], true);
        }
        let plan = h.plan(0, 10, AFTER, true);
        assert_eq!(plan, Plan { ask: vec![(0, 4), (7, 10)], cut: vec![4, 5, 6], parts: 48 });
        // At the end: no call more, whatever the parts.
        let mut h = HotPages::new();
        for _ in 0..AFTER {
            ask(&mut h, 0, 10, &[9], true);
        }
        assert_eq!(h.plan(0, 10, AFTER, true).ask, vec![(0, 9)]);
        // All of it hot: no call at all.
        let mut h = HotPages::new();
        for _ in 0..AFTER {
            ask(&mut h, 0, 3, &[0, 1, 2], true);
        }
        assert_eq!(h.plan(0, 3, AFTER, true), Plan { ask: vec![], cut: vec![0, 1, 2], parts: 48 });
        // Not with the switch off: tracked, never left out.
        assert_eq!(h.plan(0, 3, AFTER, false), Plan { ask: vec![(0, 3)], cut: vec![], parts: 0 });
    }

    #[test]
    fn few_parts_written_keep_a_page_asked() {
        let mut h = HotPages::new();
        for _ in 0..2 * AFTER {
            let plan = h.plan(0, 2, AFTER, true);
            h.answered(&plan.ask, &[(0, 0b111)], &plan.cut, AFTER);
        }
        assert!(h.pages[&0].streak >= AFTER);
        assert!(h.plan(0, 2, AFTER, true).cut.is_empty());
    }

    #[test]
    fn a_hot_page_is_asked_twice_every_so_often_and_dropped_if_left_alone() {
        let mut h = HotPages::new();
        for _ in 0..AFTER {
            ask(&mut h, 0, 4, &[0], true);
        }
        for _ in 0..PROBE_EVERY {
            assert_eq!(ask(&mut h, 0, 4, &[0], true).cut, vec![0]);
        }
        // The probe's first answer: everything left out, still hot.
        let mut probe = h.plan(0, 4, AFTER, true);
        assert!(probe.cut.is_empty());
        let seen = h.answered(&probe.ask, &[(0, ALL)], &probe.cut, AFTER);
        assert_eq!(seen.probes, 1);
        assert!(h.pages[&0].probing);
        // The second: written since, it stays and is left out again.
        probe = h.plan(0, 4, AFTER, true);
        assert!(probe.cut.is_empty());
        h.answered(&probe.ask, &[(0, ALL)], &probe.cut, AFTER);
        assert_eq!(ask(&mut h, 0, 4, &[0], true).cut, vec![0]);
        // Next time round the title has stopped: dropped at the second.
        for _ in 1..PROBE_EVERY {
            ask(&mut h, 0, 4, &[], true);
        }
        let first = h.plan(0, 4, AFTER, true);
        assert!(first.cut.is_empty());
        h.answered(&first.ask, &[(0, ALL)], &[], AFTER);
        let seen = h.answered(&[(0, 4)], &[], &[], AFTER);
        assert_eq!(seen.dropped, 1);
        assert!(h.pages.is_empty());
    }

    /// What matters: every asking says a page written since the one before
    /// is written, left out or not; with the kernel's bits kept as the
    /// kernel keeps them (set by a write, cleared only by an asking that
    /// covers the page).
    #[test]
    fn no_write_is_missed() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        const PAGES: usize = 24;
        let mut h = HotPages::new();
        let mut bits = [0u16; PAGES];
        let (mut left_out, mut probes) = (0, 0);
        for round in 0..20_000u64 {
            // Pages 0-7 written at nearly every asking, 8-15 now and then,
            // the rest seldom; parts at random.
            let mut written = [0u16; PAGES];
            for (page, w) in written.iter_mut().enumerate() {
                let odds = if page < 8 { 97 } else if page < 16 { 30 } else { 3 };
                if below(100) < odds {
                    *w = if below(4) == 0 { below(1 << 16) as u16 | 1 } else { ALL };
                }
                bits[page] |= *w;
            }
            let (first, last) = if round % 3 == 0 { (0, PAGES) } else { let a = below(PAGES as u64) as usize; (a, (a + 1 + below(8) as usize).min(PAGES)) };
            let plan = h.plan(first, last, 4, true);
            let mut found = Vec::new();
            for &(a, b) in &plan.ask {
                for page in a..b {
                    if bits[page] != 0 {
                        found.push((page, bits[page]));
                        bits[page] = 0;
                    }
                }
            }
            for page in first..last {
                let noted = plan.cut.contains(&page) || found.iter().any(|f| f.0 == page);
                if written[page] != 0 {
                    assert!(noted, "round {round}: page {page} written and not noted");
                }
                // Asked and found, the parts written are named; left out, the page is noted whole.
                if let Some(&(_, parts)) = found.iter().find(|f| f.0 == page) {
                    assert_eq!(parts & written[page], written[page]);
                }
            }
            left_out += plan.cut.len();
            probes += h.answered(&plan.ask, &found, &plan.cut, 4).probes;
        }
        // Nearly-always pages were left out a good part of the time, and
        // asked again now and then.
        assert!(left_out > 20_000 && probes > 100, "{left_out} left out, {probes} probes");
    }

    #[test]
    fn early_pieces_are_those_written_once_and_never_hot() {
        let mut h = HotPages::new();
        // Piece 0: pages written once each, piece 1 the same but with a hot page.
        for page in [0, 1, 2, 3, PIECE, PIECE + 1, PIECE + 2, PIECE + 3] {
            ask(&mut h, 0, 2 * PIECE, &[page], false);
            ask(&mut h, 0, 2 * PIECE, &[], false);
        }
        for _ in 0..AFTER {
            ask(&mut h, PIECE, 2 * PIECE, &[PIECE + 9], false);
        }
        assert_eq!(h.once.get(&0), Some(&4));
        assert_eq!(h.once.get(&1), Some(&4));
        assert_eq!(h.once_pieces(24, 4, AFTER, false), vec![0]);
        assert_eq!(h.once_pieces(24, 4, AFTER, true), Vec::<usize>::new());
        h.forget(PIECE, 2 * PIECE);
        assert!(!h.piece_hot(1, AFTER));
        assert_eq!(h.once_pieces(24, 2, AFTER, false), vec![1, 0]);
    }

    #[test]
    fn streaks_are_bucketed() {
        assert_eq!([1, 2, 3, 4, 5, 8, 9, 16, 17, 64, 65, 1000].map(bucket), [0, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6]);
    }
}
