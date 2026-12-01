//! Host memory for the textures the title fills, and for their staging
//! buffers, cut from blocks made once.
//!
//! Each such texture had an allocation of its own and its staging buffer
//! another. On an RX 7900 XTX an allocation takes about 310 microseconds
//! whatever its size, on one thread (`texture::allocation_costs`), and a
//! texture cut from a block 6: the pass that makes the textures shaders
//! pick by index (`draw.rs` `heap_textures`) got through 350-500 of the
//! 24,000 queued when the world loads in each of its 250 ms turns, some
//! forty seconds of a world without its textures.
//! `VICTORY_TEXTURE_POOL=0` makes every one an allocation of its own again.
//!
//! A piece given back is used again only two seconds later (nothing the card
//! was told before that is still running: Windows resets a card that takes
//! that long over one submission), and by then no list names it (the owners' rule, as for allocations of their own): a
//! texture's piece comes back when the last reference to the host texture
//! goes (an object of ours the texture holds says so), a staging buffer's
//! when the last list that recorded its copy is reset.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

// Small upload and shared buffers (plan item 7a).
pub(crate) mod small;

// Sparse texture blocks drained (`VICTORY_BLOCK_DRAIN`), and what the
// blocks hold.
pub(crate) mod drain;

/// Bytes of a block; pieces of more than half of one are not pooled (with
/// blocks made ahead, [`ahead`]: of more than one).
const BLOCK: u64 = 64 << 20;
/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory: run
/// crash-1 held 5.2 GB of them. Eight, 512 MB, sat empty beside some 50 MB
/// of live staging in play on a PC of 32 GB with half a gigabyte free (run
/// ram-base: 768 MB of blocks); a block made again costs some 300 us.
const STAGING_KEPT: usize = 2;
/// How many are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

/// Sets how many empty blocks stay, by the card's memory (budget and use):
/// [`SPARE_KEPT`] below 85 % ([`crate::host::keep_freed`]), else [`SPARE`].
/// Asked once a second; the small buffers' pieces that came back are made
/// free then too ([`small::room`]).
pub(crate) fn room(memory: Option<[u64; 4]>) {
    SPARES.store(spares(memory, crate::host::keep_freed()), Ordering::Relaxed);
    // Sparse blocks marked for draining, or unmarked (`VICTORY_BLOCK_DRAIN`).
    drain::tick(memory);
    let ms = block_idle_ms();
    if ms > 0 {
        // The blocks made ahead stay ([`ahead`]), and [`SPARE`] at least.
        let keep = SPARE.max(ahead().min(SPARES.load(Ordering::Relaxed)));
        lock(&TEXTURES).trim_stale(keep, ms, now());
    }
    small::room();
}

/// How long an empty block of textures past those made ahead is kept, in ms
/// (`VICTORY_TEXTURE_BLOCK_IDLE_S`, 60; 0: kept while the card has room, as
/// before). With [`crate::host::keep_freed`] up to [`SPARE_KEPT`] (64, 4
/// GiB of the card's memory) were kept for the run once textures had gone
/// from them, against a shader reading past its view into memory given
/// back seconds before; a block a minute empty is no such memory (and the
/// research report on trustno1-coder/VIctory-NVIDIA, its pull request 784,
/// kept 768 MiB in place of 4 GiB). New textures still take the empty blocks
/// first; one made again costs some 300 us.
fn block_idle_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_TEXTURE_BLOCK_IDLE_S").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(60) * 1000
    })
}

fn spares(memory: Option<[u64; 4]>, keep: bool) -> usize {
    match memory {
        Some([budget, used, ..]) if keep && u128::from(used) * 100 < u128::from(budget) * 85 => SPARE_KEPT,
        _ => SPARE,
    }
}

/// Milliseconds until a piece given back is used again. (It was three
/// frames, a tenth of a second while the title shows a loading screen at 30
/// a second, with up to 18 submissions in the air.)
const REST: u64 = 2500;

fn now() -> u64 {
    crate::host::now_ms()
}

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_POOL").is_none_or(|v| v != "0"))
}

