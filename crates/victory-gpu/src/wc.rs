//! Title memory the title asked for write-combined, and what shaders write
//! in copies of it that stays on the card (`VICTORY_WC_NO_BACK`).
//!
//! The console's protection bit 0x400 asks for memory the CPU writes and
//! the GPU reads: the CPU's reads of it are uncached on the console too, and
//! results the CPU reads go to cacheable memory. `crate::shadow`'s
//! write-back of shader writes (`Shadow::gpu_writes`: the snapshot or the
//! card's copy of the range before the submission, the compare after it,
//! the fetch of the pieces that differ and their merge into title memory)
//! keeps title memory the newest for the title's CPU. In write-combined
//! memory that CPU does not read, so with the switch the write-back of big
//! declared ranges there is left out from the start.
//!
//! Sources (ports, GPL-3.0):
//! - trustno1-coder/VIctory-NVIDIA `shadow.rs` `VICTORY_WC_NO_BACK` (the
//!   early return in `gpu_writes`, the region list): of what a gameplay
//!   frame compared there, seven of the eight largest ranges, about 360 of
//!   730 MB a frame, lay in write-combined memory (protection 0x2404: 2.2
//!   and 3.2 GB), and 36 MB a frame of it came back. With every such copy
//!   left on the card the 4070 SUPER's cutscenes went near black (run
//!   xd-wcnoback): small results the title reads back, such as exposure,
//!   came back stale. Hence the least size.
//! - kylepelham/El1xr `wc_skip.rs`, commit 00950ac41389
//!   (`VICTORY_SKIP_WC_BACK`, keep 1 MiB; from Peppacodes/playablegames-peppa
//!   and fxceless/victory-fork #868, #1379): the declared range, not the
//!   copy, must be over the least size (here: at least it) and lie in one
//!   write-combined region. It left only the fetch and merge out: "prep -7 ms", 21.5 ->
//!   24.6 fps, "7.3 ms less CPU time per frame" (RTX 5090, Ryzen 9 9950X3D).
//! - ReZOnGithub/VIctory-lap `VICTORY_LAND_NOT_KB` left big ranges'
//!   write-back out whatever the memory: 17.5 -> 20.7 fps at 1 MB, but at
//!   64 KB ray tracing broke and with nothing landed the picture went white.
//!
//! What it risks (picture first: compare screenshots of the opening
//! cutscene and a gameplay route with the switch off and on, as
//! `scripts/autotest.ps1` takes them, and watch exposure, black cutscenes,
//! particles and reflections):
//! - The title's CPU reading what shaders wrote there reads older bytes.
//! - A page the title's CPU writes goes up whole from title memory (64 KiB
//!   for copies in the card's memory) and takes back what shaders wrote in
//!   it: mixed pages lose the shaders' bytes.
//! - Another host copy of the same bytes (a texture placed there, a smaller
//!   buffer's copy, a copy made again for a buffer made again) is made from
//!   title memory and does not see them. (Windows that hold such bytes are
//!   not let go when idle.)
//! - Root views declare their range to the copy's end (`VICTORY_ROOT_UAV_MB`
//!   cuts it): a small result written through one counts as big.
//! - Memory the write watch stops answering for is copied whole again at
//!   each refresh: only copies whose memory is watched (by the kernel or the
//!   guards) when the range is declared are left on the card.

use std::collections::BTreeMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The console's write-combined protection bit.
pub(crate) const WRITE_COMBINE: u32 = 0x400;

/// Title memory asked for write-combined, as start -> end; no two touch
/// the same byte.
static REGIONS: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());

/// Every reservation `XMemVirtualAlloc` made, as start -> end: what a
/// release of the whole allocation lets go.
static RESERVED: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());

