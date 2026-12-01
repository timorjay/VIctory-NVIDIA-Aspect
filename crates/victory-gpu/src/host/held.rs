//! The host lists of flights ([`super::late`]) once they have landed, as they
//! wait out [`super::bury_lag`] in [`super::Line::landed`] before [`super::land`]
//! resets them and gives them back; and, with diagnostics, the dynamic
//! descriptor slots lists sent ahead hold meanwhile.
//!
//! A list's tables keep their dynamic slots (`crate::draw::State`'s
//! `dynamic`) until the list is let go: for a list sent ahead, when its
//! flight has landed and [`super::land`] hands it to `crate::list::recycle`,
//! which drops its state. So the slots of every list in the air and of every
//! list in the last [`super::bury_lag`] landed entries are held. Counted per
//! flight joined from several parts ([`super::Host::execute_parts`], with
//! `VICTORY_JOIN_HELD` or `VICTORY_JOIN_PARTS`) and per single one, so that a
//! run shows where the slots are when a table finds none
//! ([`line`]; the draws dropped then are on the tables line, `NO_SLOTS`).

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::list::Detached;

/// Host lists that landed, waiting in [`super::Line::landed`] to be reset and
/// given back ([`super::land`]).
pub(super) struct Landed {
    pub(super) lists: Vec<Detached>,
    pub(super) order: Vec<usize>,
    /// They came in a flight of several parts ([`super::Host::execute_parts`]).
    pub(super) joined: bool,
    /// The dynamic slots their tables hold ([`slots_of`]: with diagnostics or
    /// `VICTORY_JOIN_HELD`; else 0).
    pub(super) slots: u64,
}

impl Landed {
    /// A flight of `lists` in `order` that landed, whose lists hold `slots`
    /// ([`slots_of`]): what waits in [`super::Line::landed`] for it. One
    /// entry for each of its parts, oldest first, where it was several
    /// prepared together (`parts`: where each after the first begins in
    /// `order`, [`super::Host::execute_parts`]); else one.
    ///
    /// [`super::land`] keeps the newest [`super::bury_lag`] entries, as many
    /// parts of the title's submissions as when each went to the card alone.
    /// A joined flight as one entry made the lag that many flights: with
    /// `VICTORY_JOIN_HELD` up to `VICTORY_JOIN_PARTS` (8) parts each, so up
    /// to eight times the lists, and their tables' dynamic slots, waited
    /// to be given back. The lists of the parts in front go when as many
    /// parts landed behind them as before; all of them have run (the
    /// flight landed), so it does not matter which go first.
    pub(super) fn of(lists: Vec<Detached>, order: Vec<usize>, parts: &[usize], slots: u64) -> Vec<Landed> {
        let joined = !parts.is_empty();
        down(joined, slots);
        let each = by_part(lists, order, parts);
        let single = each.len() == 1;
        each.into_iter()
            .map(|(lists, order)| {
                // (Counted again for each part's lists: they share the
                // flight's.)
                let slots = if single { slots } else { slots_of(&lists) };
                let landed = Landed { lists, order, joined, slots };
                waits(&landed);
                landed
            })
            .collect()
    }
}

