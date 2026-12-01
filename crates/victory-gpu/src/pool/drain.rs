//! Sparse texture blocks drained (`VICTORY_BLOCK_DRAIN=1`; off by default,
//! also by `VICTORY_AB`), and what the blocks hold, for the memory line.
//!
//! A block goes back to the system only once its last piece has gone
//! ([`super::Pool::rested`], [`super::Pool::trim_stale`]); a hole in a block
//! that still holds one texture is the card's memory in use all the same.
//! The player's hour of 1 Dec 2026 (RTX 5070, budget 10,990 MB): 4,608 to
//! 5,248 MB of texture blocks, of which 1,050 to 1,850 MB lay free in them
//! (a quarter to a third), while the system counted 10.1 to 10.86 GB of the
//! card in use. The idle sweep weighs the card's use with every free byte of
//! the blocks taken off (`crate::resource::let_go_idle`), so by its count the
//! card stood under its line and nothing went; the system's count stood
//! within 2 % of the budget, where it starts moving memory into the PC's.
//! The copies are let go at random as they go idle and are made again
//! wherever the first hole fits: the holes spread over every block.
//!
//! With the switch, once a second while the system counts the card at
//! [`LINE_PERCENT`] of its budget or more: the sparsest blocks that hold
//! something, at most [`share`] of a block (25 % unless
//! `VICTORY_BLOCK_DRAIN_PERCENT` says another, 5 to 75), are marked, at most
//! [`MOST`] at a time. New pieces are not cut from a marked block, and the
//! idle sweep lets go of the host copies in one that have been idle
//! `VICTORY_BLOCK_DRAIN_IDLE_MS` (5,000: the sweep's own time between 88
//! and 95 % of the budget) and that no list and no slot holds
//! (`crate::resource::drain`). An emptied block goes back as any empty one;
//! its textures, made again at their next use, land in the fuller blocks. A
//! block that has not emptied in [`GIVE_UP_MS`] (a slot shows one of its
//! textures, or a draw reads it) is unmarked and left alone for
//! [`REST_MS`]. Under the line every mark goes, and nothing is drained.
//!
//! What it costs: a copy let go is made and uploaded again at its next use,
//! as one the sweep lets go; at most [`MOST`] blocks of a quarter held, 128
//! MB, at a time. What it gives: the holes of the blocks drained back to the
//! system's count. Our own room test (`crate::resource::room`) takes the
//! blocks' free bytes off the use already, so the textures made do not
//! change; the system's count, which decides what goes to the PC's memory,
//! comes down. The idea is a compacting allocator's (XCL 8cf249e5 takes new
//! tiles from the fullest heap and leaves draining ones alone), done here by
//! letting go instead of moving: a copy of a texture the title fills is
//! made again from title memory.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Pool, lock};

/// The share of its budget the system's count of the card's use must reach
/// before any block is drained.
pub(super) const LINE_PERCENT: u64 = 85;

/// Blocks marked at a time, at most.
pub(super) const MOST: usize = 8;

/// A marked block that has not emptied in this time is unmarked (ms).
pub(super) const GIVE_UP_MS: u64 = 30_000;

/// And not marked again for this time (ms).
pub(super) const REST_MS: u64 = 300_000;

/// Blocks the drain may name: one bit each ([`marked`]); a block past them
/// is never drained (4,096 blocks are 256 GiB).
const BITS: usize = 4096;

/// Which blocks are marked, for questions asked without the pool's lock.
static MARKED: [AtomicU64; BITS / 64] = [const { AtomicU64::new(0) }; BITS / 64];

/// Whether the switch is on.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_BLOCK_DRAIN")
}

/// `VICTORY_BLOCK_DRAIN_PERCENT` as written: the most a block may hold to be
/// drained, in percent of a block; 25 when unset or not a number, held to 5
/// to 75.
pub(super) fn percent_from(text: Option<&str>) -> u64 {
    text.and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(25).clamp(5, 75)
}

/// [`percent_from`], read once.
fn share() -> u64 {
    static PERCENT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PERCENT.get_or_init(|| percent_from(std::env::var("VICTORY_BLOCK_DRAIN_PERCENT").ok().as_deref()))
}

