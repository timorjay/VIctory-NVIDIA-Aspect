//! Small upload and shared buffers placed in blocks made once
//! (`VICTORY_SMALL_BUFFER_POOL`, plan item 7a), and what making them costs.
//!
//! [`crate::host::Host::upload_buffer`] and
//! [`crate::host::Host::shared_buffer`] each made a committed resource: an
//! allocation, `MakeResident` and a wait for it, a mapping, and for a shared
//! one a wait until the card has the new memory ([`crate::host::mapped`]),
//! on the thread that asked: the title's recording threads
//! (`HostList::upload`: texture uploads, list copies) and the submitting
//! thread. With the switch on, one of up to [`MOST`] bytes is a placed
//! resource in a 64 MiB heap of the same kind ([`super::BLOCK`]), made
//! resident and waited for once; the buffer is one placement and one mapping
//! (`Map` of a placed buffer in a mapped heap gives its place in the heap's
//! mapping, valid until the buffer goes). It starts in the state a buffer of
//! its own started in. A new block is made without the pool's lock
//! ([`Small::take`]).
//!
//! A buffer's piece comes back when the device destroys the buffer (an
//! object of ours that the buffer holds says so, as for textures in blocks)
//! and only once every submission begun or queued by then has run, and
//! [`crate::host`]'s lag after it: the piece goes through
//! [`crate::host::retire`] as an object would. Nothing is given back from
//! inside the device's release: the piece waits in [`Small::back`] for the
//! pool's next use. A piece used before is zeroed by the CPU before it is
//! handed out again (a buffer of its own is zeros, and callers count on
//! that). Empty blocks kept: [`KEPT`] of each kind; none once the system
//! refused a commit ([`let_go_empty`]).
//!
//! From another fork (`gpu/src/pool/small.rs`, GPL-3.0),
//! which has it after trustno1-coder/VIctory-NVIDIA 95509b9 (GPL-3.0), and
//! ReZOnGithub/VIctory-lap 9e11324 (GPL-3.0), which took another fork's.
//!
//! In diagnostics builds every upload and shared buffer made is counted
//! here, per kind, by size, with the time spent making it ([`Making`],
//! [`line`]): what the pool is judged by.

use std::ffi::c_void;
use std::sync::Mutex;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

use super::{BLOCK, Piece, Pool, now};

/// Buffers in the upload heap (write-combined for the CPU).
pub(crate) const UPLOAD: usize = 0;
/// Buffers in the PC's memory that the CPU maps write-back and shaders write.
pub(crate) const SHARED: usize = 1;

/// The largest buffer placed in a block.
pub(crate) const MOST: u64 = 4 << 20;
/// Empty blocks of each kind kept.
const KEPT: usize = 2;
/// Where buffers lie in a block: whole 64 KiB, as a buffer of its own takes.
const ALIGN: u64 = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;

/// Whether new small buffers are placed in blocks (`VICTORY_SMALL_BUFFER_POOL=1`;
/// off by default; `VICTORY_AB` can name it). It decides only the buffers
/// made from then on: one placed while it was on gives its piece back as
/// above whenever it goes, on or off, and the blocks stay until empty.
///
/// Measured in another fork (on by default there): walking, A/B of 4 s phases in
/// three runs of 46 pairs, the frame -1.5 ms (+-1.1, means and medians) of
/// 80 to 84, the list threads' time making buffers 238 -> 14.5 ms a second;
/// standing -0.66 (+-0.48) of 70; private memory and commit no different
/// (2026-11-28, RTX 4060 Ti). In VIctory-lap (on by default there; RTX 5070,
/// Ryzen 7 3700X), by 7 s phases of one run (91 phases): the frame -1.08
/// +-1.37 ms median, -1.44 +-1.65 mean, of 64.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_SMALL_BUFFER_POOL")
}

/// The bytes a buffer of `size` takes in a block, if it is placed in one.
fn piece_len(size: u64) -> Option<u64> {
    let len = size.max(1).next_multiple_of(ALIGN);
    (len <= MOST).then_some(len)
}

