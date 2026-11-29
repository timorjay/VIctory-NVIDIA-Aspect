//! Constant views of descriptor tables bound on the host copy of the title
//! memory they show (`VICTORY_DIRECT_CONSTANTS=1`; off by default; with
//! `VICTORY_AB` naming it, on and off while the title runs: what a recording
//! records while it is off is filled as before), not filled into the list's
//! upload memory at submission.
//!
//! A table's constant view is a fill: when the list is submitted the CPU
//! copies its bytes out of title memory into the list's upload memory
//! (`Step::Fill`). Where a flight in the air may write them, that fill waits
//! for the flight to land first. The title's ring of constants lies in its
//! 174 MB heap, which the skinning passes declare written whole, so the fills
//! of the ring wait for those passes' landings. Ported from
//! stellarr-studio/kelvaroq, patch 0038 (`VICTORY_DIRECT_CONSTANTS`, on by
//! default there; GPL-3.0-or-later): before it, all of the submitting
//! thread's waits in the prologue on their RTX 5080 were these fills, 15 a
//! frame, 170 to 590 ms a frame. Upstream VIctory-NVIDIA found the same wait
//! on an RTX 5070 Ti laptop: 226 to 326 ms a frame on one fill of 32 bytes
//! behind the 174 MB view.
//!
//! Now the slot shows the host copy, as a root constant view aligned there
//! already does (`draw::root_view`), and a refresh of the range is a step at
//! the draw's place. The fill is still recorded, with its upload memory, and
//! at every submission [`decide`] says whether it is done after all: then the
//! slot is made to show the fill's memory again, and the fill is a fill as
//! before (it waits as before). Taken only where the view's place in the host
//! copy is on 256 bytes (the console asks 16), its rounded size lies inside
//! the copy, the copy is made already ([`crate::shadow::peek`]: none is made
//! for it) and is a copy, not title memory in place.
//!
//! What the draw reads, and why that is what the fill gave. The fill gives
//! title memory as it is at the fill's place in the submission's steps, once
//! every flight that may write it has landed. The host copy holds, when the
//! draw runs:
//! - the title's bytes as of the submission: the refresh at the draw's place
//!   brings them (a flush of refreshes comes before every step that writes
//!   title memory on the CPU, so one ahead of the fill's place is in them);
//! - where flights write them, what they wrote: on the card ahead of the
//!   lists, in this same host copy. Given back if a flight writes them any
//!   other way (another host copy, a read-back, a value written behind a
//!   flight), which reaches title memory only when it lands. The title's own
//!   bytes under those writes are put beside them by the refresh, or the
//!   submission waits (`stale_under_flights`), as for every view of a copy;
//! - nothing of this submission's own, ahead of the draw: given back where a
//!   step on the CPU (a buffer copy done at submission, a step of ours) writes
//!   the bytes behind the fill's place, in its list or a later one (the host
//!   copy would hold them already); where a copy at its place writes them
//!   through another host copy; and where a copy at its place through this
//!   one, or a shader the submission declares to write this copy, writes them
//!   ahead of the draw ([`Back::Card`]). Bottom-of-pipe writes and read-backs
//!   reach title memory after the lists ran, in either case.
//!
//! Where it differs:
//! - With `VICTORY_DIRECT_CONSTANTS_ORDER=1` the last case is kept: the draw
//!   reads what the card's shaders and copies ahead of it wrote, in the
//!   queue's order, as on the console; the fill read the bytes from before
//!   them. That is Kelvaroq's behaviour ("a fill also read, before the list
//!   ran, bytes a dispatch of the same submission was about to write"), and a
//!   picture change: to be checked with captures against it off.
//! - Writes through views shaders pick from the heap that no step declares
//!   (`VICTORY_PICKED_WRITES`) are read in the queue's order.
//! - The refresh is as exact as the write watch: a write it misses, the fill
//!   (which reads title memory) would have seen. `VICTORY_REFRESH_CHECK=1`
//!   checks that, as for every copy.
//! - Bytes past the view's size, up to its 256-byte round, are the title's
//!   (the fill left them as the upload memory held them).
//! - With `VICTORY_CARD_STEPS` a submission whose other steps are taken to
//!   the card may take these fills too: the slot then shows the bytes the
//!   card copied there, which are the fill's.
//!
//! Beside the other switches. `VICTORY_PLACED_SNAPSHOT` goes first (a view
//! that a copy at its place wrote all of is read at the copy's place). No
//! byte is written on the CPU's side of a host copy that a refresh would not
//! write, and the fill given back writes the list's upload memory only, so
//! `VICTORY_SEND_DMA`, `VICTORY_SEND_FUSED`, `VICTORY_CARD_MERGE` and the send
//! thread see only refreshes. The fills not done are not handed to the
//! helpers, so `VICTORY_ONE_JOIN` has nothing to join for them; those given
//! back are fills as before. The slots are made at the submission, before its
//! lists go to the queue (whichever thread sends them), as the fill's memory
//! is written and `VICTORY_CARD_STEPS` makes its slots.
//!
//! What it costs: a refresh step for each view instead of a fill (a kernel
//! read of a few hundred bytes), merged per copy with the submission's other
//! refreshes; and a look at the submission's steps when one is bound. A slot
//! is made again only when the answer changes (or always with card steps,
//! which may have pointed it elsewhere). Where the title wrote the bytes
//! under the flights' declared writes, the refresh puts them beside those
//! with `VICTORY_LATE_WAIT=2`, and the submission waits without it
//! (`stale_under_flights`): there the wait moves rather than goes.
//!
//! Not ported from the same patch: its fills read ahead of flights without
//! waiting and are checked when the flights land, and a fill waits only in
//! the 64 KiB pieces where a flight was seen to change bytes one had read
//! (`fill_ahead`: before, after the first such piece every fill waited). The
//! lists of the submission that read ahead have drawn with the bytes from
//! before by then. Here a fill under a flight's declared writes waits for it,
//! with the relay's second stage only for the flights that declared those
//! bytes (`relay_exact`); `VICTORY_LAZY_NARROW` narrows big copies' declared
//! writes to pieces written lately. The frame line counts the submissions a
//! fill held against all waits.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use super::*;
use crate::shadow::Shadow;

