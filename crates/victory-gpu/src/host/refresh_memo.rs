//! The ranges a thread noted for refresh in a list lately, without the list's
//! lock (`VICTORY_REFRESH_MEMO`, [`on`]).
//!
//! Every `Shadow::refresh` took the list's deferred mutex and inserted its
//! range (host copy, address, bytes) into the set of ranges refreshed since
//! the list last wrote title memory (`Deferred::refreshed`), where the draws
//! of a list found the same vertex views, root views and memory ranges draw
//! after draw (docs/bind-audit.md, "Not done"). Here a thread keeps the last
//! ranges it noted, each with the list's generation of that set
//! ([`Generation`]): a number that moves, under the list's lock, before the
//! set is emptied (the list wrote title memory, or was reset), and that no
//! other list or emptying ever has. A range found here with the generation
//! the list has now is in the set (this thread put it there in that
//! generation, and nothing took it out since), so the insert would have
//! found it and done nothing: leaving it out is exact.

use std::sync::atomic::{AtomicU64, Ordering};

/// Whether `HostList::defer_refresh` asks this thread's memo before it takes
/// the list's lock (`VICTORY_REFRESH_MEMO=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs: entries carry
/// the generation, so ones kept from before are still exact). Counted on the
/// frame line ([`line`]).
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_REFRESH_MEMO")
}

/// A list's generation of its set of refreshed ranges.
pub(crate) struct Generation(AtomicU64);

/// The next generation of any list (0 is none: empty memo entries).
fn next() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Generation {
    pub(crate) fn new() -> Self {
        Generation(AtomicU64::new(next()))
    }

    /// Under the list's lock, before its set of refreshed ranges is emptied.
    pub(crate) fn moved(&self) {
        self.0.store(next(), Ordering::Release);
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// A range as the set keys it: host copy, address, bytes.
pub(crate) type Key = (usize, usize, usize);

/// Ranges a thread noted lately, by a hash of the range, with the
/// generation they were noted in.
pub(crate) struct Memo([(Key, u64); Memo::SLOTS]);

impl Memo {
    const SLOTS: usize = 64;

    pub(crate) const fn new() -> Self {
        Memo([((0, 0, 0), 0); Memo::SLOTS])
    }

    fn at(key: Key) -> usize {
        let h = (key.0 ^ key.1.rotate_left(21) ^ key.2.rotate_left(42)) as u64;
        (h.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize % Self::SLOTS
    }

    /// Whether `key` was noted in generation `generation`.
    pub(crate) fn holds(&self, key: Key, generation: u64) -> bool {
        generation != 0 && self.0[Self::at(key)] == (key, generation)
    }

    /// `key` is in the list's set in generation `generation` (read under
    /// the list's lock).
    pub(crate) fn note(&mut self, key: Key, generation: u64) {
        self.0[Self::at(key)] = (key, generation);
    }
}

thread_local! {
    pub(crate) static MEMO: std::cell::RefCell<Memo> = const { std::cell::RefCell::new(Memo::new()) };
}

/// Since the last frame line: refreshes left out as the thread's memo held
/// them, refreshes that took the list's lock and found the range in its set,
/// and those that put it there.
pub(crate) static COUNTS: [crate::striped::Striped; 3] = [const { crate::striped::Striped::new() }; 3];

/// For the frame-rate line (`split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [memo, held, new] = std::array::from_fn(|i| COUNTS[i].take() as f64 / frames);
    if memo + held + new == 0.0 {
        return;
    }
    tracing::info!(
        "refreshes of host copies per frame (VICTORY_REFRESH_MEMO {}): {memo:.0} left out as the thread's memo held \
         them (no lock), {held:.0} took the list's lock to find the range there already, {new:.0} noted anew",
        if on() { "on" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::{Generation, Memo};

    #[test]
    fn a_range_is_held_only_in_the_generation_it_was_noted_in() {
        let list = Generation::new();
        let mut memo = Memo::new();
        let key = (0x1000, 0x2000, 64);
        assert!(!memo.holds(key, list.get()));
        memo.note(key, list.get());
        assert!(memo.holds(key, list.get()));
        assert!(!memo.holds((0x1000, 0x2000, 128), list.get()));
        list.moved();
        assert!(!memo.holds(key, list.get()), "the set was emptied since");
    }

    #[test]
    fn another_list_never_shares_a_generation() {
        let (a, b) = (Generation::new(), Generation::new());
        let mut memo = Memo::new();
        memo.note((1, 2, 3), a.get());
        assert!(!memo.holds((1, 2, 3), b.get()));
        // An empty entry is never held.
        assert!(!Memo::new().holds((0, 0, 0), 0));
    }

    #[test]
    fn a_newer_range_in_the_same_slot_puts_the_older_out() {
        let list = Generation::new();
        let mut memo = Memo::new();
        let first = (8, 0, 4);
        let at = Memo::at(first);
        let other = (1..100_000usize).map(|a| (8, a * 4, 4)).find(|&k| Memo::at(k) == at).unwrap();
        memo.note(first, list.get());
        memo.note(other, list.get());
        assert!(memo.holds(other, list.get()));
        assert!(!memo.holds(first, list.get()));
    }
}
