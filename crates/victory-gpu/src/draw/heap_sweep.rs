//! The spans of the host copies that a heap's buffer views cover, kept as
//! the slots change (`VICTORY_INDEX_HEAP_SPANS`, [`index_heap_spans`]).
//!
//! The pass over the buffer views of a heap that shaders pick by index
//! (`super::heap_buffer_pass`) looks at a sixteenth of the slots and the
//! written ones, and keeps each slot's copy and range from pass to pass
//! ([`HeapRanges`]). It then went through the ranges of every slot (72,000
//! to 236,000 of them) to join them into the span of each copy (4,400 to
//! 4,700): a hash table filled from every slot at every pass, though at
//! most a sixteenth of them and the written ones had changed.
//! [`IndexedSweep`] keeps the span of each copy with the slots instead: a
//! slot's change puts its copy's span right in place, and a pass reads the
//! spans as they are. What a pass costs goes with the slots it looks at,
//! not with the slots there are.
//!
//! - A slot holds the number of its membership; the memberships of a copy
//!   are a list, and a copy counts the memberships at each end of its span.
//!   A range that goes while others share its end changes nothing; one that
//!   took an end of the span with it alone marks the copy, whose span is
//!   made again from its own memberships at the end of the pass (not from
//!   every slot).
//! - A part forgotten for its look again (`forget_part`) keeps its
//!   memberships until the end of the pass: a slot of the part found as it
//!   was is only marked as seen, and those not seen again are taken out at
//!   the end ([`IndexedSweep::finish`]). The legacy form let go of the
//!   part's ranges at once and set them again, a sixteenth of the views a
//!   pass taken out and put back.
//!
//! The spans are the same either way (`heap_sweep_tests`), each copy's
//! span once; the order in which the copies come differs (a hash table's
//! before, the copies' numbers here), and nothing depends on it: each
//! refresh brings its own copy up to date.
//!
//! Ported from another fork ("d3d12: index heap buffer
//! spans as slots change", ubiquitarianism, GPL-3.0; part 4's A1). There
//! the indexed form replaced `SweepRanges` (another fork, NotRexed,
//! after XaviFortes/VIctory-RDNA f8eb38d: the spans of each of the sixteen
//! parts kept and joined at every pass), which this tree never had: here it
//! replaces the walk over every slot's range that this pass still made, and
//! the legacy form is [`HeapRanges`] as it was. Measured there: -1.6 ms of
//! median frame on an RTX 4060 Ti in turns, some -5 ms of the walk on an
//! RX 6800.

use std::sync::Arc;

use super::{HEAP_ROUND, HeapRanges};
use crate::host::ByCopy;

/// The parts of a round: a slot's part is its number modulo this.
const PARTS: usize = HEAP_ROUND as usize;

/// A copy and the span of it that ranges cover; or a slot's range in it.
pub(super) type Span<T> = (Arc<T>, u64, u64);

/// A copy's address, as [`ByCopy`] wants it.
fn copy_key<T>(copy: &Arc<T>) -> usize {
    Arc::as_ptr(copy) as usize
}

/// Whether the spans of a heap's copies are kept as its slots change
/// ([`IndexedSweep`]; `VICTORY_INDEX_HEAP_SPANS`, on; `=0`: made from every
/// slot's range at every pass, as before; with `VICTORY_AB` naming it, on and
/// off while the title runs). Asked once at the start of each pass
/// ([`HeapSweep::select`]).
pub(super) fn index_heap_spans() -> bool {
    crate::toggled!("VICTORY_INDEX_HEAP_SPANS")
}

/// What a heap keeps of its buffer views' ranges from pass to pass
/// (`HostHeap::buffer_ranges`), in the form [`index_heap_spans`] asks for.
#[allow(clippy::large_enum_variant)] // one a heap, in place: no box to follow each pass
pub(crate) enum HeapSweep<T> {
    /// Each slot's range ([`HeapRanges`]); the spans made from all of them
    /// at every pass.
    Legacy(HeapRanges<Arc<T>>),
    /// The spans kept with the slots.
    Indexed(IndexedSweep<T>),
}

impl<T> Default for HeapSweep<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> HeapSweep<T> {
    pub(crate) const fn new() -> Self {
        Self::Legacy(HeapRanges::new())
    }

