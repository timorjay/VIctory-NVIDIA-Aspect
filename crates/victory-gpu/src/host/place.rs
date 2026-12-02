//! The title's buffer copies, done on the card at their place in the list
//! (`VICTORY_COPIES_IN_PLACE`, on by default; `0`: all at submission, on the
//! CPU, as before).
//!
//! A buffer copy was done in title memory when its list was submitted, before
//! any draw of the submission ran, and the host copies refreshed after it.
//! That is another order than the list's: draws ahead of the copy read what
//! it put; of two copies to the same bytes with a draw behind each, both
//! draws read the second; a source that a dispatch of the same submission
//! writes first was read as it was before it; and a destination the
//! submissions in the air still read changed under them (where its host copy
//! has one side only, `crate::shadow::card_all`).
//!
//! Now the list copies, in the destination's host copy: out of the source's
//! host copy where shaders write that one, else out of upload memory of the
//! list that takes the source's bytes when the list is submitted (a source
//! shaders never wrote is the title's CPU's, or a copy's put there earlier in
//! the submission). What is written there is a shader's write from then on:
//! the bytes are declared, and what the card made of them is put into title
//! memory before the title is told of the submission.
//!
//! Title memory takes the copy at submission as well, as it did: fills of
//! upload memory, textures and host copies that lie over the same bytes read
//! it there. The reference of the destination's host copy takes the same
//! bytes ([`Shadow::placed_copy`]), so what the landing finds is what the card
//! made of them afterwards (a counter copied to zero and counted up; a source
//! that a shader wrote in between), and nothing is sent up over it. Where
//! flights in the air may write the source or the destination this is left to
//! the landing: what they wrote is not in title memory yet, and what they
//! will put there must not stand over this copy's bytes. If a step of the
//! submission reads the destination on the CPU, it waits for them instead
//! ([`Placed::waits`]).
//!
//! Copies to memory that has no host copy yet are done as before: nothing on
//! the card has read or written it. So are those of more than 8 MiB out of
//! memory shaders do not write (streaming).

use super::*;
use crate::shadow::Shadow;

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPIES_IN_PLACE").is_none_or(|v| v != "0"))
}

/// The most bytes copied out of memory shaders do not write.
const MOST: usize = 8 << 20;

/// Since the last frame-rate line: copies at their place, their bytes, those
/// out of a host copy, and texture copies out of one.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Whether a constant buffer that reads only bytes a copy at its place wrote
/// earlier in the same list is read out of that copy's destination on the
/// card, at the draw's place ([`HostList::place_constant`];
/// `VICTORY_PLACED_SNAPSHOT=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs: what a recording records while it is
/// off is filled as before).
///
/// Before: such constants (a slot of a descriptor table, or a root constant
/// buffer that is not 256-byte aligned in its host copy) are a fill of the
/// list's upload memory at submission, out of title memory, which takes the
/// copy at submission too ([`Placed::prepare`]). So they read the copy as the
/// CPU made it there: its source as title memory held it at submission, not
/// as a dispatch ahead of it in the submission left it (the card's copy reads
/// that), and not what a dispatch between the copy and the draw wrote over
/// it. Where flights in the air may write the source or the destination,
/// title memory is not given the copy at submission at all, and the fill is
/// a step that reads the destination on the CPU: the submission waits for
/// those flights ([`Waits::ForReaders`]). With the steps done on the card
/// (`VICTORY_CARD_STEPS`) such a fill is taken to the card, in front of all
/// the lists, so ahead of the copy that stands before it in its list: the
/// plan refuses it, and a submission cannot be cut inside one list, so it
/// waits as well (`card_steps::placed_order`). The title's ring of constants
/// is written that way, one copy of a few hundred bytes a frame with the
/// draws behind it reading it (run n19: 40 to 60 ms stood until the flights
/// had landed).
///
/// Now: the list copies the bytes out of the destination's host copy, behind
/// a barrier for everything recorded before, into a buffer of its own, and
/// the constants are read there. That is what a root constant buffer that is
/// aligned in its host copy already reads (`draw::root_view` points it at the
/// host copy itself), and what D3D12's order says the draw sees. No step is
/// added: nothing is read on the CPU, so nothing waits for it, and the plan
/// of steps done on the card has no fill behind the copy to refuse. Taken
/// only where the last copy at its place in this recording that meets the
/// bytes wrote all of them, into one host copy; a buffer copy done on the CPU
/// over them, or a step of ours that may write anything, recorded since,
/// gives them back to the fill ([`Snapshots`]).
///
/// Beside the other switches: nothing is written on the CPU's side of a host
/// copy or in title memory (the copy's own `Shadow::placed_copy`, which waits
/// for the sends' copies, is as it was), so `VICTORY_SEND_FUSED`,
/// `VICTORY_SEND_DMA` and the send thread have nothing new to wait for: the
/// sends reach the card ahead of the lists, the copy after them, the read
/// after the copy. `VICTORY_CARD_MERGE`'s pass runs ahead of the lists too,
/// and keeps the copy's bytes off the card's side until the copy's place
/// (`merge::placed_writing`): the read is behind it. No step is done at
/// submission, so `VICTORY_ONE_JOIN` has nothing to join (the copy stays a
/// point where it joins). It is recorded into the title's list by the thread
/// that records it, as the copy is; `VICTORY_CARD_RECORD_SEND` records only
/// lists of ours on the send thread, and they stand ahead of the title's.
///
/// Ported from trustno1-coder/VIctory-NVIDIA af242dab (`place_constant`,
/// GPL-3.0), where it is on by default and turns `VICTORY_PLACED_ORDER` on
/// with it. It changes the bytes a draw reads where a dispatch wrote the
/// copy's source earlier in the submission, or its destination between the
/// copy and the draw (the card's bytes now, the CPU's before): to be checked
/// in the title (the opening and a crowded scene, captures against the switch
/// off, `VICTORY_REFRESH_CHECK=1`).
pub(super) fn snapshot() -> bool {
    crate::asked!("VICTORY_PLACED_SNAPSHOT")
}

/// Whether constants that read only bytes a copy at its place wrote in
/// another list, of this frame or the one before, are read out of that
/// copy's destination on the card at the draw's place as well
/// (`VICTORY_PLACED_SHARED=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs).
///
/// Before: [`snapshot`] looks only at copies of the draw's own recording. The
/// title records the copy that fills its ring of constants in one list and
/// the draws that read the ring in others, so their constants were fills of
/// upload memory at submission, out of title memory. The copy's source lies
/// in memory a view in a table declares written over 174 MB, so flights in
/// the air always may write it: title memory is not given the copy at
/// submission, the fill reads its destination on the CPU, the plan of steps
/// done on the card refuses ("a copy at its place waits for the flights"),
/// and once a frame the submitting thread waited 5 to 8 ms for every flight
/// to land, with the card idle behind it (runs of 2026-11-30: 1.0 settles a
/// frame, "title memory read" by "a fill of upload memory").
///
/// Now such constants are copied at the draw's place out of the
/// destination's host copy, behind a barrier for everything recorded before,
/// as a root constant buffer aligned in its host copy already reads them. The
/// card reads constants when it runs the draw, in the queue's order, so a
/// draw behind the copy sees the copy's bytes and one ahead of it what was
/// there before. The host copy is brought up to date with what the title's
/// CPU wrote around them first ([`Shadow::refresh`]). Not taken where this
/// recording did a buffer copy on the CPU over the bytes, or a step of ours
/// that may write anything, since it began ([`Snapshots`]); nor from copies
/// older than the frame before.
pub(super) fn shared() -> bool {
    crate::asked!("VICTORY_PLACED_SHARED")
}

/// Copies at their place recorded lately in any list, for [`shared`]:
/// `[dst, dst + len)`, the destination's host copy, and the frame it was
/// recorded in ([`crate::queue::presented`]).
type Recent = (usize, usize, std::sync::Arc<Shadow>, u64);
static RECENT: std::sync::RwLock<Vec<Recent>> = std::sync::RwLock::new(Vec::new());
/// The lowest and highest byte [`RECENT`] covers, so that constants
/// elsewhere (nearly all) take no lock.
static RECENT_SPAN: [std::sync::atomic::AtomicUsize; 2] =
    [std::sync::atomic::AtomicUsize::new(usize::MAX), std::sync::atomic::AtomicUsize::new(0)];
/// The most copies [`RECENT`] keeps (the oldest go first).
const RECENT_MOST: usize = 256;

