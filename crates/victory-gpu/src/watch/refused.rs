//! Ranges the kernel refused to answer for ([`super::kernel_written`]) are
//! not asked again for a while (`VICTORY_REFUSED_KEEP`, [`on`]).
//!
//! A write-watch asking that is refused (a range across two reservations,
//! memory that is not write-watched, a view outside the list of placeholder
//! reservations) costs a kernel call, and the same ranges were refused again
//! at every submission though nothing about them changed. Each thread keeps
//! the ranges refused to it ([`Refusals`]): asked again only after
//! [`FRAMES`] frames, or once the title is given memory over one of them
//! ([`given`]): only memory allocated write-watched turns a refusal into an
//! answer. Freed memory, and views mapped or unmapped, stay refused.
//!
//! A refusal kept by mistake costs time, not correctness: the caller takes
//! a refusal as it takes the kernel's (the range is guarded, or copied
//! whole), and the asking after the refusal ends finds every page written
//! since.
//!
//! After trustno1-coder/VIctory-NVIDIA 897b0f92 (101Leafy, 29 Nov;
//! `VICTORY_REFUSED_KEEP`, on there; GPL-3.0): in 20 s of a title's intro
//! 65 askings a frame were refused, the same ranges every frame, 2.6 ms of
//! kernel calls a frame. This tree answers a placeholder's refusal without a
//! call already (`super::in_placeholder`) and cuts a submission's asking at
//! reservation ends (`super::by_reservation`); what is left is counted on
//! the frame line ([`line`]). Written for this tree.

use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::PAGE;

/// Whether refused ranges are left unasked for a while (`VICTORY_REFUSED_KEEP=1`;
/// off by default; with `VICTORY_AB` naming it, on and off while the title
/// runs). Memory given to the title is noted either way ([`given`]), so a
/// refusal kept from a phase with the switch on is still dropped when it
/// should be.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_REFUSED_KEEP")
}

/// A refusal stands at most until the frame count passes a multiple of this:
/// then every range is asked again, in case memory changed with nobody
/// telling.
pub(super) const FRAMES: u64 = 64;

/// The most refusals a thread keeps; past it they are all asked again.
const MOST: usize = 4096;

/// The ranges of memory given to the title near a refused range that are
/// kept for the threads to look at ([`Given`]).
const GIVEN_KEPT: usize = 256;

/// Memory given to the title near a refused range (pages, first and past the
/// last): the last [`GIVEN_KEPT`] of it, and how many were ever put in.
pub(super) struct Given {
    told: u64,
    ranges: VecDeque<(usize, usize)>,
}

impl Given {
    pub(super) const fn new() -> Given {
        Given { told: 0, ranges: VecDeque::new() }
    }

    fn put(&mut self, range: (usize, usize)) {
        self.ranges.push_back(range);
        if self.ranges.len() > GIVEN_KEPT {
            self.ranges.pop_front();
        }
        self.told += 1;
    }

    /// The ranges put since the count was `seen`; `None` if some of them are
    /// not kept any more.
    fn since(&self, seen: u64) -> Option<impl Iterator<Item = &(usize, usize)>> {
        let new = usize::try_from(self.told.checked_sub(seen)?).ok()?;
        (new <= self.ranges.len()).then(|| self.ranges.iter().skip(self.ranges.len() - new))
    }
}

/// One thread's refusals: the stand they were made in (the frame count over
/// [`FRAMES`]), the count of [`Given`] they were looked at against, and the
/// ranges (pages, first and past the last).
pub(super) struct Refusals {
    stand: u64,
    seen: u64,
    ranges: HashSet<(usize, usize)>,
}

impl Refusals {
    pub(super) fn new() -> Refusals {
        Refusals { stand: u64::MAX, seen: 0, ranges: HashSet::new() }
    }

    /// As they stand at `stand`, with `told` the count of [`Given`] now:
    /// all gone at a new stand; those overlapped by what `given` says was
    /// put since the count was its argument (asked only if something was)
    /// gone; all gone if it cannot say ([`Given::since`]).
    fn current(&mut self, stand: u64, told: u64, given: impl FnOnce(u64) -> Option<Vec<(usize, usize)>>) {
        if self.stand != stand {
            self.stand = stand;
            self.seen = told;
            self.ranges.clear();
            return;
        }
        if self.seen == told {
            return;
        }
        match given(self.seen) {
            Some(given) => {
                for (a, b) in given {
                    self.ranges.retain(|&(first, last)| b <= first || last <= a);
                }
            }
            None => self.ranges.clear(),
        }
        self.seen = told;
    }

    fn holds(&self, first: usize, last: usize) -> bool {
        self.ranges.contains(&(first, last))
    }

    fn insert(&mut self, first: usize, last: usize) {
        if self.ranges.len() >= MOST {
            self.ranges.clear();
        }
        self.ranges.insert((first, last));
    }
}

thread_local! {
    static REFUSED: std::cell::RefCell<Refusals> = std::cell::RefCell::new(Refusals::new());
}

/// See [`Given`].
static GIVEN: Mutex<Given> = Mutex::new(Given::new());
/// [`GIVEN`]'s count, read without the lock.
static GIVEN_TOLD: AtomicU64 = AtomicU64::new(0);

/// The MiB of address space a refused range touched, hashed to a bit each:
/// memory given anywhere else is not put in [`GIVEN`].
static NEAR: [AtomicU64; 128] = [const { AtomicU64::new(0) }; 128];