/// `lists` and the `order` they ran in, cut where each part after the first
/// begins in `order` (`parts`), into each part's lists and its order among
/// them, in order. A list that no part names goes with the first. As it was,
/// one entry, if `parts` cuts nowhere, or if a list is named by two parts or
/// `order` names a list that is not there (neither is made by
/// [`super::Host::execute_parts`]'s callers: each part brings lists of its
/// own, `crate::queue`'s `together::append`).
pub(super) fn by_part<T>(lists: Vec<T>, order: Vec<usize>, parts: &[usize]) -> Vec<(Vec<T>, Vec<usize>)> {
    let mut starts: Vec<usize> = parts.iter().copied().filter(|&p| p > 0 && p < order.len()).collect();
    starts.sort_unstable();
    starts.dedup();
    if starts.is_empty() {
        return vec![(lists, order)];
    }
    let begins: Vec<usize> = std::iter::once(0).chain(starts.iter().copied()).collect();
    let ends: Vec<usize> = starts.iter().copied().chain([order.len()]).collect();
    // The part of each list, the first that names it.
    let mut part_of: Vec<Option<usize>> = vec![None; lists.len()];
    let mut whole = false;
    'parts: for (part, (&from, &to)) in begins.iter().zip(&ends).enumerate() {
        for &i in &order[from..to] {
            match part_of.get(i).copied() {
                Some(None) => part_of[i] = Some(part),
                Some(Some(p)) if p == part => {}
                // Named by two parts, or not there.
                _ => {
                    whole = true;
                    break 'parts;
                }
            }
        }
    }
    if whole {
        return vec![(lists, order)];
    }
    let mut each: Vec<(Vec<T>, Vec<usize>)> = begins.iter().map(|_| (Vec::new(), Vec::new())).collect();
    // Each list's place among its part's lists.
    let mut place = vec![0; part_of.len()];
    for (i, list) in lists.into_iter().enumerate() {
        let part = part_of[i].unwrap_or(0);
        place[i] = each[part].0.len();
        each[part].0.push(list);
    }
    for ((from, to), (_, ran)) in begins.into_iter().zip(ends).zip(&mut each) {
        ran.extend(order[from..to].iter().map(|&i| place[i]));
    }
    each
}

/// The dynamic descriptor slots `lists`' tables hold, with diagnostics or
/// `VICTORY_JOIN_HELD` (for [`super::join_room`]); else 0: nothing is counted.
pub(super) fn slots_of(lists: &[Detached]) -> u64 {
    if cfg!(feature = "diagnostics") || crate::asked!("VICTORY_JOIN_HELD") {
        lists.iter().map(Detached::dynamic_slots).sum()
    } else {
        0
    }
}

/// A heap is short of dynamic slots with fewer than one in this many free:
/// `crate::descriptor::host`'s `SHORT_SHARE`, which [`super::join_room`]
/// keeps free.
const ROOM_SHARE: u32 = 8;

/// Whether a heap with `free` of its `dynamic` slots free keeps at least one
/// in [`ROOM_SHARE`] of them free with `delayed` more held ([`super::join_room`]).
pub(super) fn room(delayed: u64, free: u32, dynamic: u32) -> bool {
    u64::from(free).saturating_sub(delayed) >= u64::from(dynamic / ROOM_SHARE)
}

/// Gauges: slots in flights in the air, joined and single.
#[cfg(feature = "diagnostics")]
const FLYING: usize = 0;
/// Gauges: slots in landed lists waiting, of joined and single flights; then
/// those lists.
#[cfg(feature = "diagnostics")]
const WAITING: usize = 2;
#[cfg(feature = "diagnostics")]
const WAITING_LISTS: usize = 4;
/// Since the last line: the most slots the four slot gauges held at once.
#[cfg(feature = "diagnostics")]
const PEAK: usize = 6;
/// Since the last line: slots, then lists, given back by [`super::land`], of
/// joined and single flights.
#[cfg(feature = "diagnostics")]
const GIVEN: usize = 7;
#[cfg(feature = "diagnostics")]
const GIVEN_LISTS: usize = 9;

#[cfg(feature = "diagnostics")]
static SLOTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

/// Joined flights' counts first, then single ones'.
#[cfg(feature = "diagnostics")]
fn side(joined: bool) -> usize {
    usize::from(!joined)
}

/// After a gauge grew: the most held at once.
#[cfg(feature = "diagnostics")]
fn peak() {
    let now: u64 = (FLYING..WAITING + 2).map(|i| SLOTS[i].load(Relaxed)).sum();
    SLOTS[PEAK].fetch_max(now, Relaxed);
}

