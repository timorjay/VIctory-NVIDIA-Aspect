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
//!
//! Every place that reads such memory on the CPU after shaders wrote it is
//! listed, with whether it can happen here, in `docs/wc-no-back-reads.md`.
//! `VICTORY_WC_READS` counts the reads of our submissions' steps that land
//! on what is left ([`reads_counted`]); `VICTORY_WC_BACK_ON_READ` brings it
//! back first ([`back_on_read`], `crate::host`'s `wc_back`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};

use crate::shadow::Shadow;

// The copy-back by memory class, and reads of what came back into cached memory (plan item M5).
#[cfg(any(test, feature = "diagnostics"))]
pub(crate) mod class;
mod left;
// Declared ranges cut by the class of each piece (`VICTORY_WC_PIECES`).
pub(crate) mod pieces;

/// The console's write-combined protection bit.
pub(crate) const WRITE_COMBINE: u32 = 0x400;
/// The protection bit of title memory the GPU does not cache: the title's
/// sync memory (a 64 KiB page it waits on memory values in, 0x42404), which
/// its CPU reads. Never a write-combined region: joined to the one beside it,
/// a declared range over both could be left on the card
/// ([`title_memory_protected`]).
const GPU_UNCACHED: u32 = 0x4_0000;

/// Title memory asked for write-combined, as start -> end; no two touch
/// the same byte.
static REGIONS: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());

/// Every reservation `XMemVirtualAlloc` made, as start -> end: what a
/// release of the whole allocation lets go.
static RESERVED: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());

/// Title memory whose console protection lets the GPU reach it but not
/// write it ([`title_memory_gpu_read_only`]), as start -> end; no two touch
/// the same byte.
static GPU_READ_ONLY: RwLock<BTreeMap<u64, u64>> = RwLock::new(BTreeMap::new());

/// Whether [`GPU_READ_ONLY`] holds anything: looked at before its lock, at
/// every range a shader is declared to write.
static ANY_GPU_READ_ONLY: AtomicBool = AtomicBool::new(false);

/// Since the last frame-rate line: bytes shaders were declared to write in
/// GPU read-only title memory, and of them those left out of the copy-back
/// ([`gpu_read_only_no_back`]).
static GPU_READ_ONLY_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Changes of [`REGIONS`] (and of what [`pieces`] knows) so far: what a copy
/// found of them ([`Seen`]) holds until the next.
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
    // Its class, for the guards' counts by class (plan item M2).
    #[cfg(feature = "diagnostics")]
    crate::classes::asked(at, len, protect);
    let (from, to) = (at as u64, at.saturating_add(len) as u64);
    #[cfg(feature = "diagnostics")]
    class::protected(from, to, protect, false);
    // (No longer a placeholder's part; memory the GPU does not cache.)
    pieces::protected(from, to, protect);
    if reserved {
        let mut all = RESERVED.write().unwrap_or_else(|e| e.into_inner());
        cut(&mut all, from, to);
        all.insert(from, to);
    }
    // New memory, or a commit that says what it is from now on: no longer
    // known as GPU read-only (only the parts of a split placeholder are,
    // [`title_memory_gpu_read_only`]).
    if ANY_GPU_READ_ONLY.load(Ordering::Relaxed) {
        gpu_read_only_cut(from, to);
    }
    let wc = protect & WRITE_COMBINE != 0 && protect & GPU_UNCACHED == 0;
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
    #[cfg(feature = "diagnostics")]
    class::unprotected(from, to, len == 0);
    pieces::unprotected(from, to, len == 0);
    let mut regions = REGIONS.write().unwrap_or_else(|e| e.into_inner());
    let to = if len == 0 { to.max(regions.get(&from).copied().unwrap_or(to)) } else { to };
    if cover(&regions, from, to) != 1 {
        cut(&mut regions, from, to);
        CHANGES.fetch_add(1, Ordering::Release);
    }
    drop(regions);
    #[cfg(feature = "diagnostics")]
    crate::classes::forget(from, to);
    if ANY_GPU_READ_ONLY.load(Ordering::Relaxed) {
        // (A release of an allocation not in `RESERVED`: the part that
        // begins there, as for the regions.)
        let to = if len == 0 {
            to.max(GPU_READ_ONLY.read().unwrap_or_else(|e| e.into_inner()).get(&from).copied().unwrap_or(to))
        } else {
            to
        };
        gpu_read_only_cut(from, to);
    }
    // What shaders left there is of no account any more.
    if HELD.load(Ordering::Acquire) {
        book_change(|book| {
            book.left.cut_everywhere(from as usize, to as usize);
            true
        });
    }
}

