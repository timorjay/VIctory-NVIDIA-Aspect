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
    /// The dynamic slots their tables hold ([`slots_of`]: with diagnostics;
    /// else 0).
    pub(super) slots: u64,
}

impl Landed {
    /// A flight of `lists` in `order` that landed, `joined` or not, whose
    /// lists hold `slots` ([`slots_of`]): what waits in
    /// [`super::Line::landed`] for it.
    pub(super) fn of(lists: Vec<Detached>, order: Vec<usize>, joined: bool, slots: u64) -> Vec<Landed> {
        down(joined, slots);
        let landed = Landed { lists, order, joined, slots };
        waits(&landed);
        vec![landed]
    }
}

/// The dynamic descriptor slots `lists`' tables hold, with diagnostics (else
/// 0: nothing is counted).
pub(super) fn slots_of(lists: &[Detached]) -> u64 {
    if cfg!(feature = "diagnostics") { lists.iter().map(Detached::dynamic_slots).sum() } else { 0 }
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
         VICTORY_BURY_LAG {} ({entries} entries waiting, {joined_entries} of them of joined flights); at most {peak} at \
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
