//! Replays, without the title, the allocations of two hot paths of crates/victory-gpu: a host list's
//! recording and reset (`Deferred`, `VICTORY_DEFERRED_ROOM`) and a submission's own lists (`Host::submit`,
//! `bury`, `join_ranges`, `release_held`, a flush's asking ranges: `VICTORY_SUBMIT_ROOM`), made anew, kept, or kept as
//! `VICTORY_DEFERRED_ROOM=adapt` does, with the process heap or mimalloc (`VICTORY_ALLOCATOR=mimalloc`, as the runtime); then the case
//! that slowed a run in the title: about 4,400 blocks of about 52 KB freed once, and the rounds after it.
//! `cargo run --release`: each of the eight ways, three times, each in a process of its own (README.md).

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::hint::black_box;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::time::Instant;

static CHOICE: AtomicU8 = AtomicU8::new(0);
/// Allocations and reallocations; then the nanoseconds recording, resetting and submitting took; then the
/// times the steps of the frame's big list (4,400 steps) grew while it recorded.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

unsafe extern "C" {
    fn getenv(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
}

/// mimalloc with `VICTORY_ALLOCATOR=mimalloc`, read at the first allocation without allocating.
fn mi() -> bool {
    match CHOICE.load(Relaxed) {
        0 => {
            // SAFETY: a NUL-terminated name, a NUL-terminated value; nothing here sets the environment.
            let v = unsafe { getenv(c"VICTORY_ALLOCATOR".as_ptr()) };
            let m = !v.is_null() && unsafe { std::ffi::CStr::from_ptr(v) }.to_bytes().eq_ignore_ascii_case(b"mimalloc");
            CHOICE.store(if m { 2 } else { 1 }, Relaxed);
            m
        }
        c => c == 2,
    }
}

struct Heap;
// SAFETY: every call goes to one allocator for the whole process, the arguments unchanged.
#[rustfmt::skip]
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        COUNTS[0].fetch_add(1, Relaxed);
        unsafe { if mi() { mimalloc::MiMalloc.alloc(l) } else { System.alloc(l) } }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { unsafe { if mi() { mimalloc::MiMalloc.dealloc(p, l) } else { System.dealloc(p, l) } } }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        COUNTS[0].fetch_add(1, Relaxed);
        unsafe { if mi() { mimalloc::MiMalloc.realloc(p, l, n) } else { System.realloc(p, l, n) } }
    }
}
#[global_allocator]
static HEAP: Heap = Heap;

/// A cheap hash of addresses, as the runtime's `AddressHash`.
#[derive(Default)]
struct AddressHash(u64);
#[rustfmt::skip]
impl Hasher for AddressHash {
    fn finish(&self) -> u64 { self.0 }
    fn write(&mut self, bytes: &[u8]) { bytes.iter().for_each(|&b| self.write_usize(b as usize)) }
    fn write_usize(&mut self, n: usize) { self.0 = (self.0.rotate_left(5) ^ n as u64).wrapping_mul(0x517c_c1b7_2722_0a95) }
}
type Set<K> = HashSet<K, BuildHasherDefault<AddressHash>>;

/// How a reset keeps its tables' room: made anew; 1,024 entries a table (`VICTORY_DEFERRED_ROOM=1`); what the
/// list's last four recordings needed (`=adapt`); and `adapt` with each title list given an idle list whose
/// room fits its last recording (`crate::list` `fresh_list_for`, which the runtime does with `adapt`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Anew,
    Room,
    Adapt,
    Fit,
}

/// A copy of room.rs `Fit::noted` / `Fit::left`, `grant` and `best_fit` (crates/victory-gpu/src/host/room.rs).
#[derive(Clone, Copy, Default)]
struct Fit {
    needs: [u32; 4],
    next: u8,
    had: u32,
}
impl Fit {
    fn noted(&mut self, entries: usize, room: usize) -> usize {
        let grown = if room > self.had as usize { room / 2 + 1 } else { 0 };
        self.needs[self.next as usize % 4] = entries.max(grown) as u32;
        self.next = (self.next + 1) % 4;
        let most = *self.needs.iter().max().unwrap() as usize;
        most + most / 8
    }
}
fn grant(want: usize, bytes: usize, list_left: &mut u64, all_left: u64) -> usize {
    let bytes = bytes.max(1) as u64;
    let keep = want.min((*list_left / bytes) as usize).min((all_left / bytes) as usize);
    *list_left -= keep as u64 * bytes;
    keep
}
fn best_fit(rooms: impl Iterator<Item = usize>, wanted: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (at, room) in rooms.enumerate() {
        if room >= wanted && best.is_none_or(|(_, least)| room <= least) {
            best = Some((at, room));
        }
    }
    best.map(|(at, _)| at)
}
/// The runtime's budgets with `adapt`: 1 MiB a list, 64 MiB for all; and the bytes kept now against the second.
const LIST_BUDGET: u64 = 1 << 20;
const ALL_BUDGET: u64 = 64 << 20;
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);