/// The title split a placeholder and asked for `[at, at + len)` with the
/// console protection `protect`: its class of memory, for the guards' counts
/// by class (`crate::classes`, plan item M2) and the copy-back's (`class`,
/// plan item M5) in diagnostics builds, and whether it is write-combined (or
/// not cached by the GPU) for `VICTORY_WC_PIECES` ([`pieces`]; kept whatever
/// the switch, which can be turned on in a run). Such parts stay out of
/// [`REGIONS`] (see `XMemVirtualAlloc`'s placeholder path; telling
/// `title_memory_protected` would change `VICTORY_WC_NO_BACK`'s regions), and
/// those the GPU only reads are told by [`title_memory_gpu_read_only`].
pub fn title_memory_class(at: usize, len: usize, protect: u32) {
    if at == 0 || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at.saturating_add(len) as u64);
    #[cfg(feature = "diagnostics")]
    {
        crate::classes::asked(at, len, protect);
        class::protected(from, to, protect, true);
    }
    pieces::part(from, to, protect);
}

/// The title split a placeholder and asked for `[at, at + len)` with a
/// protection that has the GPU reach it without writing it (the console's
/// GPU bits: `PAGE_GRAPHICS_NOACCESS` 0x800, `_READONLY` 0x1000, `_EXECUTE`
/// 0x4000 or `_EXECUTE_READ` 0x8000, not `_READWRITE` 0x2000 nor
/// `_EXECUTE_READWRITE` 0x10000). On the console no shader writes there:
/// a write would fault. The title's 185 MB 32-bit graphics heap has three
/// such parts out of five: 10 MB at 0x1004, 1 MB at 0x1404 and its 27 MB of
/// command and argument memory at 0x8404 (the others 0x2404 and 0x2004).
///
/// What it risks: a later change of a part's protection is not seen (no
/// XMem protection call of the title's is hooked), after which shader
/// writes there would not come back with [`gpu_read_only_no_back`]. A new
/// allocation or commit over it, a decommit and a release forget it.
pub fn title_memory_gpu_read_only(at: usize, len: usize) {
    if at == 0 || len == 0 {
        return;
    }
    let (from, to) = (at as u64, at.saturating_add(len) as u64);
    let mut all = GPU_READ_ONLY.write().unwrap_or_else(|e| e.into_inner());
    cut(&mut all, from, to);
    all.insert(from, to);
    ANY_GPU_READ_ONLY.store(true, Ordering::Relaxed);
}

/// `[from, to)` is no longer known as GPU read-only.
fn gpu_read_only_cut(from: u64, to: u64) {
    let mut all = GPU_READ_ONLY.write().unwrap_or_else(|e| e.into_inner());
    cut(&mut all, from, to);
    ANY_GPU_READ_ONLY.store(!all.is_empty(), Ordering::Relaxed);
}

/// The parts of `[start, end)` that lie in GPU read-only title memory, in
/// order and cut to it.
fn gpu_read_only_parts(start: u64, end: u64) -> Vec<(u64, u64)> {
    if !ANY_GPU_READ_ONLY.load(Ordering::Relaxed) || start >= end {
        return Vec::new();
    }
    let all = GPU_READ_ONLY.read().unwrap_or_else(|e| e.into_inner());
    let mut parts: Vec<(u64, u64)> =
        all.range(..end).rev().take_while(|&(_, &e)| e > start).map(|(&s, &e)| (s.max(start), e.min(end))).collect();
    parts.reverse();
    parts
}

