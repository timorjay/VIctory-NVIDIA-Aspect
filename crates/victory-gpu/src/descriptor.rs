//! Descriptor heaps: zeroed memory, with handles that are plain addresses
//! (CPU and GPU alike, as on the console).
//!
//! Descriptor sizes: views 32 bytes and samplers 16, the size of RDNA 2's
//! image and sampler descriptors, so a title that copies descriptors itself
//! moves whole ones. Render target and depth views are ours alone; 128 bytes
//! leaves room for whatever stride a title assumes.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{self, DESCRIPTOR_HEAP, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid};
use crate::resource::{Memory, PAGEABLE_IIDS};

mod entries;
#[cfg(windows)]
pub(crate) mod host;

const HEAP_IIDS: [Iid; 4] = [
    guid(
        0x8efb471d,
        0x616c,
        0x4f49,
        [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct HeapDesc {
    kind: u32,
    count: u32,
    flags: u32,
    nodes: u32,
}

/// Newer titles (the title) pass the description followed by
/// memory of their own for the descriptors: an address and its size in
/// bytes, or a null address to have the heap allocate (inferred from the
/// title's call sites; older titles pass the plain description).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Placement {
    address: u64,
    size: u64,
}

#[repr(C)]
pub(crate) struct Heap {
    object: Object,
    desc: HeapDesc,
    /// The first descriptor: in `memory`, or in the title's own memory.
    pub(crate) start: u64,
    memory: Option<Memory>,
    /// Shader-visible view and sampler heaps get a host heap with the same
    /// descriptor order when a draw first uses them (decision 0007, step
    /// 3); slots written before wait in `pending`.
    #[cfg(windows)]
    host: std::sync::OnceLock<Option<host::HostHeap>>,
    #[cfg(windows)]
    pending: std::sync::Mutex<Vec<u32>>,
    /// Changed pages of a placed shader-visible heap. Some titles copy
    /// descriptor records into it as bytes, without a descriptor API call.
    #[cfg(windows)]
    written: Option<crate::watch::Tracked>,
}

pub(crate) fn heap<'a>(this: This) -> &'a Heap {
    // SAFETY: called from descriptor heap methods only.
    unsafe { &*this.cast::<Heap>() }
}

impl Heap {
    /// Whether this is a sampler heap.
    pub(crate) fn samplers(&self) -> bool {
        self.desc.kind == SAMPLERS
    }

    /// The host heap, made on first use from what the title wrote so far.
    /// Made late because a host view heap the size of the title's
    /// costs over 100 MB of commit, which its boot needs for its page pool.
    #[cfg(windows)]
    pub(crate) fn host(&self) -> Option<&host::HostHeap> {
        if let Some(h) = self.host.get() {
            return h.as_ref();
        }
        if self.desc.flags & SHADER_VISIBLE == 0 || !matches!(self.desc.kind, VIEWS_KIND | SAMPLERS)
        {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // A recorder can take the fast path as soon as the OnceLock is
        // initialized. Publish only after replaying the queued writes.
        self.host
            .get_or_init(|| {
                let step = u64::from(increment(self.desc.kind)?);
                let h = host::HostHeap::new(self.samplers(), self.desc.count)?;
                for i in pending.drain(..) {
                    h.mirror(i, self.start + u64::from(i) * step, false);
                }
                Some(h)
            })
            .as_ref()
    }

    /// The handle of descriptor `index` of this heap.
    #[cfg(windows)]
    pub(crate) fn handle(&self, index: u32) -> Option<u64> {
        let step = u64::from(increment(self.desc.kind)?);
        (index < self.desc.count).then(|| self.start + u64::from(index) * step)
    }

    /// The descriptor index of `handle` in this heap, if it lies in it.
    pub(crate) fn index(&self, handle: u64) -> Option<u32> {
        index_at(self.start, self.desc.count, increment_shift(self.desc.kind)?, handle)
    }
}

/// The index of the descriptor at `handle` in a heap of `count` that starts
/// at `start`, whose descriptors are `1 << shift` bytes apart, if it lies in
/// it. Shifted, not divided: a draw asks this for every table entry it reads,
/// several times (`crate::draw::State::tables`, `heap_of`), and the step,
/// read from [`increment`] by the heap's kind, was a 64-bit division each
/// time. Every step is a power of two, so the two are the same number.
fn index_at(start: u64, count: u32, shift: u32, handle: u64) -> Option<u32> {
    let index = handle.checked_sub(start)? >> shift;
    (index < u64::from(count)).then_some(index as u32)
}

/// The power of two [`increment`] is for `kind`.
fn increment_shift(kind: u32) -> Option<u32> {
    increment(kind).map(u32::trailing_zeros)
}

const VIEWS_KIND: u32 = 0;
const SAMPLERS: u32 = 1;
const SHADER_VISIBLE: u32 = 1;

/// Shader-visible heaps by address range, for mirroring descriptor writes:
/// start, end, heap.
#[cfg(windows)]
///
/// Held shared while a heap found here is used (by every thread that writes
/// descriptors, and by [`sync_heaps`]), alone only where heaps come and go.
static SHADER_HEAPS: std::sync::RwLock<Vec<(u64, u64, usize)>> = std::sync::RwLock::new(Vec::new());

/// Makes the host descriptor for what the title wrote at `handle`, if it
/// is in a shader-visible heap. Keeps `SHADER_HEAPS` locked for the duration
/// so `Heap::drop` cannot free the heap concurrently.
#[cfg(windows)]
fn mirror(handle: u64) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let Some(&(_, _, at)) = heaps
        .iter()
        .find(|&&(start, end, _)| (start..end).contains(&handle))
    else {
        return;
    };
    // SAFETY: registered heaps stay alive until `Heap::drop`, which takes
    // the `SHADER_HEAPS` lock we hold here.
    let heap = unsafe { &*(at as *const Heap) };
    let Some(index) = heap.index(handle) else {
        return;
    };
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.push(index),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                host.mirror(index, handle, false);
            }
        }
    }
}

/// [`mirror`] of `count` descriptors `step` bytes apart from `start`, the
/// heap found and its host looked at once for all of them where they lie in
/// one heap (each on its own otherwise). A `CopyDescriptorsSimple` of 300
/// descriptors read the heaps' list, locked it and the heap's `pending`
/// 300 times (after Marvisak/VIctory pull request 3265; CPU list item 13).
#[cfg(windows)]
fn mirror_range(start: u64, count: u64, step: u64) {
    if count <= 1 {
        if count == 1 {
            mirror(start);
        }
        return;
    }
    let end = start + (count - 1) * step;
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    let Some(&(_, _, at)) = heaps
        .iter()
        .find(|&&(first, last, _)| (first..last).contains(&start) && (first..last).contains(&end))
    else {
        drop(heaps);
        for i in 0..count {
            mirror(start + i * step);
        }
        return;
    };
    // SAFETY: as in `mirror`: the heap stays while `SHADER_HEAPS` is held.
    let heap = unsafe { &*(at as *const Heap) };
    let indices = (0..count).filter_map(|i| heap.index(start + i * step).map(|index| (index, start + i * step)));
    let mut pending = heap.pending.lock().unwrap_or_else(|e| e.into_inner());
    match heap.host.get() {
        None => pending.extend(indices.map(|(index, _)| index)),
        Some(host) => {
            drop(pending);
            if let Some(host) = host {
                for (index, handle) in indices {
                    host.mirror(index, handle, false);
                }
            }
        }
    }
}

/// Whether [`sync_heaps`] is done (`VICTORY_HEAP_SYNC=0`: not).
#[cfg(windows)]
fn sync_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_SYNC").is_none_or(|v| v != "0"))
}

/// Whether a submission's [`sync_heaps`] is done by a thread of its own
/// beside the rest of the preparing (`VICTORY_HEAP_SYNC_ASIDE=0`: in front of
/// it, as before).
///
/// It took 13 ms a frame of the submitting thread (session play-1125-0203:
/// 230 changed heap pages and 470,000 slots in 30 submissions). What it makes
/// are the host heap's descriptors, which the card reads: it has to be done
/// before the lists go to the queue, and nothing of the preparing looks at
/// them (what a draw reads through a table it made itself, when recorded).
#[cfg(windows)]
fn sync_aside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| sync_on() && std::env::var_os("VICTORY_HEAP_SYNC_ASIDE").is_none_or(|v| v != "0"))
}

/// How long that thread waits for a submission before it makes a round of its
/// own (`VICTORY_HEAP_SYNC_EARLY=<ms>`, 4 if not given; `0`: none). The title
/// copies its records while it records, and the first submission of a frame
/// found all of them: 8 ms waited for (run cpu-2). A round made meanwhile
/// leaves it those written since.
#[cfg(windows)]
fn sync_early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = std::env::var("VICTORY_HEAP_SYNC_EARLY").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4u64);
        (ms > 0).then(|| std::time::Duration::from_millis(ms))
    })
}

/// The thread's work: rounds asked for, rounds done.
#[cfg(windows)]
static SYNC_ROUNDS: (std::sync::Mutex<(u64, u64)>, std::sync::Condvar) = (std::sync::Mutex::new((0, 0)), std::sync::Condvar::new());

/// [`sync_heaps`], begun; done when it is dropped (with [`sync_aside`]), or
/// when this returns.
#[cfg(windows)]
pub(crate) struct SyncedHeaps(Option<u64>);

#[cfg(windows)]
pub(crate) fn begin_sync_heaps() -> SyncedHeaps {
    if !sync_aside() {
        sync_heaps();
        return SyncedHeaps(None);
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    static THREAD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    STARTED.call_once(|| {
        let made = std::thread::Builder::new().name("victory-heap-sync".into()).spawn(|| {
            crate::cores::keep_on_fast_cores("victory-heap-sync");
            crate::cores::raise_helper();
            let rounds = || SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
            /// A round is over, however it ends.
            struct Over;
            impl Drop for Over {
                fn drop(&mut self) {
                    SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
                    SYNC_ROUNDS.1.notify_all();
                }
            }
            // Between the rounds asked for, while submissions come.
            let mut last = std::time::Instant::now();
            loop {
                let mut r = rounds();
                let mut asked = r.0 != r.1;
                while !asked {
                    let Some(every) = sync_early().filter(|_| last.elapsed().as_millis() < 500) else {
                        r = SYNC_ROUNDS.1.wait(r).unwrap_or_else(|e| e.into_inner());
                        asked = r.0 != r.1;
                        continue;
                    };
                    let (back, over) = SYNC_ROUNDS.1.wait_timeout(r, every).unwrap_or_else(|e| e.into_inner());
                    r = back;
                    asked = r.0 != r.1;
                    if over.timed_out() {
                        break;
                    }
                }
                drop(r);
                // (Seen at every round: `VICTORY_AB` may switch it.)
                crate::cores::helper_priority_now();
                let _over = asked.then(|| {
                    last = std::time::Instant::now();
                    Over
                });
                let _round =
                    crate::timeline::span(if asked { "the heaps' records, for a submission" } else { "the heaps' records, early" });
                let _ = std::panic::catch_unwind(sync_heaps);
            }
        });
        THREAD.store(made.is_ok(), std::sync::atomic::Ordering::Release);
    });
    if !THREAD.load(std::sync::atomic::Ordering::Acquire) {
        sync_heaps();
        return SyncedHeaps(None);
    }
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    rounds.0 += 1;
    let mine = rounds.0;
    drop(rounds);
    SYNC_ROUNDS.1.notify_all();
    SyncedHeaps(Some(mine))
}

/// [`begin_sync_heaps`] for a submission that needs round `mark` (one that
/// began after what it reads was written, `crate::heap_marks`): asked for if
/// it has not been. 0: as [`begin_sync_heaps`]. After
/// trustno1-coder/VIctory-NVIDIA d2e24b3b (Belobug/VIctory-Belobug-AMD
/// 673be0e and a609a2f).
#[cfg(windows)]
pub(crate) fn begin_sync_heaps_after(mark: u64) -> SyncedHeaps {
    if mark == 0 || !sync_aside() {
        return begin_sync_heaps();
    }
    // (The thread is started by the first `begin_sync_heaps`.)
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        drop(rounds);
        return begin_sync_heaps();
    }
    let asked = rounds.0 < mark;
    rounds.0 = rounds.0.max(mark);
    drop(rounds);
    use crate::heap_marks::{EARLY_ROUNDS, LATE_ROUNDS, STATS};
    if asked {
        SYNC_ROUNDS.1.notify_all();
        STATS[LATE_ROUNDS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    } else {
        STATS[EARLY_ROUNDS].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    SyncedHeaps(Some(mark))
}

/// The number of a round of the heaps' records that begins after this call,
/// asked for if none is waiting to begin (at the title's submit: the round
/// runs while the submission waits in the line). 0 if the records are not
/// synced by a thread of their own (or it has not started yet).
#[cfg(windows)]
pub(crate) fn round_after_now() -> u64 {
    if !sync_aside() {
        return 0;
    }
    let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        return 0;
    }
    let (round, ask) = crate::heap_marks::round_after(rounds.0, rounds.1);
    if ask {
        rounds.0 = round;
        drop(rounds);
        SYNC_ROUNDS.1.notify_all();
        crate::heap_marks::STATS[crate::heap_marks::ROUNDS_ASKED].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    round
}

/// The number of the first round that begins after this call, not asked for
/// ([`begin_sync_heaps_after`] asks for it if nobody did). 0 as
/// [`round_after_now`].
#[cfg(windows)]
pub(crate) fn round_mark() -> u64 {
    if !sync_aside() {
        return 0;
    }
    let rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
    if rounds.1 == 0 && rounds.0 == 0 {
        return 0;
    }
    rounds.0 + 1
}

/// Whether `[at, at + len)` touches the title memory of a placed
/// shader-visible heap of descriptors.
#[cfg(windows)]
pub(crate) fn in_shader_heap(at: usize, len: usize) -> bool {
    let (from, to) = (at as u64, at as u64 + len as u64);
    SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|&(start, end, _)| from < end && start < to)
}

#[cfg(windows)]
impl Drop for SyncedHeaps {
    fn drop(&mut self) {
        let Some(mine) = self.0 else {
            return;
        };
        let began = std::time::Instant::now();
        let mut rounds = SYNC_ROUNDS.0.lock().unwrap_or_else(|e| e.into_inner());
        while rounds.1 < mine {
            rounds = SYNC_ROUNDS.1.wait(rounds).unwrap_or_else(|e| e.into_inner());
        }
        drop(rounds);
        SYNCED[6].fetch_add(began.elapsed().as_micros() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Mirrors records copied directly into placed shader-visible heaps. Calls
/// to `Create*View` are already mirrored by [`mirror`]; raw CPU copies leave
/// only write-watch pages to reveal which slots changed.
///
/// Upstream VIctory 86a5ed6 does the same and counts 1,300 to 14,400 such
/// slots a frame in the world of the title this fork works on, against a
/// few hundred views made by calls; without it those host slots stayed
/// null, or went on showing what they showed before.
/// `VICTORY_HEAP_SYNC=0`: not done, as before. [`SYNCED`] counts.
#[cfg(windows)]
pub(crate) fn sync_heaps() {
    use std::sync::atomic::Ordering::Relaxed;
    if !sync_on() {
        return;
    }
    let started = std::time::Instant::now();
    let (mut pages, mut looked, mut mirrored, mut tabled, mut later) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut views, mut bytes) = (0u64, 0u64);
    let mut spent = [0u64; 3];
    let since = |at: std::time::Instant| at.elapsed().as_nanos() as u64;
    let mut kinds = [0u64; 5];
    let mut short = 0u64;
    let mut wait: Vec<u32> = Vec::new();
    let frame = crate::frame::current();
    let (pages_a_job, records_a_job) = sync_jobs();
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for &(start, end, at) in heaps.iter() {
        // SAFETY: registered heaps are live (removed when dropped).
        let heap = unsafe { &*(at as *const Heap) };
        let (Some(Some(host)), Some(written), Some(step)) =
            (heap.host.get(), &heap.written, increment(heap.desc.kind))
        else {
            continue;
        };
        let step = u64::from(step);
        // Capped host heaps have no counterparts for the title slots reserved
        // for per-draw tables; raw writes there must not be mirrored.
        let mirrored_count = heap.desc.count.min(host.count());
        // The records of some frames ago that no draw read through a table
        // since: a shader may pick them by index.
        let before = host.copied_before(frame);
        let of_tables = std::sync::atomic::AtomicU64::new(0);
        crate::land::each_view(true, before.len().div_ceil(records_a_job), &|n| {
            for &index in before.chunks(records_a_job).nth(n).unwrap_or_default() {
                if host.copied_tabled(index, frame) {
                    of_tables.fetch_add(1, Relaxed);
                } else {
                    host.mirror(index, start + u64::from(index) * step, false);
                }
            }
        });
        let of_tables = of_tables.into_inner();
        tabled += of_tables;
        mirrored += before.len() as u64 - of_tables;
        kinds[4] += before.len() as u64 - of_tables;
        // Those of the changed pages, made together at the end.
        let mut make: Vec<u32> = Vec::new();
        // Only the slots that have a host slot (`mirrored_count`): past the
        // cap (500,000 of the title's 1,245,184 on NVIDIA) lies the title's
        // ring of per-draw tables, which draws read where it is. It was
        // asked about and read every round all the same, and the reads
        // thrown away: about 32 MB of the 47 MB read a frame. Asked up to the
        // page that holds the last mirrored slot (a part of a page asked
        // stays written for the next asking, `watch::Tracked::take`).
        let mirrored_end = (start + u64::from(mirrored_count) * step).min(end);
        let asked_end = if mirrored_only() {
            (mirrored_end as usize).next_multiple_of(crate::watch::PAGE).min(end as usize)
        } else {
            end as usize
        };
        let began = std::time::Instant::now();
        let taken = written.take(start as usize, asked_end);
        spent[0] += since(began);
        let mut parts: Vec<(usize, usize)> = Vec::new();
        for (range_from, range_end) in taken {
            let range_end = if mirrored_only() { range_end.min(mirrored_end as usize) } else { range_end };
            let mut page = range_from & !(crate::watch::PAGE - 1);
            while page < range_end {
                parts.push((page.max(range_from), (page + crate::watch::PAGE).min(range_end)));
                page += crate::watch::PAGE;
            }
        }
        // A few pages a thread at a time: read, compared with what was last
        // seen there and sorted out, beside one another (14 ms a frame of one
        // thread at 160 pages, run faults-6).
        let began = std::time::Instant::now();
        let copied = host.copied_begin(step as usize);
        let samplers = heap.samplers();
        let in_place = sync_in_place() && step == 32 && crate::safecopy::on();
        let found: Vec<std::sync::Mutex<SyncPart>> = parts.chunks(pages_a_job).map(|_| Default::default()).collect();
        crate::land::each_view(true, found.len(), &|n| {
            let mut out = SyncPart::default();
            let mut page_bytes: Vec<u8> = Vec::new();
            let mut changed: Vec<u32> = Vec::new();
            let mut bits: Vec<u64> = Vec::new();
            for &(from, to) in parts.chunks(pages_a_job).nth(n).unwrap_or_default() {
                let slots = changed_slots(from, to, start as usize, step, mirrored_count);
                // A record that straddles the range's ends is left
                // to the range that holds its first byte.
                let first = ((from - start as usize) as u64).div_ceil(step).max(slots.start);
                let lead = (start + first * step) as usize;
                let records: &[u8] = if in_place {
                    // Read where they are, each record once, and compared
                    // as it is read (`host::Copied::changes_in_place`).
                    let count = (to.saturating_sub(lead) as u64 / step).min(slots.end.saturating_sub(first));
                    changed.clear();
                    // SAFETY: as below; title memory is read by a copy that
                    // fails where a page is not there.
                    let whole =
                        unsafe { copied.changes_in_place(first as u32, lead as *const u8, count as usize, &mut bits, &mut changed) };
                    out.pages += 1;
                    out.views += u64::from(crate::watch::guarded(from, to));
                    out.bytes += (to - from) as u64;
                    out.looked += count;
                    out.short += u64::from(!whole);
                    // What was read of the changed records is in the records
                    // last seen now.
                    // SAFETY: this part's records alone, which nothing else
                    // writes meanwhile.
                    unsafe { copied.seen(first as u32, count as usize) }
                } else {
                    // The page's records are read through the kernel, into a
                    // copy: a page the title unmaps meanwhile fails the read
                    // where 2,048 reads in place would fault. Only the
                    // records that have host slots are read.
                    let count = if mirrored_only() {
                        (to.saturating_sub(lead) as u64 / step).min(slots.end.saturating_sub(first))
                    } else {
                        u64::MAX
                    };
                    if count == 0 {
                        continue;
                    }
                    let (read_from, read_len) =
                        if count == u64::MAX { (from, to - from) } else { (lead, (count * step) as usize) };
                    page_bytes.resize(read_len, 0);
                    if !crate::host::read_into(read_from as *const u8, &mut page_bytes) {
                        continue;
                    }
                    out.pages += 1;
                    out.views += u64::from(crate::watch::guarded(from, to));
                    out.bytes += read_len as u64;
                    let Some(records) = page_bytes.get(lead.wrapping_sub(read_from)..) else {
                        continue;
                    };
                    let count = (records.len() as u64 / step).min(slots.end.saturating_sub(first));
                    out.looked += count;
                    // Only the records that are not the ones last seen
                    // there (`host::Copied::changes`).
                    changed.clear();
                    // SAFETY: the parts are ranges of the heap apart from one
                    // another, and only records that lie whole in one are its.
                    unsafe { copied.changes(first as u32, &records[..(count * step) as usize], &mut changed) };
                    records
                };
                for &index in &changed {
                    let at = (u64::from(index) - first) as usize * step as usize;
                    let word = |n: usize| {
                        records
                            .get(at + 4 * n..at + 4 * n + 4)
                            .and_then(|b| b.try_into().ok())
                            .map_or(0, u32::from_le_bytes)
                    };
                    if !samplers && word(0) == VIEW_TAG {
                        // A draw's own table: the draw makes what it
                        // reads of it (`draw.rs` `tables`).
                        if host.copied_tabled(index, frame) {
                            out.tabled += 1;
                            continue;
                        }
                        // Buffer views and placed textures get no host
                        // slot from this anyway, they wait for a draw
                        // or a pass: noted some frames on, unless a
                        // draw's table turns out to hold them.
                        if matches!(word(2) >> KIND_SHIFT, CONSTANT | PLACED) && host.copied_waits() {
                            out.wait.push(index);
                            continue;
                        }
                    }
                    // No view, in a slot that shows none: nothing to make or
                    // unmake (32,000 of 41,000 a frame on the water, run
                    // b2-water).
                    if word(0) != VIEW_TAG && host.shows_none(index) {
                        out.nothing += 1;
                        continue;
                    }
                    out.make.push(index);
                    out.kinds[if samplers {
                        3
                    } else if word(0) != VIEW_TAG {
                        0
                    } else if word(2) >> KIND_SHIFT == 0 {
                        1
                    } else {
                        2
                    }] += 1;
                }
            }
            *found[n].lock().unwrap_or_else(|e| e.into_inner()) = out;
        });
        drop(copied);
        for part in found {
            let mut part = part.into_inner().unwrap_or_else(|e| e.into_inner());
            pages += part.pages;
            views += part.views;
            bytes += part.bytes;
            looked += part.looked;
            short += part.short;
            tabled += part.tabled;
            kinds[0] += part.nothing;
            later += part.wait.len() as u64;
            mirrored += part.make.len() as u64;
            wait.append(&mut part.wait);
            make.append(&mut part.make);
            for (kind, n) in kinds.iter_mut().zip(part.kinds) {
                *kind += n;
            }
        }
        spent[1] += since(began);
        let began = std::time::Instant::now();
        crate::land::each_view(true, make.len().div_ceil(records_a_job), &|n| {
            for &index in make.chunks(records_a_job).nth(n).unwrap_or_default() {
                host.mirror(index, start + u64::from(index) * step, false);
            }
        });
        spent[2] += since(began);
        if !wait.is_empty() {
            host.copied_wait(frame, std::mem::take(&mut wait));
        }
    }
    drop(heaps);
    let micros = started.elapsed().as_micros() as u64;
    for (count, n) in SYNCED.iter().zip([pages, looked, mirrored, micros, tabled, later]) {
        count.fetch_add(n, Relaxed);
    }
    let [taking, reading, making] = spent;
    for (count, n) in SYNC_SPLIT.iter().zip([views, bytes, taking, reading, making]) {
        count.fetch_add(n, Relaxed);
    }
    for (count, n) in SYNCED_KINDS.iter().zip(kinds) {
        count.fetch_add(n, Relaxed);
    }
    SYNC_SHORT.fetch_add(short, Relaxed);
    // The slots written since are due now: the texture pass ahead of the
    // lists runs over them (`VICTORY_HEAP_PASS_AHEAD`; nothing waits here).
    crate::draw::heap_pass_ahead();
}

/// Pages [`sync_heaps`] read in place of which a part could not be read
/// ([`sync_in_place`]), since the last frame line.
#[cfg(windows)]
static SYNC_SHORT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
/// Whether the heap-record sync asks about and reads only the title slots
/// that have host slots (`VICTORY_SYNC_MIRRORED_ONLY=0`: the whole heap, as
/// before). Diagnostics: `VICTORY_AB=<s>,VICTORY_SYNC_MIRRORED_ONLY`.
fn mirrored_only() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SYNC_MIRRORED_ONLY") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SYNC_MIRRORED_ONLY").is_none_or(|v| v != "0"))
}

