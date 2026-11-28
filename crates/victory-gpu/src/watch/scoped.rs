//! Reads of texture memory and changes of mapping by range
//! (`VICTORY_TEXTURE_SCOPED_REMAP`, [`super::scoped_remap`]): a texture
//! refresh waits only for a change of mapping that overlaps its memory, and
//! a change waits only for the refreshes it overlaps. A change announces its
//! range before it waits for the reads under way, so that no new read of that
//! range begins meanwhile.
//!
//! Ported from stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0037
//! (`watch/scoped.rs`), without its narrowing of a reader.

use std::ops::Range;
use std::sync::{Condvar, Mutex};

/// A range that overlaps every other: a change whose range is not known.
pub(super) const ALL: Range<usize> = 0..usize::MAX;

pub(super) struct Gate {
    /// The ranges read, and those being changed (or waiting to be).
    state: Mutex<(Vec<Range<usize>>, Vec<Range<usize>>)>,
    changed: Condvar,
}

fn overlaps(held: &[Range<usize>], range: &Range<usize>) -> bool {
    held.iter().any(|other| range.start < other.end && other.start < range.end)
}

/// A read or a change of a range, held until dropped.
pub(crate) struct Permit<'a> {
    gate: &'a Gate,
    range: Range<usize>,
    change: bool,
}

impl Gate {
    pub(super) const fn new() -> Self {
        Self { state: Mutex::new((Vec::new(), Vec::new())), changed: Condvar::new() }
    }

    /// Leave to read `range`: at once, or with `wait` once no change of it is
    /// under way or announced (`None` without `wait` if one is). Also
    /// whether a change of another range was under way: what the one lock
    /// for all would have waited for.
    pub(super) fn read(&self, range: Range<usize>, wait: bool) -> Option<(Permit<'_>, bool)> {
        // The lock of the books is never held across a mapping, a copy or a
        // caller's work.
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if overlaps(&state.1, &range) {
            if !wait {
                return None;
            }
            state = self.changed.wait_while(state, |s| overlaps(&s.1, &range)).unwrap_or_else(|e| e.into_inner());
        }
        let beside = !state.1.is_empty();
        state.0.push(range.clone());
        Some((Permit { gate: self, range, change: false }, beside))
    }

    /// The change is announced: no read of `range` begins from now on.
    fn announce(&self, range: Range<usize>) -> Permit<'_> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).1.push(range.clone());
        Permit { gate: self, range, change: true }
    }

    /// Leave to change `range`: announced, then the reads of it under way
    /// are waited for.
    pub(super) fn change(&self, range: Range<usize>) -> Permit<'_> {
        let permit = self.announce(range);
        permit.wait_for_reads();
        permit
    }
}

impl Permit<'_> {
    fn wait_for_reads(&self) {
        let state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.gate.changed.wait_while(state, |s| overlaps(&s.0, &self.range)).unwrap_or_else(|e| e.into_inner()));
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        let held = if self.change { &mut state.1 } else { &mut state.0 };
        if let Some(at) = held.iter().position(|r| *r == self.range) {
            held.swap_remove(at);
        }
        drop(state);
        self.gate.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A change of a whole view keeps out reads that overlap it and of
    /// everything, waits for the read under way, and lets a read beside it
    /// go on; a change of unknown range keeps out every read.
    #[test]
    fn changes_keep_out_overlapping_reads_only() {
        let gate = Gate::new();
        let (before, beside) = gate.read(0x10000..0x20000, true).unwrap();
        assert!(!beside);
        // The change of a page in the middle of a view of three takes the
        // whole view away for its moment.
        let change = gate.announce(0x10000..0x40000);
        std::thread::scope(|threads| {
            let changing = threads.spawn(move || {
                change.wait_for_reads();
                change
            });
            assert!(gate.read(0x30000..0x40000, false).is_none());
            assert!(gate.read(ALL, false).is_none());
            let (next, beside) = gate.read(0x40000..0x50000, false).expect("a read beside the change goes on");
            assert!(beside);
            assert!(!changing.is_finished());
            drop(before);
            let change = changing.join().unwrap();
            assert!(gate.read(0x20000..0x30000, false).is_none());
            let unknown = gate.announce(ALL);
            assert!(gate.read(0x40000..0x50000, false).is_none());
            drop(change);
            assert!(gate.read(0x10000..0x20000, false).is_none());
            drop(next);
            unknown.wait_for_reads();
            drop(unknown);
            assert!(gate.read(ALL, true).is_some_and(|(_, beside)| !beside));
        });
    }

    /// A read that waits begins once the change it overlaps is over; two
    /// reads of the same range go on side by side.
    #[test]
    fn a_waiting_read_begins_after_the_change() {
        let gate = Gate::new();
        let change = gate.change(0x1000..0x2000);
        let (a, _) = gate.read(0x3000..0x4000, true).unwrap();
        let (b, _) = gate.read(0x3000..0x4000, true).unwrap();
        std::thread::scope(|threads| {
            let reader = threads.spawn(|| gate.read(0x1800..0x1900, true).map(|_| ()));
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!reader.is_finished());
            drop(change);
            assert!(reader.join().unwrap().is_some());
        });
        drop((a, b));
        let state = gate.state.lock().unwrap();
        assert!(state.0.is_empty() && state.1.is_empty());
    }
}
