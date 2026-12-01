//! A draw's end with no colour twin being written: the list's twins left
//! alone, without their lock (`VICTORY_TWINS_IDLE`, [`on`]).
//!
//! `State::bind` ends every draw and dispatch with
//! `HostList::twins_written`, which took the list's lock of its twins
//! (`HostList::twins`) and went through all of them for the ones the draw
//! being prepared marked as writing: on the title's recording threads (1 Dec
//! 18:25) 0.5 % of their samples, for a map in which almost no draw marks
//! anything (a twin is marked only when a shader names a depth texture that
//! has one for unordered access, `crate::draw` `readable`).
//!
//! The list now keeps a flag (`HostList::twins_writing`) beside the map: set,
//! under the twins' lock, wherever a twin is marked writing (`twin_use`, the
//! one place that marks one), and cleared, under the same lock, by
//! `twins_written`, which unmarks every one of them. So while it is clear no
//! twin is marked, and the loop would find none and change nothing (no twin's
//! state, no epoch moved): leaving the call there is exact. The flag is kept
//! whether the switch is on or not, so turning it on while the title runs
//! finds it right.
//!
//! The flag is read without the lock: a list is recorded on one thread at a
//! time, and the twins a draw marks are marked on that thread during the same
//! bind, before its `twins_written`. A list reset empties the map and leaves
//! the flag as it was: at worst one more look that finds nothing.

/// Whether `HostList::twins_written` returns at once when no twin is marked
/// writing (`VICTORY_TWINS_IDLE=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs).
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_TWINS_IDLE")
}