/// `VICTORY_BLOCK_DRAIN_IDLE_MS` as written: how long a copy in a marked
/// block must have been idle to go, 5,000 when unset or not a number, held
/// to 1,500 (the sweep's shortest) to 600,000 (its longest).
pub(crate) fn idle_ms_from(text: Option<&str>) -> u64 {
    text.and_then(|t| t.trim().parse::<u64>().ok()).unwrap_or(5_000).clamp(1_500, 600_000)
}

/// [`idle_ms_from`], read once.
pub(crate) fn idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| idle_ms_from(std::env::var("VICTORY_BLOCK_DRAIN_IDLE_MS").ok().as_deref()))
}

/// Since the start: blocks marked, marked blocks that emptied, marked
/// blocks given up; host copies the sweep let go from marked blocks and
/// their bytes (`crate::resource::drain`).
pub(crate) static DRAINED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// What a mark pass did: blocks marked now, given up. (A marked block that
/// empties is unmarked by [`super::Pool::settle`], [`emptied`].)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Marks {
    pub(super) marked: usize,
    pub(super) given_up: usize,
}

impl<B: Clone> Pool<B> {
    /// Once a second: with `drain` (the switch on and the card at its line)
    /// unmarks the marked blocks that held out [`GIVE_UP_MS`] and marks the
    /// sparsest that hold something, at most `percent` of a block and not
    /// resting from a mark, until [`MOST`] are; without it unmarks every
    /// block. (Those that emptied were unmarked as they did.)
    pub(super) fn drain_marks(&mut self, drain: bool, percent: u64, now: u64) -> Marks {
        self.settle(now);
        let size = self.block();
        let mut marks = Marks::default();
        let mut marked = 0;
        for block in self.blocks.iter_mut().flatten() {
            if block.draining == 0 {
                continue;
            }
            if !drain {
                block.draining = 0;
            } else if now.saturating_sub(block.draining) >= GIVE_UP_MS {
                block.draining = 0;
                block.drain_rest = now + REST_MS;
                marks.given_up += 1;
            } else {
                marked += 1;
            }
        }
        if drain && marked < MOST {
            let most = size / 100 * percent;
            let mut sparse: Vec<(u64, usize)> = self
                .blocks
                .iter()
                .enumerate()
                .take(BITS)
                .filter_map(|(i, b)| {
                    let b = b.as_ref()?;
                    let held = size.saturating_sub(b.free.free());
                    (b.draining == 0 && held > 0 && held <= most && now >= b.drain_rest).then_some((held, i))
                })
                .collect();
            sparse.sort_unstable();
            for &(_, i) in sparse.iter().take(MOST - marked) {
                if let Some(b) = self.blocks[i].as_mut() {
                    // (0 says "not marked": a mark at time 0 is 1.)
                    b.draining = now.max(1);
                    marks.marked += 1;
                }
            }
        }
        // The bits, for [`marked`].
        let mut bits = [0u64; BITS / 64];
        for (i, block) in self.blocks.iter().enumerate().take(BITS) {
            if block.as_ref().is_some_and(|b| b.draining != 0) {
                bits[i / 64] |= 1 << (i % 64);
            }
        }
        for (word, bits) in MARKED.iter().zip(bits) {
            word.store(bits, Ordering::Relaxed);
        }
        marks
    }

    /// The blocks by what they hold, in five classes: empty, up to a quarter of
    /// a block, to a half, to three quarters, more; for each the blocks and
    /// their free bytes (a piece still resting counts as held), then the
    /// blocks marked and their free bytes.
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    pub(super) fn occupancy(&self) -> [u64; 12] {
        let size = self.block;
        let mut out = [0u64; 12];
        if size == 0 {
            return out;
        }
        for b in self.blocks.iter().flatten() {
            let free = b.free.free();
            let held = size.saturating_sub(free);
            let class = if held == 0 { 0 } else { 1 + ((held - 1) * 4 / size).min(3) as usize };
            out[class * 2] += 1;
            out[class * 2 + 1] += free;
            if b.draining != 0 {
                out[10] += 1;
                out[11] += free;
            }
        }
        out
    }
}