/// See the file.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_DIRECT_CONSTANTS")
}

/// Whether a view stays on the host copy where the card writes its bytes
/// earlier in the submission (`VICTORY_DIRECT_CONSTANTS_ORDER=1`; off by
/// default; with `VICTORY_AB`, on and off while the title runs): see the
/// file.
fn in_order() -> bool {
    crate::asked!("VICTORY_DIRECT_CONSTANTS_ORDER")
}

/// Since the last frame line: views bound on a host copy; views asked for
/// with the switch on and filled as before (no copy made, not on 256 bytes,
/// bigger than a view shows); at submissions, fills not done, and those of
/// them under the declared writes of flights; given back to their fill, by
/// [`Back`]; submissions held for flights by a fill; and every wait for
/// flights.
static COUNTS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const BOUND: usize = 0;
const REFUSED: usize = 1;
const KEPT: usize = 2;
const UNDER: usize = 3;
const BACK: usize = 4;
const HELD: usize = 8;
const WAITS: usize = 9;

/// Whether a view was ever bound on a host copy ([`decide`] has work).
static EVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn count(i: usize) {
    COUNTS[i].fetch_add(1, Ordering::Relaxed);
}

/// A submission was held for flights by a fill of upload memory.
pub(super) fn held() {
    count(HELD);
}

/// The submitting thread, or another, waits for flights (a settle, or the
/// relay's wait for some of them).
pub(super) fn waited() {
    count(WAITS);
}

/// One view bound on a host copy.
pub(super) struct Direct {
    /// The place of its fill among the recording's steps.
    step: usize,
    shadow: Arc<Shadow>,
    /// The bytes the fill copies.
    from: usize,
    to: usize,
    size: u32,
    /// The title heap (its address) and the slot.
    slot: (usize, u32),
    /// The view's address on the host copy.
    gpu: u64,
    /// The fill's upload memory: its buffer and address.
    fill: (ID3D12Resource, u64),
    /// Whether the slot shows the host copy.
    shows: bool,
    /// For the submission [`decide`] decided: whether it stays there.
    kept: bool,
}