    /// Takes the form `indexed` asks for, if it is not in it: every slot's
    /// range is carried over to the other form, so the next pass looks at
    /// the slots it would have looked at anyway (none is read again, and the
    /// round stays in step). Called at the start of a pass, after the last
    /// pass's [`HeapSweep::spans`]; a part left forgotten is finished first.
    /// (A form left stale while the other was in use cannot be: there is
    /// only ever one.)
    pub(super) fn select(&mut self, indexed: bool) {
        if matches!(self, Self::Indexed(_)) == indexed {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        *self = match std::mem::take(self) {
            Self::Legacy(ranges) => {
                let mut next = IndexedSweep::default();
                for (slot, range) in ranges.parts.into_iter().flatten() {
                    next.set(slot, Some(range));
                }
                Self::Indexed(next)
            }
            Self::Indexed(mut sweep) => {
                let mut next = HeapRanges::new();
                sweep.take_slots(|slot, range| next.set(slot, Some(range)));
                Self::Legacy(next)
            }
        };
        // (Not for a heap's first pass, which finds nothing to carry over.)
        #[cfg(feature = "diagnostics")]
        {
            let views = match self {
                Self::Legacy(ranges) => ranges.ranges().count(),
                Self::Indexed(sweep) => sweep.views() as usize,
            };
            if views > 0 {
                tracing::info!(
                    indexed,
                    views,
                    ms = began.elapsed().as_secs_f64() * 1000.0,
                    "the spans of the heap's buffer views: kept as slots change (VICTORY_INDEX_HEAP_SPANS) or made at every pass"
                );
            }
        }
    }

    /// Forgets every slot.
    pub(super) fn clear(&mut self) {
        match self {
            Self::Legacy(ranges) => ranges.clear(),
            Self::Indexed(sweep) => sweep.clear(),
        }
    }

    /// Forgets the slots of part `part` of [`HEAP_ROUND`]
    /// (`HostHeap::buffer_slots_of`): those not set again before the pass's
    /// [`HeapSweep::spans`] are gone from them.
    pub(super) fn forget_part(&mut self, part: u32) {
        match self {
            Self::Legacy(ranges) => ranges.forget_part(part, PARTS as u32),
            Self::Indexed(sweep) => sweep.forget_part(part),
        }
    }

    /// What slot `slot` shows: a copy and a range of it, or nothing.
    pub(super) fn set(&mut self, slot: u32, range: Option<Span<T>>) {
        match self {
            Self::Legacy(ranges) => ranges.set(slot, range),
            Self::Indexed(sweep) => sweep.set(slot, range),
        }
    }

    /// Per copy, the span its slots' ranges cover; and how many slots show
    /// something. Ends the pass's changes to the slots.
    pub(super) fn spans(&mut self) -> Spans<'_, T> {
        match self {
            Self::Legacy(ranges) => {
                // From every slot's range, as the pass made them before.
                let mut spans: ByCopy<Span<T>> = Default::default();
                let mut views = 0u32;
                for (shadow, from, to) in ranges.ranges() {
                    views += 1;
                    let key = Arc::as_ptr(shadow) as usize;
                    let span = spans.entry(key).or_insert_with(|| (shadow.clone(), *from, *to));
                    span.1 = span.1.min(*from);
                    span.2 = span.2.max(*to);
                }
                Spans::Legacy { spans, views }
            }
            Self::Indexed(sweep) => {
                sweep.finish();
                Spans::Indexed(&*sweep)
            }
        }
    }
}

/// The spans of a pass ([`HeapSweep::spans`]): made for it, or those kept.
pub(super) enum Spans<'a, T> {
    Legacy { spans: ByCopy<Span<T>>, views: u32 },
    Indexed(&'a IndexedSweep<T>),
}

impl<T> Spans<'_, T> {
    /// How many copies have a span.
    pub(super) fn copies(&self) -> usize {
        match self {
            Self::Legacy { spans, .. } => spans.len(),
            Self::Indexed(sweep) => sweep.copies(),
        }
    }

    /// How many slots show something.
    pub(super) fn views(&self) -> u32 {
        match self {
            Self::Legacy { views, .. } => *views,
            Self::Indexed(sweep) => sweep.views(),
        }
    }

    /// Each copy's span, once.
    pub(super) fn iter(&self) -> impl Iterator<Item = &Span<T>> {
        let (legacy, indexed) = match self {
            Self::Legacy { spans, .. } => (Some(spans.values()), None),
            Self::Indexed(sweep) => (None, Some(sweep.values())),
        };
        legacy.into_iter().flatten().chain(indexed.into_iter().flatten())
    }
}

/// No membership or copy.
const NONE: u32 = u32::MAX;
/// In a slot of a part being looked at again: seen since it was forgotten.
/// A slot is 0 (nothing) or its membership's number plus one, with this bit.
const SEEN: u32 = 1 << 31;