/// How long after a block could not be made no other is tried, in ms: the
/// buffers are made each of its own meanwhile.
const RETRY_MS: u64 = 1000;

/// The blocks of one kind of buffer (`B`: a heap; something else in tests).
struct Small<B = ID3D12Heap> {
    kind: usize,
    pool: Mutex<Pool<B>>,
    /// Pieces whose buffers went and whose submissions have run, put back in
    /// [`Small::pool`] at its next use.
    back: Mutex<Vec<Piece>>,
    /// Bytes of the pieces buffers hold now.
    held: AtomicU64,
    /// Held by the one thread that makes a block ([`Small::take`]).
    grow: Mutex<()>,
    /// No block is tried before this ([`now`], ms; [`RETRY_MS`]).
    retry_at: AtomicU64,
}

impl<B: Clone> Small<B> {
    const fn new(kind: usize) -> Small<B> {
        Small {
            kind,
            pool: Mutex::new(Pool::new(KEPT, BLOCK)),
            back: Mutex::new(Vec::new()),
            held: AtomicU64::new(0),
            grow: Mutex::new(()),
            retry_at: AtomicU64::new(0),
        }
    }

    /// The pool, with the pieces that came back free again.
    fn pool(&self) -> std::sync::MutexGuard<'_, Pool<B>> {
        let back = std::mem::take(&mut *self.back.lock().unwrap_or_else(|e| e.into_inner()));
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        for piece in back {
            pool.give_at(piece, 0);
        }
        pool
    }

    /// A piece of `len` bytes, the block it lies in, and whether that part
    /// was used before; `make` makes a block when none has room.
    ///
    /// The block is made without the pool's lock (`CreateHeap`, `MakeResident`
    /// and the wait for the card take milliseconds): threads that find a free
    /// piece meanwhile do not wait behind it. Misses wait for one another on
    /// [`Small::grow`] and look again before making one, so misses at the
    /// same time share one new block. After a block could not be made none
    /// is tried for [`RETRY_MS`]. From another fork
    /// (`D3D12-POOL-SMALL-GROW-UNLOCKED`, GPL-3.0).
    fn take(&self, len: u64, make: impl FnOnce() -> Option<B>) -> Option<(Piece, B, bool)> {
        // A free piece: no block is made under the pool's lock.
        if let Some(taken) = self.pool().take(len, ALIGN, now(), || None) {
            return Some(taken);
        }
        let _grow = self.grow.lock().unwrap_or_else(|e| e.into_inner());
        // Another thread's new block may have room now.
        if let Some(taken) = self.pool().take(len, ALIGN, now(), || None) {
            return Some(taken);
        }
        if now() < self.retry_at.load(Ordering::Relaxed) {
            return None;
        }
        let Some(memory) = make() else {
            self.retry_at.store(now() + RETRY_MS, Ordering::Relaxed);
            return None;
        };
        let mut pool = self.pool();
        pool.add(memory, 0);
        pool.take(len, ALIGN, now(), || None)
    }
}

static SMALL: [Small; 2] = [Small::new(UPLOAD), Small::new(SHARED)];

/// A buffer's piece on its way back: in its pool's [`Small::back`] when
/// dropped.
struct Back {
    small: &'static Small,
    piece: Piece,
}

impl Drop for Back {
    fn drop(&mut self) {
        self.small.back.lock().unwrap_or_else(|e| e.into_inner()).push(self.piece);
    }
}

/// What a buffer's token does when the buffer goes: its piece waits for the
/// submissions that may still read it ([`crate::host::retire`]: those begun
/// or queued by now, and the host's lag after them).
fn retired(small: &'static Small, piece: Piece) {
    crate::host::retire(Back { small, piece });
}

