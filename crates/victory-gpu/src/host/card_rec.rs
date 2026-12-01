//! The lists of ours around a submission, for copies in the card's memory,
//! recorded by the send thread (`VICTORY_CARD_RECORD_SEND=1`; off by default;
//! with `VICTORY_AB` naming it, on and off while the title runs; only with
//! `VICTORY_SEND_THREAD` on, [`sender`]).
//!
//! `Host::card_before` recorded two lists on the submitting thread: the sync
//! list (the sends of what changed on the copies' CPU side and the hash
//! passes behind them), put on the queue at once, and the compare that
//! follows the submission's lists. El1xr moved both recordings to the thread
//! that sends (kylepelham/El1xr fe16a09238, `host_card_rec.rs`; its notes:
//! "card_before 2.13 -> 0.57" ms a frame, the preparing 0.98 ms shorter, 0.8
//! fps more). As there, everything the lists record is fixed when the plan is
//! made and held in a [`SyncList`] or a [`CheckList`]: the copies, their card
//! sides as the plan found them, the ranges, the runs, the result slots, the
//! memory the sends come from. The same functions record with the switch on
//! and off; off, they record at once, where the lists were recorded before.
//!
//! What stays on the submitting thread: the taking of the changed ranges
//! (`crate::shadow::card_dirty`) and of their bytes (`send::take`), the
//! numbering of the sends ([`QUEUE_ORDER`]), the result slots, the twins
//! made, and `lazy`'s choices (its `hold_back` of the hash passes' pieces,
//! whose state moves with every plan, so it is asked in plan order).
//!
//! Order:
//! 1. The sync list is a job of its own ([`sender::send_card`]), handed over
//!    where it went to the queue before and under the same locks, so it goes
//!    ahead of the submission's [`sender::Lists`] and of everything handed
//!    over later. Every other use of the queue drains first. The relay's
//!    fetch takes [`QUEUE_ORDER`] (count N) and then drains: sends 1..N are on
//!    the queue ahead of it, and a later send is numbered only once the fetch
//!    let go of the lock, behind its `ExecuteCommandLists`.
//! 2. The compare's list is among the submission's calls already (a list is
//!    the same object before and after it is recorded); [`sender::Lists`]
//!    records it before its first call. A waited submission records it on
//!    the submitting thread before its lists go.
//! 3. The lists are the plan's own (taken from `CardWork`'s pools, given back
//!    by `Host::card_done` after the plan's fence): no reset races a
//!    recording. `VICTORY_CARD_INDIRECT`'s record buffers are per list, under
//!    a lock of their own; the thread takes no other lock of ours, so a
//!    drain holding any cannot wait for it in a circle.
//! 4. `send::Own`'s memory is the job's until the list is recorded, then
//!    goes where `Host::card_done` finds it (after the plan's fence, which is
//!    signalled behind the job).
//! 5. A sync list that cannot be recorded ends the run with the same text as
//!    before; a compare that cannot be recorded first signals its
//!    submission's reserved fence value.
//!
//! Not with `upcheck` on (its looks are recorded into the sync list and read
//! by the plan): the lists are recorded at once then.
//!
//! Not run in the title: compare `card_before` on the preparing line and the
//! send thread's waits with `VICTORY_AB=23,VICTORY_CARD_RECORD_SEND`.

use super::*;
use crate::shadow::{CardSpan, Shadow};
use std::sync::Arc;

/// Whether a plan's lists are recorded by the send thread.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_CARD_RECORD_SEND")
}

/// The host to hand a plan's recordings to, if they go to the send thread
/// now: the switch and the thread on, `this` the host the thread sends for,
/// and no `upcheck`.
pub(super) fn handed(this: &Host) -> Option<&'static Host> {
    if !on() || !sender::on() || upcheck::on() {
        return None;
    }
    host().filter(|global| std::ptr::eq(*global, this))
}

/// Since the last frame-rate line: sync lists handed to the thread, sync
/// lists recorded by the caller for want of the thread, compares recorded
/// behind their plan, nanoseconds of recording behind the plans.
static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A sync list was handed over ([`sender::send_card`]): to the thread, or
/// (`inline`) run by the caller.
pub(super) fn counted(inline: bool) {
    STATS[usize::from(inline)].fetch_add(1, Ordering::Relaxed);
}

