//! The stamps of the card's timeline (`super`): lists of one timestamp made
//! once, put around the parts of each batch on the drawing queue, and read
//! back when the card has written them.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::frames::{Batch, Key, Sums};
use crate::host::{Host, HostList, host};

/// Slots of a block for a submission (a stamp ahead of each of up to 31
/// parts, and the end), and blocks of that size.
const BIG: usize = 32;
const BIGS: usize = 96;
/// Slots of a block for one call of ours (up to 3 parts, and the end).
const SMALL: usize = 4;
const SMALLS: usize = 128;
const BLOCKS: usize = BIGS + SMALLS;
const SLOTS: usize = BIG * BIGS + SMALL * SMALLS;

/// A batch whose stamps are not written this long after it was taken is
/// given up (never sent, or the card is far behind).
const GIVE_UP: Duration = Duration::from_secs(3);

/// The log's lines this often, with this many passes.
const LINE: Duration = Duration::from_secs(5);
const TOP: usize = 10;

/// What a batch behind a present, or behind a wait for the sends' copy
/// queue, stood behind.
const BEHIND_PRESENT: &str = "a present";
const BEHIND_COPIES: &str = "a wait for the sends' copy queue";

/// The first slot of block `b`, and its size.
fn block(b: usize) -> (usize, usize) {
    if b < BIGS {
        (b * BIG, BIG)
    } else {
        (BIG * BIGS + (b - BIGS) * SMALL, SMALL)
    }
}

/// What `VICTORY_GPU_TIMELINE` asks for, read once.
struct Asked {
    /// The dump's file, its frames, and from when on.
    dump: Option<PathBuf>,
    frames: u64,
    at: Duration,
}

fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let value = std::env::var_os("VICTORY_GPU_TIMELINE")?;
            if value.is_empty() || value == "0" {
                return None;
            }
            let number = |name: &str, default: u64| {
                std::env::var(name)
                    .ok()
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(default)
            };
            Some(Asked {
                dump: (value != "1").then(|| PathBuf::from(value)),
                frames: number("VICTORY_GPU_TIMELINE_FRAMES", 8).clamp(1, 1000),
                at: Duration::from_secs(number("VICTORY_GPU_TIMELINE_AT", 60)),
            })
        })
        .as_ref()
}

fn on() -> bool {
    asked().is_some()
}

/// The lists and what they write into, made at the first batch.
struct Made {
    /// One a slot: a timestamp into it; the last slot's of a block also
    /// resolves the whole block into `back`.
    lists: Vec<ID3D12CommandList>,
    /// The pointer of each block's first list, with the block, sorted
    /// ([`sending`]).
    firsts: Vec<(usize, usize)>,
    /// By block: when the PC sent it (its `ExecuteCommandLists`, the PC's
    /// counter; 0: when it was taken).
    sent: Vec<AtomicU64>,
    /// The mapping of what the stamps are resolved into, a tick count a slot.
    back: usize,
    /// The drawing queue they are for.
    queue: ID3D12CommandQueue,
    /// The card's ticks a millisecond.
    per_ms: f64,
    /// Keeps it all, the list that wrote every slot first among it.
    _kept: (
        ID3D12CommandAllocator,
        ID3D12QueryHeap,
        ID3D12Resource,
        ID3D12GraphicsCommandList,
    ),
}

// SAFETY: free-threaded objects, and a mapping read and written at whole
// words, each slot by one side at a time.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

static MADE: OnceLock<Option<Made>> = OnceLock::new();

fn made() -> Option<&'static Made> {
    MADE.get_or_init(|| {
        let host = host()?;
        let started = Instant::now();
        match make(host) {
            Ok(made) => {
                tracing::info!(
                    slots = SLOTS,
                    ms = started.elapsed().as_millis() as u64,
                    "the card's timeline: its stamps are made (VICTORY_GPU_TIMELINE)"
                );
                Some(made)
            }
            Err(e) => {
                tracing::warn!(error = %e, "the card's timeline could not be made (VICTORY_GPU_TIMELINE)");
                None
            }
        }
    })
    .as_ref()
}

