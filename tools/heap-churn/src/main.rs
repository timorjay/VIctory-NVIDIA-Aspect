//! Replays, without the title, the allocations of two hot paths of crates/victory-gpu: a host list's
//! recording and reset (`Deferred`, `VICTORY_DEFERRED_ROOM`) and a submission's own lists (`Host::submit`,
//! `bury`, `join_ranges`, `release_held`, a flush's asking ranges: `VICTORY_SUBMIT_ROOM`), made anew or
//! kept, with the process heap or mimalloc (`VICTORY_ALLOCATOR=mimalloc`, as the runtime); then the case
//! that slowed a run in the title: about 4,400 blocks of about 52 KB freed once, and the rounds after it.
//! `cargo run --release`: each of the four ways, three times, each in a process of its own.

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::hint::black_box;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::time::Instant;

static CHOICE: AtomicU8 = AtomicU8::new(0);
/// Allocations and reallocations; then the nanoseconds recording, resetting and submitting took.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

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
}

impl Deferred {
    /// A recording of `n` steps, on a thread of the title's (`defer_refresh` and its siblings).
    fn record(&mut self, n: usize, seed: usize) {
        for i in 0..n {
            self.copies.push([i as u64; 7]);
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
    }
    /// A reset, on the reaper thread: made anew, or emptied keeping room for 1,024 entries a table.
    fn reset(&mut self, room: bool) {
        if !room {
            return *self = Deferred::default();
        }
        macro_rules! empty { ($($t:ident),*) => { $( self.$t.clear(); self.$t.shrink_to(1024); )* } }
        empty!(copies, refreshed, gpu_written, filled, textures, kept, kept_by);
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

fn run(room: bool) {
    // Four of the title's recording threads and one reaper; lists pooled and taken in turn.
    let (back_tx, back_rx) = channel::<Deferred>();
    let (reaper, rx) = channel::<Deferred>();
    std::thread::spawn(move || rx.into_iter().for_each(|mut d| (timed(2, || d.reset(room)), back_tx.send(d).unwrap()).1));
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
                recorders[i % 4].send((pool.pop_front().unwrap(), size, i + n as usize)).unwrap();
            }
            timed(3, || (0..28).for_each(|s| submit(room, &mut spare, &mut retired, n * 28 + s)));
            pool.extend(back_rx.iter().take(sizes.len()));
        }
        let d: Vec<f64> = COUNTS.iter().zip(was).map(|(c, w)| (c.load(Relaxed) - w) as f64 / 200.0).collect();
        format!("{:5.0} allocations, record {:4.0} us, reset {:4.0} us, submit {:4.0} us", d[0], d[1] / 1e3, d[2] / 1e3, d[3] / 1e3)
    };
    phase(0); // warm: the pool's lists reach their sizes
    let before = phase(1000);
    // The fragmentation case: about 4,400 blocks of about 52 KB freed, small blocks left between them.
    let mut big = Vec::with_capacity(4400);
    let small: Vec<Vec<u8>> = (0..4400).map(|i| (big.push(vec![1u8; (48 + i % 9) << 10]), vec![0u8; 64 + i % 200]).1).collect();
    drop(big);
    let after = phase(2000);
    black_box(small);
    let way = format!("{} {}", if mi() { "mimalloc" } else { "system  " }, if room { "room" } else { "anew" });
    println!("{way} a round: {before} | after the free: {after}");
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some(mode @ ("anew" | "room")) => run(mode == "room"),
        _ => {
            let me = std::env::current_exe().unwrap();
            for (heap, mode, _) in ["system", "mimalloc"].iter().flat_map(|h| ["anew", "room"].map(|m| (h, m))).flat_map(|(h, m)| [(h, m, 0), (h, m, 1), (h, m, 2)]) {
                assert!(std::process::Command::new(&me).arg(mode).env("VICTORY_ALLOCATOR", heap).status().unwrap().success());
            }
        }
    }
}
