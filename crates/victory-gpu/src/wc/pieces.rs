//! Declared ranges cut by the class of the memory each piece lies in
//! (`VICTORY_WC_PIECES`): the write-combined pieces stay on the card under
//! `VICTORY_WC_NO_BACK`'s rules, the rest is copied back.
//!
//! `VICTORY_WC_NO_BACK` leaves a declared range on the card only if all of
//! it lies in one write-combined region, the memory the title asked for
//! write-combined (0x2404) as memory of its own. The title's 185 MB 32-bit
//! graphics heap is a placeholder it splits into five parts of different
//! classes: 10 MB (0x1004), 1 MB (0x1404) and 27 MB (0x8404) the GPU only
//! reads, 47 MB write-combined (0x2404, at 0x15df0000) and 100 MB cached
//! and not coherent (0x2004, at 0x18cf0000). Parts of split placeholders
//! make no region (`XMemVirtualAlloc`'s placeholder path), and views over
//! the heap are declared whole, 140 to 170 MB a range from a read-only part
//! over the write-combined one into the cached one (such as 0x15b2fa00 +
//! 0x8eaf6b8), so none is left on the card and all of the write-combined
//! part's bytes are kept, compared, fetched and merged. On an RTX 5070 the
//! heap's 174 MB host copy topped the bus line, and the copy-back's line by
//! class (plan M5) put write-combined fetch and merge at about 6.6 ms a
//! frame on the relay, for 0.86 MB written into title memory.
//!
//! With the switch (and `VICTORY_WC_NO_BACK`), a declared range of
//! `VICTORY_WC_NO_BACK_KB` or more ([`super::least`]) that is not all in one
//! region is cut by class, as `super::shader_writable` cuts the GPU
//! read-only parts out: its pieces in write-combined memory (the regions and
//! the write-combined parts of split placeholders the GPU may write,
//! touching ones joined) of that size or more stay on the card, and the rest
//! is declared as before (with the read-only parts cut out for shader
//! views). Memory asked for with the GPU-uncached bit (0x40000: the title's
//! 64 KiB sync page, 0x42404, which its CPU reads and which lies right after
//! its 2.2 GB write-combined region) is never such a piece.
//!
//! What it risks is `VICTORY_WC_NO_BACK`'s (see `crate::wc`), and one thing
//! more: the least size there keeps small declared ranges, such as the
//! exposure the title reads back, coming back; here it is the piece's size
//! that counts, and a whole-heap view's write-combined piece is 47 MB
//! whatever the shader writes in it. A small result the title's CPU reads in
//! the heap's write-combined part is then stale. `VICTORY_WC_BACK_ON_READ`
//! brings what is left back for our own readers; the title's own reads are
//! not seen.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{CHANGES, REGIONS, Seen, WRITE_COMBINE, cover, cut};

/// The console's protection bits: the GPU may write (`_READWRITE` 0x2000,
/// `_EXECUTE_READWRITE` 0x10000), the CPU does not cache (0x200), the GPU
/// does not cache (0x40000).
const GPU_WRITE: u32 = 0x2000 | 0x1_0000;
const UNCACHED: u32 = 0x200;
const GPU_UNCACHED: u32 = 0x4_0000;

/// Ranges of title memory, start -> end; no two touch the same byte.
type Map = BTreeMap<u64, u64>;

/// Ranges of title memory, in order.
pub(crate) type Ranges = Vec<(u64, u64)>;

/// What the regions (`super::REGIONS`) do not say.
struct Known {
    /// Write-combined parts of split placeholders the GPU may write.
    parts: Map,
    /// Memory asked for with the GPU-uncached bit.
    uncached: Map,
}

static KNOWN: RwLock<Known> = RwLock::new(Known { parts: BTreeMap::new(), uncached: BTreeMap::new() });

/// Whether [`KNOWN`] holds anything.
static ANY: AtomicBool = AtomicBool::new(false);

/// Whether the write-combined pieces of declared ranges that are not all
/// in one region stay on the card (`VICTORY_WC_PIECES=1`, off by default;
/// with `VICTORY_AB` naming it, on and off while the title runs). Only with
/// `VICTORY_WC_NO_BACK`, whose rules it follows. Turned off, the next
/// declared write of such a piece is compared with the card's copy as it
/// is, so what shaders left there before stays there.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_WC_PIECES") && super::on()
}

/// What is known changed: the regions' change count moves, so that the
/// copies look again (`Seen`).
fn changed() {
    CHANGES.fetch_add(1, Ordering::Release);
}

/// Whether anything of `map` lies in `[from, to)`.
fn touches(map: &Map, from: u64, to: u64) -> bool {
    from < to && cover(map, from, to) != 1
}