fn make(host: &Host) -> windows::core::Result<Made> {
    let device = &host.device;
    // SAFETY: plain object creation; the lists of the one allocator are
    // recorded one after the other; the mapping is of the buffer's size.
    unsafe {
        let mut heap: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: SLOTS as u32,
                NodeMask: 0,
            },
            &mut heap,
        )?;
        let heap = heap.ok_or_else(windows::core::Error::empty)?;
        let back = host
            .read_back_buffer(8 * SLOTS as u64)
            .ok_or_else(windows::core::Error::empty)?;
        let mut data = std::ptr::null_mut();
        back.Map(0, None, Some(&mut data))?;
        std::ptr::write_bytes(data.cast::<u8>(), 0, 8 * SLOTS);
        let allocator: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let new_list = || -> windows::core::Result<ID3D12GraphicsCommandList> {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
        };
        // Every slot written once first: a block's resolve then reads none
        // that was never written (those its batch left out hold old ticks).
        let prime = new_list()?;
        for slot in 0..SLOTS as u32 {
            prime.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, slot);
        }
        prime.Close()?;
        let mut lists = Vec::with_capacity(SLOTS);
        for b in 0..BLOCKS {
            let (first, size) = block(b);
            for slot in first..first + size {
                let list = new_list()?;
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, slot as u32);
                if slot == first + size - 1 {
                    list.ResolveQueryData(
                        &heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        first as u32,
                        size as u32,
                        &back,
                        8 * first as u64,
                    );
                }
                list.Close()?;
                lists.push(list.cast::<ID3D12CommandList>()?);
            }
        }
        let mut firsts: Vec<(usize, usize)> = (0..BLOCKS)
            .map(|b| (lists[block(b).0].as_raw() as usize, b))
            .collect();
        firsts.sort_unstable();
        // On the queue ahead of every batch: each is sent after this.
        host.queue.ExecuteCommandLists(&[Some(prime.cast()?)]);
        Ok(Made {
            lists,
            firsts,
            sent: (0..BLOCKS).map(|_| AtomicU64::new(0)).collect(),
            back: data as usize,
            queue: host.queue.clone(),
            per_ms: host.queue.GetTimestampFrequency()? as f64 / 1000.0,
            _kept: (allocator, heap, back, prime),
        })
    }
}

impl Made {
    /// The tick count in `slot`.
    fn at(&self, slot: usize) -> u64 {
        debug_assert!(slot < SLOTS);
        // SAFETY: inside the mapping; the card writes whole words.
        unsafe { (self.back as *const u64).add(slot).read_volatile() }
    }
}

/// A batch taken and not read yet.
struct Pending {
    block: usize,
    parts: Vec<Key>,
    kind: &'static str,
    behind: Option<&'static str>,
    /// The PC's counter when it was taken, and the frame (presents before it).
    taken: u64,
    frame: u64,
    since: Instant,
}

struct State {
    /// By block: taken and not read yet.
    held: Vec<bool>,
    /// The next big block and the next small one to take.
    next: [usize; 2],
    pending: VecDeque<Pending>,
    /// The frame being read, and its batches so far.
    frame: (u64, Vec<Batch>),
    /// The card's end of everything read so far.
    last: u64,
    sums: Sums,
    presents: u64,
    /// What the next batch stands behind on the queue.
    behind: Option<&'static str>,
    /// The card's clock against the PC's: a pair of readings, and the
    /// card's ticks a tick of the PC's.
    calibrated: Option<(u64, u64, f64)>,
    first_present: Option<Instant>,
    line_at: Option<Instant>,
    /// Frames dumped so far, and their text not written yet.
    dumped: u64,
    dumps: Vec<String>,
}

impl State {
    fn new() -> State {
        State {
            held: vec![false; BLOCKS],
            next: [0, 0],
            pending: VecDeque::new(),
            frame: (0, Vec::new()),
            last: 0,
            sums: Sums::default(),
            presents: 0,
            behind: None,
            calibrated: None,
            first_present: None,
            line_at: None,
            dumped: 0,
            dumps: Vec::new(),
        }
    }

    /// The PC's counter `pc` on the card's clock (0: not known).
    fn on_card(&mut self, made: &Made, pc: u64) -> u64 {
        if self.calibrated.is_none() {
            let (mut card, mut at) = (0, 0);
            let mut frequency = 0i64;
            // SAFETY: plain queries.
            let ok = unsafe {
                made.queue.GetClockCalibration(&mut card, &mut at).is_ok()
                    && windows_sys::Win32::System::Performance::QueryPerformanceFrequency(
                        &mut frequency,
                    ) != 0
            };
            if ok && frequency > 0 {
                self.calibrated = Some((card, at, made.per_ms * 1000.0 / frequency as f64));
            }
        }
        match self.calibrated {
            Some((card, at, rate)) => {
                (card as f64 + (pc as f64 - at as f64) * rate).max(0.0) as u64
            }
            None => 0,
        }
    }