/// Whether [`sync_heaps`] reads a changed page's records where they are, each
/// once, and compares each with the one last seen as it reads it, 32 bytes at
/// a time (`VICTORY_SYNC_IN_PLACE=1`; off by default: into a copy of the page
/// first, through the kernel, then compared, as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD 15ab94e (measured there: the copy
/// and the compare were each a pass over all of the page, 7.4 and 5.3 ms a
/// frame of the six threads for 35 MB, run heapsync-ab1; on by default there
/// since 8822ed4). Here the round's "reading and comparing" was 2.6-3.1 ms a
/// frame (release run 233354), and the submitting thread waits for the
/// round. A page the title unmaps meanwhile fails where the copy failed; the
/// records before the place are taken as they were read.
#[cfg(windows)]
fn sync_in_place() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SYNC_IN_PLACE") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SYNC_IN_PLACE").is_some_and(|v| v != "0"))
}

/// Of those mirrored, since the last frame line: no view, a view of an object,
/// another, a sampler; waited and no draw came.
#[cfg(windows)]
static SYNCED_KINDS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// What a thread found on its pages of a heap, for [`sync_heaps`].
#[cfg(windows)]
#[derive(Default)]
struct SyncPart {
    pages: u64,
    views: u64,
    bytes: u64,
    looked: u64,
    tabled: u64,
    nothing: u64,
    make: Vec<u32>,
    wait: Vec<u32>,
    kinds: [u64; 5],
    /// Pages read in place not all there ([`SYNC_SHORT`]).
    short: u64,
}

/// Pages [`sync_heaps`] gives a thread at a time.
#[cfg(windows)]
const SYNC_PAGES: usize = 8;

/// Records [`sync_heaps`] gives a thread at a time.
#[cfg(windows)]
const SYNC_AT_A_TIME: usize = 256;

/// With `VICTORY_SYNC_FINE=1`: pages and records [`sync_heaps`] gives a thread
/// at a time.
#[cfg(windows)]
const SYNC_PAGES_FINE: usize = 2;
#[cfg(windows)]
const SYNC_AT_A_TIME_FINE: usize = 64;

/// Pages and records [`sync_heaps`] gives a thread at a time
/// (`VICTORY_SYNC_FINE=1`: [`SYNC_PAGES_FINE`] and [`SYNC_AT_A_TIME_FINE`];
/// off by default: [`SYNC_PAGES`] and [`SYNC_AT_A_TIME`], as before).
///
/// Ported from Belobug/VIctory-Belobug-AMD a284ca7: a round for a submission
/// finds a dozen pages or so; by eight a job that was two jobs, on two of the
/// six threads, while the submission waited for the round (2 to 3.4 ms at a
/// time, their run city4).
#[cfg(windows)]
fn sync_jobs() -> (usize, usize) {
    #[cfg(feature = "diagnostics")]
    if let Some(fine) = crate::ab::pick("VICTORY_SYNC_FINE") {
        return if fine { (SYNC_PAGES_FINE, SYNC_AT_A_TIME_FINE) } else { (SYNC_PAGES, SYNC_AT_A_TIME) };
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("VICTORY_SYNC_FINE").is_some_and(|v| v != "0")) {
        (SYNC_PAGES_FINE, SYNC_AT_A_TIME_FINE)
    } else {
        (SYNC_PAGES, SYNC_AT_A_TIME)
    }
}

/// Since the last frame line, of [`sync_heaps`]: changed pages of placed
/// shader-visible heaps looked at, slots on them, slots whose record was
/// not the one last seen and was mirrored, the microseconds it took; then
/// new records left to the draws that read them through a table, and new
/// records that waited for one ([`host::HostHeap::copied_wait`]); and the
/// microseconds submissions waited for it ([`sync_aside`]).
#[cfg(windows)]
pub(crate) static SYNCED: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];

/// The same, of [`SYNCED`]'s pages: those in view memory that was guarded;
/// bytes read; nanoseconds asking what was written, reading it and comparing
/// it with what was last seen, making views.
#[cfg(windows)]
static SYNC_SPLIT: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// With the frame line: what [`sync_heaps`] did per frame over `frames`.
/// Nothing while no heap page changed.
#[cfg(windows)]
pub(crate) fn sync_line(frames: f64) {
    let [twins, moved, lost] = [0, 1, 2].map(|i| host::TWINS[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    if twins > 0 {
        tracing::info!(
            "raw twins of buffer views made per frame (VICTORY_RAW_VIEWS=0: none): {:.0}, of them {:.1} that do not begin on 16 bytes ({:.1} null)",
            twins as f64 / frames,
            moved as f64 / frames,
            lost as f64 / frames
        );
    }
    let [pages, looked, mirrored, micros, tabled, later, waited] = [0, 1, 2, 3, 4, 5, 6].map(|i| SYNCED[i].swap(0, std::sync::atomic::Ordering::Relaxed));
    let split = [0, 1, 2, 3, 4].map(|i| SYNC_SPLIT[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
    let kinds = [0, 1, 2, 3, 4].map(|i| SYNCED_KINDS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    let short = SYNC_SHORT.swap(0, std::sync::atomic::Ordering::Relaxed);
    let quick = [0, 1].map(|i| host::SPANS_QUICK[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    if quick[0] > 0.0 || sync_jobs().0 == SYNC_PAGES_FINE {
        tracing::info!(
            "writes of view slots per frame (VICTORY_SPANS_QUICK=1): {:.0} leaving the placed views' spans alone, {:.0} under \
             their lock; the heaps' records in jobs of {} pages (VICTORY_SYNC_FINE)",
            quick[0],
            quick[1],
            sync_jobs().0
        );
    }
    if pages == 0 {
        return;
    }
    if sync_in_place() {
        tracing::info!(
            "the heaps' records read where they are (VICTORY_SYNC_IN_PLACE=1): {:.1} pages per frame, {short} of them not all \
             there since the last line",
            pages as f64 / frames
        );
    }
    tracing::info!(
        "descriptor records the title copied into its heap as bytes (VICTORY_HEAP_SYNC=0: not looked for): per frame \
         {:.1} changed heap pages, {:.0} slots looked at, {:.1} whose record was new and was mirrored, {:.1} new ones of \
         draws' tables left to the draws, {:.1} that waited for a draw first, {:.2} ms ({:.2} ms waited for); of the mirrored \
         {:.0} no views (with those of slots that show none), {:.0} of objects, {:.0} others, {:.0} samplers, {:.0} that waited and no draw came; \
         {:.1} of the pages guarded views, {:.1} MB read; {:.2} ms asking, {:.2} reading and comparing, {:.2} making",
        pages as f64 / frames,
        looked as f64 / frames,
        mirrored as f64 / frames,
        tabled as f64 / frames,
        later as f64 / frames,
        micros as f64 / 1000.0 / frames,
        waited as f64 / 1000.0 / frames,
        kinds[0],
        kinds[1],
        kinds[2],
        kinds[3],
        kinds[4],
        split[0] / frames,
        split[1] / (1 << 20) as f64 / frames,
        split[2] / 1e6 / frames,
        split[3] / 1e6 / frames,
        split[4] / 1e6 / frames
    );
}

/// Title descriptor slots in a changed byte range that have host counterparts.
/// `range_end` is exclusive.
#[cfg(windows)]
fn changed_slots(
    range_from: usize,
    range_end: usize,
    heap_start: usize,
    step: u64,
    mirrored_count: u32,
) -> std::ops::Range<u64> {
    let from = (range_from - heap_start) as u64;
    let to = (range_end - heap_start) as u64;
    let first = from / step;
    let last = to.div_ceil(step).min(u64::from(mirrored_count));
    first.min(last)..last
}

/// The title's view heap that shaders of a list without one get their views
/// from (`draw.rs`, `bind`): the title's structure builder binds root views
/// only, and the host shows those, and memory by address, through heap slots.
/// The biggest there is. `VICTORY_LENT_HEAP=0`: none, such a dispatch is
/// dropped, as before.
#[cfg(windows)]
pub(crate) fn lent_heap() -> Option<usize> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_LENT_HEAP").is_none_or(|v| v != "0")) {
        return None;
    }
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, h)| (h, unsafe { &*(h as *const Heap) }))
        .filter(|(_, heap)| !heap.samplers() && matches!(heap.host.get(), Some(Some(_))))
        .max_by_key(|(_, heap)| heap.desc.count)
        .map(|(h, _)| h)
}

/// `f` of the title heap at `heap`, if that heap still exists; it stays
/// until `f` is done.
#[cfg(windows)]
pub(crate) fn with_heap<T>(heap: usize, f: impl FnOnce(&Heap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    // SAFETY: registered heaps are live (removed when dropped).
    heaps.iter().any(|&(_, _, h)| h == heap).then(|| f(unsafe { &*(heap as *const Heap) }))
}

/// Gives back dynamic slots of the host heap behind the title heap at
/// `heap`, if that heap still exists.
#[cfg(windows)]
pub(crate) fn release_dynamic(heap: usize, first: u32, n: u32) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.release(first, n);
    }
}

/// [`release_dynamic`] of a list's tables (title heap, first, count), the
/// tables of one heap in a row under one take of its slots' lock
/// (`VICTORY_DYN_BLOCKS`, [`host::dyn_blocks`]).
#[cfg(windows)]
pub(crate) fn release_dynamic_all(tables: &[(usize, u32, u32)]) {
    if tables.is_empty() {
        return;
    }
    host::BLOCKS[5].add(1);
    host::BLOCKS[6].add(tables.len() as u64);
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for run in tables.chunk_by(|a, b| a.0 == b.0) {
        let heap = run[0].0;
        if heaps.iter().any(|&(_, _, h)| h == heap)
            // SAFETY: registered heaps are live (removed when dropped).
            && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
        {
            host.release_all(run.iter().map(|&(_, first, n)| (first, n)));
        }
    }
}

/// The lists' binds of far tables kept (title heap, copy; `host::far::bind`)
/// end: their lists have run, are reset or released, as for their dynamic
/// slots ([`release_dynamic`]); the copies' slots may be made again.
#[cfg(windows)]
pub(crate) fn release_far(binds: &[(usize, u32)]) {
    if binds.is_empty() {
        return;
    }
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for run in binds.chunk_by(|a, b| a.0 == b.0) {
        let heap = run[0].0;
        if heaps.iter().any(|&(_, _, h)| h == heap)
            // SAFETY: registered heaps are live (removed when dropped).
            && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
        {
            host::far::release(host, run.iter().map(|&(_, id)| id));
        }
    }
}

/// Whether a list's dynamic slots, once its submission has run
/// ([`crate::draw::State::tables_done`]), are given back on a thread of their
/// own, `victory-slots`, not on the thread that finished the submission
/// (`VICTORY_SLOTS_BESIDE=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs).
///
/// Giving them back takes each host heap's lock of its dynamic slots, which
/// the recording threads take for every fresh table: a range at a time the
/// submitting thread waited for them on every range. One pass over a list's
/// ranges under one take of the lock does not shorten the wait (this tree's
/// `VICTORY_DYN_BLOCKS` measured +1.06 ms a frame; the source measured its
/// one pass at 3.77 ms a frame against 2.89 a range at a time), because the
/// lock is held by the threads making the next tables. A thread of its own
/// does not shorten the wait either: it takes it off the submitting thread.
/// The source measured giving the slots back at 3.77 -> 2.12 ms a frame of
/// its landing (RTX 3080).
///
/// Slots are only given back later, never reused sooner: a table's slots go
/// back to its heap's free set by the same call as before
/// ([`release_dynamic`], or [`release_dynamic_all`] with `VICTORY_DYN_BLOCKS`),
/// only on another thread. Where the thread cannot take them (none made, or
/// its queue of 8 lists' ranges full) they go back where they did. A list
/// dropped or reset gives its slots back on its own thread, as before
/// (`impl Drop for crate::draw::State`). A title heap that goes away first
/// waits until the thread has given back all it was handed ([`slots_settled`]),
/// so no range is given to another heap made at the same address.
///
/// From naixue2233 (xue; `VICTORY_TABLES_ASYNC`, on
/// there), its `release_dynamic_soon`.
#[cfg(windows)]
pub(crate) fn slots_beside() -> bool {
    crate::asked!("VICTORY_SLOTS_BESIDE")
}

/// Lists' ranges handed to `victory-slots` ([`release_dynamic_soon`]) and not
/// given back yet.
#[cfg(windows)]
static SLOTS_HANDED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Hands a list's dynamic slots `ranges` (title heap, first, count) to
/// `victory-slots` ([`slots_beside`]), made at the first call. `Err` with the
/// ranges where it cannot take them (no thread, or its queue full): the
/// caller gives them back itself, as before. Does not wait.
#[cfg(windows)]
pub(crate) fn release_dynamic_soon(ranges: Vec<(usize, u32, u32)>) -> Result<(), Vec<(usize, u32, u32)>> {
    use std::sync::atomic::Ordering::SeqCst;
    use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
    type Ranges = Vec<(usize, u32, u32)>;
    static QUEUE: std::sync::OnceLock<Option<SyncSender<Ranges>>> = std::sync::OnceLock::new();
    if ranges.is_empty() {
        return Ok(());
    }
    let queue = QUEUE.get_or_init(|| {
        let (send, get) = sync_channel::<Ranges>(8);
        let made = std::thread::Builder::new().name("victory-slots".into()).spawn(move || {
            while let Ok(ranges) = get.recv() {
                if host::dyn_blocks() {
                    release_dynamic_all(&ranges);
                } else {
                    for &(heap, first, n) in &ranges {
                        release_dynamic(heap, first, n);
                    }
                }
                SLOTS_HANDED.fetch_sub(1, SeqCst);
            }
        });
        match made {
            Ok(_) => Some(send),
            Err(e) => {
                tracing::warn!(error = %e, "no thread for lists' dynamic slots: they go back on the submitting thread (VICTORY_SLOTS_BESIDE)");
                None
            }
        }
    });
    let Some(queue) = queue.as_ref() else {
        return Err(ranges);
    };
    // (Counted before it is handed: the thread counts it off after.)
    SLOTS_HANDED.fetch_add(1, SeqCst);
    match queue.try_send(ranges) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(back) | TrySendError::Disconnected(back)) => {
            SLOTS_HANDED.fetch_sub(1, SeqCst);
            Err(back)
        }
    }
}