/// Changes of [`REGIONS`] so far: what a copy found of them ([`Seen`]) holds
/// until the next.
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// Since the last frame-rate line: declared ranges left on the card, and
/// their bytes.
static LEFT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Whether what shaders write in copies in the card's memory of
/// write-combined title memory stays on the card (on by default;
/// `VICTORY_WC_NO_BACK=0` turns it off; with `VICTORY_AB` naming it, on and
/// off while the title runs). On an RTX 5070 it took 2.2 ms off the frame,
/// 4.1 ms off the submitting thread and 30 ms of CPU a frame (about 1,170
/// declared ranges a frame left on the card), with the same picture. Turned off, the next declared write is
/// snapshotted from the card's copy as it is, so what shaders left there
/// before stays there.
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_WC_NO_BACK")
}

/// The least declared range left on the card, in bytes
/// (`VICTORY_WC_NO_BACK_KB`, 1024 by default; read once): smaller ranges,
/// such as the exposure the title reads back, still come back (see the
/// file). 0 leaves every range, which made cutscenes near black upstream.
pub(crate) fn least() -> u64 {
    static LEAST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LEAST.get_or_init(|| {
        std::env::var("VICTORY_WC_NO_BACK_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024) * 1024
    })
}

/// `XMemVirtualAlloc` gave `[at, at + len)`; `protect` is what the title
/// asked for (the console's bits, before the host's are kept), `reserved`
/// whether this was a new reservation (not a commit inside one).
pub fn title_memory_protected(at: usize, len: usize, protect: u32, reserved: bool) {
    if at == 0 || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at.saturating_add(len) as u64);
    if reserved {
        let mut all = RESERVED.write().unwrap_or_else(|e| e.into_inner());
        cut(&mut all, from, to);
        all.insert(from, to);
    }
    let wc = protect & WRITE_COMBINE != 0;
    // Most of the title's calls touch no region and ask for none, or commit
    // write-combined memory inside a region that is.
    let was = cover(&REGIONS.read().unwrap_or_else(|e| e.into_inner()), from, to);
    let unchanged = if wc { was == 2 } else { was == 1 };
    if unchanged {
        return;
    }
    let mut regions = REGIONS.write().unwrap_or_else(|e| e.into_inner());
    // A new reservation is new memory; a commit inside one is what it asks
    // for from now on.
    cut(&mut regions, from, to);
    if wc {
        // One region with those it touches: a range over two counts as
        // neither's.
        let start = match regions.range(..from).next_back() {
            Some((&start, &end)) if end == from => start,
            _ => from,
        };
        let end = regions.remove(&to).unwrap_or(to);
        regions.insert(start, end);
    }
    CHANGES.fetch_add(1, Ordering::Release);
}

/// The title frees or decommits `[at, at + len)` (`len` 0: releases the
/// whole allocation at `at`).
pub fn title_memory_unprotected(at: usize, len: usize) {
    let from = at as u64;
    let to = if len != 0 {
        at.saturating_add(len) as u64
    } else {
        match RESERVED.write().unwrap_or_else(|e| e.into_inner()).remove(&from) {
            Some(end) => end,
            // Not one of ours: the region that begins there, if any.
            None => from + 1,
        }
    };
    let mut regions = REGIONS.write().unwrap_or_else(|e| e.into_inner());
    let to = if len == 0 { to.max(regions.get(&from).copied().unwrap_or(to)) } else { to };
    if cover(&regions, from, to) != 1 {
        cut(&mut regions, from, to);
        CHANGES.fetch_add(1, Ordering::Release);
    }
}

/// Takes `[from, to)` out of `map`'s ranges: those it overlaps keep their
/// parts before and after it.
fn cut(map: &mut BTreeMap<u64, u64>, from: u64, to: u64) {
    let hit: Vec<(u64, u64)> = map.range(..to).rev().take_while(|&(_, &end)| end > from).map(|(&s, &e)| (s, e)).collect();
    for (start, end) in hit {
        map.remove(&start);
        if start < from {
            map.insert(start, from);
        }
        if end > to {
            map.insert(to, end);
        }
    }
}