/// Notes a copy at its place for [`shared`]; copies older than the frame
/// before go.
fn note_recent(dst: usize, len: usize, shadow: std::sync::Arc<Shadow>) {
    let frame = crate::queue::presented();
    let mut recent = RECENT.write().unwrap_or_else(|e| e.into_inner());
    recent.retain(|r| r.3 + 1 >= frame);
    if recent.len() >= RECENT_MOST {
        recent.remove(0);
    }
    recent.push((dst, dst + len, shadow, frame));
    let low = recent.iter().map(|r| r.0).min().unwrap_or(usize::MAX);
    let high = recent.iter().map(|r| r.1).max().unwrap_or(0);
    RECENT_SPAN[0].store(low, Ordering::Relaxed);
    RECENT_SPAN[1].store(high, Ordering::Relaxed);
}

/// The host copy a recent copy at its place wrote all of `[from, to)` into,
/// if the last one that meets it did ([`last_cover`]), of this frame or the
/// one before.
fn recent_cover(from: usize, to: usize) -> Option<std::sync::Arc<Shadow>> {
    if from < RECENT_SPAN[0].load(Ordering::Relaxed) || to > RECENT_SPAN[1].load(Ordering::Relaxed) {
        return None;
    }
    let frame = crate::queue::presented();
    let recent = RECENT.read().unwrap_or_else(|e| e.into_inner());
    recent_of(&recent, from, to, frame).cloned()
}

/// Of `recent` (in the order they were recorded, each with the frame it was
/// recorded in): what wrote `[from, to)` last, if that wrote all of it in
/// `frame` or the one before.
fn recent_of<T>(recent: &[(usize, usize, T, u64)], from: usize, to: usize, frame: u64) -> Option<&T> {
    let (a, b, by, at) = recent.iter().rev().find(|&&(a, b, _, _)| a < to && from < b)?;
    (*a <= from && to <= *b && *at + 1 >= frame).then_some(by)
}

/// Since the last frame line: constants read at a copy's place
/// ([`snapshot`]), their bytes, of them those behind a copy of another list
/// ([`shared`]), and reads of such a copy made earlier in the same list.
static SNAPSHOT_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The buffers constants are read into at a copy's place hold at least this
/// many bytes (one constant buffer of the most a view shows).
const SNAPSHOT_BUFFER: u64 = 64 << 10;

/// Whether the [`SNAPSHOT_BUFFER`]-sized buffers [`HostList::place_constant`]
/// reads constants into come from a pool of spares and go back to it once
/// their list was reset (`VICTORY_PLACED_POOL=1`; off by default; also by
/// `VICTORY_AB`: buffers taken while it is on go back, whatever it is then).
///
/// Before: each recording that read such constants made a buffer of its own
/// on the card (`Host::uav_buffer`: made not resident, then made resident and
/// waited for, on the title's recording thread) and let go of it at its
/// reset. Now one nothing else holds at the reset (the list's submissions
/// have all run) is a spare at once ([`placed_back`]). One a descriptor slot
/// still shows then (`HostHeap::keep_ref` after `constant_at`, or the slot's
/// old view retired behind the submissions running when it was written
/// again) is parked, and asked about again at later resets ([`placed_later`]):
/// a spare once nothing holds it, let go as before if still held after
/// [`WAIT_MS`]. So no buffer goes to another list while a slot may show it or
/// a submission may read it through one. A spare is in the common state: a
/// buffer decays to it when the submission that used it finishes, and its
/// first copy in the next list (at offset 0) promotes it as a new one's does.
/// Not with `VICTORY_SLOT_HOLDS=0` (slots then hold nothing to ask about).
///
/// Acts only where the constants are read at a copy's place at all
/// (`VICTORY_PLACED_SNAPSHOT`, `VICTORY_PLACED_SHARED`, both off by default).
/// Counted on the snapshot line (diagnostics): taken from the pool, made,
/// back at the reset, back later, let go.
///
/// Source: trustno1-coder/VIctory-NVIDIA PR #4319 by Lyrnc (b692d926a, the
/// placed constants' buffers from the card's scratch pool; 5cdf70517, the
/// ones a slot held at the reset parked until nothing does, `place::Waiting`):
/// on an RTX 5080 there every such buffer was still held at its list's reset,
/// 20,185-22,153 a run let go instead of reused. That tree's card scratch pool
/// (`uav_pool`) is not here; this pool is the placed constants' own.
pub(super) fn pooled() -> bool {
    static HOLDS: OnceLock<bool> = OnceLock::new();
    crate::asked!("VICTORY_PLACED_POOL")
        && *HOLDS.get_or_init(|| std::env::var_os("VICTORY_SLOT_HOLDS").is_none_or(|v| v != "0"))
}

/// Spare buffers of [`SNAPSHOT_BUFFER`] bytes ([`pooled`]): in the common
/// state, named by nothing.
static SPARE_SNAPSHOTS: Mutex<Vec<ID3D12Resource>> = Mutex::new(Vec::new());

/// The most spares kept (4 MiB of the card's memory); more are let go.
const SPARE_MOST: usize = 64;

/// How long a parked buffer may stay held before it is let go as before: a
/// slot that shows it so long is not one a draw writes again each frame.
const WAIT_MS: u64 = 10_000;

/// The most buffers parked at once; the oldest go past it.
const WAIT_MOST: usize = 4096;

/// How many parked buffers one look asks about ([`placed_later`]).
const WAIT_SCAN: usize = 64;

/// Diagnostics, since the last snapshot line ([`pooled`]): buffers taken
/// from the pool, made because it had none, back to it at their list's
/// reset, back later once nothing held them, let go (held past [`WAIT_MS`],
/// parked past [`WAIT_MOST`], or the pool full), and the milliseconds those
/// back later were parked.
#[cfg(feature = "diagnostics")]
static POOL_STATS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

#[cfg(feature = "diagnostics")]
fn pool_counted(at: usize, n: u64) {
    if n > 0 {
        POOL_STATS[at].fetch_add(n, Ordering::Relaxed);
    }
}

/// Things something else still held when they were given back, each with
/// when it was parked (ms), the oldest first.
pub(super) struct Waiting<T> {
    items: std::collections::VecDeque<(T, u64)>,
}

impl<T> Waiting<T> {
    pub(super) const fn new() -> Self {
        Waiting { items: std::collections::VecDeque::new() }
    }

    /// Parks `things` at `now`; those past `most` come back, the oldest
    /// first, to be let go.
    pub(super) fn park(&mut self, things: Vec<T>, now: u64, most: usize) -> Vec<T> {
        self.items.extend(things.into_iter().map(|t| (t, now)));
        let past = self.items.len().saturating_sub(most);
        self.items.drain(..past).map(|(t, _)| t).collect()
    }

    /// Asks about at most `scan` of them, the oldest first: those `held` no
    /// more come out first (with the milliseconds they were parked, summed);
    /// those held for `wait` ms or more come out second, to be let go; the
    /// others go to the back.
    pub(super) fn look(&mut self, now: u64, scan: usize, wait: u64, held: impl Fn(&T) -> bool) -> (Vec<T>, Vec<T>, u64) {
        let (mut free, mut gone, mut waited) = (Vec::new(), Vec::new(), 0);
        for _ in 0..scan.min(self.items.len()) {
            let Some((t, at)) = self.items.pop_front() else { break };
            if !held(&t) {
                waited += now.saturating_sub(at);
                free.push(t);
            } else if now.saturating_sub(at) >= wait {
                gone.push(t);
            } else {
                self.items.push_back((t, at));
            }
        }
        (free, gone, waited)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Buffers of placed constants something still held at their list's reset.
static PLACED_WAITING: Mutex<Waiting<ID3D12Resource>> = Mutex::new(Waiting::new());

/// A spare from the pool ([`pooled`]), if it has one.
fn spare_snapshot() -> Option<ID3D12Resource> {
    SPARE_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner()).pop()
}

/// `free` (named by nothing, in the common state) to the pool; what does not
/// fit is let go. Returns how many were let go.
fn to_spares(mut free: Vec<ID3D12Resource>) -> usize {
    if free.is_empty() {
        return 0;
    }
    let gone = {
        let mut spares = SPARE_SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner());
        let room = SPARE_MOST.saturating_sub(spares.len());
        let gone = free.split_off(room.min(free.len()));
        spares.append(&mut free);
        gone
    };
    let n = gone.len();
    // Let go outside the lock, behind the submissions running now.
    gone.into_iter().for_each(retire_resource);
    n
}

