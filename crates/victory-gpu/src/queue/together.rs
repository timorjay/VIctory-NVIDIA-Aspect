//! Parts of submissions that a queue held and that are free at the same
//! moment, prepared as one host submission (`VICTORY_JOIN_HELD=1`; off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs).
//!
//! With the launcher's settings (relay, lists cut at their waits for memory
//! values, `VICTORY_ASYNC_SUBMIT` off) a queue holds the parts of the title's
//! submissions behind their waits ([`super::submit_cut`]), and
//! [`super::release_held`] prepares and sends each part that became free on
//! its own: one `Host::submit` each, so one asking of the write watch
//! (`crate::watch::ask_once`, a kernel call per range), one refresh in front
//! of its steps (`refresh_front`, the helpers joined once) and one wait for
//! the heaps' records. Parts freed together ask the kernel about the same
//! ranges one after the other, and find nothing the second time: 327 askings
//! a frame on the submitting thread, 216 of them finding nothing, 3.4 ms
//! (1 Dec, Ryzen 7 7700 / RTX 5070; item M3 of the sweep plan).
//!
//! With the switch, the parts behind a part that is taken out to run, as far
//! as nothing stops them, go with it: [`crate::host::Host::execute_parts`],
//! which the line's thread uses for the same purpose (`VICTORY_JOIN_PARTS`,
//! fxceless/victory-fork 39731795, `Job::take_along` in [`super::behind`]).
//! Each part still goes to the card in an `ExecuteCommandLists` call of its
//! own, in the queue's order; what is shared is the preparing. The lists of
//! a cut submission that run at once (those before its first wait) are such
//! a part too: the parts of the same call that are free already join them,
//! under the queue's lock, before the call returns ([`folds`]).
//!
//! What may come between two parts taken together, as in `take_along`:
//! - a wait for a memory value that memory meets now, that a flight in the
//!   air is known to meet (`late_met_known`), or that a part taken before it
//!   writes at its bottom of pipe (`will_meet`): the parts behind go to the
//!   card behind those, which is the order the wait asks for;
//! - a wait for a fence that has its value;
//! - a batch of page mappings that is done.
//!
//! Anything else stops it: a wait not known to be met (it is looked at as
//! before, after the parts in front are sent), a signal (it would be sent
//! later than before, behind the parts after it), a part whose preparing
//! reads what those in front write or which writes title memory itself
//! (`crate::host::joinable`), the limits of `VICTORY_JOIN_PARTS` (8 if
//! it is 1) and `VICTORY_JOIN_LISTS`, and a part that would leave a view
//! heap less than an eighth of its dynamic slots free, counting those of
//! the landed lists its flight holds longer as gone
//! (`crate::host::join_room`).
//!
//! **Why no write of the title's is missed.** The one asking is made after
//! the release began. Every part taken was given to the queue by the title
//! before that (its `ExecuteCommandLists` had returned), and every wait
//! between them was met by then, or is met by the parts in front on the
//! card, which the title's CPU cannot order a write against. So whatever
//! the title wrote before a part's submission, or before the CPU write or
//! signal that met its wait, was written before the asking and is seen.
//! What it writes after that is racing with the card running the part (on
//! the console, too, the part may begin at once), and is left to the next
//! submission's asking: the same rule as for every part prepared now, which
//! asks a moment after the parts in front were sent, not when it runs. Our
//! own writes between parts are what `joinable` refuses (copy steps of the
//! title's, bottom-of-pipe writes and read-backs that the part behind
//! reads), or what the one asking already follows (a step of ours ends it,
//! or with `VICTORY_WATCH_RUN_TOLD` notes what it wrote). A later part's
//! title bytes under an earlier part's declared writes are refreshed in
//! front of the first (`refresh_front`, which the switch needs: without it
//! nothing is joined).
//!
//! What differs from a part sent alone: nothing on the card (same calls,
//! same order, same host queue). The lists of a joined part wait in the
//! held entries for the part in front to be prepared, which they did before
//! as well, under the same lock. The host submission lands once, when its
//! last part has run; then each part's lists wait out `VICTORY_BURY_LAG` as
//! an entry of their own, as alone (`crate::host`'s `held::Landed::of`;
//! counted as one entry, a joined flight made the lag up to eight times the
//! lists, and their tables' dynamic slots, and draws found none).
//!
//! `VICTORY_REFRESH_CHECK=1` finds host copies left stale, if any.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{Held, This};
use crate::host::HostList;
use crate::list::Detached;