/// Waits until `victory-slots` has given back every range handed to it
/// ([`release_dynamic_soon`]); at once where none is (always so with
/// [`slots_beside`] off). The caller holds no lock of the heaps'.
#[cfg(windows)]
fn slots_settled() {
    while SLOTS_HANDED.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        std::thread::yield_now();
    }
}

/// Runs `f` with the host heap of the title's largest view heap, if there is
/// one (nothing is waited for).
#[cfg(windows)]
pub(crate) fn with_view_heap<T>(f: impl FnOnce(&host::HostHeap) -> T) -> Option<T> {
    let heaps = SHADER_HEAPS.try_read().ok()?;
    let host = heaps
        .iter()
        // SAFETY: registered heaps are live (removed when dropped).
        .map(|&(_, _, at)| unsafe { &*(at as *const Heap) })
        .filter(|heap| !heap.samplers())
        .filter_map(|heap| heap.host.get()?.as_ref())
        .max_by_key(|host| host.count())?;
    Some(f(host))
}

/// Makes dynamic slot `index` of the host heap behind the title heap at
/// `heap`, if that heap still exists, the constant buffer view of `size`
/// bytes of `buffer` at `gpu`.
#[cfg(windows)]
pub(crate) fn constant_slot(
    heap: usize,
    index: u32,
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    gpu: u64,
    size: u32,
) {
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    if heaps.iter().any(|&(_, _, h)| h == heap)
        // SAFETY: registered heaps are live (removed when dropped).
        && let Some(Some(host)) = unsafe { &*(heap as *const Heap) }.host.get()
    {
        host.constant_at(index, buffer, gpu, size);
    }
}

#[cfg(windows)]
impl Drop for Heap {
    fn drop(&mut self) {
        // (`VICTORY_SLOTS_BESIDE`: what lists handed to `victory-slots` goes
        // back first, while this heap is still found by its address.)
        slots_settled();
        let at = std::ptr::from_ref::<Heap>(self) as usize;
        let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
        heaps.retain(|&(_, _, h)| h != at);
    }
}

/// Bytes per descriptor, by heap type (views, samplers, render targets,
/// depth).
fn increment(kind: u32) -> Option<u32> {
    [32, 16, 128, 128].get(kind as usize).copied()
}

/// Device method.
pub(crate) extern "system" fn increment_size(_: This, kind: u32) -> u32 {
    increment(kind).unwrap_or(0)
}

/// What our render target views hold: the resource and the view
/// description, turned into a host view when a command uses them.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RtvRecord {
    tag: u32,
    described: u32,
    pub(crate) resource: This,
    desc: [u32; 6],
}
const RTV_TAG: u32 = u32::from_le_bytes(*b"vRTV");
const _: () = assert!(size_of::<RtvRecord>() <= 112);

impl RtvRecord {
    /// All the view it records is made from: records with equal keys have
    /// equal views (of the same host texture).
    #[cfg(windows)]
    pub(crate) fn key(&self) -> (usize, [u32; 7]) {
        let mut words = [self.described; 7];
        words[1..].copy_from_slice(&self.desc);
        (self.resource as usize, words)
    }

    /// The view description in the host's type (the same layout).
    #[cfg(windows)]
    pub(crate) fn desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RENDER_TARGET_VIEW_DESC> {
        const TEXTURE_2D: u32 = 4;
        self.host_desc(TEXTURE_2D)
    }

    /// The depth view description in the host's type (the same layout).
    #[cfg(windows)]
    pub(crate) fn depth_desc(
        &self,
    ) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_STENCIL_VIEW_DESC> {
        const TEXTURE_2D: u32 = 3;
        self.host_desc(TEXTURE_2D)
    }

    /// The description words as a host type, the format as the host has it.
    /// Without one, a typeless host copy gets a 2D view (`dimension`) in
    /// the title's format, which the host needs spelled out.
    #[cfg(windows)]
    fn host_desc<T>(&self, dimension: u32) -> Option<T> {
        assert!(size_of::<T>() <= size_of::<[u32; 6]>());
        let mut words = if self.described != 0 {
            self.desc
        } else {
            [
                crate::resource::view_format(self.resource)?,
                dimension,
                0,
                0,
                0,
                0,
            ]
        };
        // A target or depth view: of a target, in its stand-in format.
        words[0] = crate::resource::target_format(crate::resource::pc_format(words[0]));
        // SAFETY: both host view descriptions are 24 bytes in this layout.
        Some(unsafe { (&raw const words).cast::<T>().read_unaligned() })
    }
}

/// Device method: records the view at `handle` (descriptor memory).
pub(crate) extern "system" fn create_rtv(
    _: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    if handle == 0 {
        return;
    }
    // SAFETY: the title passes a description or null.
    let described = unsafe { desc.as_ref() };
    let record = RtvRecord {
        tag: RTV_TAG,
        described: u32::from(described.is_some()),
        resource,
        desc: described.copied().unwrap_or_default(),
    };
    // SAFETY: the handle is a descriptor slot, at least 112 bytes.
    unsafe { (handle as *mut RtvRecord).write_unaligned(record) };
}

/// Device method: a depth view, recorded as render target views are.
pub(crate) extern "system" fn create_dsv(
    this: This,
    resource: This,
    desc: *const [u32; 6],
    handle: u64,
) {
    create_rtv(this, resource, desc, handle);
    if handle != 0 {
        // SAFETY: just written by `create_rtv`.
        unsafe { (handle as *mut u32).write_unaligned(DSV_TAG) };
    }
}
const DSV_TAG: u32 = u32::from_le_bytes(*b"vDSV");

/// A shader view or sampler as the title described it (descriptions in the
/// host's layout, kept as words), for the host to build its own from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum View {
    /// Constant buffer: GPU address and size.
    Constant(u64, u32),
    /// Shader resource: resource, description (none: the resource's own).
    Shader(usize, Option<[u32; 10]>),
    /// Unordered access: resource, counter resource, description.
    Unordered(usize, usize, Option<[u32; 10]>),
    Sampler([u32; 13]),
    /// The console's own sampler description: flags, filters per axis,
    /// addressing, LOD and anisotropy settings, border color, then
    /// console-only tuning words.
    ConsoleSampler([u32; 27]),
    /// A view of memory without a resource object: whether it is unordered
    /// access, the resource description, then the view's (the plain one
    /// followed by the memory address and console fields).
    Placed(bool, [u32; 14], [u32; 16]),
}

impl View {
    /// Whether the view reads buffer memory (constant buffers, buffer views
    /// of resources or of memory) or memory the title placed a texture in:
    /// such views get host slots only for draws.
    #[cfg(windows)]
    fn is_buffer(&self) -> bool {
        match self {
            View::Constant(..) | View::Placed(..) => true,
            View::Shader(r, _) | View::Unordered(r, _, _) => {
                crate::resource::buffer_bytes(*r as This).is_some()
            }
            View::Sampler(_) | View::ConsoleSampler(_) => false,
        }
    }
}

/// Every distinct view in use; a descriptor holds a tag, an index into it
/// and the entry's generation, which survive titles copying descriptors as
/// bytes. A view of a resource lives as long as the resource: when the
/// title releases it, its entries are freed for reuse under a new
/// generation, so descriptors (and host slots made from them) naming the
/// old one go stale instead of naming whatever is made at the same address
/// next.
///
/// Views without a resource object have nothing that releases them, and a
/// title copies descriptors as bytes, so nothing says when the last
/// descriptor naming an entry is gone: such entries were kept for the run.
/// The title writes some 14,000 constant buffer views a frame,
/// each at the address its constants have that frame: 2,450,139 entries
/// after four minutes of play, 1,047 MB with the index, and 11,000 more
/// every second (run 65). So the two kinds that carry an address are not
/// entries any more: their records name them whole ([`constant_words`],
/// [`placed_words`]), and the table holds only what is bounded: views of
/// resource objects (freed with the resource), samplers (as many as there
/// are sampler states), and the shapes of placed views (their descriptions
/// without the address: as many as the title has kinds of textures and
/// buffers, however often it moves them).
/// `VICTORY_VIEW_INLINE=0`: every view is an entry, as before.
struct Views {
    /// Each entry's view and generation.
    list: Vec<(View, u32)>,
    index: std::collections::BTreeMap<View, u32>,
    /// Entries naming each resource.
    by_resource: std::collections::BTreeMap<usize, Vec<u32>>,
    free: Vec<u32>,
    /// The shapes of views of placed memory, and where each is.
    shapes: Vec<Shape>,
    shape_index: std::collections::BTreeMap<Shape, u32>,
}

/// Read far more often than written: every slot a draw reads through a
/// table is looked up here, on several recording threads at once in the
/// world. Readers share it; only a view not seen before (a new table entry
/// or shape) and a released resource take it alone.
static VIEWS: std::sync::RwLock<Views> = std::sync::RwLock::new(Views {
    list: Vec::new(),
    index: std::collections::BTreeMap::new(),
    by_resource: std::collections::BTreeMap::new(),
    free: Vec::new(),
    shapes: Vec::new(),
    shape_index: std::collections::BTreeMap::new(),
});
const VIEW_TAG: u32 = u32::from_le_bytes(*b"vVIE");

/// A record is the tag and two words, `i` and `generation` (the host keeps
/// them as one 64-bit key per slot). The top two bits of `generation` say
/// what the other 62 bits are: 0, entry `i` of the table at that
/// generation; [`CONSTANT`], a constant buffer view, whole; [`PLACED`], a
/// view of placed memory: its address and the number of its shape.
const KIND_SHIFT: u32 = 30;
/// Table generations stay below the kind bits (and above 0).
const GENERATIONS: u32 = (1 << KIND_SHIFT) - 1;
const CONSTANT: u32 = 1;
const PLACED: u32 = 2;
/// Bits of a constant buffer view's address in its record: any address a
/// program can have. The 15 bits above them are its size.
const CONSTANT_ADDRESS_BITS: u32 = 47;
/// Bits of a placed view's address in its record: placed memory is title
/// memory, which lies below 1 TiB. The 22 bits above them number its shape.
const PLACED_ADDRESS_BITS: u32 = 40;
const SHAPES: usize = 1 << (62 - PLACED_ADDRESS_BITS);

/// A view of placed memory without its address: whether it is unordered
/// access, the resource description, and the view's words but the two that
/// hold the address (10 and 11).
type Shape = (bool, [u32; 14], [u32; 14]);

/// A hasher for [`Shape`]s ([`SHAPE_NUMBERS`]): eight bytes at a time
/// (Leslie-d-a/VIctory-NVIDIA-HWRT 05054212).
#[derive(Default)]
struct ShapeHasher(u64);

impl std::hash::Hasher for ShapeHasher {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 29)
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(word)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }
}

thread_local! {
    /// This thread's numbers of the placed views' shapes it has met
    /// ([`shape_number`]). Shapes are only ever added to the shared table and
    /// keep their number for the run, so a number once known stays right.
    static SHAPE_NUMBERS: std::cell::RefCell<std::collections::HashMap<Shape, u32, std::hash::BuildHasherDefault<ShapeHasher>>> =
        std::cell::RefCell::new(std::collections::HashMap::default());
}

/// Shapes a thread keeps the numbers of ([`SHAPE_NUMBERS`]), at most: a
/// shape is 113 bytes, so some 2 to 3 MB a thread. A shape past them is asked
/// of the shared table each time, as without the switch.
const SHAPE_NUMBERS_MOST: usize = 1 << 14;

/// Whether a view of placed memory finds its shape's number in this thread's
/// own map first ([`SHAPE_NUMBERS`]), and asks the shared table (its read
/// lock and its ordered map of 29-word keys) only for a shape this thread has
/// not met (`VICTORY_SHAPE_NUMBERS=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs: the map only holds numbers the
/// table gave, so it may be used or not at any moment).
///
/// The record side of `VICTORY_SHAPES_LOCAL` (which makes views from a
/// thread's copy of the shapes, list review RC-3). In a WPR trace of
/// Leslie-d-a/VIctory-NVIDIA-HWRT 05054212 (prof-own6) the title's job
/// threads spent 156 ms a second in `descriptor::record`: 41 in the table's
/// read lock, 36 in the map's search, while the title's main thread waited
/// for those jobs; frame time neutral there, with thin lists on.
#[cfg(windows)]
fn shape_numbers() -> bool {
    crate::asked!("VICTORY_SHAPE_NUMBERS")
}

#[cfg(not(windows))]
fn shape_numbers() -> bool {
    false
}