/// Whether shader writes declared over GPU read-only title memory
/// ([`title_memory_gpu_read_only`]) are left out of the copy-back
/// (`VICTORY_GPU_READ_ONLY_NO_BACK`, on; `=0`: copied back as before; with
/// `VICTORY_AB` naming it, on and off while the title runs): those bytes are not kept,
/// compared, fetched or landed, since the console cannot have had a shader
/// write them. Only ranges a shader's views declare (`draw.rs`); a copy's
/// destination is the title's own command and stays declared. From
/// NotRexed (GPL-3.0): standing at the
/// waterside on an RTX 4060 Ti, 1,340 MB a frame were declared written
/// there (views bound for unordered access reach over the 32-bit heap's
/// read-only parts), and in turns of 3 s the frame was 0.76 +- 0.72 ms
/// shorter with them left out. Here (RTX 5070, Ryzen 7 7700, Series S
/// 1080p, 30 Nov): in turns of 23 s -1.50 +- 0.54 ms of frame; at launch
/// +1.2 fps (0.5 to 1.9, three pairs), p95 -1.5 ms, captures alike and no
/// warning of one build only. The risk is [`title_memory_gpu_read_only`]'s.
pub(crate) fn gpu_read_only_no_back() -> bool {
    crate::toggled!("VICTORY_GPU_READ_ONLY_NO_BACK")
}

/// The parts of `[address, address + len)` that a shader's writes may have
/// reached and come back, in order: all of it but what lies in GPU read-only
/// title memory with [`gpu_read_only_no_back`]. `None`: all of it, as one
/// range (nothing read-only there, or the switch off). Counted for the
/// frame-rate line.
pub(crate) fn shader_writable(address: u64, len: u64) -> Option<Vec<(u64, u64)>> {
    if !ANY_GPU_READ_ONLY.load(Ordering::Relaxed) || !(cfg!(feature = "diagnostics") || gpu_read_only_no_back()) {
        return None;
    }
    let end = address.saturating_add(len);
    let read_only = gpu_read_only_parts(address, end);
    if read_only.is_empty() {
        return None;
    }
    let bytes: u64 = read_only.iter().map(|&(from, to)| to - from).sum();
    GPU_READ_ONLY_BYTES[0].fetch_add(bytes, Ordering::Relaxed);
    if !gpu_read_only_no_back() {
        return None;
    }
    GPU_READ_ONLY_BYTES[1].fetch_add(bytes, Ordering::Relaxed);
    let mut rest = Vec::with_capacity(read_only.len() + 1);
    let mut at = address;
    for (from, to) in read_only {
        if from > at {
            rest.push((at, from));
        }
        at = at.max(to);
    }
    if at < end {
        rest.push((at, end));
    }
    Some(rest)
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
/// memory and for those wholly inside. Then, for [`pieces`], the changes it
/// looked at and whether its title memory touches write-combined memory of
/// either kind, packed the same way.
#[derive(Default)]
pub(crate) struct Seen(AtomicU64, AtomicU64);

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

/// Whether the steps of a submission that read title memory on the CPU
/// where shaders' writes were left on the card first bring those bytes back
/// (`VICTORY_WC_BACK_ON_READ=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs).
///
/// With [`on`], what a declared range's shaders write in write-combined
/// memory stays in the copy's card side, and title memory keeps the older
/// bytes. Upstream's cutscenes went near black with every such range left
/// there (see the file). A reader of ours that takes the title's bytes on
/// the CPU (a title buffer copy, a constant buffer filled from title
/// memory, a texture's memory, vertices expanded, another host copy of the
/// same bytes) passes those older bytes on to the card, and none of them
/// waits, since the range is not declared. With this switch, before such a
/// submission's steps run, the flights in the air are waited for, the pages
/// read that lie in what was left are fetched from the copy's card side,
/// and what the shaders wrote there goes into title memory as the landing
/// of a declared range puts it with the relay (`Shadow::card_merge_relay`:
/// what the card's side holds where it differs from the CPU's side, but
/// where the CPU's side holds title bytes still to go up). That is the
/// normal copy-back, for those pages alone and only when a read finds them.
/// A range a later submission writes again is left again.
///
/// What it does not see: the title's own reads (write-combined memory is not
/// guarded for reads, and a guard that would be cannot be made safe: see
/// `docs/wc-no-back-reads.md`), and our reads outside a submission's steps,
/// which are counted only. What was left while neither this nor
/// [`reads_counted`] was on is not in the book: it is found from the next
/// submission that writes it on.
pub(crate) fn back_on_read() -> bool {
    crate::asked!("VICTORY_WC_BACK_ON_READ")
}

/// Whether what is left on the card is booked and the reads that land on
/// it are counted for the frame line: with [`back_on_read`], or alone with
/// `VICTORY_WC_READS=1` (off by default; with `VICTORY_AB` naming it, on and
/// off while the title runs). Alone it changes nothing the card or the
/// title sees, but it costs the submitting thread a step of its own per
/// range left and a look per step of each submission (some 33,000 steps a
/// frame, a binary search each), which is why it is not on by default.
pub(crate) fn reads_counted() -> bool {
    back_on_read() || crate::asked!("VICTORY_WC_READS")
}

/// What was left, and the copies it was left in by number.
#[derive(Default)]
struct Book {
    left: left::Left,
    copies: std::collections::HashMap<u64, Weak<Shadow>>,
    /// `left` as one list ([`left::Left::flat`]), made again at a change.
    flat: Arc<Vec<(usize, usize)>>,
}

static BOOK: Mutex<Option<Book>> = Mutex::new(None);

/// Whether [`BOOK`] holds anything: a submission with nothing left looks no
/// further.
static HELD: AtomicBool = AtomicBool::new(false);

/// `change` made to the book under its lock; if it says it changed
/// anything, the flat list is made again.
fn book_change(change: impl FnOnce(&mut Book) -> bool) {
    let mut book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
    let book = book.get_or_insert_with(Book::default);
    if !change(book) {
        return;
    }
    if book.copies.len() > 64 {
        // (Copies with nothing left go; a copy's number is never given again.)
        let held: std::collections::HashSet<u64> = book.left.copies().collect();
        book.copies.retain(|copy, _| held.contains(copy));
    }
    book.flat = Arc::new(book.left.flat());
    HELD.store(!book.left.is_empty(), Ordering::Release);
}

/// At a submission, in the order of its steps (the step that
/// `HostList::defer_left` put in for [`left_on_card`]): what the shaders of
/// copy `shadow` write at `[address, address + len)` stays on the card.
pub(crate) fn left_written(shadow: &Arc<Shadow>, address: usize, len: usize) {
    let (start, size) = shadow.span();
    let (from, to) = (address.max(start as usize), address.saturating_add(len).min((start + size) as usize));
    let id = shadow.id();
    // Declared at every submission: nearly all add nothing.
    let known = BOOK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|b| b.left.holds(id, from, to));
    if known || from >= to {
        return;
    }
    book_change(|book| {
        book.copies.entry(id).or_insert_with(|| Arc::downgrade(shadow));
        book.left.add(id, from, to)
    });
}