/// Whether parts held together are prepared together ([`take`]): the limits
/// of a host submission made of them, in parts and lists; `None`: each part
/// alone, as before.
pub(super) fn most() -> Option<(usize, usize)> {
    crate::host::join_held()
}

/// Whether the lists of a cut submission that run at once are prepared with
/// the parts behind them that are free already ([`take`], in
/// [`super::submit_cut`]): with [`most`]. They still go to the card first and
/// before the title's call returns, on its thread, whatever
/// `VICTORY_RELEASE_BESIDE` says.
pub(super) fn folds() -> bool {
    most().is_some()
}

/// Why a look along what a queue holds stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// Nothing more is held.
    End,
    /// A wait not known to be met, or page mappings not done yet.
    Wait,
    /// A signal of the queue's.
    Signal,
    /// A part whose preparing reads what the parts in front write, or which
    /// writes title memory itself (`crate::host::joinable`).
    Apart,
    /// The limit of parts or lists of one host submission.
    Most,
    /// Joined, the parts would hold the dynamic slots of the oldest landed
    /// lists longer than the heap has room for (`crate::host::join_room`).
    Slots,
}

/// One entry of what a queue holds, as the look along it sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Entry {
    /// Passed: a wait that is met, or known to be met behind the parts taken
    /// before it; page mappings that are done.
    Passes,
    /// The look stops here.
    Stops(Stop),
    /// A part of a submission, of this many lists.
    Run(usize),
}

/// How far parts held behind a part of `first` lists can be taken with it:
/// how many entries (through the last part taken, never a wait behind it),
/// how many parts, and why the look stopped. `entry(i)` says what the `i`th
/// entry is, everything before it being taken; `room(n)`, asked of a part
/// within the limits only, whether a host submission of `n` parts leaves
/// the dynamic slots room; `joinable(i)`, asked of a part with room only,
/// whether it can be prepared with those before it.
pub(super) fn reach(
    first: usize,
    (most_parts, most_lists): (usize, usize),
    mut entry: impl FnMut(usize) -> Option<Entry>,
    mut joinable: impl FnMut(usize) -> bool,
    mut room: impl FnMut(usize) -> bool,
) -> (usize, usize, Stop) {
    let (mut taken, mut parts, mut lists) = (0, 0, first);
    let mut i = 0;
    let stop = loop {
        match entry(i) {
            None => break Stop::End,
            Some(Entry::Passes) => {}
            Some(Entry::Stops(why)) => break why,
            Some(Entry::Run(more)) => {
                if 1 + parts >= most_parts || lists + more > most_lists {
                    break Stop::Most;
                }
                // The first, those taken, and this one.
                if !room(parts + 2) {
                    break Stop::Slots;
                }
                if !joinable(i) {
                    break Stop::Apart;
                }
                parts += 1;
                lists += more;
                taken = i + 1;
            }
        }
        i += 1;
    };
    (taken, parts, stop)
}

/// `lists` in `order` and the parts of `more` appended: where each of those
/// begins in the order, as [`crate::host::Host::execute_parts`] takes it.
pub(super) fn append<T>(lists: &mut Vec<T>, order: &mut Vec<usize>, more: impl IntoIterator<Item = (Vec<T>, Vec<usize>)>) -> Vec<usize> {
    let mut parts = Vec::new();
    for (more, then) in more {
        parts.push(order.len());
        let at = lists.len();
        order.extend(then.into_iter().map(|i| i + at));
        lists.extend(more);
    }
    parts
}

/// The host lists of `lists` in `order`, then of the parts in `held`.
fn hosts<'a>(lists: &'a [Detached], order: &'a [usize], held: &'a [Held]) -> Vec<&'a HostList> {
    let mut hosts: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
    for h in held {
        if let Held::Run(more, then) = h {
            hosts.extend(then.iter().map(|&i| more[i].host()));
        }
    }
    hosts
}