/// The number of a placed view's `shape`: this thread's ([`SHAPE_NUMBERS`]),
/// or the shared table's (a new one if it is not there yet; `None` when the
/// table is full), kept for the next time.
fn shape_number(shape: Shape) -> Option<u32> {
    if let Some(number) = SHAPE_NUMBERS.with_borrow(|numbers| numbers.get(&shape).copied()) {
        return Some(number);
    }
    let known = views_read().shape_index.get(&shape).copied();
    let number = known.or_else(|| views_write().shape(shape))?;
    SHAPE_NUMBERS.with_borrow_mut(|numbers| {
        if numbers.len() < SHAPE_NUMBERS_MOST {
            numbers.insert(shape, number);
        }
    });
    Some(number)
}

/// Whether constant buffer views and views of placed memory are named whole
/// in their records ([`Views`]). On by default; `VICTORY_VIEW_INLINE=0`
/// makes every view a table entry, as before.
fn inline() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_INLINE").is_none_or(|v| v != "0"))
}

/// Views named whole in their records since the start: constant buffer
/// views, views of placed memory (for the memory line).
static NAMED_WHOLE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The two record words of the 62 bits `payload` of kind `kind`.
fn kind_words(kind: u32, payload: u64) -> [u32; 2] {
    [payload as u32, kind << KIND_SHIFT | (payload >> 32) as u32]
}

/// The 62 bits two record words carry beside their kind.
fn payload(i: u32, generation: u32) -> u64 {
    u64::from(generation & GENERATIONS) << 32 | u64::from(i)
}

/// The record words that name the constant buffer view of `size` bytes at
/// `address` whole; `None` if they cannot: an address past 47 bits, or a
/// size of 16 KiB or more that is no multiple of 256 or reaches 4 MiB (the
/// size has 15 bits: bytes below 16 KiB, else units of 256 bytes). Such a
/// view is a table entry.
fn constant_words(address: u64, size: u32) -> Option<[u32; 2]> {
    if address >> CONSTANT_ADDRESS_BITS != 0 {
        return None;
    }
    let code = if size < 1 << 14 {
        u64::from(size)
    } else if size.is_multiple_of(256) && size >> 8 < 1 << 14 {
        1 << 14 | u64::from(size >> 8)
    } else {
        return None;
    };
    Some(kind_words(CONSTANT, code << CONSTANT_ADDRESS_BITS | address))
}

/// Whether the record `words` (tag, `i`, generation) names a constant buffer
/// view whole ([`constant_words`]): [`view_at`] reads it from the words
/// alone, and it is always a [`View::Constant`].
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn names_constant(words: [u32; 3]) -> bool {
    words[2] >> KIND_SHIFT == CONSTANT
}

/// The constant buffer view [`constant_words`] named.
fn constant_of(i: u32, generation: u32) -> View {
    let payload = payload(i, generation);
    let code = (payload >> CONSTANT_ADDRESS_BITS) as u32;
    let size = if code >> 14 == 0 { code } else { (code & 0x3fff) << 8 };
    View::Constant(payload & ((1 << CONSTANT_ADDRESS_BITS) - 1), size)
}

/// A placed view's shape and its address.
///
/// Words 1 and 13 of the resource description are the filler of its
/// layout, whatever the title's stack held there (as `resource::texture_at`
/// found for its key): kept in the shape, nearly every view the title wrote
/// was a shape not seen before, and the shapes kept for the run grew by
/// 3,000 a second, 3.1 million after 15 minutes of play and about 1 GB of
/// our heap (run play of 2026-11-27). Nothing reads those two words.
/// `VICTORY_PLACED_FILLER=1`: kept, as before.
///
/// The view's words likewise: they are the host's 40-byte view description
/// (`descriptor::host::srv_desc`, `uav_desc`), whose padding and whatever
/// of the union its dimension does not use the title leaves as its stack
/// held them. With the resource's filler alone left out the shapes still
/// grew by some 1,900 a second (run heap2: shader views' word 3, the
/// padding before the union, took 70,000 values in 500,000 shapes, word 9
/// 23,000).
///
/// The view's words 12 to 15, past its address, are the console's own
/// (its view's image format and memory type words and its level-of-detail
/// hints, as crossducking/RAZDA4A-XEN 5e19c4a3 reads the console's
/// `d3d12_xs.h`): no host view reads them (`descriptor::host` makes views
/// from words 0-9 and the address, `crate::resource::first_mip` from word
/// 4), so they are zeroed too, and views that differ only there share a
/// shape (`VICTORY_PLACED_CANONICAL`, on unless `0`, read once;
/// RAZDA4A's `canonical_placed`, by crossducking). The diagnostics line
/// "placed view shapes" counts what each word takes.
fn shape_of(unordered: bool, resource: &[u32; 14], desc: &[u32; 16]) -> (Shape, u64) {
    let mut rest = [0u32; 14];
    rest[..10].copy_from_slice(&desc[..10]);
    rest[10..].copy_from_slice(&desc[12..]);
    let mut resource = *resource;
    if !crate::resource::placed_filler_kept() {
        resource[1] = 0;
        resource[13] = 0;
        let used = view_words_used(unordered, desc[1]);
        rest[used..10].fill(0);
        if !unordered {
            rest[3] = 0;
        }
        if placed_canonical() {
            rest[10..].fill(0);
        }
    }
    (
        (unordered, resource, rest),
        u64::from(desc[10]) | u64::from(desc[11]) << 32,
    )
}

/// Whether placed views' words 12 to 15 are left out of their shape
/// ([`shape_of`]; `VICTORY_PLACED_CANONICAL`, on unless `0`, read once:
/// the shapes are keys, so it is not switched while the title runs).
fn placed_canonical() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PLACED_CANONICAL").is_none_or(|v| v != "0"))
}

/// How many of a view description's first ten words mean anything for a
/// view of `dimension`: the words before the union and the union's members
/// for that dimension (D3D12's layout: a shader view's union begins at word
/// 4, after the component mapping and a word of padding; an unordered
/// view's at word 2). All ten for a dimension not known here.
fn view_words_used(unordered: bool, dimension: u32) -> usize {
    let union = if unordered {
        match dimension {
            1 => 7, // buffer: first element (2), elements, stride, counter offset (2), flags
            2 | 6 => 1,
            4 | 7 => 2,
            3 | 8 => 3,
            5 => 4,
            _ => return 10,
        }
    } else {
        match dimension {
            1 => 5, // buffer: first element (2), elements, stride, flags
            2 | 8 | 9 => 3,
            3 | 10 => 5,
            4 => 4,
            5 => 6,
            6 => 1,
            7 | 11 => 2,
            _ => return 10,
        }
    };
    (if unordered { 2 } else { 4 }) + union
}

/// The record words that name the view of placed memory at `address` with
/// shape number `shape`.
fn placed_words(shape: u32, address: u64) -> [u32; 2] {
    kind_words(PLACED, u64::from(shape) << PLACED_ADDRESS_BITS | address)
}

impl Views {
    /// The number of `shape`, a new one if it is not there yet; `None` when
    /// the shapes are full (the view is then a table entry).
    fn shape(&mut self, shape: Shape) -> Option<u32> {
        if let Some(&at) = self.shape_index.get(&shape) {
            return Some(at);
        }
        if self.shapes.len() >= SHAPES {
            return None;
        }
        let at = self.shapes.len() as u32;
        self.shapes.push(shape);
        self.shape_index.insert(shape, at);
        #[cfg(feature = "diagnostics")]
        if matches!(self.shapes.len(), 50_000 | 500_000 | 2_000_000) {
            self.say_what_varies();
        }
        Some(at)
    }

    /// How many values each word of the shapes kept takes (diagnostics, at
    /// a few sizes of the table): the words that take many are what makes
    /// new shapes.
    #[cfg(feature = "diagnostics")]
    fn say_what_varies(&self) {
        let mut seen: Vec<std::collections::HashSet<u32>> = vec![Default::default(); 29];
        for (unordered, resource, rest) in &self.shapes {
            seen[0].insert(u32::from(*unordered));
            for (i, &w) in resource.iter().chain(rest.iter()).enumerate() {
                seen[1 + i].insert(w);
            }
        }
        let counts: Vec<String> = seen.iter().map(|s| s.len().to_string()).collect();
        tracing::info!(
            shapes = self.shapes.len(),
            "placed view shapes: values each word takes (unordered, resource words 0-13, view words 0-9 and 12-15): {}",
            counts.join(" ")
        );
    }

    /// The view of placed memory [`placed_words`] named.
    fn placed_of(&self, i: u32, generation: u32) -> Option<View> {
        let payload = payload(i, generation);
        let address = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
        let &(unordered, resource, rest) = self.shapes.get((payload >> PLACED_ADDRESS_BITS) as usize)?;
        let mut desc = [0u32; 16];
        desc[..10].copy_from_slice(&rest[..10]);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        desc[12..].copy_from_slice(&rest[10..]);
        Some(View::Placed(unordered, resource, desc))
    }

    /// The record words of `view` as a table entry, if it has one.
    fn entry_of(&self, view: &View) -> Option<[u32; 2]> {
        let &i = self.index.get(view)?;
        Some([i, self.list[i as usize].1])
    }

    /// The record words of `view` as a table entry: its entry (a new or a
    /// freed one if the view is not there yet) and that entry's generation.
    fn entry(&mut self, view: View) -> [u32; 2] {
        let i = match self.index.get(&view) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.list[i as usize].0 = view.clone();
                        i
                    }
                    None => {
                        self.list.push((view.clone(), 1));
                        self.list.len() as u32 - 1
                    }
                };
                for r in view.resources().into_iter().filter(|&r| r != 0) {
                    self.by_resource.entry(r).or_default().push(i);
                }
                self.index.insert(view, i);
                i
            }
        };
        [i, self.list[i as usize].1]
    }
}

/// The two words that name `view` in a record: the view itself where its
/// kind allows ([`Views`]), else its table entry.
fn words_for(view: View) -> [u32; 2] {
    use std::sync::atomic::Ordering::Relaxed;
    if inline() {
        match &view {
            View::Constant(address, size) => {
                if let Some(words) = constant_words(*address, *size) {
                    NAMED_WHOLE[0].fetch_add(1, Relaxed);
                    return words;
                }
            }
            View::Placed(unordered, resource, desc) => {
                let (shape, address) = shape_of(*unordered, resource, desc);
                if address >> PLACED_ADDRESS_BITS == 0 {
                    // Nearly every placed view has a shape seen before
                    // (`VICTORY_SHAPE_NUMBERS`: this thread's numbers first).
                    let shape = if shape_numbers() {
                        shape_number(shape)
                    } else {
                        let known = views_read().shape_index.get(&shape).copied();
                        known.or_else(|| views_write().shape(shape))
                    };
                    if let Some(shape) = shape {
                        NAMED_WHOLE[1].fetch_add(1, Relaxed);
                        return placed_words(shape, address);
                    }
                }
            }
            _ => {}
        }
    }
    // A view written before keeps its entry and generation.
    if let Some(words) = views_read().entry_of(&view) {
        return words;
    }
    let mut views = views_write();
    let words = views.entry(view);
    // (For [`entries_local`]: under the writer's lock, after the table
    // holds the entry's view, and before any record names it.)
    ENTRY_GENERATIONS.set(words[0], words[1]);
    words
}

fn views_read() -> std::sync::RwLockReadGuard<'static, Views> {
    VIEWS.read().unwrap_or_else(|e| e.into_inner())
}

fn views_write() -> std::sync::RwLockWriteGuard<'static, Views> {
    VIEWS.write().unwrap_or_else(|e| e.into_inner())
}

/// Which of six kinds [`kept`] counts a view under: [`KIND_CONSTANT`],
/// [`KIND_SHADER`], [`KIND_UNORDERED`], [`KIND_SAMPLER`],
/// [`KIND_CONSOLE_SAMPLER`], [`KIND_PLACED`]. Plain indices, not an enum, so
/// the breakdown can be a plain array.
///
/// Gated the same as [`kept`]/[`views_kept`], their only callers (besides
/// the tests that check them directly): with `diagnostics` off, nothing
/// else in the file would use these, which `-D warnings` turns into a hard
/// error, not just a warning, in configurations that enable it.
#[cfg(all(windows, feature = "diagnostics"))]
const KIND_CONSTANT: usize = 0;
#[cfg(all(windows, feature = "diagnostics"))]
const KIND_SHADER: usize = 1;
#[cfg(all(windows, feature = "diagnostics"))]
const KIND_UNORDERED: usize = 2;
#[cfg(all(windows, feature = "diagnostics"))]
const KIND_SAMPLER: usize = 3;
#[cfg(all(windows, feature = "diagnostics"))]
const KIND_CONSOLE_SAMPLER: usize = 4;
#[cfg(all(windows, feature = "diagnostics"))]
const KIND_PLACED: usize = 5;

#[cfg(all(windows, feature = "diagnostics"))]
fn kind_index(view: &View) -> usize {
    match view {
        View::Constant(..) => KIND_CONSTANT,
        View::Shader(..) => KIND_SHADER,
        View::Unordered(..) => KIND_UNORDERED,
        View::Sampler(..) => KIND_SAMPLER,
        View::ConsoleSampler(..) => KIND_CONSOLE_SAMPLER,
        View::Placed(..) => KIND_PLACED,
    }
}

/// For the memory line: the distinct views kept ([`Views`]), those of them
/// free for reuse, and the bytes the table and its index hold for them (an
/// estimate: an entry of the table, and one of the index with its share of
/// a tree node; the shapes likewise); then the entries that are constant
/// buffer views and views of placed memory (those that did not fit a
/// record, or all of them with `VICTORY_VIEW_INLINE=0`), the shapes of
/// placed views kept, and the views named whole in their records since the
/// start: constant buffer views, views of placed memory.
///
/// The second element is the same table, by [`kind_index`]: for each of the
/// six `View` kinds, how many of its entries are occupied (named in
/// [`Views::index`] right now) versus sitting on [`Views::free`] (a freed
/// slot keeps its *last* occupant's kind — [`Views::entry`] only overwrites
/// `list[i].0` when the slot is reused — so a freed entry is counted by
/// what it last held, never by a "current" kind it no longer has), and that
/// kind's flat share of bytes: one `list` slot each, nothing more. That
/// share deliberately does **not** include: any spare `Vec` capacity beyond
/// `list.len()`, or `index`/`shapes`/`shape_index`'s own tree overhead —
/// none of those three are attributable to one kind, since the index does
/// not record which kind a key belongs to; **the first element's byte
/// estimate above folds those three in, undivided, on top of the same flat
/// per-entry share this breakdown also counts.** `by_resource`'s own
/// memory is not in either number — the first element's formula never
/// accounted for it either, so this breakdown is not omitting something
/// the original estimate had; neither number has ever included it.
/// Nothing the GPU/driver itself holds is in either number. **The six
/// kinds' third column does not sum to the first element's byte estimate
/// above, and is not meant to** — it answers "how many slots, of which
/// kind, and their flat share," not "where did every byte go." This
/// identifies which kinds hold entries; it says nothing about which
/// specific entries are still meaningful to the title, only how many there
/// are and whether the table itself still considers them occupied.
///
/// One pass over `Views::list`, plus one over the normally much smaller
/// `Views::free` (no separate scan, no temporary allocation sized by
/// `list.len()`, no second lock acquisition) — the same order of work the
/// first element alone already did. [`crate::copystat::log_memory`] calls
/// this once and logs both parts; nothing on the write path
/// ([`Views::entry`], [`forget`], [`words_for`]) is touched. `log_memory`
/// itself runs no more than once every 5 seconds
/// (`Host`'s `self.logged.elapsed() >= Duration::from_secs(5)` gate in
/// `host.rs`) — not "every sixth line," which is a different, unrelated
/// cadence belonging to [`log_memory_map`](crate::copystat) alone.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn views_kept() -> ([u64; 8], [[u64; 3]; 6]) {
    kept(&views_read())
}

/// The counting itself, taking `views` directly rather than through
/// [`views_read`]: a pure function of one snapshot, so a test can check its
/// arithmetic against a `Views` value it builds and owns, with no shared
/// state and nothing to race against (see `kind_breakdown_is_exact_for_a_\
/// known_table` below). [`views_kept`] is the only real caller.
#[cfg(all(windows, feature = "diagnostics"))]
fn kept(views: &Views) -> ([u64; 8], [[u64; 3]; 6]) {
    use std::sync::atomic::Ordering::Relaxed;
    let each = size_of::<(View, u32)>() as u64;
    let shape = size_of::<Shape>() as u64;
    // Pass 1, over `list`: every kind's total (occupied and free alike).
    let mut by_kind = [[0u64; 3]; 6];
    for (view, _) in &views.list {
        let k = kind_index(view);
        by_kind[k][0] += 1;
        by_kind[k][2] += each;
    }
    // Pass 2, over the normally much smaller `free`: move each freed
    // index's count from "occupied" to "free" within its own kind.
    for &i in &views.free {
        let k = kind_index(&views.list[i as usize].0);
        by_kind[k][0] -= 1;
        by_kind[k][1] += 1;
    }
    let constants = by_kind[KIND_CONSTANT][0] + by_kind[KIND_CONSTANT][1];
    let placed = by_kind[KIND_PLACED][0] + by_kind[KIND_PLACED][1];
    let summary = [
        views.list.len() as u64,
        views.free.len() as u64,
        views.list.capacity() as u64 * each
            + views.index.len() as u64 * each * 3 / 2
            + views.shapes.capacity() as u64 * shape
            + views.shape_index.len() as u64 * shape * 3 / 2,
        constants,
        placed,
        views.shapes.len() as u64,
        NAMED_WHOLE[0].load(Relaxed),
        NAMED_WHOLE[1].load(Relaxed),
    ];
    (summary, by_kind)
}

