//! What the title's calls of its ray-tracing structure builder say lies
//! where (`victory_hle::modules::bvh_builder`, with `VICTORY_RT_NATIVE=1`
//! on top of `VICTORY_BVH_BUILDER=1`): the start of a structure being built
//! or copied to, or of its scratch memory, and its length in bytes as the
//! builder's own size calculation gives it. From Kemerd/Broadside-RT
//! (`EXTENTS` and `structure_extent` in its `memory.rs`, 5caab90f and
//! 40afdd1c, as of 3c6961eb).
//!
//! A builder dispatch names its memory by root views, which have a start and
//! no length; [`crate::memory`] makes ready a guess from each (256 KiB from a
//! view it reads, 4 MiB from one it writes). The guesses hold copies of 4 MiB
//! for a structure of a few KiB and stop short of one that is longer: a top
//! level of 32,768 instances is 12 MB. With the builder's calls interposed,
//! the length is known before the dispatches are recorded, and the memory is
//! made ready as far as the structure reaches, a faulted page of a known
//! structure brings the whole structure, and the instances named in upload
//! memory bring all their structure's pages.
//!
//! Without that switch nothing is ever put in ([`active`] stays false), every
//! look-up answers `None` without taking the lock, and every dispatch is
//! sized by the guesses as before.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// A directory page (`crate::memory`'s `PAGE`).
const PAGE: u64 = 1 << 16;
/// Extents kept at most; past it all are let go (the builder's calls name
/// the live ones again as they come) and it is said once.
const EXTENTS_MOST: usize = 1 << 16;
/// The longest extent taken at its word (four of `crate::memory`'s arenas):
/// a size past it is a misread call.
const EXTENT_MOST: u64 = 256 << 20;
/// The end of the title memory the by-address directory covers.
const COVERED: u64 = victory_shader::emit::MEMORY_PAGES as u64 * PAGE;

/// Start to length, extents that do not overlap.
static EXTENTS: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());
/// Whether any extent was ever noted: until then no look-up takes the lock.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the builder's calls named any extent yet (only with
/// `VICTORY_RT_NATIVE=1`).
pub(crate) fn active() -> bool {
    ACTIVE.load(Relaxed)
}

/// The builder was told to use `len` bytes of title memory from `start`. An
/// extent that begins inside it is replaced, and one that reaches into it
/// from below is cut short: memory is reused for structures of other sizes.
/// A start below 4 GiB, an empty or implausibly long length, or one past the
/// directory's end is not noted.
pub fn structure_extent(start: u64, len: u64) {
    let mut extents = EXTENTS.write().unwrap_or_else(|e| e.into_inner());
    if note(&mut extents, start, len) {
        ACTIVE.store(true, Relaxed);
    }
}

/// [`structure_extent`] on `extents`: whether it was noted.
fn note(extents: &mut BTreeMap<u64, u64>, start: u64, len: u64) -> bool {
    if start < 1 << 32 || len == 0 || len > EXTENT_MOST || start.saturating_add(len) > COVERED {
        return false;
    }
    // (The same structure named again, frame after frame: nothing to do.)
    if extents.get(&start) == Some(&len) {
        return true;
    }
    let end = start + len;
    let inside: Vec<u64> = extents.range(start..end).map(|(&at, _)| at).collect();
    for at in inside {
        extents.remove(&at);
    }
    if let Some((&before, held)) = extents.range_mut(..start).next_back()
        && before + *held > start
    {
        *held = start - before;
    }
    if extents.len() >= EXTENTS_MOST {
        extents.clear();
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(EXTENTS_MOST, "title memory by address: more extents named by the builder's calls than are kept; all were let go")
        });
    }
    extents.insert(start, len);
    true
}

/// The bytes from `at` to the end of the extent that holds it, if one does.
pub fn structure_extent_from(at: u64) -> Option<u64> {
    if !active() {
        return None;
    }
    from_in(&EXTENTS.read().unwrap_or_else(|e| e.into_inner()), at)
}

fn from_in(extents: &BTreeMap<u64, u64>, at: u64) -> Option<u64> {
    let (&start, &len) = extents.range(..=at).next_back()?;
    (at < start + len).then(|| start + len - at)
}

/// The length of the extent that begins exactly at `start`, if one does (one
/// that only holds `start` is not it).
pub fn structure_extent_at(start: u64) -> Option<u64> {
    if !active() {
        return None;
    }
    EXTENTS.read().unwrap_or_else(|e| e.into_inner()).get(&start).copied()
}

/// The extent that has bytes on directory page `page`, as its start and
/// length, if one does. (Extents do not overlap; one that begins on the page
/// is taken before one that reaches into it from below.)
pub(crate) fn over_page(page: u64) -> Option<(u64, u64)> {
    if !active() {
        return None;
    }
    over_page_in(&EXTENTS.read().unwrap_or_else(|e| e.into_inner()), page)
}

fn over_page_in(extents: &BTreeMap<u64, u64>, page: u64) -> Option<(u64, u64)> {
    let (from, end) = (page * PAGE, (page + 1) * PAGE);
    let (&start, &len) = extents.range(..end).next_back()?;
    (start + len > from).then_some((start, len))
}

/// The title is about to free or decommit `[from, to)` of its own memory:
/// the extents that begin inside are forgotten at once (the next memory at
/// the address is another structure's, or none).
pub(crate) fn forget(from: u64, to: u64) {
    if !active() || from >= to {
        return;
    }
    let mut extents = EXTENTS.write().unwrap_or_else(|e| e.into_inner());
    let inside: Vec<u64> = extents.range(from..to).map(|(&at, _)| at).collect();
    for at in inside {
        extents.remove(&at);
    }
}

