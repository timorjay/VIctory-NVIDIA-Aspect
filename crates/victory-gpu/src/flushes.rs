//! The title's cache-line write-back loops, as the loader's stubs record them
//! (`VICTORY_FLUSH_SITES=1`; plan item M2, docs/PERF-SWEEP-PLAN.md section
//! 8): counted per frame, and with `VICTORY_FLUSH_VERIFY` compared with what
//! the guards find written. Diagnostics builds; without them the records are
//! not read.
//!
//! The question: does the title write back, every frame, what it writes to
//! cached non-coherent memory (`0x2004`) before the card reads it? On the
//! console it must, or the card reads stale lines. If it does, a later step
//! may learn those writes from the write-backs and leave that memory
//! unguarded (328 write faults and 6.2 ms in the handler a frame on 1 Dec,
//! `crate::classes`); not here: the guards stay as they are.
//!
//! The frame line: write-back calls and bytes per frame, by the class of
//! memory a range begins in ([`crate::classes::of`]) and by place (the image
//! offsets the loader changed), and records lost (the ring went round
//! between two reads). With `VICTORY_FLUSH_VERIFY` (A/B-flippable with
//! `VICTORY_AB`), each asking of the guards ([`crate::watch`]'s `guard`) reads
//! the ring first, then counts, of the 64 KiB blocks it found written in
//! cached non-coherent memory, those written back since the last asking of
//! them (hits) and those not (misses); and of the blocks it asked about and
//! did not find written, those written back all the same. A write-back
//! counts for every view of its pages: the title writes a page through one
//! view while the card reads it at another. Blocks written back that no
//! asking looked at within one to two frame lines are counted apart.
//!
//! How to read it: misses near zero against hits mean the title writes back
//! what it writes there; many misses mean writes the guards see and no
//! write-back covers (the title's other write-backs, `clflush`/`clflushopt`
//! or single `clwb`s the loader does not record, or writes of ours the
//! guards count as written: bytes put beside a guard, other views of a
//! block a fault opened). The comparison takes a lock and reads the ring at
//! every asking: frame times with it on are not comparable.

#[cfg(any(test, feature = "diagnostics"))]
use std::collections::BTreeMap;

/// Hands over the write-back loops recorded since it was last called (the
/// base register at entry and as the loop left it, and the place's number),
/// and says how many records were lost.
pub type Drain = fn(&mut dyn FnMut(u64, u64, u16)) -> u64;

/// Where the records come from, and the places' image offsets by number.
static SOURCE: std::sync::OnceLock<(Drain, Vec<usize>)> = std::sync::OnceLock::new();

/// The loader changed the title's write-back loops at `sites` (image
/// offsets, by their number in the records) to record them; `drain` reads
/// the records. (`victory_loader::flush_sites`.)
pub fn use_records(drain: Drain, sites: Vec<usize>) {
    let _ = SOURCE.set((drain, sites));
}

/// The cache lines a loop wrote back, `[from, to)`: one a pass from the line
/// of `start` while the base register went on to `end` (at least one line: the
/// loop writes back before it compares).
#[cfg(any(test, feature = "diagnostics"))]
fn lines(start: u64, end: u64) -> (u64, u64) {
    let from = start & !63;
    let to = if end >= start.saturating_add(64) { ((end - 64) & !63) + 64 } else { from.saturating_add(64) };
    (from, to)
}

/// The blocks written back and not yet looked at by an asking of the guards,
/// each with the frame line it was last written back in.
#[cfg(any(test, feature = "diagnostics"))]
struct Covered {
    blocks: BTreeMap<usize, u64>,
    line: u64,
}

#[cfg(any(test, feature = "diagnostics"))]
impl Covered {
    /// Blocks kept, at most, and in one range.
    const MOST: usize = 1 << 20;

    const fn new() -> Covered {
        Covered { blocks: BTreeMap::new(), line: 0 }
    }

    /// Blocks `[first, last)` were written back; false if the range was too
    /// long to keep (left out).
    fn add(&mut self, first: usize, last: usize) -> bool {
        if last.saturating_sub(first) > Self::MOST {
            return false;
        }
        if self.blocks.len() > Self::MOST {
            self.blocks.clear();
        }
        for block in first..last {
            self.blocks.insert(block, self.line);
        }
        true
    }