impl View {
    /// The resource objects the view names.
    fn resources(&self) -> [usize; 2] {
        match *self {
            View::Shader(r, _) => [r, 0],
            View::Unordered(r, counter, _) => [r, counter],
            _ => [0, 0],
        }
    }

    /// The texture object the view is of, if that texture has no host copy
    /// yet (`crate::resource::host_waits`): a slot written with such a
    /// view is left null until the texture is first used.
    #[cfg(windows)]
    fn waiting_texture(&self) -> Option<usize> {
        match *self {
            View::Shader(r, _) | View::Unordered(r, _, _)
                if crate::resource::host_waits(r as This) =>
            {
                Some(r)
            }
            _ => None,
        }
    }
}

/// Title slots (their handles) written with a view of a texture object
/// that had no host copy then, by texture. A title texture gets its host
/// copy on first use (`resource.rs` `Hosted`), and the title
/// writes each texture's views into its view heap when it creates the
/// texture: making those host slots would make every host copy at once.
/// They are made when the texture is: translated shaders index the heap
/// directly, so a slot is not always made again by the draw that reads it.
/// (Each slot with the frame it was last written in, for
/// [`waiting_again`].)
#[cfg(windows)]
static WAITING: std::sync::Mutex<std::collections::BTreeMap<usize, Vec<(u64, u64)>>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

// "Written again" (`VICTORY_WAITING_AGAIN`): ported from zeex64's
// ReTerryDavis/ReVIctory e3444a65 (the rule), 86f8a946 and 68f1e639a6 (render
// and unordered-access targets left out), 15c3179f (its default there; off
// here), GPL-3.0. Their 55b6c0df and 26a0ebe2 say what it did not fix there.

/// Whether a texture whose view the title writes into the same slot again,
/// in a later frame, while the texture still has no host copy, is given its
/// host copy then (`VICTORY_WAITING_AGAIN=1`; off by default; with
/// `VICTORY_AB` naming it, on and off while the title runs). Off: only once
/// more than [`wait_for`]'s `MOST` slots wait, or for a small texture written
/// through unordered access alone, as before.
///
/// The title writes its draws' tables into per-frame slots it uses again two
/// frames later, with a null view in between. A texture its shaders pick from
/// the view heap by index (the car lamps' glass, `MSR_VS_TransformSkin` with
/// `PS_Textured_Eight`) is never named by a table a draw reads, so it never
/// gets its host copy on first use, and the pass that would make its slot
/// finds it written with the null view by then: the glass reads zeros, and
/// the blinker lamps stay unlit while their glow is drawn. A view written into
/// the same slot again in a later frame is a texture the title draws with:
/// made then, and its waiting slots before the submission runs
/// ([`make_waiting`]). Views written once when the texture is made, or into
/// another slot, do not count ([`note_waiting`]).
///
/// What it did not fix upstream: there the two lamp slots first watched held
/// buffer views, not textures, and the lens showed smeared texels while it
/// was on (55b6c0df, 26a0ebe2); turned on again (15c3179f) because objects
/// stopped popping in and out with it. Its cost is video memory: each texture
/// so made holds its host copy until the title releases it. Only textures the
/// title fills are made ([`made_again`]): a render, depth or unordered-access
/// target's copy made before a host pass wrote it holds nothing and stays on
/// the card (upstream, 1,170 copies of 4,297 MB against 734 of 2,618 MB
/// without, 86f8a946; 856 unordered-access copies of 2,593 MB, 68f1e639a6).
#[cfg(windows)]
fn waiting_again() -> bool {
    crate::asked!("VICTORY_WAITING_AGAIN")
}

/// Whether [`waiting_again`] also makes a render, depth or unordered-access
/// target a slot only reads (`VICTORY_WAITING_AGAIN_TARGETS=1`; off: it waits
/// for the first recorded command that renders, dispatches, clears or copies
/// into it, as before).
#[cfg(windows)]
fn waiting_again_targets() -> bool {
    crate::asked!("VICTORY_WAITING_AGAIN_TARGETS")
}

/// Whether [`waiting_again`] also makes a target whose unordered access view
/// is the one written again (`VICTORY_WAITING_AGAIN_WRITES=1`; off: a view
/// that could write it is no sign a dispatch does).
#[cfg(windows)]
fn waiting_again_writes() -> bool {
    crate::asked!("VICTORY_WAITING_AGAIN_WRITES")
}

/// Whether a texture whose view was written into a slot again in a later
/// frame is given its host copy now ([`waiting_again`] on): one the title
/// fills (`title_fills`: no target, depth or unordered-access flag); a
/// target the slot writes (`writes`: an unordered access view) with
/// `make_writes` ([`waiting_again_writes`]); any with `targets`
/// ([`waiting_again_targets`]). (ReVIctory 68f1e639a6.)
#[cfg_attr(not(windows), allow(dead_code))]
fn made_again(title_fills: bool, writes: bool, targets: bool, make_writes: bool) -> bool {
    title_fills || (writes && make_writes) || targets
}

/// Slot `handle` was written, in `frame`, with a view of a texture whose
/// waiting slots are `slots` (each with the frame it was last written in):
/// whether that slot was written in an earlier frame already
/// ([`waiting_again`]). Another slot written earlier does not count: a
/// texture's views written once when it is made, and copied into a table of
/// the title's later, are no sign of a draw. (ReVIctory e3444a65.)
#[cfg_attr(not(windows), allow(dead_code))]
fn note_waiting(slots: &mut Vec<(u64, u64)>, handle: u64, frame: u64) -> bool {
    match slots.iter_mut().find(|(h, _)| *h == handle) {
        Some((_, at)) => {
            let again = *at < frame;
            *at = frame;
            again
        }
        None => {
            slots.push((handle, frame));
            false
        }
    }
}

/// Since the start: textures given their host copy as their view was written
/// into a slot again ([`waiting_again`]), the bytes the host gave them, and
/// the microseconds making them took.
#[cfg(windows)]
static MADE_AGAIN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Textures given their host copy since [`make_waiting`] last ran.
#[cfg(windows)]
static MADE_LATE: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

/// Title texture `resource` was given its host copy (called under that
/// texture's own lock: nothing else is locked here).
#[cfg(windows)]
pub(crate) fn texture_made(resource: usize) {
    MADE_LATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(resource);
}

/// The slot at `handle` was written with a view of texture `resource`,
/// which has no host copy: it waits for one. `writes`: the view is an
/// unordered access view.
#[cfg(windows)]
fn wait_for(resource: usize, handle: u64, writes: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    /// A texture with more slots waiting than this is in use for all we
    /// know (its views are being copied about): its host copy is made.
    const MOST: usize = 64;
    let frame = crate::frame::current();
    let (many, again) = {
        let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
        let slots = waiting.entry(resource).or_default();
        let again = note_waiting(slots, handle, frame);
        (slots.len() > MOST, again)
    };
    // A small texture written through unordered access alone may be taken
    // from the heap by index only, by the programs that write it and those
    // that read it: no list would ever name it, and the slot would wait for
    // ever (`crate::resource::made_with_its_view`).
    static UNORDERED_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = !many && crate::resource::made_with_its_view(resource as This);
    if now {
        let n = UNORDERED_NOW.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n.is_power_of_two() {
            tracing::info!(
                n,
                "host copies made for small unordered-access textures when their views were written into the view heap, since the start (VICTORY_UNORDERED_NOW_KB)"
            );
        }
    }
    // Written into the same slot again in a later frame (`waiting_again`;
    // off: never, and nothing below differs from before). The `MOST` rule
    // and the small unordered-access textures keep their own: only what
    // neither makes is looked at, and targets are left out (`made_again`).
    let again = again
        && !many
        && !now
        && waiting_again()
        && made_again(
            crate::resource::title_fills(resource as This),
            writes,
            waiting_again_targets(),
            waiting_again_writes(),
        );
    if again {
        // Makes it, and notes it made (`texture_made`): its waiting slots
        // are made before the submission runs.
        let began = std::time::Instant::now();
        let copy = crate::resource::host_copy(resource as This);
        if let Some(copy) = copy {
            let took = began.elapsed().as_micros() as u64;
            let n = MADE_AGAIN[0].fetch_add(1, Relaxed) + 1;
            let bytes = MADE_AGAIN[1].fetch_add(copy.host_bytes(), Relaxed) + copy.host_bytes();
            let us = MADE_AGAIN[2].fetch_add(took, Relaxed) + took;
            if n.is_power_of_two() {
                tracing::info!(
                    n,
                    mb = bytes >> 20,
                    us,
                    "host copies made for textures whose view was written into the same slot again in a later frame while they had none, since the start: textures, MB the host gave them (tiled ones count 0), microseconds in all (VICTORY_WAITING_AGAIN)"
                );
            }
        }
    } else if many || now {
        // Makes it, and notes it made.
        let _ = crate::resource::host_copy(resource as This);
    } else if !crate::resource::host_waits(resource as This) {
        // Made by another thread since the slot was looked at: that making
        // may have been taken by `make_waiting` before this slot was noted.
        texture_made(resource);
    }
}

/// Makes the host slots that waited for a texture's host copy, for the
/// textures made since the last call. Called before a submission runs, by
/// the thread that submits: a slot is read when a list runs.
#[cfg(windows)]
pub(crate) fn make_waiting() {
    let made = std::mem::take(&mut *MADE_LATE.lock().unwrap_or_else(|e| e.into_inner()));
    for resource in made {
        let handles = WAITING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&resource);
        for (handle, _) in handles.into_iter().flatten() {
            // Only if the slot still holds a view of that texture: the
            // title may have written it since (and a view of another
            // texture without a host copy must go on waiting).
            // (Looked up first: the handle is read only while its heap is
            // there.)
            // (The heap stays while the lock is held: `mirror`.)
            let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
            let Some(&(_, _, at)) = heaps.iter().find(|&&(start, end, _)| (start..end).contains(&handle)) else {
                continue;
            };
            // SAFETY: a registered heap, live while the lock is held.
            let heap = unsafe { &*(at as *const Heap) };
            let Some(index) = heap.index(handle) else {
                continue;
            };
            let same = match view(handle) {
                Some(View::Shader(r, _) | View::Unordered(r, _, _)) => r == resource,
                _ => false,
            };
            if same && let Some(Some(host)) = heap.host.get() {
                host.mirror(index, handle, true);
            }
        }
    }
}

// Slot eviction (`VICTORY_SLOT_EVICT=1`, `crate::resource::slot_evict`): ported from
// trustno1-coder/VIctory-NVIDIA 64d4931b (its memory stack by skornuta,
// skornuta/victory-memory-stack 57fb136, GPL-3.0, patch 06 and its base).

/// For `crate::resource::slot_evict`: of the host textures `raws` (raw
/// pointer to title texture), those shown only by title slots a draw makes
/// again by itself (`HostHeap::slots_showing`), with those slots as (heap,
/// index). A texture any other slot shows is left out (the third result
/// counts them). So is one any of whose slots a draw's table showed after
/// frame `cutoff` (the second result counts them): a texture drawn through
/// a table every frame never asks for its host copy again, so its last use
/// is old although it is on screen.
#[cfg(windows)]
#[allow(clippy::type_complexity)]
pub(crate) fn evictable_slots(
    raws: &std::collections::HashMap<usize, usize>,
    frame: u64,
    cutoff: u64,
) -> (std::collections::HashMap<usize, Vec<(usize, u32)>>, u64, u64) {
    let set: std::collections::HashSet<usize> = raws.keys().copied().collect();
    let mut by_texture: std::collections::HashMap<usize, Vec<(usize, u32)>> = std::collections::HashMap::new();
    let mut blocked = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    {
        // (The heaps stay while the lock is held: `mirror`.)
        let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
        for &(_, _, at) in heaps.iter() {
            // SAFETY: a registered heap, live while the lock is held.
            let Some(Some(host)) = unsafe { &*(at as *const Heap) }.host.get() else {
                continue;
            };
            for (index, raw, ok, lately) in host.slots_showing(&set, frame, cutoff) {
                if lately {
                    seen.insert(raw);
                }
                if ok {
                    by_texture.entry(raw).or_default().push((at, index));
                } else {
                    blocked.insert(raw);
                }
            }
        }
    }
    let kept = seen.iter().filter(|raw| !blocked.contains(raw)).count() as u64;
    by_texture.retain(|raw, _| !blocked.contains(raw) && !seen.contains(raw));
    (
        by_texture.into_iter().filter_map(|(raw, slots)| Some((*raws.get(&raw)?, slots))).collect(),
        kept,
        blocked.len() as u64,
    )
}

/// For `crate::resource::shrink_walk` (`VICTORY_SHRINK_UNREAD`): of the
/// host textures `raws` (keys: raw pointers) that some slot shows, whether
/// one of their slots is one whose reads are not seen (picked by index, a
/// dynamic one, or one no draw's table showed lately: as
/// [`evictable_slots`] blocks), and whether a draw's table showed one of
/// their slots after frame `cutoff`.
#[cfg(windows)]
pub(crate) fn texture_reads(
    raws: &std::collections::HashMap<usize, usize>,
    frame: u64,
    cutoff: u64,
) -> std::collections::HashMap<usize, (bool, bool)> {
    let set: std::collections::HashSet<usize> = raws.keys().copied().collect();
    let mut reads: std::collections::HashMap<usize, (bool, bool)> = std::collections::HashMap::new();
    // (The heaps stay while the lock is held: `mirror`.)
    let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
    for &(_, _, at) in heaps.iter() {
        // SAFETY: a registered heap, live while the lock is held.
        let Some(Some(host)) = unsafe { &*(at as *const Heap) }.host.get() else {
            continue;
        };
        for (_, raw, ok, lately) in host.slots_showing(&set, frame, cutoff) {
            let read = reads.entry(raw).or_default();
            read.0 |= !ok;
            read.1 |= lately;
        }
    }
    reads
}

/// Puts the slots of title texture `resource` back to waiting for its host
/// copy ([`evictable_slots`]): null now, made again when the texture is
/// ([`make_waiting`]) or after the draw that reads them through a table.
/// Returns how many were made. Called before the host copy is let go.
#[cfg(windows)]
pub(crate) fn evict_slots(resource: usize, slots: &[(usize, u32)]) -> u64 {
    let mut n = 0;
    for &(at, index) in slots {
        // (The heap stays while the lock is held: `mirror`.)
        let heaps = SHADER_HEAPS.read().unwrap_or_else(|e| e.into_inner());
        if !heaps.iter().any(|&(_, _, h)| h == at) {
            continue;
        }
        // SAFETY: a registered heap, live while the lock is held.
        let heap = unsafe { &*(at as *const Heap) };
        let (Some(handle), Some(Some(host))) = (heap.handle(index), heap.host.get()) else {
            continue;
        };
        if host.texture_slot_evicted(index) {
            drop(heaps);
            let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
            let handles = waiting.entry(resource).or_default();
            // (Noted as written now: with `VICTORY_WAITING_AGAIN`, the title
            // writing it again in a later frame makes the texture again.)
            if !handles.iter().any(|&(h, _)| h == handle) {
                handles.push((handle, crate::frame::current()));
            }
            n += 1;
        }
    }
    n
}

fn record(handle: u64, view: View) {
    if handle == 0 {
        return;
    }
    let [i, generation] = words_for(view);
    // SAFETY: the handle is a descriptor slot, at least 16 bytes.
    unsafe { (handle as *mut [u32; 3]).write_unaligned([VIEW_TAG, i, generation]) };
    #[cfg(windows)]
    mirror(handle);
}

/// Whether slots wait for the host copy of texture `resource`
/// ([`WAITING`]): `crate::resource::shells` leaves such a texture be.
#[cfg(windows)]
pub(crate) fn waits_for(resource: usize) -> bool {
    WAITING.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&resource)
}

/// The title released `resource`: the views naming it go stale.
pub(crate) fn forget(resource: usize) {
    #[cfg(windows)]
    WAITING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&resource);
    // Most textures have no entry (placed ones never do: their views are
    // named whole): asked under the readers' lock first, as the writer's
    // stops every recording thread that reads the table. (An entry made
    // for a resource while it is being freed was a stale one either way.)
    if !views_read().by_resource.contains_key(&resource) {
        return;
    }
    let mut views = views_write();
    let Some(entries) = views.by_resource.remove(&resource) else {
        return;
    };
    for i in entries {
        let (view, generation) = views.list[i as usize].clone();
        // Entries freed through a view's other resource may hold another
        // view by now.
        if views.index.get(&view) != Some(&i) || !view.resources().contains(&resource) {
            continue;
        }
        views.index.remove(&view);
        // (Below the bits that say a record is no table entry.)
        let now = ((generation + 1) & GENERATIONS).max(1);
        views.list[i as usize].1 = now;
        // Copies of the entry's view read without the lock stop standing
        // ([`entries_local`]): under the writer's lock, after the table.
        ENTRY_GENERATIONS.set(i, now);
        // The view's other resource (a counter) keeps a stale entry, which
        // `forget` of that resource skips.
        views.free.push(i);
    }
}

/// The view the record words `i` and `generation` name: the one they hold
/// whole, or the view of entry `i` if `generation` is still its own.
fn view_at(i: u32, generation: u32) -> Option<View> {
    match generation >> KIND_SHIFT {
        0 if entries_local() => entry_local(i, generation),
        0 => entry_at(i, generation),
        CONSTANT => Some(constant_of(i, generation)),
        PLACED if placed_local() => placed_local_of(i, generation),
        PLACED => views_read().placed_of(i, generation),
        _ => None,
    }
}