/// How many blocks of textures are made ahead, so that one has been there
/// for a while when its first piece is taken (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, and new blocks are used at once, as before).
///
/// A page fault of lists already on the card, in a texture made the same
/// tenth of a second as the first piece of a block made for it, lost the
/// device in runs n08 and n11 (2026-11-25): the title gives a slot that
/// those lists read by index a new texture. Why the card does not have the
/// new block's addresses yet is not known (n11 waited for `MakeResident`;
/// `indirect::tests::new_blocks_under_readers` never loses it). A block that
/// every submission begun before its making has left behind ([`Ripe`]) has
/// no such lists: pieces are cut from those first.
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| std::env::var("VICTORY_RIPE_BLOCKS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Submissions begun and finished ([`crate::host::submissions`]), and how
/// many blocks to make ahead (0: every block is ripe at once).
#[derive(Clone, Copy)]
struct Ripe {
    started: u64,
    finished: u64,
    ahead: usize,
}

impl Ripe {
    const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0 };

    fn now() -> Ripe {
        let (started, finished) = crate::host::submissions();
        // Not more than are kept ([`room`]): they would go and be made again.
        Ripe { started, finished, ahead: ahead().min(SPARES.load(Ordering::Relaxed)) }
    }

    fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// The free ranges of a block: start and length, never two that touch.
struct Ranges(BTreeMap<u64, u64>);

impl Ranges {
    fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]))
    }

    /// The lowest place for `len` bytes at a multiple of `align`.
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size, at) = self.0.iter().find_map(|(&start, &size)| {
            let at = start.next_multiple_of(align);
            (at + len <= start + size).then_some((start, size, at))
        })?;
        self.0.remove(&start);
        if at > start {
            self.0.insert(start, at - start);
        }
        if at + len < start + size {
            self.0.insert(at + len, start + size - at - len);
        }
        Some(at)
    }

    fn give(&mut self, mut start: u64, mut len: u64) {
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.0.remove(&before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.0.remove(&(start + len)) {
            len += size;
        }
        self.0.insert(start, len);
    }

    fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }

    /// Whether [`Ranges::take`] would find room for `len` bytes at a
    /// multiple of `align`.
    fn fits(&self, len: u64, align: u64) -> bool {
        self.0.iter().any(|(&start, &size)| start.next_multiple_of(align) + len <= start + size)
    }

    /// The free bytes in all.
    fn free(&self) -> u64 {
        self.0.values().sum()
    }
}

/// Whether a piece goes into the fullest block with room for it, empty ones
/// last (`VICTORY_POOL_FULLEST=1`; off by default: the first block with
/// room, as before). Measured on an RTX 5070 with 31 GB at the defaults of
/// RAM-WORK against main (3 pairs of 300 s): the same fps, private memory at
/// the start +287 MB (+111 to +462) and texture blocks not lower, so it is
/// off until it is measured alone. After XCL's 8cf249e5, which takes reused tiles from the
/// fullest partly used heap and leaves draining and empty ones alone:
/// peak commit 22,042 to 21,818 MB there, steady pools 5,440 to 5,376 MB,
/// 17% fewer tile mappings, no device loss. Taken by place, a piece went to
/// whichever block came first, an empty one made ahead or one nearly
/// drained, which then stayed held by it: a block goes back only when
/// whole.
fn fullest() -> bool {
    #[cfg(test)]
    {
        FULLEST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_FULLEST").is_some_and(|v| v != "0"))
    }
}

#[cfg(test)]
thread_local! {
    /// [`fullest`] for what this thread's test does (off, as by default).
    static FULLEST_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    block: usize,
    start: u64,
    len: u64,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    since: u64,
    /// Since when it has held no piece (ms; `u64::MAX`: it holds some).
    empty_since: u64,
    /// Since when it is drained: no new piece is cut from it (ms; 0: it is
    /// not; [`drain`]).
    draining: u64,
    /// Not drained again before this (ms; [`drain`]).
    drain_rest: u64,
}

struct Pool<B> {
    /// Bytes of each of its blocks (0: [`staging_block`], read at first use).
    block: u64,
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back, and when each may be used again.
    resting: VecDeque<(u64, Piece)>,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
}

impl<B: Clone> Pool<B> {
    const fn new(most: usize, block: u64) -> Pool<B> {
        Pool { block, blocks: Vec::new(), resting: VecDeque::new(), spare: 0, most }
    }