    /// The batches the card has written the stamps of, oldest first, into
    /// their frames; a frame is added up when the first of the next is read.
    fn poll(&mut self, made: &Made) {
        while let Some(p) = self.pending.front() {
            let (first, size) = block(p.block);
            let end = made.at(first + size - 1);
            if end == 0 && p.since.elapsed() < GIVE_UP {
                break;
            }
            let Some(p) = self.pending.pop_front() else {
                break;
            };
            self.held[p.block] = false;
            if end == 0 {
                self.sums.lost += 1;
                continue;
            }
            let mut stamps: Vec<u64> = (first..first + p.parts.len())
                .map(|slot| made.at(slot))
                .collect();
            stamps.push(end);
            let sent = match made.sent[p.block].load(Ordering::Relaxed) {
                0 => p.taken,
                pc => pc,
            };
            let batch = Batch {
                kind: p.kind,
                behind: p.behind,
                sent: self.on_card(made, sent),
                stamps,
                parts: p.parts,
            };
            if p.frame != self.frame.0 && !self.frame.1.is_empty() {
                self.finish(made);
            }
            self.frame.0 = p.frame;
            self.frame.1.push(batch);
        }
    }

    /// Adds up the frame read.
    fn finish(&mut self, made: &Made) {
        let batches = std::mem::take(&mut self.frame.1);
        let dump = asked().is_some_and(|a| {
            a.dump.is_some()
                && self.dumped < a.frames
                && self.first_present.is_some_and(|t| t.elapsed() >= a.at)
        });
        if let Some(text) = self.sums.frame(
            &mut self.last,
            batches,
            dump.then_some((self.frame.0, made.per_ms)),
        ) {
            self.dumped += 1;
            self.dumps.push(text);
        }
    }

    /// Takes a block for a batch of `parts`, sent by `kind`.
    fn take(
        &mut self,
        made: &Made,
        kind: &'static str,
        mut parts: Vec<Key>,
        big: bool,
    ) -> Option<Taken> {
        self.poll(made);
        let (class, count, base) = if big { (0, BIGS, 0) } else { (1, SMALLS, BIGS) };
        let b = base + self.next[class];
        if self.held[b] {
            self.sums.skipped += 1;
            return None;
        }
        self.held[b] = true;
        self.next[class] = (self.next[class] + 1) % count;
        let (first, size) = block(b);
        // The parts past the block's room go with the last one it has.
        if parts.len() > size - 1 {
            parts.truncate(size - 1);
            parts[size - 2] = Key::Title(Arc::from("several lists past the stamps' room"));
        }
        let end = first + size - 1;
        // SAFETY: inside the mapping; the block's last resolve was read.
        unsafe { (made.back as *mut u64).add(end).write_volatile(0) };
        made.sent[b].store(0, Ordering::Relaxed);
        let taken = Taken {
            first,
            end,
            parts: parts.len(),
        };
        self.pending.push_back(Pending {
            block: b,
            parts,
            kind,
            behind: self.behind.take(),
            taken: crate::timeline::ticks(),
            frame: self.presents,
            since: Instant::now(),
        });
        Some(taken)
    }
}

/// A block taken for a batch: its first slot, its end's, and the parts
/// stamped.
struct Taken {
    first: usize,
    end: usize,
    parts: usize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(state.get_or_insert_with(State::new))
}

thread_local! {
    /// What this thread's submissions of host lists are, when they are ours
    /// ([`ours`]).
    static OURS: Cell<Option<&'static str>> = const { Cell::new(None) };
}

/// While it lives, this thread's submissions of host lists are ours, of
/// `kind` (not the title's).
#[must_use]
pub(in crate::host) struct Ours(Option<&'static str>);

pub(in crate::host) fn ours(kind: &'static str) -> Ours {
    Ours(OURS.replace(Some(kind)))
}

impl Drop for Ours {
    fn drop(&mut self) {
        OURS.set(self.0);
    }
}

/// The first pipeline each host list binds, by list, since its reset: by its
/// command list, as a title list's host side moves when it is submitted
/// (into `list::Detached`), and with it its address.
static FIRST: Mutex<Option<HashMap<usize, Arc<str>>>> = Mutex::new(None);

/// `list`, reset or new, binds its first pipeline, `name`.
pub(in crate::host) fn first(list: &HostList, name: &str) {
    if !on() {
        return;
    }
    let name: Arc<str> = Arc::from(name.chars().take(120).collect::<String>());
    FIRST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(list.list.as_raw() as usize, name);
}

fn first_of(list: &HostList) -> Key {
    let first = FIRST
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|firsts| firsts.get(&(list.list.as_raw() as usize)).cloned());
    Key::Title(first.unwrap_or_else(|| Arc::from("none bound")))
}