/// Takes `[from, to)` out of both maps (`whole`: a release of the
/// allocation at `from`, which reaches at least to the end of what begins
/// there in each); whether anything changed.
fn forget(known: &mut Known, from: u64, to: u64, whole: bool) -> bool {
    let mut any = false;
    for map in [&mut known.parts, &mut known.uncached] {
        let to = if whole { to.max(map.get(&from).copied().unwrap_or(to)) } else { to };
        if touches(map, from, to) {
            cut(map, from, to);
            any = true;
        }
    }
    any
}

/// `title_memory_protected`: `[from, to)` is new memory or a commit asked
/// for as `protect`, no longer a placeholder's part; memory the GPU does
/// not cache is kept.
pub(super) fn protected(from: u64, to: u64, protect: u32) {
    let uncached = protect & GPU_UNCACHED != 0;
    if from >= to || (!uncached && !ANY.load(Ordering::Relaxed)) {
        return;
    }
    // (Most of the title's calls touch nothing known.)
    if !uncached {
        let known = KNOWN.read().unwrap_or_else(|e| e.into_inner());
        if !touches(&known.parts, from, to) && !touches(&known.uncached, from, to) {
            return;
        }
    }
    let mut known = KNOWN.write().unwrap_or_else(|e| e.into_inner());
    let known = &mut *known;
    forget(known, from, to, false);
    if uncached {
        known.uncached.insert(from, to);
    }
    ANY.store(!known.parts.is_empty() || !known.uncached.is_empty(), Ordering::Relaxed);
    changed();
}

/// `title_memory_class`: the title split a placeholder and asked for
/// `[from, to)` as `protect` (five calls for the 32-bit graphics heap).
pub(super) fn part(from: u64, to: u64, protect: u32) {
    if from >= to {
        return;
    }
    let wc = protect & WRITE_COMBINE != 0 && protect & GPU_WRITE != 0 && protect & (UNCACHED | GPU_UNCACHED) == 0;
    let uncached = protect & GPU_UNCACHED != 0;
    let mut known = KNOWN.write().unwrap_or_else(|e| e.into_inner());
    let known = &mut *known;
    let mut any = forget(known, from, to, false);
    if wc {
        known.parts.insert(from, to);
        any = true;
    }
    if uncached {
        known.uncached.insert(from, to);
        any = true;
    }
    ANY.store(!known.parts.is_empty() || !known.uncached.is_empty(), Ordering::Relaxed);
    if any {
        changed();
    }
}

/// `title_memory_unprotected`: the title freed or decommitted `[from, to)`
/// (`whole`: released the allocation at `from`).
pub(super) fn unprotected(from: u64, to: u64, whole: bool) {
    if !ANY.load(Ordering::Relaxed) {
        return;
    }
    {
        let known = KNOWN.read().unwrap_or_else(|e| e.into_inner());
        let reach = |map: &Map| touches(map, from, if whole { to.max(map.get(&from).copied().unwrap_or(to)) } else { to });
        if !reach(&known.parts) && !reach(&known.uncached) {
            return;
        }
    }
    let mut known = KNOWN.write().unwrap_or_else(|e| e.into_inner());
    let known = &mut *known;
    if forget(known, from, to, whole) {
        ANY.store(!known.parts.is_empty() || !known.uncached.is_empty(), Ordering::Relaxed);
        changed();
    }
}

/// The ranges of `map` in `[from, to)`, in order and cut to it.
fn within(map: &Map, from: u64, to: u64) -> Ranges {
    let mut out: Ranges =
        map.range(..to).rev().take_while(|&(_, &e)| e > from).map(|(&s, &e)| (s.max(from), e.min(to))).collect();
    out.reverse();
    out
}

/// `pieces` (in order, apart) without what `holes` (in order, apart) hold.
fn minus(pieces: Ranges, holes: &[(u64, u64)]) -> Ranges {
    if holes.is_empty() {
        return pieces;
    }
    let mut out = Ranges::with_capacity(pieces.len() + holes.len());
    for (mut from, to) in pieces {
        let first = holes.partition_point(|&(_, b)| b <= from);
        for &(a, b) in &holes[first..] {
            if a >= to {
                break;
            }
            if a > from {
                out.push((from, a));
            }
            from = from.max(b);
        }
        if from < to {
            out.push((from, to));
        }
    }
    out
}