/// The buffers of placed constants of a list that was reset ([`pooled`];
/// every submission of the list has run, and the list holds none of them any
/// more): to the pool if nothing else holds them, else parked until nothing
/// does. The parked ones are asked about here too ([`placed_later`]).
pub(super) fn placed_back(done: Vec<ID3D12Resource>) {
    if !done.is_empty() {
        let (free, held): (Vec<_>, Vec<_>) = done.into_iter().partition(|b| references(b) == 1);
        let _back = free.len() as u64;
        let _full = to_spares(free) as u64;
        #[cfg(feature = "diagnostics")]
        {
            pool_counted(2, _back - _full);
            pool_counted(4, _full);
        }
        if !held.is_empty() {
            let gone = PLACED_WAITING.lock().unwrap_or_else(|e| e.into_inner()).park(held, now_ms(), WAIT_MOST);
            #[cfg(feature = "diagnostics")]
            pool_counted(4, gone.len() as u64);
            // Let go outside the lock.
            drop(gone);
        }
    }
    placed_later();
}

/// Parked buffers of placed constants ([`placed_back`]) that nothing else
/// holds any more go to the pool (a slot's old view is let go once the
/// submissions running when the slot was written again have finished, so
/// nothing reads it through one now); those held past [`WAIT_MS`] are let
/// go; at most [`WAIT_SCAN`] are asked about. Never waits for the lock.
fn placed_later() {
    let (free, gone, _waited) = {
        let Ok(mut waiting) = PLACED_WAITING.try_lock() else { return };
        if waiting.is_empty() {
            return;
        }
        waiting.look(now_ms(), WAIT_SCAN, WAIT_MS, |b| references(b) > 1)
    };
    let _later = free.len() as u64;
    let _full = to_spares(free) as u64;
    #[cfg(feature = "diagnostics")]
    {
        pool_counted(3, _later - _full);
        pool_counted(4, _full + gone.len() as u64);
        pool_counted(5, _waited);
    }
    drop(gone);
}

/// What a recording keeps for [`HostList::place_constant`]; emptied with the
/// list's other steps.
#[derive(Default)]
pub(super) struct Snapshots {
    /// What copies at their place wrote, in the list's order:
    /// `[dst, dst + len)` and the destination's host copy.
    written: Vec<(usize, usize, std::sync::Arc<Shadow>)>,
    /// The buffer constants are copied into: its bytes, the bytes used.
    buffer: Option<(ID3D12Resource, u64, u64)>,
    /// For [`shared`]: what buffer copies done on the CPU at submission
    /// write, recorded in this list so far, and whether a step of ours that
    /// may write anything was.
    given_back: Vec<(usize, usize)>,
    ran: bool,
    /// For [`shared`]: constants this list already copied behind another
    /// list's copy (`[src, end)`, the buffer and its address), read again by
    /// later draws while nothing of this list may have written them since.
    shared_made: Vec<(usize, usize, ID3D12Resource, u64)>,
    /// With [`pooled`]: the buffers this recording took or made, for the
    /// pool once the list is reset ([`Snapshots::take_pooled`], [`placed_back`]).
    pooled: Vec<ID3D12Resource>,
}

impl Snapshots {
    /// Emptied as a new one is, its list keeping the room `room` says
    /// (`VICTORY_DEFERRED_ROOM`, [`super::room`]).
    pub(super) fn emptied(&mut self, room: &mut super::room::Emptier) {
        let Snapshots { written, buffer, given_back, ran, shared_made, pooled } = self;
        room.empty(written);
        given_back.clear();
        shared_made.clear();
        // (Taken at the reset before this: [`Snapshots::take_pooled`].)
        pooled.clear();
        *buffer = None;
        *ran = false;
    }

    /// At the list's reset, before the rest is let go: the buffers for the
    /// pool ([`pooled`], [`placed_back`] once the list holds them no more).
    pub(super) fn take_pooled(&mut self) -> Vec<ID3D12Resource> {
        std::mem::take(&mut self.pooled)
    }

    /// A buffer copy done on the CPU at submission writes title memory
    /// `[at, at + len)`: a copy at its place is not the last to write it any
    /// more, and a fill reads it as before.
    pub(super) fn title_copy(&mut self, at: usize, len: usize) {
        if !self.written.is_empty() {
            forget_under(&mut self.written, at, at.saturating_add(len));
        }
        if shared() {
            self.given_back.push((at, at.saturating_add(len)));
            forget_made(&mut self.shared_made, at, at.saturating_add(len));
        }
    }

    /// A step of ours that may write any title memory was recorded.
    pub(super) fn title_run(&mut self) {
        self.written.clear();
        self.shared_made.clear();
        self.ran = true;
    }

    /// Something of this list may write title memory `[from, to)` on the
    /// card from here on (a copy at its place, a shader's declared write):
    /// constants copied before do not hold its bytes any more.
    pub(super) fn card_writes(&mut self, from: usize, to: usize) {
        forget_made(&mut self.shared_made, from, to);
    }

    /// Whether [`shared`] may read `[from, to)` behind a copy of another
    /// list: nothing of this list given it back.
    fn shared_free(&self, from: usize, to: usize) -> bool {
        !self.ran && !self.given_back.iter().any(|&(a, b)| a < to && from < b)
    }
}

/// Of the constants a list copied behind another list's copy, those that
/// meet `[from, to)` go.
fn forget_made(made: &mut Vec<(usize, usize, ID3D12Resource, u64)>, from: usize, to: usize) {
    if !made.is_empty() {
        made.retain(|&(a, b, _, _)| b <= from || to <= a);
    }
}

/// Of `written`, what meets `[from, to)` goes: all of it, however little
/// meets (a copy at its place is the last word on all of its bytes or on
/// none).
fn forget_under<T>(written: &mut Vec<(usize, usize, T)>, from: usize, to: usize) {
    written.retain(|&(a, b, _)| b <= from || to <= a);
}

/// Of `written` (ranges in the order they were written, each with what wrote
/// it): what wrote `[from, to)` last, if that wrote all of it. `None` if the
/// last one that meets it leaves some of it out, or none meets it.
fn last_cover<T>(written: &[(usize, usize, T)], from: usize, to: usize) -> Option<&T> {
    let (a, b, by) = written.iter().rev().find(|&&(a, b, _)| a < to && from < b)?;
    (*a <= from && to <= *b).then_some(by)
}