/// A flight was sent ([`super::Host::execute_parts`]): its lists hold `slots`.
pub(super) fn flying(joined: bool, slots: u64) {
    #[cfg(feature = "diagnostics")]
    {
        SLOTS[FLYING + side(joined)].fetch_add(slots, Relaxed);
        peak();
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (joined, slots);
}

/// A flight whose lists hold `slots` landed: they are no longer in the air.
fn down(joined: bool, slots: u64) {
    #[cfg(feature = "diagnostics")]
    SLOTS[FLYING + side(joined)].fetch_sub(slots, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (joined, slots);
}

/// `landed` waits in [`super::Line::landed`].
fn waits(landed: &Landed) {
    #[cfg(feature = "diagnostics")]
    {
        let at = side(landed.joined);
        SLOTS[WAITING + at].fetch_add(landed.slots, Relaxed);
        SLOTS[WAITING_LISTS + at].fetch_add(landed.lists.len() as u64, Relaxed);
        peak();
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = landed;
}

/// [`super::land`] gives `landed` back (on the reaper thread, if there is one).
pub(super) fn given(landed: &Landed) {
    #[cfg(feature = "diagnostics")]
    {
        let (at, lists) = (side(landed.joined), landed.lists.len() as u64);
        SLOTS[WAITING + at].fetch_sub(landed.slots, Relaxed);
        SLOTS[WAITING_LISTS + at].fetch_sub(lists, Relaxed);
        SLOTS[GIVEN + at].fetch_add(landed.slots, Relaxed);
        SLOTS[GIVEN_LISTS + at].fetch_add(lists, Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (landed.joined, landed.slots);
}

/// For the frame line (`crate::queue`'s `beside_line`), with flights sent
/// ahead: the dynamic slots held by lists in flights in the air, and by
/// landed lists waiting out `VICTORY_BURY_LAG`, of joined and single flights;
/// the most held at once since the last line; what the largest view heap has
/// free now; and the slots given back per frame on each path.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    if !super::late() {
        return;
    }
    let now = |i: usize| SLOTS[i].load(Relaxed);
    let per_frame = |i: usize| SLOTS[i].swap(0, Relaxed) as f64 / frames;
    let held: u64 = (FLYING..WAITING + 2).map(now).sum();
    let peak = SLOTS[PEAK].swap(held, Relaxed).max(held);
    let (entries, joined_entries) = {
        let line = super::line();
        (line.landed.len(), line.landed.iter().filter(|l| l.joined).count())
    };
    let (free, dynamic) = crate::descriptor::with_view_heap(|h| h.dynamic_free()).unwrap_or((0, 0));
    tracing::info!(
        "dynamic slots held by lists sent ahead (VICTORY_JOIN_HELD is {}{}): now {} in joined flights in the air, {} in \
         single ones; {} in {} lists of joined flights and {} in {} lists of single ones landed and waiting out \
         VICTORY_BURY_LAG {} ({entries} entries waiting, a part each; {joined_entries} of them of joined flights); at most {peak} at \
         once since the last line; {free} of the largest view heap's {dynamic} free now; per frame given back: {:.0} \
         slots in {:.1} lists of joined flights, {:.0} in {:.1} of single ones",
        if crate::asked!("VICTORY_JOIN_HELD") { "on" } else { "off" },
        if crate::descriptor::host::slots_short() { ", parts one by one now: a view heap was short of slots" } else { "" },
        now(FLYING),
        now(FLYING + 1),
        now(WAITING),
        now(WAITING_LISTS),
        now(WAITING + 1),
        now(WAITING_LISTS + 1),
        super::bury_lag(),
        per_frame(GIVEN),
        per_frame(GIVEN_LISTS),
        per_frame(GIVEN + 1),
        per_frame(GIVEN_LISTS + 1),
    );
}

#[cfg(test)]
mod tests {
    use super::{by_part, room};

    /// The parts held longer may not take the heap below an eighth free.
    #[test]
    fn a_join_keeps_an_eighth_of_the_heap_free() {
        let dynamic = 524_288;
        // An eighth is 65,536.
        assert!(room(0, 65_536, dynamic));
        assert!(!room(0, 65_535, dynamic));
        assert!(room(10_000, 75_536, dynamic));
        assert!(!room(10_001, 75_536, dynamic));
        // More held than free: none is left.
        assert!(!room(u64::MAX, 100_000, dynamic));
        // A heap without dynamic slots says nothing against it.
        assert!(room(5, 0, 0));
    }

    /// What ran, list by list, in order: the same whether cut or not.
    fn ran<T: Copy>(each: &[(Vec<T>, Vec<usize>)]) -> Vec<T> {
        each.iter().flat_map(|(lists, order)| order.iter().map(|&i| lists[i])).collect()
    }

    #[test]
    fn a_flight_of_one_part_is_one_entry_as_it_was() {
        let each = by_part(vec!['a', 'b'], vec![1, 0, 1], &[]);
        assert_eq!(each, vec![(vec!['a', 'b'], vec![1, 0, 1])]);
        // Places at the ends or past them cut nowhere.
        let each = by_part(vec!['a', 'b'], vec![1, 0, 1], &[0, 3, 7]);
        assert_eq!(each, vec![(vec!['a', 'b'], vec![1, 0, 1])]);
    }

    /// As `together::append` makes them: each part's lists follow those in
    /// front, and each part is an entry of its own, oldest first.
    #[test]
    fn joined_parts_are_an_entry_each_in_order() {
        let (lists, order) = (vec!['a', 'b', 'c', 'd', 'e'], vec![1, 0, 2, 4, 3, 4]);
        let whole = ran(&[(lists.clone(), order.clone())]);
        let each = by_part(lists, order, &[2, 3]);
        assert_eq!(
            each,
            vec![(vec!['a', 'b'], vec![1, 0]), (vec!['c'], vec![0]), (vec!['d', 'e'], vec![1, 0, 1])]
        );
        assert_eq!(ran(&each), whole);
        // The places may come in any order, and twice.
        assert_eq!(by_part(vec!['a', 'b', 'c'], vec![0, 1, 2], &[2, 1, 2]).len(), 3);
    }

    #[test]
    fn a_list_no_part_names_goes_with_the_first() {
        let each = by_part(vec!['a', 'b', 'x'], vec![0, 1], &[1]);
        assert_eq!(each, vec![(vec!['a', 'x'], vec![0]), (vec!['b'], vec![0])]);
    }

    #[test]
    fn a_list_named_by_two_parts_or_not_there_keeps_the_flight_whole() {
        assert_eq!(by_part(vec!['a', 'b'], vec![0, 1, 0], &[2]), vec![(vec!['a', 'b'], vec![0, 1, 0])]);
        assert_eq!(by_part(vec!['a'], vec![0, 3], &[1]), vec![(vec!['a'], vec![0, 3])]);
    }

    /// The lag counts parts: with 64 entries kept, a run of flights of 8
    /// parts keeps 64 parts' lists, not 512.
    #[test]
    fn the_lag_keeps_as_many_parts_as_alone() {
        let lag = 64;
        let mut landed: Vec<(Vec<u32>, Vec<usize>)> = Vec::new();
        for flight in 0..40u32 {
            let lists: Vec<u32> = (0..8).map(|p| flight * 8 + p).collect();
            landed.extend(by_part(lists, (0..8).collect(), &[1, 2, 3, 4, 5, 6, 7]));
        }
        let kept = &landed[landed.len() - lag..];
        let lists: usize = kept.iter().map(|(l, _)| l.len()).sum();
        assert_eq!(lists, lag);
        // The newest of them.
        assert_eq!(kept[0].0, vec![40 * 8 - 64]);
    }
}