    /// Bytes of each block.
    fn block(&mut self) -> u64 {
        if self.block == 0 {
            self.block = staging_block();
        }
        self.block
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    fn take(&mut self, len: u64, align: u64, now: u64, make: impl FnMut() -> Option<B>) -> Option<(Piece, B, bool)> {
        self.take_ripe(len, align, now, Ripe::ALL, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty.
    fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        // With blocks made ahead, what would be an allocation of its own (and
        // new when the card first reads it) lies in one of those too.
        let size = self.block();
        if len == 0 || len > if ripe.ahead > 0 { size } else { size / 2 } {
            return None;
        }
        self.rested(now);
        let mut found = None;
        if fullest() {
            // The fullest ripe block with room; empty ones only when none
            // that holds pieces has room; the first of equals.
            let mut best: Option<(usize, (bool, u64))> = None;
            for (i, block) in self.blocks.iter().enumerate() {
                if let Some(block) = block
                    && block.draining == 0
                    && ripe.is(block)
                    && block.free.fits(len, align)
                {
                    let rank = (block.free.whole(size), block.free.free());
                    if best.is_none_or(|(_, b)| rank < b) {
                        best = Some((i, rank));
                    }
                }
            }
            if let Some((i, _)) = best {
                found = self.blocks[i].as_mut().and_then(|b| b.free.take(len, align)).map(|start| (i, start));
            }
        } else {
            for (i, block) in self.blocks.iter_mut().enumerate() {
                if let Some(block) = block
                    && block.draining == 0
                    && ripe.is(block)
                    && let Some(start) = block.free.take(len, align)
                {
                    found = Some((i, start));
                    break;
                }
            }
        }
        if found.is_none() && ripe.ahead > 0 {
            // The one that has been there the longest (not a drained one).
            let mut unripe: Vec<(u64, usize)> = self
                .blocks
                .iter()
                .enumerate()
                .filter_map(|(i, b)| b.as_ref().filter(|b| b.draining == 0).map(|b| (b.made, i)))
                .collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        }
        let (i, start) = match found {
            Some(found) => found,
            None => {
                let i = self.add(make()?, ripe.started);
                (i, self.blocks[i].as_mut()?.free.take(len, align)?)
            }
        };
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
                }
            }
            let empty = self.blocks.iter().flatten().filter(|b| b.free.whole(size)).count();
            if empty < ripe.ahead
                && let Some(memory) = make()
            {
                self.add(memory, ripe.started);
            }
        }
        let block = self.blocks[i].as_mut()?;
        block.empty_since = u64::MAX;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    fn add(&mut self, memory: B, made: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        let size = self.block();
        let now = crate::host::now_ms();
        self.blocks[i] = Some(Block {
            memory,
            free: Ranges::new(size),
            used_to: 0,
            made,
            since: now,
            empty_since: now,
            draining: 0,
            drain_rest: 0,
        });
        i
    }

    /// Lets go of the empty blocks past the `keep` emptied last that have
    /// held nothing for `ms` or more by `now` (after the pieces that rested
    /// long enough are free).
    fn trim_stale(&mut self, keep: usize, ms: u64, now: u64) {
        self.settle(now);
        let size = self.block();
        let mut empty: Vec<(u64, usize)> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.as_ref().filter(|b| b.free.whole(size)).map(|b| (b.empty_since, i)))
            .collect();
        // The emptied last first: those stay.
        empty.sort_unstable_by(|a, b| b.cmp(a));
        for &(since, i) in empty.iter().skip(keep) {
            if now.saturating_sub(since) >= ms {
                self.blocks[i] = None;
            }
        }
    }

    fn give(&mut self, piece: Piece, now: u64) {
        self.give_at(piece, now + REST);
    }

    /// Gives `piece` back to be used again from `ready` (ms) on: for a pool
    /// whose pieces waited for their submissions elsewhere ([`small`]), 0, at
    /// its next use. (The resting queue is in order of `ready` while one pool
    /// gives back one way only.)
    fn give_at(&mut self, piece: Piece, ready: u64) {
        self.resting.push_back((ready, piece));
    }

    /// Makes the pieces that rested long enough free, and lets go of empty
    /// blocks past [`SPARE`].
    fn rested(&mut self, now: u64) {
        let any = self.settle(now);
        let size = self.block();
        // (Without a piece given back too, once there is less room.)
        let most = SPARES.load(Ordering::Relaxed).min(self.most);
        if any || most < self.spare {
            self.spare = most;
            let mut spare = 0;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(size)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                    }
                }
            }
        }
    }

    /// Makes the pieces that rested long enough free; whether a block is
    /// empty now that was not.
    fn settle(&mut self, now: u64) -> bool {
        let mut any = false;
        let size = self.block();
        while let Some(&(ready, piece)) = self.resting.front()
            && ready <= now
        {
            self.resting.pop_front();
            if let Some(block) = self.blocks[piece.block].as_mut() {
                block.free.give(piece.start, piece.len);
                if block.free.whole(size) {
                    any = true;
                    if block.empty_since == u64::MAX {
                        block.empty_since = now;
                    }
                    // Drained: done, before it can go ([`drain`]).
                    if block.draining != 0 {
                        block.draining = 0;
                        drain::emptied(piece.block);
                    }
                }
            }
        }
        any
    }

    fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }

    /// The free bytes of the blocks that an eviction may count as room
    /// ([`texture_room_reusable`]): all of an empty block (it goes back once
    /// past those kept, [`Pool::rested`], [`Pool::trim_stale`]), and the free
    /// ranges of a block at least half held (new pieces fill them before a
    /// new block is made). The holes of a block less than half held count for
    /// nothing: the card keeps the whole block while one piece is left in it.
    /// A piece still resting counts as held: it is not in the free ranges yet.
    fn reusable_free(&self) -> u64 {
        let size = self.block;
        self.blocks
            .iter()
            .flatten()
            .map(|b| b.free.free())
            .filter(|&free| {
                let held = size.saturating_sub(free);
                held == 0 || held >= size / 2
            })
            .sum()
    }
}

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