/// [`SNAPSHOT_STATS`] on a line of its own, at the frame line.
#[cfg(feature = "diagnostics")]
pub(super) fn snapshot_line(frames: f64) {
    let [taken, made, back, later, gone, waited] = std::array::from_fn(|i| POOL_STATS[i].swap(0, Ordering::Relaxed));
    if taken + made + back + later + gone > 0 {
        tracing::info!(
            "placed constants' buffers since the last line (VICTORY_PLACED_POOL is {}): {taken} reused from the pool, {made} made \
             (none spare); back to it {back} at their list's reset, {later} later once no slot showed them ({:.0} ms parked on \
             average); {gone} let go (held too long, too many parked, or the pool full)",
            if pooled() { "on" } else { "off" },
            waited as f64 / later.max(1) as f64,
        );
    }
    let [n, bytes, other, again] = std::array::from_fn(|i| SNAPSHOT_STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if n == 0.0 && again == 0.0 {
        return;
    }
    tracing::info!(
        "constants read at a copy's place in its list per frame (VICTORY_PLACED_SNAPSHOT): {n:.1}, {:.1} KB; \
         {other:.1} of them behind a copy of another list (VICTORY_PLACED_SHARED), and {again:.1} reads of such \
         a copy the list made before",
        bytes / 1e3
    );
}

/// What the CPU does at submission for a copy at its place in a list.
pub(super) struct Placed {
    pub(super) dst: usize,
    pub(super) src: usize,
    pub(super) len: usize,
    /// The destination's host copy.
    pub(super) shadow: std::sync::Arc<Shadow>,
    /// Upload memory the list copies from, to be given the source's bytes.
    from: Option<usize>,
}

impl Placed {
    /// Whether the source is taken on the CPU at submission (into upload
    /// memory of the list), not read out of a host copy on the card.
    pub(super) fn source_on_cpu(&self) -> bool {
        self.from.is_some()
    }

    /// Whether flights that write `written` are waited for.
    pub(super) fn waits(&self, written: &[(usize, usize)]) -> Waits {
        let source = touches(written, self.src, self.src + self.len);
        if source && self.from.is_some() {
            return Waits::Yes;
        }
        match source || touches(written, self.dst, self.dst + self.len) {
            true => Waits::ForReaders,
            false => Waits::No,
        }
    }

    /// At submission, in the order of the steps: the list's upload memory
    /// takes the source's bytes and, if `free` (no flight in the air may write
    /// source or destination), title memory at the destination does. Gives
    /// the bytes if it took them (always if `keep`: fills of [`forwards`]
    /// take them), and whether title memory holds them.
    pub(super) fn prepare(&self, free: bool, keep: bool) -> Option<(Vec<u8>, bool)> {
        if !free && self.from.is_none() && !keep {
            return None;
        }
        let mut bytes = vec![0u8; self.len];
        // (What is not there reads as zeros, as any copy's source.)
        copy_mapped(bytes.as_mut_ptr(), self.src as *const u8, self.len, false);
        if let Some(to) = self.from {
            // SAFETY: the list's own upload memory of that many bytes.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, self.len) };
        }
        if !free {
            return Some((bytes, false));
        }
        copy_mapped(self.dst as *mut u8, bytes.as_ptr(), self.len, true);
        crate::watch::wrote(self.dst, self.len);
        // Title memory that is not all there was left alone.
        let mut there = vec![0u8; self.len];
        let held = read_into(self.dst as *const u8, &mut there) && there == bytes;
        Some((bytes, held))
    }
}

/// Whether a copy waits for flights before its submission is prepared: not;
/// yes, as it takes a source on the CPU that they may write; or only if
/// another step of the submission reads its destination on the CPU.
pub(super) enum Waits {
    No,
    ForReaders,
    Yes,
}

/// Whether a step of `runs` reads one of `ranges` on the CPU (the fills of
/// `forwards` read a copy's bytes instead).
pub(super) fn read_by(runs: &[&HostList], mut ranges: Vec<(usize, usize)>, forwards: &Forwards) -> bool {
    join_ranges(&mut ranges, []);
    let title = reads_title();
    runs.iter().enumerate().any(|(n, list)| {
        let deferred = list.deferred();
        let steps = deferred.copies.iter().enumerate().map(|(i, step)| match step {
            &Step::Copy(_, src, len) => CpuRead::Range(src, src + len),
            // (Not a fill whose slot shows the host copy: `super::direct`.)
            &Step::Fill(_, src, len, _) if !deferred.direct.kept(i) && !forwards.has(n, i) => CpuRead::Range(src, src + len),
            Step::Texture(staging) => {
                let (at, len) = staging.memory();
                CpuRead::Range(at, at + len)
            }
            Step::Host(_, (from, to)) => CpuRead::Range(*from, *to),
            Step::Placed(p) => CpuRead::Placed {
                src: p.src,
                len: p.len,
                cpu: p.from.is_some(),
            },
            _ => CpuRead::Nothing,
        });
        reads(&ranges, steps, title)
    })
}

/// Whether every copy at its place counts as reading its source on the CPU
/// at submission, not only one whose source is taken for its list's upload
/// memory (`VICTORY_PLACED_READS_TITLE=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs): in [`read_by`], and in the
/// plan of steps on the card's `PLACED_WAITS` (`card_steps::small_fill`,
/// which `VICTORY_SMALL_FILL_ON_CARD` turns on too).
///
/// The hole ([`chains`], counted on the frame line "copies at their place
/// reading what an earlier copy at its place kept off title memory
/// writes"): a copy at its place that flights in the air may write is kept
/// off title memory at submission, and the submission waits only if a step
/// reads its destination on the CPU. A later copy at its place whose source
/// is that destination reads it on the card at its place, but if it is free
/// at its step (no flight writes its own source or destination, or those
/// that did have landed since the look) `Placed::prepare` also copies it
/// out of title memory into title memory, without the first copy's bytes,
/// for the CPU's steps and refreshes behind it. After a wait both copies
/// would be free and the second would copy the first's bytes. Now such a
/// copy is a read of the destination on the CPU, wherever it stands and
/// whatever its kind, so the submission waits for the flights as an exact
/// one does. What it costs: a wait where the second copy is ahead of the
/// first, or is not free and nothing reads its destination on the CPU.
pub(super) fn reads_title() -> bool {
    crate::asked!("VICTORY_PLACED_READS_TITLE")
}

/// What a step reads of title memory on the CPU at submission, as
/// [`read_by`] sees it.
#[derive(Clone, Copy, Debug)]
enum CpuRead {
    /// `[from, to)`.
    Range(usize, usize),
    /// A copy at its place's source; `cpu`: taken for its list's upload
    /// memory.
    Placed { src: usize, len: usize, cpu: bool },
    Nothing,
}

/// Whether one of `steps` reads one of `ranges` (in order, joined) on the
/// CPU; `title`: [`reads_title`].
fn reads(ranges: &[(usize, usize)], steps: impl IntoIterator<Item = CpuRead>, title: bool) -> bool {
    steps.into_iter().any(|step| match step {
        CpuRead::Range(from, to) => touches(ranges, from, to),
        CpuRead::Placed { src, len, cpu } => (cpu || title) && touches(ranges, src, src + len),
        CpuRead::Nothing => false,
    })
}

/// Whether fills of upload memory that read only bytes an earlier copy at its
/// place in the submission put take the bytes that copy took at submission
/// ([`forwards`]; `VICTORY_FORWARD_PLACED=1`, or the umbrella
/// `VICTORY_SWEEP_LOW=1`; off by default: out of title memory, as before;
/// with `VICTORY_AB` naming it, on and off while the title runs, read once a
/// submission).
///
/// Before: such a fill reads the copy's destination in title memory. Where
/// flights in the air may write the copy's source or destination, title
/// memory is not given the copy at submission ([`Placed::prepare`]), so the
/// fill waits for those flights (`blocked_by`: "a fill of upload memory";
/// with steps done on the card the plan refuses, `card_steps::PLACED_WAITS`,
/// and the submission waits all the same). Yet the copy stands over what
/// they write there, and what the fill read after the wait is the copy's
/// bytes. Now the fill takes those bytes from the copy at submission and
/// does not wait. A copy counts only where its bytes are known at
/// submission: its source is taken on the CPU, or no flight may write its
/// source (title memory there is what the wait would have found). A buffer
/// copy done on the CPU over the bytes, another copy at its place over
/// part of them, or a step of ours, between the copy and the fill, give
/// the fill back to title memory ([`Standing`]).
///
/// Ported from trustno1-coder/VIctory-NVIDIA#1786 (101Leafy, fce316bc,
/// GPL-3.0), where it was on by default on its author's branch ("two of the
/// three longest waits in one run"). Here a run of main logged 3.7 ms a frame
/// of the submitting thread waiting for flights over 0.91 waits for a fill of
/// upload memory, behind the plan's refusal "a copy at its place waits"; but
/// most copies at their place here are out of what shaders wrote, which
/// count only where no flight writes their source: the frame line's
/// [`forward_line`] says how many of the fills waited for could take a copy's
/// bytes. The bytes a fill takes are the ones it read after the wait.
pub(super) fn forward_on() -> bool {
    crate::asked!("VICTORY_FORWARD_PLACED") || crate::switch::sweep_low()
}

/// A fill that takes its bytes from a copy at its place: each by its list's
/// place in the submission and its own in the list; `at`, where in the copy
/// the fill's bytes begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Forward {
    pub(super) fill: (usize, usize),
    pub(super) copy: (usize, usize),
    pub(super) at: usize,
}

/// The fills of one submission that take a copy's bytes ([`forwards`]),
/// decided once for it so that the look at flights (`blocked_by`,
/// [`read_by`]), the plan of steps done on the card and the steps
/// themselves (`run_deferred`) agree. Empty with the switch off.
#[derive(Default)]
pub(super) struct Forwards {
    /// By fill, in order.
    fills: Vec<Forward>,
    /// The copies they take from, in order.
    copies: Vec<(usize, usize)>,
}

impl Forwards {
    pub(super) fn is_empty(&self) -> bool {
        self.fills.is_empty()
    }

    /// The fill at step `i` of the `n`th list, if it takes a copy's bytes.
    pub(super) fn of(&self, n: usize, i: usize) -> Option<&Forward> {
        self.fills.binary_search_by_key(&(n, i), |f| f.fill).ok().map(|k| &self.fills[k])
    }

    pub(super) fn has(&self, n: usize, i: usize) -> bool {
        !self.fills.is_empty() && self.of(n, i).is_some()
    }

    /// Whether the copy at step `i` of the `n`th list keeps its bytes for
    /// fills.
    pub(super) fn keeps(&self, n: usize, i: usize) -> bool {
        !self.copies.is_empty() && self.copies.binary_search(&(n, i)).is_ok()
    }
}

/// At a submission of `runs` with flights in the air, under the submission
/// lock and before anything looks at its steps: the fills that read only what
/// a copy at its place put in front of them, with no step between that
/// writes there, and whose copy's bytes are known at submission
/// ([`forward_on`]). Against everything flights may write (not only what
/// the look at them blocks on): what may write a copy's source here may
/// still be in the air when the steps are done.
pub(super) fn forwards(runs: &[&HostList]) -> Forwards {
    #[cfg(feature = "diagnostics")]
    count_chains(runs);
    if !on() || !forward_on() {
        return Forwards::default();
    }
    let written = {
        let line = line();
        if line.written.is_empty() {
            return Forwards::default();
        }
        line.written.clone()
    };
    let mut fills = Vec::new();
    walk(&written, runs, |fill, found| {
        if let Some((copy, at, true)) = found {
            fills.push(Forward { fill, copy, at });
        }
        false
    });
    let mut copies: Vec<(usize, usize)> = fills.iter().map(|f| f.copy).collect();
    copies.sort_unstable();
    copies.dedup();
    Forwards { fills, copies }
}