/// The part `lists` in `order`, just taken out of `held` to run, with the
/// parts behind it that can be prepared with it ([`reach`]) taken out too
/// and appended; and where each of those begins in the order (empty: the
/// part alone). The waits passed between them are dropped, as running the
/// parts in order meets them.
pub(super) fn take(
    held: &mut Vec<Held>,
    mut lists: Vec<Detached>,
    mut order: Vec<usize>,
) -> (Vec<Detached>, Vec<usize>, Vec<usize>) {
    let Some(most) = most() else {
        return (lists, order, Vec::new());
    };
    let (taken, parts, stop) = {
        let held: &[Held] = &held[..];
        let (lists, order) = (&lists[..], &order[..]);
        let entry = |i: usize| -> Option<Entry> {
            Some(match held.get(i)? {
                Held::Value(wait) => {
                    let met = wait.met()
                        || crate::host::late_met_known(wait) == Some(true)
                        || hosts(lists, order, &held[..i]).into_iter().any(|list| crate::host::will_meet(list, wait));
                    if met { Entry::Passes } else { Entry::Stops(Stop::Wait) }
                }
                &Held::Wait(fence, value) => {
                    if crate::fence::completed(fence as This) >= value {
                        Entry::Passes
                    } else {
                        Entry::Stops(Stop::Wait)
                    }
                }
                &Held::Pages(number) => {
                    if super::aside::mapped(number) {
                        Entry::Passes
                    } else {
                        Entry::Stops(Stop::Wait)
                    }
                }
                Held::Signal(..) => Entry::Stops(Stop::Signal),
                Held::Run(_, then) => Entry::Run(then.len()),
            })
        };
        let joinable = |i: usize| match &held[i] {
            Held::Run(more, then) => {
                let next: Vec<&HostList> = then.iter().map(|&k| more[k].host()).collect();
                crate::host::joinable(hosts(lists, order, &held[..i]).into_iter(), &next)
            }
            _ => false,
        };
        reach(order.len(), most, entry, joinable, crate::host::join_room)
    };
    counted(parts, stop);
    if taken == 0 {
        return (lists, order, Vec::new());
    }
    let more = held.drain(..taken).filter_map(|h| match h {
        Held::Run(more, then) => Some((more, then)),
        // (Diagnostics: the queue this thread sends for is ordered after
        // what met the waits passed, `crate::host::in_air`.)
        #[cfg(feature = "diagnostics")]
        Held::Wait(fence, value) => {
            crate::host::in_air::passed_wait(crate::host::in_air::current(), fence, value);
            None
        }
        #[cfg(feature = "diagnostics")]
        Held::Value(wait) => {
            crate::host::in_air::passed_value(crate::host::in_air::current(), wait.place().0);
            None
        }
        // Passed (see [`reach`]): met, or met by the parts in front.
        _ => None,
    });
    let parts = append(&mut lists, &mut order, more);
    #[cfg(feature = "diagnostics")]
    JOINED[LISTS].fetch_add(order.len() as u64, Relaxed);
    (lists, order, parts)
}

/// Since the last frame line: looks along what a queue holds (one each part
/// taken out to run with the switch on), parts joined to the part in front,
/// lists in the host submissions those made, cut submissions whose at-once
/// lists looked along the parts behind them ([`folds`]), and the looks by
/// why they stopped (`Stop` in order).
#[cfg(feature = "diagnostics")]
static JOINED: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
const LOOKS: usize = 0;
#[cfg(feature = "diagnostics")]
const PARTS: usize = 1;
#[cfg(feature = "diagnostics")]
const LISTS: usize = 2;
#[cfg(feature = "diagnostics")]
const FOLDED: usize = 3;
#[cfg(feature = "diagnostics")]
const STOPS: usize = 4;

