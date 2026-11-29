//! Room kept for the next use: tables and lists that hot paths made anew,
//! grown from nothing, and let go of again, every recording or submission.
//!
//! Two switches, both off by default and both flippable by `VICTORY_AB`:
//! - `VICTORY_DEFERRED_ROOM` ([`deferred_room`]): a host list's reset
//!   ([`super::HostList::reset`]) empties what it did at submission
//!   ([`super::Deferred`]) in place, keeping room for [`DEFERRED_ROOM`]
//!   entries a table, instead of making it anew. `defer_refresh`, on the
//!   title's recording threads, spent about 23% of its samples in
//!   `RawVec::grow_one` (the user's profile of CPU-WORK, round 5): the steps
//!   of every recording grew from nothing.
//! - `VICTORY_SUBMIT_ROOM` ([`submit_room`]): a submission's own lists
//!   ([`super::Host::submit`]), the snapshot of waiting queues
//!   (`crate::queue::release_held`), what [`super::bury`] drains, the ranges
//!   [`super::join_ranges`] joins (it made a new list each call) and a
//!   flush's asking ranges are kept in this thread's spare ([`Spare`]) or in
//!   the list they came from, emptied, instead of made anew.
//!
//! Why: freeing about 4,400 blocks of about 52 KB once made every later
//! allocation 2 to 3 times slower for the rest of a run (-1.1 fps; a
//! standalone program reproduced it, 0.025 to 0.095 ms a round): each
//! allocation that is not made is one fewer walk of a heap in that state.
//! `tools/heap-churn` replays these paths' sizes offline.
//!
//! Neither changes what is recorded, sent or copied: the same entries, in
//! the same order, in lists with more room. Checked with cargo check for
//! x86_64-pc-windows-msvc; not run in the title.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::thread::LocalKey;

use windows::Win32::Graphics::Direct3D12::ID3D12CommandList;

/// The entries a table of a host list's [`super::Deferred`] keeps room for
/// over a reset (`VICTORY_DEFERRED_ROOM=1`; another number: that many).
/// As [`super::RESET_ROOM`] (commit 979b7be, the first RAM pass) for the
/// texture tables: more than most recordings name, so those grow nothing
/// again, while a table grown past it gives the rest back. Pooled host
/// lists record whatever title list is next, so in time each would keep
/// the largest recording's room. A list keeps only the room it grew to: at
/// 1,024 entries the steps hold about 57 KB (some 56 bytes a step) and a
/// hash table of 24-byte keys about 50 KB (two slots an entry), so a list
/// whose every table reached it would keep about half a MB, and the 512
/// idle lists at most some 250 MB. Most tables of most lists stay far
/// below (not measured in the title: the frame line counts the tables kept
/// and those that gave room back).
pub(super) const DEFERRED_ROOM: usize = 1024;

/// The entries a spare of [`Spare`] keeps; one grown past it is let go.
const SPARE_ROOM: usize = 4096;

/// The entries a table of [`super::Deferred`] keeps over a reset, 0: none,
/// made anew as before (`VICTORY_DEFERRED_ROOM`, off; `1`: [`DEFERRED_ROOM`],
/// another number that many). With `VICTORY_AB` naming it, on and off while
/// the title runs (on: the number given, or [`DEFERRED_ROOM`]); a list reset
/// while it is off is made anew, one reset while it is on keeps its room.
pub(super) fn deferred_room() -> usize {
    static ROOM: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let room = *ROOM.get_or_init(|| match std::env::var("VICTORY_DEFERRED_ROOM").ok().and_then(|v| v.trim().parse::<usize>().ok()) {
        Some(1) => DEFERRED_ROOM,
        Some(n) => n,
        None => 0,
    });
    #[cfg(feature = "diagnostics")]
    let room = match crate::ab::pick("VICTORY_DEFERRED_ROOM") {
        Some(true) if room == 0 => DEFERRED_ROOM,
        Some(true) => room,
        Some(false) => 0,
        None => room,
    };
    room
}