/// The slots of one part: slot `k * PARTS + part` at `slots[k]`.
#[derive(Default)]
struct Part {
    slots: Vec<u32>,
    /// Forgotten for its look again ([`IndexedSweep::forget_part`]) and not
    /// finished yet ([`IndexedSweep::finish`]).
    revisiting: bool,
}

/// A slot's range in a copy, linked with the other memberships of the copy.
#[derive(Clone, Copy)]
struct Member {
    copy: u32,
    previous: u32,
    next: u32,
    from: u64,
    to: u64,
}

/// A copy, the span its memberships cover, its first membership, and how
/// many memberships begin where the span begins and end where it ends.
struct CopySpan<T> {
    span: Span<T>,
    head: u32,
    low_count: u32,
    high_count: u32,
    /// An end of the span went with the last membership there: the span is
    /// made again from the memberships at [`IndexedSweep::finish`].
    dirty: bool,
}

impl<T> CopySpan<T> {
    fn include(&mut self, from: u64, to: u64) {
        if self.dirty {
            return;
        }
        if from < self.span.1 {
            self.span.1 = from;
            self.low_count = 0;
        }
        if self.span.2 < to {
            self.span.2 = to;
            self.high_count = 0;
        }
        self.low_count += u32::from(from == self.span.1);
        self.high_count += u32::from(to == self.span.2);
    }

    fn exclude(&mut self, from: u64, to: u64) {
        if self.dirty {
            return;
        }
        self.low_count -= u32::from(from == self.span.1);
        self.high_count -= u32::from(to == self.span.2);
        self.dirty = self.low_count == 0 || self.high_count == 0;
    }
}

/// The spans of a heap's copies kept with its slots (the module's doc).
/// Slots hold the numbers of their memberships; each copy with a membership
/// holds one reference to the copy (as long as a slot shows it, as
/// [`HeapRanges`] held one per slot), and numbers let go of are taken again.
/// From another fork (`IndexedSweep`).
pub(crate) struct IndexedSweep<T> {
    parts: [Part; PARTS],
    members: Vec<Member>,
    vacant_members: Vec<u32>,
    copies: Vec<Option<CopySpan<T>>>,
    vacant_copies: Vec<u32>,
    by_copy: ByCopy<u32>,
    views: u32,
}

impl<T> Default for IndexedSweep<T> {
    fn default() -> Self {
        Self {
            parts: std::array::from_fn(|_| Part::default()),
            members: Vec::new(),
            vacant_members: Vec::new(),
            copies: Vec::new(),
            vacant_copies: Vec::new(),
            by_copy: ByCopy::default(),
            views: 0,
        }
    }
}

impl<T> IndexedSweep<T> {
    fn clear(&mut self) {
        for part in &mut self.parts {
            part.slots.clear();
            part.revisiting = false;
        }
        self.members.clear();
        self.vacant_members.clear();
        self.copies.clear();
        self.vacant_copies.clear();
        self.by_copy.clear();
        self.views = 0;
    }

    /// Forgets the slots of part `part`: their memberships stay until the
    /// pass ends ([`IndexedSweep::finish`]), and those not seen again then
    /// go. (Forgotten again before that: what was seen since is forgotten
    /// too, as [`HeapRanges::forget_part`] would have it.)
    fn forget_part(&mut self, part: u32) {
        let part = &mut self.parts[part as usize % PARTS];
        if part.revisiting {
            for slot in &mut part.slots {
                *slot &= !SEEN;
            }
        }
        part.revisiting = true;
    }

    fn set(&mut self, slot: u32, range: Option<Span<T>>) {
        let p = slot as usize % PARTS;
        let at = slot as usize / PARTS;
        let mark = if self.parts[p].revisiting { SEEN } else { 0 };
        let old = self.parts[p].slots.get(at).copied().unwrap_or(0) & !SEEN;
        let Some((owner, from, to)) = range else {
            if old != 0 {
                self.parts[p].slots[at] = 0;
                self.unlink(old - 1);
            }
            return;
        };
        if old != 0 {
            let member = &mut self.members[(old - 1) as usize];
            let copy = self.copies[member.copy as usize].as_mut().expect("a membership's copy is kept");
            if Arc::ptr_eq(&copy.span.0, &owner) {
                // The same copy: its span is put right in place.
                if (member.from, member.to) != (from, to) {
                    copy.exclude(member.from, member.to);
                    (member.from, member.to) = (from, to);
                    copy.include(from, to);
                }
                self.parts[p].slots[at] = old | mark;
                return;
            }
            self.unlink(old - 1);
        }
        let member = self.link(owner, from, to);
        let slots = &mut self.parts[p].slots;
        if slots.len() <= at {
            slots.resize(at + 1, 0);
        }
        slots[at] = (member + 1) | mark;
    }