/// How much of `[from, to)` `regions` hold: 1 none of it, 2 all of it in
/// one region, 3 part of it.
fn cover(regions: &BTreeMap<u64, u64>, from: u64, to: u64) -> u64 {
    match regions.range(..to).next_back() {
        Some((&start, &end)) if start <= from && to <= end => 2,
        Some((_, &end)) if end > from => 3,
        _ => 1,
    }
}

/// Whether all of `[from, to)` lies in one write-combined region.
fn holds(from: u64, to: u64) -> bool {
    cover(&REGIONS.read().unwrap_or_else(|e| e.into_inner()), from, to) == 2
}

/// What a copy found of the regions: the [`CHANGES`] it looked at, and how
/// much of its title memory they hold ([`cover`]), packed in one word (0:
/// not looked yet). Saves the lock for copies outside write-combined
/// memory and for those wholly inside.
#[derive(Default)]
pub(crate) struct Seen(AtomicU64);

/// Whether shaders' writes to `[address, address + len)` of a copy in the
/// card's memory of `[start, start + copy_len)` stay on the card: the
/// switch is on, the range is at least [`least`] and lies in one
/// write-combined region. Counted for the frame-rate line when they do.
pub(crate) fn left_on_card(seen: &Seen, start: u64, copy_len: u64, address: u64, len: u64) -> bool {
    if !on() || !lies_in(seen, start, copy_len, address, len, least()) {
        return false;
    }
    LEFT[0].fetch_add(1, Ordering::Relaxed);
    LEFT[1].fetch_add(len, Ordering::Relaxed);
    true
}

/// [`left_on_card`] but for the switch: a range of `least` bytes or more in
/// one region.
fn lies_in(seen: &Seen, start: u64, copy_len: u64, address: u64, len: u64, least: u64) -> bool {
    if len < least.max(1) {
        return false;
    }
    let changes = CHANGES.load(Ordering::Acquire);
    if changes == 0 {
        return false;
    }
    // (A change between the load and the look is found by the next call:
    // the regions read are as new as `changes` or newer.)
    let known = seen.0.load(Ordering::Relaxed);
    let cover = if known >> 2 == changes {
        known & 3
    } else {
        let cover = cover(&REGIONS.read().unwrap_or_else(|e| e.into_inner()), start, start + copy_len);
        seen.0.store(changes << 2 | cover, Ordering::Relaxed);
        cover
    };
    match cover {
        2 => true,
        3 => holds(address, address + len),
        _ => false,
    }
}

