//! The copy-back of shader writes by the class of title memory it lands in
//! (plan item M5, diagnostics only): "large GPU writes to cached
//! non-coherent memory left on the card, as `WC_NO_BACK` does for
//! write-combined; first classify the compare passes by memory class".
//!
//! The title's memory comes in four classes (sweep plan, section 7):
//! CPU-only (`0x4`), cached GPU-noncoherent (`0x2004`, about 4 GB),
//! coherent (`0x22004`, about 2.5 GB) and write-combined (`0x2404`, about
//! 2.2 GB). `crate::wc` keeps only the write-combined regions; here the
//! protection of all of it is kept (by `title_memory_protected` and the
//! parts of split placeholders, `title_memory_class`: write-combined memory
//! is counted apart by which of the two it came by, since only the first
//! makes a region `WC_NO_BACK` leaves ranges in), and every declared
//! range compared after a submission is counted by the class its start
//! lies in and by its size (under 64 KiB, under `VICTORY_WC_NO_BACK_KB`,
//! that or more): ranges, bytes compared, bytes fetched from the card (the
//! relay's fetch of the pieces its compare flagged), the relay's fetch wait
//! and merge for them (apportioned by the bytes fetched; for copies in the
//! PC's memory the merge, apportioned by the bytes compared), and per class
//! the bytes written into title memory. Ranges `WC_NO_BACK` leaves on the
//! card are not compared and not here (`crate::wc::line` counts them).
//!
//! And with `VICTORY_CACHED_READS=1`: what came back into cached
//! GPU-noncoherent memory from ranges of `VICTORY_WC_NO_BACK_KB` or more
//! (what a rule like `WC_NO_BACK`'s would leave on the card) is booked for
//! [`KEEP_FRAMES`] frames, and the reads of ours that land on it are
//! counted as `VICTORY_WC_READS` counts those of what is left: a
//! submission's steps (title buffer copies, fills of upload memory,
//! textures, copies at their place, work of ours) and a queue's wait for a
//! memory value. The title's own reads are not seen: cached memory is
//! guarded for writes only (`crate::watch`), and the title's CPU is what
//! reads cached memory on the console. Whether it does after its signals
//! is what any switch built on this has to settle first.
// (Built for its tests without diagnostics.)
#![cfg_attr(not(feature = "diagnostics"), allow(dead_code))]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use super::{Read, WRITE_COMBINE};

/// A class of title memory, by the console protection asked for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Class {
    /// Not asked for through a call we see (or let go since).
    Unknown = 0,
    /// No GPU access asked (`0x4`).
    CpuOnly = 1,
    /// GPU read-write, cached on the CPU, not coherent (`0x2004`).
    Cached = 2,
    /// GPU read-write, coherent (`0x22004`).
    Coherent = 3,
    /// GPU read-write, write-combined on the CPU (`0x2404`), asked for as
    /// memory of its own: inside a write-combined region (`crate::wc`).
    WriteCombined = 4,
    /// The same, asked for as a part of a split placeholder (the 32-bit
    /// graphics heap's 47 MB part): in no write-combined region.
    WriteCombinedPart = 5,
    /// GPU access other than read-write (read-only, execute), or uncached
    /// (by the CPU, or by the GPU: the title's sync page).
    Other = 6,
}

const CLASSES: usize = 7;

/// The names the frame line gives [`Class`]es, in their order.
const NAMES: [&str; CLASSES] = [
    "memory of no known class",
    "CPU-only (0x4)",
    "cached GPU-noncoherent (0x2004)",
    "coherent (0x22004)",
    "write-combined inside a write-combined region (0x2404)",
    "write-combined parts of split placeholders (0x2404)",
    "GPU read-only and other",
];

/// The console's GPU access bits (`PAGE_GRAPHICS_NOACCESS` 0x800,
/// `_READONLY` 0x1000, `_READWRITE` 0x2000, `_EXECUTE` 0x4000,
/// `_EXECUTE_READ` 0x8000, `_EXECUTE_READWRITE` 0x10000), those that let
/// it write, coherence, the CPU's uncached bit, and the GPU's (the title's
/// sync page, 0x42404, which its CPU reads: never write-combined here).
const GPU_ANY: u32 = 0x800 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x1_0000;
const GPU_WRITE: u32 = 0x2000 | 0x1_0000;
const COHERENT: u32 = 0x2_0000;
const UNCACHED: u32 = 0x200;
const GPU_UNCACHED: u32 = 0x4_0000;