static TEXTURES: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE_KEPT, BLOCK));
static STAGING: Mutex<Pool<Upload>> = Mutex::new(Pool::new(STAGING_KEPT, 0));

/// Bytes of a block of staging buffers (`VICTORY_STAGING_BLOCK_MB`, 16; 64
/// as before, and as the textures' blocks are). A staging buffer kept by its
/// texture keeps its whole block: 11 blocks of 64 MB, 704 MB of the PC's
/// memory, held 226 staging buffers of 60 MB in all in the world (list review
/// M-2); the short-lived ones of loading had spread the kept ones over them.
/// Smaller blocks hold less beside each kept one. Pieces of more than half a
/// block are buffers of their own, as before.
fn staging_block() -> u64 {
    let mb = std::env::var("VICTORY_STAGING_BLOCK_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(16);
    mb.clamp(4, 64) << 20
}

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
pub(crate) fn texture_room() -> u64 {
    (lock(&TEXTURES).blocks() as u64 * BLOCK).saturating_sub(HELD.load(Ordering::Relaxed))
}

/// The part of [`texture_room`] that an eviction may take off the card's
/// use: empty blocks, and the holes of blocks at least half held
/// ([`Pool::reusable_free`]). Freeing a copy in a sparse block lowers
/// [`texture_room`]'s count of use by its size, but the card keeps the block
/// until its last piece goes, so a sweep weighed by it reached its line and
/// stopped while the system still counted the card over budget (upstream
/// trustno1-coder/VIctory-NVIDIA issue #3680: on an RTX 3070 the pool grew
/// about 1.5 GB from minute 30 to 60 while the copies alive in it grew about
/// 70 MB). From its pull request #3754 (Trillazill), whose pool keeps each
/// block's held bytes; here they are the block's size less its free ranges.
/// Asked for by `VICTORY_ROOM_BY_BLOCKS=1` (`crate::resource`'s sweep).
pub(crate) fn texture_room_reusable() -> u64 {
    lock(&TEXTURES).reusable_free()
}

/// For the memory line: blocks of textures and of staging buffers, in MiB.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 2] {
    let staging = {
        let mut staging = lock(&STAGING);
        let size = staging.block();
        staging.blocks() as u64 * (size >> 20)
    };
    [lock(&TEXTURES).blocks() as u64 * (BLOCK >> 20), staging]
}

/// For the memory line: the texture blocks by what they hold
/// ([`Pool::occupancy`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn occupancy() -> [u64; 12] {
    lock(&TEXTURES).occupancy()
}

/// Part of a block of mapped upload memory, back in the pool when dropped;
/// or a buffer of a size class ([`classes`]), back among the kept ones.
pub(crate) struct StagingPiece(Held);

enum Held {
    Piece(Piece),
    Class(u64, Upload),
}

impl Drop for StagingPiece {
    fn drop(&mut self) {
        match &self.0 {
            Held::Piece(piece) => lock(&STAGING).give(*piece, now()),
            Held::Class(size, memory) => {
                // Let go of outside the lock.
                let gone = lock(&CLASSES).give(*size, memory.clone(), now());
                if gone.is_some() {
                    CLASS_STATS[2].fetch_add(1, Ordering::Relaxed);
                }
                drop(gone);
            }
        }
    }
}

/// `bytes` of upload memory, all zeros: the buffer it lies in, where in
/// that buffer, and its mapping. `None`: not pooled.
pub(crate) fn staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !on() {
        return class_staging(host, bytes);
    }
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let mut pool = lock(&STAGING);
    let size = pool.block();
    let taken = pool.take(bytes, 512, now(), || {
        let (buffer, data) = host.upload_buffer(size)?;
        crate::host::name(&buffer, || "staging of textures (a block)".into());
        Some(Upload(buffer, data))
    });
    drop(pool);
    // More than half a block: a buffer of a size class, if asked.
    let Some((piece, memory, again)) = taken else {
        return class_staging(host, bytes);
    };
    let owned = StagingPiece(Held::Piece(piece));
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { memory.1.add(piece.start as usize) };
    if again {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, memory.0, piece.start, data))
}