/// The book as one list (in order, joined), if it holds anything.
pub(crate) fn left_flat() -> Option<Arc<Vec<(usize, usize)>>> {
    if !HELD.load(Ordering::Acquire) {
        return None;
    }
    BOOK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|b| b.flat.clone()).filter(|f| !f.is_empty())
}

/// Whether `[from, to)` touches `flat` ([`left_flat`]).
pub(crate) fn touches(flat: &[(usize, usize)], from: usize, to: usize) -> bool {
    left::touches(flat, from, to)
}

/// The bytes of `[from, to)` that `flat` holds.
pub(crate) fn left_bytes(flat: &[(usize, usize)], from: usize, to: usize) -> u64 {
    left::bytes_in(flat, from, to)
}

/// The parts of `[from, to)` left on the card, by copy: the copy and the
/// title addresses. Copies let go since are taken out of the book.
pub(crate) fn left_in(from: usize, to: usize) -> Vec<(Arc<Shadow>, usize, usize)> {
    let mut gone = Vec::new();
    let found: Vec<(Arc<Shadow>, usize, usize)> = {
        let book = BOOK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(book) = book.as_ref() else {
            return Vec::new();
        };
        book.left
            .hits(from, to)
            .into_iter()
            .filter_map(|(copy, a, b)| match book.copies.get(&copy).and_then(Weak::upgrade) {
                Some(shadow) => Some((shadow, a, b)),
                None => {
                    gone.push(copy);
                    None
                }
            })
            .collect()
    };
    if !gone.is_empty() {
        book_change(|book| {
            gone.iter().for_each(|&copy| book.left.forget(copy));
            true
        });
    }
    found
}