/// The class of memory asked for with `protect`; `part`: as a part of a
/// split placeholder.
pub(crate) fn of(protect: u32, part: bool) -> Class {
    match of_asked(protect) {
        Class::WriteCombined if part => Class::WriteCombinedPart,
        class => class,
    }
}

/// [`of`] whichever way it was asked for.
fn of_asked(protect: u32) -> Class {
    if protect & GPU_ANY == 0 {
        Class::CpuOnly
    } else if protect & GPU_WRITE == 0 || protect & (UNCACHED | GPU_UNCACHED) != 0 {
        Class::Other
    } else if protect & WRITE_COMBINE != 0 {
        Class::WriteCombined
    } else if protect & COHERENT != 0 {
        Class::Coherent
    } else {
        Class::Cached
    }
}

/// Sizes of declared ranges: under 64 KiB, under `least`, `least` or more.
const BUCKETS: usize = 3;

/// The size class of a range of `len` bytes, with `least` the size a
/// `WC_NO_BACK`-like rule leaves on the card (`crate::wc::least`).
fn bucket(len: u64, least: u64) -> usize {
    // (A least of 0 leaves every range on the card: all count as big.)
    if len >= least {
        2
    } else if len >= 64 << 10 {
        1
    } else {
        0
    }
}

/// What a declared range is counted as: its class and size.
pub(crate) type Kind = (Class, usize);

/// The class of all title memory seen, by the protection asked for: start
/// -> (end, class); no two touch the same byte.
static PROTECTIONS: RwLock<BTreeMap<u64, (u64, Class)>> = RwLock::new(BTreeMap::new());

/// `[from, to)` taken out of `map`: what it overlaps keeps its parts before
/// and after it.
fn cut(map: &mut BTreeMap<u64, (u64, Class)>, from: u64, to: u64) {
    let hit: Vec<(u64, u64, Class)> =
        map.range(..to).rev().take_while(|&(_, &(end, _))| end > from).map(|(&s, &(e, c))| (s, e, c)).collect();
    for (start, end, class) in hit {
        map.remove(&start);
        if start < from {
            map.insert(start, (from, class));
        }
        if end > to {
            map.insert(to, (end, class));
        }
    }
}

/// The title asked for `[from, to)` as `protect`; `part`: as a part of a
/// split placeholder (`title_memory_class`).
pub(crate) fn protected(from: u64, to: u64, protect: u32, part: bool) {
    if from >= to {
        return;
    }
    let mut map = PROTECTIONS.write().unwrap_or_else(|e| e.into_inner());
    cut(&mut map, from, to);
    map.insert(from, (to, of(protect, part)));
}

/// The title let `[from, to)` go; `whole`: a release of the allocation at
/// `from`, which reaches at least to the end of what begins there.
pub(crate) fn unprotected(from: u64, to: u64, whole: bool) {
    let mut map = PROTECTIONS.write().unwrap_or_else(|e| e.into_inner());
    let to = if whole { to.max(map.get(&from).map_or(to, |&(end, _)| end)) } else { to };
    cut(&mut map, from, to);
}

/// The class of the title memory at `at`.
pub(crate) fn class_at(at: usize) -> Class {
    let at = at as u64;
    let map = PROTECTIONS.read().unwrap_or_else(|e| e.into_inner());
    match map.range(..=at).next_back() {
        Some((_, &(end, class))) if at < end => class,
        _ => Class::Unknown,
    }
}

/// [`STATS`]' fields: declared ranges compared, their bytes, bytes fetched
/// from the card for them, microseconds of fetch and merge apportioned.
const RANGES: usize = 0;
const COMPARED: usize = 1;
const FETCHED: usize = 2;
const US: usize = 3;
const FIELDS: usize = 4;

/// Since the last frame line, per class and size ([`Kind`]). Added to by
/// the threads that land flights, per range, not per draw.
static STATS: [[[AtomicU64; FIELDS]; BUCKETS]; CLASSES] =
    [const { [const { [const { AtomicU64::new(0) }; FIELDS] }; BUCKETS] }; CLASSES];

/// Since the last frame line, per class: bytes the copy-back wrote into
/// title memory.
static WRITTEN: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