/// Marks and unmarks the texture blocks (once a second, from
/// [`super::room`]): `memory` is the card's budget and use as the system
/// counts them.
pub(super) fn tick(memory: Option<[u64; 4]>) {
    let at_line = |[budget, used, ..]: [u64; 4]| u128::from(used) * 100 >= u128::from(budget) * u128::from(LINE_PERCENT);
    let drain = on() && memory.is_some_and(at_line);
    // Nothing to unmark and nothing to mark: the lock is not taken.
    if !drain && MARKED.iter().all(|w| w.load(Ordering::Relaxed) == 0) {
        return;
    }
    let marks = lock(&super::TEXTURES).drain_marks(drain, share(), super::now());
    DRAINED[0].fetch_add(marks.marked as u64, Ordering::Relaxed);
    DRAINED[2].fetch_add(marks.given_up as u64, Ordering::Relaxed);
}

/// Marked block `block` emptied (its last piece rested, under the pool's
/// lock): unmarked, before it can go and its place be used again, and
/// counted.
pub(super) fn emptied(block: usize) {
    if block < BITS {
        MARKED[block / 64].fetch_and(!(1 << (block % 64)), Ordering::Relaxed);
    }
    DRAINED[1].fetch_add(1, Ordering::Relaxed);
}

/// Whether block `block` is marked.
fn marked(block: usize) -> bool {
    block < BITS && MARKED[block / 64].load(Ordering::Relaxed) & (1 << (block % 64)) != 0
}

/// Every texture in a block: its block, and the title texture it is the
/// host copy of (0: not told yet, [`owner`]); by the texture's address.
static PIECES: Mutex<Option<HashMap<usize, (u32, usize)>>> = Mutex::new(None);

fn pieces() -> std::sync::MutexGuard<'static, Option<HashMap<usize, (u32, usize)>>> {
    PIECES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Texture `texture` was made in block `block` ([`super::texture`]).
pub(super) fn made_in(texture: usize, block: usize) {
    pieces().get_or_insert_with(HashMap::new).insert(texture, (u32::try_from(block).unwrap_or(u32::MAX), 0));
}

/// Texture `texture`'s piece came back: it is gone.
pub(super) fn gone(texture: usize) {
    if let Some(map) = pieces().as_mut() {
        map.remove(&texture);
    }
}

/// Host texture `texture` is the host copy of title texture `owner`
/// (`crate::resource`'s `hosted`): a texture not in a block is not noted.
pub(crate) fn owner(texture: usize, owner: usize) {
    if let Some(entry) = pieces().as_mut().and_then(|map| map.get_mut(&texture)) {
        entry.1 = owner;
    }
}