/// The fills of `runs` in the order of the steps, each with the copy at its
/// place whose bytes it reads alone, if one ([`Standing::fill`]); `each`
/// says to stop. Fills whose slot shows the host copy (`super::direct`) are
/// not done, and not given.
fn walk(
    written: &[(usize, usize)],
    runs: &[&HostList],
    mut each: impl FnMut((usize, usize), Option<((usize, usize), usize, bool)>) -> bool,
) {
    let mut standing = Standing::default();
    // (Most submissions have no copy at their place.)
    if !runs.iter().any(|l| l.deferred().copies.iter().any(|s| matches!(s, Step::Placed(_)))) {
        return;
    }
    for (n, list) in runs.iter().enumerate() {
        let deferred = list.deferred();
        for (i, step) in deferred.copies.iter().enumerate() {
            match step {
                &Step::Fill(_, src, len, _) if !deferred.direct.kept(i) => {
                    if each((n, i), standing.fill(src, len)) {
                        return;
                    }
                }
                &Step::Copy(dst, _, len) => standing.written(dst, len),
                Step::Placed(p) => {
                    let known = p.from.is_some() || !touches(written, p.src, p.src + p.len);
                    standing.copy((n, i), p.dst, p.len, known);
                }
                Step::Run(_) => standing.0.clear(),
                _ => {}
            }
        }
    }
}

/// Copies at their place whose bytes stand in title memory's place, in the
/// order of the steps: destination, its end, the copy, whether its bytes are
/// known at submission. They never overlap: a later write over one ends it.
#[derive(Default)]
struct Standing(Vec<(usize, usize, (usize, usize), bool)>);

impl Standing {
    /// Title memory `[dst, dst + len)` is written on the CPU at submission.
    fn written(&mut self, dst: usize, len: usize) {
        let end = dst.saturating_add(len);
        self.0.retain(|s| !(s.0 < end && dst < s.1));
    }

    /// `known`: its bytes are known at submission.
    fn copy(&mut self, copy: (usize, usize), dst: usize, len: usize, known: bool) {
        self.written(dst, len);
        if len > 0 {
            self.0.push((dst, dst + len, copy, known));
        }
    }

    /// The copy whose bytes are all that `[src, src + len)` reads, where in
    /// it they begin, and whether its bytes are known.
    fn fill(&self, src: usize, len: usize) -> Option<((usize, usize), usize, bool)> {
        let &(dst, _, copy, known) = self.0.iter().find(|s| len > 0 && s.0 <= src && src.saturating_add(len) <= s.1)?;
        Some((copy, src - dst, known))
    }
}

/// Since the last frame line: fills that took a copy's bytes ([`forwards`]);
/// of the fills waited for (`blocked_by`, counted), those that read only a
/// copy's bytes, known at submission (would take them with the switch), and
/// those of a copy whose source flights may write (would not); and all of
/// them.
#[cfg(feature = "diagnostics")]
pub(super) static FORWARD_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A fill (step `i` of the `n`th list) is waited for: whether it reads only
/// a copy's bytes, for the frame line, against what [`forwards`] looks at.
/// (A walk of the steps up to it, at a wait for flights only; not under the
/// line's lock.)
#[cfg(feature = "diagnostics")]
pub(super) fn waited_fill(runs: &[&HostList], n: usize, i: usize) {
    FORWARD_STATS[3].fetch_add(1, Ordering::Relaxed);
    let written = line().written.clone();
    walk(&written, runs, |fill, found| {
        if fill != (n, i) {
            return false;
        }
        match found {
            Some((_, _, true)) => FORWARD_STATS[1].fetch_add(1, Ordering::Relaxed),
            Some((_, _, false)) => FORWARD_STATS[2].fetch_add(1, Ordering::Relaxed),
            None => 0,
        };
        true
    });
}

/// Diagnostics, since the last frame line, with steps going to the card
/// (`card_steps::stage`, the relay's second stage) and without: what
/// [`chains`] counts, submission by submission ([`count_chains`]).
#[cfg(feature = "diagnostics")]
static CHAINS: [crate::striped::Striped; 6] = [const { crate::striped::Striped::new() }; 6];

/// Of a submission's copies at their place, in the order of its steps
/// (source, destination, bytes, whether title memory is kept off it at
/// submission: flights in the air may write its source or destination, so
/// `run_deferred` does not count it free): those whose source meets the
/// destination of an earlier kept one, those of them not kept themselves,
/// and the bytes of their sources under such destinations.
///
/// Such a copy, free at its step, copies its source out of title memory into
/// title memory (`Placed::prepare`) without the earlier copy's bytes, and a
/// step on the CPU or a refresh behind it reads that. The wait for flights
/// asks only about copies whose source is taken on the CPU for the list
/// ([`read_by`], and the plan of steps on the card's `PLACED_WAITS`), so
/// nothing waits for it, unless [`reads_title`].
#[cfg(any(test, feature = "diagnostics"))]
fn chains(copies: impl IntoIterator<Item = (usize, usize, usize, bool)>) -> (u64, u64, u64) {
    let mut kept: Vec<(usize, usize)> = Vec::new();
    let (mut n, mut free, mut bytes) = (0u64, 0u64, 0u64);
    for (src, dst, len, off) in copies {
        let end = src + len;
        let mut under: Vec<(usize, usize)> =
            kept.iter().filter(|r| r.0 < end && src < r.1).map(|r| (r.0.max(src), r.1.min(end))).collect();
        if !under.is_empty() {
            under.sort_unstable();
            // (Each byte once, where kept destinations overlap.)
            let (mut covered, mut at) = (0usize, 0usize);
            for (a, b) in under {
                let a = a.max(at);
                if b > a {
                    covered += b - a;
                }
                at = at.max(b);
            }
            n += 1;
            free += u64::from(!off);
            bytes += covered as u64;
        }
        if off && len > 0 {
            kept.push((dst, dst + len));
        }
    }
    (n, free, bytes)
}

/// [`chains`] of the copies at their place of `runs`, a submission with
/// flights in the air, into [`CHAINS`].
#[cfg(feature = "diagnostics")]
fn count_chains(runs: &[&HostList]) {
    if !on() {
        return;
    }
    let written = {
        let line = line();
        if line.written.is_empty() {
            return;
        }
        line.written.clone()
    };
    let mut copies = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::Placed(p) = step {
                let off = touches(&written, p.src, p.src + p.len) || touches(&written, p.dst, p.dst + p.len);
                copies.push((p.src, p.dst, p.len, off));
            }
        }
    }
    if copies.len() < 2 {
        return;
    }
    let (n, free, bytes) = chains(copies);
    if n > 0 {
        let at = if super::card_steps::stage() > 0 && relay_exact() { 0 } else { 3 };
        CHAINS[at].add(n);
        CHAINS[at + 1].add(free);
        CHAINS[at + 2].add(bytes);
    }
}

/// [`CHAINS`] on a line of its own, at the frame line.
#[cfg(feature = "diagnostics")]
fn chain_line(frames: f64) {
    let c: [f64; 6] = std::array::from_fn(|i| CHAINS[i].take() as f64 / frames);
    if c.iter().all(|&x| x == 0.0) {
        return;
    }
    tracing::info!(
        "copies at their place reading what an earlier copy at its place kept off title memory writes, per frame \
         (VICTORY_PLACED_READS_TITLE={}: waited for): with steps on the card {:.2}, {:.2} of them free (copied out of title \
         memory without the earlier copy's bytes), {:.2} KB; without {:.2}, {:.2} free, {:.2} KB",
        u8::from(reads_title()),
        c[0],
        c[1],
        c[2] / 1024.0,
        c[3],
        c[4],
        c[5] / 1024.0,
    );
}

