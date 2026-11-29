//! Room kept for the next use: tables and lists that hot paths made anew,
//! grown from nothing, and let go of again, every recording or submission.
//!
//! Two switches, both off by default and both flippable by `VICTORY_AB`:
//! - `VICTORY_DEFERRED_ROOM` ([`deferred_keep`]): a host list's reset
//!   ([`super::HostList::reset`]) empties what it did at submission
//!   ([`super::Deferred`]) in place, keeping room for [`DEFERRED_ROOM`]
//!   entries a table, instead of making it anew. `defer_refresh`, on the
//!   title's recording threads, spent about 23% of its samples in
//!   `RawVec::grow_one` (the user's profile of CPU-WORK, round 5): the steps
//!   of every recording grew from nothing.
//!   `VICTORY_DEFERRED_ROOM=adapt` ([`Keep::Adapt`], [`Fit`]): each table
//!   keeps room for what that list's last [`FIT_LAST`] recordings needed of
//!   it, within a budget a list ([`list_budget`]) and one for all lists
//!   ([`all_budget`]); with it a title list is given, at its reset, an idle
//!   host list whose kept room fits its last recording (`crate::list`).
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

/// What a reset of [`super::Deferred`] keeps of its tables' room.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Keep {
    /// Nothing: made anew, as before.
    Anew,
    /// Room for that many entries a table.
    Fixed(usize),
    /// Room for what the list's last recordings needed ([`Fit`]).
    Adapt,
}

/// `VICTORY_DEFERRED_ROOM` as given: unset, `0` or not understood
/// [`Keep::Anew`]; `1` [`DEFERRED_ROOM`]; `adapt`; another number that many.
fn keep_given(value: Option<&str>) -> Keep {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("adapt") => Keep::Adapt,
        Some(v) => match v.parse::<usize>() {
            Ok(0) | Err(_) => Keep::Anew,
            Ok(1) => Keep::Fixed(DEFERRED_ROOM),
            Ok(n) => Keep::Fixed(n),
        },
        None => Keep::Anew,
    }
}

/// What a table of [`super::Deferred`] keeps over a reset
/// (`VICTORY_DEFERRED_ROOM`, off: [`Keep::Anew`]; [`keep_given`]). With
/// `VICTORY_AB` naming it, on and off while the title runs (on: what was
/// given, or [`DEFERRED_ROOM`]); a list reset while it is off is made anew,
/// one reset while it is on keeps its room.
pub(crate) fn deferred_keep() -> Keep {
    static KEEP: std::sync::OnceLock<Keep> = std::sync::OnceLock::new();
    let keep = *KEEP.get_or_init(|| keep_given(std::env::var("VICTORY_DEFERRED_ROOM").ok().as_deref()));
    #[cfg(feature = "diagnostics")]
    let keep = match crate::ab::pick("VICTORY_DEFERRED_ROOM") {
        Some(true) if keep == Keep::Anew => Keep::Fixed(DEFERRED_ROOM),
        Some(true) => keep,
        Some(false) => Keep::Anew,
        None => keep,
    };
    keep
}

/// The recordings of a list whose needs [`Fit`] keeps room for: the largest
/// of the last four, so that a list the title records big every other time,
/// or every fourth, keeps the big one's room.
pub(super) const FIT_LAST: usize = 4;

/// The bytes of kept room one list's tables may hold with [`Keep::Adapt`]
/// (`VICTORY_DEFERRED_ROOM_LIST_KB`, 1,024; read once). A list of about
/// 4,400 steps (the heap's buffer views) keeps about 600 KB.
fn list_budget() -> u64 {
    static KB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *KB.get_or_init(|| std::env::var("VICTORY_DEFERRED_ROOM_LIST_KB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024)) << 10
}

/// The bytes of kept room all lists' tables may hold together with
/// [`Keep::Adapt`] (`VICTORY_DEFERRED_ROOM_MB`, 64; read once). Past it a
/// reset keeps what is left, and its other tables are made anew.
fn all_budget() -> u64 {
    static MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MB.get_or_init(|| std::env::var("VICTORY_DEFERRED_ROOM_MB").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(64)) << 20
}

/// The bytes of room every list's tables keep now with [`Keep::Adapt`]
/// (counted against [`all_budget`]; on the frame line).
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);

/// What one table of a list needed in its last recordings.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Fit {
    /// Entries needed, the newest at `next - 1`.
    needs: [u32; FIT_LAST],
    next: u8,
    /// The room it was left with at the last reset.
    had: u32,
}