/// A declared range `[from, from + len)` (title addresses) is compared
/// after a submission (on the card, or on the CPU for a copy in the PC's
/// memory): counted (and in [`SPANS`] if it spans classes), and what it
/// counts as.
pub(crate) fn compared(from: usize, len: usize) -> Kind {
    let kind = (spans(from as u64, from.saturating_add(len) as u64), bucket(len as u64, super::least()));
    let s = &STATS[kind.0 as usize][kind.1];
    s[RANGES].fetch_add(1, Ordering::Relaxed);
    s[COMPARED].fetch_add(len as u64, Ordering::Relaxed);
    kind
}

/// The copy-back wrote `bytes` into title memory of `class`.
pub(crate) fn written(class: Class, bytes: u64) {
    if bytes > 0 {
        WRITTEN[class as usize].fetch_add(bytes, Ordering::Relaxed);
    }
}

/// A declared range `[from, from + len)` compared and merged on the CPU, or
/// whose card compare's result is merged per range (not the relay's): of
/// it `bytes` went into title memory ([`compared`], [`written`], and
/// [`came_back`] for the whole range).
pub(crate) fn landed(from: usize, len: usize, bytes: u64) -> Kind {
    let kind = compared(from, len);
    written(kind.0, bytes);
    if bytes > 0 {
        came_back(kind, &[(from, from.saturating_add(len))]);
    }
    kind
}

/// `us` cut among `weights` in proportion, each part rounded down.
fn apportion(weights: &[u64], us: u64) -> Vec<u64> {
    let total: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    weights.iter().map(|&w| (u128::from(us) * u128::from(w)).checked_div(total).map_or(0, |q| q as u64)).collect()
}

/// Bytes of one landing by [`Kind`], kept on the landing thread and added
/// to [`STATS`] once.
#[derive(Default)]
pub(crate) struct Tally {
    bytes: [[u64; BUCKETS]; CLASSES],
}

impl Tally {
    pub(crate) fn add(&mut self, kind: Kind, bytes: u64) {
        self.bytes[kind.0 as usize][kind.1] += bytes;
    }

    /// The bytes added were fetched from the card.
    pub(crate) fn fetched(&self) {
        for (c, sizes) in self.bytes.iter().enumerate() {
            for (b, &n) in sizes.iter().enumerate() {
                if n > 0 {
                    STATS[c][b][FETCHED].fetch_add(n, Ordering::Relaxed);
                }
            }
        }
    }

    /// `us` of work is put to the kinds in proportion to their bytes.
    pub(crate) fn spent(&self, us: u64) {
        let flat: Vec<u64> = self.bytes.iter().flatten().copied().collect();
        for (i, part) in apportion(&flat, us).into_iter().enumerate() {
            if part > 0 {
                STATS[i / BUCKETS][i % BUCKETS][US].fetch_add(part, Ordering::Relaxed);
            }
        }
    }
}

/// The bytes of `[from, to)` by the class of the memory they lie in: a
/// range's start says nothing of the rest (the 32-bit graphics heap's parts
/// are GPU read-only, write-combined and cached in a row, and a view of the
/// whole heap reaches over all of them).
fn split(from: u64, to: u64) -> [u64; CLASSES] {
    let mut out = [0u64; CLASSES];
    walk(from, to, |start, end, class| out[class as usize] += end - start);
    out
}

/// `piece` called for each piece of `[from, to)` in order, cut to it, with
/// the class of the memory it lies in (memory of no known class between
/// parts and around them is a piece too). Pieces of one class may follow
/// one another.
fn walk(from: u64, to: u64, mut piece: impl FnMut(u64, u64, Class)) {
    if from >= to {
        return;
    }
    let map = PROTECTIONS.read().unwrap_or_else(|e| e.into_inner());
    // From the part that holds `from` (if one does) on.
    let first = map.range(..=from).next_back().map_or(from, |(&start, _)| start);
    let mut at = from;
    for (&start, &(end, class)) in map.range(first..to) {
        if end <= at {
            continue;
        }
        let start = start.max(at);
        if start > at {
            piece(at, start, Class::Unknown);
        }
        let end = end.min(to);
        piece(start, end, class);
        at = end;
        if at >= to {
            break;
        }
    }
    if at < to {
        piece(at, to, Class::Unknown);
    }
}