/// [`FORWARD_STATS`] on a line of its own, at the frame line.
#[cfg(feature = "diagnostics")]
pub(super) fn forward_line(frames: f64) {
    chain_line(frames);
    let [took, known, flown, waited] = std::array::from_fn(|i| FORWARD_STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if took == 0.0 && waited == 0.0 {
        return;
    }
    tracing::info!(
        "fills of upload memory waited for per frame: {waited:.2}, of them {known:.2} read only a copy at its place whose \
         bytes are known (they take them with VICTORY_FORWARD_PLACED) and {flown:.2} only one whose source flights may \
         write; {took:.2} fills took a copy's bytes (VICTORY_FORWARD_PLACED={})",
        u8::from(forward_on())
    );
}

/// Everything recorded so far is done, and seen, before what follows.
///
/// # Safety
/// An open list.
unsafe fn wait_for_all(host: &Host, list: &ID3D12GraphicsCommandList) {
    #[cfg(feature = "diagnostics")]
    crate::barrier_census::add(crate::barrier_census::C::PlaceWaits, 1);
    static ENHANCED: OnceLock<bool> = OnceLock::new();
    let enhanced = *ENHANCED.get_or_init(|| {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: a feature structure of its size.
        let known = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut o).cast(),
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            )
        };
        known.is_ok() && o.EnhancedBarriersSupported.as_bool()
    });
    // SAFETY: the caller's.
    unsafe {
        if enhanced && let Ok(list) = list.cast::<ID3D12GraphicsCommandList7>() {
            let all = [D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_ALL,
                SyncAfter: D3D12_BARRIER_SYNC_ALL,
                AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            }];
            list.Barrier(&[D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 {
                    pGlobalBarriers: all.as_ptr(),
                },
            }]);
            return;
        }
        let alias = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: std::mem::ManuallyDrop::new(None),
                    pResourceAfter: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        let uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(None),
                }),
            },
        };
        list.ResourceBarrier(&[alias, uav]);
    }
}

/// After a copy at its place: its destination back to the common state, then
/// [`wait_for_all`].
///
/// The host copy starts the call in the common state (buffers decay to it
/// between `ExecuteCommandLists` calls), and the copy promoted it to
/// `COPY_DEST`. That is a write state: it holds to the end of the call, and a
/// buffer in a promoted write state is not promoted again. A root view of the
/// host copy later in the list (the indirect clamp, a batch) and a copy out of
/// it ([`HostList::place_constant`], a later copy at its place) used it in a
/// state it could not take: the debug layer's message 538, "COPY_DEST
/// (promoted from COMMON state) ... invalid for use as a root shader
/// resource", counted 369,094 times in one run on an RTX 5070
/// (another fork). Back in the common state, each later use
/// promotes it as the first one did.
///
/// Only the destination: the source of a copy out of another host copy is
/// left as the copy promoted it. Read states promoted within one call are
/// combined (`COPY_SOURCE` with a vertex or constant buffer's read before
/// it), so a barrier that names `COPY_SOURCE` as the state before does not
/// match what the buffer is in (message 527), and a read state takes further
/// reads by promotion anyway. Within one host copy the source side is given
/// back before the copy into it ([`HostList::place_copy`]).
///
/// Sources: trustno1-coder/VIctory-NVIDIA #4589 by gnostic-snakes (its second
/// commit 18438462: the destination only), another fork by
/// NotRexed, after TaynanGT by Taynan Piza (from Belobug
/// #425 by MamaLeVrai), and bymsec/victory-rx580 45d0008e
/// (`VICTORY_COPY_DEST_FIX` there). Always on: one transition a copy, each
/// copy already behind a full wait.
///
/// # Safety
/// An open list; a live buffer the list's last command copied into.
unsafe fn dest_back_to_common(host: &Host, list: &ID3D12GraphicsCommandList, buffer: &ID3D12Resource) {
    // SAFETY: the caller's.
    unsafe {
        list.ResourceBarrier(&[transition(buffer, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON)]);
        wait_for_all(host, list);
    }
}

/// The host copy of `[src, src + len)` if shaders write it: what it holds at
/// a place in a list is not what title memory holds at submission.
fn shaders_own(src: usize, len: usize) -> Option<std::sync::Arc<Shadow>> {
    crate::shadow::peek(src as u64, len as u64).filter(|s| s.written() && !s.in_place())
}

/// Whether [`HostList::read_back_stored`] is on: only with the structure
/// builder (`VICTORY_BVH_BUILDER=1`, [`crate::pipeline::builder_allowed`]),
/// and not with `VICTORY_STORED_READ_BACK=0`. Read once.
fn stored_read_back() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::pipeline::builder_allowed() && std::env::var_os("VICTORY_STORED_READ_BACK").is_none_or(|v| v != "0")
    })
}