/// The object a placed buffer holds: when the device releases it, the buffer
/// is gone.
#[repr(C)]
struct Token {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    small: &'static Small,
    piece: Piece,
    gone: fn(&'static Small, Piece),
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static TOKEN: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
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
    HRESULT(0x8000_4002_u32 as i32)
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Token>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    // (The device may call this on any thread, under its own locks: no lock
    // of the pool is taken here.)
    unsafe {
        let left = (*this.cast::<Token>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Token>());
            gone.small.held.fetch_sub(gone.piece.len, Ordering::Relaxed);
            (gone.gone)(gone.small, gone.piece);
        }
        left
    }
}

/// A new token for `piece` of `small` with one reference, which calls `gone`
/// with it when its last reference goes.
fn token(small: &'static Small, piece: Piece, gone: fn(&'static Small, Piece)) -> *mut c_void {
    Box::into_raw(Box::new(Token { methods: &TOKEN.0, references: AtomicU32::new(1), small, piece, gone })).cast()
}

/// Makes `buffer` call `gone` with its piece when the device destroys it.
/// `false`: it cannot, and the piece stays taken.
fn give_back_with(buffer: &ID3D12Resource, small: &'static Small, piece: Piece, gone: fn(&'static Small, Piece)) -> bool {
    const KEY: GUID = GUID::from_u128(0x2d7c9b4e_8f13_4a6d_b05e_91c3a7e46f28);
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the buffer takes its own.
    unsafe {
        let object = IUnknown::from_raw(token(small, piece, gone));
        if buffer.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: nothing is reused under a buffer that may be
            // alive.
            std::mem::forget(object);
            return false;
        }
    }
    true
}

/// The heap properties of a kind's blocks: those of its buffers of their own.
fn properties(kind: usize) -> D3D12_HEAP_PROPERTIES {
    if kind == UPLOAD {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }
    } else {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    }
}

/// A block of `kind`, resident and mapped for the card.
fn block(device: &ID3D12Device, kind: usize) -> Option<ID3D12Heap> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: BLOCK,
        Properties: properties(kind),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
        tracing::warn!(error = %e, kind, "no block of small buffers");
        return None;
    }
    let heap = heap?;
    if let Err(e) = crate::host::resident(device, &heap).and_then(|()| crate::host::mapped(device)) {
        tracing::warn!(error = %e, kind, "a block of small buffers is not resident");
        return None;
    }
    crate::host::name(&heap, || if kind == UPLOAD { "a block of upload buffers" } else { "a block of shared buffers" }.into());
    #[cfg(feature = "diagnostics")]
    {
        BLOCKS[kind][0].fetch_add(1, Relaxed);
        BLOCKS[kind][1].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    }
    Some(heap)
}