/// `[from, to)` of copy `copy` is in title memory again ([`back_on_read`]).
pub(crate) fn brought_back(copy: u64, from: usize, to: usize) {
    book_change(|book| {
        book.left.cut(copy, from, to);
        true
    });
}

/// Who read title memory where what shaders wrote was left on the card
/// ([`READS`]' places).
#[derive(Clone, Copy)]
pub(crate) enum Read {
    /// A title buffer copy on the CPU (`Step::Copy`): its source.
    Copy,
    /// Upload memory filled from title memory (`Step::Fill`): constant
    /// buffers of descriptor tables, the start of an uploaded buffer.
    Fill,
    /// A texture's memory, uploaded from title memory (`Step::Texture`).
    Texture,
    /// A copy at its place (`Step::Placed`) whose source goes up through
    /// upload memory.
    Placed,
    /// Work of ours on the title's bytes (`Step::Host` with a range: a rect
    /// list's vertices expanded).
    Host,
    /// A refresh of another host copy of the same bytes (`Step::Refresh`).
    Refresh,
    /// A queue's wait for a memory value (`crate::list::ValueWait`).
    Wait,
}

/// Since the last frame-rate line, per [`Read`]: reads that landed on what
/// is left, and their bytes there.
static READS: [[AtomicU64; 2]; 7] = [const { [const { AtomicU64::new(0) }; 2] }; 7];

/// Since the last frame-rate line ([`back_on_read`]): fetches, pages
/// fetched, bytes put into title memory, microseconds the submitting thread
/// waited for the flights and the fetch.
static FETCHES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A read by `read` of `bytes` bytes that lie in what is left.
pub(crate) fn seen(read: Read, bytes: u64) {
    let i = read as usize;
    READS[i][0].fetch_add(1, Ordering::Relaxed);
    READS[i][1].fetch_add(bytes, Ordering::Relaxed);
}

/// For a reader outside a submission's steps: `read` reads `[at, at + len)`
/// now; counted if that lands on what is left (with [`reads_counted`]).
pub(crate) fn seen_at(read: Read, at: usize, len: usize) {
    // (And on what came back into cached memory, `VICTORY_CACHED_READS`.)
    #[cfg(feature = "diagnostics")]
    class::seen_at(read, at, len);
    if !HELD.load(Ordering::Relaxed) || !reads_counted() {
        return;
    }
    let to = at.saturating_add(len);
    if let Some(flat) = left_flat()
        && touches(&flat, at, to)
    {
        seen(read, left_bytes(&flat, at, to));
    }
}

/// A fetch ([`back_on_read`]) brought `pages` pages back, `written` bytes
/// of them into title memory, after a wait of `us` microseconds.
pub(crate) fn fetched(pages: u64, written: u64, us: u64) {
    for (i, n) in [1, pages, written, us].into_iter().enumerate() {
        FETCHES[i].fetch_add(n, Ordering::Relaxed);
    }
}

/// The frame-rate line's part for the reads ([`reads_counted`]): per frame,
/// the reads that landed on what is left, by who read, and what was fetched
/// for them.
#[cfg(feature = "diagnostics")]
pub(crate) fn reads_line(frames: f64) {
    let reads = READS.each_ref().map(|r| [0, 1].map(|i| r[i].swap(0, Ordering::Relaxed)));
    let fetches = [0, 1, 2, 3].map(|i| FETCHES[i].swap(0, Ordering::Relaxed));
    if !reads_counted() && reads.iter().all(|r| r[0] == 0) {
        return;
    }
    let (ranges, bytes) =
        BOOK.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or((0, 0), |b| (b.flat.len(), b.left.bytes()));
    let names = ["copies", "fills", "textures", "copies at their place", "work of ours", "other copies' refreshes", "memory waits"];
    let read: Vec<String> = names
        .iter()
        .zip(&reads)
        .map(|(name, [n, b])| format!("{name} {:.1} ({:.1} KB)", *n as f64 / frames, *b as f64 / 1024.0 / frames))
        .collect();
    tracing::info!(
        "reads of shader writes left on the card per frame (VICTORY_WC_BACK_ON_READ {}): {}; {:.2} fetches, {:.1} pages, \
         {:.1} KB into title memory, {:.2} ms waited; left now: {ranges} ranges, {} MB",
        if back_on_read() { "on" } else { "off" },
        read.join(", "),
        fetches[0] as f64 / frames,
        fetches[1] as f64 / frames,
        fetches[2] as f64 / 1024.0 / frames,
        fetches[3] as f64 / 1e3 / frames,
        bytes >> 20,
    );
}

