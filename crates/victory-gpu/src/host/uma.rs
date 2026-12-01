//! Constant buffers read by the card in the title's own pages
//! (`VICTORY_UMA=1` with `VICTORY_UMA_POOL=1`; off by default), ported by
//! hand from stellarr-studio/kelvaroq patch 0063 (`host/uma.rs`
//! `bind_constants`, GPL-3.0-or-later).
//!
//! What it replaces. A constant buffer of a descriptor table is a fill
//! (`Step::Fill` with a slot of its own, `crate::draw`): at submission the
//! CPU copies its bytes out of title memory into the list's upload memory,
//! which the slot shows. The title's ring of constants lies in its heap of
//! view memory, and the opening fills some 7,500 of them a frame
//! (`card_steps`).
//!
//! What is done instead, where the bytes lie in one run of a committed slab
//! (`crate::inplace::pool::resolve_memo`, asked again at every submission: the
//! title may map other pages at the address after the list was recorded):
//! the slot is made to show the slab's buffer at the offset the address
//! shows now, as `card_steps` points such a slot at a buffer of its own
//! (the slot is the fill's alone, such descriptors are volatile, the lists
//! that name it have not gone to the card), and nothing is copied. The card
//! then reads the bytes when it runs the draw, not when the submission was
//! prepared. For the title's own CPU that is as on the console. For ours,
//! three things keep the bytes the card reads the ones the CPU's fill would
//! have taken:
//! - a write of ours into title memory behind the fill in the same
//!   submission (a title buffer copy done on the CPU, a copy at its place, a
//!   step that may write anything) first does the fill on the CPU from the
//!   bytes as they are before it, and points the slot back at the upload
//!   memory ([`Fills::writing`]);
//! - such a write in a later submission first waits until the card has run
//!   the submissions that read those bytes in place (our fence; [`in_air`]);
//! - a fill whose bytes flights in the air may write is still a step of the
//!   submission, so the wait for those flights before the submission is
//!   prepared (`blocked_by`) is as before; a fill `card_steps` takes is left
//!   to it.
//!
//! A list submitted again without a reset asks again: a slot that showed a
//! slab and whose bytes no longer lie in one is pointed back at its upload
//! memory and filled on the CPU, as before.
//!
//! Not run in the title: written from the code alone. A card run must show
//! the memory line (`crate::inplace::pool::line`), then captures of the
//! opening cutscene and a route with the switch off and on.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::inplace::pool::{self, PoolBuffer};

/// Whether constant buffers are bound over the slabs: `VICTORY_UMA` and
/// `VICTORY_UMA_POOL`, both read once.
pub(super) fn on() -> bool {
    pool::uma() && crate::inplace::uma_pool()
}

/// What a list keeps for this ([`Deferred`]'s, emptied at its reset).
#[derive(Default)]
pub(super) struct Slots {
    /// The upload memory each constant fill's slot shows as recorded, by the
    /// fill's destination: the buffer and the slot's GPU address.
    scratch: ByCopy<(ID3D12Resource, u64)>,
    /// Fills whose slot shows a slab, or may (one done on the CPU after all
    /// stays here: that only makes the slot again at the next submission).
    bound: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// The slabs those slots show, held until the list is reset.
    kept: Vec<Arc<PoolBuffer>>,
}

impl Slots {
    /// Emptied as a new one is, its tables keeping the room `room` says
    /// (`VICTORY_DEFERRED_ROOM`, [`super::room`]).
    pub(super) fn emptied(&mut self, room: &mut super::room::Emptier) {
        let Slots { scratch, bound, kept } = self;
        room.empty(scratch);
        room.empty(bound);
        room.empty(kept);
    }

    /// The fill into `dst` has its own slot, which shows `scratch` (buffer,
    /// GPU address).
    pub(super) fn note(&mut self, dst: usize, scratch: (&ID3D12Resource, u64)) {
        self.scratch.insert(dst, (scratch.0.clone(), scratch.1));
    }
}

/// A fill of this submission bound over a slab: its slot (title heap, slot),
/// destination, source, bytes and upload memory.
struct Pending {
    slot: (usize, u32),
    dst: usize,
    src: usize,
    len: usize,
    scratch: (ID3D12Resource, u64),
}

/// A submission's fills bound over slabs, in the order of its steps
/// (`Host::submit`, under the submission lock).
pub(super) struct Fills {
    on: bool,
    pending: Vec<Pending>,
    /// The view the last one was found in.
    memo: Option<pool::Memo>,
}

impl Fills {
    /// At a submission's start, before its steps. `submitted`: the last
    /// value of our fence given out, which every submission before this one
    /// signals at most.
    pub(super) fn begin(submitted: u64) -> Fills {
        let on = on() && !upcheck::on();
        if on {
            in_air::sent(submitted);
        }
        Fills { on, pending: Vec::new(), memo: None }
    }

    /// The fill `(dst, src, len, to)` of a list whose [`Slots`] are `slots`:
    /// bound over a slab, and not to be copied, if it can be (whether it
    /// was). Else its slot shows its upload memory, as recorded. (A fill
    /// several slots show, `FillTo::Slots`, is never bound: it is filled, and
    /// every one of them shows its upload memory, as recorded.)
    pub(super) fn bind(&mut self, slots: &mut Slots, dst: usize, src: usize, len: usize, to: &Option<card_steps::FillTo>) -> bool {
        let Some(card_steps::FillTo::Slot(heap, index)) = *to else {
            return false;
        };
        let Some(scratch) = slots.scratch.get(&dst) else {
            return false;
        };
        // A constant buffer view's place is a multiple of 256 bytes, and it
        // holds 64 KiB at most.
        if self.on
            && (1..=65536).contains(&len)
            && src.is_multiple_of(256)
            && let Some(host) = host()
            && let Some((slab, offset)) = pool::resolve_memo(&host.device, &mut self.memo, src, len.next_multiple_of(256))
        {
            crate::descriptor::constant_slot(heap, index, &slab.buffer, slab.gpu + offset, len as u32);
            self.pending.push(Pending { slot: (heap, index), dst, src, len, scratch: scratch.clone() });
            slots.bound.insert(dst);
            if !slots.kept.iter().any(|k| Arc::ptr_eq(k, &slab)) {
                slots.kept.push(slab);
            }
            pool::count_constant(len);
            return true;
        }
        if slots.bound.remove(&dst) {
            crate::descriptor::constant_slot(heap, index, &scratch.0, scratch.1, len as u32);
        }
        false
    }