/// The view of entry `i` if `generation` is still its own, read under the
/// table's read lock.
fn entry_at(i: u32, generation: u32) -> Option<View> {
    let views = views_read();
    let (view, current) = views.list.get(i as usize)?;
    (*current == generation).then(|| view.clone())
}

/// Whether a thread reads the view of a table entry from its own copy while
/// the entry's generation is the record's, without the table's lock
/// (`VICTORY_ENTRIES_LOCAL=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs). Every view of a resource object a draw
/// reads ([`view`], `host::HostHeap::make_listed`) took [`VIEWS`]' read
/// lock, on the five recording threads at once: an atomic change of the
/// lock's one word, which all of them write. Each entry's generation is
/// kept where it reads with one load ([`ENTRY_GENERATIONS`]), and the
/// thread keeps the views it read under their generation; why that is the
/// view the lock gives is in `entries`. As [`placed_local`] does for the
/// shapes of placed views. Plan item D3.
///
/// The generations are kept whether it is on or not (where the table's
/// writers change them, under its lock): turned on while the title runs, a
/// copy never stands for an entry freed while it was off.
#[cfg(windows)]
fn entries_local() -> bool {
    crate::asked!("VICTORY_ENTRIES_LOCAL")
}

#[cfg(not(windows))]
fn entries_local() -> bool {
    false
}

/// Each table entry's generation, read without [`VIEWS`]' lock
/// ([`entries_local`]); stored by the table's writers under its lock
/// ([`words_for`], [`forget`]), after the table holds it.
static ENTRY_GENERATIONS: entries::Generations = entries::Generations::new();

thread_local! {
    /// The views of table entries this thread read ([`entries_local`]).
    static ENTRIES: std::cell::RefCell<entries::Local<View>> = std::cell::RefCell::new(entries::Local::new());
}

/// [`entry_at`] from this thread's copy while it stands ([`entries_local`]).
fn entry_local(i: u32, generation: u32) -> Option<View> {
    let read = ENTRIES.try_with(|local| {
        let mut local = local.try_borrow_mut().ok()?;
        Some(entries::read(&mut *local, &ENTRY_GENERATIONS, i, generation, || entry_at(i, generation)))
    });
    // (A thread that is ending has no copy any more.)
    let Ok(Some((view, how))) = read else {
        return entry_at(i, generation);
    };
    #[cfg(feature = "diagnostics")]
    ENTRY_READS[how as usize].add(1);
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
    view
}

/// Since the last frame line ([`entries_local`], [`entries::Read`]): views
/// of entries read from a thread's copy, read under the lock and copied,
/// read under the lock alone.
#[cfg(feature = "diagnostics")]
static ENTRY_READS: [crate::striped::Striped; 3] = [const { crate::striped::Striped::new() }; 3];

/// For the frame-rate line (`split_line`).
#[cfg(feature = "diagnostics")]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn entries_line(frames: f64) {
    let [local, filled, locked] = std::array::from_fn(|i| ENTRY_READS[i].take() as f64 / frames);
    if local + filled + locked == 0.0 {
        return;
    }
    tracing::info!(
        "view entries read per frame (VICTORY_ENTRIES_LOCAL {}): {local:.0} from the thread's copy without the lock, \
         {filled:.0} under the lock and copied, {locked:.0} under the lock alone (a record of no entry now, or its \
         generation moved as it was read)",
        if entries_local() { "on" } else { "off" }
    );
}

/// Whether a placed view is made from this thread's copy of the shapes
/// (`VICTORY_SHAPES_LOCAL=0`: from the table, under its read lock, as before;
/// also by `VICTORY_AB`). Shapes are only ever added to, so a copy of those
/// seen stays right; the lock is taken only for a shape the copy has not
/// got yet. Every placed view a draw reads went through the table's read
/// lock, from five recording threads at once (list review RC-3).
fn placed_local() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_SHAPES_LOCAL") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SHAPES_LOCAL").is_none_or(|v| v != "0"))
}

/// [`Views::placed_of`] from this thread's copy of the shapes.
fn placed_local_of(i: u32, generation: u32) -> Option<View> {
    thread_local! {
        static SHAPES: std::cell::RefCell<Vec<Shape>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let payload = payload(i, generation);
    let at = (payload >> PLACED_ADDRESS_BITS) as usize;
    SHAPES.with_borrow_mut(|shapes| {
        if at >= shapes.len() {
            let views = views_read();
            let have = shapes.len();
            shapes.extend_from_slice(views.shapes.get(have..)?);
        }
        let &(unordered, resource, rest) = shapes.get(at)?;
        let address = payload & ((1 << PLACED_ADDRESS_BITS) - 1);
        let mut desc = [0u32; 16];
        desc[..10].copy_from_slice(&rest[..10]);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        desc[12..].copy_from_slice(&rest[10..]);
        Some(View::Placed(unordered, resource, desc))
    })
}

/// The words of the record at `handle`, if they are a view's.
pub(crate) fn record_at(handle: u64) -> Option<[u32; 3]> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let words = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    (words[0] == VIEW_TAG).then_some(words)
}

/// The view recorded at `handle`, if one is (and its resource is alive).
pub(crate) fn view(handle: u64) -> Option<View> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let [tag, i, generation] = unsafe { (handle as *const [u32; 3]).read_unaligned() };
    if tag != VIEW_TAG {
        return None;
    }
    view_at(i, generation)
}

/// A description of `N` words, if the title passes one.
fn words<const N: usize>(desc: *const [u32; N]) -> Option<[u32; N]> {
    // SAFETY: the title passes a description or null.
    (!desc.is_null()).then(|| unsafe { desc.read_unaligned() })
}

/// Device method.
///
/// A null `desc` writes a null CBV (`Constant(0, 0)`), matching D3D12's
/// `CreateConstantBufferView` with a null description. Leaving the slot
/// untouched would keep a stale view active.
pub(crate) extern "system" fn create_cbv(_: This, desc: *const [u32; 4], handle: u64) {
    let view = match words(desc) {
        Some([lo, hi, size, _]) => {
            let address = u64::from(lo) | u64::from(hi) << 32;
            View::Constant(address, size)
        }
        None => View::Constant(0, 0),
    };
    record(handle, view);
}

/// Device method.
pub(crate) extern "system" fn create_srv(
    _: This,
    resource: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    record(handle, View::Shader(resource as usize, words(desc)));
}

/// Device method.
pub(crate) extern "system" fn create_uav(
    _: This,
    resource: This,
    counter: This,
    desc: *const [u32; 10],
    handle: u64,
) {
    let view = View::Unordered(resource as usize, counter as usize, words(desc));
    record(handle, view);
}

/// Device methods 0x230 and 0x238: shader resource and unordered access
/// views of memory the title placed itself, `(resource desc, view desc,
/// handle)`.
pub(crate) extern "system" fn create_placed_srv(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        record(handle, View::Placed(false, resource, desc));
    }
}

pub(crate) extern "system" fn create_placed_uav(
    _: This,
    resource: *const [u32; 14],
    desc: *const [u32; 16],
    handle: u64,
) {
    if let (Some(resource), Some(desc)) = (words(resource), words(desc)) {
        record(handle, View::Placed(true, resource, desc));
    }
}

/// Device method.
pub(crate) extern "system" fn create_sampler(_: This, desc: *const [u32; 13], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::Sampler(desc));
    }
}

/// Device method 0x1e8.
pub(crate) extern "system" fn create_sampler_x(_: This, desc: *const [u32; 27], handle: u64) {
    if let Some(desc) = words(desc) {
        record(handle, View::ConsoleSampler(desc));
    }
}

/// Device method: `count` descriptors of `kind` from `src` to `dst`.
pub(crate) extern "system" fn copy_simple(_: This, count: u32, dst: u64, src: u64, kind: u32) {
    let Some(step) = increment(kind).map(u64::from) else {
        return;
    };
    let len = u64::from(count) * step;
    if dst != 0 && src != 0 {
        // SAFETY: both ranges are descriptor slots the title owns.
        #[cfg(windows)]
        unsafe {
            crate::titlewrite::put(dst as *mut u8, src as *const u8, len as usize)
        };
        // SAFETY: as above.
        #[cfg(not(windows))]
        unsafe {
            std::ptr::copy(src as *const u8, dst as *mut u8, len as usize)
        };
        #[cfg(windows)]
        mirror_range(dst, u64::from(count), step);
    }
}

/// Device method: ranges of descriptors (start and count each) gathered
/// from the sources and scattered to the destinations, in order.
#[allow(clippy::too_many_arguments)] // the method's own arguments
pub(crate) extern "system" fn copy(
    _: This,
    dst_ranges: u32,
    dst_starts: *const u64,
    dst_sizes: *const u32,
    src_ranges: u32,
    src_starts: *const u64,
    src_sizes: *const u32,
    kind: u32,
) {
    let Some(step) = increment(kind) else {
        return;
    };
    // Each range as (start, count); a null size array means one descriptor
    // per range.
    let ranges = |n: u32, starts: *const u64, sizes: *const u32| -> Vec<(u64, u32)> {
        (0..n as usize)
            .map(|i| {
                // SAFETY: the title passes `n` starts and sizes (or null sizes).
                unsafe {
                    (
                        *starts.add(i),
                        if sizes.is_null() { 1 } else { *sizes.add(i) },
                    )
                }
            })
            .collect()
    };
    if dst_starts.is_null() || src_starts.is_null() {
        return;
    }
    let src = ranges(src_ranges, src_starts, src_sizes);
    let mut dst = ranges(dst_ranges, dst_starts, dst_sizes).into_iter();
    let (mut to, mut room) = dst.next().unwrap_or((0, 0));
    for (mut from, mut left) in src {
        while left > 0 {
            while room == 0 {
                let Some(next) = dst.next() else { return };
                (to, room) = next;
            }
            let n = left.min(room);
            copy_simple(std::ptr::null(), n, to, from, kind);
            let bytes = u64::from(n) * u64::from(step);
            (to, from, room, left) = (to + bytes, from + bytes, room - n, left - n);
        }
    }
}

/// The view recorded at `handle`, if one is.
pub(crate) fn rtv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, RTV_TAG)
}

/// The depth view recorded at `handle`, if one is.
pub(crate) fn dsv_record(handle: u64) -> Option<RtvRecord> {
    tagged_record(handle, DSV_TAG)
}

fn tagged_record(handle: u64, tag: u32) -> Option<RtvRecord> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the handle is a descriptor slot the title passes back.
    let record = unsafe { (handle as *const RtvRecord).read_unaligned() };
    (record.tag == tag).then_some(record)
}

/// Device method.
pub(crate) extern "system" fn create_heap(
    _: This,
    desc_ptr: *const HeapDesc,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc_ptr.as_ref() }) else {
        return E_INVALIDARG;
    };
    let Some(size) = increment(desc.kind).map(|i| u64::from(i) * u64::from(desc.count.max(1)))
    else {
        return E_INVALIDARG;
    };
    // SAFETY: read only as a hint: a title that passes the plain
    // description has its own stack or data after it.
    let placement = unsafe { desc_ptr.add(1).cast::<Placement>().read_unaligned() };
    // shortcut: a placement is recognised by its size matching the count,
    // since the plain and extended descriptions share the slot and the
    // interface version; find the flag that tells them apart if a title
    // trips over this.
    let placed = placement.address != 0 && placement.size == size;
    tracing::debug!(?desc, placed, "descriptor heap");
    let (start, memory) = if placed {
        if placement.address.checked_add(size).is_none() {
            return E_INVALIDARG;
        }
        (placement.address, None)
    } else {
        match Memory::zeroed(size, 64) {
            Ok(memory) => (memory.address(), Some(memory)),
            Err(hr) => return hr,
        }
    };
    let visible = desc.flags & SHADER_VISIBLE != 0 && matches!(desc.kind, VIEWS_KIND | SAMPLERS);
    let heap = Box::new(Heap {
        object: Object::new(&FUNCTIONS),
        desc,
        start,
        memory,
        #[cfg(windows)]
        host: std::sync::OnceLock::new(),
        #[cfg(windows)]
        pending: Default::default(),
        #[cfg(windows)]
        written: (placed && visible)
            .then(|| crate::watch::track(start as usize, size as usize, true))
            .flatten(),
    });
    #[cfg(windows)]
    if visible {
        let at = std::ptr::from_ref::<Heap>(&heap) as usize;
        let mut heaps = SHADER_HEAPS.write().unwrap_or_else(|e| e.into_inner());
        heaps.push((start, start + size, at));
    }
    #[cfg(not(windows))]
    let _ = visible;
    object::hand_out(DESCRIPTOR_HEAP, heap, iid, &HEAP_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &HEAP_IIDS).then_some(this);
    object::answer(DESCRIPTOR_HEAP, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Heap>(this)
}
extern "system" fn desc(this: This, out: *mut HeapDesc) {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a description.
        unsafe { out.write(heap(this).desc) };
    }
}
/// The same address for the CPU and the GPU start.
extern "system" fn start(this: This) -> u64 {
    heap(this).start
}