impl Fit {
    /// A recording ended with `entries` in a table with room for `room`:
    /// noted. Returns the entries to keep room for: the largest need of the
    /// last [`FIT_LAST`], and an eighth more. A table that grew past the room
    /// it was left with needed more than half of what it grew to (lists and
    /// hash tables double). Some tables are emptied while they record
    /// (`Deferred::title_written`), so `entries` alone would say too little.
    pub(super) fn noted(&mut self, entries: usize, room: usize) -> usize {
        let grown = if room > self.had as usize { room / 2 + 1 } else { 0 };
        let need = entries.max(grown).min(u32::MAX as usize) as u32;
        self.needs[self.next as usize % FIT_LAST] = need;
        self.next = ((self.next as usize + 1) % FIT_LAST) as u8;
        let most = *self.needs.iter().max().unwrap_or(&0) as usize;
        most + most / 8
    }

    /// The table was left with room for `room` entries.
    pub(super) fn left(&mut self, room: usize) {
        self.had = room.min(u32::MAX as usize) as u32;
    }
}

/// Of `want` entries of `bytes` each, those a table keeps: no more than the
/// list's budget has left (`list_left`, lowered by what is kept) and the
/// budget of all lists has (`all_left`). Then which cut it, if one did: 1
/// the list's, 2 that of all lists.
pub(super) fn grant(want: usize, bytes: usize, list_left: &mut u64, all_left: u64) -> (usize, u8) {
    let bytes = bytes.max(1) as u64;
    let by_list = (*list_left / bytes).min(usize::MAX as u64) as usize;
    let by_all = (all_left / bytes).min(usize::MAX as u64) as usize;
    let keep = want.min(by_list).min(by_all);
    *list_left -= keep as u64 * bytes;
    let cut = if keep == want {
        0
    } else if keep == by_list {
        1
    } else {
        2
    };
    (keep, cut)
}

/// Of idle lists that kept room for `rooms` steps each (the next to be
/// taken last), the place of the one to give a title list whose last
/// recording had `wanted` steps: the least room that holds them, the later
/// of equals; none if none holds them (the next is taken, as before). A
/// small recording so takes a small list and leaves the big ones' room to
/// the big recordings.
pub(crate) fn best_fit(rooms: impl Iterator<Item = usize>, wanted: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (at, room) in rooms.enumerate() {
        if room >= wanted && best.is_none_or(|(_, least)| room <= least) {
            best = Some((at, room));
        }
    }
    best.map(|(at, _)| at)
}

/// A list's [`Fit`] for each of its tables, in the order [`Emptier`] meets
/// them, and the bytes of room it holds against [`all_budget`].
#[derive(Default)]
pub(super) struct Fits {
    tables: Vec<Fit>,
    charged: u64,
}

impl Fits {
    fn release(&mut self) {
        KEPT_BYTES.fetch_sub(std::mem::take(&mut self.charged), Relaxed);
    }

    /// The entries the list's first table (its steps) kept room for at the
    /// last reset with [`Keep::Adapt`]; 0 without.
    pub(super) fn steps_room(&self) -> usize {
        if self.charged == 0 {
            return 0;
        }
        self.tables.first().map_or(0, |f| f.had as usize)
    }
}

impl Drop for Fits {
    fn drop(&mut self) {
        self.release();
    }
}

/// Empties a [`super::Deferred`]'s tables, one after the other, keeping the
/// room [`Keep`] says.
pub(super) enum Emptier<'a> {
    Fixed(usize),
    Adapt { fits: &'a mut Fits, at: usize, list_left: u64 },
}