    /// A new membership of `owner`'s copy, made first in its list.
    fn link(&mut self, owner: Arc<T>, from: u64, to: u64) -> u32 {
        let copies = &mut self.copies;
        let vacant = &mut self.vacant_copies;
        let copy = *self.by_copy.entry(copy_key(&owner)).or_insert_with(|| {
            let new = CopySpan { span: (owner, u64::MAX, 0), head: NONE, low_count: 0, high_count: 0, dirty: false };
            if let Some(id) = vacant.pop() {
                copies[id as usize] = Some(new);
                id
            } else {
                let id = u32::try_from(copies.len()).expect("too many host copies for the heap's views");
                copies.push(Some(new));
                id
            }
        });
        let span = self.copies[copy as usize].as_mut().expect("a copy by its address is kept");
        let node = Member { copy, previous: NONE, next: span.head, from, to };
        let index = if let Some(index) = self.vacant_members.pop() {
            self.members[index as usize] = node;
            index
        } else {
            let index = u32::try_from(self.members.len()).expect("too many heap views");
            assert!(index < SEEN - 1, "too many heap views for a slot's number");
            self.members.push(node);
            index
        };
        if span.head != NONE {
            self.members[span.head as usize].previous = index;
        }
        span.head = index;
        span.include(from, to);
        self.views += 1;
        index
    }

    /// Takes membership `index` out of its copy's list; the copy goes with
    /// its last.
    fn unlink(&mut self, index: u32) {
        let member = self.members[index as usize];
        let slot = &mut self.copies[member.copy as usize];
        let copy = slot.as_mut().expect("a membership's copy is kept");
        if member.previous == NONE {
            copy.head = member.next;
        } else {
            self.members[member.previous as usize].next = member.next;
        }
        if member.next != NONE {
            self.members[member.next as usize].previous = member.previous;
        }
        if copy.head == NONE {
            self.by_copy.remove(&copy_key(&copy.span.0));
            *slot = None;
            self.vacant_copies.push(member.copy);
        } else {
            copy.exclude(member.from, member.to);
        }
        self.vacant_members.push(index);
        self.views -= 1;
    }

    /// Every slot that shows something, with its range, for the legacy form
    /// ([`HeapSweep::select`]); a part being looked at again is finished
    /// first, so what was not seen again stays gone.
    fn take_slots(&mut self, mut visit: impl FnMut(u32, Span<T>)) {
        self.finish();
        for (p, part) in self.parts.iter().enumerate() {
            for (at, &slot) in part.slots.iter().enumerate().filter(|(_, slot)| **slot != 0) {
                let member = &self.members[(slot - 1) as usize];
                let copy = self.copies[member.copy as usize].as_ref().expect("a membership's copy is kept");
                visit((at * PARTS + p) as u32, (copy.span.0.clone(), member.from, member.to));
            }
        }
    }

    /// Ends a pass's changes: the slots of a part looked at again that were
    /// not seen again go, and the spans that lost an end are made again
    /// from their copies' memberships.
    fn finish(&mut self) {
        for p in 0..PARTS {
            if !std::mem::take(&mut self.parts[p].revisiting) {
                continue;
            }
            for at in 0..self.parts[p].slots.len() {
                let slot = &mut self.parts[p].slots[at];
                if *slot & SEEN != 0 {
                    *slot &= !SEEN;
                } else if *slot != 0 {
                    let member = std::mem::take(slot) - 1;
                    self.unlink(member);
                }
            }
        }
        for copy in self.copies.iter_mut().flatten() {
            if !copy.dirty {
                continue;
            }
            (copy.span.1, copy.span.2) = (u64::MAX, 0);
            (copy.low_count, copy.high_count, copy.dirty) = (0, 0, false);
            let mut index = copy.head;
            while index != NONE {
                let member = self.members[index as usize];
                copy.include(member.from, member.to);
                index = member.next;
            }
        }
    }

    /// How many slots show something.
    fn views(&self) -> u32 {
        self.views
    }

    /// How many copies have a membership.
    fn copies(&self) -> usize {
        self.by_copy.len()
    }

    /// Each copy's span (right after [`IndexedSweep::finish`]).
    fn values(&self) -> impl Iterator<Item = &Span<T>> {
        self.copies.iter().flatten().map(|copy| &copy.span)
    }
}