/// The builder was told to copy the structure at `source` to `dest`,
/// compacting it. The title took the memory at `dest` by the compacted size
/// it read at `size_at`, the title address the build was told to store that
/// size at (0: not known): the copy's extent is that size, if what is there
/// now reads as one (a multiple of 64 bytes, no longer than the structure it
/// is a copy of). Otherwise nothing is noted and the copy's dispatches are
/// sized by the guess as before.
///
/// What the slot holds is only an upper bound (the card writes the real
/// size, and it may not have landed when the title read it): the extent ends
/// where the first extent that begins above `dest` inside it begins. Returns
/// the length noted.
pub fn structure_copied(dest: u64, source: u64, size_at: u64) -> Option<u64> {
    let whole = structure_extent_from(source)?;
    if size_at < 1 << 32 {
        return None;
    }
    let mut bytes = [0u8; 8];
    // (Through the kernel: the slot is the title's, and may be gone.)
    if !crate::host::read_into(size_at as *const u8, &mut bytes) {
        return None;
    }
    let size = u64::from_le_bytes(bytes);
    if size == 0 || size > whole || !size.is_multiple_of(64) {
        return None;
    }
    let mut extents = EXTENTS.write().unwrap_or_else(|e| e.into_inner());
    let size = copied_len(&extents, dest, size);
    note(&mut extents, dest, size).then_some(size)
}

/// A copy's `size` bytes at `dest`: no further than the first of `extents`
/// that begins above `dest` inside them (one at `dest` itself is what the
/// copy replaces).
fn copied_len(extents: &BTreeMap<u64, u64>, dest: u64, size: u64) -> u64 {
    let Some(end) = dest.checked_add(size) else {
        return size;
    };
    if size == 0 {
        return size;
    }
    extents.range(dest + 1..end).next().map_or(size, |(&at, _)| at - dest)
}

/// Reads title memory at `src` into `dst` through the kernel, so that an
/// address that is not mapped fails instead of faulting; false then (what
/// `dst` holds is not to be used). For the title's pointers that cannot be
/// known to be mapped.
pub fn read_title_memory(src: u64, dst: &mut [u8]) -> bool {
    src != 0 && crate::host::read_into(src as *const u8, dst)
}

/// Frames begun so far (the frame clock's count), for per-frame figures.
pub fn frames_begun() -> u64 {
    crate::frame::current()
}

/// Uses of memory by address that read it since the last
/// [`structures_walked`]: dispatches, then draws (the programs that walk the
/// structures; the builder's own writing dispatches are not among them).
/// Counted only once an extent was noted.
static WALKED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// A dispatch (`draw` false) or a draw read memory by address.
pub(crate) fn walked(draw: bool) {
    if active() {
        WALKED[usize::from(draw)].fetch_add(1, Relaxed);
    }
}

/// [`WALKED`] since the last call, as (dispatches, draws), and back to zero.
pub fn structures_walked() -> [u64; 2] {
    [0, 1].map(|i| WALKED[i].swap(0, Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: u64 = 0x1_2340_0000;

    #[test]
    fn extents_replace_what_begins_inside_and_cut_what_reaches_in() {
        let mut e = BTreeMap::new();
        assert!(note(&mut e, AT, 0x1000));
        assert!(note(&mut e, AT + 0x2000, 0x1000));
        // One over both from below the second: the second goes, the first is cut.
        assert!(note(&mut e, AT + 0x800, 0x2000));
        assert_eq!(e.get(&AT), Some(&0x800));
        assert_eq!(e.get(&(AT + 0x800)), Some(&0x2000));
        assert_eq!(e.get(&(AT + 0x2000)), None);
        assert_eq!(from_in(&e, AT + 0x900), Some(0x1F00));
        assert_eq!(from_in(&e, AT + 0x2800), None);
    }

    #[test]
    fn implausible_extents_are_not_noted() {
        let mut e = BTreeMap::new();
        assert!(!note(&mut e, 0x1000_0000, 0x100));
        assert!(!note(&mut e, AT, 0));
        assert!(!note(&mut e, AT, EXTENT_MOST + 1));
        assert!(!note(&mut e, COVERED - 0x100, 0x200));
        assert!(e.is_empty());
    }

    #[test]
    fn a_page_finds_the_extent_on_it() {
        let mut e = BTreeMap::new();
        note(&mut e, AT + 0x8000, 0x30000);
        let page = AT / PAGE;
        assert_eq!(over_page_in(&e, page), Some((AT + 0x8000, 0x30000)));
        assert_eq!(over_page_in(&e, page + 3), Some((AT + 0x8000, 0x30000)));
        assert_eq!(over_page_in(&e, page + 4), None);
        assert_eq!(over_page_in(&e, page - 1), None);
    }

    #[test]
    fn a_copy_stops_where_the_next_structure_begins() {
        let mut e = BTreeMap::new();
        note(&mut e, AT + 0x400, 0x100);
        assert_eq!(copied_len(&e, AT, 0x1000), 0x400);
        assert_eq!(copied_len(&e, AT, 0x200), 0x200);
        // (One at the destination itself is what the copy replaces.)
        assert_eq!(copied_len(&e, AT + 0x400, 0x1000), 0x1000);
        assert_eq!(copied_len(&e, u64::MAX - 4, 0x100), 0x100);
    }
}