impl<'a> Emptier<'a> {
    /// For a reset with `keep` ([`Keep::Anew`] keeps nothing), of a list
    /// whose needs are `fits`.
    pub(super) fn new(keep: Keep, fits: &'a mut Fits) -> Emptier<'a> {
        // What it held goes back; with [`Keep::Adapt`] its tables are
        // counted again as they are emptied.
        fits.release();
        match keep {
            Keep::Adapt => Emptier::Adapt { fits, at: 0, list_left: list_budget() },
            Keep::Fixed(room) => Emptier::Fixed(room),
            Keep::Anew => Emptier::Fixed(0),
        }
    }

    /// `table` emptied in place, keeping room ([`Emptied::emptied`]).
    pub(super) fn empty(&mut self, table: &mut dyn Emptied) {
        let (fits, at, list_left) = match self {
            Emptier::Fixed(room) => return table.emptied(*room),
            Emptier::Adapt { fits, at, list_left } => (fits, at, list_left),
        };
        if fits.tables.len() <= *at {
            fits.tables.resize(*at + 1, Fit::default());
        }
        let fit = &mut fits.tables[*at];
        *at += 1;
        let want = fit.noted(table.entries(), table.room());
        let bytes = table.entry_bytes();
        let all_left = all_budget().saturating_sub(KEPT_BYTES.load(Relaxed));
        let (keep, cut) = grant(want, bytes, list_left, all_left);
        if cut > 0 {
            COUNTS[if cut == 1 { CUT_LIST } else { CUT_ALL }].fetch_add(1, Relaxed);
        }
        table.emptied(keep);
        let room = table.room();
        fit.left(room);
        let held = room as u64 * bytes as u64;
        fits.charged += held;
        KEPT_BYTES.fetch_add(held, Relaxed);
    }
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
/// Then, with [`Keep::Adapt`]: tables kept smaller than they needed by the
/// list's budget, and by that of all lists; title lists given an idle host
/// list that fits their last recording ([`fitted`]).
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
const RESETS: usize = 0;
const KEPT: usize = 1;
const SHRUNK: usize = 2;
const REUSED: usize = 3;
const CUT_LIST: usize = 4;
const CUT_ALL: usize = 5;
const FITTED: usize = 6;

/// A title list was given an idle host list whose kept room fits its last
/// recording (`crate::list`, [`Keep::Adapt`]).
pub(crate) fn fitted() {
    COUNTS[FITTED].fetch_add(1, Relaxed);
}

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
    /// The entries in it.
    fn entries(&self) -> usize;
    /// The entries it has room for.
    fn room(&self) -> usize;
    /// About the bytes of room an entry takes: in a hash table its slot and
    /// control byte, at seven slots used in eight.
    fn entry_bytes(&self) -> usize;
}

/// [`Emptied::entry_bytes`] of a hash table of entries of `size` bytes.
const fn hashed_bytes(size: usize) -> usize {
    (size + 1) * 8 / 7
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
    fn entries(&self) -> usize {
        self.len()
    }
    fn room(&self) -> usize {
        self.capacity()
    }
    fn entry_bytes(&self) -> usize {
        size_of::<T>()
    }
}

impl<K: Eq + std::hash::Hash, S: std::hash::BuildHasher> Emptied for std::collections::HashSet<K, S> {
    fn emptied(&mut self, room: usize) {
        counted(self.capacity(), room);
        self.clear();
        self.shrink_to(room);
    }
    fn entries(&self) -> usize {
        self.len()
    }
    fn room(&self) -> usize {
        self.capacity()
    }
    fn entry_bytes(&self) -> usize {
        hashed_bytes(size_of::<K>())
    }
}

impl<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher> Emptied for std::collections::HashMap<K, V, S> {
    fn emptied(&mut self, room: usize) {
        counted(self.capacity(), room);
        self.clear();
        self.shrink_to(room);
    }
    fn entries(&self) -> usize {
        self.len()
    }
    fn room(&self) -> usize {
        self.capacity()
    }
    fn entry_bytes(&self) -> usize {
        hashed_bytes(size_of::<(K, V)>())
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
    let keep = deferred_keep();
    let room = match keep {
        Keep::Anew => "off".to_string(),
        Keep::Fixed(n) => format!("{n} entries"),
        Keep::Adapt => "adapt".to_string(),
    };
    tracing::info!(
        "room kept per frame: {:.1} host list resets kept their tables' room ({:.1} tables with room, {:.1} grown past it gave the \
         rest back; VICTORY_DEFERRED_ROOM is {}), {:.1} allocations not made by a submission's paths (VICTORY_SUBMIT_ROOM is {})",
        c[RESETS],
        c[KEPT],
        c[SHRUNK],
        room,
        c[REUSED],
        if submit_room() { "on" } else { "off" },
    );
    if keep == Keep::Adapt || KEPT_BYTES.load(Relaxed) > 0 {
        adapt_line(c[CUT_LIST], c[CUT_ALL], c[FITTED]);
    }
}

/// With [`Keep::Adapt`] (diagnostics): the room kept now, against the budget
/// of all lists (the RAM it holds), and per frame the tables the budgets
/// kept smaller than their need and the title lists given a list that fits.
#[cfg(feature = "diagnostics")]
fn adapt_line(cut_list: f64, cut_all: f64, fitted: f64) {
    tracing::info!(
        "room kept by idle and recording host lists (VICTORY_DEFERRED_ROOM=adapt): {:.1} MB of {} MB (VICTORY_DEFERRED_ROOM_MB), \
         at most {} KB a list (VICTORY_DEFERRED_ROOM_LIST_KB); per frame {cut_list:.1} tables kept smaller by a list's budget, \
         {cut_all:.1} by all lists' budget, {fitted:.1} title lists given an idle list whose room fits their last recording",
        KEPT_BYTES.load(Relaxed) as f64 / (1u64 << 20) as f64,
        all_budget() >> 20,
        list_budget() >> 10,
    );
}

#[cfg(test)]
mod tests {
    use super::join_sorted_in_place;
    use super::{DEFERRED_ROOM, Emptied, Emptier, FIT_LAST, Fit, Fits, Keep, best_fit, grant, keep_given};