/// What a recording keeps of these; emptied with the list's other steps.
#[derive(Default)]
pub(super) struct Directs {
    /// In the order of their steps.
    all: Vec<Direct>,
    /// The submission under way decided ([`decide`]): `kept` holds for it.
    decided: bool,
}

impl Directs {
    /// Emptied as a new one is, its list keeping room for `room` entries
    /// (`VICTORY_DEFERRED_ROOM`, [`super::room`]).
    pub(super) fn emptied(&mut self, room: usize) {
        use super::room::Emptied as _;
        let Directs { all, decided } = self;
        all.emptied(room);
        *decided = false;
    }

    /// Whether the fill at step `i` is left out of the submission under way:
    /// its slot shows the host copy. Not outside a submission (the joining of
    /// parts asks before one): the fill counts as before there.
    pub(super) fn kept(&self, i: usize) -> bool {
        self.decided && self.all.binary_search_by_key(&i, |d| d.step).ok().is_some_and(|k| self.all[k].kept)
    }

    /// The places of the fills [`Directs::kept`] leaves out, in order.
    pub(super) fn kept_steps(&self) -> Vec<usize> {
        if !self.decided {
            return Vec::new();
        }
        self.all.iter().filter(|d| d.kept).map(|d| d.step).collect()
    }
}

impl HostList {
    /// For a table's constant view of `size` bytes of title memory at
    /// `address`, shown by `slot` (title heap, slot) alone ([`on`]): the host
    /// copy to show and the view's address on it, its fill recorded beside in
    /// case it is given back. `None`: it is filled as before.
    pub(crate) fn direct_constant(&self, address: usize, size: u32, slot: (usize, u32)) -> Option<(ID3D12Resource, u64)> {
        if !on() {
            return None;
        }
        let Some((shadow, gpu)) = bindable(address, size) else {
            count(REFUSED);
            return None;
        };
        let (fill, fill_gpu, to) = self.scratch_held(u64::from(size))?;
        // The title's bytes, at the draw's place (as a root view's).
        shadow.refresh(self, address as u64, u64::from(size.next_multiple_of(256)));
        let mut deferred = self.deferred();
        let step = deferred.copies.len();
        deferred
            .copies
            .push(Step::Fill(to as usize, address, size as usize, Some(card_steps::FillTo::Slot(slot.0, slot.1))));
        deferred.direct.all.push(Direct {
            step,
            shadow: shadow.clone(),
            from: address,
            to: address + size as usize,
            size,
            slot,
            gpu,
            fill: (fill, fill_gpu),
            shows: true,
            kept: true,
        });
        drop(deferred);
        EVER.store(true, Ordering::Relaxed);
        count(BOUND);
        #[cfg(feature = "diagnostics")]
        self.note_op(|| format!("constants of {size} bytes at {address:#x} shown on their host copy (VICTORY_DIRECT_CONSTANTS)"));
        Some((shadow.buffer.clone(), gpu))
    }
}

/// The host copy a view of `size` bytes at `address` can be shown on, and its
/// address there.
fn bindable(address: usize, size: u32) -> Option<(Arc<Shadow>, u64)> {
    if size == 0 || size > 1 << 16 {
        return None;
    }
    let rounded = u64::from(size.next_multiple_of(256));
    let shadow = crate::shadow::peek(address as u64, u64::from(size)).filter(|s| !s.in_place())?;
    let (start, len) = shadow.span();
    let at = address as u64;
    if at < start || at + rounded > start + len {
        return None;
    }
    let offset = shadow.offset(at);
    if !offset.is_multiple_of(256) || offset + rounded > shadow.width() {
        return None;
    }
    // SAFETY: a live buffer.
    let gpu = unsafe { shadow.buffer.GetGPUVirtualAddress() } + offset;
    gpu.is_multiple_of(256).then_some((shadow, gpu))
}