/// The bits of [`NEAR`] (word, bit) for the MiB of `[at, end)`, `f` called
/// on each until it says to stop; every bit past 8,192 MiB.
pub(super) fn near_bits(at: usize, end: usize, mut f: impl FnMut(usize, u64) -> bool) {
    let (from, to) = (at >> 20, end.saturating_sub(1).max(at) >> 20);
    if to - from >= 8192 {
        for word in 0..NEAR.len() {
            if !f(word, u64::MAX) {
                return;
            }
        }
        return;
    }
    for mib in from..=to {
        // (Fibonacci hashing to the 13 bits of [`NEAR`].)
        let hash = (mib as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 51;
        if !f(hash as usize / 64, 1 << (hash % 64)) {
            return;
        }
    }
}

/// This thread's refusals as they stand now, handed to `f`.
fn with<T>(f: impl FnOnce(&mut Refusals) -> T) -> T {
    let stand = crate::frame::current() / FRAMES;
    REFUSED.with_borrow_mut(|r| {
        let told = GIVEN_TOLD.load(Ordering::Acquire);
        r.current(stand, told, |seen| {
            let g = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
            // (What was put after `told` was read is looked at again at the
            // next call: the count moved past `told` then.)
            g.since(seen).map(|new| new.copied().collect())
        });
        f(r)
    })
}

/// Whether the kernel refused pages `[first, last)` to this thread within
/// the stand, and nothing given since lies over them ([`on`]): then it is
/// not asked.
pub(super) fn stands(first: usize, last: usize) -> bool {
    if !on() {
        return false;
    }
    let held = with(|r| r.holds(first, last));
    #[cfg(feature = "diagnostics")]
    COUNTS[usize::from(held)].fetch_add(1, Ordering::Relaxed);
    held
}

/// The kernel refused pages `[first, last)` ([`on`]).
pub(super) fn refused(first: usize, last: usize) {
    if !on() {
        return;
    }
    near_bits(first * PAGE, last * PAGE, |word, bit| {
        NEAR[word].fetch_or(bit, Ordering::Relaxed);
        true
    });
    with(|r| r.insert(first, last));
    #[cfg(feature = "diagnostics")]
    COUNTS[2].fetch_add(1, Ordering::Relaxed);
}

/// The title was given memory at `[at, at + len)`: refusals over it are
/// asked again. Noted whether [`on`] is or not (nothing is near while no
/// refusal was ever kept).
pub(super) fn given(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let end = at.saturating_add(len);
    let mut near = false;
    near_bits(at, end, |word, bit| {
        near = NEAR[word].load(Ordering::Relaxed) & bit != 0;
        !near
    });
    if !near {
        return;
    }
    let mut g = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    g.put((at / PAGE, end.div_ceil(PAGE)));
    GIVEN_TOLD.store(g.told, Ordering::Release);
}

/// Since the last frame line: refusals looked up and not held, held (no
/// kernel call), and kept.
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the frame line (`crate::host`'s `split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [looked, held, kept] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if !on() && looked + held + kept == 0.0 {
        return;
    }
    tracing::info!(
        "write-watch askings refused before per frame (VICTORY_REFUSED_KEEP is {}): {held:.1} left unasked, {looked:.1} \
         asked, {kept:.1} refusals kept",
        if on() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::{Given, Refusals, near_bits};

    #[test]
    fn a_refusal_stands_until_the_stand_moves() {
        let mut r = Refusals::new();
        r.current(5, 0, |_| unreachable!());
        r.insert(10, 20);
        r.current(5, 0, |_| unreachable!());
        assert!(r.holds(10, 20));
        assert!(!r.holds(10, 21), "only the same range");
        r.current(6, 0, |_| unreachable!());
        assert!(!r.holds(10, 20));
    }

    #[test]
    fn memory_given_over_a_refusal_ends_it_and_only_that_one() {
        let mut r = Refusals::new();
        r.current(1, 0, |_| unreachable!());
        r.insert(10, 20);
        r.insert(30, 40);
        r.current(1, 1, |_| Some(vec![(19, 25)]));
        assert!(!r.holds(10, 20));
        assert!(r.holds(30, 40));
        // Touching is not overlapping.
        r.current(1, 2, |_| Some(vec![(40, 50), (20, 30)]));
        assert!(r.holds(30, 40));
        // Too much given since: all asked again.
        r.current(1, 3, |_| None);
        assert!(!r.holds(30, 40));
    }

    #[test]
    fn given_says_what_was_put_since_while_it_is_kept() {
        let mut g = Given::new();
        g.put((1, 2));
        g.put((3, 4));
        assert_eq!(g.since(1).map(|i| i.copied().collect::<Vec<_>>()), Some(vec![(3, 4)]));
        assert_eq!(g.since(2).map(|i| i.count()), Some(0));
        for k in 0..super::GIVEN_KEPT {
            g.put((k, k + 1));
        }
        assert!(g.since(0).is_none(), "the first ones are not kept");
        assert_eq!(g.since(2).map(|i| i.count()), Some(super::GIVEN_KEPT));
        assert!(g.since(g.told + 1).is_none());
    }

    #[test]
    fn near_bits_cover_every_mib_of_a_range() {
        let mut bits = Vec::new();
        near_bits(3 << 20, (5 << 20) + 1, |word, bit| {
            bits.push((word, bit));
            true
        });
        assert_eq!(bits.len(), 3);
        let mut again = Vec::new();
        near_bits((4 << 20) + 5, (4 << 20) + 6, |word, bit| {
            again.push((word, bit));
            true
        });
        assert_eq!(again.len(), 1);
        assert!(bits.contains(&again[0]));
        let mut all = 0;
        near_bits(0, 9000 << 20, |_, bit| {
            assert_eq!(bit, u64::MAX);
            all += 1;
            true
        });
        assert_eq!(all, 128);
    }
}