/// A buffer of `size` bytes of `small`'s kind placed in a block of it,
/// mapped, all zeros, and its piece; `gone` is called with the piece when
/// the device destroys the buffer. `None`: too big, or the host refused.
fn place(device: &ID3D12Device, small: &'static Small, size: u64, gone: fn(&'static Small, Piece)) -> Option<(ID3D12Resource, *mut u8, Piece)> {
    let len = piece_len(size)?;
    let kind = small.kind;
    let (piece, heap, again) = small.take(len, || block(device, kind))?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: if kind == UPLOAD { D3D12_RESOURCE_FLAG_NONE } else { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS },
        ..Default::default()
    };
    let state = if kind == UPLOAD { D3D12_RESOURCE_STATE_GENERIC_READ } else { D3D12_RESOURCE_STATE_COMMON };
    let mut made: Option<ID3D12Resource> = None;
    let mut data = std::ptr::null_mut();
    // SAFETY: the piece is no one else's; the heap lives while a piece of it
    // is taken (and the buffer holds it too).
    let result = unsafe {
        device.CreatePlacedResource(&heap, piece.start, &desc, state, None, &mut made).and_then(|()| {
            made.as_ref().ok_or_else(windows::core::Error::empty)?.Map(0, None, Some(&mut data))
        })
    };
    let buffer = match (result, made) {
        (Ok(()), Some(buffer)) if !data.is_null() => buffer,
        (result, made) => {
            if let Err(e) = result {
                tracing::warn!(error = %e, kind, size, "no small buffer placed in a block");
            }
            // Never seen by the card: free at once (the buffer, if any, goes
            // first, without a token).
            drop(made);
            small.pool().give_at(piece, 0);
            return None;
        }
    };
    if !give_back_with(&buffer, small, piece, gone) {
        return None;
    }
    small.held.fetch_add(piece.len, Ordering::Relaxed);
    let data = data.cast::<u8>();
    if again {
        // SAFETY: the mapping holds the buffer's bytes, which are ours alone.
        unsafe { std::ptr::write_bytes(data, 0, size as usize) };
        #[cfg(feature = "diagnostics")]
        {
            BLOCKS[kind][2].fetch_add(1, Relaxed);
            BLOCKS[kind][3].fetch_add(size, Relaxed);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::book::made(&buffer, || if kind == UPLOAD { "an upload buffer in a block" } else { "a shared buffer in a block" }.into());
    Some((buffer, data, piece))
}

/// Makes free what came back and lets go of the empty blocks past [`KEPT`]
/// (asked once a second, [`super::room`]).
pub(crate) fn room() {
    let now = now();
    for small in &SMALL {
        let back = std::mem::take(&mut *small.back.lock().unwrap_or_else(|e| e.into_inner()));
        let busy = match small.pool.try_lock() {
            Ok(mut pool) => {
                for piece in back {
                    pool.give_at(piece, 0);
                }
                pool.rested(now);
                Vec::new()
            }
            Err(_) => back,
        };
        // (The pool was busy: the pieces wait for its next use.)
        if !busy.is_empty() {
            small.back.lock().unwrap_or_else(|e| e.into_inner()).extend(busy);
        }
    }
}

/// Lets go of every empty block, for a commit the system refused
/// ([`crate::free_spare_memory`]); the bytes let go. A block some buffer
/// holds a piece of, or whose pieces wait for their submissions, stays.
pub(crate) fn let_go_empty() -> u64 {
    let mut bytes = 0;
    for small in &SMALL {
        // (Busy: it is in use now, and asked again at the next refusal.)
        let Ok(mut pool) = small.pool.try_lock() else { continue };
        let before = pool.blocks();
        pool.trim_stale(0, 0, now());
        bytes += (before - pool.blocks()) as u64 * BLOCK;
    }
    bytes
}

/// For the memory line: MiB of blocks of upload and of shared buffers, and
/// MiB of their pieces buffers hold.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 4] {
    let blocks = |s: &'static Small| s.pool.lock().unwrap_or_else(|e| e.into_inner()).blocks() as u64 * (BLOCK >> 20);
    [blocks(&SMALL[UPLOAD]), blocks(&SMALL[SHARED]), SMALL[UPLOAD].held.load(Relaxed) >> 20, SMALL[SHARED].held.load(Relaxed) >> 20]
}

/// Size classes of the counts: up to 64 KiB, 256 KiB, 1 MiB, 4 MiB, more.
#[cfg(any(test, feature = "diagnostics"))]
const SIZES: usize = 5;

/// The size class of a buffer of `size` bytes ([`SIZES`]).
#[cfg(any(test, feature = "diagnostics"))]
fn size_class(size: u64) -> usize {
    if size <= 64 << 10 {
        0
    } else if size <= 256 << 10 {
        1
    } else if size <= 1 << 20 {
        2
    } else if size <= 4 << 20 {
        3
    } else {
        4
    }
}

/// Since the last frame-rate line, per kind ([`UPLOAD`], [`SHARED`]):
/// buffers made by size class ([`size_class`]).
#[cfg(feature = "diagnostics")]
static MADE: [[AtomicU64; SIZES]; 2] = [const { [const { AtomicU64::new(0) }; SIZES] }; 2];

/// Since the last line, per kind: bytes asked for, nanoseconds making them
/// (all threads), the longest single making in nanoseconds; of them, those
/// placed in blocks and their nanoseconds.
#[cfg(feature = "diagnostics")]
static COST: [[AtomicU64; 5]; 2] = [const { [const { AtomicU64::new(0) }; 5] }; 2];