    /// The fill `(dst, len, to)` is not bound: it takes a copy's bytes into
    /// its upload memory (`super::place::forwards`), which its slot shows, as
    /// recorded.
    pub(super) fn not_bound(&mut self, slots: &mut Slots, dst: usize, len: usize, to: &Option<card_steps::FillTo>) {
        if let Some(card_steps::FillTo::Slot(heap, index)) = *to
            && let Some(scratch) = slots.scratch.get(&dst)
            && slots.bound.remove(&dst)
        {
            crate::descriptor::constant_slot(heap, index, &scratch.0, scratch.1, len as u32);
        }
    }

    /// We are about to write title memory `[at, at + len)` on the CPU at
    /// this point of the submission's steps: the fills bound before it that
    /// read any of it are done on the CPU now, from the bytes before the
    /// write, and their slots shown their upload memory again; and the
    /// submissions in the air that read it in place are waited for.
    pub(super) fn writing(&mut self, at: usize, len: usize) {
        let end = at.saturating_add(len);
        if !self.pending.is_empty() {
            self.pending.retain(|p| {
                if p.src >= end || at >= p.src + p.len {
                    return true;
                }
                copy_mapped(p.dst as *mut u8, p.src as *const u8, p.len, false);
                crate::descriptor::constant_slot(p.slot.0, p.slot.1, &p.scratch.0, p.scratch.1, p.len as u32);
                pool::count_undone(p.len);
                false
            });
        }
        in_air::wait_for(at, end);
    }

    /// The submission's steps are done: what its fills still read in place
    /// is in the air from here on.
    pub(super) fn end(self) {
        if !self.pending.is_empty() {
            in_air::add(self.pending.iter().map(|p| (p.src, p.src + p.len)));
        }
    }
}

/// Title memory submissions read in place, until the card has run them.
mod in_air {
    use super::*;

    /// Our fence's value that the submission signals (0: not known yet, the
    /// submission being prepared or just sent), from, to.
    static READS: Mutex<Vec<(u64, usize, usize)>> = Mutex::new(Vec::new());
    /// Whether [`READS`] holds anything: most writes of ours ask nothing more.
    static ANY: AtomicBool = AtomicBool::new(false);

    fn reads() -> std::sync::MutexGuard<'static, Vec<(u64, usize, usize)>> {
        READS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What a submission just prepared reads in place.
    pub(super) fn add(ranges: impl Iterator<Item = (usize, usize)>) {
        let mut reads = reads();
        reads.extend(ranges.map(|(a, b)| (0, a, b)));
        ANY.store(!reads.is_empty(), Ordering::Release);
    }

    /// At the next submission's start: every submission before it signals
    /// `submitted` at most; what the card has run is forgotten.
    pub(super) fn sent(submitted: u64) {
        if !ANY.load(Ordering::Acquire) {
            return;
        }
        let Some(host) = host() else { return };
        // SAFETY: a plain query.
        let done = unsafe { host.fence.GetCompletedValue() };
        let mut reads = reads();
        for read in reads.iter_mut().filter(|r| r.0 == 0) {
            read.0 = submitted;
        }
        reads.retain(|r| r.0 > done);
        ANY.store(!reads.is_empty(), Ordering::Release);
    }

    /// Waits until the card has run every submission that reads any of
    /// `[at, end)` in place.
    pub(super) fn wait_for(at: usize, end: usize) {
        if !ANY.load(Ordering::Acquire) {
            return;
        }
        let Some(host) = host() else { return };
        let value = reads().iter().filter(|r| r.1 < end && at < r.2).map(|r| r.0).max();
        let Some(value) = value.filter(|&v| v > 0) else { return };
        // SAFETY: a plain query.
        if unsafe { host.fence.GetCompletedValue() } >= value {
            return;
        }
        let waiting = std::time::Instant::now();
        let _wait = crate::timeline::span("a write of ours waits for the card's reads of title memory in place");
        static EVENT: OnceLock<usize> = OnceLock::new();
        let event = *EVENT.get_or_init(|| {
            // SAFETY: plain creation of an event of ours, kept for the run.
            unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }.map_or(0, |e| e.0 as usize)
        });
        // SAFETY: our fence and event; the submitting thread alone waits on
        // the event (under the submission lock).
        unsafe {
            let event = windows::Win32::Foundation::HANDLE(event as *mut c_void);
            if event.is_invalid() || host.fence.SetEventOnCompletion(value, event).is_err() {
                while host.fence.GetCompletedValue() < value {
                    std::thread::yield_now();
                }
            } else {
                WaitForSingleObject(event, INFINITE);
            }
        }
        pool::count_wait(waiting.elapsed().as_micros() as u64);
        // SAFETY: a plain query.
        let done = unsafe { host.fence.GetCompletedValue() };
        let mut reads = reads();
        reads.retain(|r| r.0 == 0 || r.0 > done);
        ANY.store(!reads.is_empty(), Ordering::Release);
    }
}