/// Since the last frame line, of the declared ranges compared whose bytes
/// lie in memory of more than one class (memory of no known class counts
/// as one): [0] ranges, [1] their bytes, [2] their bytes write-combined
/// inside a region, [3] in write-combined parts of split placeholders, [4]
/// in write-combined pieces (of either kind, those that touch joined, the
/// title's sync page in none) of `VICTORY_WC_NO_BACK_KB` or more: what
/// cutting such a range by the class of each piece would leave on the card
/// under `WC_NO_BACK`'s rule (the rest would be compared).
static SPANS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The class of the memory at `from` (a declared range `[from, to)`'s, as
/// [`compared`] counts it); counted in [`SPANS`] if the range spans
/// classes. (The 32-bit graphics heap's parts lie in a row, read-only,
/// write-combined and cached, and views over the heap are declared whole:
/// some 140 to 170 MB a range.)
fn spans(from: u64, to: u64) -> Class {
    let least = super::least().max(1);
    let (mut first, mut many) = (None, false);
    let mut bytes = [0u64; CLASSES];
    // The write-combined piece being walked, and those of `least` or more.
    let (mut run, mut big) = (0u64, 0u64);
    walk(from, to, |start, end, class| {
        let first = *first.get_or_insert(class);
        many |= class != first;
        bytes[class as usize] += end - start;
        if matches!(class, Class::WriteCombined | Class::WriteCombinedPart) {
            run += end - start;
        } else {
            if run >= least {
                big += run;
            }
            run = 0;
        }
    });
    if run >= least {
        big += run;
    }
    if many {
        let wc = |c: Class| bytes[c as usize];
        for (i, n) in [1, to - from, wc(Class::WriteCombined), wc(Class::WriteCombinedPart), big].into_iter().enumerate() {
            if n > 0 {
                SPANS[i].fetch_add(n, Ordering::Relaxed);
            }
        }
    }
    first.unwrap_or(Class::Unknown)
}

/// Since the last frame line, of the big declared ranges (the last size)
/// the card compared: [0] ranges, [1] those whose compare found no piece
/// changed, [2] the bytes of those; then from [3] on, the bytes compared by
/// the class of the memory they lie in, and from [3 + CLASSES] on the bytes
/// fetched by the class of each piece's own memory.
static BIG: [AtomicU64; 3 + 2 * CLASSES] = [const { AtomicU64::new(0) }; 3 + 2 * CLASSES];

/// A declared range `[from, from + len)` the card compared after a
/// submission: of its pieces (`first..first + pieces` of the copy `copy`),
/// those in `flagged` (sorted, as the relay takes them) were found changed.
/// Counted for the frame line if it is big: whether its compare found
/// anything, and its bytes by the class of the memory they lie in. A big
/// range compared after a submission whose shaders wrote nothing there is
/// all card time (some 0.3 ms per 147 MB on an RTX 5070) for no byte.
pub(crate) fn big_compared(from: usize, len: usize, (copy, first, pieces): (usize, u32, u32), flagged: &[(usize, u32)]) {
    if bucket(len as u64, super::least()) != 2 {
        return;
    }
    let lo = flagged.partition_point(|&p| p < (copy, first));
    let hi = flagged.partition_point(|&p| p < (copy, first.saturating_add(pieces)));
    BIG[0].fetch_add(1, Ordering::Relaxed);
    if hi <= lo {
        BIG[1].fetch_add(1, Ordering::Relaxed);
        BIG[2].fetch_add(len as u64, Ordering::Relaxed);
    }
    for (c, bytes) in split(from as u64, from.saturating_add(len) as u64).into_iter().enumerate() {
        if bytes > 0 {
            BIG[3 + c].fetch_add(bytes, Ordering::Relaxed);
        }
    }
}

/// [`compared`] for a declared range `(from, to)` of a copy in the card's
/// memory on the relay, with [`big_compared`] if the card compared it
/// (`pieces`: the copy by address, its first piece and how many).
pub(crate) fn card_compared((from, to): (usize, usize), pieces: Option<(usize, u32, u32)>, flagged: &[(usize, u32)]) -> Kind {
    let len = to.saturating_sub(from);
    if let Some(pieces) = pieces {
        big_compared(from, len, pieces, flagged);
    }
    compared(from, len)
}

/// A piece at `[at, at + len)` (title addresses) was fetched from the card
/// after a compare: counted by the class of its own memory, not of the
/// start of the range it was flagged under ([`compared`]).
pub(crate) fn piece_fetched(at: usize, len: usize) {
    BIG[3 + CLASSES + class_at(at) as usize].fetch_add(len as u64, Ordering::Relaxed);
}

/// The frame line's part of [`big_compared`] and [`piece_fetched`].
#[cfg(feature = "diagnostics")]
fn big_line(frames: f64) {
    let all = BIG.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if all[0] == 0 && all[3 + CLASSES..].iter().all(|&n| n == 0) {
        return;
    }
    let by_class = |from: usize| -> String {
        let parts: Vec<String> = (0..CLASSES)
            .filter(|&c| all[from + c] > 0)
            .map(|c| format!("{} {:.1}", NAMES[c], all[from + c] as f64 / 1048576.0 / frames))
            .collect();
        if parts.is_empty() { "none".into() } else { parts.join(", ") }
    };
    tracing::info!(
        "big declared ranges compared on the card per frame ({} KiB or more): {:.1}, {:.1} of them found nothing changed ({:.1} MB \
         compared for nothing); MB they compared by the class of the memory they lie in: {}; MB fetched from the card by the class \
         of each piece's own memory (all sizes): {}",
        super::least() >> 10,
        all[0] as f64 / frames,
        all[1] as f64 / frames,
        all[2] as f64 / 1048576.0 / frames,
        by_class(3),
        by_class(3 + CLASSES),
    );
}

/// How many frames what came back stays in [`BACK`].
pub(crate) const KEEP_FRAMES: u64 = 4;

/// Ranges of title memory and the frame they came back in: in order and
/// apart, a range coming back again takes the bytes it covers.
#[derive(Default)]
struct Back {
    ranges: BTreeMap<usize, (usize, u64)>,
}

impl Back {
    fn add(&mut self, from: usize, to: usize, frame: u64) {
        if from >= to {
            return;
        }
        let hit: Vec<(usize, usize, u64)> =
            self.ranges.range(..to).rev().take_while(|&(_, &(end, _))| end > from).map(|(&s, &(e, f))| (s, e, f)).collect();
        for (start, end, f) in hit {
            self.ranges.remove(&start);
            if start < from {
                self.ranges.insert(start, (from, f));
            }
            if end > to {
                self.ranges.insert(to, (end, f));
            }
        }
        self.ranges.insert(from, (to, frame));
    }

    /// What came back before `now - keep` goes.
    fn prune(&mut self, now: u64, keep: u64) {
        self.ranges.retain(|_, &mut (_, frame)| frame.saturating_add(keep) > now);
    }

    /// As one list, in order, joined where ranges touch.
    fn flat(&self) -> Vec<(usize, usize)> {
        let mut out: Vec<(usize, usize)> = Vec::with_capacity(self.ranges.len());
        for (&from, &(to, _)) in &self.ranges {
            match out.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => out.push((from, to)),
            }
        }
        out
    }

    fn bytes(&self) -> u64 {
        self.ranges.iter().map(|(&from, &(to, _))| (to - from) as u64).sum()
    }
}