/// Whether the staging buffers the blocks do not take (more than half a
/// block, [`staging_block`]; all of them with `VICTORY_TEXTURE_POOL=0`) are
/// buffers of a size class that are kept when their texture lets go of
/// them and used again (`VICTORY_STAGING_CLASSES=1`; off by default; also
/// by `VICTORY_AB`), instead of made and let go of each time. The classes
/// are quarter octaves from 64 KiB ([`class`]: a buffer is at most a quarter
/// larger than asked), and at most [`classes_budget`] bytes are kept. A
/// buffer given back rests as the blocks' pieces do ([`REST`]) and is
/// zeroed where it is used again, as a new one is (levels not there yet
/// must read as zeros). With `VICTORY_TEXTURE_WB_STAGING=1` staging buffers
/// are made in other memory and none of this is asked.
///
/// stellarr-studio/kelvaroq patch 0012 (`STAGING_POOL_MB`, kelvaroq-render
/// `upload_pool.rs`; GPL-3.0-or-later), where it replaced spare buffers by
/// powers of two up to 8 MiB in a pool of 256 MiB. Theirs, a staging buffer
/// had and written: BC7 2048 810.6 -> 428.6 us, RGBA8 2048 (22 MB, which
/// is past half a block here) 2,376.8 -> 1,827.7 us. Here the smaller ones
/// are pieces of blocks already.
fn classes() -> bool {
    crate::asked!("VICTORY_STAGING_CLASSES")
}

/// The most bytes [`classes`] keeps (`VICTORY_STAGING_CLASSES_MB`, read
/// once): the PC's memory. Unless set, 64 MiB on a PC of less than 24 GB,
/// 128 MiB on a larger one.
fn classes_budget() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_STAGING_CLASSES_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        asked.unwrap_or_else(|| if total_ram().is_some_and(|ram| ram >= 24 << 30) { 128 } else { 64 }).saturating_mul(1 << 20)
    })
}

/// The PC's physical memory.
fn total_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data, its length set as the call asks.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a valid out pointer.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullTotalPhys)
}

/// The size class of a buffer of `bytes`: quarter octaves from 64 KiB, so
/// that a class is at most a quarter more than asked (kelvaroq-render
/// `upload_pool::class`).
pub(crate) fn class(bytes: u64) -> u64 {
    const LEAST: u64 = 64 << 10;
    let b = bytes.max(LEAST);
    let top = 63 - b.leading_zeros();
    let step = 1u64 << top.saturating_sub(2);
    b.div_ceil(step).saturating_mul(step)
}

/// The buffers [`classes`] keeps: by class, each with when it may be used
/// again (oldest first); and their bytes.
struct Classes<T> {
    kept: BTreeMap<u64, VecDeque<(u64, T)>>,
    bytes: u64,
}

impl<T> Classes<T> {
    const fn new() -> Classes<T> {
        Classes { kept: BTreeMap::new(), bytes: 0 }
    }

    /// A kept buffer of the class `size` that has rested, if there is one.
    fn take(&mut self, size: u64, now: u64) -> Option<T> {
        let list = self.kept.get_mut(&size)?;
        if list.front().is_none_or(|&(ready, _)| ready > now) {
            return None;
        }
        let (_, memory) = list.pop_front()?;
        if list.is_empty() {
            self.kept.remove(&size);
        }
        self.bytes -= size;
        Some(memory)
    }

    /// Keeps a buffer of the class `size` within `most` bytes; hands it
    /// back (to be let go of) past that, or with the switch off.
    fn give(&mut self, size: u64, memory: T, now: u64) -> Option<T> {
        self.give_within(size, memory, now, if classes() { classes_budget() } else { 0 })
    }

    fn give_within(&mut self, size: u64, memory: T, now: u64, most: u64) -> Option<T> {
        if size != class(size) || self.bytes.saturating_add(size) > most {
            return Some(memory);
        }
        self.bytes += size;
        self.kept.entry(size).or_default().push_back((now + REST, memory));
        None
    }

    /// Lets go of all of them.
    fn clear(&mut self) -> Vec<T> {
        self.bytes = 0;
        std::mem::take(&mut self.kept).into_values().flatten().map(|(_, memory)| memory).collect()
    }
}

static CLASSES: Mutex<Classes<Upload>> = Mutex::new(Classes::new());