/// Since the last line, per kind: blocks made, nanoseconds making them (a
/// part of the placed buffers' time), pieces used again, bytes of them
/// zeroed.
#[cfg(feature = "diagnostics")]
static BLOCKS: [[AtomicU64; 4]; 2] = [const { [const { AtomicU64::new(0) }; 4] }; 2];

/// One buffer being made, of a kind and size: counted, with the time until
/// it is dropped, in diagnostics builds; and placed in a block if the pool
/// takes it ([`Making::placed`]).
pub(crate) struct Making {
    kind: usize,
    size: u64,
    #[cfg(feature = "diagnostics")]
    started: std::time::Instant,
    #[cfg(feature = "diagnostics")]
    placed: bool,
}

impl Making {
    /// A buffer of `kind` ([`UPLOAD`], [`SHARED`]) and `size` bytes begins
    /// to be made.
    #[inline]
    pub(crate) fn new(kind: usize, size: u64) -> Making {
        Making {
            kind: kind.min(SHARED),
            size,
            #[cfg(feature = "diagnostics")]
            started: std::time::Instant::now(),
            #[cfg(feature = "diagnostics")]
            placed: false,
        }
    }

    /// The buffer placed in a block, mapped and all zeros, if new small
    /// buffers are ([`on`]) and it is small enough; `None`: the caller makes
    /// one of its own.
    pub(crate) fn placed(&mut self, device: &ID3D12Device) -> Option<(ID3D12Resource, *mut u8)> {
        if !on() || piece_len(self.size).is_none() {
            return None;
        }
        let (buffer, data, _) = place(device, &SMALL[self.kind], self.size, retired)?;
        #[cfg(feature = "diagnostics")]
        {
            self.placed = true;
        }
        Some((buffer, data))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Making {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let kind = self.kind;
        MADE[kind][size_class(self.size)].fetch_add(1, Relaxed);
        COST[kind][0].fetch_add(self.size, Relaxed);
        COST[kind][1].fetch_add(ns, Relaxed);
        COST[kind][2].fetch_max(ns, Relaxed);
        if self.placed {
            COST[kind][3].fetch_add(1, Relaxed);
            COST[kind][4].fetch_add(ns, Relaxed);
        }
    }
}

/// The frame-rate line's part about upload and shared buffers made, per
/// frame; nothing while none was made.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let made: Vec<Vec<u64>> = MADE.iter().map(|k| k.iter().map(|n| n.swap(0, Relaxed)).collect()).collect();
    let cost: Vec<Vec<u64>> = COST.iter().map(|k| k.iter().map(|n| n.swap(0, Relaxed)).collect()).collect();
    let blocks: Vec<Vec<u64>> = BLOCKS.iter().map(|k| k.iter().map(|n| n.swap(0, Relaxed)).collect()).collect();
    if made.iter().flatten().all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1e-9);
    let f = |n: u64| n as f64 / frames;
    let kind = |k: usize| {
        let (m, c, b) = (&made[k], &cost[k], &blocks[k]);
        format!(
            "{:.1} ({:.1}/{:.1}/{:.1}/{:.1}/{:.1} of up to 64 KiB/256 KiB/1 MiB/4 MiB/more), {:.2} MB, {:.2} ms making them \
             (the longest {} us since the last line); {:.1} of them placed in blocks, {:.2} ms; {:.2} blocks made, {:.2} ms; \
             {:.1} pieces used again, {:.2} MB zeroed",
            f(m.iter().sum::<u64>()),
            f(m[0]),
            f(m[1]),
            f(m[2]),
            f(m[3]),
            f(m[4]),
            f(c[0]) / 1e6,
            f(c[1]) / 1e6,
            c[2] / 1000,
            f(c[3]),
            f(c[4]) / 1e6,
            f(b[0]),
            f(b[1]) / 1e6,
            f(b[2]),
            f(b[3]) / 1e6,
        )
    };
    tracing::info!(
        "host buffers made per frame, all threads (Host::upload_buffer, Host::shared_buffer; plan item 7a; \
         VICTORY_SMALL_BUFFER_POOL is {}): upload {}; shared {}",
        if on() { "on" } else { "off" },
        kind(UPLOAD),
        kind(SHARED),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer is counted in the smallest class that holds it.
    #[test]
    fn sizes_go_to_the_smallest_class_that_holds_them() {
        assert_eq!(size_class(0), 0);
        assert_eq!(size_class(64 << 10), 0);
        assert_eq!(size_class((64 << 10) + 1), 1);
        assert_eq!(size_class(256 << 10), 1);
        assert_eq!(size_class(1 << 20), 2);
        assert_eq!(size_class(4 << 20), 3);
        assert_eq!(size_class((4 << 20) + 1), 4);
        assert_eq!(size_class(u64::MAX), SIZES - 1);
    }

    /// Buffers of up to [`MOST`] take whole 64 KiB; larger ones are their own.
    #[test]
    fn small_buffers_take_whole_64_kib_up_to_the_bound() {
        assert_eq!(ALIGN, 64 << 10);
        assert_eq!(piece_len(0), Some(64 << 10));
        assert_eq!(piece_len(256), Some(64 << 10));
        assert_eq!(piece_len(64 << 10), Some(64 << 10));
        assert_eq!(piece_len((64 << 10) + 1), Some(128 << 10));
        assert_eq!(piece_len(MOST), Some(MOST));
        assert_eq!(piece_len(MOST + 1), None);
    }

    /// Pieces taken never overlap; one is handed out again only after it
    /// was given back, and then said to be used before (so it is zeroed);
    /// a free piece is used before a new block is made; the empty blocks
    /// past [`KEPT`] go once everything is back.
    #[test]
    fn pieces_are_cut_once_and_used_again_only_once_given_back() {
        let made = std::cell::Cell::new(0u32);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut pool: Pool<u32> = Pool::new(KEPT, BLOCK);
        let mut taken: Vec<Piece> = Vec::new();
        // Three blocks' worth, in sizes of 64 KiB to 4 MiB.
        let mut bytes = 0;
        let mut i = 0u64;
        while bytes < 3 * BLOCK {
            let len = piece_len((1 + i * 37 % 64) << 16).unwrap();
            let (p, _, again) = pool.take(len, ALIGN, 0, make).unwrap();
            assert!(!again, "a fresh piece is zeros as made");
            assert_eq!(p.start % ALIGN, 0);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
            bytes += len;
            i += 1;
        }
        let blocks = pool.blocks();
        assert_eq!(blocks as u32, made.get());
        // Nothing given back: what is taken now is new memory, never a piece
        // held.
        let (p, _, again) = pool.take(64 << 10, ALIGN, 0, make).unwrap();
        assert!(!again);
        assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
        taken.push(p);
        // One given back (at once, as a piece whose submissions ran is): the
        // next take of its size gets it, used before, and no block is made.
        let first = taken[0];
        let blocks_now = made.get();
        pool.give_at(first, 0);
        let (q, _, again) = pool.take(first.len, ALIGN, 0, make).unwrap();
        assert_eq!((q, again), (first, true));
        assert_eq!(made.get(), blocks_now);
        // Everything back: the empty blocks past those kept go.
        for p in taken.drain(..) {
            pool.give_at(p, 0);
        }
        pool.rested(0);
        assert_eq!(pool.blocks(), KEPT.min(made.get() as usize));
        // A block that cannot be made: none.
        let mut none: Pool<u32> = Pool::new(KEPT, BLOCK);
        assert!(none.take(64 << 10, ALIGN, 0, || None).is_none());
        assert_eq!(none.blocks(), 0);
    }

    /// The order a piece comes back in: the token's last reference (the
    /// device destroying the buffer) calls `gone` once, not before; `gone`
    /// is where the wait for submissions goes ([`retired`]); a piece that
    /// came back through [`Back`] waits in the queue and is free only at the
    /// pool's next use, and is the one handed out then.
    #[test]
    fn a_piece_comes_back_only_when_its_buffer_and_its_submissions_are_done() {
        static MINE: Small = Small::new(UPLOAD);
        static GONE: Mutex<Vec<Piece>> = Mutex::new(Vec::new());
        fn noted(_: &'static Small, piece: Piece) {
            GONE.lock().unwrap().push(piece);
        }
        let piece = Piece { block: 0, start: 64 << 10, len: 64 << 10 };
        MINE.held.fetch_add(piece.len, Ordering::Relaxed);
        let raw = token(&MINE, piece, noted);
        // SAFETY: our token, alive while a reference is.
        unsafe {
            // The buffer's reference, and one the device takes for a while.
            assert_eq!(add_ref(raw), 2);
            let mut seen: *mut c_void = std::ptr::null_mut();
            assert_eq!(query(raw, &IUnknown::IID, &mut seen), HRESULT(0));
            assert_eq!(seen, raw);
            assert_eq!(release(raw), 2);
            assert_eq!(release(raw), 1);
            assert!(GONE.lock().unwrap().is_empty(), "a buffer still held gives nothing back");
            assert_eq!(MINE.held.load(Ordering::Relaxed), piece.len);
            assert_eq!(release(raw), 0);
        }
        assert_eq!(GONE.lock().unwrap().as_slice(), &[piece]);
        assert_eq!(MINE.held.load(Ordering::Relaxed), 0);
        // What `retired` hands to the host's retirement, dropped once the
        // submissions have run: the piece goes to the queue, in order.
        let other = Piece { block: 1, start: 0, len: 128 << 10 };
        drop(Back { small: &MINE, piece });
        drop(Back { small: &MINE, piece: other });
        assert_eq!(MINE.back.lock().unwrap().as_slice(), &[piece, other]);
        // The pool's next use takes them from there (the pool has no such
        // blocks: a test of the queue only).
        drop(MINE.pool());
        assert!(MINE.back.lock().unwrap().is_empty());
    }

    /// A block is made without the pool's lock; misses at the same time wait
    /// for one block and share it; after a block could not be made none is
    /// tried until [`RETRY_MS`] later.
    #[test]
    fn blocks_are_made_without_the_pools_lock_and_misses_share_one() {
        static ONE: Small<u32> = Small::new(UPLOAD);
        let (piece, block, again) = ONE
            .take(64 << 10, || {
                assert!(ONE.pool.try_lock().is_ok(), "a block is made without the pool's lock");
                Some(1)
            })
            .unwrap();
        assert_eq!((piece.start, block, again), (0, 1, false));
        // The block has room: no other is made.
        let (next, block, _) = ONE.take(64 << 10, || panic!("a block made with room in one")).unwrap();
        assert_eq!((next.start, block), (64 << 10, 1));

        // Eight threads miss at once; the one that makes a block takes a
        // while; one block is made and all of them get a piece of it.
        static MANY: Small<u32> = Small::new(UPLOAD);
        static MADE_HERE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let start = std::sync::Barrier::new(8);
        let pieces: Vec<(Piece, u32)> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        let (piece, block, _) = MANY
                            .take(64 << 10, || {
                                std::thread::sleep(std::time::Duration::from_millis(20));
                                Some(MADE_HERE.fetch_add(1, Ordering::Relaxed) + 1)
                            })
                            .unwrap();
                        (piece, block)
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(MADE_HERE.load(Ordering::Relaxed), 1);
        assert!(pieces.iter().all(|&(_, block)| block == 1));
        for (i, (a, _)) in pieces.iter().enumerate() {
            assert!(pieces[i + 1..].iter().all(|(b, _)| a.start + a.len <= b.start || b.start + b.len <= a.start));
        }

        // A block that could not be made: none is tried for a while, then
        // one is again.
        static NONE: Small<u32> = Small::new(SHARED);
        assert!(NONE.take(64 << 10, || None).is_none());
        assert!(NONE.take(64 << 10, || panic!("tried again at once")).is_none());
        NONE.retry_at.store(0, Ordering::Relaxed);
        assert!(NONE.take(64 << 10, || Some(3)).is_some());
    }

    /// On the card: an upload and a shared buffer placed in blocks start as
    /// zeros, the card copies from one into the other, and a piece that
    /// came back is placed again (zeros again) and copied into as well.
    #[test]
    fn small_buffers_are_placed_in_blocks_and_used_again_on_the_card() {
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        let Some(host) = crate::host::host() else {
            eprintln!("no D3D12 device; small buffers in blocks not tested");
            return;
        };
        static UPLOADS: Small = Small::new(UPLOAD);
        static SHAREDS: Small = Small::new(SHARED);
        /// Back at once, as if every submission had run.
        fn at_once(small: &'static Small, piece: Piece) {
            drop(Back { small, piece });
        }
        let device = &host.device;
        // A queue, list and fence of the test's own on the host's device.
        // SAFETY: plain creation.
        let (queue, allocator, list, fence, event) = unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            (queue, allocator, list, fence, event)
        };
        let mut value = 0;
        let mut copy = |from: &ID3D12Resource, to: &ID3D12Resource, len: u64| {
            value += 1;
            // SAFETY: both buffers hold `len` bytes and live until the wait;
            // the list ran before (or never did) when it is reset.
            unsafe {
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                list.CopyBufferRegion(to, 0, from, 0, len);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence, value).unwrap();
                fence.SetEventOnCompletion(value, event).unwrap();
                WaitForSingleObject(event, INFINITE);
            }
        };
        const LEN: u64 = 3000;
        // A first buffer in the upload block, so the one tested lies past it.
        let first = place(device, &UPLOADS, 100, at_once).unwrap();
        let (up, up_data, up_piece) = place(device, &UPLOADS, LEN, at_once).unwrap();
        let (sh, sh_data, sh_piece) = place(device, &SHAREDS, LEN, at_once).unwrap();
        assert!(up_piece.start >= first.2.start + first.2.len);
        // SAFETY: the mappings hold LEN bytes each.
        unsafe {
            assert!(std::slice::from_raw_parts(up_data, LEN as usize).iter().all(|&b| b == 0));
            assert!(std::slice::from_raw_parts(sh_data, LEN as usize).iter().all(|&b| b == 0));
            for i in 0..LEN as usize {
                *up_data.add(i) = (i % 251) as u8;
            }
        }
        copy(&up, &sh, LEN);
        // SAFETY: the copy has run.
        assert!(unsafe { std::slice::from_raw_parts(sh_data, LEN as usize) }.iter().enumerate().all(|(i, &b)| b == (i % 251) as u8));
        assert_eq!(UPLOADS.held.load(Ordering::Relaxed), 2 * (64 << 10));
        drop((up, sh));
        assert_eq!(UPLOADS.held.load(Ordering::Relaxed), 64 << 10, "the buffer's token went with it");
        // The same pieces again, zeros again, and the card writes them.
        let (up, up_data, up_again) = place(device, &UPLOADS, LEN, at_once).unwrap();
        let (sh, sh_data, sh_again) = place(device, &SHAREDS, LEN, at_once).unwrap();
        assert_eq!((up_again, sh_again), (up_piece, sh_piece));
        // SAFETY: as above.
        unsafe {
            assert!(std::slice::from_raw_parts(sh_data, LEN as usize).iter().all(|&b| b == 0));
            assert!(std::slice::from_raw_parts(up_data, LEN as usize).iter().all(|&b| b == 0));
            up_data.write_bytes(0x5a, LEN as usize);
        }
        copy(&up, &sh, LEN);
        // SAFETY: the copy has run.
        assert!(unsafe { std::slice::from_raw_parts(sh_data, LEN as usize) }.iter().all(|&b| b == 0x5a));
        drop((up, sh, first));
        assert_eq!(UPLOADS.held.load(Ordering::Relaxed), 0);
        // SAFETY: the test's own event, waited on no more.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(event) };
        eprintln!("small buffers placed in blocks, copied on the card and placed again");
    }
}