/// Whether a submission's own lists and tables keep their room
/// ([`Spare`], in-place joins; `VICTORY_SUBMIT_ROOM=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs).
pub(crate) fn submit_room() -> bool {
    crate::asked!("VICTORY_SUBMIT_ROOM")
}

/// Since the last frame-rate line: resets that kept room, tables they found
/// with room (an allocation the next recording does not make, if it uses
/// the table), tables grown past the room that gave the rest back; then
/// lists [`Spare`] and the in-place paths reused with room enough (an
/// allocation not made each).
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const RESETS: usize = 0;
const KEPT: usize = 1;
const SHRUNK: usize = 2;
const REUSED: usize = 3;

/// Allocations not made by the `VICTORY_SUBMIT_ROOM` paths: `n` more.
pub(crate) fn reused(n: u64) {
    COUNTS[REUSED].fetch_add(n, Relaxed);
}

/// A reset kept its tables' room ([`Emptied`]).
pub(super) fn reset_kept() {
    COUNTS[RESETS].fetch_add(1, Relaxed);
}

/// A table that is emptied and keeps room for `room` entries at most.
pub(super) trait Emptied {
    /// Emptied in place, its room kept up to `room` entries; counted.
    fn emptied(&mut self, room: usize);
}

fn counted(had: usize, room: usize) {
    if had > room {
        COUNTS[SHRUNK].fetch_add(1, Relaxed);
    } else if had > 0 {
        COUNTS[KEPT].fetch_add(1, Relaxed);
    }
}

impl<T> Emptied for Vec<T> {
    fn emptied(&mut self, room: usize) {
        counted(self.capacity(), room);
        self.clear();
        // (A list with less room is left as it is.)
        self.shrink_to(room);
    }
}

impl<K: Eq + std::hash::Hash, S: std::hash::BuildHasher> Emptied for std::collections::HashSet<K, S> {
    fn emptied(&mut self, room: usize) {
        counted(self.capacity(), room);
        self.clear();
        self.shrink_to(room);
    }
}

impl<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher> Emptied for std::collections::HashMap<K, V, S> {
    fn emptied(&mut self, room: usize) {
        counted(self.capacity(), room);
        self.clear();
        self.shrink_to(room);
    }
}

/// A list taken from this thread's spare (with [`submit_room`]; else made
/// anew, as before), given back emptied when it goes. A thread that takes
/// one while it holds another (a nested call) gets a new list.
pub(crate) struct Spare<T: 'static> {
    list: Vec<T>,
    home: Option<&'static LocalKey<Cell<Vec<T>>>>,
}

impl<T: 'static> Spare<T> {
    /// A list with room for `n`.
    pub(crate) fn take(home: &'static LocalKey<Cell<Vec<T>>>, n: usize) -> Spare<T> {
        if !submit_room() {
            return Spare { list: Vec::with_capacity(n), home: None };
        }
        let mut list = home.try_with(Cell::take).unwrap_or_default();
        if n > 0 && list.capacity() >= n {
            reused(1);
        }
        list.reserve(n);
        Spare { list, home: Some(home) }
    }
}

impl<T> std::ops::Deref for Spare<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        &self.list
    }
}

impl<T> std::ops::DerefMut for Spare<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.list
    }
}

impl<T> Drop for Spare<T> {
    fn drop(&mut self) {
        // What it holds goes here, as it would have with the list.
        self.list.clear();
        if let Some(home) = self.home
            && self.list.capacity() <= SPARE_ROOM
        {
            let list = std::mem::take(&mut self.list);
            let _ = home.try_with(|h| h.set(list));
        }
    }
}