fn counted(parts: usize, stop: Stop) {
    #[cfg(feature = "diagnostics")]
    {
        JOINED[LOOKS].fetch_add(1, Relaxed);
        JOINED[PARTS].fetch_add(parts as u64, Relaxed);
        JOINED[STOPS + stop as usize].fetch_add(1, Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (parts, stop);
}

/// The at-once lists of a cut submission look along the parts behind them.
pub(super) fn folded() {
    #[cfg(feature = "diagnostics")]
    JOINED[FOLDED].fetch_add(1, Relaxed);
}

/// For the frame line, beside [`super::beside_line`].
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let n: [f64; 10] = std::array::from_fn(|i| JOINED[i].swap(0, Relaxed) as f64 / frames);
    if n[LOOKS] == 0.0 && most().is_none() {
        return;
    }
    tracing::info!(
        "held parts prepared together per frame (VICTORY_JOIN_HELD is {}): {:.1} looks along what a queue holds, {:.1} \
         parts joined to the part in front (each one asking of the write watch, one refresh in front and one host \
         submission saved), {:.1} lists in host submissions with joined parts, {:.1} of the looks from cut \
         submissions' at-once lists; looks that stopped at: nothing more {:.1}, a wait not known met {:.1}, a signal \
         {:.1}, a part that reads what those in front write {:.1}, the limit {:.1}, the dynamic slots the oldest \
         landed lists would hold longer {:.1}",
        if most().is_some() { "on" } else { "off" },
        n[LOOKS],
        n[PARTS],
        n[LISTS],
        n[FOLDED],
        n[STOPS],
        n[STOPS + 1],
        n[STOPS + 2],
        n[STOPS + 3],
        n[STOPS + 4],
        n[STOPS + 5],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A queue's held entries as the look sees them; parts are joinable
    /// unless their index is in `apart`.
    fn look(first: usize, most: (usize, usize), entries: &[Entry], apart: &[usize]) -> (usize, usize, Stop) {
        let mut joinable_asked = Vec::new();
        let got = reach(
            first,
            most,
            |i| entries.get(i).copied(),
            |i| {
                joinable_asked.push(i);
                !apart.contains(&i)
            },
            |_| true,
        );
        // Only parts within the limits are asked about.
        for &i in &joinable_asked {
            assert!(matches!(entries[i], Entry::Run(_)));
        }
        got
    }

    #[test]
    fn parts_behind_met_waits_are_taken_through_the_last_part_only() {
        use Entry::*;
        let entries = [Passes, Run(3), Passes, Passes, Run(2), Passes];
        assert_eq!(look(4, (8, 48), &entries, &[]), (5, 2, Stop::End));
        // A wait behind the last part taken stays held.
        let entries = [Passes, Run(3), Passes, Stops(Stop::Wait), Run(2)];
        assert_eq!(look(4, (8, 48), &entries, &[]), (2, 1, Stop::Wait));
    }

    #[test]
    fn nothing_is_taken_past_a_signal_or_a_wait_not_met() {
        use Entry::*;
        assert_eq!(look(1, (8, 48), &[Stops(Stop::Signal), Run(1)], &[]), (0, 0, Stop::Signal));
        assert_eq!(look(1, (8, 48), &[Passes, Stops(Stop::Wait), Run(1)], &[]), (0, 0, Stop::Wait));
        assert_eq!(look(1, (8, 48), &[], &[]), (0, 0, Stop::End));
        // Waits that pass with no part behind them are left too.
        assert_eq!(look(1, (8, 48), &[Passes, Passes], &[]), (0, 0, Stop::End));
    }

    #[test]
    fn a_part_that_cannot_be_prepared_with_those_in_front_stops_the_look() {
        use Entry::*;
        let entries = [Run(1), Passes, Run(1), Run(1)];
        assert_eq!(look(1, (8, 48), &entries, &[2]), (1, 1, Stop::Apart));
        assert_eq!(look(1, (8, 48), &entries, &[0]), (0, 0, Stop::Apart));
    }

    #[test]
    fn the_limits_count_the_first_part_too() {
        use Entry::*;
        let entries = [Run(1), Run(1), Run(1), Run(1)];
        // Three parts at most: the first and two more.
        assert_eq!(look(1, (3, 48), &entries, &[]), (2, 2, Stop::Most));
        // One part: nothing is joined, and nothing is asked of joinable.
        assert_eq!(look(1, (1, 48), &entries, &[]), (0, 0, Stop::Most));
        // Lists: 10 in front, 4 more fit in 14, the next 4 do not.
        let entries = [Run(4), Run(4)];
        assert_eq!(look(10, (8, 14), &entries, &[]), (1, 1, Stop::Most));
    }

    /// Room is asked with the parts the host submission would have, the
    /// first counted; without it the look stops there, before `joinable`.
    #[test]
    fn a_part_without_room_for_its_slots_is_not_taken() {
        use Entry::*;
        let entries = [Run(1), Passes, Run(1), Run(1)];
        let mut asked = Vec::new();
        let mut joinable_asked = Vec::new();
        let got = reach(
            1,
            (8, 48),
            |i| entries.get(i).copied(),
            |i| {
                joinable_asked.push(i);
                true
            },
            |n| {
                asked.push(n);
                n < 3
            },
        );
        assert_eq!(got, (1, 1, Stop::Slots));
        assert_eq!(asked, vec![2, 3]);
        assert_eq!(joinable_asked, vec![0]);
    }

    #[test]
    fn parts_appended_keep_their_order_and_say_where_they_begin() {
        let mut lists = vec!['a', 'b'];
        let mut order = vec![1, 0];
        let parts = append(&mut lists, &mut order, [(vec!['c'], vec![0]), (vec!['d', 'e'], vec![1, 0, 1])]);
        assert_eq!(parts, vec![2, 3]);
        assert_eq!(lists, vec!['a', 'b', 'c', 'd', 'e']);
        assert_eq!(order, vec![1, 0, 2, 4, 3, 4]);
        let ran: Vec<char> = order.iter().map(|&i| lists[i]).collect();
        assert_eq!(ran, vec!['b', 'a', 'c', 'e', 'd', 'e']);
    }
}