/// A table emptied by a reset, as room.rs `Emptied`.
trait Table {
    fn empty(&mut self, room: usize);
    fn entries(&self) -> usize;
    fn room(&self) -> usize;
    fn entry_bytes(&self) -> usize;
}
#[rustfmt::skip]
impl<T> Table for Vec<T> {
    fn empty(&mut self, room: usize) { self.clear(); self.shrink_to(room) }
    fn entries(&self) -> usize { self.len() }
    fn room(&self) -> usize { self.capacity() }
    fn entry_bytes(&self) -> usize { size_of::<T>() }
}
#[rustfmt::skip]
impl<K: Eq + std::hash::Hash> Table for Set<K> {
    fn empty(&mut self, room: usize) { self.clear(); self.shrink_to(room) }
    fn entries(&self) -> usize { self.len() }
    fn room(&self) -> usize { self.capacity() }
    fn entry_bytes(&self) -> usize { (size_of::<K>() + 1) * 8 / 7 }
}
#[rustfmt::skip]
impl<K: Eq + std::hash::Hash, V> Table for HashMap<K, V, BuildHasherDefault<AddressHash>> {
    fn empty(&mut self, room: usize) { self.clear(); self.shrink_to(room) }
    fn entries(&self) -> usize { self.len() }
    fn room(&self) -> usize { self.capacity() }
    fn entry_bytes(&self) -> usize { (size_of::<(K, V)>() + 1) * 8 / 7 }
}

/// What a host list keeps for its submission: host.rs `Deferred`'s busiest tables (a step is 56 bytes).
#[derive(Default)]
struct Deferred {
    copies: Vec<[u64; 7]>,
    refreshed: Set<(usize, usize, usize)>,
    gpu_written: Set<(usize, usize, usize)>,
    filled: HashMap<(usize, usize), u64, BuildHasherDefault<AddressHash>>,
    textures: Set<usize>,
    kept: Vec<usize>,
    kept_by: Set<usize>,
    /// With `adapt`: each table's needs (room.rs `Fits`), and the bytes it holds against `ALL_BUDGET`.
    fits: [Fit; 7],
    charged: u64,
}

impl Deferred {
    /// A recording of `n` steps, on a thread of the title's (`defer_refresh` and its siblings).
    fn record(&mut self, n: usize, seed: usize) {
        let mut grew = 0;
        for i in 0..n {
            let room = self.copies.capacity();
            self.copies.push([i as u64; 7]);
            grew += u64::from(self.copies.capacity() != room);
            self.refreshed.insert((seed, i << 6, 64));
            if i % 4 == 0 {
                self.gpu_written.insert((seed, i << 8, 256));
                self.filled.insert((seed, i), i as u64);
            }
            if i % 8 == 0 {
                self.textures.insert(seed ^ i << 12);
                self.kept.push(i);
                self.kept_by.insert(i);
            }
        }
        if n >= 4000 {
            COUNTS[4].fetch_add(grew, Relaxed);
        }
    }
    /// A reset, on the reaper thread: made anew, emptied keeping room for 1,024 entries a table, or (`adapt`)
    /// for what each table needed in the list's last four recordings, within the budgets.
    fn reset(&mut self, mode: Mode) {
        match mode {
            Mode::Anew => return *self = Deferred::default(),
            Mode::Room => {
                macro_rules! empty { ($($t:ident),*) => { $( self.$t.clear(); self.$t.shrink_to(1024); )* } }
                empty!(copies, refreshed, gpu_written, filled, textures, kept, kept_by);
                return;
            }
            Mode::Adapt | Mode::Fit => {}
        }
        KEPT_BYTES.fetch_sub(std::mem::take(&mut self.charged), Relaxed);
        let mut list_left = LIST_BUDGET;
        let Deferred { copies, refreshed, gpu_written, filled, textures, kept, kept_by, fits, charged } = self;
        let tables: [&mut dyn Table; 7] = [copies, refreshed, gpu_written, filled, textures, kept, kept_by];
        for (table, fit) in tables.into_iter().zip(fits.iter_mut()) {
            let want = fit.noted(table.entries(), table.room());
            let all_left = ALL_BUDGET.saturating_sub(KEPT_BYTES.load(Relaxed));
            table.empty(grant(want, table.entry_bytes(), &mut list_left, all_left));
            fit.had = table.room() as u32;
            let held = (table.room() * table.entry_bytes()) as u64;
            *charged += held;
            KEPT_BYTES.fetch_add(held, Relaxed);
        }
    }