/// What came back lately into cached GPU-noncoherent memory from big
/// declared ranges, and it as one list.
static BACK: Mutex<Option<(Back, Arc<Vec<(usize, usize)>>)>> = Mutex::new(None);

/// Whether [`BACK`] holds anything.
static HELD: AtomicBool = AtomicBool::new(false);

/// Whether what came back is booked and the reads of ours that land on it
/// counted (`VICTORY_CACHED_READS=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs): a step of the submitting
/// thread per submission and a binary search per step, as
/// `VICTORY_WC_READS`.
pub(crate) fn reads_counted() -> bool {
    crate::asked!("VICTORY_CACHED_READS")
}

/// `change` made to the book; it is pruned and its list made again.
fn back_change(change: impl FnOnce(&mut Back)) {
    let mut back = BACK.lock().unwrap_or_else(|e| e.into_inner());
    let (book, flat) = back.get_or_insert_with(Default::default);
    change(book);
    book.prune(crate::frame::current(), KEEP_FRAMES);
    *flat = Arc::new(book.flat());
    HELD.store(!book.ranges.is_empty(), Ordering::Release);
}

/// Whether what comes back for a declared range of `kind` is booked
/// ([`came_back`]): a big range of cached GPU-noncoherent memory, with
/// [`reads_counted`].
pub(crate) fn booked(kind: Kind) -> bool {
    kind == (Class::Cached, 2) && reads_counted()
}

/// What the copy-back wrote into `[from, to)` of a declared range of
/// `kind`: booked if [`reads_counted`] and it is a big range of cached
/// GPU-noncoherent memory. `spans` are title ranges.
pub(crate) fn came_back(kind: Kind, spans: &[(usize, usize)]) {
    if spans.is_empty() || !booked(kind) {
        return;
    }
    let frame = crate::frame::current();
    back_change(|book| spans.iter().for_each(|&(from, to)| book.add(from, to, frame)));
}