impl HostList {
    /// A copy of `len` bytes at `src` to `dst` that [`HostList::place_copy`]
    /// did not do (the destination has no host copy), out of memory shaders
    /// store into by address ([`crate::memory::stored_copy`]): done on the
    /// card at this place of the list, out of the copy they store into, into
    /// a read-back buffer that goes into title memory once the list has run
    /// ([`HostList::defer_read_back`], as texture read-backs do). `false` if
    /// it is not such a copy, or the switch is off: it is done at submission,
    /// as before.
    ///
    /// Why: the structure builder stores a new structure's compacted size
    /// into a slot of a small buffer by address; the title copies each slot
    /// into a buffer of its own and reads that. Done at submission, the copy
    /// read title memory before the builder had stored there: the title took
    /// memory of another structure's size and copied the new one into it,
    /// over its neighbours, and ray traversal walked broken structures to the
    /// loop limit (a third of the copies in that fork's runs bvh-trace and
    /// bvh-trace-norelay; in bvh-read-watch-3 all 2,000 copies out of the
    /// slots' buffer, 8 bytes each, were done by the CPU at submission).
    ///
    /// Source: nightmarecatt/VIctory-NVIDIA 0dbb9054, a port of cgbj-fork
    /// 09ea9ed6. Only with `VICTORY_BVH_BUILDER=1` ([`stored_read_back`]);
    /// `VICTORY_STORED_READ_BACK=0` turns it off then. At most 64 KiB.
    pub(crate) fn read_back_stored(&self, dst: usize, src: usize, len: usize) -> bool {
        if !stored_read_back() || len > 64 << 10 {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        if crate::shadow::peek(dst as u64, len as u64).is_some_and(|s| !s.in_place()) {
            return false;
        }
        let Some(from) = crate::memory::stored_copy(src as u64, len as u64) else {
            return false;
        };
        let Some(buffer) = host.read_back_buffer(len as u64) else {
            return false;
        };
        // SAFETY: an open list; the copy's buffer lives in `crate::memory`
        // as long as the run, the read-back buffer as long as the list (it
        // is kept with the read-back); ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&buffer, 0, &from.buffer, from.offset(src as u64), len as u64);
        }
        self.defer_read_back(buffer, dst as *mut u8, [len, 1, len]);
        static DONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = DONE.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                n,
                dst = format_args!("{dst:#x}"),
                src = format_args!("{src:#x}"),
                len,
                "a copy out of memory shaders store into by address is read back after its list (VICTORY_STORED_READ_BACK=0: at submission)"
            );
        }
        true
    }

    /// Copies `len` bytes of title memory at `src` to `dst`, at this place of
    /// the list (see the file). `false` if it is to be done at submission.
    pub(crate) fn place_copy(&self, dst: usize, src: usize, len: usize) -> bool {
        if !on() {
            return false;
        }
        let Some(host) = host() else {
            return false;
        };
        let Some(to) = crate::shadow::peek(dst as u64, len as u64).filter(|s| !s.in_place()) else {
            return false;
        };
        let own = shaders_own(src, len);
        let scratch = match &own {
            Some(_) => None,
            None if len <= MOST => match self.scratch_at(len as u64) {
                Some(scratch) => Some(scratch),
                None => return false,
            },
            None => return false,
        };
        let at = to.offset(dst as u64);
        // What the title's CPU wrote around and under it so far goes first.
        to.refresh(self, dst as u64, len as u64);
        // SAFETY (both): an open list; live buffers (the list holds the
        // copies and its scratch memory), ranges inside them.
        unsafe { wait_for_all(host, &self.list) };
        match (&own, &scratch) {
            (Some(from), _) => {
                from.refresh(self, src as u64, len as u64);
                let offset = from.offset(src as u64);
                if from.buffer.as_raw() == to.buffer.as_raw() {
                    let Some(between) = self.between(host, len as u64) else {
                        return false;
                    };
                    unsafe {
                        self.list.CopyBufferRegion(&between, 0, &from.buffer, offset, len as u64);
                        // The host copy was promoted to a copy's source, a
                        // read state it keeps to the end of the call, and a
                        // read state is not promoted to a write state: back
                        // to common, so that the copy below can promote it
                        // to the destination ([`dest_back_to_common`]).
                        self.list.ResourceBarrier(&[
                            transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                            transition(&from.buffer, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON),
                        ]);
                        wait_for_all(host, &self.list);
                        self.list.CopyBufferRegion(&to.buffer, at, &between, 0, len as u64);
                    }
                } else {
                    unsafe { self.list.CopyBufferRegion(&to.buffer, at, &from.buffer, offset, len as u64) };
                }
                STATS[2].fetch_add(1, Ordering::Relaxed);
            }
            (None, Some((from, offset, _))) => unsafe {
                self.list.CopyBufferRegion(&to.buffer, at, from, *offset, len as u64);
            },
            (None, None) => return false,
        }
        // SAFETY: an open list; the live buffer copied into just above.
        unsafe { dest_back_to_common(host, &self.list, &to.buffer) };
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        to.gpu_writes(self, dst as u64, len as u64);
        if shared() {
            note_recent(dst, len, to.clone());
        }
        let mut deferred = self.deferred();
        if shared() {
            deferred.placed.card_writes(dst, dst + len);
        }
        if snapshot() {
            deferred.placed.written.push((dst, dst + len, to.clone()));
        }
        deferred.copies.push(Step::Placed(Placed {
            dst,
            src,
            len,
            shadow: to,
            from: scratch.map(|s| s.2 as usize),
        }));
        deferred.title_written(&self.refreshed_gen);
        self.changed_something();
        true
    }

    /// For a constant buffer of `len` bytes of title memory at `src`, with
    /// [`snapshot`]: if a copy at its place earlier in this recording wrote
    /// all of them last, a buffer that holds them as the card has them here
    /// (readable as constants), and their address on the card. `None`: they
    /// are filled at submission, as before.
    pub(crate) fn place_constant(&self, src: usize, len: usize) -> Option<(ID3D12Resource, u64)> {
        let (local, across) = (snapshot(), shared());
        if len == 0 || !on() || !(local || across) {
            return None;
        }
        let host = host()?;
        let end = src.checked_add(len)?;
        let room = (len as u64).next_multiple_of(256);
        let (from, ready, other) = {
            let mut deferred = self.deferred();
            let mine = if local { last_cover(&deferred.placed.written, src, end).cloned() } else { None };
            // Read again by a later draw of this list, nothing of it having
            // written them since: the same copy ([`Snapshots::card_writes`]).
            if mine.is_none()
                && across
                && let Some((_, _, buffer, gpu)) = deferred.placed.shared_made.iter().find(|m| m.0 == src && m.1 == end)
            {
                SNAPSHOT_STATS[3].fetch_add(1, Ordering::Relaxed);
                return Some((buffer.clone(), *gpu));
            }
            let (from, other) = match mine {
                Some(from) => (from, false),
                None if across && deferred.placed.shared_free(src, end) => (recent_cover(src, end)?, true),
                None => return None,
            };
            let (start, bytes) = from.span();
            if from.in_place() || (src as u64) < start || end as u64 > start + bytes {
                return None;
            }
            let ready = match &mut deferred.placed.buffer {
                Some((buffer, cap, used)) if *used + room <= *cap => {
                    let at = *used;
                    *used += room;
                    Some((buffer.clone(), at))
                }
                _ => None,
            };
            (from, ready, other)
        };
        if other {
            // What the title's CPU wrote around them goes first, and the
            // host copy's buffer lives as long as this list (the copy's own
            // step holds it only in its list).
            from.refresh(self, src as u64, len as u64);
            self.keep(&from.buffer);
            SNAPSHOT_STATS[2].fetch_add(1, Ordering::Relaxed);
        }
        let (buffer, at) = match ready {
            Some(ready) => ready,
            None => {
                let cap = room.max(SNAPSHOT_BUFFER);
                // A spare of the pool's size ([`pooled`]), else a new one.
                let pool = cap == SNAPSHOT_BUFFER && pooled();
                let buffer = match pool.then(spare_snapshot).flatten() {
                    Some(spare) => {
                        #[cfg(feature = "diagnostics")]
                        pool_counted(0, 1);
                        spare
                    }
                    None => {
                        let buffer = host.uav_buffer(cap)?;
                        name(&buffer, || "constants read at a copy's place".into());
                        #[cfg(feature = "diagnostics")]
                        if pool {
                            pool_counted(1, 1);
                        }
                        buffer
                    }
                };
                self.keep(&buffer);
                let mut deferred = self.deferred();
                if pool {
                    deferred.placed.pooled.push(buffer.clone());
                }
                deferred.placed.buffer = Some((buffer.clone(), cap, room));
                drop(deferred);
                (buffer, 0)
            }
        };
        SNAPSHOT_STATS[0].fetch_add(1, Ordering::Relaxed);
        SNAPSHOT_STATS[1].fetch_add(len as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        self.note_op(|| format!("constants of {len} bytes at {src:#x} read at a copy's place (VICTORY_PLACED_SNAPSHOT)"));
        let (read, dest) = (D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: an open list; the buffer is the list's until it is reset
        // (kept), `from` a live host copy (the copy's step holds it) that
        // holds `[src, end)`, and `at..at + len` lies in the buffer. The
        // buffer is promoted from the common state by its first copy, and
        // left readable after each.
        unsafe {
            if at > 0 {
                self.list.ResourceBarrier(&[transition(&buffer, read, dest)]);
            }
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&buffer, at, &from.buffer, from.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&buffer, dest, read)]);
            let gpu = buffer.GetGPUVirtualAddress() + at;
            if other {
                self.deferred().placed.shared_made.push((src, end, buffer.clone(), gpu));
            }
            Some((buffer, gpu))
        }
    }

    /// For a copy of `[src, src + len)` into a texture: a buffer (readable by
    /// copies) that holds what shaders wrote there, at this place of the list.
    /// `None` where shaders do not write it.
    pub(crate) fn place_source(&self, src: usize, len: usize) -> Option<ID3D12Resource> {
        if !on() {
            return None;
        }
        let host = host()?;
        let from = shaders_own(src, len)?;
        let between = self.between(host, len as u64)?;
        from.refresh(self, src as u64, len as u64);
        STATS[3].fetch_add(1, Ordering::Relaxed);
        // SAFETY: an open list; live buffers, ranges inside them.
        unsafe {
            wait_for_all(host, &self.list);
            self.list.CopyBufferRegion(&between, 0, &from.buffer, from.offset(src as u64), len as u64);
            self.list.ResourceBarrier(&[transition(&between, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            wait_for_all(host, &self.list);
        }
        Some(between)
    }

    /// A buffer on the card for this recording alone.
    fn between(&self, host: &Host, len: u64) -> Option<ID3D12Resource> {
        let buffer = host.uav_buffer(len.next_multiple_of(1 << 16))?;
        name(&buffer, || "bytes between copies".into());
        self.keep(&buffer);
        Some(buffer)
    }
}

#[cfg(test)]
mod tests {
    /// [`super::chains`]: a copy at its place reading what an earlier one
    /// kept off title memory writes is counted, free or not, with the bytes
    /// under such destinations once each; one ahead of the kept copy is not.
    #[test]
    fn copies_reading_a_kept_copy_are_counted() {
        use super::chains;
        // (source, destination, bytes, kept off title memory)
        assert_eq!(chains([(38, 0, 4, true), (0, 26, 6, false)]), (1, 1, 4));
        assert_eq!(chains([(0, 26, 6, false), (38, 0, 4, true)]), (0, 0, 0));
        assert_eq!(chains([(38, 0, 4, false), (0, 26, 6, false)]), (0, 0, 0));
        assert_eq!(chains([(100, 0, 8, true), (100, 4, 8, true), (2, 50, 20, true)]), (1, 0, 10));
        assert_eq!(chains([(38, 0, 4, true), (4, 26, 6, false)]), (0, 0, 0));
    }

    /// [`super::reads_title`] in [`super::read_by`]'s look: the shape the
    /// random walk of the steps on the card found, without them. A copy at
    /// its place kept off title memory (38..42 -> 0..4: its destination is
    /// what the look is asked about), a free copy behind it out of 0..6 into
    /// 26..32, a fill on the CPU of 26..33. Off, as before: nothing reads
    /// 0..4 on the CPU, no wait (and the fill reads the second copy made
    /// without the first's bytes). On: the second copy reads it, the
    /// submission waits.
    #[test]
    fn a_copy_at_its_place_reading_a_kept_one_waits_with_the_switch() {
        use super::{CpuRead, reads};
        let kept = [(0, 4)];
        let steps = [
            CpuRead::Placed { src: 38, len: 4, cpu: false },
            CpuRead::Placed { src: 0, len: 6, cpu: false },
            CpuRead::Range(26, 33),
            CpuRead::Nothing,
        ];
        assert!(!reads(&kept, steps, false));
        assert!(reads(&kept, steps, true));
        // Its source taken on the CPU for its list: a read either way.
        let taken = [CpuRead::Placed { src: 0, len: 6, cpu: true }];
        assert!(reads(&kept, taken, false) && reads(&kept, taken, true));
        // A copy out of elsewhere, and a step on the CPU that reads it.
        assert!(!reads(&kept, [CpuRead::Placed { src: 4, len: 6, cpu: false }], true));
        assert!(reads(&kept, [CpuRead::Range(3, 9)], false));
    }

    /// [`super::pooled`]: parked things come out once nothing holds them, the
    /// oldest first; one held past the wait comes out to be let go; the others
    /// go to the back, so each look asks about others. (trustno1-coder/VIctory-NVIDIA
    /// PR #4319, 5cdf70517.)
    #[test]
    fn parked_things_come_back_once_nothing_holds_them() {
        use super::Waiting;
        let mut waiting: Waiting<u32> = Waiting::new();
        assert!(waiting.park(vec![1, 2, 3], 0, 8).is_empty());
        // Held: 1 and 3. Two asked about: 2 comes out, 1 goes to the back.
        let (free, gone, waited) = waiting.look(100, 2, 10_000, |t| *t != 2);
        assert_eq!((free, gone, waited), (vec![2], vec![], 100));
        assert_eq!(waiting.len(), 2);
        // The next look starts at 3, then 1; nothing let go yet.
        let (free, gone, _) = waiting.look(200, 1, 10_000, |_| true);
        assert!(free.is_empty() && gone.is_empty());
        // 3 is let go: nothing holds it now; 1 is still held, past the wait: let go.
        let (free, gone, waited) = waiting.look(10_000, 8, 10_000, |t| *t == 1);
        assert_eq!((free, gone, waited), (vec![3], vec![1], 10_000));
        assert_eq!(waiting.len(), 0);
        assert!(waiting.is_empty());
    }

    /// No more than the most are parked: the oldest go first.
    #[test]
    fn parking_past_the_most_lets_the_oldest_go() {
        use super::Waiting;
        let mut waiting: Waiting<u32> = Waiting::new();
        assert!(waiting.park(vec![1, 2], 0, 3).is_empty());
        assert_eq!(waiting.park(vec![3, 4, 5], 1, 3), vec![1, 2]);
        assert_eq!(waiting.len(), 3);
        let (free, _, waited) = waiting.look(2, 8, 10_000, |_| false);
        assert_eq!((free, waited), (vec![3, 4, 5], 3));
    }

    /// Copies of other lists count only where the last one that meets the
    /// constants wrote all of them, in this frame or the one before
    /// ([`super::shared`]).
    #[test]
    fn constants_are_read_behind_another_lists_copy_only_while_it_is_recent() {
        let recent = [(1000, 1512, 'a', 7), (2000, 2256, 'b', 9), (1256, 1512, 'c', 9)];
        let cover = |from, to, frame| super::recent_of(&recent, from, to, frame).copied();
        assert_eq!(cover(1300, 1400, 9), Some('c'));
        assert_eq!(cover(1300, 1400, 10), Some('c'), "the frame before");
        assert_eq!(cover(1300, 1400, 11), None, "older");
        assert_eq!(cover(1000, 1256, 8), Some('a'));
        assert_eq!(cover(1000, 1256, 9), None, "two frames old");
        assert_eq!(cover(1000, 1512, 9), None, "the last one leaves some of it out");
        assert_eq!(cover(1990, 2010, 9), None);
        assert!(super::recent_of::<()>(&[], 0, 1, 0).is_none());
    }

    /// The last copy that meets a range is the one that counts, and only if
    /// it wrote all of it ([`super::snapshot`]).
    #[test]
    fn constants_are_read_at_a_copy_only_where_it_wrote_them_last() {
        let written = [(1000, 1512, 'a'), (2000, 2256, 'b'), (1256, 1512, 'c')];
        let cover = |from, to| super::last_cover(&written, from, to).copied();
        assert_eq!(cover(1000, 1256), Some('a'));
        // A later copy over part of the first.
        assert_eq!(cover(1256, 1512), Some('c'));
        assert_eq!(cover(1300, 1400), Some('c'));
        assert_eq!(cover(1000, 1512), None, "the last one leaves some of it out");
        assert_eq!(cover(2000, 2256), Some('b'));
        assert_eq!(cover(1990, 2010), None);
        assert_eq!(cover(2256, 2300), None, "none meets it");
        assert_eq!(cover(0, 1000), None);
        assert!(super::last_cover::<()>(&[], 0, 1).is_none());
        // A copy on the CPU over a byte of the second takes it away; the
        // others are kept (and read through).
        let mut left = written.to_vec();
        super::forget_under(&mut left, 2255, 2260);
        assert_eq!(left, [(1000, 1512, 'a'), (1256, 1512, 'c')]);
        super::forget_under(&mut left, 1512, 2000);
        assert_eq!(left.len(), 2, "next to them, not over them");
        super::forget_under(&mut left, 1300, 1301);
        assert_eq!(super::last_cover(&left, 1300, 1400), None, "both go");
    }

    /// A fill takes a copy's bytes only if all it reads is that copy's, and
    /// nothing wrote over them in between ([`super::forwards`]; the test of
    /// trustno1-coder/VIctory-NVIDIA#1786, with the copies whose source
    /// flights may write kept and told apart for the frame line).
    #[test]
    fn fills_take_the_bytes_of_the_copy_in_front() {
        use super::Standing;
        let found = |s: &Standing, src, len| s.fill(src, len);
        let mut s = Standing::default();
        assert_eq!(found(&s, 2000, 8), None);
        s.copy((0, 1), 2000, 64, true);
        assert_eq!(found(&s, 2000, 64), Some(((0, 1), 0, true)));
        assert_eq!(found(&s, 2032, 16), Some(((0, 1), 32, true)));
        assert_eq!(found(&s, 2032, 64), None, "past its end");
        assert_eq!(found(&s, 1990, 16), None, "ahead of it");
        assert_eq!(found(&s, 2000, 0), None, "nothing read");
        // A later copy over part of it: the bytes there are its, and the
        // first one's stand no more.
        s.copy((1, 0), 2040, 8, true);
        assert_eq!(found(&s, 2000, 8), None);
        assert_eq!(found(&s, 2040, 8), Some(((1, 0), 0, true)));
        // One whose source flights may write: found, but not known.
        s.copy((1, 1), 2040, 8, false);
        assert_eq!(found(&s, 2040, 8), Some(((1, 1), 0, false)));
        // A buffer copy on the CPU over one byte of it.
        s.copy((1, 2), 3000, 16, true);
        s.written(3008, 1);
        assert_eq!(found(&s, 3000, 4), None);
        assert_eq!(found(&s, 2040, 8), Some(((1, 1), 0, false)), "elsewhere, kept");
    }

    /// The fills of a submission that take a copy's bytes are looked up by
    /// their place, the copies they take from too.
    #[test]
    fn forwards_are_found_by_place() {
        use super::{Forward, Forwards};
        let f = |fill, copy, at| Forward { fill, copy, at };
        let forwards = Forwards {
            fills: vec![f((0, 3), (0, 1), 0), f((0, 9), (0, 1), 64), f((2, 0), (1, 4), 8)],
            copies: vec![(0, 1), (1, 4)],
        };
        assert_eq!(forwards.of(0, 9), Some(&f((0, 9), (0, 1), 64)));
        assert!(forwards.has(2, 0) && !forwards.has(0, 1) && !forwards.has(1, 4));
        assert!(forwards.keeps(0, 1) && forwards.keeps(1, 4) && !forwards.keeps(0, 3));
        let none = Forwards::default();
        assert!(none.is_empty() && !none.has(0, 3) && !none.keeps(0, 1));
    }

    /// What copies with two sides cost to make (ignored: a measurement for
    /// `VICTORY_CARD_ALL`): buffers of 64 KiB on the card and in the PC's
    /// memory.
    #[test]
    #[ignore]
    fn small_buffers_cost() {
        let Some(host) = super::host() else {
            return;
        };
        const N: usize = 1000;
        let used = || host.video_memory().map_or(0, |m| m[1] >> 20);
        let before = used();
        let t = std::time::Instant::now();
        let card: Vec<_> = (0..N).map(|_| host.uav_buffer(1 << 16)).collect();
        let card_us = t.elapsed().as_micros() as f64 / N as f64;
        let after = used();
        let t = std::time::Instant::now();
        let pc: Vec<_> = (0..N).map(|_| host.shared_buffer(1 << 16)).collect();
        let pc_us = t.elapsed().as_micros() as f64 / N as f64;
        println!(
            "{N} buffers of 64 KiB: on the card {card_us:.0} us each, {} MB of its memory; in the PC's memory {pc_us:.0} us each",
            after.saturating_sub(before)
        );
        drop((card, pc));
    }
}