/// Where a handed sync list leaves the memory its sends come from.
pub(super) type MemoryBack = Arc<Mutex<Option<send::Memory>>>;

/// The hash passes' runs over a copy's `ranges` just sent up (all of it if
/// `whole`), as `Host::card_before` made them: one per range, the next of
/// the same pieces folded in with `joins`, and with `joins` the same pieces
/// in fewer passes (`rehash_runs`).
/// `masked`: the ranges of the masked pages sent up with them
/// (`crate::masked`), whose pieces are hashed again as those of a range.
fn hash_runs(shadow: &Shadow, ranges: &[(usize, usize)], masked: &[(usize, usize)], whole: bool, joins: bool) -> Vec<CardSpan> {
    if whole {
        fold_runs(std::iter::once(shadow.card_run(0, usize::MAX)), joins)
    } else if joins && crate::shadow::card_dirty_shared() {
        // The same runs, without the pieces of a range in the last run's
        // one piece worked out again (`VICTORY_CARD_DIRTY_SHARED`).
        crate::shadow::joined_piece_runs(shadow.card_runs_folded(ranges.iter().chain(masked).copied()))
    } else {
        fold_runs(ranges.iter().chain(masked).map(|&(a, b)| shadow.card_run(a, b)), joins)
    }
}

/// [`hash_runs`]'s folding of the runs, in order.
fn fold_runs(each: impl Iterator<Item = CardSpan>, joins: bool) -> Vec<CardSpan> {
    // (In order: the next of the same piece, of the tens of thousands there
    // are, says nothing.)
    let mut runs: Vec<CardSpan> = Vec::new();
    for run in each {
        match runs.last_mut() {
            Some(last) if joins && (last.first, last.pieces) == (run.first, run.pieces) => last.to = last.to.max(run.to),
            _ => runs.push(run),
        }
    }
    // The same pieces in fewer passes (`rehash_runs`).
    if joins { crate::shadow::joined_piece_runs(runs) } else { runs }
}

/// Everything the sync list records.
pub(super) struct SyncList {
    /// The plan's own list (a second reference).
    list: Prelude,
    /// The copies whose CPU side changed, with the changed offsets.
    dirty: Vec<(Arc<Shadow>, crate::shadow::DirtyRanges)>,
    /// Per copy of `dirty`, its card sides as the plan found them: the CPU
    /// side, and the hashes of its pieces if it has them.
    sides: Vec<Option<(ID3D12Resource, Option<ID3D12Resource>)>>,
    /// Per copy: hashed whole (its hashes were made for this plan).
    whole: Vec<bool>,
    /// Per copy: its hash passes' runs if the plan fixed them (`lazy`).
    runs: Vec<Option<Vec<CardSpan>>>,
    joins: bool,
    /// `VICTORY_CARD_INDIRECT` when the plan was made.
    indirect: bool,
    own: Option<send::Own>,
    /// With the thread: where `own`'s memory goes once recorded.
    pub(super) memory_back: Option<MemoryBack>,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    differs: ID3D12Resource,
    table: Arc<Mutex<card_table::Tables>>,
}

// SAFETY: D3D12 objects (free-threaded), the copies held by their `Arc`s,
// and the memory of the sends with one owner; the list is the plan's own,
// recorded by one thread before it goes to the queue.
unsafe impl Send for SyncList {}

impl SyncList {
    /// Of a plan: reads what the list needs now. `whole`: the copies whose
    /// hashes were just made.
    pub(super) fn new(
        work: &CardWork,
        list: Prelude,
        dirty: Vec<(Arc<Shadow>, crate::shadow::DirtyRanges)>,
        whole: &[Arc<Shadow>],
        lazy_min: Option<u64>,
        own: Option<send::Own>,
    ) -> Self {
        let joins = rehash_runs() || own.is_some();
        let mut sides = Vec::with_capacity(dirty.len());
        let mut wholes = Vec::with_capacity(dirty.len());
        let mut runs = Vec::with_capacity(dirty.len());
        for (i, (shadow, ranges)) in dirty.iter().enumerate() {
            let masked = own.as_ref().map_or(&[][..], |own| own.masked_spans(i));
            let found = shadow.card_sides().map(|(staging, before, _)| (staging.clone(), before));
            let is_whole = whole.iter().any(|s| Arc::ptr_eq(s, shadow));
            // Pending pieces keep their hashes (`lazy`).
            let hashed = matches!(found, Some((_, Some(_))));
            runs.push(
                (hashed && lazy::taken(shadow, lazy_min) && !is_whole).then(|| lazy::hold_back(shadow, hash_runs(shadow, ranges, masked, false, joins))),
            );
            sides.push(found);
            wholes.push(is_whole);
        }
        Self {
            list,
            dirty,
            sides,
            whole: wholes,
            runs,
            joins,
            indirect: card_table::on(),
            own,
            memory_back: None,
            root: work.root.clone(),
            pso: work.pso.clone(),
            differs: work.differs.0.clone(),
            table: work.table.clone(),
        }
    }