/// The frame-rate line's part: what was left on the card per frame, and the
/// write-combined memory known.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [ranges, bytes] = [0, 1].map(|i| LEFT[i].swap(0, Ordering::Relaxed));
    if !on() && ranges == 0 {
        return;
    }
    let (regions, known) = {
        let regions = REGIONS.read().unwrap_or_else(|e| e.into_inner());
        (regions.len(), regions.iter().map(|(s, e)| e - s).sum::<u64>())
    };
    tracing::info!(
        "write-combined title memory per frame (VICTORY_WC_NO_BACK {}, ranges of {} KiB and up): {:.1} declared ranges of shader writes \
         left on the card, {:.1} MB, not compared nor copied back; {regions} regions of {} MB known",
        if on() { "on" } else { "off" },
        least() >> 10,
        ranges as f64 / frames,
        bytes as f64 / 1048576.0 / frames,
        known >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_keep_what_is_around() {
        let mut map = BTreeMap::from([(0x1000, 0x5000), (0x8000, 0x9000)]);
        cut(&mut map, 0x2000, 0x3000);
        assert_eq!(map, BTreeMap::from([(0x1000, 0x2000), (0x3000, 0x5000), (0x8000, 0x9000)]));
        cut(&mut map, 0x4000, 0x8800);
        assert_eq!(map, BTreeMap::from([(0x1000, 0x2000), (0x3000, 0x4000), (0x8800, 0x9000)]));
        cut(&mut map, 0, 0x10000);
        assert!(map.is_empty());
    }

    #[test]
    fn a_range_counts_inside_one_region_only() {
        let map = BTreeMap::from([(0x10000, 0x20000), (0x20000, 0x30000)]);
        assert_eq!(cover(&map, 0x10000, 0x20000), 2);
        assert_eq!(cover(&map, 0x18000, 0x19000), 2);
        // Over two regions that touch: part, so not left on the card.
        assert_eq!(cover(&map, 0x1f000, 0x21000), 3);
        assert_eq!(cover(&map, 0x2f000, 0x31000), 3);
        assert_eq!(cover(&map, 0x8000, 0x11000), 3);
        assert_eq!(cover(&map, 0x30000, 0x31000), 1);
        assert_eq!(cover(&map, 0x8000, 0x10000), 1);
    }

    /// Through the functions the title's calls reach, at addresses no other
    /// test uses (the lists are the process's).
    #[test]
    fn regions_follow_the_titles_calls() {
        let base = 0x7e00_0000_0000usize;
        let at = |o: usize| (base + o) as u64;
        title_memory_protected(base, 0x100_0000, 0x404, true);
        assert!(holds(at(0), at(0x100_0000)));
        // Commits inside it that are write-combined too leave it one, and
        // so does a reservation right after it.
        title_memory_protected(base + 0x40_0000, 0x10_0000, 0x404, false);
        title_memory_protected(base + 0x100_0000, 0x10_0000, 0x2404, true);
        assert!(holds(at(0), at(0x110_0000)));
        title_memory_unprotected(base + 0x100_0000, 0);
        assert!(holds(at(0), at(0x100_0000)));
        assert!(!holds(at(0xff_0000), at(0x101_0000)));
        // A commit inside it that is not write-combined.
        title_memory_protected(base + 0x10_0000, 0x1000, 0x4, false);
        assert!(!holds(at(0x10_0000), at(0x10_1000)));
        assert!(holds(at(0x20_0000), at(0x30_0000)));
        assert!(!holds(at(0), at(0x20_0000)));
        // Decommitted in part, then released whole.
        title_memory_unprotected(base + 0x80_0000, 0x1000);
        assert!(!holds(at(0x80_0000), at(0x80_1000)));
        title_memory_unprotected(base, 0);
        assert!(!holds(at(0x20_0000), at(0x30_0000)));
        // Memory asked for again at the address, not write-combined.
        title_memory_protected(base, 0x100_0000, 0x404, true);
        title_memory_protected(base, 0x100_0000, 0x4, true);
        assert!(!holds(at(0), at(0x1000)));
    }

    #[test]
    fn a_copy_finds_the_regions_again_after_a_change() {
        let base = 0x7d00_0000_0000usize;
        let at = |o: usize| (base + o) as u64;
        let seen = Seen::default();
        let copy = (at(0), 0x40_0000);
        title_memory_protected(base, 0x40_0000, 0x4, true);
        assert!(!lies_in(&seen, copy.0, copy.1, at(0), 0x20_0000, 1 << 20));
        // Asked for write-combined later (a commit): the copy's answer was
        // of older regions.
        title_memory_protected(base, 0x40_0000, 0x2404, false);
        assert!(lies_in(&seen, copy.0, copy.1, at(0), 0x20_0000, 1 << 20));
        // Under the least size: it comes back.
        assert!(!lies_in(&seen, copy.0, copy.1, at(0), 0x8_0000, 1 << 20));
        // Half of the copy no longer: ranges are looked at one by one.
        title_memory_protected(base + 0x20_0000, 0x20_0000, 0x4, false);
        assert!(lies_in(&seen, copy.0, copy.1, at(0), 0x20_0000, 1 << 20));
        assert!(!lies_in(&seen, copy.0, copy.1, at(0x10_0000), 0x20_0000, 1 << 20));
        assert!(!lies_in(&seen, copy.0, copy.1, at(0x20_0000), 0x20_0000, 1 << 20));
        title_memory_unprotected(base, 0);
        assert!(!lies_in(&seen, copy.0, copy.1, at(0), 0x20_0000, 1 << 20));
    }
}