/// The write-combined pieces of `[from, to)`, of either kind, in order,
/// those that touch joined, memory the GPU does not cache cut out.
fn write_combined(from: u64, to: u64) -> Ranges {
    let mut all = within(&REGIONS.read().unwrap_or_else(|e| e.into_inner()), from, to);
    let uncached = {
        let known = KNOWN.read().unwrap_or_else(|e| e.into_inner());
        all.extend(within(&known.parts, from, to));
        within(&known.uncached, from, to)
    };
    all.sort_unstable();
    let mut joined = Ranges::with_capacity(all.len());
    for (a, b) in all {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    minus(joined, &uncached)
}

/// With [`on`]: a declared range `[address, address + len)` of a copy of
/// `[start, start + copy_len)` cut by class, as (the write-combined pieces
/// that stay on the card, the rest, which is copied back), if any piece
/// stays. The caller has the copy in the card's memory and watched, as for
/// `super::left_on_card`, which it asked first.
pub(crate) fn cut_by_class(seen: &Seen, start: u64, copy_len: u64, address: u64, len: u64) -> Option<(Ranges, Ranges)> {
    if !on() {
        return None;
    }
    let found = pieces(seen, start, copy_len, address, len, super::least())?;
    #[cfg(feature = "diagnostics")]
    count(&found.0, &found.1);
    Some(found)
}

/// [`cut_by_class`] but for the switch, with `least` the least range and
/// piece left on the card.
fn pieces(seen: &Seen, start: u64, copy_len: u64, address: u64, len: u64, least: u64) -> Option<(Ranges, Ranges)> {
    let least = least.max(1);
    if len < least {
        return None;
    }
    let changes = CHANGES.load(Ordering::Acquire);
    if changes == 0 {
        return None;
    }
    // Most copies hold no write-combined memory at all: found once per
    // change of what is known. (A change between the load and the look is
    // found by the next call.)
    let known = seen.1.load(Ordering::Relaxed);
    let touched = if known >> 1 == changes {
        known & 1 != 0
    } else {
        let (from, to) = (start, start.saturating_add(copy_len));
        let touched = touches(&REGIONS.read().unwrap_or_else(|e| e.into_inner()), from, to)
            || touches(&KNOWN.read().unwrap_or_else(|e| e.into_inner()).parts, from, to);
        seen.1.store(changes << 1 | u64::from(touched), Ordering::Relaxed);
        touched
    };
    if !touched {
        return None;
    }
    let end = address.saturating_add(len);
    let left: Ranges = write_combined(address, end).into_iter().filter(|&(a, b)| b - a >= least).collect();
    if left.is_empty() {
        return None;
    }
    let back = minus(vec![(address, end)], &left);
    Some((left, back))
}

/// Since the last frame-rate line: declared ranges cut by class with a
/// piece left on the card, the pieces left, their bytes, and the bytes of
/// the same ranges copied back.
#[cfg(feature = "diagnostics")]
static CUT: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

#[cfg(feature = "diagnostics")]
fn count(left: &[(u64, u64)], back: &[(u64, u64)]) {
    let bytes = |r: &[(u64, u64)]| r.iter().map(|&(a, b)| b - a).sum::<u64>();
    for (i, n) in [1, left.len() as u64, bytes(left), bytes(back)].into_iter().enumerate() {
        CUT[i].fetch_add(n, Ordering::Relaxed);
    }
}

/// The frame-rate line's part ([`on`]): what was left on the card per
/// frame, and the write-combined parts of split placeholders known.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [ranges, pieces_left, bytes_left, bytes_back] = CUT.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if !on() && ranges == 0 {
        return;
    }
    let (parts, known) = {
        let known = KNOWN.read().unwrap_or_else(|e| e.into_inner());
        (known.parts.len(), known.parts.iter().map(|(s, e)| e - s).sum::<u64>())
    };
    tracing::info!(
        "declared ranges cut by memory class per frame (VICTORY_WC_PIECES {}, pieces of {} KiB and up): {:.1} ranges with \
         write-combined pieces left on the card, {:.1} pieces, {:.1} MB left, not compared nor copied back; {:.1} MB of the same \
         ranges copied back; {parts} write-combined parts of split placeholders of {} MB known",
        if on() { "on" } else { "off" },
        super::least() >> 10,
        ranges as f64 / frames,
        pieces_left as f64 / frames,
        bytes_left as f64 / 1048576.0 / frames,
        bytes_back as f64 / 1048576.0 / frames,
        known >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holes_are_taken_out_of_pieces() {
        let pieces = vec![(0x1000, 0x5000), (0x8000, 0x9000)];
        assert_eq!(minus(pieces.clone(), &[]), pieces);
        assert_eq!(minus(pieces.clone(), &[(0x2000, 0x3000)]), [(0x1000, 0x2000), (0x3000, 0x5000), (0x8000, 0x9000)]);
        assert_eq!(minus(pieces.clone(), &[(0, 0x1800), (0x4800, 0x8800)]), [(0x1800, 0x4800), (0x8800, 0x9000)]);
        assert_eq!(minus(pieces.clone(), &[(0, 0x10000)]), []);
        assert_eq!(minus(pieces, &[(0x5000, 0x8000)]), [(0x1000, 0x5000), (0x8000, 0x9000)], "between them");
        assert_eq!(minus(vec![(0x1000, 0x9000)], &[(0x1000, 0x2000), (0x8000, 0x9000)]), [(0x2000, 0x8000)]);
    }

    /// The 32-bit graphics heap's layout, through the functions the title's
    /// calls reach, at addresses no other test uses (the lists are the
    /// process's): a view over the heap leaves its write-combined part on
    /// the card and copies back the rest.
    #[test]
    fn a_view_over_a_split_placeholder_leaves_its_write_combined_part() {
        let base = 0x7900_0000_0000usize;
        let at = |o: usize| (base + o) as u64;
        const MB: usize = 1 << 20;
        crate::wc::title_memory_class(base, MB, 0x8404);
        crate::wc::title_memory_class(base + MB, 3 * MB, 0x2404);
        crate::wc::title_memory_class(base + 4 * MB, 4 * MB, 0x2004);
        let seen = Seen::default();
        let copy = (at(0), (8 * MB) as u64);
        let (left, back) = pieces(&seen, copy.0, copy.1, at(MB / 2), (6 * MB) as u64, MB as u64).expect("a piece left");
        assert_eq!(left, [(at(MB), at(4 * MB))]);
        assert_eq!(back, [(at(MB / 2), at(MB)), (at(4 * MB), at(6 * MB + MB / 2))]);
        // No region: `VICTORY_WC_NO_BACK`'s own rule leaves nothing.
        assert!(!crate::wc::holds(at(MB), at(4 * MB)));
        // Under the least size: the piece, or the range.
        assert!(pieces(&seen, copy.0, copy.1, at(0), (8 * MB) as u64, (4 * MB) as u64).is_none());
        assert!(pieces(&seen, copy.0, copy.1, at(MB), (MB / 2) as u64, MB as u64).is_none());
        // Inside the cached part only.
        assert!(pieces(&seen, copy.0, copy.1, at(4 * MB), (4 * MB) as u64, MB as u64).is_none());
        // The part released (from its own start, not in `RESERVED`).
        crate::wc::title_memory_unprotected(base + MB, 0);
        assert!(pieces(&seen, copy.0, copy.1, at(0), (8 * MB) as u64, MB as u64).is_none());
        crate::wc::title_memory_unprotected(base, 8 * MB);
    }

    /// Memory the GPU does not cache (the title's sync page) right after a
    /// write-combined region is no piece of it, nor is a part asked for so.
    #[test]
    fn memory_the_gpu_does_not_cache_is_never_a_piece() {
        let base = 0x7800_0000_0000usize;
        let at = |o: usize| (base + o) as u64;
        const MB: usize = 1 << 20;
        crate::wc::title_memory_protected(base, 2 * MB, 0x2404, true);
        crate::wc::title_memory_protected(base + 2 * MB, 0x1_0000, 0x4_2404, true);
        crate::wc::title_memory_protected(base + 2 * MB + 0x1_0000, MB, 0x2004, true);
        let seen = Seen::default();
        let copy = (at(0), (4 * MB) as u64);
        let (left, back) = pieces(&seen, copy.0, copy.1, at(MB), (2 * MB) as u64, MB as u64).expect("a piece left");
        assert_eq!(left, [(at(MB), at(2 * MB))]);
        assert_eq!(back, [(at(2 * MB), at(3 * MB))], "the sync page and the cached memory after it come back");
        // A split part asked for the same way.
        crate::wc::title_memory_class(base + 3 * MB, MB, 0x4_2404);
        assert!(pieces(&seen, copy.0, copy.1, at(3 * MB), MB as u64, MB as u64).is_none());
        // A copy that holds no write-combined memory looks no further, and
        // finds it once some is asked for.
        let other = Seen::default();
        let far = (at(8 * MB), (2 * MB) as u64);
        assert!(pieces(&other, far.0, far.1, far.0, far.1, MB as u64).is_none());
        crate::wc::title_memory_class(base + 8 * MB, 2 * MB, 0x2404);
        assert_eq!(pieces(&other, far.0, far.1, far.0, far.1, MB as u64).map(|p| p.0), Some(vec![(far.0, far.0 + far.1)]));
        crate::wc::title_memory_unprotected(base + 8 * MB, 2 * MB);
        crate::wc::title_memory_unprotected(base + 3 * MB, MB);
        crate::wc::title_memory_unprotected(base, 0);
        crate::wc::title_memory_unprotected(base + 2 * MB, 0);
        crate::wc::title_memory_unprotected(base + 2 * MB + 0x1_0000, 0);
    }
}