    /// Records the list and closes it, with `upcheck`'s looks first if
    /// asked.
    ///
    /// # Safety
    /// The list's last run finished; live buffers, and the ranges lie in
    /// them.
    pub(super) unsafe fn record(&self, host: &Host, upcheck: bool) -> windows::core::Result<(ID3D12CommandList, Option<upcheck::Looks>)> {
        let (allocator, list) = &self.list;
        // SAFETY: the caller's.
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            // (`VICTORY_SEND_TAKE_BESIDE`: the CPU's copies into the sends'
            // memory run beside this recording, which names offsets; not where
            // the looks read the bytes.)
            if upcheck && let Some(own) = &self.own {
                own.settle();
            }
            let looks = if upcheck { upcheck::record(host, list, &self.dirty) } else { None };
            // Every copy first, then one barrier call, then every pass: a
            // wait between each copy and its pass had the card do them one
            // after the other.
            let mut sent = Vec::new();
            if let Some(own) = &self.own {
                own.record(
                    host,
                    list,
                    &self.dirty,
                    |shadow| looks.as_ref().is_some_and(|l| l.hold(shadow)),
                    |i| matches!(self.sides[i], Some((_, Some(_)))),
                );
            }
            for ((shadow, ranges), sides) in self.dirty.iter().zip(&self.sides) {
                let Some((staging, before)) = sides else {
                    continue;
                };
                if self.own.is_none() {
                    for &(a, b) in ranges.iter() {
                        list.CopyBufferRegion(&shadow.buffer, a as u64, staging, a as u64, (b - a) as u64);
                    }
                }
                let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                crate::shadow::CARD_STATS[1].fetch_add(ranges.len() as u64, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                if self.own.is_none() && before.is_some() && !ranges.is_empty() {
                    sent.push(transition(&shadow.buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE));
                }
            }
            if !sent.is_empty() {
                list.ResourceBarrier(&sent);
            }
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRootUnorderedAccessView(3, self.differs.GetGPUVirtualAddress());
            let mut passes = card_table::Passes::new(self.indirect);
            for (i, (shadow, ranges)) in self.dirty.iter().enumerate() {
                let Some((_, Some(before))) = &self.sides[i] else {
                    continue;
                };
                let size = shadow.card_hash_size();
                // No twin (it cost the card the copy's size again, 399 MB in
                // run 75): `before` holds a 128-bit hash of each 64 KiB
                // piece. The pieces just sent up are hashed again, all of
                // them the first time; the compare after the lists hashes
                // the declared pieces and flags those whose hash is another.
                passes.bind(list, &shadow.buffer, before);
                let made;
                let runs: &[CardSpan] = match &self.runs[i] {
                    Some(runs) => runs,
                    None => {
                        let masked = self.own.as_ref().map_or(&[][..], |own| own.masked_spans(i));
                        made = hash_runs(shadow, ranges, masked, self.whole[i], self.joins);
                        &made
                    }
                };
                CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                CARD_PASSES[1].fetch_add(runs.iter().map(|r| u64::from(r.pieces)).sum::<u64>(), Ordering::Relaxed);
                for run in runs {
                    passes.pass(list, run, size as u32, 0, 0);
                }
            }
            passes.finish(host, list, &self.root, &mut self.table.lock().unwrap_or_else(|e| e.into_inner()));
            // The bytes the list sends are all there before it can run
            // (`VICTORY_SEND_TAKE_BESIDE`).
            if let Some(own) = &self.own {
                let _settling = crate::timeline::span("copies in the card's memory: taken, waited for");
                own.settle();
            }
            list.Close()?;
            Ok((list.cast()?, looks))
        }
    }