/// Why a view is given back to its fill at a submission (in the order a
/// view with several is counted by).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Back {
    /// A step on the CPU behind the fill's place writes its bytes.
    Later = 0,
    /// A copy at its place writes them through another host copy.
    Placed = 1,
    /// A copy at its place through this one, or a shader declared to write
    /// it, does ahead of the draw ([`in_order`] keeps these).
    Card = 2,
    /// A flight in the air writes them other than through this host copy.
    Flights = 3,
}

/// What a step of a submission writes, as [`verdict`] sees it: the step (its
/// list's place in the submission, its place in the list), the bytes, and by
/// what.
#[derive(Clone, Copy, Debug)]
struct Wrote {
    at: (usize, usize),
    from: usize,
    to: usize,
    by: By,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    /// The CPU, in title memory at submission (a buffer copy, a step of ours).
    Cpu,
    /// A copy at its place, into the host copy named (by address).
    Placed(usize),
    /// A shader declared to write the host copy named.
    Shader(usize),
}

/// For a view at step `at` that host copy `copy` shows over `[from, to)`:
/// why its fill is done after all, if it is. `steps`: what the submission's
/// steps on the CPU and copies at their place write, in order; `shaders`:
/// what its shaders are declared to write in `copy`, in order (a frame
/// declares thousands of ranges: only this copy's are looked at).
fn verdict(at: (usize, usize), copy: usize, from: usize, to: usize, steps: &[Wrote], shaders: &[Wrote], order: bool) -> Option<Back> {
    let meets = |w: &&Wrote| w.from < to && from < w.to;
    let mut back = None;
    for w in steps.iter().filter(meets) {
        let why = match w.by {
            By::Cpu if w.at > at => Back::Later,
            By::Placed(c) if c != copy => Back::Placed,
            By::Placed(_) if !order && w.at < at => Back::Card,
            _ => continue,
        };
        back = Some(back.map_or(why, |b: Back| b.min(why)));
    }
    if back.is_none() && !order && shaders.iter().take_while(|w| w.at < at).any(|w| meets(&w) && w.by == By::Shader(copy)) {
        back = Some(Back::Card);
    }
    back
}

/// Whether flights writing `written` (what steps wait for) stop a view of
/// `[from, to)` on a host copy that they write `mine` through, and `others`
/// otherwise ([`card_steps::written_through`]).
fn flights_stop(written: &[(usize, usize)], mine: &[(usize, usize)], others: &[(usize, usize)], from: usize, to: usize) -> bool {
    touches(written, from, to) && (touches(others, from, to) || !touches(mine, from, to))
}

/// Until it is dropped, the submission's lists answer [`Directs::kept`].
pub(super) struct Decided<'a>(Vec<&'a HostList>);

impl Drop for Decided<'_> {
    fn drop(&mut self) {
        for list in &self.0 {
            list.deferred().direct.decided = false;
        }
    }
}

