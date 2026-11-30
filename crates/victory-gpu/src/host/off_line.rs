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
//!
//! `VICTORY_OFF_LINE=1` ([`off_line`]): the slots that steps done on the card
//! fill are made by the send thread too, after the heaps' records.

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

/// Whether the descriptor slots that a late submission's steps done on the
/// card fill (`card_steps`, `VICTORY_CARD_STEPS`) are made by whoever sends
/// the submission, after its heaps' records and before its lists go to the
/// queue, instead of by the submitting thread while it plans those steps
/// (`VICTORY_OFF_LINE=1`; off by default; with `VICTORY_AB` naming it, on and
/// off while the title runs; only with `VICTORY_SEND_THREAD` on).
///
/// Ported from Biskwit/VIctory-reloaded 821867c ("perf(host): the card
/// steps' slots and list closes off the line", GPL-3.0-or-later), as
/// readmet3xt-lab/foxhound 1af17abf carried it (its slots half; the lists'
/// closes half is this tree's pristine lists already, `crate::list`). There
/// the line's thread was 37 of a 39 ms frame, 1.9 ms of it these slots (about
/// 11,000 a frame, two descriptors each, 7 ms over all threads), and the frame
/// went 39.7 -> 38.0 ms in-run over 3 launches (i9-12900K + RTX 4090).
///
/// What holds (their notes, checked against this tree):
/// - Nothing of the preparing reads host heap slots (as for [`split`]).
/// - A fill is made after the records the title copied before it submitted,
///   as the card's fill lands after them on the console; before, the
///   submitting thread made it ahead of the submission's round. In
///   Biskwit's scene no such slot had its title record changed at all.
/// - The title writes such a slot again only once the submission ran.
/// - A slot two submissions fill is made in their order: kept ones are made
///   by the send thread in the order of the submissions, and a submission
///   that makes its own at once first waits until every kept one is made
///   ([`slots_kept_written`]), as when the switch goes off while some are
///   kept.
/// - They are made on the threads the submitting thread puts title bytes
///   under flights' writes with (`crate::land::each_under`), as before. There
///   (Biskwit) the same pool beside the submitting thread's made those 1.4 ms
///   a frame longer; their port moved them to the heaps' records' threads,
///   which here are also those of the early rounds of the records, run while
///   other locks may be held: not done here, to measure first.
pub(super) fn off_line() -> bool {
    crate::asked!("VICTORY_OFF_LINE")
}

/// Whether `this` keeps its late submission's fills' slots for later now: the
/// switch and the send thread on, and `this` the host that thread sends for.
pub(super) fn off_line_now(this: &Host) -> bool {
    off_line() && sender::on() && host().is_some_and(|global| std::ptr::eq(global, this))
}

/// The slots a late submission's steps done on the card fill: each made a
/// constant view of the bytes the steps' list copies into its buffer (heap,
/// slot, address, bytes), on `parts` threads ([`off_line`]).
pub(super) struct Slots {
    ops: Vec<(usize, u32, u64, u32)>,
    between: ID3D12Resource,
    parts: usize,
}

// SAFETY: D3D12 objects are free-threaded; the slots are made by one thread,
// once.
unsafe impl Send for Slots {}

/// Slots kept for later ([`Slots`]) and not made yet.
static KEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Slots {
    pub(super) fn new(ops: Vec<(usize, u32, u64, u32)>, between: ID3D12Resource, parts: usize) -> Slots {
        KEPT.fetch_add(1, Ordering::AcqRel);
        Slots { ops, between, parts }
    }

    /// Makes them: before the submission's lists go to the queue. (11,000
    /// slots a frame in a street, two descriptors each: on several threads, a
    /// slot always on the same one, in the steps' order, as `card_steps`
    /// made them.)
    pub(super) fn write(self) {
        let _making = crate::timeline::span("sending: the slots steps on the card fill (VICTORY_OFF_LINE)");
        let began = std::time::Instant::now();
        let Slots { ops, between, parts } = &self;
        crate::land::each_under(*parts, &|part| {
            for &(heap, index, gpu, len) in ops {
                if index as usize / 4 % parts == part {
                    // (A heap that is gone: nothing can read the slot.)
                    crate::descriptor::constant_slot(heap, index, between, gpu, len);
                }
            }
        });
        STATS[3].fetch_add(1, Ordering::Relaxed);
        STATS[4].fetch_add(ops.len() as u64, Ordering::Relaxed);
        STATS[5].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        KEPT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Before a submission makes its fills' slots at once: those kept by
/// submissions before it are made first (they are with the send thread,
/// handed over under the submission lock this one holds now).
pub(super) fn slots_kept_written() {
    if KEPT.load(Ordering::Acquire) == 0 {
        return;
    }
    STATS[6].fetch_add(1, Ordering::Relaxed);
    sender::drain();
}

/// Since the last frame-rate line: of [`Heaps::wait`], rounds waited for by
/// whoever sent, nanoseconds of that waiting, nanoseconds making the slots
/// that waited for textures; of [`Slots::write`], submissions, slots and
/// nanoseconds; drains of [`slots_kept_written`].
static STATS: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// For the frame-rate line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [rounds, waited, made, kept, slots, slots_ns, drains] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed) as f64);
    let frames = frames.max(1.0);
    if rounds > 0.0 || split() {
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
    if kept > 0.0 || off_line() {
        tracing::info!(
            "slots of steps done on the card made by the thread that sends them, per frame: {:.1} submissions, {:.0} slots, {:.2} ms; \
             {:.1} waits for them by a submission that made its own (VICTORY_OFF_LINE is {})",
            kept / frames,
            slots / frames,
            slots_ns / 1e6 / frames,
            drains / frames,
            if off_line() { "on" } else { "off" },
        );
    }
    // (The count since the start, taken as a difference.)
    static PRESENTS_SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let made = sender::presents_made();
    let presents = made.saturating_sub(PRESENTS_SEEN.swap(made, Ordering::Relaxed)) as f64;
    if presents > 0.0 || sender::present_off_line() {
        tracing::info!(
            "presents made by the thread that sends submissions, per frame: {:.2} (VICTORY_PRESENT_OFF_LINE is {})",
            presents / frames,
            if sender::present_off_line() { "on" } else { "off" },
        );
    }
}
