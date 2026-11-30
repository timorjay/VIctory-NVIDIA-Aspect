//! What the thread that sends submissions (`sender`, `VICTORY_SEND_THREAD`)
//! does for a late submission beyond its calls, so that the submitting thread
//! goes on to the next submission sooner.
//!
//! `VICTORY_SUBMIT_SPLIT=1` (off by default; with `VICTORY_AB` naming it, on
//! and off while the title runs): the wait for the submission's round of the
//! heaps' records (`crate::descriptor::SyncedHeaps`) and the slots that waited
//! for a texture's host copy (`crate::descriptor::make_waiting`) are done by
//! the send thread, right before the submission's lists go to the queue,
//! instead of by the submitting thread before it hands the lists over.
//!
//! Ported from Biskwit/VIctory-reloaded d5bd9d8 ("perf(host): prepare a
//! submission while one is sent", GPL-3.0-or-later), as carried by
//! Leslie-d-a/VIctory-NVIDIA-HWRT 0f953c09 and readmet3xt-lab/foxhound
//! 662ed959 (from trustno1-coder/VIctory-NVIDIA PR #1066 by yeedgrthfgv). There
//! one thread prepares a submission and publishes it, and `victory-send`
//! records the card copies' lists, waits for the heaps' records, makes the
//! slots that wait for textures, sends the lists and signals the fence. This
//! tree had most of that already: the sending (`VICTORY_SEND_THREAD`) and the
//! card copies' lists recorded by the send thread (`VICTORY_CARD_RECORD_SEND`,
//! from kylepelham/El1xr). What it lacked is the heaps' half, ported here.
//! Measured there: an i9-12900K + RTX 4090 frame 53.1 -> 50.5 ms (Biskwit,
//! in-run over 4 launches, the whole split); +4-6 % on an RTX 5080 + 5950X
//! (HWRT, A/B). Upstream PR #1066 also has a report of an 8-core 5700X going
//! slower with the whole split: measure it here before turning it on. A played
//! session here (30 Nov, RTX 5070) had 4.8 % of the submitting thread, the
//! frame's wall, in this wait.
//!
//! What holds (the port's notes, checked against this tree):
//! - Nothing of the preparing reads the host heaps' slots: what a draw reads
//!   through a table it made itself is made when it is recorded
//!   (`crate::descriptor`'s `sync_aside` says the same of the round). So the
//!   next submission's preparing does not wait for them.
//! - The slots are made before the lists that read them run: the job waits
//!   and makes them before its `ExecuteCommandLists`, wherever it runs (on the
//!   send thread, or on the submitting thread if the thread was switched off
//!   meanwhile).
//! - The rounds are numbered and done in order by `victory-heap-sync`; a
//!   later submission asking for its own round while this one's is not done
//!   only makes the thread do one more round.
//! - Every other use of the drawing queue drains the send thread first
//!   (`sender::drain`), which now may wait for a round of the heaps' records.
//!   That round takes none of the locks a drain is called under (the
//!   submission lock, `QUEUE_ORDER`, the presenter, the tiles' lock), and the
//!   submitting thread waited for it under the submission lock before, so no
//!   circle is made.
//! - A submission that is waited for (not late) waits and makes them as
//!   before, on the submitting thread, and drains before its lists go.
//!
//! With the switch off nothing here is used: the submitting thread waits and
//! makes them where it did.

use super::*;

/// Whether a late submission's heaps' records are handed to the send thread.
pub(super) fn split() -> bool {
    crate::asked!("VICTORY_SUBMIT_SPLIT")
}

/// Whether `this` hands its late submission's heaps' records over now: the
/// switch and the send thread on, and `this` the host that thread sends for.
pub(super) fn split_now(this: &Host) -> bool {
    split() && sender::on() && host().is_some_and(|global| std::ptr::eq(global, this))
}

/// A late submission's round of the heaps' records, and the slots that wait
/// for textures, for whoever sends it ([`split`]).
pub(super) struct Heaps(Option<crate::descriptor::SyncedHeaps>);

impl Heaps {
    pub(super) fn new(synced: Option<crate::descriptor::SyncedHeaps>) -> Heaps {
        Heaps(synced)
    }

    /// Waits for the round, then makes the slots that waited for a texture's
    /// host copy: before the lists go to the queue.
    pub(super) fn wait(self) {
        let _waiting = crate::timeline::span("sending: waiting for the heaps' records (VICTORY_SUBMIT_SPLIT)");
        let began = std::time::Instant::now();
        drop(self.0);
        let waited = began.elapsed().as_nanos() as u64;
        if crate::heap_marks::on() {
            crate::heap_marks::heaps_waited(waited);
        }
        crate::descriptor::make_waiting();
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(waited, Ordering::Relaxed);
        STATS[2].fetch_add((began.elapsed().as_nanos() as u64).saturating_sub(waited), Ordering::Relaxed);
    }
}

/// Since the last frame-rate line, of [`Heaps::wait`]: rounds waited for by
/// whoever sent, nanoseconds of that waiting, nanoseconds making the slots
/// that waited for textures.
static STATS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// For the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [rounds, waited, made] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64);
    if rounds == 0.0 && !split() {
        return;
    }
    let frames = frames.max(1.0);
    tracing::info!(
        "late submissions' heaps' records waited for by the thread that sends them, per frame: {:.1} rounds, {:.2} ms waiting, \
         {:.2} ms making the slots that waited for textures (VICTORY_SUBMIT_SPLIT is {}, VICTORY_SEND_THREAD {})",
        rounds / frames,
        waited / 1e6 / frames,
        made / 1e6 / frames,
        if split() { "on" } else { "off" },
        if sender::on() { "on" } else { "off" },
    );
}