/// A submission's lists about to be sent: `firsts` are where each of
/// `runs` (the card steps' list first, if `own`) begins in `lists`, and the
/// compare stands at `compare_at`. A stamp goes ahead of each run and of the
/// compare, and the end behind them all; `firsts` are moved with them, and
/// the compare's new place is returned.
pub(in crate::host) fn around(
    host: &Host,
    lists: &mut Vec<Option<ID3D12CommandList>>,
    firsts: &mut [usize],
    compare_at: Option<usize>,
    runs: &[&HostList],
    own: bool,
) -> Option<usize> {
    if !on() || lists.is_empty() || !crate::host::host().is_some_and(|h| std::ptr::eq(h, host)) {
        return compare_at;
    }
    let Some(made) = made() else {
        return compare_at;
    };
    let label = OURS.get();
    let mut cuts: Vec<(usize, Key)> = firsts
        .iter()
        .zip(runs)
        .enumerate()
        .map(|(k, (&at, list))| {
            let key = match label {
                _ if own && k == 0 => Key::Ours("card steps (fills and copies on the card)"),
                Some(label) => Key::Ours(label),
                None => first_of(list),
            };
            (at, key)
        })
        .collect();
    if let Some(at) = compare_at {
        cuts.push((at, Key::Ours("the compare of copies in the card's memory")));
    }
    cuts.sort_by_key(|c| c.0);
    cuts.dedup_by_key(|c| c.0);
    cuts.retain(|c| c.0 < lists.len());
    let parts = cuts.iter().map(|c| c.1.clone()).collect();
    let Some(taken) =
        with_state(|s| s.take(made, label.unwrap_or("title submissions"), parts, true))
    else {
        return compare_at;
    };
    let stamped: Vec<usize> = cuts[..taken.parts].iter().map(|c| c.0).collect();
    *lists = put_stamps(
        std::mem::take(lists),
        &stamped,
        |j| Some(made.lists[taken.first + j].clone()),
        Some(made.lists[taken.end].clone()),
    );
    for first in firsts.iter_mut() {
        *first = moved(&stamped, *first);
    }
    compare_at.map(|at| moved(&stamped, at))
}

/// `old` with `stamp(j)` ahead of the item at each place `stamped[j]`
/// (ascending), and `end` behind them all.
fn put_stamps<T>(old: Vec<T>, stamped: &[usize], stamp: impl Fn(usize) -> T, end: T) -> Vec<T> {
    let mut out = Vec::with_capacity(old.len() + stamped.len() + 1);
    let mut next = 0;
    for (i, item) in old.into_iter().enumerate() {
        if stamped.get(next) == Some(&i) {
            out.push(stamp(next));
            next += 1;
        }
        out.push(item);
    }
    out.push(end);
    out
}

/// Where the item at `at` of [`put_stamps`]' `old` is in what it made, or
/// the stamp ahead of it if it has one: a run's or the compare's place then
/// names the stamp that begins it.
fn moved(stamped: &[usize], at: usize) -> usize {
    at + stamped.iter().filter(|&&s| s < at).count()
}

/// `lists`, about to go to `queue` as one call of ours of `kind`, with a
/// stamp ahead and one behind, if the timeline records and `queue` is the
/// host's drawing queue.
pub(super) fn single(
    queue: &ID3D12CommandQueue,
    kind: &'static str,
    lists: &[Option<ID3D12CommandList>],
) -> Option<Vec<Option<ID3D12CommandList>>> {
    if !on() {
        return None;
    }
    let made = made()?;
    if made.queue.as_raw() != queue.as_raw() {
        return None;
    }
    let taken = with_state(|s| s.take(made, kind, vec![Key::Ours(kind)], false))?;
    let mut with = Vec::with_capacity(lists.len() + 2);
    with.push(Some(made.lists[taken.first].clone()));
    with.extend_from_slice(lists);
    with.push(Some(made.lists[taken.end].clone()));
    Some(with)
}

/// The send thread (or the submitting thread) is about to put a
/// submission's `calls` on the queue: when, for its batch.
pub(in crate::host) fn sending(calls: &[Vec<Option<ID3D12CommandList>>]) {
    if !on() {
        return;
    }
    let (Some(made), Some(call)) = (MADE.get().and_then(Option::as_ref), calls.first()) else {
        return;
    };
    // (The whole-run timeline's and the card spans' lists may go first.)
    for list in call.iter().take(3).flatten() {
        let raw = list.as_raw() as usize;
        if let Ok(i) = made.firsts.binary_search_by_key(&raw, |f| f.0) {
            made.sent[made.firsts[i].1].store(crate::timeline::ticks(), Ordering::Relaxed);
            return;
        }
    }
}