    /// With `VICTORY_SEND_DMA` (`send::dma`): has the drawing queue wait for
    /// the copy engine's copies of the sends, ahead of the list.
    ///
    /// # Safety
    /// `queue` is the host's drawing queue, drained, and the list's
    /// `ExecuteCommandLists` comes next on it.
    pub(super) unsafe fn wait(&self, queue: &ID3D12CommandQueue) -> windows::core::Result<()> {
        match &self.own {
            // SAFETY: the caller's.
            Some(own) => unsafe { own.wait(queue) },
            None => Ok(()),
        }
    }

    /// The memory its sends come from, kept until its submission has run.
    pub(super) fn memory(self) -> Option<send::Memory> {
        self.own.map(send::Own::memory)
    }

    /// The thread's job (or the caller's, for want of the thread): records
    /// the list and puts it on the queue, behind every job handed over
    /// before it.
    pub(super) fn run(self, host: &Host) {
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        // SAFETY: the plan's own list, given back only after its submission
        // has run (`Host::card_done`), whose fence is signalled behind this;
        // the copies are held here and by the plan.
        let recorded = unsafe { self.record(host, false) };
        match recorded {
            // SAFETY: a closed list of ours; the queue is drained up to
            // here (this thread runs the jobs in order), so the wait for the
            // sends' copies (`VICTORY_SEND_DMA`) stands right ahead of it.
            Ok((list, _)) => unsafe {
                if let Err(e) = self.wait(&host.queue) {
                    fail(format_args!("the sends' copies could not be waited for ({e})"));
                }
                card_time::execute(&host.queue, card_time::SYNC, &[Some(list)])
            },
            Err(e) => fail(format_args!("host copies in the card's memory could not be brought up to date ({e})")),
        }
        #[cfg(feature = "diagnostics")]
        STATS[3].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if let Some(back) = self.memory_back.clone() {
            *back.lock().unwrap_or_else(|e| e.into_inner()) = self.memory();
        }
    }
}

/// Everything the compare's list records.
pub(super) struct CheckList {
    /// The plan's own list (a second reference).
    list: Prelude,
    /// Per range compared: its copy's card side, the hashes of its pieces,
    /// the bytes hashed, its pieces, its first result, the shader's
    /// `compare`.
    passes: Vec<(ID3D12Resource, ID3D12Resource, u32, CardSpan, u32, u32)>,
    /// `VICTORY_CARD_INDIRECT` when the plan was made.
    indirect: bool,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    differs: ID3D12Resource,
    table: Arc<Mutex<card_table::Tables>>,
    /// No range compared is of a copy opened in place: what the title's
    /// shaders wrote there went through the copies' own buffers
    /// ([`scoped`]).
    own_buffers: bool,
}

// SAFETY: as `SyncList`.
unsafe impl Send for CheckList {}

/// Whether the compare's first barrier names the buffers the compare reads
/// and writes (`VICTORY_SCOPED_CARD_BARRIERS=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs).
///
/// The compare's list begins with an unordered-access barrier on every
/// resource, a wait for every shader write before it: what the
/// submission's shaders wrote to the copies must be there when the compare
/// hashes them. With the switch it is one barrier per buffer the compare
/// touches instead: each copy's card side it reads, the hashes the sync
/// list's passes stored for it, and the results (`differs`). Every shader
/// write the compare depends on is to one of those, since the title's
/// shaders reach a copy only through its own buffer (by its views, or by
/// address through the views of `SLOT_MEMORY`): a list with a range of a
/// copy opened in place (`crate::inplace`, its placed buffers alias title
/// memory) keeps the barrier on everything, as does a list that would name
/// more than [`SCOPED_MOST`] buffers (a long list of barriers may cost what
/// the one wait does).
///
/// From stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0030
/// (`scoped-card-barriers`): there the barrier between the compare and
/// the fetch in the same list is on the results buffer alone; its first
/// barrier stays on everything ("the title may use dynamically indexed or
/// aliased UAVs"). This tree has no fetch in the compare's list, so the
/// barrier scoped here is the first one, on the reasoning above. Not
/// measured there or here; a driver may wait for everything at any
/// unordered-access barrier, so the card's time may not change. To check
/// in the title: the picture with `VICTORY_REFRESH_CHECK=1` and `upcheck`
/// (no piece the compare missed), and the card's time per frame
/// (`card_clock_line`) with `VICTORY_AB=23,VICTORY_SCOPED_CARD_BARRIERS`.
pub(super) fn scoped() -> bool {
    crate::asked!("VICTORY_SCOPED_CARD_BARRIERS")
}