/// The textures in marked blocks whose owner is known: (texture, owner).
/// None while no block is marked.
pub(crate) fn owners() -> Vec<(usize, usize)> {
    if MARKED.iter().all(|w| w.load(Ordering::Relaxed) == 0) {
        return Vec::new();
    }
    pieces().as_ref().map_or_else(Vec::new, |map| {
        map.iter()
            .filter(|entry| entry.1.1 != 0 && marked(entry.1.0 as usize))
            .map(|(&texture, &(_, owner))| (texture, owner))
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::super::{BLOCK, Piece, REST, SPARE_KEPT};
    use super::*;

    const MIB: u64 = 1 << 20;

    fn piece(pool: &mut Pool<u32>, len: u64, now: u64) -> Piece {
        pool.take(len, 65536, now, || Some(0)).unwrap().0
    }

    /// The sparsest blocks that hold something are marked, up to the share;
    /// a marked block takes no new piece; an emptied one is unmarked and
    /// counted; one that holds out is given up and left alone a while.
    #[test]
    fn sparse_blocks_are_marked_skipped_and_given_up() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, BLOCK);
        // Pieces of half a block at most (none made ahead), first fit.
        // Block 0: 32 + 16 + 8 + 8 MiB, full; block 1: 24 + 24; block 2: 20.
        let _a = piece(&mut pool, 32 * MIB, 0);
        let _b = piece(&mut pool, 16 * MIB, 0);
        let c = piece(&mut pool, 24 * MIB, 0);
        let d = piece(&mut pool, 24 * MIB, 0);
        assert_eq!((c.block, d.block), (1, 1));
        let e = piece(&mut pool, 20 * MIB, 0);
        assert_eq!(e.block, 2);
        let f = piece(&mut pool, 8 * MIB, 0);
        let g = piece(&mut pool, 8 * MIB, 0);
        assert_eq!((f.block, g.block), (0, 0));
        // Block 1 down to 8 + 4 MiB: both its pieces back, two small ones in.
        pool.give(c, 0);
        pool.give(d, 0);
        pool.settle(REST);
        let h = piece(&mut pool, 8 * MIB, REST);
        let i = piece(&mut pool, 4 * MIB, REST);
        assert_eq!((h.block, i.block), (1, 1));
        let held = |pool: &Pool<u32>, n: usize| BLOCK - pool.blocks[n].as_ref().unwrap().free.free();
        assert_eq!((held(&pool, 0), held(&pool, 1), held(&pool, 2)), (64 * MIB, 12 * MIB, 20 * MIB));
        // Off: nothing marked.
        assert_eq!(pool.drain_marks(false, 25, REST), Marks::default());
        assert!(!marked(1));
        // On at a quarter (16 MiB): block 1 alone.
        let now = REST + 1;
        assert_eq!(pool.drain_marks(true, 25, now).marked, 1);
        assert!(marked(1) && !marked(0) && !marked(2));
        // A new piece that fits block 1's holes goes to block 2 instead.
        let j = piece(&mut pool, 4 * MIB, now);
        assert_eq!(j.block, 2);
        // At 40 % (25.6 MiB) block 2 too, with its 24 MiB.
        assert_eq!(pool.drain_marks(true, 40, now).marked, 1);
        assert!(marked(2));
        let occupancy = pool.occupancy();
        assert_eq!(occupancy[10], 2, "two marked");
        assert_eq!(occupancy[11], 52 * MIB + 40 * MIB);
        // Nothing fits anywhere but the marked blocks: a new block.
        let k = piece(&mut pool, 8 * MIB, now);
        assert_eq!(k.block, 3);
        // Block 1 empties: unmarked as its last piece rests out (before it
        // can go); then block 3, sparse, is marked.
        pool.give(h, now);
        pool.give(i, now);
        let later = now + REST;
        pool.settle(later);
        assert!(!marked(1) && marked(2) && !marked(3));
        assert_eq!(pool.blocks[1].as_ref().unwrap().draining, 0);
        assert_eq!(pool.drain_marks(true, 40, later).marked, 1);
        assert!(!marked(1) && marked(2) && marked(3));
        // Block 2 holds out: given up, and not marked again for a while.
        let given = pool.drain_marks(true, 40, now + GIVE_UP_MS);
        assert_eq!(given.given_up, 1);
        assert!(!marked(2) && marked(3));
        assert_eq!(pool.drain_marks(true, 40, now + GIVE_UP_MS + 1).marked, 0);
        // Block 3 gives up in turn; block 2 has rested and is marked again.
        let again = pool.drain_marks(true, 40, now + GIVE_UP_MS + REST_MS);
        assert_eq!((again.given_up, again.marked), (1, 1));
        assert!(marked(2) && !marked(3));
        // Under the line every mark goes.
        pool.drain_marks(false, 40, now + GIVE_UP_MS + REST_MS);
        assert!(!marked(2));
        assert_eq!(pool.occupancy()[10], 0);
    }

    /// Blocks are counted by what they hold, in quarters of a block.
    #[test]
    fn blocks_are_counted_by_what_they_hold() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, BLOCK);
        // Block 0: 16 + 32 MiB; block 1: 24 (the 16 left in block 0 are too
        // few); block 2: nothing.
        let _a = piece(&mut pool, 16 * MIB, 0);
        let _b = piece(&mut pool, 32 * MIB, 0);
        let c = piece(&mut pool, 24 * MIB, 0);
        assert_eq!(c.block, 1);
        pool.add(0, 0);
        let o = pool.occupancy();
        // Empty: block 2; to a half: block 1 (40 free); to three quarters:
        // block 0 (16 free).
        assert_eq!(o[..10], [1, 64 * MIB, 0, 0, 1, 40 * MIB, 1, 16 * MIB, 0, 0]);
    }

    #[test]
    fn settings_are_read_and_held() {
        assert_eq!(percent_from(None), 25);
        assert_eq!(percent_from(Some(" 40 ")), 40);
        assert_eq!(percent_from(Some("1")), 5);
        assert_eq!(percent_from(Some("90")), 75);
        assert_eq!(idle_ms_from(None), 5_000);
        assert_eq!(idle_ms_from(Some("x")), 5_000);
        assert_eq!(idle_ms_from(Some("10")), 1_500);
        assert_eq!(idle_ms_from(Some("9999999")), 600_000);
    }
}