/// The next batch on the drawing queue stands behind a wait for the sends'
/// copy queue.
pub(in crate::host) fn queue_waited() {
    if on() {
        with_state(|s| s.behind = Some(BEHIND_COPIES));
    }
}

/// A present was made (or handed to the send thread): the next batch stands
/// behind it, and a frame ends. The stamps written are read; every
/// [`LINE`] the log has the sums, and the dump's frames are written.
pub(in crate::host) fn presented() {
    let Some(asked) = asked() else {
        return;
    };
    let made = MADE.get().and_then(Option::as_ref);
    let (lines, dumps, dumped) = with_state(|s| {
        s.presents += 1;
        s.behind = Some(BEHIND_PRESENT);
        s.first_present.get_or_insert_with(Instant::now);
        let Some(made) = made else {
            return (Vec::new(), Vec::new(), 0);
        };
        s.poll(made);
        let since = *s.line_at.get_or_insert_with(Instant::now);
        let lines = if since.elapsed() >= LINE {
            s.line_at = Some(Instant::now());
            // The clocks read again for the next lines' frames.
            s.calibrated = None;
            std::mem::take(&mut s.sums).lines(made.per_ms, TOP)
        } else {
            Vec::new()
        };
        (lines, std::mem::take(&mut s.dumps), s.dumped)
    });
    if !lines.is_empty() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            let awake = std::env::var("VICTORY_CARD_AWAKE").is_ok_and(|v| v == "1" || v == "turns");
            tracing::info!(
                "the card's own timeline counts the drawing queue's work alone; the keep-awake spinner \
                 (VICTORY_CARD_AWAKE, {}) runs on a compute queue of its own and is not in it, and keeps the \
                 system's GPU utilisation near 100 % whenever it runs",
                if awake { "on" } else { "off" }
            );
        }
        for line in lines {
            tracing::info!("{line}");
        }
    }
    if let (false, Some(path)) = (dumps.is_empty(), asked.dump.as_ref()) {
        write_dump(
            path,
            &dumps,
            dumped == dumps.len() as u64,
            dumped >= asked.frames,
        );
    }
}

/// Appends `frames` to the dump at `path`, after a head if they are the
/// first; says where it is once the last is written.
fn write_dump(path: &std::path::Path, frames: &[String], first: bool, last: bool) {
    use std::io::Write;
    let file = if first {
        std::fs::File::create(path)
    } else {
        std::fs::OpenOptions::new().append(true).open(path)
    };
    let written = file.and_then(|mut file| {
        if first {
            writeln!(
                file,
                "The card's own timeline (VICTORY_GPU_TIMELINE): each batch on the drawing queue, from the stamp ahead of it \
                 to the one behind it, with what sent it and when; under it each part (a title list with our prelude, by \
                 the first pipeline it binds, or work of ours) from its stamp to the next.\n"
            )?;
        }
        for frame in frames {
            file.write_all(frame.as_bytes())?;
        }
        Ok(())
    });
    match written {
        Err(e) => {
            tracing::warn!(error = %e, path = %path.display(), "the card's timeline could not be written")
        }
        Ok(()) if last => {
            tracing::info!(path = %path.display(), "the card's timeline of some frames is written")
        }
        Ok(()) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A prelude and its list, a list without one, the compare: a stamp
    /// ahead of each run and of the compare, the end behind; the runs' and
    /// the compare's places name their stamps, so the calls cut there begin
    /// with them.
    #[test]
    fn stamps_go_ahead_of_each_run_and_the_end_behind() {
        let old = vec!["p0", "l0", "l1", "c"];
        let stamped = [0, 2, 3];
        let new = put_stamps(old, &stamped, |j| ["s0", "s1", "s2"][j], "end");
        assert_eq!(new, ["s0", "p0", "l0", "s1", "l1", "s2", "c", "end"]);
        let places: Vec<usize> = [0, 2, 3].iter().map(|&at| moved(&stamped, at)).collect();
        assert_eq!(places, [0, 3, 5]);
        assert_eq!(&new[places[1]..places[2]], ["s1", "l1"]);
        // Runs past the stamps' room keep their places among the others.
        let new = put_stamps(vec![1, 2, 3, 4], &[0, 1], |j| 10 + j as i32, 99);
        assert_eq!(new, [10, 1, 11, 2, 3, 4, 99]);
        assert_eq!(moved(&[0, 1], 3), 5);
    }

    #[test]
    fn blocks_lie_one_after_the_other() {
        let mut next = 0;
        for b in 0..BLOCKS {
            let (first, size) = block(b);
            assert_eq!(first, next);
            assert!(size >= 2);
            next = first + size;
        }
        assert_eq!(next, SLOTS);
    }
}