    /// An asking of blocks `[first, last)` found `written` written: of those
    /// `counted` (cached non-coherent), written back since (hits) and not
    /// (misses); of the blocks of the range written back and not found
    /// written, those `counted` and the others. The range's blocks are
    /// forgotten: what is written back after this counts for the next.
    fn asked(&mut self, first: usize, last: usize, written: &[usize], counted: impl Fn(usize) -> bool) -> [u64; 4] {
        let sorted;
        let written = if written.is_sorted() {
            written
        } else {
            sorted = {
                let mut all = written.to_vec();
                all.sort_unstable();
                all
            };
            &sorted[..]
        };
        let mut out = [0; 4];
        for &block in written {
            if counted(block) {
                out[usize::from(self.blocks.remove(&block).is_none())] += 1;
            }
        }
        let left: Vec<usize> = self.blocks.range(first..last.max(first)).map(|(&block, _)| block).collect();
        for block in left {
            self.blocks.remove(&block);
            if written.binary_search(&block).is_err() {
                out[if counted(block) { 2 } else { 3 }] += 1;
            }
        }
        out
    }

    /// A frame line: the blocks written back before the last one and looked
    /// at by no asking since are let go of; how many.
    fn line(&mut self) -> u64 {
        let (before, now) = (self.blocks.len(), self.line);
        self.blocks.retain(|_, at| *at >= now);
        self.line += 1;
        (before - self.blocks.len()) as u64
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) use counted::{asked, line};

#[cfg(feature = "diagnostics")]
mod counted {
    use super::{Covered, SOURCE, lines};
    use crate::classes::{CLASSES, Class};
    use crate::watch::PAGE as BLOCK;
    use std::sync::Mutex;

    /// Places counted apart (the loader changes at most as many).
    const SITES: usize = 64;

    struct State {
        /// Calls and bytes written back since the last line, by class and
        /// by place.
        by_class: [[u64; 2]; CLASSES],
        by_site: [[u64; 2]; SITES],
        /// Records lost; ranges too long to keep for the comparison.
        lost: u64,
        dropped: u64,
        covered: Covered,
        /// Hits, misses, written back and not found written (cached
        /// non-coherent, other), and the askings compared.
        compared: [u64; 4],
        askings: u64,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        by_class: [[0; 2]; CLASSES],
        by_site: [[0; 2]; SITES],
        lost: 0,
        dropped: 0,
        covered: Covered::new(),
        compared: [0; 4],
        askings: 0,
    });

    fn state() -> std::sync::MutexGuard<'static, State> {
        STATE.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The records since the last read, counted and kept for the comparison.
    fn take(s: &mut State) {
        let Some((drain, _)) = SOURCE.get() else {
            return;
        };
        let mut records: Vec<(u64, u64, u16)> = Vec::new();
        s.lost += drain(&mut |start, end, site| records.push((start, end, site)));
        for (start, end, site) in records {
            let (from, to) = lines(start, end);
            let bytes = to - from;
            let class = crate::classes::of(from as usize);
            let c = &mut s.by_class[class as usize];
            c[0] += 1;
            c[1] += bytes;
            if let Some(c) = s.by_site.get_mut(usize::from(site)) {
                c[0] += 1;
                c[1] += bytes;
            }
            let (first, last) = (from as usize / BLOCK, (to as usize).div_ceil(BLOCK));
            if !s.covered.add(first, last) {
                s.dropped += 1;
                continue;
            }
            // The same pages at their other views.
            for (_, others) in crate::inplace::shown_elsewhere(first * BLOCK, last * BLOCK) {
                for other in others {
                    s.covered.add(other / BLOCK, other / BLOCK + 1);
                }
            }
        }
    }

    /// An asking of the guards looked at blocks `[first, last)` and found
    /// `written` (block numbers) written since they were last guarded.
    pub(crate) fn asked(first: usize, last: usize, written: &[usize]) {
        if SOURCE.get().is_none() || !crate::asked!("VICTORY_FLUSH_VERIFY") {
            return;
        }
        let mut s = state();
        take(&mut s);
        let found = s.covered.asked(first, last, written, |block| crate::classes::of(block * BLOCK) == Class::Noncoherent);
        for (n, add) in s.compared.iter_mut().zip(found) {
            *n += add;
        }
        s.askings += 1;
    }

