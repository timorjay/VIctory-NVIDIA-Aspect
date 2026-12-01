//! The view a fresh table's slot reads, handed back by `make_listed` while
//! it has the thread's views at hand (`VICTORY_LISTED_READ_ONCE`, [`on`]).
//!
//! `State::tables` made each slot of a fresh table with
//! `HostHeap::make_listed`, which borrows this thread's views (`LIST_VIEWS`),
//! finds the recording's set and the record's view in it, and copies the
//! view's descriptor. For a slot the draw reads, not known up to date in the
//! list, it then asked `listed_view` for the view to bring up to date
//! (`readable`): the thread-local borrowed again, the recording's set found
//! again among the thread's, the view found again at its place and cloned.
//! Then, when what is known of it changed, `note_listed` borrows them a third
//! time. On the title's recording threads (1 Dec 18:25) `make_listed`'s
//! closure body was 3.6 % of their samples and `ListViews::of` 0.6 %, with
//! the second and third looks in `State::tables` beside them.
//!
//! With it `State::tables` says, as it calls `make_listed`, how it decides
//! whether it reads the view (the slot's kind, and for a shader resource
//! view whether it was brought up to date at the list's epoch with the same
//! depth target tested), and `make_listed` applies that to what it knows of
//! the record before it lets the views go, handing back a clone of the view
//! when the answer is yes: the second look is left out. The decision is the
//! one the caller made after the call, on the same values: `make_listed`
//! changes neither the list's epoch nor the tested depth target, and asks
//! last, after everything else it does. A slot whose view is not handed back
//! is looked up as before, so the two can never disagree on what is read.
//! The same view (the one at the place `make_listed` hands back, of the same
//! record), the same `readable`, the same slots and notes.

/// Whether `State::tables` takes the view of a fresh table's slot from
/// `make_listed` (`VICTORY_LISTED_READ_ONCE=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs: read once a
/// table).
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_LISTED_READ_ONCE")
}