/// At a submission of `runs`, under the submission lock and before anything
/// looks at its steps: for every view bound on a host copy, whether it stays
/// there ([`verdict`], [`flights_stop`]), its slot made to show that.
pub(super) fn decide<'a>(runs: &[&'a HostList]) -> Decided<'a> {
    let mut lists: Vec<&HostList> = Vec::new();
    // (Nothing to look at until a view was bound once: the switch off.)
    if !EVER.load(Ordering::Relaxed) {
        return Decided(lists);
    }
    for &list in runs {
        if !list.deferred().direct.all.is_empty() && !lists.iter().any(|l| std::ptr::eq(*l, list)) {
            lists.push(list);
        }
    }
    if lists.is_empty() {
        return Decided(lists);
    }
    let order = in_order();
    let (mut steps, mut shaders) = (Vec::new(), ByCopy::<Vec<Wrote>>::default());
    for (p, list) in runs.iter().enumerate() {
        for (i, step) in list.deferred().copies.iter().enumerate() {
            let (from, to, by) = match step {
                &Step::Copy(dst, _, len) => (dst, dst + len, By::Cpu),
                Step::Run(_) => (0, usize::MAX, By::Cpu),
                Step::Placed(placed) => (placed.dst, placed.dst + placed.len, By::Placed(Arc::as_ptr(&placed.shadow) as usize)),
                Step::GpuWrite(shadow, at, len) if !order => {
                    let copy = Arc::as_ptr(shadow) as usize;
                    shaders.entry(copy).or_default().push(Wrote { at: (p, i), from: *at, to: *at + *len, by: By::Shader(copy) });
                    continue;
                }
                _ => continue,
            };
            steps.push(Wrote { at: (p, i), from, to, by });
        }
    }
    // What flights may write, and through which host copies: per copy shown
    // under it. (No list's lock under the line's. Flights only land
    // meanwhile, under the submission lock: what they write only shrinks.)
    let written = line().blocking().clone();
    let mut through: ByCopy<[Vec<(usize, usize)>; 2]> = ByCopy::default();
    if !written.is_empty() {
        for list in &lists {
            for d in &list.deferred().direct.all {
                if touches(&written, d.from, d.to) {
                    through.entry(Arc::as_ptr(&d.shadow) as usize).or_default();
                }
            }
        }
        let line = line();
        for (&copy, ranges) in &mut through {
            *ranges = card_steps::written_through(&line, copy);
        }
    }
    let again = card_steps::stage() > 0;
    let mut slots = Vec::new();
    for list in &lists {
        let places: Vec<usize> = (0..runs.len()).filter(|&p| std::ptr::eq(runs[p], *list)).collect();
        let mut deferred = list.deferred();
        let directs = &mut deferred.direct;
        for d in &mut directs.all {
            let copy = Arc::as_ptr(&d.shadow) as usize;
            let theirs = shaders.get(&copy).map_or(&[][..], Vec::as_slice);
            let mut back = places.iter().filter_map(|&p| verdict((p, d.step), copy, d.from, d.to, &steps, theirs, order)).min();
            if back.is_none()
                && let Some([mine, others]) = through.get(&copy)
                && flights_stop(&written, mine, others, d.from, d.to)
            {
                back = Some(Back::Flights);
            }
            d.kept = back.is_none();
            match back {
                Some(why) => count(BACK + why as usize),
                None => {
                    count(KEPT);
                    if read_blocked(&written, d.from, d.to - d.from) {
                        count(UNDER);
                    }
                }
            }
            if d.kept != d.shows || again {
                d.shows = d.kept;
                let (buffer, gpu) = if d.kept { (d.shadow.buffer.clone(), d.gpu) } else { d.fill.clone() };
                slots.push((d.slot, buffer, gpu, d.size));
            }
        }
        directs.decided = true;
    }
    // (Outside the lists' locks.)
    for ((heap, index), buffer, gpu, size) in slots {
        crate::descriptor::constant_slot(heap, index, &buffer, gpu, size);
    }
    Decided(lists)
}

/// [`COUNTS`] on a line of their own, at the frame line.
#[cfg(feature = "diagnostics")]
pub(super) fn frame_line(frames: f64) {
    let c: [f64; 10] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if c[..WAITS].iter().all(|&n| n == 0.0) {
        return;
    }
    tracing::info!(
        "table constant views per frame (VICTORY_DIRECT_CONSTANTS): {:.1} shown on their host copy, {:.1} filled as before; at \
         submissions {:.1} fills not done, {:.1} of them under flights' declared writes; given back to the fill: {:.1} written on the \
         CPU behind the fill, {:.1} by a copy at its place through another host copy, {:.1} by the card earlier in the submission \
         (VICTORY_DIRECT_CONSTANTS_ORDER keeps these), {:.1} by flights another way; {:.1} submissions held for flights by a fill, \
         {:.1} waits for flights in all",
        c[BOUND],
        c[REFUSED],
        c[KEPT],
        c[UNDER],
        c[BACK + Back::Later as usize],
        c[BACK + Back::Placed as usize],
        c[BACK + Back::Card as usize],
        c[BACK + Back::Flights as usize],
        c[HELD],
        c[WAITS],
    );
}

#[cfg(test)]
mod tests {
    use super::{Back, By, Wrote, flights_stop, verdict};

