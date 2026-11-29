//! Diagnostics of the title's mapping calls (victory-hle `xmem`:
//! `XMemMapPhysicalPages`, its scatter, and the page-mapping copies of
//! `CopyPageMappingsBatchX`): the kernel calls made for them and those the
//! switches `VICTORY_MAP_SAME_SKIP`, `VICTORY_MAP_KEEP_SPLITS`,
//! `VICTORY_MAP_LOOKUPS` and `VICTORY_MAP_BATCH` left out, and the time the
//! title's threads spent in them. Never for play.
//!
//! Why: these calls run on the title's own threads, and each kernel call
//! waits for the process's one address-space lock, which our guards'
//! protection changes take too. Upstream (trustno1-coder/VIctory-NVIDIA,
//! fb838e82's notes) counted in 143 s of a streaming run 445,503 maps
//! (20.1 s) and 349,175 unmaps (32.6 s); one page-mapping copy took 467 ms
//! of a frame of 608. Logged every frame-rate line, per frame; nothing while
//! no mapping call was made.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering::Relaxed};

/// A kernel call that changes or asks about a mapping.
#[derive(Clone, Copy, Debug)]
pub enum Kernel {
    /// `UnmapViewOfFile2`.
    Unmap,
    /// A placeholder split (`VirtualFree` with `MEM_PRESERVE_PLACEHOLDER`).
    Split,
    /// `MapViewOfFile3`.
    Map,
    /// `VirtualAlloc` with `MEM_COMMIT` of a view's pages.
    Commit,
    /// `VirtualQuery` of a placeholder.
    Query,
    /// `VirtualProtect` of a kept view's guarded blocks.
    Protect,
}

const KINDS: usize = 6;

/// Since the last line: kernel calls made, by [`Kernel`] (all threads,
/// faults that make views real included).
static MADE: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// Since the last line: kernel calls left out, by [`Kernel`].
static AVOIDED: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// Since the last line: the title's mapping calls, their pages, nanoseconds
/// in them, nanoseconds of those waiting for the views' lock; then the
/// takings of that lock and the notices to the GPU side that batches saved.
static TITLE: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The four switches as the last call found them: bits 1 same skip, 2 keep
/// splits, 4 lookups, 8 batch.
static SWITCHES: AtomicU8 = AtomicU8::new(0);

/// `n` kernel calls of `kind` made.
pub fn made(kind: Kernel, n: u64) {
    MADE[kind as usize].fetch_add(n, Relaxed);
}

/// `n` kernel calls of `kind` left out.
pub fn avoided(kind: Kernel, n: u64) {
    AVOIDED[kind as usize].fetch_add(n, Relaxed);
}

/// One of the title's mapping calls, the outermost on its thread: its pages,
/// nanoseconds, and nanoseconds of them waiting for the views' lock.
pub fn title_call(pages: u64, ns: u64, waited: u64) {
    for (i, n) in [1, pages, ns, waited].into_iter().enumerate() {
        TITLE[i].fetch_add(n, Relaxed);
    }
}

/// A batch saved `locks` takings of the views' lock and `notices` notices to
/// the GPU side.
pub fn saved(locks: u64, notices: u64) {
    TITLE[4].fetch_add(locks, Relaxed);
    TITLE[5].fetch_add(notices, Relaxed);
}

/// The switches as a call found them ([`SWITCHES`]).
pub fn switches(bits: u8) {
    SWITCHES.store(bits, Relaxed);
}

/// The frame-rate line's part about mapping calls, per frame.
pub(crate) fn line(frames: f64) {
    let made: Vec<u64> = MADE.iter().map(|n| n.swap(0, Relaxed)).collect();
    let avoided: Vec<u64> = AVOIDED.iter().map(|n| n.swap(0, Relaxed)).collect();
    let title: Vec<u64> = TITLE.iter().map(|n| n.swap(0, Relaxed)).collect();
    if title[0] == 0 && made.iter().chain(&avoided).all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1e-9);
    let f = |n: u64| n as f64 / frames;
    let bits = SWITCHES.load(Relaxed);
    let on = |bit: u8| if bits & bit != 0 { "on" } else { "off" };
    tracing::info!(
        "the title's mapping calls per frame: {:.1} calls of {:.1} pages, {:.2} ms on its threads ({:.2} of them waiting for the views' lock); \
         kernel calls made (all threads): {:.1} unmaps, {:.1} splits, {:.1} maps, {:.1} commits, {:.1} queries, {:.1} protection changes of kept views; \
         left out: {:.1} unmaps and {:.1} maps of views kept (VICTORY_MAP_SAME_SKIP is {}), {:.1} splits (VICTORY_MAP_KEEP_SPLITS is {}), \
         {:.1} queries (VICTORY_MAP_LOOKUPS is {}); {:.1} takings of the views' lock and {:.1} notices to the GPU side saved (VICTORY_MAP_BATCH is {})",
        f(title[0]),
        f(title[1]),
        f(title[2]) / 1e6,
        f(title[3]) / 1e6,
        f(made[Kernel::Unmap as usize]),
        f(made[Kernel::Split as usize]),
        f(made[Kernel::Map as usize]),
        f(made[Kernel::Commit as usize]),
        f(made[Kernel::Query as usize]),
        f(made[Kernel::Protect as usize]),
        f(avoided[Kernel::Unmap as usize]),
        f(avoided[Kernel::Map as usize]),
        on(1),
        f(avoided[Kernel::Split as usize]),
        on(2),
        f(avoided[Kernel::Query as usize]),
        on(4),
        f(title[4]),
        f(title[5]),
        on(8),
    );
}