/// The most buffers a scoped first barrier names ([`scoped`]).
const SCOPED_MOST: usize = 32;

/// Since the last frame-rate line: compare lists begun with barriers on
/// their own buffers, the barriers, lists that kept the barrier on
/// everything with the switch on.
static SCOPED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// An unordered-access barrier on `resource`, or on every resource.
fn uav_barrier(resource: Option<&ID3D12Resource>) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: a borrowed pointer, never released through the
                // barrier (`ManuallyDrop`); the caller holds the resource.
                pResource: std::mem::ManuallyDrop::new(resource.map(|r| unsafe { std::mem::transmute_copy(r) })),
            }),
        },
    }
}

/// The buffers a compare over `passes` (as [`CheckList`] keeps them) and
/// into `differs` reads and writes, each once; `None` if they are more than
/// `most`.
fn scoped_buffers<'a>(
    passes: impl IntoIterator<Item = (&'a ID3D12Resource, &'a ID3D12Resource)>,
    differs: &'a ID3D12Resource,
    most: usize,
) -> Option<Vec<&'a ID3D12Resource>> {
    let mut all: Vec<&ID3D12Resource> = vec![differs];
    for (now, hashes) in passes {
        for b in [now, hashes] {
            if !all.iter().any(|a| a.as_raw() == b.as_raw()) {
                if all.len() == most {
                    return None;
                }
                all.push(b);
            }
        }
    }
    Some(all)
}

/// The frame-rate line's (diagnostics), with the switch on or anything
/// counted.
#[cfg(feature = "diagnostics")]
fn scoped_line(frames: f64) {
    let [lists, barriers, everything] = std::array::from_fn(|i| SCOPED[i].swap(0, Ordering::Relaxed) as f64 / frames.max(1.0));
    if lists + everything == 0.0 {
        return;
    }
    tracing::info!(
        "compare lists per frame begun with barriers on their own buffers: {lists:.1}, {barriers:.0} barriers; {everything:.1} kept the \
         barrier on everything (a copy opened in place, or more than {SCOPED_MOST} buffers) (VICTORY_SCOPED_CARD_BARRIERS is {})",
        if scoped() { "on" } else { "off" },
    );
}

impl CheckList {
    /// Of a plan's `ranges` (`flown`: its submission is sent ahead with the
    /// relay, and its compare stores the hashes it makes).
    pub(super) fn new(work: &CardWork, list: Prelude, ranges: &[CardRange], flown: bool) -> Self {
        let mut passes = Vec::new();
        for r in ranges.iter().filter(|r| r.compared) {
            let (Some((_, Some(before), _)), size) = (r.shadow.card_sides(), r.shadow.card_hash_size()) else {
                continue;
            };
            // (What is only looked at keeps its hashes: what changed there
            // is the next declared range's to land. `lazy`'s keep what they
            // find: a piece left out keeps its old hashes, one compared
            // takes new ones.)
            let mode = if r.lazy || flown && !r.picked { 2 } else { 1 };
            passes.push((r.shadow.buffer.clone(), before, size as u32, r.span, r.at, mode));
        }
        Self {
            list,
            passes,
            indirect: card_table::on(),
            root: work.root.clone(),
            pso: work.pso.clone(),
            differs: work.differs.0.clone(),
            table: work.table.clone(),
            own_buffers: !ranges.iter().any(|r| r.compared && r.shadow.in_place()),
        }
    }

    /// The list, recorded or not (it is the same object).
    pub(super) fn list(&self) -> windows::core::Result<ID3D12CommandList> {
        self.list.1.cast()
    }