    fn w(at: (usize, usize), from: usize, to: usize, by: By) -> Wrote {
        Wrote { at, from, to, by }
    }

    /// What a submission's own steps make of a view at (1, 5) of host copy 7
    /// over [100, 200).
    #[test]
    fn a_view_is_given_back_where_the_submission_writes_its_bytes_out_of_order() {
        let v = |steps: &[Wrote]| verdict((1, 5), 7, 100, 200, steps, &[], false);
        assert_eq!(v(&[]), None);
        // The CPU ahead of the fill: the refresh after it has the bytes.
        assert_eq!(v(&[w((0, 9), 150, 160, By::Cpu), w((1, 4), 0, usize::MAX, By::Cpu)]), None);
        // Behind it, in its list or a later one.
        assert_eq!(v(&[w((1, 6), 150, 160, By::Cpu)]), Some(Back::Later));
        assert_eq!(v(&[w((2, 0), 0, usize::MAX, By::Cpu)]), Some(Back::Later));
        // Next to the bytes, not over them.
        assert_eq!(v(&[w((2, 0), 200, 300, By::Cpu), w((2, 1), 0, 100, By::Cpu)]), None);
        // A copy at its place: through another host copy wherever it is.
        assert_eq!(v(&[w((0, 0), 100, 101, By::Placed(8))]), Some(Back::Placed));
        assert_eq!(v(&[w((3, 0), 199, 201, By::Placed(8))]), Some(Back::Placed));
        // Through this one: behind the draw it is read before it; ahead of it
        // the card's bytes, not the fill's (kept in the queue's order).
        assert_eq!(v(&[w((1, 6), 100, 200, By::Placed(7))]), None);
        assert_eq!(v(&[w((1, 4), 100, 200, By::Placed(7))]), Some(Back::Card));
        assert_eq!(verdict((1, 5), 7, 100, 200, &[w((1, 4), 100, 200, By::Placed(7))], &[], true), None);
        // The first reason in `Back`'s order is named.
        assert_eq!(v(&[w((1, 4), 100, 200, By::Placed(7)), w((2, 0), 120, 130, By::Cpu)]), Some(Back::Later));
        assert_eq!(v(&[w((1, 4), 100, 200, By::Placed(7)), w((0, 4), 120, 130, By::Placed(8))]), Some(Back::Placed));
    }

    /// Shaders the submission declares to write the view's own copy: ahead
    /// of the draw only, and not in the queue's order.
    #[test]
    fn shaders_ahead_of_a_view_give_it_back_unless_the_queue_order_is_asked() {
        let shaders = [w((0, 3), 0, 50, By::Shader(7)), w((1, 2), 0, 1 << 20, By::Shader(7)), w((1, 9), 0, 1 << 20, By::Shader(7))];
        let v = |at, shaders: &[Wrote], order| verdict(at, 7, 100, 200, &[], shaders, order);
        assert_eq!(v((1, 5), &shaders, false), Some(Back::Card));
        assert_eq!(v((1, 5), &shaders, true), None);
        // Only the ones behind it meet, or none.
        assert_eq!(v((1, 1), &shaders, false), None);
        assert_eq!(v((2, 0), &shaders[2..], false), Some(Back::Card));
        assert_eq!(v((1, 9), &shaders[2..], false), None);
    }

    #[test]
    fn flights_stop_a_view_unless_they_write_it_through_its_copy_alone() {
        let written = [(0, 1000)];
        // Not under their writes at all.
        assert!(!flights_stop(&[], &[], &[(0, 50)], 10, 20));
        assert!(!flights_stop(&written, &[(0, 1000)], &[], 10, 20));
        // Through another host copy, or a value or read-back.
        assert!(flights_stop(&written, &[(0, 1000)], &[(15, 16)], 10, 20));
        assert!(!flights_stop(&written, &[(0, 1000)], &[(20, 30)], 10, 20));
        // Declared, and nobody known to write it: given back.
        assert!(flights_stop(&written, &[], &[], 10, 20));
        assert!(flights_stop(&written, &[(500, 600)], &[], 10, 20));
    }
}