    #[test]
    fn the_switch_reads_as_before_and_adapt() {
        assert_eq!(keep_given(None), Keep::Anew);
        assert_eq!(keep_given(Some("0")), Keep::Anew);
        assert_eq!(keep_given(Some("x")), Keep::Anew);
        assert_eq!(keep_given(Some("1")), Keep::Fixed(DEFERRED_ROOM));
        assert_eq!(keep_given(Some(" 4096 ")), Keep::Fixed(4096));
        assert_eq!(keep_given(Some("adapt")), Keep::Adapt);
        assert_eq!(keep_given(Some("Adapt ")), Keep::Adapt);
    }

    #[test]
    fn a_fit_keeps_the_largest_of_the_last_recordings() {
        let mut fit = Fit::default();
        // A big recording, then small ones: its room stays for FIT_LAST.
        assert_eq!(fit.noted(4400, 8192), 4400 + 4400 / 8);
        fit.left(4950);
        for _ in 1..FIT_LAST {
            assert_eq!(fit.noted(40, 4950), 4950);
            fit.left(4950);
        }
        // The big one is the fifth recording back: gone.
        assert_eq!(fit.noted(40, 4950), 45);
        fit.left(45);
        // Grown past the room it was left with: at least half of what it
        // grew to, though it holds fewer now (emptied while it recorded).
        assert_eq!(fit.noted(10, 1024), 513 + 513 / 8);
    }

    #[test]
    fn budgets_cut_what_a_table_keeps() {
        let mut left = 1000;
        // Fits: kept whole.
        assert_eq!(grant(10, 56, &mut left, u64::MAX), (10, 0));
        assert_eq!(left, 440);
        // The list's budget cuts it.
        assert_eq!(grant(10, 56, &mut left, u64::MAX), (7, 1));
        assert_eq!(left, 48);
        // That of all lists cuts it.
        let mut left = 1000;
        assert_eq!(grant(10, 50, &mut left, 120), (2, 2));
        assert_eq!(left, 900);
        // Nothing left.
        assert_eq!(grant(10, 50, &mut 0, 1 << 20), (0, 1));
        // Zero-sized entries.
        assert_eq!(grant(10, 0, &mut 5, 5), (5, 1));
    }

    #[test]
    fn the_least_room_that_holds_the_recording_is_taken() {
        assert_eq!(best_fit([].into_iter(), 10), None);
        assert_eq!(best_fit([5, 8, 9].into_iter(), 10), None);
        assert_eq!(best_fit([5000, 45, 4950, 60].into_iter(), 40), Some(1));
        assert_eq!(best_fit([5000, 45, 4950, 60].into_iter(), 4400), Some(2));
        // Of equals the later: the one taken next, as before.
        assert_eq!(best_fit([60, 60, 10].into_iter(), 50), Some(1));
    }

    #[test]
    fn adapt_keeps_a_big_tables_room_and_counts_it() {
        let mut fits = Fits::default();
        let mut steps: Vec<[u64; 7]> = Vec::new();
        let mut small: Vec<u32> = Vec::new();
        steps.extend((0..4400).map(|i| [i; 7]));
        small.extend(0..10);
        {
            let mut room = Emptier::new(Keep::Adapt, &mut fits);
            room.empty(&mut steps);
            room.empty(&mut small);
        }
        assert!(steps.is_empty() && small.is_empty());
        assert!(steps.capacity() >= 4400, "{}", steps.capacity());
        assert_eq!(fits.steps_room(), steps.capacity());
        assert_eq!(fits.charged, (steps.capacity() * 56 + small.capacity() * 4) as u64);
        // The next recording of 4,400 steps grows nothing.
        let had = steps.capacity();
        steps.extend((0..4400).map(|i| [i; 7]));
        assert_eq!(steps.capacity(), had);
        // Fixed gives back what it held against all lists' budget.
        let _ = Emptier::new(Keep::Fixed(16), &mut fits);
        assert_eq!(fits.charged, 0);
        assert_eq!(fits.steps_room(), 0);
        let mut room = Emptier::new(Keep::Fixed(16), &mut fits);
        room.empty(&mut steps);
        assert_eq!(steps.capacity(), 16);
        assert_eq!(steps.entries(), 0);
    }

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