    /// The steps it kept room for (room.rs `Fits::steps_room`).
    fn steps_room(&self) -> usize {
        self.copies.capacity()
    }

    /// The bytes of room its tables hold.
    fn room_bytes(&self) -> usize {
        let tables: [&dyn Table; 7] = [&self.copies, &self.refreshed, &self.gpu_written, &self.filled, &self.textures, &self.kept, &self.kept_by];
        tables.iter().map(|t| t.room() * t.entry_bytes()).sum()
    }
}

/// `ranges` sorted and joined: into a new list (as `join_ranges` did), or in place.
fn join(ranges: &mut Vec<(usize, usize)>, room: bool) {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(if room { 0 } else { ranges.len() });
    let mut kept = 0;
    for i in 0..ranges.len() {
        let (from, to) = ranges[i];
        let last = if room { &mut ranges[..kept] } else { &mut out[..] }.last_mut();
        match last {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ if room => (ranges[kept], kept) = ((from, to), kept + 1),
            _ => out.push((from, to)),
        }
    }
    match room {
        true => ranges.truncate(kept),
        false => *ranges = out,
    }
}

/// What a submission's own paths allocate (sizes from the audit): `spare` holds the kept lists.
fn submit(room: bool, spare: &mut [Vec<(usize, usize)>; 4], retired: &mut VecDeque<(u64, [u64; 2])>, n: u64) {
    let take = |v: &mut Vec<(usize, usize)>| if room { std::mem::take(v) } else { Vec::new() };
    let give = |v: &mut Vec<(usize, usize)>, mut l: Vec<(usize, usize)>| (l.clear(), *v = l).1;
    let (mut lists, mut air) = (take(&mut spare[0]), take(&mut spare[1]));
    lists.extend((0..8).map(|i| (i, i))); // the lists for the card (two a run, four runs), where runs begin
    air.extend((0..64).map(|i| (i << 16, (i << 16) + 4096))); // `line().written.clone()`
    let per_list: Vec<Vec<(usize, u64, usize)>> = (0..4).map(|i| vec![(i, 1, 8); 3]).collect();
    let writes: Vec<(usize, u64, usize)> = if room {
        per_list.iter().fold(Vec::new(), |mut all, w| (all.extend_from_slice(w), all).1)
    } else {
        per_list.iter().flat_map(|w| w.clone()).collect()
    };
    for shadow in 0..8 {
        // relay_hand_back's spans per copy (join_ranges), as the line's `written` and `narrow`
        let mut spans = take(&mut spare[2]);
        spans.extend((0..25).map(|i| (((shadow * 97 + i * 31) % 400) << 8, (((shadow * 97 + i * 31) % 400) << 8) + 700)));
        join(&mut spans, room);
        black_box(&spans);
        give(&mut spare[2], spans);
    }
    for _ in 0..3 {
        // a flush's ranges for the asking ahead, and release_held's look at the waiting queues
        let mut asked = take(&mut spare[3]);
        asked.extend((0..100).map(|i| (i << 12, (i << 12) + 512)));
        black_box((&asked, (!room).then(|| vec![0usize; 4])));
        give(&mut spare[3], asked);
    }
    retired.extend((0..20).map(|i| (n, [i; 2]))); // bury: drained, then the numbers dropped
    let objects: Vec<[u64; 2]> = match room {
        true => retired.drain(..).map(|(_, r)| r).collect(),
        false => retired.drain(..).collect::<Vec<_>>().into_iter().map(|(_, r)| r).collect(),
    };
    black_box((&lists, &air, &writes, &objects));
    give(&mut spare[0], lists);
    give(&mut spare[1], air);
}

/// Nanoseconds of `work` added to `COUNTS[at]`.
fn timed(at: usize, work: impl FnOnce()) {
    let began = Instant::now();
    work();
    COUNTS[at].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
}

