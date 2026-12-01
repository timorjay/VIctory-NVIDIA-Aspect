//! Diagnostics: where the card's own time goes (`VICTORY_GPU_TIMELINE`, read
//! once; diagnostics builds; off by default).
//!
//! The frame line's "on the GPU" is the time the submitting thread waited
//! for the card, 0 with submissions sent ahead; the card's clock
//! (`card_clock_line`) counts the time the card had something of ours
//! queued, not the time it worked; and the system's utilisation counter
//! counts any work at all, the keep-awake spinner's (`awake`,
//! `VICTORY_CARD_AWAKE=1` in the launcher) among it, which never stops. None
//! of them says how long the card works on a frame, on what, or what it
//! stands waiting for.
//!
//! With the switch every batch of lists the host puts on its drawing queue
//! is timed by the card's own timestamps: a list of ours of one
//! `EndQuery` goes ahead of each part of the batch (each title list with
//! the prelude of ours that runs before it, the card steps' list, the
//! compare) and one at its end, which also resolves the batch's stamps into
//! memory the PC reads: a few queries a list, one resolve a batch. The
//! lists are made once ([`timed`]); the stamps are read a frame or so later,
//! when the card has written them. Batches of one call of ours (the
//! copy-back's fetches, the sync list of copies in the card's memory, the
//! card's merge) go through [`execute`], which does the same around them.
//!
//! Per frame (from the end of one frame's work on the card to the end of
//! the next's) that gives: the time the card worked; the title's lists by
//! the first pipeline each binds (the same pass from frame to frame) and
//! ours by kind; and each stretch the card stood idle between two batches,
//! split into the time nothing had been sent yet (by what was sent next: the
//! card waited for that) and the time from the send to the start (by what
//! the batch stood behind on the queue: a present, a wait for the sends'
//! copy queue, or nothing known: the system's hand-over). Every five seconds
//! the log has a line of those sums per frame and the ten passes that took
//! the card longest; `VICTORY_GPU_TIMELINE=<file>` (any value but `1` and
//! `0`) also writes each batch and part of some frames into that file:
//! `VICTORY_GPU_TIMELINE_FRAMES` of them (8), from the first frame read
//! `VICTORY_GPU_TIMELINE_AT` seconds (60) after the first present.
//!
//! A part's time runs from the stamp ahead of it to the next: from the end
//! of the work before it to the end of its own, as the card writes a stamp
//! when what is ahead of it is done. Work of two lists that overlaps on the
//! card is the earlier one's. The keep-awake spinner, the relay's fetches on
//! a copy queue of their own and the sends' copy queue are not on the
//! drawing queue and not timed here.

#[cfg(feature = "diagnostics")]
mod frames;
#[cfg(feature = "diagnostics")]
mod timed;

#[cfg(feature = "diagnostics")]
pub(super) use timed::{around, first, ours, presented, queue_waited, sending};

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandList, ID3D12CommandQueue};

/// A batch of ours ([`execute`]): the sync list that brings copies in the
/// card's memory up to date.
pub(super) const SYNC: &str = "copies in the card's memory brought up to date";
/// The copy-back's fetches of what shaders wrote, on the drawing queue.
pub(super) const FETCH: &str = "the copy-back's fetches";
/// The card's merge of copies (`VICTORY_CARD_MERGE`).
pub(super) const MERGE: &str = "the card's merge of copies";

/// `queue.ExecuteCommandLists(lists)`; with the timeline on and `queue` the
/// host's drawing queue, between a stamp of ours ahead and one behind, as a
/// batch of `kind`.
///
/// # Safety
/// As `ExecuteCommandLists`: closed lists of the queue's device, whose
/// objects live until they have run.
#[inline]
pub(super) unsafe fn execute(
    queue: &ID3D12CommandQueue,
    kind: &'static str,
    lists: &[Option<ID3D12CommandList>],
) {
    #[cfg(feature = "diagnostics")]
    if let Some(with) = timed::single(queue, kind, lists) {
        // SAFETY: the caller's lists, and closed lists of ours on the same
        // device around them.
        unsafe { queue.ExecuteCommandLists(&with) };
        return;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = kind;
    // SAFETY: the caller's.
    unsafe { queue.ExecuteCommandLists(lists) }
}