/// Since the last frame line: staging buffers of a class taken from the
/// kept ones, made, and let go of past the budget ([`classes`]).
pub(crate) static CLASS_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The bytes [`classes`] keeps now.
#[cfg(feature = "diagnostics")]
pub(crate) fn class_bytes() -> u64 {
    lock(&CLASSES).bytes
}

/// [`staging`] of a buffer of a size class ([`classes`]); `None`: not asked,
/// or past the budget.
fn class_staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !classes() {
        // Switched off while the title runs: what was kept goes.
        let gone = {
            let mut kept = lock(&CLASSES);
            if kept.bytes == 0 { Vec::new() } else { kept.clear() }
        };
        drop(gone);
        return None;
    }
    let size = class(bytes);
    if size > classes_budget() {
        return None;
    }
    let kept = lock(&CLASSES).take(size, now());
    let memory = match kept {
        Some(memory) => {
            CLASS_STATS[0].fetch_add(1, Ordering::Relaxed);
            // What is not detiled into it (an unmapped texture) uploads
            // zeros, as from a buffer of its own.
            // SAFETY: the buffer's mapping, `size` bytes, ours alone.
            unsafe { std::ptr::write_bytes(memory.1, 0, bytes.min(size) as usize) };
            memory
        }
        None => {
            CLASS_STATS[1].fetch_add(1, Ordering::Relaxed);
            let (buffer, data) = host.upload_buffer(size)?;
            crate::host::name(&buffer, || format!("staging of textures (a buffer of {} KiB kept)", size >> 10));
            Upload(buffer, data)
        }
    };
    let (buffer, data) = (memory.0.clone(), memory.1);
    Some((StagingPiece(Held::Class(size, memory)), buffer, 0, data))
}

/// An object the host texture holds and releases when it goes: its piece
/// is free then.
#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    piece: Piece,
    /// The texture's address, which [`drain`] keeps its block by.
    texture: usize,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            HELD.fetch_sub(gone.piece.len, Ordering::Relaxed);
            drain::gone(gone.texture);
            lock(&TEXTURES).give(gone.piece, now());
        }
        left
    }
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    while recent.front().is_some_and(|r| r.1 + 1000 < now) {
        recent.pop_front();
    }
    recent.push_back((texture.as_raw() as usize, now));
}