fn run(mode: Mode) {
    // The submissions' paths keep their room in every mode but `anew` (`VICTORY_SUBMIT_ROOM` beside it).
    let room = mode != Mode::Anew;
    // `HEAP_CHURN_POOL=lifo`: idle lists taken newest first, as crate::list's pool does; else oldest first.
    let lifo = std::env::var("HEAP_CHURN_POOL").is_ok_and(|v| v == "lifo");
    // `HEAP_CHURN_LOOK=<n>`: the idle lists `fit` looks at (crate::list `FIT_LOOK`, 128).
    let fit_look: usize = std::env::var("HEAP_CHURN_LOOK").ok().and_then(|v| v.parse().ok()).unwrap_or(128);
    // Four of the title's recording threads and one reaper; lists pooled and taken in turn.
    let (back_tx, back_rx) = channel::<Deferred>();
    let (reaper, rx) = channel::<Deferred>();
    std::thread::spawn(move || rx.into_iter().for_each(|mut d| (timed(2, || d.reset(mode)), back_tx.send(d).unwrap()).1));
    let recorders: Vec<Sender<(Deferred, usize, usize)>> = (0..4)
        .map(|_| {
            let (tx, rx) = channel::<(Deferred, usize, usize)>();
            let reaper = reaper.clone();
            std::thread::spawn(move || rx.into_iter().for_each(|(mut d, n, s)| (timed(1, || d.record(n, s)), reaper.send(d).unwrap()).1));
            tx
        })
        .collect();
    let mut pool: VecDeque<Deferred> = (0..128).map(|_| Deferred::default()).collect();
    // A frame's lists: the heap's buffer views (about 4,400 steps), a dozen big ones, 90 small.
    let sizes: Vec<usize> = [4400].into_iter().chain([400; 12]).chain([40; 90]).collect();
    let (mut spare, mut retired) = (Default::default(), VecDeque::new());
    let mut phase = |from: u64| {
        let was: Vec<u64> = COUNTS.iter().map(|c| c.load(Relaxed)).collect();
        for n in from..from + 200 {
            for (i, &size) in sizes.iter().enumerate() {
                // With `fit`: of the lists taken next, the least room that holds this title list's last
                // recording (the same size each round), as crate::list `fresh_list_for`.
                let look = pool.len().min(fit_look);
                let from = if lifo { pool.len() - look } else { 0 };
                let fit = (mode == Mode::Fit).then(|| best_fit(pool.range(from..from + look).map(Deferred::steps_room), size)).flatten();
                let d = match fit {
                    Some(at) => pool.remove(from + at),
                    None if lifo => pool.pop_back(),
                    None => pool.pop_front(),
                };
                recorders[i % 4].send((d.unwrap(), size, i + n as usize)).unwrap();
            }
            timed(3, || (0..28).for_each(|s| submit(room, &mut spare, &mut retired, n * 28 + s)));
            pool.extend(back_rx.iter().take(sizes.len()));
        }
        let d: Vec<f64> = COUNTS.iter().zip(was).map(|(c, w)| (c.load(Relaxed) - w) as f64 / 200.0).collect();
        let kept = pool.iter().map(Deferred::room_bytes).sum::<usize>() as f64 / (1 << 20) as f64;
        format!(
            "{:5.0} allocations, big list grew {:3.1}, record {:4.0} us, reset {:4.0} us, submit {:4.0} us, room {kept:5.1} MB",
            d[0],
            d[4],
            d[1] / 1e3,
            d[2] / 1e3,
            d[3] / 1e3
        )
    };
    phase(0); // warm: the pool's lists reach their sizes
    let before = phase(1000);
    // The fragmentation case: about 4,400 blocks of about 52 KB freed, small blocks left between them.
    let mut big = Vec::with_capacity(4400);
    let small: Vec<Vec<u8>> = (0..4400).map(|i| (big.push(vec![1u8; (48 + i % 9) << 10]), vec![0u8; 64 + i % 200]).1).collect();
    drop(big);
    let after = phase(2000);
    black_box(small);
    let name = match mode {
        Mode::Anew => "anew ",
        Mode::Room => "room ",
        Mode::Adapt => "adapt",
        Mode::Fit => "fit  ",
    };
    let way = format!("{} {name}", if mi() { "mimalloc" } else { "system  " });
    println!("{way} a round: {before} | after the free: {after}");
}

fn main() {
    let modes = [("anew", Mode::Anew), ("room", Mode::Room), ("adapt", Mode::Adapt), ("fit", Mode::Fit)];
    match std::env::args().nth(1).and_then(|a| modes.iter().find(|m| m.0 == a)) {
        Some(&(_, mode)) => run(mode),
        _ => {
            let me = std::env::current_exe().unwrap();
            let names = modes.map(|m| m.0);
            for (heap, mode, _) in ["system", "mimalloc"].iter().flat_map(|h| names.map(|m| (h, m))).flat_map(|(h, m)| [(h, m, 0), (h, m, 1), (h, m, 2)]) {
                assert!(std::process::Command::new(&me).arg(mode).env("VICTORY_ALLOCATOR", heap).status().unwrap().success());
            }
        }
    }
}