/// The frame-rate line's part: what was left on the card per frame, and the
/// write-combined memory known.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    pieces::line(frames);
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

/// The frame-rate line's part for GPU read-only title memory: what shaders
/// were declared to write there per frame, what of it was left out
/// ([`gpu_read_only_no_back`]), and the memory known.
#[cfg(feature = "diagnostics")]
pub(crate) fn read_only_line(frames: f64) {
    let [declared, left] = [0, 1].map(|i| GPU_READ_ONLY_BYTES[i].swap(0, Ordering::Relaxed));
    if declared == 0 && !gpu_read_only_no_back() {
        return;
    }
    let (parts, known) = {
        let all = GPU_READ_ONLY.read().unwrap_or_else(|e| e.into_inner());
        (all.len(), all.iter().map(|(s, e)| e - s).sum::<u64>())
    };
    tracing::info!(
        "GPU read-only title memory per frame (VICTORY_GPU_READ_ONLY_NO_BACK {}): {:.1} MB declared written by shaders there, \
         {:.1} MB of it left out of the copy-back; {parts} parts of {} MB known",
        if gpu_read_only_no_back() { "on" } else { "off" },
        declared as f64 / 1048576.0 / frames,
        left as f64 / 1048576.0 / frames,
        known >> 20,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A declared range keeps what lies outside GPU read-only memory, in
    /// order; nothing is cut once that memory is let go, or asked for again.
    /// (Through `gpu_read_only_parts`: the switch is off in tests.)
    #[test]
    fn gpu_read_only_parts_of_a_range() {
        let base = 0x7c00_0000_0000usize;
        let at = |o: usize| (base + o) as u64;
        title_memory_gpu_read_only(base + 0x3000, 0x2000);
        title_memory_gpu_read_only(base, 0x1000);
        assert_eq!(gpu_read_only_parts(at(0x800), at(0x4000)), [(at(0x800), at(0x1000)), (at(0x3000), at(0x4000))]);
        assert_eq!(gpu_read_only_parts(at(0x1000), at(0x3000)), [], "between them");
        assert_eq!(gpu_read_only_parts(at(0x4000), at(0x4000)), [], "an empty range");
        // A part released (its own start, not in `RESERVED`), the other
        // asked for again as other memory.
        title_memory_unprotected(base + 0x3000, 0);
        assert_eq!(gpu_read_only_parts(at(0), at(0x8000)), [(at(0), at(0x1000))], "the second let go");
        title_memory_protected(base, 0x1000, 0x2404, false);
        assert_eq!(gpu_read_only_parts(at(0), at(0x8000)), [], "asked for again");
        title_memory_unprotected(base, 0x1000);
    }

    /// The title's sync page (write-combined, not cached by the GPU) right
    /// after a write-combined region is not joined to it: a range reaching
    /// into it is not one region's.
    #[test]
    fn memory_the_gpu_does_not_cache_is_no_write_combined_region() {
        let base = 0x7d00_0000_0000usize;
        title_memory_protected(base, 0x20_0000, 0x2404, true);
        title_memory_protected(base + 0x20_0000, 0x1_0000, 0x4_2404, true);
        let map = REGIONS.read().unwrap_or_else(|e| e.into_inner()).clone();
        let (from, to) = (base as u64, (base + 0x20_0000) as u64);
        assert_eq!(cover(&map, from, to), 2, "the write-combined region itself");
        assert_eq!(cover(&map, to, to + 0x1_0000), 1, "the sync page: no region");
        assert_eq!(cover(&map, to - 0x1000, to + 0x1000), 3, "a range over both: not left on the card");
        title_memory_unprotected(base, 0);
        title_memory_unprotected(base + 0x20_0000, 0);
    }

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