    /// The frame line (see the module's comment).
    pub(crate) fn line(frames: f64) {
        let Some((_, sites)) = SOURCE.get() else {
            return;
        };
        let mut s = state();
        take(&mut s);
        let stale = s.covered.line();
        let per = |n: u64| n as f64 / frames.max(1.0);
        let kb = |n: u64| per(n) / 1024.0;
        let (calls, bytes) = s.by_class.iter().fold((0, 0), |(c, b), n| (c + n[0], b + n[1]));
        let classes = (0..CLASSES)
            .filter(|&i| s.by_class[i][0] != 0)
            .map(|i| format!("{} {:.1} calls, {:.0} KB", crate::classes::name(i), per(s.by_class[i][0]), kb(s.by_class[i][1])))
            .collect::<Vec<_>>()
            .join("; ");
        let places = (0..SITES)
            .filter(|&i| s.by_site[i][0] != 0)
            .map(|i| {
                let at = sites.get(i).map_or_else(|| format!("#{i}"), |at| format!("{at:#x}"));
                format!("{at} {:.1} calls, {:.0} KB", per(s.by_site[i][0]), kb(s.by_site[i][1]))
            })
            .collect::<Vec<_>>()
            .join("; ");
        let compared = if s.askings == 0 {
            String::from("not compared with the guards (VICTORY_FLUSH_VERIFY off)")
        } else {
            let [hits, misses, back, other] = s.compared;
            format!(
                "against the guards (VICTORY_FLUSH_VERIFY, {:.0} askings): of the blocks of cached non-coherent memory \
                 they found written, {:.1} were written back since their last asking and {:.1} were not; written back \
                 and not found written by the asking of their range, {:.1} blocks of cached non-coherent memory and \
                 {:.1} of other memory; written back and looked at by no asking for a line or more, {:.1} blocks",
                per(s.askings),
                per(hits),
                per(misses),
                per(back),
                per(other),
                per(stale),
            )
        };
        tracing::info!(
            "the title's cache-line write-back loops per frame (VICTORY_FLUSH_SITES, plan item M2): {:.1} calls, \
             {:.0} KB written back; by the memory class a range begins in: {}; by place: {}; {:.1} records lost, \
             {:.1} ranges too long to compare; {compared}",
            per(calls),
            kb(bytes),
            if classes.is_empty() { "none" } else { classes.as_str() },
            if places.is_empty() { "none" } else { places.as_str() },
            per(s.lost),
            per(s.dropped),
        );
        s.by_class = [[0; 2]; CLASSES];
        s.by_site = [[0; 2]; SITES];
        s.lost = 0;
        s.dropped = 0;
        s.compared = [0; 4];
        s.askings = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lines_a_loop_wrote_back() {
        // Three passes from a line's start; two from inside one; one when the
        // base did not move on (or wrapped).
        assert_eq!(lines(0x1000, 0x10c0), (0x1000, 0x10c0));
        assert_eq!(lines(0x1010, 0x1090), (0x1000, 0x1080));
        assert_eq!(lines(0x1000, 0x1040), (0x1000, 0x1040));
        assert_eq!(lines(0x1000, 0x1000), (0x1000, 0x1040));
        assert_eq!(lines(u64::MAX - 10, 5), (u64::MAX & !63, u64::MAX));
    }

    #[test]
    fn written_back_against_found_written() {
        let mut c = Covered::new();
        assert!(c.add(10, 13));
        // An asking of 8..12 that found 9 and 10 written: 10 written back
        // (a hit), 9 not (a miss); 11 written back and not found written; 12
        // lies outside and stays.
        assert_eq!(c.asked(8, 12, &[10, 9], |_| true), [1, 1, 1, 0]);
        // What that asking looked at is forgotten.
        assert_eq!(c.asked(8, 12, &[10], |_| true), [0, 1, 0, 0]);
        // Blocks of another class: neither hit nor miss; written back and not
        // found written, counted apart.
        assert!(c.add(20, 22));
        assert_eq!(c.asked(20, 22, &[20], |b| b < 20), [0, 0, 0, 1]);
        assert_eq!(c.asked(20, 22, &[], |_| true), [0; 4]);
        // An empty range asks nothing.
        assert_eq!(c.asked(12, 12, &[], |_| true), [0; 4]);
        // Block 12, looked at by no asking: let go of at the second line.
        assert_eq!(c.line(), 0);
        assert_eq!(c.line(), 1);
        assert_eq!(c.asked(12, 13, &[12], |_| true), [0, 1, 0, 0]);
        // Too long a range is left out.
        assert!(!c.add(0, Covered::MOST + 1));
        assert!(c.blocks.is_empty());
    }
}