/// The book as one list, if it holds anything.
pub(crate) fn back_flat() -> Option<Arc<Vec<(usize, usize)>>> {
    if !HELD.load(Ordering::Acquire) {
        return None;
    }
    BACK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(_, flat)| flat.clone()).filter(|f| !f.is_empty())
}

/// Since the last frame line, per [`Read`]: reads of ours that landed on
/// the book, and their bytes there.
static READS: [[AtomicU64; 2]; 7] = [const { [const { AtomicU64::new(0) }; 2] }; 7];

/// `read` reads `[from, to)`: counted if that lands on `flat`
/// ([`back_flat`]).
pub(crate) fn seen_in(flat: &[(usize, usize)], read: Read, from: usize, to: usize) {
    if super::left::touches(flat, from, to) {
        let i = read as usize;
        READS[i][0].fetch_add(1, Ordering::Relaxed);
        READS[i][1].fetch_add(super::left::bytes_in(flat, from, to), Ordering::Relaxed);
    }
}

/// For a reader outside a submission's steps: `read` reads `[at, at + len)`
/// now (`crate::wc::seen_at`).
pub(crate) fn seen_at(read: Read, at: usize, len: usize) {
    if !HELD.load(Ordering::Relaxed) || !reads_counted() {
        return;
    }
    if let Some(flat) = back_flat() {
        seen_in(&flat, read, at, at.saturating_add(len));
    }
}