    /// Records the compare and closes it.
    ///
    /// # Safety
    /// The list's last run finished; live buffers.
    pub(super) unsafe fn recorded(&self, host: &Host) -> windows::core::Result<ID3D12CommandList> {
        let (allocator, list) = &self.list;
        // SAFETY: the caller's; the compare's own root signature.
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            // What the submission's shaders wrote, first: on every
            // resource, or (`scoped`) on the buffers the compare touches.
            let asked = scoped();
            let named = (asked && self.own_buffers)
                .then(|| scoped_buffers(self.passes.iter().map(|p| (&p.0, &p.1)), &self.differs, SCOPED_MOST))
                .flatten();
            match &named {
                Some(named) => {
                    let barriers: Vec<D3D12_RESOURCE_BARRIER> = named.iter().map(|b| uav_barrier(Some(b))).collect();
                    list.ResourceBarrier(&barriers);
                    SCOPED[0].fetch_add(1, Ordering::Relaxed);
                    SCOPED[1].fetch_add(barriers.len() as u64, Ordering::Relaxed);
                }
                None => {
                    list.ResourceBarrier(&[uav_barrier(None)]);
                    if asked {
                        SCOPED[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            list.SetComputeRootSignature(&self.root);
            list.SetPipelineState(&self.pso);
            list.SetComputeRootUnorderedAccessView(3, self.differs.GetGPUVirtualAddress());
            let mut passes = card_table::Passes::new(self.indirect);
            for (buffer, before, size, span, at, mode) in &self.passes {
                passes.bind(list, buffer, before);
                passes.pass(list, span, *size, *at, *mode);
                CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
            }
            passes.finish(host, list, &self.root, &mut self.table.lock().unwrap_or_else(|e| e.into_inner()));
            list.Close()?;
            list.cast()
        }
    }

    /// Records the compare behind its plan: on the send thread before its
    /// submission's calls, or before a waited submission's lists go.
    pub(super) fn record(&self, host: &Host) -> windows::core::Result<()> {
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        // SAFETY: the plan's own list, given back only after its submission
        // has run (`Host::card_done`), and not on the queue yet; the plan
        // holds the copies, and the buffers are held here.
        unsafe { self.recorded(host) }?;
        STATS[2].fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        STATS[3].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Ok(())
    }
}

/// The frame-rate line's (diagnostics), while the switch is on or anything
/// was recorded behind a plan.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    scoped_line(frames);
    let [handed, inline, compares, ns] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed));
    if handed + inline + compares == 0 && !on() {
        return;
    }
    let frames = frames.max(1.0);
    tracing::info!(
        "our lists for copies in the card's memory recorded behind their plans per frame: {:.1} sync lists by the send thread, {:.1} \
         by the submitting thread for want of it, {:.1} compares, {:.2} ms recording (VICTORY_CARD_RECORD_SEND is {}, \
         VICTORY_SEND_THREAD {})",
        handed as f64 / frames,
        inline as f64 / frames,
        compares as f64 / frames,
        ns as f64 / 1e6 / frames,
        if on() { "on" } else { "off" },
        if sender::on() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::fold_runs;
    use crate::shadow::CardSpan;

    fn spans(runs: &[(u32, u32, u32)]) -> Vec<CardSpan> {
        runs.iter().map(|&(first, pieces, to)| CardSpan { from: 0, to, first, pieces, skew: 0 }).collect()
    }

    fn of(runs: Vec<CardSpan>) -> Vec<(u32, u32, u32)> {
        runs.iter().map(|r| (r.first, r.pieces, r.to)).collect()
    }

    /// Without `joins` every range keeps its pass, as `card_before` recorded
    /// them; with it the same pieces go in runs that do not touch.
    #[test]
    fn runs_fold_only_with_joins() {
        let runs = [(0, 1, 10), (0, 1, 20), (1, 2, 30), (5, 1, 40)];
        assert_eq!(of(fold_runs(spans(&runs).into_iter(), false)), runs.to_vec());
        assert_eq!(of(fold_runs(spans(&runs).into_iter(), true)), vec![(0, 3, 30), (5, 1, 40)]);
    }

    /// Every piece of the runs given is in the runs folded, and no other.
    #[test]
    fn folding_keeps_the_pieces() {
        let runs = [(7, 2, 1), (3, 1, 2), (3, 1, 3), (8, 4, 4), (20, 1, 5), (0, 0, 6)];
        let pieces = |runs: &[CardSpan]| {
            let mut all: Vec<u32> = runs.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
            all.sort_unstable();
            all.dedup();
            all
        };
        for joins in [false, true] {
            assert_eq!(pieces(&fold_runs(spans(&runs).into_iter(), joins)), pieces(&spans(&runs)));
        }
    }
}