/// IUnknown 3, object 4, device child 1, heap 3.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<DESCRIPTOR_HEAP, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = desc as *const (); // 0x40
    f[9] = start as *const (); // 0x48 CPU
    f[10] = start as *const (); // 0x50 GPU
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{S_OK, slot};

    /// A heap's descriptor index by shift is the index by division it was:
    /// every kind's step is a power of two, and handles before the heap, past
    /// its end and between two descriptors fall where they fell.
    #[test]
    fn an_index_by_shift_is_the_index_by_division() {
        let by_division = |start: u64, count: u32, step: u64, handle: u64| {
            let index = handle.checked_sub(start)? / step;
            (index < u64::from(count)).then_some(index as u32)
        };
        for kind in 0..5 {
            let Some(step) = increment(kind) else {
                assert_eq!(increment_shift(kind), None);
                continue;
            };
            assert!(step.is_power_of_two(), "kind {kind}: a step of {step}");
            let shift = increment_shift(kind).unwrap();
            assert_eq!(1 << shift, step);
            let step = u64::from(step);
            for (start, count) in [(0x1000_0000u64, 1000u32), (0x7ff0_0000_0040, 1_245_184), (0, 1), (64, 0)] {
                let end = start + u64::from(count) * step;
                let handles = [0, start.saturating_sub(1), start, start + 1, start + step - 1, start + step, start + 7 * step + 3, end.saturating_sub(1), end, end + 1, u64::MAX];
                for handle in handles {
                    assert_eq!(index_at(start, count, shift, handle), by_division(start, count, step, handle), "kind {kind} start {start:#x} handle {handle:#x}");
                }
            }
        }
    }

    /// A waiting texture's slot written again in a later frame is told
    /// (`VICTORY_WAITING_AGAIN`); written twice in one frame, or another
    /// slot written, is not. (ReVIctory e3444a65's test, by zeex64.)
    #[test]
    fn a_slot_written_again_in_a_later_frame_with_a_waiting_texture_is_told() {
        let mut slots = Vec::new();
        assert!(!note_waiting(&mut slots, 0x100, 10));
        assert!(!note_waiting(&mut slots, 0x100, 10));
        assert!(!note_waiting(&mut slots, 0x200, 11));
        assert!(note_waiting(&mut slots, 0x100, 12));
        assert!(!note_waiting(&mut slots, 0x100, 12));
        assert!(note_waiting(&mut slots, 0x200, 13));
        assert_eq!(slots, vec![(0x100, 12), (0x200, 13)]);
    }

    /// The lamp glass: a per-frame table slot written with the texture's
    /// view in one frame, with a null view in the next (not noted: a null
    /// view waits for nothing), and with the texture's view again two frames
    /// after the first. The second write is told, and every one after it.
    #[test]
    fn a_table_slot_used_again_two_frames_later_is_told_on_its_second_write() {
        let mut slots = Vec::new();
        assert!(!note_waiting(&mut slots, 0x5000, 100));
        // Frame 101: the slot holds a null view; `wait_for` is not called.
        assert!(note_waiting(&mut slots, 0x5000, 102));
        assert!(note_waiting(&mut slots, 0x5000, 104));
        assert_eq!(slots, vec![(0x5000, 104)]);
    }

    /// Views written once each into many slots when a texture is made, in
    /// one frame or over several, are never told, and the slots are counted
    /// once each, as before, for `wait_for`'s `MOST` rule.
    #[test]
    fn views_written_once_into_many_slots_are_never_told() {
        let mut slots = Vec::new();
        for (i, frame) in (0..100u64).zip([7, 7, 8, 9].into_iter().cycle()) {
            assert!(!note_waiting(&mut slots, 0x1000 + i * 32, frame));
        }
        assert_eq!(slots.len(), 100);
        // The same slots written again in the frame they were last written
        // in: still not told, and still counted once each.
        assert!(!note_waiting(&mut slots, 0x1000, 7));
        assert_eq!(slots.len(), 100);
    }

    /// A slot put back to waiting by eviction (`evict_slots`, noted in the
    /// frame under way) and written again in that frame is not told; written
    /// in a later one, it is.
    #[test]
    fn an_evicted_slot_is_told_only_when_written_in_a_later_frame() {
        let mut slots = vec![(0x300, 50)];
        assert!(!note_waiting(&mut slots, 0x300, 50));
        assert!(note_waiting(&mut slots, 0x300, 51));
        assert_eq!(slots, vec![(0x300, 51)]);
    }

    /// Written again, a texture the title fills is made; a target, whether
    /// a slot reads or writes it, waits for the recorded command that
    /// renders, dispatches into, clears or copies into it, unless switched.
    /// (ReVIctory 68f1e639a6's test, by zeex64.)
    #[test]
    fn only_textures_whose_copy_holds_something_are_made_when_written_again() {
        // The title fills it: made.
        assert!(made_again(true, false, false, false));
        assert!(made_again(true, true, false, false));
        // A target a slot reads, or writes: it waits for a recorded command.
        assert!(!made_again(false, false, false, false));
        assert!(!made_again(false, true, false, false));
        // `VICTORY_WAITING_AGAIN_WRITES=1`: the one a slot writes is made.
        assert!(made_again(false, true, false, true));
        assert!(!made_again(false, false, false, true));
        // `VICTORY_WAITING_AGAIN_TARGETS=1`: any.
        assert!(made_again(false, false, true, false));
        assert!(made_again(false, true, true, false));
    }

    /// What newer titles pass; tests use it throughout, so that reading the
    /// placement stays inside the value.
    #[repr(C)]
    struct Extended(HeapDesc, Placement);

    fn create(desc: HeapDesc, placement: Placement, out: &mut This) -> HRESULT {
        let extended = Extended(desc, placement);
        create_heap(std::ptr::null(), &extended.0, &HEAP_IIDS[0], out)
    }

    #[cfg(windows)]
    #[test]
    fn raw_heap_sync_stops_before_dynamic_host_slots() {
        let start = 0x1000usize;
        let step = 32;
        let capped = 5;
        assert_eq!(
            changed_slots(
                start + 3 * step + 4,
                start + 4 * step + 8,
                start,
                step as u64,
                capped
            ),
            3..5
        );
        assert_eq!(
            changed_slots(
                start + 6 * step,
                start + 9 * step,
                start,
                step as u64,
                capped
            ),
            5..5
        );
    }

    /// A table made afresh for a draw holds the descriptors its shader
    /// moves halves through (`HostShader::half_views`), also past the range
    /// starts its used-resource entries give: with one entry for a range
    /// from dword 0 and a 16-bit float buffer view at dword 8, the table
    /// takes two dynamic slots, so the next allocation does not land on the
    /// view's. (The case avt0m4t48 found in review on #927.)
    #[cfg(windows)]
    #[test]
    fn a_fresh_table_holds_the_half_views_past_its_range_starts() {
        use victory_shader::{ResourceType, RootType, UsedResource};
        let Some(device) = crate::host::host() else {
            return; // no host GPU
        };
        let list = device.new_list().expect("a host list");
        let desc = HeapDesc {
            kind: VIEWS_KIND,
            count: 2,
            flags: SHADER_VISIBLE,
            nodes: 1,
        };
        let none = Placement {
            address: 0,
            size: 0,
        };
        let mut h: This = std::ptr::null();
        assert_eq!(create(desc, none, &mut h), S_OK);
        let title = heap(h);
        let host_heap = title.host().expect("a host view heap");
        let (first, second) = (title.handle(0).unwrap(), title.handle(1).unwrap());
        // An R16G16B16A16_FLOAT buffer view of memory in the second slot.
        let memory = [0u64; 64];
        let address = memory.as_ptr() as u64;
        let resource = [1, 0, 0, 0, 512, 0, 1, 0x1_0001, 0, 1, 0, 1, 0, 0];
        let mut words = [0u32; 16];
        words[..10].copy_from_slice(&[10, 1, 5768, 0, 0, 0, 64, 0, 0, 0]);
        words[10] = address as u32;
        words[11] = (address >> 32) as u32;
        create_placed_srv(std::ptr::null(), &resource, &words, second);
        assert!(view(second).as_ref().and_then(host::half_view).is_some());
        let mut state = crate::draw::State::default();
        state.set_heaps(&[h]);
        state.set_table(true, 1, first);
        let range = UsedResource {
            kind: ResourceType::Srv,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 8,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let made = state.tables(&list, &[range], &[], &[(1, 8)], true);
        let [(1, offset)] = made[..] else {
            panic!("one fresh table for root parameter 1, not {:?}", &made[..]);
        };
        assert_ne!(offset, u32::MAX, "the table found no dynamic slots");
        let next = host_heap.dynamic(1).expect("a dynamic slot");
        host_heap.release(next, 1);
        drop(state);
        slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
        assert_eq!(
            next,
            offset / 32 + 2,
            "the next allocation took the table's second slot"
        );
    }

    /// A list's descriptor cache must not replace the unsigned view a
    /// half-moving shader needs with the title's float/signed descriptor.
    /// Exercise State::tables and the bound descriptors on the GPU, rather
    /// than just checking half_view's description: the cached fast path
    /// used to bypass that otherwise-correct conversion.
    #[cfg(windows)]
    #[test]
    fn cached_tables_keep_half_buffer_views_unsigned_on_the_gpu() {
        use victory_shader::{ResourceType, RootType, UsedResource};
        use windows::Win32::Graphics::Direct3D12::*;

        const ELEMENTS: usize = 1 << 14;
        const BYTES: u64 = ELEMENTS as u64 * 8;
        const SOURCE: &str = r#"
#define RS "DescriptorTable(UAV(u0, numDescriptors=2))"
#ifdef FLOAT_READER
RWBuffer<float4> from : register(u0);
#else
RWBuffer<uint4> from : register(u0);
#endif
RWBuffer<uint4> to : register(u1);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
#ifdef FLOAT_READER
    to[id.x] = f32tof16(from[id.x]);
#else
    to[id.x] = from[id.x] & 0xffff;
#endif
}
"#;
        assert!(
            host::list_views(),
            "run this regression with the default descriptor cache enabled"
        );
        let device = crate::host::host()
            .expect("a D3D12 device (hardware or WARP) for the descriptor regression");
        let integer_code = crate::host::compile(
            &SOURCE.replace("#ifdef FLOAT_READER", "#if 0"),
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .expect("the integer test shader");
        let float_code = crate::host::compile(
            &SOURCE.replace("#ifdef FLOAT_READER", "#if 1"),
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .expect("the ordinary float test shader");
        // SAFETY: the compiled shader contains this root signature.
        let root: ID3D12RootSignature =
            unsafe { device.device.CreateRootSignature(0, &integer_code) }
                .expect("the test root signature");
        let pipeline = |code: &[u8]| -> ID3D12PipelineState {
            // SAFETY: root stays alive; code contains a compute shader
            // with the same two-UAV descriptor-table root signature.
            unsafe {
                device
                    .device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: code.as_ptr().cast(),
                            BytecodeLength: code.len(),
                        },
                        ..Default::default()
                    })
            }
            .expect("the test pipeline")
        };
        let integer_pipeline = pipeline(&integer_code);
        let float_pipeline = pipeline(&float_code);
        let ranges = [0, 8].map(|at| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 8,
            dwords: 4,
            user_data: 0,
            slot: 0,
        });
        for format in [10u32, 14] {
            // R16G16B16A16_FLOAT and _SINT
            let mut source = vec![0u64; ELEMENTS];
            let mut output = vec![0xeeee_eeee_eeee_eeeeu64; ELEMENTS];
            // SAFETY: source owns ELEMENTS*8 bytes with u64 alignment.
            // Neither allocation moves while a descriptor refers to it.
            unsafe {
                for (pattern, half) in
                    std::slice::from_raw_parts_mut(source.as_mut_ptr().cast::<u16>(), ELEMENTS * 4)
                        .iter_mut()
                        .enumerate()
                {
                    *half = pattern as u16;
                }
            }
            let desc = HeapDesc {
                kind: VIEWS_KIND,
                count: 2,
                flags: SHADER_VISIBLE,
                nodes: 1,
            };
            let mut h: This = std::ptr::null();
            assert_eq!(
                create(
                    desc,
                    Placement {
                        address: 0,
                        size: 0
                    },
                    &mut h
                ),
                S_OK
            );
            let title = heap(h);
            let host_heap = title.host().expect("the test's host heap");
            let first = title.handle(0).expect("first title descriptor");
            let resource = [1, 0, 0, 0, BYTES as u32, 0, 1, 0x1_0001, 0, 1, 0, 1, 0, 0];
            for (index, address, typed) in [
                (0, source.as_ptr() as u64, format),
                (1, output.as_ptr() as u64, 12), // R16G16B16A16_UINT
            ] {
                let mut words = [0u32; 16];
                words[0] = typed;
                words[1] = 1; // buffer UAV
                words[4] = ELEMENTS as u32;
                words[10] = address as u32;
                words[11] = (address >> 32) as u32;
                let handle = title.handle(index).expect("title descriptor");
                create_placed_uav(std::ptr::null(), &resource, &words, handle);
                assert_eq!(
                    host::buffer_range(&view(handle).expect("placed UAV")),
                    Some((address, BYTES))
                );
            }
            let mut state = crate::draw::State::default();
            state.set_heaps(&[h]);
            state.set_table(true, 0, first);
            let mut run = |half: &[(u8, u32)], pso: &ID3D12PipelineState| {
                output.fill(0xeeee_eeee_eeee_eeee);
                let list = device.new_list().expect("a host list");
                let made = state.tables(&list, &ranges, &[], half, true);
                let offset = if half.is_empty() {
                    assert!(
                        made.is_empty(),
                        "the ordinary shader keeps the title's original table"
                    );
                    host_heap.gpu_handle(0)
                } else {
                    let [(0, offset)] = made[..] else {
                        panic!("expected the converted fresh table");
                    };
                    assert_ne!(offset, u32::MAX);
                    host_heap.gpu_handle(offset / 32)
                };
                // SAFETY: live compatible heap/root/pipeline; every view
                // covers ELEMENTS uint4s of the allocations above. tables
                // registers the normal upload and copy-back work, and
                // execute waits before output is read by this test.
                unsafe {
                    list.list
                        .SetDescriptorHeaps(&[Some(host_heap.heap.clone())]);
                    list.list.SetComputeRootSignature(&root);
                    list.list.SetPipelineState(pso);
                    list.list.SetComputeRootDescriptorTable(0, offset);
                    list.list.Dispatch(ELEMENTS as u32 / 64, 1, 1);
                }
                list.close();
                device.execute(&[&list]);
                // SAFETY: the device is live; its submitted work finished.
                assert!(unsafe { device.device.GetDeviceRemovedReason() }.is_ok());
                // SAFETY: output owns ELEMENTS*8 bytes and GPU work ended.
                unsafe {
                    std::slice::from_raw_parts(output.as_ptr().cast::<u16>(), ELEMENTS * 4).to_vec()
                }
            };
            let result = run(&[(0, 0)], &integer_pipeline);
            for (pattern, actual) in result.iter().enumerate() {
                assert_eq!(
                    *actual, pattern as u16,
                    "format {format}, half pattern {pattern:#06x}"
                );
            }
            if format == 10 {
                // Switching to an ordinary float shader must not reuse
                // the unsigned descriptor, or alter the title's slot.
                let ordinary = run(&[], &float_pipeline);
                for pattern in [0x0000usize, 0x3800, 0x3c00, 0x4000, 0xbc00, 0xc000] {
                    assert_eq!(
                        ordinary[pattern], pattern as u16,
                        "ordinary float reads after the integer shader, pattern {pattern:#06x}"
                    );
                }
            }
            assert!(
                matches!(view(first), Some(View::Placed(true, _, words)) if words[0] == format),
                "the title's original descriptor stays unchanged"
            );
            drop(state);
            slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
        }
    }

    #[test]
    fn heaps_hold_count_descriptors_from_their_start() {
        let null = std::ptr::null();
        let desc = HeapDesc {
            kind: 0,
            count: 1000,
            flags: 1,
            nodes: 0,
        };
        let none = Placement {
            address: 0,
            size: 0,
        };
        let mut h = null;
        assert_eq!(create(desc, none, &mut h), S_OK);
        let cpu = slot::<extern "system" fn(This) -> u64>(h, 0x48)(h);
        assert_eq!(cpu % 64, 0);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x50)(h), cpu);
        assert_eq!(increment_size(null, 0), 32);
        // SAFETY: the heap holds 1000 descriptors of 32 bytes.
        unsafe { (cpu as *mut u8).add(999 * 32 + 31).write(1) };
        assert_eq!(increment_size(null, 9), 0);
        let bad = HeapDesc { kind: 9, ..desc };
        assert_eq!(create(bad, none, &mut h), E_INVALIDARG);
    }

    /// A descriptor copied into a placed heap as bytes is mirrored before
    /// the next submission, even though no descriptor method saw the copy.
    #[cfg(windows)]
    #[test]
    fn records_copied_as_bytes_are_made_at_the_next_sync() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        let memory = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                crate::watch::PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        };
        assert!(!memory.is_null());
        let desc = HeapDesc {
            kind: SAMPLERS,
            count: 64,
            flags: SHADER_VISIBLE,
            nodes: 1,
        };
        let placement = Placement {
            address: memory as u64,
            size: 64 * 16,
        };
        let mut h: This = std::ptr::null();
        assert_eq!(create(desc, placement, &mut h), S_OK);
        if let Some(host) = heap(h).host() {
            let mut elsewhere = [0u64; 2];
            let source = elsewhere.as_mut_ptr() as u64;
            let sampler = [21, 3, 3, 3, 0, 1, 0, 0, 0, 0, 0, 0x7f7f_ffff, 0];
            create_sampler(std::ptr::null(), &sampler, source);
            // SAFETY: the heap slot and source both hold 16 descriptor bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    source as *const u8,
                    memory.cast::<u8>().add(5 * 16),
                    16,
                )
            };
            assert!(!host.made(5));
            sync_heaps();
            assert!(host.made(5));
        }
        slot::<extern "system" fn(This) -> u32>(h, 0x10)(h);
        // SAFETY: this allocation belongs to the test.
        unsafe { VirtualFree(memory, 0, MEM_RELEASE) };
    }

    #[test]
    fn views_survive_copies() {
        let null = std::ptr::null();
        let mut heap = vec![0u64; 4 * 8]; // four 32-byte slots
        let at = |i: usize| heap.as_ptr() as u64 + 32 * i as u64;
        let (s0, s1, s2, s3) = (at(0), at(1), at(2), at(3));
        create_cbv(null, &[0x1000, 1, 256, 0], s0);
        assert_eq!(view(s0), Some(View::Constant(0x1_0000_1000, 256)));
        create_srv(null, null, std::ptr::null(), s1);
        assert_eq!(view(s1), Some(View::Shader(0, None)));
        // The same view twice is one entry.
        create_srv(null, null, std::ptr::null(), s2);
        // SAFETY: both slots are in `heap`.
        assert_eq!(unsafe { *(s1 as *const [u32; 3]) }, unsafe {
            *(s2 as *const [u32; 3])
        });
        // Two ranges of one into one range of two.
        let (dst, dst_n, src, src_n) = ([s2], [2u32], [s0, s1], [1u32, 1]);
        copy(
            null,
            1,
            dst.as_ptr(),
            dst_n.as_ptr(),
            2,
            src.as_ptr(),
            src_n.as_ptr(),
            0,
        );
        assert_eq!(view(s2), view(s0));
        assert_eq!(view(s3), view(s1));
        assert_eq!(view(at(0) + 8), None);
        heap[0] = 0;
    }

    /// Constant buffer views are named whole in their records: any address
    /// a program can have, any size below 16 KiB, multiples of 256 bytes
    /// up to 4 MiB; what does not fit says so.
    #[test]
    fn constant_views_fit_their_records() {
        let top = (1u64 << CONSTANT_ADDRESS_BITS) - 1;
        for address in [0u64, 0x100, 0x2602_0000, 0xd_6b60_0000, 0x7ffd_a34f_0000, top] {
            for size in [0u32, 1, 255, 256, 4000, (1 << 14) - 1, 1 << 14, 65536, (1 << 22) - 256] {
                let [i, generation] = constant_words(address, size).expect("fits");
                assert_eq!(generation >> KIND_SHIFT, CONSTANT);
                assert_eq!(view_at(i, generation), Some(View::Constant(address, size)), "{address:#x} {size}");
            }
        }
        assert_eq!(constant_words(top + 1, 256), None, "an address past 47 bits");
        assert_eq!(constant_words(0x1000, (1 << 14) + 1), None, "16 KiB or more, no multiple of 256");
        assert_eq!(constant_words(0x1000, 1 << 22), None, "4 MiB");
        // Different views never share their words.
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1000, 512));
        assert_ne!(constant_words(0x1000, 256), constant_words(0x1100, 256));
        assert_ne!(constant_words(0x1000, 1 << 14), constant_words(0x1000, 64));
    }

    /// A record says by its words alone whether it names a constant buffer
    /// view (`host::HostHeap::make_listed` answers those before its map,
    /// `VICTORY_LISTED_CONSTANTS`): every one [`constant_words`] makes, and
    /// no table entry's or placed view's.
    #[test]
    fn constant_records_are_known_by_their_words() {
        for address in [0u64, 0x100, 0x2602_0000, 0x7ffd_a34f_0000, (1u64 << CONSTANT_ADDRESS_BITS) - 1] {
            for size in [0u32, 16, 256, (1 << 14) - 1, 65536, (1 << 22) - 256] {
                let [i, generation] = constant_words(address, size).expect("fits");
                assert!(names_constant([VIEW_TAG, i, generation]));
                assert!(matches!(view_at(i, generation), Some(View::Constant(..))));
            }
        }
        // Table entries: any index, generations 1 up to the kind bits.
        for generation in [1, 2, 0x1234, GENERATIONS] {
            for i in [0, 7, u32::MAX] {
                assert!(!names_constant([VIEW_TAG, i, generation]));
            }
        }
        // Views of placed memory.
        let last = (1u64 << PLACED_ADDRESS_BITS) - 1;
        for (shape, address) in [(0u32, 0u64), (1, 0x1000), (77, 0xd6_b600_0000), ((SHAPES - 1) as u32, last)] {
            let [i, generation] = placed_words(shape, address);
            assert!(!names_constant([VIEW_TAG, i, generation]));
        }
        // The other kind, which names nothing.
        assert!(!names_constant([VIEW_TAG, 5, 3 << KIND_SHIFT]));
    }

    /// The leak of run 65: a title that writes constant buffer views and
    /// views of placed memory at ever new addresses adds nothing to the
    /// table; one shape stands for all the placed views alike.
    #[test]
    fn views_at_new_addresses_add_no_entries() {
        if !inline() {
            return;
        }
        let null = std::ptr::null();
        let slots = [0u64; 4];
        let at = slots.as_ptr() as u64;
        // A resource description and a view no other test uses.
        // (Its filler, padding and console words 12-15 zero: what the
        // shapes keep of them.)
        let mut resource: [u32; 14] = std::array::from_fn(|k| 0x5ee0_0000 + k as u32);
        (resource[1], resource[13]) = (0, 0);
        let mut desc: [u32; 16] = std::array::from_fn(|k| 0x7a70_0000 + k as u32);
        desc[3] = 0;
        desc[12..].fill(0);
        let mine = |v: &View| match v {
            View::Constant(address, _) => (0x6_0000_0000..0x6_1000_0000).contains(address),
            View::Placed(_, r, _) => *r == resource,
            _ => false,
        };
        let entries = || VIEWS.read().unwrap().list.iter().filter(|(v, _)| mine(v)).count();
        let shapes = || VIEWS.read().unwrap().shapes.iter().filter(|s| s.1 == resource).count();
        for n in 0..20_000u64 {
            let address = 0x6_0000_0000 + n * 0x100;
            create_cbv(null, &[address as u32, (address >> 32) as u32, 512, 0], at);
            assert_eq!(view(at), Some(View::Constant(address, 512)));
            let placed = 0xd_4940_0000 + n * 0x1_0000;
            (desc[10], desc[11]) = (placed as u32, (placed >> 32) as u32);
            create_placed_srv(null, &resource, &desc, at);
            assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        }
        assert_eq!(entries(), 0, "no table entries");
        assert_eq!(shapes(), 1, "one shape for 20,000 placed views");
        // What the title's stack left in the filler and the padding makes
        // no shape of its own, and is not given back.
        let mut stack_left = resource;
        (stack_left[1], stack_left[13]) = (0xdead, 0xbeef);
        let mut padded = desc;
        padded[3] = 0x1234_5678;
        create_placed_srv(null, &stack_left, &padded, at);
        assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        assert_eq!(shapes(), 1, "filler and padding are not part of a shape");
        // Nor the console's words 12-15 (its level-of-detail hints, say;
        // `VICTORY_PLACED_CANONICAL`, crossducking/RAZDA4A-XEN 5e19c4a3).
        if placed_canonical() {
            for n in 0..1_000u32 {
                let mut hinted = desc;
                hinted[12..].copy_from_slice(&[n & 0xff, n >> 8, (n as f32 * 0.013).to_bits(), n]);
                create_placed_srv(null, &resource, &hinted, at);
                assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
            }
            assert_eq!(shapes(), 1, "words 12-15 are not part of a shape");
        }
        // The same shape, unordered: another shape.
        create_placed_uav(null, &resource, &desc, at);
        assert_eq!(view(at), Some(View::Placed(true, resource, desc)));
        assert_eq!(shapes(), 2);
        // Placed memory past 1 TiB (not title memory) is a table entry.
        (desc[10], desc[11]) = (0, 0x100);
        create_placed_srv(null, &resource, &desc, at);
        assert_eq!(view(at), Some(View::Placed(false, resource, desc)));
        assert_eq!(entries(), 1);
        // A record's words are the same for the same view (the host knows
        // a slot's view by them), and differ with the address.
        // SAFETY: both handles are slots of 32 bytes above.
        let words = |handle: u64| unsafe { *(handle as *const [u32; 3]) };
        let other = [0u64; 4];
        create_cbv(null, &[0x40, 6, 512, 0], at);
        create_cbv(null, &[0x40, 6, 512, 0], other.as_ptr() as u64);
        assert_eq!(words(at), words(other.as_ptr() as u64));
        create_cbv(null, &[0x140, 6, 512, 0], other.as_ptr() as u64);
        assert_ne!(words(at), words(other.as_ptr() as u64));
    }

    /// A null CBV description overwrites the slot (D3D12 null CBV), so a
    /// later read does not see the previous view.
    #[test]
    fn null_cbv_clears_a_stale_view() {
        let null = std::ptr::null();
        let slots = [0u64; 2 * 4];
        let a = slots.as_ptr() as u64;
        create_cbv(null, &[0x1000, 1, 256, 0], a);
        assert_eq!(view(a), Some(View::Constant(0x1_0000_1000, 256)));
        create_cbv(null, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Constant(0, 0)));
        create_srv(null, null, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Shader(0, None)));
        create_cbv(null, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Constant(0, 0)));
    }

    /// A released resource's views go stale; the same view of a new
    /// resource at the same address is a new record.
    #[test]
    fn views_die_with_their_resource() {
        let null = std::ptr::null();
        let slots = [0u64; 2 * 4];
        let (a, b) = (slots.as_ptr() as u64, slots.as_ptr() as u64 + 32);
        let resource = 0x7777_0000usize as This;
        create_srv(null, resource, std::ptr::null(), a);
        assert_eq!(view(a), Some(View::Shader(0x7777_0000, None)));
        forget(0x7777_0000);
        assert_eq!(view(a), None, "stale after release");
        create_srv(null, resource, std::ptr::null(), b);
        assert_eq!(view(b), Some(View::Shader(0x7777_0000, None)));
        // SAFETY: both slots are in `slots`.
        let (old, new) = unsafe { (*(a as *const [u32; 3]), *(b as *const [u32; 3])) };
        assert_ne!(old, new, "a new generation");
    }

    /// The title places its shader-visible heap in its own memory
    /// and checks that the heap starts there.
    #[test]
    fn placed_heaps_start_at_the_title_memory() {
        let mut memory = vec![0u8; 64 * 32];
        let address = memory.as_mut_ptr() as u64;
        let desc = HeapDesc {
            kind: 0,
            count: 64,
            flags: 1,
            nodes: 1,
        };
        let mut h = std::ptr::null();
        assert_eq!(
            create(
                desc,
                Placement {
                    address,
                    size: 64 * 32
                },
                &mut h
            ),
            S_OK
        );
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x48)(h), address);
        assert_eq!(slot::<extern "system" fn(This) -> u64>(h, 0x50)(h), address);
        // A size that does not match the count is not a placement.
        assert_eq!(create(desc, Placement { address, size: 7 }, &mut h), S_OK);
        assert_ne!(slot::<extern "system" fn(This) -> u64>(h, 0x48)(h), address);
    }

    // --- Memory-validation pass (MEMORY_VALIDATION.md): the two tests below
    // check [`kept`]'s per-kind counting arithmetic -- the contribution's
    // own scope, per a later review round that narrowed it to exactly this.
    // Both build and own a local `Views` value; neither touches the real,
    // shared `VIEWS` static, a raw pointer, or any unsafe code, so neither
    // can race another test or any hot-path call, and both need
    // `feature = "diagnostics"` to exist at all (the same gate `kept`
    // itself has). Earlier revisions of this pass also carried tests that
    // validated specific `MEMORY_DEEP_RESEARCH.md` §1.5 hypotheses
    // (`Sampler`/`ConsoleSampler`/overflow-`Constant` entries being
    // unreachable by `forget`; distinct descriptions of one live resource
    // accumulating) and a timing benchmark -- removed from this
    // contribution after a review found real soundness issues in them (an
    // undefined-behavior `transmute` of a partially-initialized struct,
    // writes through pointers derived from `as_ptr()` rather than
    // `as_mut_ptr()`, and a race on `Views::free`'s exact membership
    // between dropping one lock and taking another, under this file's
    // real parallel test execution). Those findings were already reached
    // and recorded honestly in `MEMORY_VALIDATION.md` before their tests
    // existed; removing the tests does not retract the findings, only the
    // since-judged-unnecessary extra surface of carrying them as committed,
    // unsafe-code-adjacent tests for a contribution scoped to the
    // breakdown's own counters. See `MEMORY_VALIDATION.md`'s "Update,
    // round 3" for the full reasoning.

    /// [`kept`]'s per-kind arithmetic, checked against a `Views` value this
    /// test builds and owns — no shared state, nothing to race against.
    /// Three `Shader` entries (one on the free list), one `Sampler`, two
    /// `Placed`, and one freed slot whose last occupant was a `Constant`
    /// (freed slots keep their last view's word until reused, so they are
    /// still classified by it — see [`kept`]'s doc comment).
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn kind_breakdown_is_exact_for_a_known_table() {
        let list = vec![
            (View::Shader(1, None), 1),
            (View::Shader(2, None), 1),
            (View::Shader(3, None), 1), // index 2: on the free list below
            (View::Sampler([0; 13]), 1),
            (View::Placed(false, [0; 14], [0; 16]), 1),
            (View::Placed(true, [1; 14], [1; 16]), 1),
            (View::Constant(0x1000, 256), 2), // index 6: on the free list below
        ];
        let free = vec![6, 2];
        let views = Views {
            list,
            index: Default::default(),
            by_resource: Default::default(),
            free,
            shapes: Vec::new(),
            shape_index: Default::default(),
        };
        let (summary, by_kind) = kept(&views);
        let each = size_of::<(View, u32)>() as u64;
        assert_eq!(by_kind[KIND_CONSTANT], [0, 1, each], "Constant: none occupied, one freed");
        assert_eq!(by_kind[KIND_SHADER], [2, 1, 3 * each], "Shader: two occupied, one freed");
        assert_eq!(by_kind[KIND_UNORDERED], [0, 0, 0], "Unordered: none at all");
        assert_eq!(by_kind[KIND_SAMPLER], [1, 0, each], "Sampler: one occupied, none freed");
        assert_eq!(by_kind[KIND_CONSOLE_SAMPLER], [0, 0, 0], "ConsoleSampler: none at all");
        assert_eq!(by_kind[KIND_PLACED], [2, 0, 2 * each], "Placed: two occupied, none freed");
        // The breakdown must account for every entry exactly once: this is
        // the property that would catch a kind miscounted or double-counted
        // if this test's per-kind numbers above were ever wrong together.
        let (total_occupied, total_free): (u64, u64) =
            by_kind.iter().fold((0, 0), |(o, f), k| (o + k[0], f + k[1]));
        assert_eq!(total_occupied + total_free, views.list.len() as u64);
        assert_eq!(total_free, views.free.len() as u64);
        // Cross-checked against the existing summary's own Constant/Placed
        // totals (occupied + free, same definition `kept` always used).
        assert_eq!(summary[0], views.list.len() as u64);
        assert_eq!(summary[1], views.free.len() as u64);
        assert_eq!(summary[3], by_kind[KIND_CONSTANT][0] + by_kind[KIND_CONSTANT][1], "constants");
        assert_eq!(summary[4], by_kind[KIND_PLACED][0] + by_kind[KIND_PLACED][1], "placed");
    }

    /// A second, isolated fixture (its own `Views`, no shared state),
    /// requested after an independent review of the first one noted it
    /// left `index` empty despite having "occupied" entries, and checked
    /// `Unordered`/`ConsoleSampler` only at zero. This one gives every one
    /// of the six kinds a real occupied entry (not just a zero case), then
    /// exercises the exact property the now-removed "a kind's entry count
    /// never shrinks" assertion got wrong: reusing a freed index for a
    /// *different* kind — exactly what [`Views::entry`]'s `free.pop()`
    /// path does, overwriting `list[i].0` in place — moves one unit from
    /// the old kind's total to the new kind's, with nothing actually
    /// removed from the table as a whole.
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn kind_breakdown_covers_all_six_kinds_and_cross_kind_recycling() {
        let each = size_of::<(View, u32)>() as u64;
        // One occupied entry of every kind; nothing free yet.
        let before = Views {
            list: vec![
                (View::Shader(0x9_1000, None), 1),        // index 0: recycled below
                (View::Unordered(0x9_2000, 0, None), 1),  // index 1
                (View::Sampler([7; 13]), 1),               // index 2
                (View::ConsoleSampler([8; 27]), 1),         // index 3
                (View::Placed(false, [0; 14], [0; 16]), 1), // index 4: freed below
                (View::Constant(0x9_3000, 256), 1),         // index 5
            ],
            index: Default::default(),
            by_resource: Default::default(),
            free: Vec::new(),
            shapes: Vec::new(),
            shape_index: Default::default(),
        };
        let (_, before_kind) = kept(&before);
        for (k, name) in [
            (KIND_CONSTANT, "Constant"),
            (KIND_SHADER, "Shader"),
            (KIND_UNORDERED, "Unordered"),
            (KIND_SAMPLER, "Sampler"),
            (KIND_CONSOLE_SAMPLER, "ConsoleSampler"),
            (KIND_PLACED, "Placed"),
        ] {
            assert_eq!(before_kind[k], [1, 0, each], "{name}: exactly one occupied entry, none free");
        }

        // Index 0 (a Shader) is recycled for an Unordered view -- the same
        // in-place overwrite `Views::entry`'s `free.pop()` branch performs
        // (`self.list[i as usize].0 = view.clone()`) -- and index 4 (the
        // Placed entry) is freed and left that way.
        let before_len = before.list.len();
        let mut after = before;
        after.list[0] = (View::Unordered(0x9_4000, 0, None), 2);
        after.free = vec![4];
        let (_, after_kind) = kept(&after);
        assert_eq!(after_kind[KIND_SHADER], [0, 0, 0], "Shader's only entry is gone -- recycled into a different kind, not freed as Shader");
        assert_eq!(after_kind[KIND_UNORDERED], [2, 0, 2 * each], "Unordered now holds its own entry plus the recycled one");
        assert_eq!(after_kind[KIND_PLACED], [0, 1, each], "Placed's one entry is now on the free list, still counted as Placed");
        // The two kinds untouched by either change are exactly unchanged.
        assert_eq!(after_kind[KIND_SAMPLER], before_kind[KIND_SAMPLER]);
        assert_eq!(after_kind[KIND_CONSOLE_SAMPLER], before_kind[KIND_CONSOLE_SAMPLER]);
        assert_eq!(after_kind[KIND_CONSTANT], before_kind[KIND_CONSTANT]);
        // The property the removed assertion got wrong, stated directly:
        // Shader's total (occupied + free) dropped from 1 to 0 even though
        // nothing was freed FOR Shader -- its slot was recycled away
        // entirely into a different kind. A real "nothing shrinks" check
        // only holds for `list.len()` as a whole (unchanged here, 6 either
        // way), never for one kind's own total.
        let shader_total = |k: &[[u64; 3]; 6]| k[KIND_SHADER][0] + k[KIND_SHADER][1];
        assert!(shader_total(&after_kind) < shader_total(&before_kind));
        assert_eq!(before_len, after.list.len(), "list.len() itself is unaffected by recycling");
    }
}