/// Makes `texture` give `piece` back when the last reference to it goes.
fn give_back_with(texture: &ID3D12Resource, piece: Piece) {
    const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);
    let made = Box::into_raw(Box::new(Reclaim {
        methods: &RECLAIM.0,
        references: AtomicU32::new(1),
        piece,
        texture: texture.as_raw() as usize,
    }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the texture takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if texture.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the piece stays taken, nothing is reused
            // under a texture that may be alive; nor drained ([`drain`]).
            drain::gone(texture.as_raw() as usize);
            std::mem::forget(object);
        }
    }
}

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused.
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it
    // (the top mip is 64 KiB at most): 64 KiB each otherwise.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT);
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment {
        d.Alignment = 0;
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let (piece, heap, again) = lock(&TEXTURES).take_ripe(info.SizeInBytes, info.Alignment.max(1), now(), Ripe::now(), || {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
            tracing::warn!(error = %e, "no block of texture memory");
        }
        if let Some(h) = &heap
            && let Err(e) = crate::host::resident(device, h).and_then(|()| crate::host::mapped(device))
        {
            tracing::warn!(error = %e, "a block of texture memory is not resident");
            return None;
        }
        heap
    })?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of
    // it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            // (Noted before the texture can go: its going takes it out.)
            drain::made_in(made.as_raw() as usize, piece.block);
            give_back_with(&made, piece);
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                crate::book::block(&heap, &made, piece.start, BLOCK);
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        _ => {
            lock(&TEXTURES).give(piece, now());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A class holds what was asked and is at most a quarter more, and is
    /// its own class (`VICTORY_STAGING_CLASSES`).
    #[test]
    fn classes_are_at_most_a_quarter_more() {
        for bytes in [1, 4096, 64 << 10, (64 << 10) + 1, 100_000, 1 << 20, (1 << 20) + 1, 3 << 20, 22_369_621, 1 << 30] {
            let c = class(bytes);
            let least = bytes.max(64 << 10);
            assert!(c >= least && c <= least + least / 4, "{bytes} -> {c}");
            assert_eq!(class(c), c);
        }
        assert_eq!(class(1), 64 << 10);
        assert_eq!(class((1 << 20) + 1), (1 << 20) + (1 << 18));
    }

    /// Kept buffers are had again by class, after they rested, within the
    /// budget; past it, or not of a class, they are handed back.
    #[test]
    fn kept_classes_rest_and_stay_within_the_budget() {
        let mut kept = Classes::new();
        let a = class(1 << 20);
        assert!(kept.give_within(a, "a", 0, 3 << 20).is_none());
        assert!(kept.give_within(a, "b", 10, 3 << 20).is_none());
        assert_eq!(kept.give_within(class(2 << 20), "c", 0, 3 << 20), Some("c"));
        assert_eq!(kept.give_within(a + 1, "d", 0, 3 << 20), Some("d"));
        assert_eq!(kept.bytes, 2 * a);
        assert_eq!(kept.take(a, REST - 1), None, "not rested");
        assert_eq!(kept.take(a, REST), Some("a"));
        assert_eq!(kept.take(a, REST), None, "the other rests till 10 ms later");
        assert_eq!(kept.take(class(1 << 19), u64::MAX), None, "another class");
        assert_eq!(kept.take(a, REST + 10), Some("b"));
        assert_eq!(kept.bytes, 0);
        assert!(kept.kept.is_empty());
        assert!(kept.give_within(a, "e", 0, u64::MAX).is_none());
        assert_eq!(kept.clear(), ["e"]);
        assert_eq!(kept.bytes, 0);
    }

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        assert_eq!(spares(Some([100, 84, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([100, 85, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([100, 10, 0, 0]), false), SPARE);
        assert_eq!(spares(None, true), SPARE);
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE, BLOCK);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let (p, _, again) = pool.take(65536 * (1 + i % 7), 65536, 0, make).unwrap();
            assert!(!again);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        // Given back at 10: not used again before 10 + REST.
        let first = taken[0];
        pool.give(first, 10);
        let (p, _, _) = pool.take(first.len, 65536, 10 + REST - 1, make).unwrap();
        assert_ne!((p.block, p.start), (first.block, first.start));
        let (q, _, again) = pool.take(first.len, 65536, 10 + REST, make).unwrap();
        assert_eq!((q.block, q.start, again), (first.block, first.start, true));
        // Everything back: the empty blocks past the spare ones go.
        for p in taken.drain(1..).chain([p, q]) {
            pool.give(p, 20);
        }
        pool.rested(20 + REST);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        // Too big for a block, and a block that cannot be made.
        assert!(pool.take(BLOCK, 65536, 30, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE, BLOCK);
        assert!(none.take(65536, 65536, 0, || None).is_none());
    }

    /// A piece goes to the fullest block with room for it, before an empty
    /// one and before a nearly drained one.
    #[test]
    fn pieces_go_to_the_fullest_block_with_room() {
        FULLEST_IN_TEST.set(true);
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, BLOCK);
        let mut n = 0;
        let mut make = || {
            n += 1;
            Some(n)
        };
        let quarter = BLOCK / 4;
        // Three blocks: one with three quarters taken, one with one, one empty.
        let a: Vec<Piece> = (0..3).map(|_| pool.take(quarter, 65536, 0, &mut make).unwrap().0).collect();
        let b = pool.take(BLOCK / 2, 65536, 0, &mut make).unwrap().0;
        let c = pool.take(BLOCK / 2, 65536, 0, &mut make).unwrap().0;
        assert_eq!(pool.blocks(), 2);
        pool.give(b, 0);
        pool.give(c, 0);
        // b's block and c's (the second) hold a half each before: now
        // block 0 holds three quarters, block 1 nothing once rested.
        let third = pool.take(quarter, 65536, REST, &mut make).unwrap().0;
        assert_eq!(third.block, a[0].block, "the fullest block, not the empty one");
        let more = pool.take(quarter, 65536, REST, &mut make).unwrap().0;
        assert_eq!(more.block, c.block, "the full one has no room: the empty one next");
    }

    /// `VICTORY_ROOM_BY_BLOCKS`: an eviction counts an empty block and the
    /// holes of a block at least half held as room, never the holes of a
    /// sparse one, which the card keeps for its last piece (upstream issue
    /// #3680; the cases of its pull request #3754's test).
    #[test]
    fn only_empty_blocks_and_holes_in_half_held_ones_count_as_room() {
        const MIB: u64 = 1 << 20;
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, BLOCK);
        let make = || Some(0u32);
        let piece = |pool: &mut Pool<u32>, len: u64, block: usize| {
            let p = pool.take(len, 65536, 0, make).unwrap().0;
            assert_eq!(p.block, block, "the first block with room");
            p
        };
        // Block 0: 16 + 16 + 16 + 8 + 8 MiB, full. Block 1: 32 + 8 MiB (the
        // 32 do not fit block 0's last 16; the last 8 no longer do).
        let sixteens = [piece(&mut pool, 16 * MIB, 0), piece(&mut pool, 16 * MIB, 0), piece(&mut pool, 16 * MIB, 0)];
        let sparse = piece(&mut pool, 32 * MIB, 1);
        let eights = [piece(&mut pool, 8 * MIB, 0), piece(&mut pool, 8 * MIB, 0)];
        let _kept = piece(&mut pool, 8 * MIB, 1);
        // Block 2, empty.
        pool.add(0, 0);
        let all_free = |pool: &Pool<u32>| pool.blocks.iter().flatten().map(|b| b.free.free()).sum::<u64>();
        // Block 1, 40 of 64 held: its 24 count.
        assert_eq!(pool.reusable_free(), 24 * MIB + 64 * MIB);
        // Block 1's 32 MiB piece rests out: 8 MiB held, 56 free in it, none
        // of which counts; block 0 is full; block 2 is empty.
        pool.give(sparse, 0);
        pool.settle(REST);
        assert_eq!(all_free(&pool), 56 * MIB + 64 * MIB);
        assert_eq!(pool.reusable_free(), 64 * MIB, "the empty block, not block 1's holes");
        // Block 0 at three quarters held: its 16 MiB hole counts.
        pool.give(sixteens[0], REST);
        pool.settle(2 * REST);
        assert_eq!(pool.reusable_free(), 16 * MIB + 64 * MIB);
        // At half held exactly its holes still count.
        pool.give(sixteens[1], 2 * REST);
        pool.settle(3 * REST);
        assert_eq!(pool.reusable_free(), 32 * MIB + 64 * MIB);
        pool.give(eights[0], 3 * REST);
        pool.settle(4 * REST - 1);
        assert_eq!(pool.reusable_free(), 32 * MIB + 64 * MIB, "a resting piece is still held");
        // Under half held (24 MiB of 64): its holes stop counting too.
        pool.settle(4 * REST);
        assert_eq!(pool.reusable_free(), 64 * MIB);
        // Emptied, a block is room again, all of it.
        pool.give(sixteens[2], 4 * REST);
        pool.give(eights[1], 4 * REST);
        pool.settle(5 * REST);
        assert_eq!(pool.reusable_free(), 2 * 64 * MIB);
        assert!(pool.reusable_free() <= all_free(&pool));
    }

    #[test]
    fn empty_blocks_past_those_kept_go_once_idle() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT, BLOCK);
        let mut n = 0;
        let pieces: Vec<Piece> = (0..12)
            .map(|_| {
                pool.take(BLOCK / 2, 65536, 0, || {
                    n += 1;
                    Some(n)
                })
                .unwrap()
                .0
            })
            .collect();
        assert_eq!(pool.blocks(), 6);
        for p in &pieces {
            pool.give(*p, 0);
        }
        // Seen empty at REST: kept below the idle time, two kept after it.
        pool.trim_stale(2, 1000, REST);
        pool.trim_stale(2, 1000, REST + 999);
        assert_eq!(pool.blocks(), 6);
        pool.trim_stale(2, 1000, REST + 1000);
        assert_eq!(pool.blocks(), 2);
        // A block holding a piece is never let go.
        let (p, _, _) = pool.take(65536, 65536, REST + 1000, || None).unwrap();
        pool.trim_stale(0, 1000, REST + 5000);
        assert_eq!(pool.blocks(), 1);
        pool.give(p, REST + 5000);
        pool.trim_stale(0, 1000, 2 * REST + 5000);
        pool.trim_stale(0, 1000, 2 * REST + 5999);
        assert_eq!(pool.blocks(), 1, "emptied too recently");
        pool.trim_stale(0, 1000, 2 * REST + 6000);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT, BLOCK);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, ripe, make).unwrap().1;
        // Nothing runs: at once, and two are made ahead, one a time.
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        // 4 is made while submission 5 runs.
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        // None is ripe: the oldest; it is ripe once 5 has finished.
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        // A whole block's worth too.
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, at(8, 7), make).unwrap().1, 5);
        // Off: the first with room, whatever its age, none ahead.
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, make).unwrap().1, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, make).is_none());
    }

    /// A pooled texture's piece comes back when its last reference goes, not
    /// before; its staging piece begins as zeros.
    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        let resting = || lock(&TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data) = staging(host, 4096).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&STAGING).rested(u64::MAX);
            let (_piece, _, _, data) = staging(host, 4096).unwrap();
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // SAFETY: plain query.
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }
}