thread_local! {
    /// [`super::Host::submit`]'s lists for the card, and where each run's
    /// begin.
    pub(super) static LISTS: Cell<Vec<Option<ID3D12CommandList>>> = const { Cell::new(Vec::new()) };
    pub(super) static FIRSTS: Cell<Vec<usize>> = const { Cell::new(Vec::new()) };
    /// [`super::Host::submit`]'s copy of what flights in the air write.
    pub(super) static AIR: Cell<Vec<(usize, usize)>> = const { Cell::new(Vec::new()) };
    /// A flush's ranges for the write watch's asking ahead.
    pub(super) static ASK: Cell<Vec<(usize, usize)>> = const { Cell::new(Vec::new()) };
    /// `crate::queue::release_held`'s look at the waiting queues.
    pub(crate) static QUEUES: Cell<Vec<usize>> = const { Cell::new(Vec::new()) };
    /// The refreshes a title write in a submission's steps meets
    /// (`Batch::title_written_range`).
    pub(super) static NOW: Cell<Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>> = const { Cell::new(Vec::new()) };
}

/// This thread's spare in `home`, empty (with [`submit_room`]; else a new
/// list), for a caller that gives it back with [`give`].
pub(super) fn taken<T: 'static>(home: &'static LocalKey<Cell<Vec<T>>>) -> Vec<T> {
    if !submit_room() {
        return Vec::new();
    }
    let list = home.try_with(Cell::take).unwrap_or_default();
    reused(u64::from(list.capacity() > 0));
    list
}

/// `list`, emptied, is this thread's spare in `home` if it has more room
/// than the one there (with [`submit_room`]; else it goes).
pub(super) fn give<T: 'static>(home: &'static LocalKey<Cell<Vec<T>>>, mut list: Vec<T>) {
    list.clear();
    if !submit_room() || list.capacity() == 0 || list.capacity() > SPARE_ROOM {
        return;
    }
    let _ = home.try_with(|h| {
        let had = h.take();
        h.set(if had.capacity() >= list.capacity() { had } else { list });
    });
}

/// `ranges` in order (sorted already), joined where they overlap or touch,
/// in place: [`super::join_ranges`] without a new list.
pub(super) fn join_sorted_in_place(ranges: &mut Vec<(usize, usize)>) {
    let mut kept = 0;
    for i in 0..ranges.len() {
        let (from, to) = ranges[i];
        if kept > 0 && from <= ranges[kept - 1].1 {
            ranges[kept - 1].1 = ranges[kept - 1].1.max(to);
        } else {
            ranges[kept] = (from, to);
            kept += 1;
        }
    }
    ranges.truncate(kept);
}

/// The counts on the frame line (diagnostics).
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let c: Vec<f64> = COUNTS.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
    let room = deferred_room();
    tracing::info!(
        "room kept per frame: {:.1} host list resets kept their tables' room ({:.1} tables with room, {:.1} grown past it gave the \
         rest back; VICTORY_DEFERRED_ROOM is {}), {:.1} allocations not made by a submission's paths (VICTORY_SUBMIT_ROOM is {})",
        c[RESETS],
        c[KEPT],
        c[SHRUNK],
        if room == 0 { "off".to_string() } else { format!("{room} entries") },
        c[REUSED],
        if submit_room() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::join_sorted_in_place;

    /// As [`super::super::join_ranges`] did it, with a new list.
    fn joined_anew(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::new();
        for &(from, to) in ranges {
            match out.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => out.push((from, to)),
            }
        }
        out
    }

    #[test]
    fn in_place_joins_as_a_new_list_did() {
        let cases: [&[(usize, usize)]; 6] = [
            &[],
            &[(1, 2)],
            &[(1, 4), (2, 3), (4, 6), (8, 9)],
            &[(0, 10), (1, 2), (3, 4), (10, 12), (13, 14)],
            &[(5, 6), (5, 9), (6, 7), (20, 30), (25, 26), (30, 31)],
            &[(1, 2), (3, 4), (5, 6)],
        ];
        for case in cases {
            let mut ranges = case.to_vec();
            ranges.sort_unstable();
            let want = joined_anew(&ranges);
            join_sorted_in_place(&mut ranges);
            assert_eq!(ranges, want, "{case:?}");
        }
    }
}