/// The frame line's part: per frame, the copy-back by class and size, and
/// with [`reads_counted`] the reads of what came back into cached memory.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    big_line(frames);
    let stats = STATS.each_ref().map(|sizes| sizes.each_ref().map(|f| f.each_ref().map(|n| n.swap(0, Ordering::Relaxed))));
    let written = WRITTEN.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    let reads = READS.each_ref().map(|r| [0, 1].map(|i| r[i].swap(0, Ordering::Relaxed)));
    let mut parts = Vec::new();
    for (c, sizes) in stats.iter().enumerate() {
        if sizes.iter().all(|f| f[RANGES] == 0) && written[c] == 0 {
            continue;
        }
        let each = |field: usize, scale: f64, places: usize| -> String {
            sizes.iter().map(|f| format!("{:.*}", places, f[field] as f64 / scale / frames)).collect::<Vec<_>>().join("/")
        };
        parts.push(format!(
            "{}: ranges {}, MB compared {}, MB fetched from the card {}, ms of fetch and merge {}; {:.2} MB written into title memory",
            NAMES[c],
            each(RANGES, 1.0, 1),
            each(COMPARED, 1048576.0, 1),
            each(FETCHED, 1048576.0, 2),
            each(US, 1000.0, 2),
            written[c] as f64 / 1048576.0 / frames,
        ));
    }
    let spanning = SPANS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    if spanning[0] > 0 {
        let mb = |n: u64| n as f64 / 1048576.0 / frames;
        tracing::info!(
            "declared ranges compared per frame over memory of more than one class (plan M5; no known class counts as one): {:.1}, \
             {:.1} MB; of them {:.1} MB write-combined inside a write-combined region, {:.1} MB write-combined in parts of split \
             placeholders, {:.1} MB in write-combined pieces of {} KiB or more (what VICTORY_WC_NO_BACK's rule would leave on the \
             card, the ranges cut by the class of each piece)",
            spanning[0] as f64 / frames,
            mb(spanning[1]),
            mb(spanning[2]),
            mb(spanning[3]),
            mb(spanning[4]),
            super::least() >> 10,
        );
    }
    if !parts.is_empty() {
        tracing::info!(
            "copy-backs of shader writes by memory class per frame (plan M5; declared ranges under 64 KiB / under {} KiB / that or more, \
             by the class their start lies in; times apportioned by bytes fetched, or compared in the PC's memory): {}",
            super::least() >> 10,
            parts.join("; "),
        );
    }
    if !reads_counted() && reads.iter().all(|r| r[0] == 0) {
        return;
    }
    let (ranges, bytes) = {
        let mut back = BACK.lock().unwrap_or_else(|e| e.into_inner());
        match back.as_mut() {
            Some((book, flat)) => {
                book.prune(crate::frame::current(), KEEP_FRAMES);
                *flat = Arc::new(book.flat());
                HELD.store(!book.ranges.is_empty(), Ordering::Release);
                (flat.len(), book.bytes())
            }
            None => (0, 0),
        }
    };
    let names = ["copies", "fills", "textures", "copies at their place", "work of ours", "other copies' refreshes", "memory waits"];
    let read: Vec<String> = names
        .iter()
        .zip(&reads)
        .map(|(name, [n, b])| format!("{name} {:.1} ({:.1} KB)", *n as f64 / frames, *b as f64 / 1024.0 / frames))
        .collect();
    tracing::info!(
        "reads of ours per frame of cached GPU-noncoherent memory that came back in the last {KEEP_FRAMES} frames from declared ranges \
         of {} KiB or more (VICTORY_CACHED_READS; the title's own reads are not seen): {}; booked now: {ranges} ranges, {:.1} MB",
        super::least() >> 10,
        read.join(", "),
        bytes as f64 / 1048576.0,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_of_the_titles_protections() {
        for (protect, class) in [
            (0x4, Class::CpuOnly),
            (0x4_2404, Class::Other), // the title's sync page: not cached by the GPU
            (0x2004, Class::Cached),
            (0x22004, Class::Coherent),
            (0x2404, Class::WriteCombined),
            (0x1004, Class::Other),  // GPU read-only
            (0x1404, Class::Other),  // write-combined, GPU read-only
            (0x8404, Class::Other),  // GPU execute-read
            (0x2204, Class::Other),  // uncached
            (0x1_0004, Class::Cached), // GPU execute-read-write
            (0x404, Class::CpuOnly),
        ] {
            assert_eq!(of(protect, false), class, "{protect:#x}");
        }
        // Parts of split placeholders: write-combined ones apart.
        assert_eq!(of(0x2404, true), Class::WriteCombinedPart);
        assert_eq!(of(0x2004, true), Class::Cached);
        assert_eq!(of(0x4_2404, true), Class::Other);
    }

    #[test]
    fn sizes_by_the_least_left_on_the_card() {
        let least = 1 << 20;
        assert_eq!(bucket(0, least), 0);
        assert_eq!(bucket((64 << 10) - 1, least), 0);
        assert_eq!(bucket(64 << 10, least), 1);
        assert_eq!(bucket(least - 1, least), 1);
        assert_eq!(bucket(least, least), 2);
        // A least of 0 leaves every range: all count as big.
        assert_eq!(bucket(0, 0), 2);
    }

    #[test]
    fn time_is_cut_by_bytes() {
        assert_eq!(apportion(&[1, 3], 100), [25, 75]);
        assert_eq!(apportion(&[0, 0], 100), [0, 0]);
        assert_eq!(apportion(&[], 100), Vec::<u64>::new());
        assert_eq!(apportion(&[u64::MAX, u64::MAX], u64::MAX), [u64::MAX / 2, u64::MAX / 2]);
    }

    /// Through the functions the title's calls reach, at addresses no other
    /// test uses (the map is the process's).
    #[test]
    fn protections_follow_the_titles_calls() {
        let base = 0x7b00_0000_0000usize;
        let at = |o: usize| (base + o) as u64;
        protected(at(0), at(0x100_0000), 0x2004, false);
        assert_eq!(class_at(base + 0x80_0000), Class::Cached);
        // A commit inside it of another kind, as the 32-bit heap's parts.
        protected(at(0x10_0000), at(0x20_0000), 0x2404, false);
        assert_eq!(class_at(base + 0xf_ffff), Class::Cached);
        assert_eq!(class_at(base + 0x10_0000), Class::WriteCombined);
        assert_eq!(class_at(base + 0x20_0000), Class::Cached);
        assert_eq!(class_at(base + 0x100_0000), Class::Unknown);
        // Decommitted in part, then released whole from its start.
        unprotected(at(0x80_0000), at(0x80_1000), false);
        assert_eq!(class_at(base + 0x80_0000), Class::Unknown);
        assert_eq!(class_at(base + 0x80_1000), Class::Cached);
        unprotected(at(0), at(1), true);
        assert_eq!(class_at(base + 0x10), Class::Unknown);
        // (The parts after the first do not begin at the release's start.)
        assert_eq!(class_at(base + 0x10_0000), Class::WriteCombined);
        unprotected(at(0), at(0x100_0000), false);
        assert_eq!(class_at(base + 0x90_0000), Class::Unknown);
    }

    /// The bytes of a range by the class of the memory they lie in, at
    /// addresses no other test uses.
    #[test]
    fn a_range_is_split_by_the_class_of_its_bytes() {
        let base = 0x7c00_0000_0000u64;
        // The 32-bit graphics heap's layout: read-only, write-combined,
        // cached, then nothing known.
        protected(base, base + 0x100, 0x8404, true);
        protected(base + 0x100, base + 0x300, 0x2404, true);
        protected(base + 0x300, base + 0x700, 0x2004, true);
        let s = split(base + 0x80, base + 0x800);
        assert_eq!(s[Class::Other as usize], 0x80);
        assert_eq!(s[Class::WriteCombinedPart as usize], 0x200);
        assert_eq!(s[Class::WriteCombined as usize], 0);
        assert_eq!(s[Class::Cached as usize], 0x400);
        assert_eq!(s[Class::Unknown as usize], 0x100);
        assert_eq!(s.iter().sum::<u64>(), 0x780);
        // Inside one part; before every part; empty.
        assert_eq!(split(base + 0x310, base + 0x320)[Class::Cached as usize], 0x10);
        assert_eq!(split(base - 0x40, base)[Class::Unknown as usize], 0x40);
        assert_eq!(split(base + 0x10, base + 0x10), [0; CLASSES]);
        // A hole between two parts.
        protected(base + 0x900, base + 0xa00, 0x2004, false);
        let s = split(base + 0x6f0, base + 0x910);
        assert_eq!((s[Class::Cached as usize], s[Class::Unknown as usize]), (0x20, 0x200));
        unprotected(base, base + 0xa00, false);
    }

    /// A range over the 32-bit heap's parts spans classes; its write-combined
    /// pieces of the least size or more are what a cut by class would leave.
    #[test]
    fn ranges_over_classes_are_counted_with_their_write_combined_pieces() {
        let base = 0x7a00_0000_0000u64;
        let mb = 1u64 << 20;
        protected(base, base + mb, 0x8404, true);
        protected(base + mb, base + 3 * mb, 0x2404, true);
        protected(base + 3 * mb, base + 5 * mb, 0x2004, true);
        let before = SPANS.each_ref().map(|n| n.load(Ordering::Relaxed));
        assert_eq!(spans(base + mb / 2, base + 4 * mb), Class::Other, "the class of its start");
        assert_eq!(spans(base + 3 * mb, base + 4 * mb), Class::Cached, "inside one part: not counted");
        let after = SPANS.each_ref().map(|n| n.load(Ordering::Relaxed));
        let added: Vec<u64> = after.iter().zip(&before).map(|(a, b)| a - b).collect();
        // (Tests run at once and share the counters: at least what this one adds.)
        assert!(added[0] >= 1 && added[1] >= 3 * mb + mb / 2, "{added:?}");
        assert!(added[3] >= 2 * mb && added[4] >= 2 * mb, "{added:?}");
        unprotected(base, base + 5 * mb, false);
    }

    #[test]
    fn what_came_back_is_kept_for_its_frames() {
        let mut book = Back::default();
        book.add(0x1000, 0x3000, 1);
        book.add(0x3000, 0x4000, 2);
        book.add(0x8000, 0x9000, 5);
        assert_eq!(book.flat(), [(0x1000, 0x4000), (0x8000, 0x9000)]);
        assert_eq!(book.bytes(), 0x4000);
        // Coming back again takes the bytes it covers, with its frame.
        book.add(0x2000, 0x3800, 4);
        assert_eq!(book.ranges.len(), 4);
        book.prune(6, 4);
        assert_eq!(book.flat(), [(0x2000, 0x3800), (0x8000, 0x9000)]);
        book.prune(9, 4);
        assert!(book.flat().is_empty());
        book.add(0x10, 0x10, 9);
        assert!(book.ranges.is_empty(), "an empty range");
    }

    #[test]
    fn reads_count_only_what_lands_on_the_book() {
        let flat = [(0x1000, 0x2000), (0x4000, 0x5000)];
        let before = READS[Read::Fill as usize].each_ref().map(|n| n.load(Ordering::Relaxed));
        seen_in(&flat, Read::Fill, 0x1800, 0x4100);
        seen_in(&flat, Read::Fill, 0x2000, 0x4000);
        let after = READS[Read::Fill as usize].each_ref().map(|n| n.load(Ordering::Relaxed));
        assert_eq!([after[0] - before[0], after[1] - before[1]], [1, 0x900]);
    }
}