#[cfg(test)]
mod shape_number_tests {
    use super::{SHAPE_NUMBERS, Shape, ShapeHasher, shape_number, views_read};
    use std::hash::{BuildHasher, BuildHasherDefault};

    fn hash(shape: &Shape) -> u64 {
        BuildHasherDefault::<ShapeHasher>::default().hash_one(shape)
    }

    fn shape(seed: u32) -> Shape {
        let resource: [u32; 14] = std::array::from_fn(|i| seed.wrapping_mul(2_654_435_761).wrapping_add(i as u32 * 7919));
        let rest: [u32; 14] = std::array::from_fn(|i| seed.rotate_left(i as u32) ^ 0x5bd1_e995);
        (seed.is_multiple_of(2), resource, rest)
    }

    /// Equal shapes hash alike; a shape that differs in any one word, or in
    /// whether it is unordered access, hashes otherwise (for these).
    #[test]
    fn the_shape_hasher_tells_shapes_apart() {
        let a = shape(0x00c0_ffee);
        let same = a;
        assert_eq!(hash(&a), hash(&same));
        for i in 0..14 {
            let mut b = a;
            b.1[i] ^= 1;
            assert_ne!(hash(&a), hash(&b), "resource word {i}");
            let mut c = a;
            c.2[i] ^= 1 << 31;
            assert_ne!(hash(&a), hash(&c), "view word {i}");
        }
        let mut d = a;
        d.0 = !d.0;
        assert_ne!(hash(&a), hash(&d));
    }

    /// A thread's number of a shape (`VICTORY_SHAPE_NUMBERS`) is the shared
    /// table's, the same each time, and another thread finds the same one.
    #[test]
    fn a_threads_shape_number_is_the_tables() {
        let mine = shape(0x7e57_5a9e);
        let number = shape_number(mine).expect("room in the table");
        assert_eq!(views_read().shape_index.get(&mine).copied(), Some(number));
        assert_eq!(shape_number(mine), Some(number));
        assert_eq!(SHAPE_NUMBERS.with_borrow(|numbers| numbers.get(&mine).copied()), Some(number));
        let other = std::thread::spawn(move || shape_number(mine)).join().unwrap();
        assert_eq!(other, Some(number));
    }
}
