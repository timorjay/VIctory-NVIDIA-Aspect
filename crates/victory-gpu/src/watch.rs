//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`victory-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `VICTORY_VIEW_GUARD=0`: each address for itself, as
//! before.

use std::collections::BTreeMap;
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`VICTORY_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
fn parts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PAGE_PARTS").is_none_or(|v| v != "0"))
}

impl Journal {
    /// Page `page` was found written by asking `now`: the parts in `parts`
    /// (a bit each). The asking that found it written before (0: none).
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        crate::shadow::checks::noted(page);
        let before = self.written.insert(page, now).unwrap_or(0);
        if parts == WHOLE || !parts_on() {
            self.parts.remove(&page);
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = now;
            }
        }
        before
    }

    /// The parts of `page` written by an asking after `taken`.
    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    let j = journal();
    pages.iter().map(|&(page, taken)| j.parts_since(page, taken)).collect()
}

/// Numbers the askings; 0 is "never". Counted up with the journal held
/// (shared will do: what notes an answer holds it alone).
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_asking() -> u64 {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<BTreeMap<usize, u64>>,
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::default(),
    })
}

/// Whether a submission's refreshes that copy nothing are told so cheaply
/// (`VICTORY_REFRESH_SKIP=0`: as before; on by default, as nothing it
/// decides differs):
/// - whether a range lies in one the submission's asking holds ([`Ahead`]) is
///   found by a binary search, not by a walk over all of them, and the
///   ranges [`ask_rest`] adds are looked up by their first page ([`Added`]);
/// - [`ask_ahead`] sees the submission's standing asking before it gathers
///   and sorts the flush's pieces.
///
/// What it was (RTX 4090 runs r46-r48, walking through the crowded common
/// room): 7-10 ms a frame of the submitting thread in 40-50 flushes of
/// 7,000-11,000 refreshes, 90 % of them copying nothing. Each look at one of
/// those (`Shadow::nothing_new`) walked the submission's asked ranges, one
/// for every copy that lies alone ([`ask_rest`]), as did every [`writes`] of
/// the others and [`ask_rest`] itself for each range (thousands squared).
///
/// The answers are the same: the binary search finds a range that holds the
/// one asked about exactly when the walk did (see the test
/// `a_range_is_held_exactly_when_the_walk_finds_it`).
pub(crate) fn refresh_skip() -> bool {
    #[cfg(test)]
    match SKIP_IN_TEST.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    // Read here: the cheap telling of refreshes that copy nothing.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REFRESH_SKIP").is_none_or(|v| v != "0"))
}

/// [`refresh_skip`] in tests: 0 as the environment says, 1 off, 2 on (for
/// all threads: both ways answer the same).
#[cfg(test)]
pub(crate) static SKIP_IN_TEST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The page ranges a submission's asking holds ([`Journal::ahead`]), and,
/// with [`refresh_skip`], the same sorted by their first page, each with the
/// furthest end of it and all before it: one of them holds `[first, last)`
/// if the furthest end of those that begin at or before `first` is `last` or
/// further.
struct Ahead {
    ranges: Vec<(usize, usize)>,
    sorted: Vec<(usize, usize)>,
}

impl Ahead {
    const fn new() -> Ahead {
        Ahead { ranges: Vec::new(), sorted: Vec::new() }
    }

    fn set(&mut self, ranges: Vec<(usize, usize)>) {
        ahead_moved();
        self.ranges = ranges;
        self.sorted.clear();
        if refresh_skip() {
            self.sorted.extend_from_slice(&self.ranges);
            self.sorted.sort_unstable();
            let mut furthest = 0;
            for range in &mut self.sorted {
                furthest = furthest.max(range.1);
                range.1 = furthest;
            }
        }
    }

    fn clear(&mut self) {
        ahead_moved();
        self.ranges.clear();
        self.sorted.clear();
    }

    fn take(&mut self) -> Vec<(usize, usize)> {
        ahead_moved();
        self.sorted.clear();
        std::mem::take(&mut self.ranges)
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Whether one of the ranges holds the pages `[first, last)`.
    fn holds(&self, first: usize, last: usize) -> bool {
        if self.sorted.len() != self.ranges.len() {
            return self.ranges.iter().any(|&(a, b)| a <= first && last <= b);
        }
        let before = self.sorted.partition_point(|&(a, _)| a <= first);
        before > 0 && last <= self.sorted[before - 1].1
    }
}

/// With [`refresh_skip`]: the ranges [`ask_rest`] adds to the asking's, by
/// their first page (the furthest end of those that begin there), and the
/// longest.
#[derive(Default)]
struct Added {
    by_first: BTreeMap<usize, usize>,
    longest: usize,
}

impl Added {
    fn add(&mut self, first: usize, last: usize) {
        let end = self.by_first.entry(first).or_insert(last);
        *end = (*end).max(last);
        self.longest = self.longest.max(last - first);
    }

    /// Whether one of them holds `[first, last)`: one that does begins at or
    /// before `first`, and no further before `last` than the longest is long.
    fn holds(&self, first: usize, last: usize) -> bool {
        let from = last.saturating_sub(self.longest);
        from <= first && self.by_first.range(from..=first).any(|(_, &b)| last <= b)
    }
}

struct Journal {
    /// Page number → the asking that last found it written.
    written: BTreeMap<usize, u64>,
    /// The same for each of a page's sixteen parts ([`KERNEL_PAGE`]), where
    /// the parts are known ([`parts_on`]); a page that is not here was
    /// written whole, as far as anyone knows.
    parts: std::collections::HashMap<usize, [u64; PARTS], std::hash::BuildHasherDefault<PageHash>>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Ahead,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
}

/// Read by many threads at once (a submission's refreshes run on several),
/// written only to note an answer: the kernel is asked, and view memory
/// guarded, with the range held in [`ASKING`] and not under this lock. Under
/// one lock for all of it those threads ran one at a time: 22 of 96 looks at
/// the submitting thread, and one in six of those at the six threads beside
/// it, found it waiting for that lock (run pooloff1).
static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    written: BTreeMap::new(),
    parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    ahead: Ahead::new(),
    ahead_asked: 0,
    kept: false,
});

/// [`Journal::kept`], stored under the journal's write lock whenever that
/// changes: the calls that only act while it is set (or only while it is
/// not) look here first and take no lock when there is nothing to do
/// (list review S-2: about 250 exclusive takes a frame did nothing, each
/// making the refreshes' readers wait).
static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()))
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_write() {
        return j;
    }
    waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner()))
}

/// Since the last line: waits and nanoseconds of waiting, of all threads, for
/// the ranges held ([`ASKING`]), the journal to read it, the journal to note
/// in it, the guards alone (faults of the title's among them), and with
/// `VICTORY_GUARD_SHARDS` a stripe of the guards and their lock shared
/// (`stripes`).
#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 6] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 6];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(_: usize, f: impl FnOnce() -> T) -> T {
    f()
}

/// [`WAITS`], taken, for the log: per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    // (The faults' part, from trustno1-coder/VIctory-NVIDIA 3f55056, readmet3xt-lab.)
    let [locked, waiting, holding, unlocked, opening, fell] =
        std::array::from_fn(|i| FAULTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    format!(
        "ranges held {}, journal read {}, journal noted in {}, guards {}, guards' stripes {} and the guards shared {} ({}); \
         write faults opened under the guards' lock {locked:.0} ({:.2} ms waiting for it, {:.2} ms holding it), without it \
         {unlocked:.0} ({:.2} ms), going the locked way after all {fell:.0} (VICTORY_FAULT_UNLOCKED)",
        of(0),
        of(1),
        of(2),
        of(3),
        of(4),
        of(5),
        stripes::line(frames),
        waiting / 1e6,
        holding / 1e6,
        opening / 1e6
    )
}

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Pages `[first, last)` held in [`ASKING`] until dropped.
struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| a < last && first < b) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| a < last && first < b) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.push((first, last));
        Asking(first, last)
    }

    /// Everything: an asking for a whole submission.
    fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

thread_local! {
    /// Room for the kernel's answer.
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether every resetting kernel asking waits for any other to end
/// (`VICTORY_ASK_SERIAL=1`; off by default; also by `VICTORY_AB`).
///
/// [`Asking`] keeps only askings of overlapping ranges apart, so helpers
/// refreshing side by side ask the kernel about disjoint ranges of one
/// reservation at once. A review of trustno1-coder/VIctory-NVIDIA pull
/// request 38 reports that two such resetting askings can report a page one
/// asking late (744 of 16,342 writes in its stress test; 0 of 16,801 with
/// every asking under one lock, commits 7893689 and e08725e). Not seen here:
/// the switch is for an A/B with `VICTORY_REFRESH_CHECK=1`, which counts
/// copies found stale. It costs the waits of askings that ran side by side
/// (research 2026-11-28, `docs/cpu-research.md`).
fn ask_serial() -> bool {
    crate::asked!("VICTORY_ASK_SERIAL")
}

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation. The caller holds the range ([`Asking`]).
fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    // A range in a placeholder reservation (views or holes, never watched):
    // the kernel would refuse it.
    if in_placeholder(first * PAGE, last * PAGE) {
        #[cfg(feature = "diagnostics")]
        tally(14, 1);
        return None;
    }
    // Refused to this thread lately, and nothing given over it since
    // (`VICTORY_REFUSED_KEEP`).
    if refused::stands(first, last) {
        return None;
    }
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let mut count = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < count {
            found.resize(count, 0);
        }
        let mut granularity = 0;
        // One kernel asking at a time, with [`ask_serial`].
        static SERIAL: Mutex<()> = Mutex::new(());
        let _serial = ask_serial().then(|| SERIAL.lock().unwrap_or_else(|e| e.into_inner()));
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // (`ask_shared`: what the title wrote before this number was taken
        // is in the answer.)
        let stamp = shared_kept().then(next_asking);
        // SAFETY: the answer buffer holds `count` entries.
        let failed = unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        } != 0;
        #[cfg(feature = "diagnostics")]
        {
            tally(10, u64::from(failed));
            tally(11, started.elapsed().as_nanos() as u64);
            if failed {
                tally(13, started.elapsed().as_nanos() as u64);
            }
        }
        if failed {
            refused::refused(first, last);
            return None;
        }
        if let Some(stamp) = stamp {
            stamped(first, last, stamp);
        }
        #[cfg(feature = "diagnostics")]
        {
            sited(started.elapsed().as_nanos() as u64, count == 0);
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
        }
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        Some(pages)
    })
}

mod hot;

mod refused;

/// For the frame line: [`refused`]'s counts.
#[cfg(feature = "diagnostics")]
pub(crate) fn refused_line(frames: f64) {
    refused::line(frames);
}

const _: () = assert!(hot::PIECE == EARLY_PIECE);

/// Whether a 64 KiB page found written at each of the last
/// [`hot_after`] askings that covered it is left out of the kernel's askings
/// (`VICTORY_WATCH_HOT=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs). Such a page is noted written, whole, at
/// every asking that covers it, and its kernel bit is never reset; every
/// [`hot::PROBE_EVERY`] askings it is asked twice, and dropped if the second
/// finds it unwritten. Inside a range it is left out only where that saves
/// more resets than another call costs ([`hot::SPLIT_PARTS`]), and only with
/// at least [`hot::HOT_PARTS`] of its parts written at its last answer.
///
/// Why: an asking costs 30-70 microseconds a call and some 1.4 a 4 KiB page
/// it finds written and resets, and the title writes about 7,000 a frame,
/// about 9.8 ms of resets, mostly on the submitting thread (research report
/// 19, `docs/cpu-research/19-wine-fex-qemu-dotnet.md`, P1). Upload and
/// constant rings are written at every asking: asking them only resets bits
/// the title sets again before the next. The precedents are Box64's hot
/// pages (`CheckHotPage`, NEVERCLEAN: no longer protected, checked at use)
/// and KVM's manual dirty-log protect with `KVM_DIRTY_LOG_INITIALLY_SET`
/// (what is taken for dirty is not armed).
///
/// Why nothing is missed: a page left out is noted written at that asking's
/// number, so every refresh that would have copied what the kernel reported
/// copies it (the whole page: which parts the title writes may move), a
/// superset, as for a guard block that rests ([`rest`]). Its kernel bit is
/// not reset, so what was written stays there to be found when it is asked
/// again. What the switch costs is copies of pages that were not written
/// after all: compare bytes copied and texture rehashes a frame with it on
/// and off, and check with `VICTORY_REFRESH_CHECK=1`.
fn watch_hot() -> bool {
    crate::asked!("VICTORY_WATCH_HOT")
}

/// The askings in a row a page must have been found written at to be hot
/// ([`watch_hot`]): `VICTORY_WATCH_HOT_AFTER` (8; 2 at the least). Read once.
fn hot_after() -> u32 {
    static AFTER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *AFTER.get_or_init(|| std::env::var("VICTORY_WATCH_HOT_AFTER").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8).max(2))
}

/// Whether the askings' answers are followed page by page at all
/// ([`HOT_PAGES`]): with [`watch_hot`] or [`early_once`] set, or named by
/// `VICTORY_AB` (then in its phases off too, which counts what would be
/// hot). Read once: the streaks have to be kept from the start to mean
/// anything. Without it nothing here is done, as before.
fn hot_kept() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let named = |name: &str| {
            #[cfg(feature = "diagnostics")]
            if crate::ab::bit(name).is_some() {
                return true;
            }
            crate::switch::on(name)
        };
        named("VICTORY_WATCH_HOT") || named("VICTORY_ASK_EARLY_ONCE")
    })
}

/// The pages the kernel's askings found written lately ([`hot::HotPages`]).
/// Taken briefly before an asking and after it, by a thread that holds the
/// range ([`Asking`]), never with the journal's lock held.
static HOT_PAGES: Mutex<hot::HotPages> = Mutex::new(hot::HotPages::new());

fn hot_pages() -> std::sync::MutexGuard<'static, hot::HotPages> {
    HOT_PAGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Since the last line ([`hot_log`]): hot pages left out of askings, the
/// parts they had at their last answers (resets left out), kernel calls more
/// for splits, hot pages asked again and dropped; parts the kernel found
/// written, and of those of pages found so at [`hot_after`] askings in a
/// row or more; streaks that ended, by length ([`hot::bucket`]).
#[cfg(feature = "diagnostics")]
static HOTS: [std::sync::atomic::AtomicU64; 7 + hot::BUCKETS] = [const { std::sync::atomic::AtomicU64::new(0) }; 7 + hot::BUCKETS];

/// Asks the kernel about pages `[first, last)` as [`kernel_written`] does,
/// leaving out the hot pages ([`watch_hot`]), which are in the answer as
/// written whole. `Err`: the kernel refused (some of) it, with what it
/// answered before (reset, so to be noted all the same). The caller holds
/// the range ([`Asking`]).
fn ask_cold(first: usize, last: usize) -> Result<Vec<(usize, u16)>, Vec<(usize, u16)>> {
    if !hot_kept() {
        return kernel_written(first, last).ok_or_else(Vec::new);
    }
    let after = hot_after();
    let plan = hot_pages().plan(first, last, after, watch_hot());
    // (`ask_shared`: the hot pages left out are noted written at this
    // asking, so the run as a whole stands from a number taken before its
    // first call.)
    let stamp = (shared_kept() && !plan.cut.is_empty()).then(next_asking);
    let mut found = Vec::new();
    for (k, &(a, b)) in plan.ask.iter().enumerate() {
        match kernel_written(a, b) {
            Some(pages) => found.extend(pages),
            None => {
                hot_answered(&plan.ask[..k], &found, &[], after);
                return Err(found);
            }
        }
    }
    hot_answered(&plan.ask, &found, &plan.cut, after);
    if plan.cut.is_empty() {
        return Ok(found);
    }
    if let Some(stamp) = stamp {
        stamped(first, last, stamp);
    }
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        HOTS[0].fetch_add(plan.cut.len() as u64, Relaxed);
        HOTS[1].fetch_add(u64::from(plan.parts), Relaxed);
        HOTS[2].fetch_add(plan.ask.len().saturating_sub(1) as u64, Relaxed);
    }
    // In page order, the hot pages among the others.
    let mut all = Vec::with_capacity(found.len() + plan.cut.len());
    let mut cut = plan.cut.iter().peekable();
    for page in found {
        while let Some(&&hot) = cut.peek()
            && hot < page.0
        {
            all.push((hot, WHOLE));
            cut.next();
        }
        all.push(page);
    }
    all.extend(cut.map(|&hot| (hot, WHOLE)));
    Ok(all)
}

/// [`hot::HotPages::answered`], counted.
fn hot_answered(asked: &[(usize, usize)], found: &[(usize, u16)], cut: &[usize], after: u32) {
    let seen = hot_pages().answered(asked, found, cut, after);
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        HOTS[3].fetch_add(seen.probes, Relaxed);
        HOTS[4].fetch_add(seen.dropped, Relaxed);
        HOTS[5].fetch_add(seen.parts, Relaxed);
        HOTS[6].fetch_add(seen.hot_parts, Relaxed);
        for (i, n) in seen.ended.iter().enumerate() {
            HOTS[7 + i].fetch_add(*n, Relaxed);
        }
    }
    let _ = seen;
}

/// What title memory shows at `[at, at + len)` changed: the streaks of its
/// pages are another memory's ([`HOT_PAGES`]).
fn hot_forget(at: usize, len: usize) {
    if len != 0 && hot_kept() {
        hot_pages().forget(at / PAGE, at.saturating_add(len).div_ceil(PAGE));
    }
}

/// The frame lines of [`guard_hot`] ([`GUARDS_HOT`]); of [`ask_shared`]
/// ([`SHARED`], while it is named, [`shared_kept`]); and of [`watch_hot`]
/// and [`early_once`] from [`HOTS`] (only while pages are followed,
/// [`hot_kept`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn hot_log(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if shared_kept() {
        let n: [f64; 5] = std::array::from_fn(|i| SHARED[i].swap(0, Relaxed) as f64 / frames);
        tracing::info!(
            "askings shared by submissions queued before them per frame (VICTORY_ASK_SHARED is {}): {:.1} with a mark; left \
             out {:.1} runs ahead and {:.1} ranges alone, {:.0} MB; {:.1} ranges alone still asked",
            if ask_shared() { "on" } else { "off" },
            n[4],
            n[0],
            n[1],
            n[2] * (PAGE >> 10) as f64 / 1024.0,
            n[3],
        );
    }
    let longer = GUARDS_HOT.swap(0, Relaxed);
    if longer != 0 || guard_hot().is_some() {
        tracing::info!(
            "guard blocks written again soon after their rest, resting longer: {:.1} a frame (VICTORY_GUARD_HOT is {})",
            longer as f64 / frames,
            guard_hot().map_or_else(|| "off".to_owned(), |keep| format!("{} ms", keep.as_secs_f64() * 1e3)),
        );
    }
    if !hot_kept() {
        return;
    }
    let n: [f64; 7 + hot::BUCKETS] = std::array::from_fn(|i| HOTS[i].swap(0, Relaxed) as f64 / frames);
    let after = hot_after();
    let hot = hot_pages().pages.values().filter(|hot| hot.streak >= after).count();
    tracing::info!(
        "hot pages of the write watch per frame (VICTORY_WATCH_HOT is {}, after {after} askings in a row): {hot} pages hot now; \
         {:.0} left out of askings, {:.0} parts of 4 KiB not reset, {:.1} kernel calls more for it; {:.1} asked again, {:.1} \
         dropped; of {:.0} parts found written, {:.0} at pages found so {after} times in a row or more; streaks that ended, of 1 \
         asking {:.0}, 2 {:.0}, 3-4 {:.0}, 5-8 {:.0}, 9-16 {:.0}, 17-64 {:.0}, more {:.0} (VICTORY_ASK_EARLY_ONCE is {})",
        if watch_hot() { "on" } else { "off" },
        n[0],
        n[1],
        n[2],
        n[3],
        n[4],
        n[5],
        n[6],
        n[7],
        n[8],
        n[9],
        n[10],
        n[11],
        n[12],
        n[13],
        if early_once() { "on" } else { "off" },
    );
}

mod stamps;

/// Whether a submission leaves out of its asking what was asked about since
/// it was queued (`VICTORY_ASK_SHARED=1`; off by default; with `VICTORY_AB`
/// naming it, on and off while the title runs): one asking serves every
/// submission queued before it. Only submissions prepared well after the
/// title queued them carry a mark, so only with `VICTORY_ASYNC_SUBMIT=1`
/// (`crate::queue` behind's line).
///
/// Ported from ReZOnGithub/VIctory-lap 3dc581ca238f8d877a8d98106e9c88f6e43dedad
/// (`VICTORY_ASK_SHARED`, on by default there) and c40337295c7d7b943915c415bd6092a22efc62b3
/// (the marks, `VICTORY_ASK_MARKS`). What it was there (run q2): 470 kernel
/// askings a frame over 2.2 GB of all threads, 18.6 ms; of the submitting
/// thread's 7.4 ms asking, 5.1 ms were 113 ranges asked alone, nearly all
/// of which found nothing (0x960710000 + 45 MB asked 7.9 times a frame, 0.0
/// pages found, 0.98 ms). Its commit gives no figure after; with marks alone
/// (am1) 166 of 219 runs a frame were left out and the preparing thread took
/// as long as before. Lap's asking of what marks wanted (`ask_wanted`) is
/// [`ask_wanted_on`] here, its warming thread `crate::host::warming`, both
/// switches of their own; the renderer port's journal is not ported.
///
/// Why nothing is missed. The submission's one asking ([`once`]) already
/// stands on this: what a submission's lists read the title wrote before it
/// submitted them; what it writes later is for later submissions, found by
/// their askings. A submission carries its mark, the asking number when the
/// title queued it, raised to the latest of the waits its queue went past
/// and of the parts it is joined with ([`set_ask_mark`]). A kernel asking
/// whose number, taken just before it walks ([`kernel_written`]), is above
/// the mark began after every such write: each was in its answer, or reset
/// by an asking before it whose answer was noted first, and its pages are
/// noted before its range is known as asked ([`stamps_publish`]). So the
/// journal holds them, and the submission's refreshes take them from it as
/// from an answer of its own. What we write into title memory ourselves
/// after the mark is either told the journal ([`wrote`] under the asking,
/// [`landed_beside`]) or raises a floor where it lies once the bytes are in
/// ([`we_wrote`], [`we_write`]: copies of the title's, what shaders wrote
/// put back, our steps' writes), or everywhere ([`wrote_unnoted`]: a step of
/// ours, `Step::Run`, that does not say where); only an asking above the
/// floor serves. Every such writer of ours, gone through in
/// `docs/async-submit-audit.md`: the relay's and the waited copy-back,
/// read-backs of textures and of buffers, bottom-of-pipe and value writes
/// (`crate::queue::Written::write`), `Step::Run` ([`run_wrote`]) and the
/// title's buffer copies. To check in the title: `VICTORY_REFRESH_CHECK=1` in
/// an A/B run.
fn ask_shared() -> bool {
    crate::asked!("VICTORY_ASK_SHARED")
}

/// Whether the numbers, ranges and floors of [`ask_shared`] are kept: with
/// it set or named by `VICTORY_AB` (then kept in its phases off too, so that
/// it can be switched on at any moment). Read once. Without it nothing of
/// this is done, as before.
fn shared_kept() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::ab::bit("VICTORY_ASK_SHARED").is_some() {
            return true;
        }
        crate::switch::on("VICTORY_ASK_SHARED")
    })
}

thread_local! {
    /// The mark of the submission this thread is about to prepare; 0: none.
    static ASK_MARK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Kernel askings this thread made whose pages may not be noted yet:
    /// (first, last, the number taken before the asking).
    static STAMPED: std::cell::RefCell<Vec<(usize, usize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// [`stamps::Stamps`] of every thread's askings, once their pages are noted.
static STAMPS: RwLock<stamps::Stamps> = RwLock::new(stamps::Stamps::new());

/// [`stamps::Floors`], by piece of [`EARLY_PIECE`] pages.
static FLOORS: Mutex<stamps::Floors> = Mutex::new(stamps::Floors::new());

/// Since the last line: runs of a submission's asking ahead left out, ranges
/// it asks alone left out, pages of 64 KiB those hold, alone ranges asked;
/// submissions' askings with a mark.
#[cfg(feature = "diagnostics")]
static SHARED: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

#[cfg(feature = "diagnostics")]
fn shared_count(what: usize, n: u64) {
    SHARED[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(feature = "diagnostics"))]
fn shared_count(_: usize, _: u64) {}

/// This thread asked the kernel about pages `[first, last)` after number
/// `stamp`; known as asked once their pages are noted ([`stamps_publish`]).
fn stamped(first: usize, last: usize, stamp: u64) {
    STAMPED.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() > 4096 {
            s.clear();
        }
        s.push((first, last, stamp));
    });
}

/// The askings this thread made are noted in the journal: their ranges are
/// known as asked.
fn stamps_publish() {
    if !shared_kept() {
        return;
    }
    let done = STAMPED.with(|s| std::mem::take(&mut *s.borrow_mut()));
    if done.is_empty() {
        return;
    }
    let mut stamps = STAMPS.write().unwrap_or_else(|e| e.into_inner());
    for (first, last, stamp) in done {
        stamps.put(first, last, stamp);
    }
}

/// We wrote title memory `[at, at + len)` (the bytes are in) and did not
/// note it in the journal: the kernel's bits have it, and the next asking of
/// it finds it, but a submission queued before it may not leave its asking
/// to one made earlier ([`asked_since`]). Its pieces' floors go up to a
/// number taken now. (Lap's `we_wrote`.)
pub(crate) fn we_wrote(at: usize, len: usize) {
    if len == 0 || !shared_kept() {
        return;
    }
    let floor = next_asking();
    let mut floors = FLOORS.lock().unwrap_or_else(|e| e.into_inner());
    floors.raise(at / PAGE, at.saturating_add(len).div_ceil(PAGE), EARLY_PIECE, floor);
}

/// [`we_wrote`] when what [`we_write`] returns is dropped, after the bytes
/// are in, however the writing ends.
pub(crate) struct WeWrite(usize, usize);

impl Drop for WeWrite {
    fn drop(&mut self) {
        we_wrote(self.0, self.1);
    }
}

/// We are about to write title memory `[at, at + len)` and not note it in
/// the journal: [`we_wrote`] when what this returns is dropped.
pub(crate) fn we_write(at: usize, len: usize) -> WeWrite {
    WeWrite(at, len)
}

/// We wrote title memory and where is not known (a step of ours,
/// `Step::Run`): only an asking after this serves any submission.
pub(crate) fn wrote_unnoted() {
    if shared_kept() {
        let floor = next_asking();
        FLOORS.lock().unwrap_or_else(|e| e.into_inner()).raise_all(floor);
    }
}

/// Whether the line of submissions keeps their marks ([`set_ask_mark`]):
/// while [`ask_shared`] is named at all ([`shared_kept`]).
pub(crate) fn marks_kept() -> bool {
    shared_kept()
}

/// The number of the last asking so far, as a submission's mark: taken
/// after what the title wrote before it queued the submission (the line
/// takes it with its lock held).
pub(crate) fn asking_now() -> u64 {
    ASKED.load(std::sync::atomic::Ordering::SeqCst)
}

/// The submission the calling thread prepares next was queued when the
/// asking number was `mark` (0: not known, everything is asked).
pub(crate) fn set_ask_mark(mark: u64) {
    ASK_MARK.set(mark);
}

/// Whether every page of `[first, last)` was asked about after `mark`, and
/// after the floors there.
fn asked_since(first: usize, last: usize, mark: u64) -> bool {
    if mark == 0 || first >= last {
        return false;
    }
    let floors = FLOORS.lock().unwrap_or_else(|e| e.into_inner());
    stamps::serves(&STAMPS.read().unwrap_or_else(|e| e.into_inner()), &floors, first, last, mark, EARLY_PIECE)
}

/// [`asked_since`] for a submission's asking: where it is not, a submission
/// with a mark asks the pages itself, and they are wanted ([`ask_wanted_on`]).
fn asked_since_or_want(first: usize, last: usize, mark: u64) -> bool {
    if asked_since(first, last, mark) {
        return true;
    }
    if mark != 0 {
        want(first, last);
    }
    false
}

thread_local! {
    /// Whether the step of ours running on this thread told what it wrote
    /// ([`run_wrote`]).
    static RUN_TOLD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What it told, `(at, len)`, up to [`RUN_TOLD_MOST`]; `None` past that.
    static RUN_AT: std::cell::RefCell<Option<Vec<(usize, usize)>>> = const { std::cell::RefCell::new(Some(Vec::new())) };
}

/// The ranges a step of ours may tell before [`run_done`] ends the asking
/// all the same.
const RUN_TOLD_MOST: usize = 64;

/// Whether a step of ours (`Step::Run`) that told every range it wrote
/// ([`run_wrote`]) leaves the submission's one asking standing, those ranges
/// noted in the journal as written after it ([`wrote`]), instead of ending it
/// (`VICTORY_WATCH_RUN_TOLD=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs).
///
/// The only such step is the title's `CopyMemoryToMemoryX` where it is not
/// placed on the card nor made a buffer copy (`crate::list`, unless
/// `VICTORY_MEMORY_COPY_STEP=1`): it copies `[dst, dst + len)`, or nothing
/// if a side is not committed, and tells exactly that range. Ending the
/// asking made every later flush of the submission ask the kernel again
/// ([`ask_ahead`]) and every refresh outside the flushes' runs ask for itself
/// ([`writes`]), on the thread that prepares the submission (with the
/// launcher's settings, the title's own submitting thread) and its helpers:
/// ReZOnGithub/VIctory-lap counted 49-50 such steps a frame in its run q2.
/// `VICTORY_MEMORY_COPY_STEP` keeps the asking too, but by copying another way
/// (a buffer copy that takes the mapped parts of both ranges); this keeps the
/// step's own copy and only stops the asking from ending.
///
/// Why no write is missed: a refresh while the asking stands copies every
/// page the journal noted after the copy took it. [`wrote`] notes every page
/// of each told range, and the same blocks at the title's other views of
/// them, at a new asking number taken after the bytes are in, and moves the
/// asking's number to it: a copy taken before the step copies them again,
/// whole, and one taken after counts from after the write. The step writes
/// nothing else. What the title's own threads write while the submission is
/// prepared is left to the next submission's asking, as it is for every
/// step before this one ([`once`]'s argument: what this submission's lists
/// read was written before they were submitted). The kernel's bits of the
/// pages the step wrote are not reset, so the next asking finds them written
/// again: a copy more, never one less. Guarded view memory the step writes
/// faults and is noted by the guards as before. A step that told nothing, or
/// more ranges than [`RUN_TOLD_MOST`], ends the asking as before.
fn run_told_keeps() -> bool {
    #[cfg(test)]
    if let Some(on) = RUN_KEEPS_HERE.get() {
        return on;
    }
    crate::asked!("VICTORY_WATCH_RUN_TOLD")
}

#[cfg(test)]
thread_local! {
    /// [`run_told_keeps`] for this test thread.
    static RUN_KEEPS_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a step of ours ended the submission's asking, and none stood
/// since ([`run_done`]): kernel askings then are counted as such.
#[cfg(feature = "diagnostics")]
static RUN_ENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Since the last frame line ([`sites_line`]): steps of ours that ended the
/// submission's asking, and that left it standing ([`run_told_keeps`]).
#[cfg(feature = "diagnostics")]
static RUN_STEPS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A step of ours that may write title memory (`Step::Run`) begins on this
/// thread.
pub(crate) fn run_begins() {
    RUN_TOLD.set(false);
    RUN_AT.with_borrow_mut(|at| match at {
        Some(at) => at.clear(),
        None => *at = Some(Vec::new()),
    });
}

/// The step of ours begun by [`run_begins`] is done, on this thread: the
/// submission's one asking ends (and every submission's mark moves, unless
/// the step told where it wrote: [`wrote_unnoted`]), or with
/// [`run_told_keeps`] the ranges it told are noted and the asking stands.
pub(crate) fn run_done() {
    let told = RUN_TOLD.get();
    let kept = told
        && run_told_keeps()
        && KEPT.load(std::sync::atomic::Ordering::Acquire)
        && RUN_AT.with_borrow(|at| {
            at.as_ref().is_some_and(|at| {
                for &(at, len) in at {
                    wrote(at, len);
                }
                true
            })
        });
    #[cfg(feature = "diagnostics")]
    RUN_STEPS[usize::from(kept)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if kept {
        RUN_TOLD.set(false);
        return;
    }
    ask_once_end();
    #[cfg(feature = "diagnostics")]
    RUN_ENDED.store(true, std::sync::atomic::Ordering::Relaxed);
    if !run_ends() {
        wrote_unnoted();
    }
}

/// The step of ours running wrote title memory `[at, at + len)` and nothing
/// else (its one kind: the title's `CopyMemoryToMemoryX` when it is not made
/// a buffer copy, `crate::list`), the bytes are in: the floors there go up
/// ([`we_wrote`]), not every submission's ([`wrote_unnoted`]), which such a
/// step raised 49-50 times a frame in lap's run q2 ("49 runs"). The journal
/// learns of it as before: the submission's one asking ends after the step.
/// Ported from ReZOnGithub/VIctory-lap 3dc581ca (`run_begins`, `run_wrote`,
/// `run_ends`).
pub(crate) fn run_wrote(at: usize, len: usize) {
    we_wrote(at, len);
    RUN_TOLD.set(true);
    // (For [`run_told_keeps`], kept whether it is on or not: it may be
    // flipped before the step ends.)
    RUN_AT.with_borrow_mut(|told| {
        if let Some(ranges) = told {
            if ranges.len() < RUN_TOLD_MOST {
                ranges.push((at, len));
            } else {
                *told = None;
            }
        }
    });
}

/// The step of ours is done: whether it told what it wrote.
pub(crate) fn run_ends() -> bool {
    RUN_TOLD.replace(false)
}

/// Whether a thread of its own asks the kernel, between submissions, about
/// the pieces that submissions with a mark lately had to ask themselves
/// (`VICTORY_ASK_WANTED=1`; off by default; with `VICTORY_AB` naming it, on
/// and off while the title runs; it acts only with [`ask_shared`] on, so only
/// with `VICTORY_ASYNC_SUBMIT=1`).
///
/// [`ask_shared`] leaves out of a submission's asking only what some thread
/// asked about after the submission was queued. The title queues some 15
/// submissions ahead of the one prepared, so an asking made now, of the
/// pieces the last ones had to ask themselves, comes after the marks of
/// those queued and serves them. Ported from ReZOnGithub/VIctory-lap
/// 3dc581ca (`want`, `ask_wanted`, `ask_wanted_run`: there on lap's early
/// thread with `VICTORY_ASK_MARKS`, every 2 ms). Lap gives no figure for it
/// alone; what ASK_SHARED was made for there: of the submitting thread's
/// 7.4 ms asking, 5.1 ms were 113 ranges asked alone that found nothing (q2).
/// What differs: a thread of its own, made at the first piece wanted (lap's
/// early thread is ours only with `VICTORY_ASK_EARLY`), that waits while
/// nothing is wanted. It moves asking off the preparing thread and costs as
/// much kernel time on another (more where the title writes the pieces again
/// before the submission comes): [`wanted_line`] says how much, against the
/// left-out counts of the ASK_SHARED line ([`hot_log`]).
///
/// What it asks is noted as any thread's asking is ([`writes`]), and a
/// submission still asks what was not asked after its mark and its floors:
/// nothing is seen later than before.
fn ask_wanted_on() -> bool {
    crate::asked!("VICTORY_ASK_WANTED")
}

/// [`stamps::Wanted`], by piece of [`EARLY_PIECE`] pages.
static WANTED: Mutex<stamps::Wanted> = Mutex::new(stamps::Wanted::new());
/// Told when a piece is wanted.
static WANTED_MOVED: Condvar = Condvar::new();

/// Since the last frame line ([`wanted_line`]): rounds, kernel askings,
/// pieces of 2 MiB asked, microseconds of it, runs refused and asked by
/// halves.
#[cfg(feature = "diagnostics")]
static WANTS: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

#[cfg(feature = "diagnostics")]
fn wants(what: usize, n: u64) {
    WANTS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(feature = "diagnostics"))]
fn wants(_: usize, _: u64) {}

/// A submission with a mark asked pages `[first, last)` itself.
fn want(first: usize, last: usize) {
    if !ask_wanted_on() {
        return;
    }
    WANTED.lock().unwrap_or_else(|e| e.into_inner()).want(first, last, EARLY_PIECE);
    WANTED_MOVED.notify_one();
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-wanted".into()).spawn(ask_wanted_thread);
    });
}

/// [`ask_wanted_on`]'s thread: a round every 2 ms (lap's early rounds), and
/// a wait while nothing is wanted.
fn ask_wanted_thread() {
    crate::cores::keep_on_fast_cores("victory-ask-wanted");
    loop {
        std::thread::sleep(std::time::Duration::from_millis(2));
        {
            let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
            while wanted.is_empty() {
                wanted = WANTED_MOVED.wait(wanted).unwrap_or_else(|e| e.into_inner());
            }
        }
        if !ask_wanted_on() || !ask_shared() {
            // Switched off (`VICTORY_AB`): the pieces wanted age out unasked,
            // so the thread waits again instead of waking every 2 ms for
            // nothing.
            let _ = WANTED.lock().unwrap_or_else(|e| e.into_inner()).round(AHEAD_GAP / EARLY_PIECE, AHEAD_MAX / EARLY_PIECE);
            continue;
        }
        ask_wanted();
    }
}

/// One round of [`ask_wanted_on`]'s thread: asks the kernel about the
/// pieces wanted lately, those close together in one asking.
fn ask_wanted() {
    let began = std::time::Instant::now();
    let runs = WANTED.lock().unwrap_or_else(|e| e.into_inner()).round(AHEAD_GAP / EARLY_PIECE, AHEAD_MAX / EARLY_PIECE);
    wants(0, 1);
    for (first, last) in runs {
        ask_wanted_run(first, last);
    }
    wants(3, began.elapsed().as_micros() as u64);
}

/// [`ask_wanted`] for pieces `[first, last)`: by halves where the kernel
/// refuses the whole (two reservations, memory not write-watched).
fn ask_wanted_run(first: usize, last: usize) {
    /// Runs the kernel refused whole: by halves at once the next time.
    static REFUSED: Mutex<std::collections::BTreeSet<(usize, usize)>> = Mutex::new(std::collections::BTreeSet::new());
    let (start, end) = (first * EARLY_PIECE * PAGE, last * EARLY_PIECE * PAGE);
    // (A submission's asking stands: answered from the journal.)
    if published(start, end) {
        return;
    }
    let refused = last - first >= 2 && REFUSED.lock().unwrap_or_else(|e| e.into_inner()).contains(&(first, last));
    if !refused {
        wants(1, 1);
        // (Its pages noted, its range is known as asked: `writes`.)
        if writes(start, end, false).is_some() {
            wants(2, (last - first) as u64);
            return;
        }
        STAMPED.with(|s| s.borrow_mut().clear());
        if last - first < 2 {
            // Not memory the kernel watches: nothing to ask for.
            WANTED.lock().unwrap_or_else(|e| e.into_inner()).forget(first);
            return;
        }
        wants(4, 1);
        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        if refused.len() > 4096 {
            refused.clear();
        }
        refused.insert((first, last));
    }
    let half = first + (last - first) / 2;
    ask_wanted_run(first, half);
    ask_wanted_run(half, last);
}

/// For the frame line (`crate::host`'s `split_line`): [`ask_wanted_on`]'s
/// rounds, while ASK_SHARED's numbers are kept.
#[cfg(feature = "diagnostics")]
pub(crate) fn wanted_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    if !shared_kept() {
        return;
    }
    let n: [f64; 5] = std::array::from_fn(|i| WANTS[i].swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "pieces wanted by submissions with a mark, asked ahead per frame (VICTORY_ASK_WANTED is {}): {:.1} rounds, {:.1} \
         kernel askings, {:.0} pieces of 2 MiB asked, {:.2} ms of its thread, {:.1} runs refused and asked by halves",
        if ask_wanted_on() { "on" } else { "off" },
        n[0],
        n[1],
        n[2],
        n[3] / 1000.0,
        n[4],
    );
}

thread_local! {
    /// Pages `[first, last)` this thread asked the kernel about just now for
    /// what it refreshes next ([`warm_ask`]).
    static WARM_ASKED: std::cell::RefCell<Vec<(usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The warming thread's asking (`crate::host`'s `warming`, `VICTORY_WARM`)
/// for `ranges` (start, end) of title memory: what lies close together in
/// one asking, of whole 2 MiB pieces, as a submission's own asking joins
/// them; by halves where the kernel refuses. Noted as any thread's asking
/// is, and known as asked from then on ([`ask_shared`]). Ported from
/// ReZOnGithub/VIctory-lap 3dc581ca (`warm_ask`, `warm_ask_run`).
pub(crate) fn warm_ask(ranges: &[(usize, usize)]) {
    let mut pieces: Vec<usize> = Vec::new();
    for &(start, end) in ranges {
        if start >= end || published(start, end) {
            continue;
        }
        pieces.extend(start / PAGE / EARLY_PIECE..end.div_ceil(PAGE).div_ceil(EARLY_PIECE));
    }
    pieces.sort_unstable();
    pieces.dedup();
    for (first, last) in stamps::runs(pieces, AHEAD_GAP / EARLY_PIECE, AHEAD_MAX / EARLY_PIECE) {
        warm_ask_run(first, last);
    }
}

/// [`warm_ask`] for pieces `[first, last)`.
fn warm_ask_run(first: usize, last: usize) {
    let (start, end) = (first * EARLY_PIECE * PAGE, last * EARLY_PIECE * PAGE);
    if writes(start, end, false).is_some() {
        WARM_ASKED.with(|w| w.borrow_mut().push((first * EARLY_PIECE, last * EARLY_PIECE)));
        return;
    }
    STAMPED.with(|s| s.borrow_mut().clear());
    if last - first < 2 {
        return;
    }
    let half = first + (last - first) / 2;
    warm_ask_run(first, half);
    warm_ask_run(half, last);
}

/// Whether this thread's [`warm_ask`] holds title memory `[start, end)`.
pub(crate) fn warm_holds(start: usize, end: usize) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    WARM_ASKED.with(|w| w.borrow().iter().any(|&(a, b)| a <= first && last <= b))
}

/// The warming thread's refreshes are done.
pub(crate) fn warm_done() {
    WARM_ASKED.with(|w| w.borrow_mut().clear());
    stamps_publish();
}

/// Ranges of one submission closer than this are asked about together:
/// walking the pages between them costs less than another kernel call (a
/// call that resets written pages costs 30-70 microseconds whatever the
/// range).
const AHEAD_GAP: usize = (8 << 20) / PAGE;
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in run 14). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    let _site = Site::enter(SITE_AHEAD);
    ask_ahead_marked(ranges, 0);
}

/// Where a kernel asking comes from, for [`sites_line`]: a refresh's own
/// ([`writes`]; also the asking threads of ours), a submission's one asking
/// ([`ask_once`]), a flush's asking ahead ([`ask_ahead`]).
const SITE_OWN: u8 = 0;
const SITE_ONCE: u8 = 1;
const SITE_AHEAD: u8 = 2;

thread_local! {
    /// This thread's [`Site`].
    static SITE: std::cell::Cell<u8> = const { std::cell::Cell::new(SITE_OWN) };
}

/// The site of this thread's kernel askings while it lives.
struct Site(u8);

impl Site {
    fn enter(site: u8) -> Site {
        Site(SITE.replace(site))
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        SITE.set(self.0);
    }
}

/// Since the last line ([`sites_line`]), per kind of thread (the title's,
/// ours) and [`Site`]: kernel askings, their nanoseconds, those that found
/// nothing written; and the same of the askings made while a step of ours
/// had ended the submission's asking ([`RUN_ENDED`]).
#[cfg(feature = "diagnostics")]
static SITES: [[[std::sync::atomic::AtomicU64; 3]; 3]; 2] = [const { [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 3] }; 2];
#[cfg(feature = "diagnostics")]
static AFTER_RUN: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// One kernel asking of `ns` nanoseconds, which found nothing written if
/// `empty`.
#[cfg(feature = "diagnostics")]
fn sited(ns: u64, empty: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let whose = usize::from(crate::shadow::lookups::ours());
    let site = &SITES[whose][usize::from(SITE.get()).min(2)];
    site[0].fetch_add(1, Relaxed);
    site[1].fetch_add(ns, Relaxed);
    site[2].fetch_add(u64::from(empty), Relaxed);
    if RUN_ENDED.load(Relaxed) {
        AFTER_RUN[0].fetch_add(1, Relaxed);
        AFTER_RUN[1].fetch_add(ns, Relaxed);
        AFTER_RUN[2].fetch_add(u64::from(empty), Relaxed);
    }
}

/// The frame line of where the kernel is asked from ([`sited`]) and of
/// [`run_told_keeps`].
#[cfg(feature = "diagnostics")]
pub(crate) fn sites_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let take = |n: &std::sync::atomic::AtomicU64| n.swap(0, Relaxed) as f64 / frames;
    let of = |n: &[std::sync::atomic::AtomicU64; 3]| {
        let [calls, ns, empty] = [take(&n[0]), take(&n[1]), take(&n[2])];
        format!("{calls:.0} ({:.2} ms, {empty:.0} finding nothing)", ns / 1e6)
    };
    let [title, ours] = [0, 1].map(|w| {
        format!("a refresh's own {}, the submission's one asking {}, a flush's asking ahead {}", of(&SITES[w][0]), of(&SITES[w][1]), of(&SITES[w][2]))
    });
    tracing::info!(
        "kernel askings of the write watch per frame, by where: on the title's threads {title}; on ours {ours}; while a step of \
         ours had ended the submission's asking {}; steps of ours that ended it {:.1}, that left it standing {:.1} \
         (VICTORY_WATCH_RUN_TOLD is {})",
        of(&AFTER_RUN),
        take(&RUN_STEPS[0]),
        take(&RUN_STEPS[1]),
        if run_told_keeps() { "on" } else { "off" },
    );
}

/// [`ask_ahead`]; with `mark` ([`ask_shared`]) a run asked about since the
/// submission's mark is not asked again.
fn ask_ahead_marked(ranges: &[(usize, usize)], mark: u64) {
    // The submission's one asking stands (below): with [`refresh_skip`] that
    // is seen before the pieces are gathered and sorted, at every flush.
    if refresh_skip() && KEPT.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse the
        // asking (and, asked together with others, theirs).
        .filter(|r| r.0 < r.1 && !published(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`.
    if KEPT.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let _all = Asking::hold_all();
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].0 <= last + AHEAD_GAP
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            last = last.max(pieces[k].1);
            k += 1;
        }
        // (`ask_shared`: everything the title wrote before the submission
        // was queued is in the journal for a run asked about since.)
        if k > i + 1 && asked_since_or_want(first, last, mark) {
            asked.push((first, last));
            shared_count(0, 1);
            shared_count(2, (last - first) as u64);
        } else {
            ask_run(&pieces[i..k], &mut asked, &mut written);
        }
        i = k;
    }
    note_hot(&written);
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead.set(asked);
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    drop(j);
    // Noted: known as asked from now on.
    stamps_publish();
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in run 75 the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether a thread asks, between a submission's askings, about the memory
/// they found written (`VICTORY_ASK_EARLY=<ms>` between its rounds; off
/// unless given: in run cpu-2 the submissions' own askings were none the
/// cheaper for its 650 a frame, 12 to 18 ms where 9 were).
///
/// An asking's cost is the pages it finds written and resets, some 1.4
/// microseconds each, and the title writes 7,000 a frame: the first
/// submission that refreshes its 174 MB heap stood 8 to 10 ms in one call
/// (session play-1125-0203). Asked a little at a time while the title
/// records, the same pages are in the journal when the submission comes, and
/// its own asking finds those written since.
///
/// Nothing is seen later than before: a page goes into the journal as found
/// written by an asking of its own number, as from any thread that asks, and
/// the submission still asks for itself. A page the title writes again after
/// such a round faults once more.
fn early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match std::env::var("VICTORY_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            // Named by `VICTORY_AB` only: the thread is made, every 2 ms, and
            // asks in the phases that have the switch on ([`early_on`]).
            #[cfg(feature = "diagnostics")]
            Err(_) if crate::ab::bit("VICTORY_ASK_EARLY").is_some() => 2.0,
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

/// Whether [`early`]'s thread asks now: always when it is made, unless
/// `VICTORY_AB` names `VICTORY_ASK_EARLY` (then in the phases that have it
/// on). It ignored `VICTORY_AB` before, and the launchers clear every
/// `VICTORY_*` they are not given (`-More`): a run that named it there
/// counted 0 pieces with the thread never made (research 2026-11-28,
/// `docs/cpu-research.md`).
fn early_on() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_EARLY") {
        return on;
    }
    true
}

/// The pages a piece's count must reach for [`ask_early`] to ask it:
/// `VICTORY_ASK_EARLY_MIN` (16). The count is fed by the submissions' own
/// kernel askings only, not by guarded memory, whose writes come by faults.
fn early_min() -> u32 {
    static MIN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| std::env::var("VICTORY_ASK_EARLY_MIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(16).max(1))
}

/// Whether [`early`]'s thread asks the pieces whose pages were found written
/// at one asking and not at the next, and none holding a hot page
/// ([`watch_hot`]), instead of the most written
/// (`VICTORY_ASK_EARLY_ONCE=1`, with `VICTORY_ASK_EARLY`; off by default;
/// with `VICTORY_AB` naming it, on and off while the title runs).
///
/// The most written pieces are those the title writes again before the
/// submission asks: asked early, each page is reset twice, and the early
/// thread made the submissions' askings no cheaper (run cpu-2, [`early`]).
/// QEMU clears a page's dirty bit just before it sends it and KVM's manual
/// protect exists for the same reason: re-arming early only buys more work
/// for memory that is written again (research report 19, P3). An early
/// asking can only take work off the submission for pages written and then
/// left alone, as streamed or loaded data are: their counts come from the
/// streaks of [`HOT_PAGES`] (a page found written whose next asking found it
/// unwritten), halved every 64 rounds. What is asked, and so what the
/// journal holds, is no different from any other thread's asking.
fn early_once() -> bool {
    crate::asked!("VICTORY_ASK_EARLY_ONCE")
}

/// The pages written once a piece must count for [`early_once`] to ask it:
/// a guess, to be measured (the frame line of [`hot_log`] counts the streaks
/// of one asking).
const EARLY_ONCE_MIN: u32 = 4;

/// The pieces of memory (by [`EARLY_PIECE`] pages) that submissions' askings
/// found written lately: how many pages each, halved every round of 64.
static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it;
/// pieces left because the submission's asking or the view bits hold them
/// ([`published`]); pieces written lately but under [`early_min`]; pages the
/// submissions' askings found written (what feeds the counts).
static EARLY: [std::sync::atomic::AtomicU64; 5] = [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 5] {
    [0, 1, 2, 3, 4].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    if !early_on() {
        return;
    }
    EARLY[4].fetch_add(written.len() as u64, std::sync::atomic::Ordering::Relaxed);
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-early".into()).spawn(move || ask_early(every));
    });
}

fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    // So many rounds without a submission's asking: wait for one.
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        if !early_on() {
            continue;
        }
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            // (`VICTORY_ASK_EARLY_ONCE`: pieces written once and left alone,
            // none holding a hot page.)
            if early_once() {
                drop(hot);
                hot_pages().once_pieces(EARLY_MOST, EARLY_ONCE_MIN, hot_after(), round.is_multiple_of(64))
            } else {
                // The most written: a piece with a few pages is as dear to
                // ask as one with many.
                let min = early_min();
                EARLY[3].fetch_add(hot.values().filter(|&&n| n < min).count() as u64, Relaxed);
                let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= min).map(|(&p, &n)| (n, p)).collect();
                most.sort_unstable_by(|a, b| b.cmp(a));
                most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
            }
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            // (A submission's asking stands: what it holds is answered from
            // the journal, and costs nothing here.)
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                EARLY[2].fetch_add(1, Relaxed);
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(Relaxed);
    }
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    if KEPT.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut j = journal_mut();
    if !j.kept {
        j.ahead.clear();
    }
}

/// Whether a submission asks the kernel once, before its first refresh,
/// about every range its lists refresh (`VICTORY_ASK_ONCE=1`; off by
/// default).
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. With the switch the journal answers all of them from one
/// asking made when the submission starts.
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default since run 81 (with card buffers: 375-450 ms a frame
    // against 573-647, the picture unchanged over four minutes);
    // `VICTORY_ASK_ONCE=0` asks per range, as before.
    *ON.get_or_init(|| std::env::var_os("VICTORY_ASK_ONCE").is_none_or(|v| v != "0"))
}

/// With [`once`]: asks about `ranges` (everything a submission's lists
/// refresh) as [`ask_ahead`] does, and lets that asking stand until
/// [`ask_once_end`].
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    let _site = Site::enter(SITE_ONCE);
    ask_once_end();
    // (The mark is this submission's alone: taken, not left for the next.)
    let mark = ASK_MARK.replace(0);
    let mark = if mark != 0 && shared_kept() && ask_shared() {
        shared_count(4, 1);
        mark
    } else {
        0
    };
    if by_reservation() {
        ask_reservations(ranges, mark);
        return;
    }
    ask_ahead_marked(ranges, mark);
    ask_rest(ranges, mark);
}

mod reservation;

// A late submission's asking begun beside its first steps (VICTORY_ASK_FIRST,
// VICTORY_ASK_HIGHEST).
mod first;
#[cfg(feature = "diagnostics")]
pub(crate) use first::line as first_line;
pub(crate) use first::{ask_first, asked_first, first};

const _: () = assert!(reservation::GAP == AHEAD_GAP && reservation::MOST == AHEAD_MAX);

/// Whether a submission's one asking ([`ask_once`]) is cut into kernel calls
/// by the reservation its ranges lie in (`VICTORY_WATCH_RESERVATION`, on;
/// `=0` off; with `VICTORY_AB` naming it, on and off while the title runs:
/// each submission's asking is made afresh either way).
///
/// Without it, [`ask_ahead`] joins ranges closer than 8 MiB into runs and asks
/// each run; a run that crosses from one reservation into the next, or into
/// view memory, is refused and asked again by halves down to single ranges;
/// then [`ask_rest`] asks every range left alone once more, one call each.
/// With it, the ranges are cut where their reservation ends (one question to
/// Windows, `QueryVirtualMemoryInformation`, where a range has a neighbour it
/// could join), so a group's asking is not refused for crossing; big
/// neighbours join across a longer gap ([`reservation::can_join`]); a group in
/// a mapped view is not asked about at all (it can only be refused: only
/// private memory is write-watched); and every range, alone or not, is asked
/// in the one pass. A group refused all the same (memory freed or remapped
/// meanwhile, our guards on it) has its ranges asked one by one, as
/// [`ask_rest`] would have.
///
/// After stellarr-studio/kelvaroq patch 0045 (`VICTORY_WATCH_RESERVATION`,
/// on there; fxceless/victory-fork f85101b base), RTX 5080 at 4K: the median
/// of heavy frames 129.2 -> 109.5 ms, frames of 5,000-6,000 draws 127.8 ->
/// 108.0 ms; `NtGetWriteWatch` had been 128 ms a second over all threads.
/// Its path before was this tree's (runs by distance, refused runs asked by
/// halves, lone ranges asked once each, views the guards hold left out).
/// This tree also has the list of placeholder reservations, which answers a
/// placeholder's refusal without a call ([`in_placeholder`]): part of their
/// gain on views may be had here already. What is new here is the
/// reservation boundary, the longer join, the private check and the one pass.
///
/// What it answers is the same in kind as before: every kernel answer is
/// noted under the asking's number, and only the ranges the submission named
/// (with the gaps of under 8 MiB between them that one call walked, as the
/// runs had) stand as asked ([`reservation::keep`]); a refresh of a range in a
/// longer gap asks for itself, as Kelvaroq's does. To check in the title: the
/// kernel askings and refusals a frame (the asking line) and the lines of
/// [`reservation_line`] against it off, with `VICTORY_REFRESH_CHECK=1`.
///
/// On by default since 30 Nov (`=0`: off): in turns of 23 s here (RTX 5070,
/// 900 s with four other switches), -0.78 +- 0.78 ms of frame and -0.78 +-
/// 0.44 ms of the submitting thread's preparing; a played session had 6.6 %
/// of that thread, the frame's wall, in `NtGetWriteWatch`.
fn by_reservation() -> bool {
    crate::toggled!("VICTORY_WATCH_RESERVATION")
}

/// The end (a [`PAGE`] number) of the reservation that holds page `first`,
/// and whether it is private memory; `None` if Windows does not say.
fn reservation(first: usize) -> Option<(usize, bool)> {
    use windows_sys::Win32::System::Memory::{MemoryRegionInfo, QueryVirtualMemoryInformation, WIN32_MEMORY_REGION_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut info = WIN32_MEMORY_REGION_INFORMATION::default();
    // SAFETY: the question takes an address and fills our structure.
    let ok = unsafe {
        QueryVirtualMemoryInformation(
            GetCurrentProcess(),
            (first * PAGE) as *const _,
            MemoryRegionInfo,
            (&raw mut info).cast(),
            size_of_val(&info),
            std::ptr::null_mut(),
        )
    } != 0;
    if !ok {
        return None;
    }
    // (`RegionSize` here is the whole allocation's; reservations are whole
    // 64 KiB pages.)
    let end = (info.AllocationBase as usize).checked_add(info.RegionSize)? / PAGE;
    // SAFETY: a union of plain integers, filled by the question; bit 0 is
    // `Private`.
    Some((end, unsafe { info.Anonymous.Flags } & 1 != 0))
}

/// Since the last line ([`reservation_line`]): submissions asked by
/// reservation, kernel groups asked, ranges in them, questions to Windows
/// about reservations, groups left out as views, groups refused (and asked
/// range by range), ranges asked one by one after a refusal, groups left to
/// an asking since the mark ([`ask_shared`]).
#[cfg(feature = "diagnostics")]
static RESERVED: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

#[cfg(feature = "diagnostics")]
fn reserved(what: usize, n: u64) {
    RESERVED[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(feature = "diagnostics"))]
fn reserved(_: usize, _: u64) {}

/// The frame line of [`by_reservation`] (diagnostics), while it asked.
#[cfg(feature = "diagnostics")]
pub(crate) fn reservation_line(frames: f64) {
    let [subs, groups, pieces, queries, views, refused, alone, shared] =
        std::array::from_fn(|i| RESERVED[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    if subs == 0.0 {
        return;
    }
    tracing::info!(
        "write-watch askings by reservation per frame (VICTORY_WATCH_RESERVATION): {subs:.1} submissions, {groups:.1} groups \
         asked holding {pieces:.0} ranges, {queries:.1} questions about reservations, {views:.1} groups in views left out, \
         {refused:.1} groups refused and then {alone:.1} ranges asked one by one, {shared:.1} groups left to an earlier asking \
         (VICTORY_ASK_SHARED)"
    );
}

/// [`ask_once`] with [`by_reservation`]: everything in one pass, and the
/// asking stands. With `mark` ([`ask_shared`]), a group asked about since the
/// submission's mark is not asked again.
fn ask_reservations(ranges: &[(usize, usize)], mark: u64) {
    reserved(0, 1);
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse it.
        .filter(|r| r.0 < r.1 && !published(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    pieces.sort_unstable();
    let (groups, queries) = reservation::groups(&pieces, reservation);
    reserved(3, queries);
    let _all = Asking::hold_all();
    let (mut kept, mut written) = (Vec::new(), Vec::new());
    for group in groups {
        let held = &pieces[group.pieces.clone()];
        if !group.private {
            reserved(4, 1);
            continue;
        }
        if asked_since_or_want(group.first, group.last, mark) {
            reserved(7, 1);
            shared_count(0, 1);
            shared_count(2, (group.last - group.first) as u64);
            reservation::keep(&mut kept, held);
            continue;
        }
        reserved(1, 1);
        reserved(2, held.len() as u64);
        // (View memory read-only by our hand: the kernel would refuse.)
        let refused = light() && PROTECTED.any(group.first, group.last);
        match if refused { Err(Vec::new()) } else { ask_cold(group.first, group.last) } {
            Ok(pages) => {
                written.extend(pages);
                reservation::keep(&mut kept, held);
            }
            Err(pages) => {
                // (What was answered before the refusal was reset: noted all
                // the same, under the asking's number.)
                written.extend(pages);
                if held.len() < 2 {
                    continue;
                }
                reserved(5, 1);
                for &(first, last) in held {
                    if light() && PROTECTED.any(first, last) {
                        continue;
                    }
                    reserved(6, 1);
                    match ask_cold(first, last) {
                        Ok(pages) => {
                            written.extend(pages);
                            kept.push((first, last));
                        }
                        Err(pages) => written.extend(pages),
                    }
                }
            }
        }
    }
    note_hot(&written);
    let mut j = journal_mut();
    // One number for the pass, taken with every range still held: no other
    // asking came between the answers and their notes.
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !kept.is_empty();
    KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    j.ahead.set(kept);
    drop(j);
    // Noted: known as asked from now on.
    stamps_publish();
}

/// [`ask_once`] after its [`ask_ahead`]: what that left to `writes`, and the
/// asking stands. With `mark` ([`ask_shared`]), a range asked about since
/// the submission's mark is not asked again.
fn ask_rest(ranges: &[(usize, usize)], mark: u64) {
    let _all = Asking::hold_all();
    let mut ahead = {
        let mut j = journal_mut();
        ahead_moved();
        std::mem::replace(&mut j.ahead, Ahead::new())
    };
    // (With [`refresh_skip`]: what `ask_ahead` asked is looked up in `ahead`,
    // sorted, what is asked here in `added`.)
    let skip = refresh_skip();
    let mut added = Added::default();
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (run 76: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    let mut written = Vec::new();
    for &(start, end) in ranges {
        if start >= end || published(start, end) {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        let held = if skip {
            ahead.holds(first, last) || added.holds(first, last)
        } else {
            ahead.ranges.iter().any(|&(a, b)| a <= first && last <= b)
        };
        // (`ask_shared`: as for the runs left out ahead.)
        let shared = !held && asked_since_or_want(first, last, mark);
        if shared {
            shared_count(1, 1);
            shared_count(2, (last - first) as u64);
            if skip {
                added.add(first, last);
            } else {
                ahead.ranges.push((first, last));
            }
        } else if !held {
            if mark != 0 {
                shared_count(3, 1);
            }
            match ask_cold(first, last) {
                Ok(pages) => {
                    written.extend(pages);
                    if skip {
                        added.add(first, last);
                    } else {
                        ahead.ranges.push((first, last));
                    }
                }
                Err(pages) => written.extend(pages),
            }
        }
    }
    note_hot(&written);
    let mut j = journal_mut();
    // A number of its own, and the one this asking stands under: between
    // the two parts another thread may have asked about a range of the
    // second, copied it, and the title written it since. Under the first
    // part's number that write was older than the copy, and never copied.
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    let mut ahead = ahead.take();
    ahead.extend(added.by_first);
    j.kept = !ahead.is_empty();
    KEPT.store(j.kept, std::sync::atomic::Ordering::Release);
    j.ahead.set(ahead);
    drop(j);
    // Noted: known as asked from now on.
    stamps_publish();
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    #[cfg(feature = "diagnostics")]
    RUN_ENDED.store(false, std::sync::atomic::Ordering::Relaxed);
    if !KEPT.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        KEPT.store(false, std::sync::atomic::Ordering::Release);
        j.ahead.clear();
    }
}

/// Whether the ranges a submission's one asking covered are asked about
/// again by a thread of its own as soon as the submission's refreshes are
/// done, while the submission's card copies and send are still under way
/// (`VICTORY_ASK_AHEAD_NEXT=1`; off by default; with `VICTORY_AB` naming it,
/// on and off while the title runs). The next submission mostly refreshes the
/// same copies: its own asking then finds only what was written since.
///
/// A kernel asking costs some 1.4 microseconds per page it finds written and
/// resets (see [`early`]), and the first submission that refreshes the big
/// heap stood 8 to 10 ms in one call. mobdon/RustXenon PR 167 takes its
/// guest write watch off the draw thread, per span as it is queued (about
/// 2.3 ms a frame there; 53.0/54.3 -> 56.6/57.6 fps with three other
/// branches); research 2026-11-28, `docs/cpu-research/07-dirty-tracking.md`
/// design A.
///
/// What is done is less than that design: what it finds goes into the journal
/// under an asking number of its own, as any thread's asking does ([`writes`],
/// the ask-early thread), and the next submission still makes its own asking.
/// Nothing is seen later than before: a page found here counts as written
/// after every copy taken before, and one written after it is found by the
/// next asking. It moves the pages' part of the next asking off the
/// submitting thread, not its calls. Letting this asking stand for the next
/// submission instead (no asking of its own) would need to know that nothing
/// of ours wrote title memory since without telling the journal: copies after
/// a `Run` step (with no asking standing, [`wrote`] notes nothing), the
/// relay's copy-back and read-backs, flights settled at the next
/// submission's start. That is not done here. With [`ask_shared`] these
/// askings are known as asked like any other's ([`stamps_publish`]), and that
/// switch's marks and floors decide whether one of them may serve a
/// submission queued before it (with `VICTORY_ASYNC_SUBMIT`, the next one
/// often is). Its askings stop as soon as a
/// submission's asking stands ([`KEPT`]), take only the ranges they ask about
/// (not [`Asking::hold_all`]), and wait for any other with
/// `VICTORY_ASK_SERIAL=1` as every asking does.
fn ask_next_on() -> bool {
    crate::asked!("VICTORY_ASK_AHEAD_NEXT")
}

/// Since the last frame line ([`ask_next`]): rounds asked, kernel askings,
/// 4 KiB pages found written, nanoseconds.
#[cfg(feature = "diagnostics")]
static NEXT_ASKS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// [`NEXT_ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn next_asks() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| NEXT_ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether [`ask_next`] is on, for the frame line.
#[cfg(feature = "diagnostics")]
pub(crate) fn ask_next_said() -> bool {
    ask_next_on()
}

/// The ranges of the last submission's asking for [`ask_next`]'s thread (the
/// last given wins), and the word that there are some.
static NEXT: (Mutex<Option<Vec<(usize, usize)>>>, Condvar) = (Mutex::new(None), Condvar::new());

/// With [`ask_next_on`], after a submission's one asking ended
/// ([`ask_once_end`]): `ranges` (those of its asking) are asked about again
/// on a thread of its own.
pub(crate) fn ask_next(ranges: &[(usize, usize)]) {
    if ranges.is_empty() || !once() || !ask_next_on() {
        return;
    }
    let mut next = NEXT.0.lock().unwrap_or_else(|e| e.into_inner());
    match next.as_mut() {
        Some(there) => {
            there.clear();
            there.extend_from_slice(ranges);
        }
        None => *next = Some(ranges.to_vec()),
    }
    drop(next);
    NEXT.1.notify_one();
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-next".into()).spawn(asking_next);
    });
}

/// [`ask_next`]'s thread.
fn asking_next() {
    loop {
        let ranges = {
            let mut next = NEXT.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(ranges) = next.take() {
                    break ranges;
                }
                next = NEXT.1.wait(next).unwrap_or_else(|e| e.into_inner());
            }
        };
        #[cfg(feature = "diagnostics")]
        let began = std::time::Instant::now();
        // As [`ask_ahead`] gathers them: not view memory known by its bits.
        let mut pieces: Vec<(usize, usize)> = ranges
            .iter()
            .filter(|r| r.0 < r.1 && !published(r.0, r.1))
            .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
            .collect();
        pieces.sort_unstable();
        let (mut asked, mut found) = (0u64, 0u64);
        for (from, to) in next_runs(&pieces) {
            if !ask_next_run(&pieces[from..to], &mut asked, &mut found) {
                break;
            }
        }
        #[cfg(feature = "diagnostics")]
        {
            use std::sync::atomic::Ordering::Relaxed;
            NEXT_ASKS[0].fetch_add(1, Relaxed);
            NEXT_ASKS[1].fetch_add(asked, Relaxed);
            NEXT_ASKS[2].fetch_add(found, Relaxed);
            NEXT_ASKS[3].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        }
        #[cfg(not(feature = "diagnostics"))]
        let _ = (asked, found);
    }
}

/// Of `pieces` (page ranges in order), the runs [`ask_ahead`] would ask in
/// one kernel call each (closer than [`AHEAD_GAP`], at most [`AHEAD_MAX`]
/// long), as places `[from, to)` in `pieces`.
fn next_runs(pieces: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len() && pieces[k].0 <= last + AHEAD_GAP && last.max(pieces[k].1) - first <= AHEAD_MAX {
            last = last.max(pieces[k].1);
            k += 1;
        }
        runs.push((i, k));
        i = k;
    }
    runs
}

/// One kernel asking for `pieces` (page ranges in order), held as
/// [`writes`] holds its range, the pages found noted under an asking of their
/// own; by halves if the kernel refuses (two reservations, memory not
/// watched; what it answered before is noted all the same). `false` once a
/// submission's asking stands: it asks for itself.
fn ask_next_run(pieces: &[(usize, usize)], asked: &mut u64, found: &mut u64) -> bool {
    let Some(first) = pieces.first().map(|p| p.0) else {
        return true;
    };
    if KEPT.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    let held = Asking::hold(first, last);
    // (A submission's asking that came meanwhile waited for the hold.)
    if KEPT.load(std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    // As every asking: hot pages left out ([`ask_cold`]), what was answered
    // noted, then known as asked ([`stamps_publish`], `ask_shared`).
    let answer = ask_cold(first, last);
    let pages = match &answer {
        Ok(pages) | Err(pages) => pages,
    };
    *asked += 1;
    *found += pages.iter().map(|p| u64::from(p.1.count_ones())).sum::<u64>();
    if !pages.is_empty() {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in pages {
            j.note(page, parts, now);
        }
    }
    stamps_publish();
    drop(held);
    match answer {
        Err(_) if pieces.len() > 1 => {
            let (a, b) = pieces.split_at(pieces.len() / 2);
            ask_next_run(a, asked, found) && ask_next_run(b, asked, found)
        }
        _ => true,
    }
}

#[cfg(test)]
mod next_tests {
    use super::{AHEAD_GAP, AHEAD_MAX, next_runs};

    /// The next submission's ranges are asked in the runs `ask_ahead` makes:
    /// pieces closer than the gap together, none longer than the most.
    #[test]
    fn the_next_asking_runs_as_ask_ahead() {
        let pieces = [(0, 2), (3, 5), (5 + AHEAD_GAP, 6 + AHEAD_GAP), (7 + 3 * AHEAD_GAP, 8 + 3 * AHEAD_GAP), (9 + 3 * AHEAD_GAP, 10 + 3 * AHEAD_GAP)];
        assert_eq!(next_runs(&pieces), [(0, 3), (3, 5)]);
        assert!(next_runs(&[]).is_empty());
        let long = [(0, AHEAD_MAX / 2), (AHEAD_MAX / 2, AHEAD_MAX), (AHEAD_MAX, AHEAD_MAX + 1)];
        assert_eq!(next_runs(&long), [(0, 2), (2, 3)]);
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    if len == 0 || !KEPT.load(std::sync::atomic::Ordering::Acquire) {
        // (Not noted: the kernel is to be asked about it, `ask_shared`.)
        we_wrote(at, len);
        return;
    }
    let mut j = journal_mut();
    if !j.kept || len == 0 {
        drop(j);
        we_wrote(at, len);
        return;
    }
    let now = next_asking();
    // What is copied from now on counts as copied after these writes (fork
    // PR 410): answers older than the writes in them made every refresh
    // until the next asking copy the pages again.
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.note(other / PAGE, WHOLE, now);
        }
    }
}

/// The blocks of `[at, at + len)` whose pages the title shows at other
/// addresses too, and there.
fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() || len == 0 {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere(at / BLOCK * BLOCK, at.saturating_add(len))
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`]. Adds what was
/// asked to `asked` and the pages found written to `written`.
fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    match ask_cold(first, last) {
        Ok(pages) => {
            written.extend(pages);
            asked.push((first, last));
            return;
        }
        // (What was answered before the refusal was reset: noted all the
        // same, under the asking's number.)
        Err(pages) => written.extend(pages),
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written);
    ask_run(b, asked, written);
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    j.ahead
        .holds(first, last)
        .then(|| (j.ahead_asked, j.written.range(first..last).map(|(&p, &w)| (p, w)).collect()))
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    let mut pages = Vec::new();
    let now = writes_into(start, end, guarded, &mut pages)?;
    Some((now, pages))
}

/// Whether [`with_writes`] answers into a buffer of the thread's, kept from
/// one refresh to the next (on by default, `VICTORY_REFRESH_SCRATCH=0` off;
/// with `VICTORY_AB` naming it, on and off while the title runs); and whether
/// a submission's flushes leave the ranges for [`ask_ahead`] ungathered while
/// the submission's one asking stands ([`asking_stands`]), as they did only
/// with `VICTORY_NOTHING_NEW_BATCH`: `ask_ahead` would ask nothing for them.
///
/// After stellarr-studio/kelvaroq patch 0053 (`VICTORY_REFRESH_SCRATCH`, on
/// there; their approach after XCL c55783e): their profile of the submitting
/// thread found vectors growing while asking which pages each copy needs,
/// and a second list of ranges built and sorted at every flush only to be
/// dropped under the journal's lock. (This tree already took that list's
/// sort out with `VICTORY_REFRESH_SKIP`, and the guards' clean ranges are
/// counted without a list.) The same answers: the pages and numbers are
/// those [`writes`] gives.
pub(crate) fn refresh_scratch() -> bool {
    crate::toggled!("VICTORY_REFRESH_SCRATCH")
}

/// [`writes`] of `[start, end)` handed to `use_pages`, with [`refresh_scratch`]
/// in a buffer the thread keeps (a call made inside `use_pages` gets one of
/// its own).
pub(crate) fn with_writes<T>(start: usize, end: usize, guarded: bool, use_pages: impl FnOnce(u64, &[(usize, u64)]) -> T) -> Option<T> {
    thread_local! {
        static PAGES: std::cell::RefCell<Vec<(usize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    if refresh_scratch() {
        return PAGES.with(|pages| match pages.try_borrow_mut() {
            Ok(mut pages) => {
                let now = writes_into(start, end, guarded, &mut pages)?;
                Some(use_pages(now, &pages))
            }
            Err(_) => writes(start, end, guarded).map(|(now, pages)| use_pages(now, &pages)),
        });
    }
    writes(start, end, guarded).map(|(now, pages)| use_pages(now, &pages))
}

/// [`writes`], the pages into `out` (emptied first; left as it was where
/// `None`).
fn writes_into(start: usize, end: usize, guarded: bool, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let of = |j: &Journal, out: &mut Vec<(usize, u64)>| {
        out.clear();
        out.extend(j.written.range(first..last).map(|(&p, &w)| (p, w)));
    };
    // Asked ahead with the submission's other ranges: the journal has it.
    let ahead = |j: &Journal, out: &mut Vec<(usize, u64)>| {
        j.ahead.holds(first, last).then(|| {
            of(j, out);
            j.ahead_asked
        })
    };
    if let Some(known) = ahead(&journal(), out) {
        return Some(known);
    }
    // Read-only since an asking noted it: the bits first, then the journal.
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        let j = journal();
        let now = next_asking();
        of(&j, out);
        return Some(now);
    }
    // Asked, and the answer noted, with the range held: nothing else asks
    // about any of it in between.
    let _range = Asking::hold(first, last);
    if let Some(known) = ahead(&journal(), out) {
        return Some(known);
    }
    let mut guards_asked = false;
    // (View memory read-only by our hand: the kernel would refuse.)
    let refused = guarded && light() && PROTECTED.any(first, last);
    let pages = match if refused { Err(Vec::new()) } else { ask_cold(first, last) } {
        Ok(pages) => pages,
        Err(partly) => {
            // (Refused after a part was answered, around hot pages: that
            // part was reset, and is noted before the guards are asked.)
            if !partly.is_empty() {
                let mut j = journal_mut();
                let now = next_asking();
                for &(page, parts) in &partly {
                    j.note(page, parts, now);
                }
            }
            stamps_publish();
            guards_asked = true;
            if !guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            // (Each block whole, but for the pages write faults opened alone,
            // `VICTORY_GUARD_PAGES`.)
            let written = guard_parts(first * PAGE, last * PAGE);
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        // Nothing to note: the others may go on reading. (Known as asked
        // from now on, `ask_shared`.)
        stamps_publish();
        let j = journal();
        let now = next_asking();
        of(&j, out);
        return Some(now);
    }
    let answer = {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        of(&j, out);
        now
    };
    // Its pages noted: known as asked from now on (`ask_shared`).
    stamps_publish();
    // Noted: what the guards made clean of it is known by its bits from
    // now on. (The range is still held: no other asking of any of it came
    // between.)
    if guards_asked && light() {
        publish(&pages.iter().map(|p| p.0).collect::<Vec<_>>());
    }
    Some(answer)
}

/// Whether nothing of `[start, end)` was written that a copy with the notes
/// `copied` (the asking after which each page from page `base` on was taken)
/// and `ranged` (the asking after which a range that holds this one was
/// taken whole, or 0) does not hold, as [`writes`] would answer with nothing
/// asked: the submission's asking covers the range, or its blocks are known
/// by their bits. `false` if something would have to be asked.
pub(crate) fn nothing_new(start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // The bits first, then the journal, as in `writes`.
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let j = journal();
    if !known && !j.ahead.holds(first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
        return false;
    };
    if !(ranged != 0 || taken.iter().all(|&at| at != 0)) {
        return false;
    }
    // One page (most refreshes of small buffers): a look-up, not a walk
    // (`VICTORY_NOTHING_NEW_BATCH`; trustno1-coder/VIctory-NVIDIA pull
    // request 1278, qlfu). The same answer.
    if last - first == 1 && crate::shadow::checks::batched() {
        return j.written.get(&first).is_none_or(|&write| write <= taken[0].max(ranged));
    }
    j.written.range(first..last).all(|(&page, &write)| write <= taken[page - first].max(ranged))
}

/// Whether the submission's asking still stands ([`ask_once`]), without a
/// lock: callers that only gather ranges for [`ask_ahead`], which then asks
/// nothing, leave them ungathered (trustno1-coder/VIctory-NVIDIA pull
/// request 1278).
pub(crate) fn asking_stands() -> bool {
    KEPT.load(std::sync::atomic::Ordering::Acquire)
}

/// Counted up, under the journal's write lock, at every change of
/// [`Journal::ahead`]: [`held_now`]'s copy of the ranges holds while it is
/// the same.
static AHEAD_MOVED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn ahead_moved() {
    AHEAD_MOVED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// [`Journal::ahead`]'s ranges as of a count of [`AHEAD_MOVED`], sorted by
/// their first page, each with the furthest end of it and all before it
/// (as [`Ahead::holds`] keeps them); made once per change, by whichever
/// thread asks first.
#[allow(clippy::type_complexity)]
static AHEAD_NOW: Mutex<(u64, Option<std::sync::Arc<[(usize, usize)]>>)> = Mutex::new((0, None));

thread_local! {
    /// This thread's [`AHEAD_NOW`].
    static AHEAD_HERE: std::cell::RefCell<(u64, Option<std::sync::Arc<[(usize, usize)]>>)> = const { std::cell::RefCell::new((0, None)) };
}

/// Whether the journal holds every write of `[start, end)` the kernel had
/// when the submission's asking was made, or its blocks are known by their
/// bits: the first half of [`nothing_new`]'s question, the same answer, and
/// in the common case without the journal's lock (`VICTORY_REFRESH_STAMPS`,
/// `crate::shadow::checks`). The asked ranges are copied once per change.
pub(crate) fn held_now(start: usize, end: usize) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    if published(start, end) {
        return true;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let moved = AHEAD_MOVED.load(SeqCst);
    AHEAD_HERE.with_borrow_mut(|here| {
        if here.0 != moved || here.1.is_none() {
            let mut now = AHEAD_NOW.lock().unwrap_or_else(|e| e.into_inner());
            if now.0 != moved || now.1.is_none() {
                let j = journal();
                // (Counted under the write lock: as it stands while this
                // one is held.)
                let at = AHEAD_MOVED.load(SeqCst);
                let mut sorted = j.ahead.ranges.clone();
                drop(j);
                sorted.sort_unstable();
                let mut furthest = 0;
                for range in &mut sorted {
                    furthest = furthest.max(range.1);
                    range.1 = furthest;
                }
                *now = (at, Some(sorted.into()));
            }
            *here = (now.0, now.1.clone());
        }
        // (A change since the copy was made: as if asked before it.)
        if here.0 != moved {
            return false;
        }
        let Some(sorted) = here.1.as_deref() else {
            return false;
        };
        let before = sorted.partition_point(|&(a, _)| a <= first);
        before > 0 && last <= sorted[before - 1].1
    })
}

/// The journal held for reading, for [`JournalRead::nothing_new_least`]: a
/// batch of checks takes the lock once (`VICTORY_NOTHING_NEW_BATCH`; port of
/// trustno1-coder/VIctory-NVIDIA pull request 1373, qlfu).
pub(crate) struct JournalRead(std::sync::RwLockReadGuard<'static, Journal>);

pub(crate) fn journal_read() -> JournalRead {
    JournalRead(journal())
}

impl JournalRead {
    /// [`nothing_new`] with one asking, `least`, for all pages of `[start,
    /// end)`: the least after which the copy took any of them (0: false).
    /// Yes only where [`nothing_new`] would say yes too; it may say no where
    /// that says yes (pages taken at different askings), and the caller asks
    /// that then.
    pub(crate) fn nothing_new_least(&self, start: usize, end: usize, least: u64) -> bool {
        if least == 0 {
            return false;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        let known = published(start, end);
        #[cfg(feature = "diagnostics")]
        if known {
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
        }
        let j = &*self.0;
        if !known && !j.ahead.holds(first, last) {
            return false;
        }
        if last - first == 1 {
            j.written.get(&first).is_none_or(|&write| write <= least)
        } else {
            j.written.range(first..last).all(|(_, &write)| write <= least)
        }
    }
}

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        // (Counted apart by the guards' line: `crate::classes::shut_by`.)
        #[cfg(feature = "diagnostics")]
        let _heap = crate::classes::asker(crate::classes::Asker::Heap);
        let pages = if heap_ask_lines() { writes_by_lines(from, to) } else { writes(from, to, true).map(|(_, pages)| pages) };
        let Some(pages) = pages else {
            return Vec::new();
        };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(&page).copied();
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            // Keep partial pages dirty: the caller has not taken the rest.
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.insert(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        // Of a page taken before, the parts written since, where they are
        // known (`VICTORY_TAKE_PARTS=0`: the page).
        let parts = if crate::toggled!("VICTORY_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            let mut parts = if last == 0 { WHOLE } else { parts };
            while parts != 0 {
                let first = parts.trailing_zeros() as usize;
                let past = first + (!(parts >> first)).trailing_zeros() as usize;
                parts &= if past >= PARTS { 0 } else { u16::MAX << past };
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past.min(PARTS) * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

/// Whether a [`Tracked::take`] asks about its range a line of the guards'
/// notes (64 blocks, a word of [`PUBLISHED`]) at a time, the lines nothing
/// wrote since an asking noted them apart from the rest
/// (`VICTORY_HEAP_ASK_LINES=1`; off by default: the range in one asking, as
/// before; with `VICTORY_AB` naming it, on and off while the title runs).
///
/// A round of the descriptor heaps' records ([`crate::descriptor::sync_heaps`])
/// asked about all of a heap each time: one hold of it all ([`Asking`]), and
/// walks over all its lines, every stripe's lock taken beside the title's
/// write faults, for the few blocks a round finds written. Upstream measured
/// 28 ms a frame of asking for 327 blocks.
///
/// What a line known by its bits answers is what [`writes`] of it answers,
/// from the journal and with nothing guarded again. A write after the look
/// leaves its block open and unpublished: the next take asks about its line.
/// The look only splits the range; each run is asked as [`writes`] asks, so
/// a line that stopped being known after the look is asked about as before.
///
/// Ported from trustno1-coder/VIctory-NVIDIA pull request 4653 (101Leafy,
/// fe909ee1; on there), without its call to the heap hooks before the look:
/// [`published`], which every run's asking goes through, tells them first.
fn heap_ask_lines() -> bool {
    crate::asked!("VICTORY_HEAP_ASK_LINES")
}

/// [`writes`]' pages of view memory `[from, to)` ([`heap_ask_lines`]): of
/// each run of lines alike, known by their bits or not, one asking, in order.
fn writes_by_lines(from: usize, to: usize) -> Option<Vec<(usize, u64)>> {
    let whole = || writes(from, to, true).map(|(_, pages)| pages);
    if !light() {
        return whole();
    }
    let (first, last) = (from / BLOCK, to.div_ceil(BLOCK));
    let known = |word: usize| {
        let these = in_word(word * 64, first, last);
        PUBLISHED.word(word) & !BESIDE.word(word) & these == these
    };
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut word = first / 64;
    while word * 64 < last {
        let alike = known(word);
        let mut past = word + 1;
        while past * 64 < last && known(past) == alike {
            past += 1;
        }
        runs.push(((word * 64 * BLOCK).max(from), (past * 64 * BLOCK).min(to)));
        word = past;
    }
    if runs.len() < 2 {
        return whole();
    }
    let mut pages = Vec::new();
    for (start, end) in runs {
        match writes(start, end, true) {
            Some((_, found)) => pages.extend(found),
            // (What the runs before guarded again is noted in the journal,
            // which the whole range's asking reads.)
            None => return whole(),
        }
    }
    Some(pages)
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Whether the refreshes of host copies go the light way
/// (`VICTORY_LIGHT_REFRESH=0`: as before): view memory nothing wrote since
/// it was last asked about is known by its bits ([`PUBLISHED`]), a copy
/// nothing of whose range changed is told so before any thread is woken
/// for it (`crate::host`, `Shadow::nothing_new`), and the ends of a range,
/// pages the range holds in part, are not copied again at every refresh
/// (`Shadow::copy_stale`).
///
/// A frame asked about view memory some 1,500 times, for nearly all of it
/// to hear that nothing was written, on up to seven threads at once, each
/// asking under the guards' one lock and behind [`ASKING`]'s: 94 ms a frame
/// of all threads' time (run record-1), most of it waiting.
pub(crate) fn light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIGHT_REFRESH").is_none_or(|v| v != "0"))
}

/// A bit per block of the address space, in pieces made when first needed
/// and never let go.
struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);

/// The bits of 4 GiB.
type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];

impl Bits {
    const WORDS: usize = 1 << 10;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a piece made by `set`, which is never freed.
        unsafe { piece.as_ref() }
    }

    fn set(&self, block: usize) {
        self.swap_on(block);
    }

    /// Sets it; whether it was set already (so too of a block outside the
    /// address space, which has no bit). (From trustno1-coder/VIctory-NVIDIA
    /// 3f55056, readmet3xt-lab: [`OPENING`] is owned by the fault that sets it.)
    fn swap_on(&self, block: usize) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let Some(place) = self.0.get(word / Bits::WORDS) else {
            return true;
        };
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        self.piece(word).is_none_or(|piece| piece[word % Bits::WORDS].fetch_or(bit, SeqCst) & bit != 0)
    }

    /// Sixty-four of them.
    fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Whether it was set, and is no more.
    fn take(&self, block: usize) -> bool {
        self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word)
                .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
        }
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            // Ahead of the protection's change, and seen by whoever the
            // writer tells of its write.
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Clears those of `[first, last)`.
    fn clear_all(&self, first: usize, last: usize) {
        // (No bit past the address space's end.)
        let last = last.min(Bits::PIECES * Bits::WORDS * 64);
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    piece[word % Bits::WORDS].fetch_and(!mask, std::sync::atomic::Ordering::SeqCst);
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
    }

    /// Whether a bit of `[first, last)` is set.
    fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    /// Whether the bits of all of `[first, last)` are set (not so of none).
    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

/// The blocks that are read-only by our hand, not written since, and of
/// which the journal holds every write from before that: for those, what
/// [`writes`] answers is in the journal, and neither the kernel, nor the
/// guards' lock, nor [`ASKING`] need be asked.
///
/// Why that is so: a block's bit is set under the guards' lock while the
/// block is clean, by the asking that made it clean, after that asking noted
/// in the journal what it found ([`publish`]). It is cleared under the same
/// lock, before the block becomes writable again ([`open`]) or is forgotten
/// ([`title_memory_remapped`]). So while the bit is set nothing can have
/// written the block through this address, and who sees the bit and looks
/// at the journal after that finds every earlier write in it. A write that
/// comes while the bit is looked at is no different from one that comes just
/// after an asking: the next asking finds the block open.
///
/// So too for the blocks of placeholders that were copied as zeros
/// (`Guards::held`): nothing can be there before the runtime maps it, and
/// it tells of that ([`title_memory_remapped`]) before the title is.
static PUBLISHED: Bits = Bits::new();

/// The blocks read-only by our hand, or about to be: set under the guards'
/// lock ahead of the protection, cleared under it when the block is open
/// again. Who finds none set has no guard to open and need not wait for the
/// lock ([`writing`]): some 700 pieces a frame are landed in memory that is
/// no view.
static PROTECTED: Bits = Bits::new();

/// The blocks the title's bytes were put in beside their guards
/// ([`put_beside`]) and that no asking has told as written since. Such a
/// block is as it was else: read-only, clean, and an asking that finds its
/// bit here takes the bit and tells it as written.
///
/// The bit is set when the bytes are in, at every view of the page, and
/// [`PUBLISHED`]'s is cleared after that. So an asking either finds the bit
/// or came before the title's thread went on from its write; and who takes
/// the bit reads the bytes after.
///
/// A write fault that opens a block without the guards' lock
/// ([`open_unlocked`]) sets it as well, for the block and for every other
/// view of its page, before the block can be written: those are told as
/// written by the next asking that finds them, as these are, whatever the
/// guards' notes of them still say. A change of what the address shows
/// ([`title_memory_remapped`], [`title_memory_unmapping`]) forgets the bit:
/// the block is told as written then anyway.
static BESIDE: Bits = Bits::new();

// Write faults without the guards' lock (`VICTORY_FAULT_UNLOCKED`): ported
// from trustno1-coder/VIctory-NVIDIA 3f55056817bfc596fc81bafa68f2f263172f4a65
// (readmet3xt-lab, 26 Nov 2026), with the fix for that repository's issue 817
// by Machad3x (Machad3x/VIctory-nvidia-RTX 3175c5dc9eed2d1ec30fd2dc3a2a21a0b1879425,
// as ported in its pull request 834 by GRG-DA, 48afe3e8 and fd31efd1: `took`),
// and on by default as in its pull request 516 (henriazz10, f5bde6b5 and
// e29efec1). Adapted: `VICTORY_GUARD_HOT` came later ([`guard_hot`]),
// no soft views (516's `soft_runs` change has nothing to act on), and
// `guards` keeps this tree's spin (`take_guards`).

/// The blocks a write fault is opening, or has opened, without the guards'
/// lock ([`open_unlocked`]), until the next holder of the lock has brought
/// the guards' notes of them up to date ([`settle`]); the fault that sets a
/// block's bit owns it, and a fault that finds it set goes the locked way.
/// Such a block is told as written at every asking and left as it is: it is
/// not made read-only, nor noted clean or published, nor counted read-only
/// for another view of its page ([`protect_alias`]).
///
/// Why no write is missed: the fault sets this bit and [`BESIDE`]'s, and
/// clears [`PUBLISHED`]'s, all before the block is writable. Until the notes
/// are settled the guards may still have the block read-only and clean: who
/// relies on those notes under the lock (an asking, [`publish`], a guard of
/// another view) looks at this bit first, and who notes the block published
/// looks at it after, and takes the note back if it is set, as for
/// `BESIDE`. Whoever asks by the bits alone finds `PUBLISHED`'s cleared or
/// `BESIDE`'s set, as for bytes put in beside the guard. The fault is
/// settled under the lock by whoever takes it next, before anything else
/// (`guards`): a write the title makes after the fault, and before it asks
/// for anything to be taken, is in the guards' notes when the asking is.
static OPENING: Bits = Bits::new();

/// Of the blocks in [`OPENING`], those a fault's change of protection has
/// made read-write ([`open_unlocked`], the neighbours it opens with the
/// block too): read-write from then until the fault is settled, since
/// nothing makes a block of `OPENING` read-only. Set after the change and
/// before the fault's entries are queued; cleared by [`settle`] before
/// `OPENING`'s bit is, so a block's bit here is never set without that one.
///
/// For the other faults on the same block, which wait for its opener
/// ([`open_done`]): they asked Windows whether the address was writable
/// (`writable`: `QueryWorkingSetEx`, else `VirtualQuery`) every few hundred
/// spins, a question that waits for the address space behind the opener's
/// change of protection. Here such waits came 126.9 times a frame, 3.46 ms
/// in all on the title's threads (27 us each), against 423 opens without
/// the lock taking 2.99 ms (7 us each). Upstream (#1908, FoxHound timelines
/// in a cutscene) the question took 0.3 to 0.4 ms a call, 35 to 46 calls a
/// frame, 11 to 15 ms a frame. The bit answers it.
///
/// From trustno1-coder/VIctory-NVIDIA#1908 by Nosheboo (7fcac7f1),
/// itself ported from `readmet3xt-lab/foxhound` 4349ab56 (GPL-3.0).
static OPEN_DONE: Bits = Bits::new();

/// The other views of the pages of the blocks in [`OPENING`]: written by way
/// of a view a fault opened, and read-only still. Told as written at every
/// asking, and not noted clean or published, until the fault is settled,
/// which takes their clean notes.
static TOLD: Bits = Bits::new();

/// The blocks in `Guards::aliased`, for a fault that takes no lock: one that
/// finds its block's bit here tells the other views of its page as written,
/// as [`open`] does; one that does not, opens its block alone. The bit is
/// set before [`protect_alias`] looks at [`OPENING`]'s, and a fault sets that
/// before it looks here: of a fault and a guard that counts the block
/// read-only for another view, one sees the other.
static ALIASED: Bits = Bits::new();

/// A block a write fault opened without the guards' lock, when, the other
/// views of its page it told as written ([`TOLD`]), [`guard_hot`] as the
/// faulting thread found it, and whether that fault's own protection change
/// made it writable (`took`).
struct Opened {
    block: usize,
    at: std::time::Instant,
    others: Vec<usize>,
    hot: Option<std::time::Duration>,
    /// The fault made the block writable; false when another fault opened it
    /// and it was settled in between, so a newer guard must be kept.
    took: bool,
}

/// How many [`Opened`] are not settled yet ([`settle`]), in all the lists
/// they wait in (`stripes::push`: one a stripe of the guards, and one for
/// those whose other views lie in other stripes).
static TO_SETTLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

// The guards' notes by 4 MiB stripe, and their lock a gate that one holder
// takes alone or, with `VICTORY_GUARD_SHARDS`, holders of different stripes
// share (ported from Androtim).
mod stripes;

// Guards by the 4 KiB page: a write fault opens the page it wrote, and the
// asking tells and guards again those pages alone (`VICTORY_GUARD_PAGES`,
// ported from SandBar-developer).
mod pages;

/// Diagnostics for [`pages`]' line: of the pages a refresh of `[from, to)` of
/// a copy of guarded memory takes again (`again`: page number and the asking
/// it took it at), with the parts of each the journal has as written since
/// (`parts`), the bytes, and of those the bytes on those parts.
#[cfg(feature = "diagnostics")]
pub(crate) fn guard_pages_taken(again: &[(usize, u64)], parts: &[u16], from: usize, to: usize) {
    pages::taken(again, parts, from, to);
}

/// The blocks whose protection we made read-only and nothing has made
/// writable since: set after the change succeeded ([`protect_here`],
/// [`protect_alias`]), cleared when a protection of theirs is about to
/// change again (ahead of making them read-only, before any opening: a
/// fault's, [`unguard`]'s), when the runtime unmaps them, and when a fault's
/// opening is settled. Only a wider open reads it ([`open_unlocked`],
/// `VICTORY_GUARD_OPEN_KB`, `VICTORY_GUARD_ADAPT`): a neighbour of the
/// faulting block is opened with it only if this bit is taken, by the fault
/// that holds the neighbour's [`OPENING`] bit, so the neighbour is read-only
/// by our hand when the one change of protection makes it writable.
///
/// Why taking the bit is enough: a guard that makes the block read-only again
/// needs the guards' lock and a block that is not protected in their notes
/// and not being opened; one with this bit set is protected in them until a
/// settling or [`unguard`] takes it out, and both clear the bit first. The
/// one moment the bit can be set on a writable block (a fault opens the block
/// between the guard's change and its setting the bit) is while that fault
/// holds the block's [`OPENING`] bit, which another fault must win before it
/// looks here, and its settling clears this bit. Kept whether or not the
/// switches are on, so `VICTORY_AB` can turn them on at any time.
static SHUT: Bits = Bits::new();

// Wider opens and fewer re-guards (`VICTORY_GUARD_OPEN_KB`,
// `VICTORY_GUARD_ADAPT`, `VICTORY_GUARD_BATCH`): the range logic, tested
// on any host.
mod widen;

/// How many blocks a write fault opens at most, the faulting one and its
/// neighbours in the same `width`-aligned group of the same view, where they
/// are read-only by our hand and alike ([`SHUT`], none with other views of
/// its page, none another thread is opening) and one change of protection
/// can open them together (`VICTORY_GUARD_OPEN_KB=<KiB>`, rounded down to a
/// power of two of 64 KiB blocks, 4,096 at most; off unless given, 256 when
/// only `VICTORY_AB` names it, which turns it on and off while the title
/// runs). 1: the faulting block alone, as before.
///
/// From Xenia (xenia-project/xenia `src/xenia/gpu/shared_memory.cc`,
/// `SharedMemory::MemoryInvalidationCallback`): it opens the faulting page's
/// 256 KiB-aligned group up to pages the GPU wrote; a title that fills
/// memory in order went from 3 ms of CPU a frame with 64 KiB opens to 0.7 ms
/// with 256 KiB there. Kelvaroq's 60 s profile across threads here had
/// `NtProtectVirtualMemory` at 160 ms a second.
///
/// What it costs: every block opened counts as written, as the faulting one
/// does (its [`BESIDE`] bit set and [`PUBLISHED`]'s cleared before it is
/// writable, told as written while its opening is unsettled, not clean after,
/// resting [`rest`] as a block a fault opened). A neighbour the title does
/// not write is copied whole (64 KiB, some 6-10 us with its compare for the
/// card) at each refresh that takes it while it rests, and guarded again in
/// the same change as the blocks next to it where they are guarded together.
/// A neighbour it does write saves a fault (the exception's trip, some 3-5
/// us, and a change of protection, some 5) on the title's thread and,
/// where it is guarded apart, a change on the asking one. So it pays for
/// writers in order and costs for scattered ones: compare faults a frame,
/// protection changes and bytes copied a frame with it on and off, and use
/// [`adapt`] where the two are mixed.
fn open_width() -> usize {
    #[cfg(test)]
    {
        WIDTH_IN_TEST.get().max(1)
    }
    #[cfg(not(test))]
    {
        // (Read once, the switch's bit too: this is asked in write faults.)
        static BLOCKS: std::sync::OnceLock<(usize, Option<u32>)> = std::sync::OnceLock::new();
        let &(blocks, _bit) = BLOCKS.get_or_init(|| {
            let kb = std::env::var("VICTORY_GUARD_OPEN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
            #[cfg(feature = "diagnostics")]
            let bit = crate::ab::bit("VICTORY_GUARD_OPEN_KB");
            #[cfg(not(feature = "diagnostics"))]
            let bit = None;
            let kb = if kb == 0 && bit.is_some() { 256 } else { kb };
            (widen::blocks_of_kb(kb, BLOCK), bit)
        });
        #[cfg(feature = "diagnostics")]
        if _bit.is_some_and(|bit| !crate::ab::on(bit)) {
            return 1;
        }
        blocks
    }
}

/// Whether the width of a fault's open is chosen per 4 MiB region of the
/// address space (`VICTORY_GUARD_ADAPT=1`; off unless given; with
/// `VICTORY_AB` naming it, on and off while the title runs): one block at
/// first, doubled after [`widen::HITS`] faults in a row that came at or just
/// past the end of the region's last open (a writer going through memory in
/// order), halved after two in a row that did not, up to
/// `VICTORY_GUARD_OPEN_KB` if that is given, else 1 MiB. With it on that
/// width replaces [`open_width`]'s; what a wider open costs and why nothing
/// is missed are as there. A slot is shared by the regions that hash to it:
/// the width is a guess, never what keeps a write from being missed.
fn adapt() -> bool {
    #[cfg(test)]
    {
        ADAPT_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        crate::asked!("VICTORY_GUARD_ADAPT")
    }
}

/// [`adapt`]'s regions, by [`widen::slot`].
static ADAPTS: [std::sync::atomic::AtomicU64; 1024] = [const { std::sync::atomic::AtomicU64::new(0) }; 1024];

/// The most blocks a fault at `block` opens now, and with [`adapt`] the
/// region's slot, what it held, and the highest level.
fn width_at(block: usize) -> (usize, Option<(usize, widen::Adapt, u8)>) {
    if !adapt() {
        return (open_width(), None);
    }
    let given = open_width();
    let most = if given > 1 { widen::level_of(given) } else { widen::ADAPT_LEVEL };
    let slot = widen::slot(block, ADAPTS.len());
    let now = widen::Adapt::unpack(ADAPTS[slot].load(std::sync::atomic::Ordering::Relaxed));
    (now.width(most), Some((slot, now, most)))
}

/// Whether blocks made read-only together are so in one change of
/// protection a view (`VICTORY_GUARD_BATCH=1`; off unless given; with
/// `VICTORY_AB` naming it, on and off while the title runs):
/// - a run of blocks to guard that spans views, which one change cannot
///   cover, was one failed change and then one a block ([`protect_here`]):
///   now one a view, cut where the runtime's census of views says they end
///   (`crate::inplace::view_at`); a run it does not know all of goes as
///   before;
/// - the other views of a run's pages, made read-only with it so a write
///   through them faults too ([`cover`]), were one change a block: now one a
///   run of neighbours in one view.
///
/// Each block is looked at as before, and noted protected (and [`SHUT`]) only
/// if its change succeeded; a change that fails is made again block by
/// block, as before. Neither which blocks are guarded nor when changes.
fn batch() -> bool {
    #[cfg(test)]
    {
        BATCH_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        crate::asked!("VICTORY_GUARD_BATCH")
    }
}

#[cfg(test)]
thread_local! {
    /// [`open_width`], [`adapt`] and [`batch`] for what this thread does
    /// (off: 1, false, false).
    static WIDTH_IN_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(1) };
    static ADAPT_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BATCH_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Diagnostics, since the last line ([`fault_line`]): write faults of the
/// title's code (not our copies') on guarded blocks, and nanoseconds in the
/// handler for them (from its start, not the exception's trip to it); changes
/// of protection opening blocks for faults without the guards' lock, blocks
/// they opened, neighbours among them, wider opens that failed and went one
/// block, nanoseconds; changes making blocks read-only ([`protect_here`],
/// [`protect_alias`]), blocks made so, changes `VICTORY_GUARD_BATCH` saved,
/// nanoseconds; changes opening blocks under the lock ([`unguard`]: faults
/// that went that way, and our own writes), blocks; widths grown and shrunk
/// ([`adapt`]); changes that failed or put another protection back.
#[cfg(feature = "diagnostics")]
static PROTECTS: [std::sync::atomic::AtomicU64; 16] = [const { std::sync::atomic::AtomicU64::new(0) }; 16];

#[cfg(feature = "diagnostics")]
fn protects(what: usize, n: u64) {
    PROTECTS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// Counts a write fault of the title's code on a guarded block, and its time
/// in the handler, when dropped: in all, and by the class of the memory at
/// the faulting address (`crate::classes`, plan item M2); and whether the
/// block's page was guarded with its other views ([`ALIASED`], as the fault
/// found it).
#[cfg(feature = "diagnostics")]
struct FaultTimed(std::time::Instant, usize, bool);

#[cfg(feature = "diagnostics")]
impl Drop for FaultTimed {
    fn drop(&mut self) {
        let ns = self.0.elapsed().as_nanos() as u64;
        protects(0, 1);
        protects(1, ns);
        let class = crate::classes::of(self.1);
        crate::classes::add(class, crate::classes::Count::Faults, 1);
        crate::classes::add(class, crate::classes::Count::FaultNs, ns);
        if self.2 {
            crate::classes::add(class, crate::classes::Count::AliasFaults, 1);
        }
    }
}

/// [`PROTECTS`], taken, for the frame line: what one write fault costs the
/// title's threads, and the changes of protection a frame.
///
/// What a write fault on a guarded block costs the thread that made it, with
/// the defaults (`VICTORY_FAULT_UNLOCKED`, `VICTORY_OPEN_ONE_VIEW`,
/// `VICTORY_PAGE_ASK` on, the stores and copies beside the guards off):
/// 1. the kernel's page fault, the exception record and context put on the
///    thread's stack, `KiUserExceptionDispatcher` and the vectored handlers'
///    list to ours (first); `NtContinue` back after it (not timed here);
/// 2. in the handler: `safecopy::failing_exit` (whether it is a copy of
///    ours), the soft views' hook, [`PROTECTED`]'s bit, the switches;
/// 3. [`open_unlocked`]: [`OPENING`]'s bit, [`ALIASED`]'s (with other views,
///    the census' read lock and a list of them), [`SHUT`]'s, [`BESIDE`]'s
///    set and [`PUBLISHED`]'s cleared, the clock, one `VirtualProtect` of the
///    block (some 5 us, one at a time per process: the address space's lock),
///    the lock of a list of [`Opened`] and an entry (`stripes::push`);
/// 4. later, by whoever takes the guards' lock next ([`settle`]): the
///    guards' notes and [`Guards::opened_at`]; and at the first asking after
///    its rest ([`rest`], 3 ms) that covers it, on the asking thread (the
///    title's submitting thread inside its `ExecuteCommandLists` with the
///    launcher's settings, or a helper), its change back to read-only, one
///    for each run of blocks next to each other in one view ([`guard`],
///    [`protect_here`]), one for each other view of its page ([`cover`]).
///
/// So the protection changes a frame are about the faults (one each, or one
/// a wider open), plus the runs guarded again (at most "blocks made
/// read-only" of the asking line), plus our own openings under the lock
/// ("opened by ourselves"); Kelvaroq's profile had them at 160 ms a second
/// of all threads.
#[cfg(feature = "diagnostics")]
pub(crate) fn fault_line(frames: f64) {
    let p: [f64; 16] = std::array::from_fn(|i| PROTECTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
    let per = |n: f64| n / frames;
    let opens = p[2].max(1.0);
    tracing::info!(
        "write faults per frame, the title's code: {:.0} on guarded blocks, {:.2} ms in the handler ({:.1} us each); changes of \
         protection per frame: {:.0} opening for faults without the lock ({:.0} blocks, {:.2} a change, {:.0} of them neighbours, \
         {:.0} wider opens failed; {:.2} ms; VICTORY_GUARD_OPEN_KB {}, VICTORY_GUARD_ADAPT {}: {:.1} widths grown, {:.1} shrunk), \
         {:.0} making blocks read-only ({:.0} blocks, {:.2} ms, {:.0} changes saved by VICTORY_GUARD_BATCH, which is {}), {:.0} \
         opening under the lock ({:.0} blocks), {:.1} failed or put back",
        per(p[0]),
        per(p[1]) / 1e6,
        p[1] / 1e3 / p[0].max(1.0),
        per(p[2]),
        per(p[3]),
        p[3] / opens,
        per(p[4]),
        per(p[5]),
        per(p[6]) / 1e6,
        open_width() * BLOCK / 1024,
        if adapt() { "on" } else { "off" },
        per(p[13]),
        per(p[14]),
        per(p[7]),
        per(p[8]),
        per(p[10]) / 1e6,
        per(p[9]),
        if batch() { "on" } else { "off" },
        per(p[11]),
        per(p[12]),
        per(p[15]),
    );
    // (`VICTORY_GUARD_PAGES`: a line of its own, while it is on or named.)
    pages::line(frames);
}

/// Whether a write fault opens a guarded block without the guards' lock
/// (`VICTORY_FAULT_UNLOCKED=0` turns it off; on by default; diagnostics
/// builds switch it while the title runs by `VICTORY_AB`). Tests choose per
/// thread ([`UNLOCKED_IN_TEST`]; the switch unless set).
///
/// Under the lock the title's threads waited for it more than they did
/// anything else in a fault: upstream, of 281 ms in the handler in 14 frames
/// of play (2,729 faults), 252 ms were waits for the guards' lock; here the
/// guards' lock is waited for some 740 times a frame, 24-25 ms of all
/// threads' time. The fault changes the protection and the bits itself, and
/// the guards' notes of the block are brought up to date by the next holder
/// of the lock ([`settle`]); [`OPENING`] says why that misses nothing. A
/// fault on a block another thread is opening waits for that one (100
/// microseconds at most), and one with every view of its page to open
/// (`VICTORY_OPEN_ONE_VIEW=0`) goes the locked way.
fn unlocked() -> bool {
    #[cfg(test)]
    {
        UNLOCKED_IN_TEST.get().unwrap_or_else(unlocked_switch)
    }
    #[cfg(not(test))]
    {
        unlocked_switch()
    }
}

/// [`unlocked`]'s switch.
fn unlocked_switch() -> bool {
    crate::toggled!("VICTORY_FAULT_UNLOCKED")
}

#[cfg(test)]
thread_local! {
    /// [`unlocked`], for this thread's faults: `None` follows the switch (on
    /// unless `VICTORY_FAULT_UNLOCKED=0`), so every test runs the way a run
    /// does; a test that needs one way says which.
    static UNLOCKED_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether a write fault that waits for another thread's opening of its
/// block goes on by [`OPEN_DONE`]'s bit, with no question to Windows
/// ([`open_by_bits`]), and one that finds its block guarded no more is made
/// again once before Windows is asked (`VICTORY_OPEN_DONE=1`, or
/// `VICTORY_SWEEP_LOW=1`; off by default: Windows is asked, as before; with
/// `VICTORY_AB` naming it, on and off while the title runs). Tests choose
/// per thread ([`OPEN_DONE_IN_TEST`]; the switch unless set).
///
/// A write made again too soon faults again, and is looked at anew: at most
/// [`AGAIN_MOST`] times in a row at one address ([`again`]), then Windows is
/// asked as before. Upstream (#1908) the bit is on by default, with
/// `VICTORY_FAULT_ASK=1` asking as before, and waits up to 2 ms, yielding
/// after 100 us; here the wait is still [`OPEN_LEARNT`]'s or 100 us.
fn open_done() -> bool {
    #[cfg(test)]
    {
        OPEN_DONE_IN_TEST.get().unwrap_or_else(open_done_switch)
    }
    #[cfg(not(test))]
    {
        open_done_switch()
    }
}

/// [`open_done`]'s switch.
fn open_done_switch() -> bool {
    crate::asked!("VICTORY_OPEN_DONE") || crate::switch::sweep_low()
}

#[cfg(test)]
thread_local! {
    /// [`open_done`], for this thread's faults: `None` follows the switch.
    static OPEN_DONE_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The most times in a row a fault waiting for another's opening is made
/// again at one address on [`OPEN_DONE`]'s word alone (upstream's 8).
const AGAIN_MOST: u32 = 8;

thread_local! {
    /// The address this thread's last write fault was made again at with no
    /// question to Windows ([`again`]), how many times in a row, and when.
    static AGAIN: std::cell::Cell<(usize, u32, Option<std::time::Instant>)> = const { std::cell::Cell::new((0, 0, None)) };
}

/// Whether this thread's faulted write at `at` is made again with no
/// question to Windows: `most` times in a row for one address (each within
/// a millisecond of the one before), then `false`, and the caller asks
/// Windows, as before. What is read-only for another reason than ours
/// faults `most` times more and is then looked at as it always was.
fn again(at: usize, most: u32) -> bool {
    again_at(at, most, std::time::Instant::now())
}

fn again_at(at: usize, most: u32, now: std::time::Instant) -> bool {
    const NEAR: std::time::Duration = std::time::Duration::from_millis(1);
    let (last, times, when) = AGAIN.get();
    let recent = last == at && when.is_some_and(|w| now.saturating_duration_since(w) < NEAR);
    let times = if recent { times } else { 0 };
    if times >= most {
        AGAIN.set((at, times, Some(now)));
        return false;
    }
    AGAIN.set((at, times + 1, Some(now)));
    true
}

/// For a write fault at `at` of block `block`, which another thread is
/// opening ([`open_done`] on): `Some(true)` if the write is made again now,
/// the opener's change being done ([`OPEN_DONE`]); `Some(false)` if it is
/// not done yet, and nothing is to be asked; `None` to ask Windows, as
/// before ([`again`]'s count is up).
fn open_by_bits(block: usize, at: usize) -> Option<bool> {
    if !OPEN_DONE.any(block, block + 1) {
        return Some(false);
    }
    again(at, AGAIN_MOST).then_some(true)
}

/// Diagnostics, since the last line: write faults opened under the lock,
/// nanoseconds waiting for it, nanoseconds holding it; opened without it,
/// nanoseconds of that; and those that went the locked way after all.
#[cfg(feature = "diagnostics")]
static FAULTS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Opens guarded block `block` for a write fault without the guards' lock
/// ([`unlocked`]); whether it is writable now. `false`: the caller opens it
/// under the lock, as before, with nothing changed here but what that does
/// again (another thread is opening it, every view is to be opened, or its
/// protection could not be changed).
fn open_unlocked(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    if OPENING.swap_on(block) {
        return false;
    }
    // Pages of it opened by faults (`VICTORY_GUARD_PAGES`; looked at after
    // the bit above is set, see `pages`): the locked way, which lets them go
    // with the rest. (Nothing done yet: as if the bit had never been set.)
    if pages::PARTLY.any(block, block + 1) {
        OPENING.clear(block);
        return false;
    }
    // (Looked at after the bit above is set: see `ALIASED`.)
    let aliased = ALIASED.any(block, block + 1);
    let others: Vec<usize> = if aliased {
        if !open_one_view() {
            // Nothing done yet: as if the bit had never been set.
            OPENING.clear(block);
            return false;
        }
        crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect()
    } else {
        Vec::new()
    };
    // Before the block can be writable (`SHUT`); whether it was read-only by
    // our hand with nothing opening it since.
    let shut = SHUT.take(block);
    // The neighbours opened with it (`VICTORY_GUARD_OPEN_KB`,
    // `VICTORY_GUARD_ADAPT`): each one's `OPENING` bit won, then its `SHUT`
    // bit taken; one that is aliased, not read-only by our hand, or being
    // opened by another thread ends the reach that way. All in the view the
    // block is in: one change of protection cannot cover two.
    let (width, adapting) = width_at(block);
    let (lo, hi) = if width > 1 && shut && !aliased {
        let neighbour = |other: usize| {
            if !PROTECTED.any(other, other + 1) || OPENING.swap_on(other) {
                return false;
            }
            // (After its `OPENING` bit, as for the block: see `ALIASED`, and
            // `pages` for pages of it opened by faults.)
            if !ALIASED.any(other, other + 1) && !pages::PARTLY.any(other, other + 1) && SHUT.take(other) {
                return true;
            }
            OPENING.clear(other);
            false
        };
        match crate::inplace::view_at(block * BLOCK, true) {
            Some((from, to)) if from.div_ceil(BLOCK) <= block && block < to / BLOCK => {
                widen::reach(block, widen::window(block, width, (from.div_ceil(BLOCK), to / BLOCK)), neighbour)
            }
            _ => (block, block + 1),
        }
    } else {
        (block, block + 1)
    };
    // All told as written before the first can be.
    for &other in &others {
        TOLD.set(other);
        BESIDE.set(other);
    }
    (lo..hi).for_each(|one| BESIDE.set(one));
    for &other in &others {
        PUBLISHED.clear(other);
    }
    (lo..hi).for_each(|one| PUBLISHED.clear(one));
    (lo..hi).for_each(|one| put_count(one).store(0, Relaxed));
    let at = std::time::Instant::now();
    let mut old = 0;
    // SAFETY: blocks we made read-only.
    let mut done = unsafe { VirtualProtect((lo * BLOCK) as *const _, (hi - lo) * BLOCK, PAGE_READWRITE, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    protects(2, 1);
    // Only a fault whose own change turned read-only into read-write took the
    // block: with `old == PAGE_READWRITE` another fault (or a holder of the
    // lock) had made it writable already, and a guard taken since must be
    // kept (issue 817 upstream); a failed change, or another protection
    // than ours (restored below), took nothing either, and the caller goes
    // the locked way, which does the bookkeeping (a review of this port).
    let mut took = done && old == PAGE_READONLY;
    // Opened with neighbours: each one's (and the block's) `SHUT` bit was
    // taken, so each was read-only by our hand with no guard changing it,
    // and all are taken whatever the first page's protection was, but for
    // another protection than ours (put back below, as for one block).
    let mut took_others = false;
    // What the change that went through covered.
    let mut changed = (block, block + 1);
    if hi - lo > 1 {
        if done {
            changed = (lo, hi);
            took_others = matches!(old, PAGE_READONLY | PAGE_READWRITE);
            took = took_others;
        } else {
            // Not one view after all (a change of mapping since the census
            // was asked): the neighbours are left as they are, read-only and
            // protected in the guards' notes (told as written once for
            // nothing), and the block is opened alone.
            #[cfg(feature = "diagnostics")]
            protects(5, 1);
            // SAFETY: a block we made read-only.
            done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
            #[cfg(feature = "diagnostics")]
            protects(2, 1);
            took = done && old == PAGE_READONLY;
        }
    }
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // Not what we left there (as in `unguard`): other memory's, which
        // keeps its protection.
        // SAFETY: as above.
        unsafe { VirtualProtect((changed.0 * BLOCK) as *const _, (changed.1 - changed.0) * BLOCK, old, &mut old) };
        #[cfg(feature = "diagnostics")]
        protects(15, 1);
        done = false;
    }
    // Read-write now, the block and any neighbours the change covered, until
    // settled (`OPEN_DONE`): before the entries that settle them are queued.
    if done {
        (changed.0..changed.1).for_each(|one| OPEN_DONE.set(one));
    }
    #[cfg(feature = "diagnostics")]
    {
        protects(6, at.elapsed().as_nanos() as u64);
        if done {
            protects(3, (changed.1 - changed.0) as u64);
            protects(4, (changed.1 - changed.0 - 1) as u64);
            let class = crate::classes::of(changed.0 * BLOCK);
            crate::classes::add(class, crate::classes::Count::Opens, 1);
            crate::classes::add(class, crate::classes::Count::Opened, (changed.1 - changed.0) as u64);
        }
    }
    #[cfg(feature = "diagnostics")]
    let told = others.len();
    // After the protection: who settles it may let the block be guarded again.
    {
        let hot = guard_hot();
        let mut others = Some(others);
        for one in lo..hi {
            let (others, took) = if one == block { (others.take().unwrap_or_default(), took) } else { (Vec::new(), took_others) };
            stripes::push(Opened { block: one, at, others, hot, took });
        }
    }
    // Where the region's next fault would follow this one (`adapt`).
    if let Some((slot, now, most)) = adapting
        && done
    {
        let (next, _moved) = now.after(block, changed, most);
        ADAPTS[slot].store(next.pack(), Relaxed);
        #[cfg(feature = "diagnostics")]
        match _moved {
            1 => protects(13, 1),
            -1 => protects(14, 1),
            _ => {}
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        tally(8, at.elapsed().as_nanos() as u64);
        if done {
            let ns = began.elapsed().as_nanos() as u64;
            FAULTS[3].fetch_add(1, Relaxed);
            FAULTS[4].fetch_add(ns, Relaxed);
            crate::faultbook::note(crate::faultbook::What::Unlocked, block, told, ns);
        }
    }
    done
}

/// Brings into the guards' notes the blocks faults opened without their lock
/// ([`open_unlocked`]): as [`open`] and [`unguard`] do for a block a write
/// fault opened, but for the protection, which is changed already. Done by
/// whoever takes the lock, before anything else ([`guards`]): all of them,
/// whatever stripe they lie in (`stripes::settle_all`). A holder of some
/// stripes alone (`VICTORY_GUARD_SHARDS`) settles those of its stripes.
fn settle(g: &mut Guards) {
    use std::sync::atomic::Ordering::SeqCst;
    // (The kernel's writes that took no lock, `VICTORY_IO_UNLOCKED`: one
    // load while there are none.)
    settle_kernel(g);
    if TO_SETTLE.load(SeqCst) == 0 {
        return;
    }
    stripes::settle_all(g);
}

/// The other views of a fault's block, when the fault found none and the
/// block was guarded with them since (as [`settle_one`] looks them up): a
/// holder of some stripes alone needs to know their stripes before it
/// settles the fault.
fn late_others(g: &Guards, opened: &mut Opened) {
    if opened.took && opened.others.is_empty() && g.aliased.contains(opened.block) {
        let block = opened.block;
        opened.others =
            crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect();
    }
}

/// [`settle`] of one fault: `g` held for its block and for the other views
/// of its page.
fn settle_one(g: &Guards, Opened { block, at, mut others, hot, took }: Opened) {
    if !took {
        // Another opener made this block writable and its notes were
        // brought up to date in between, so a guard taken since is still
        // the one that owns the memory. Leave it, its notes and PUBLISHED
        // alone: clear only this entry's bits, or `unsettled` would stay
        // true for ever. (Machad3x's fix, upstream issue 817.)
        for &other in &others {
            TOLD.clear(other);
        }
        OPEN_DONE.clear(block);
        OPENING.clear(block);
        return;
    }
    if g.aliased.contains(block) {
        if others.is_empty() {
            // Guarded with its other views after the fault looked: they
            // were not clean then (one is made so only with every other
            // view read-only and none being opened), and are not now.
            others = crate::inplace::pages_of(block * BLOCK)
                .into_iter()
                .map(|page| page / BLOCK)
                .filter(|&other| other != block)
                .collect();
        }
        g.unalias(block);
    }
    for &other in &others {
        g.clean.remove(other);
        PUBLISHED.clear(other);
    }
    if g.protected.remove(block) {
        g.clean.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
        // (Opened whole: what faults noted of its pages goes, `pages`.)
        pages::forget(block);
    }
    // (Set by a guard whose change came just before the fault's, after
    // it: the block is writable. Before `OPENING`'s, see `SHUT`.)
    SHUT.clear(block);
    g.opened_at(block, at, hot);
    // (Another fault may have told the same views: they are not clean
    // now, and its own block keeps them so, `protect_alias`.)
    for &other in &others {
        TOLD.clear(other);
    }
    // (Before `OPENING`'s: never set without it.)
    OPEN_DONE.clear(block);
    OPENING.clear(block);
}

/// Whether a block of `[first, last)` is being opened by a fault without the
/// guards' lock, or is another view of such a block's page, and the guards'
/// notes of it are not settled yet.
fn unsettled(first: usize, last: usize) -> bool {
    OPENING.any(first, last) || TOLD.any(first, last)
}

/// How much was put into a block beside its guard since it was last told as
/// written (`crate::titlewrite::MOST`), by a few bits of its number.
static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

/// Whether [`put_beside`] put it there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    /// The block has had its share.
    Full,
    /// Not guarded, or there is no other way to its page, or the runtime is
    /// changing a mapping.
    Cannot,
}

/// Whether a block of `[at, at + len)` is (or is about to be) read-only by
/// our hand. `len` is not 0.
#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

/// The title's bytes for a guarded block, put in by `put` at our own view of
/// the same page: it is given what to add to an address of the block (as by
/// `wrapping_add`). `weight`: how much of the block's share it is.
pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    use std::sync::atomic::Ordering::Relaxed;
    // (Being opened by a fault that took no lock: guarded no more.)
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) || OPENING.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    // No mapping changes until all is told: a view of the page that came
    // after the look at them would not be.
    let Some(_reading) = title_memory_reading_now() else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        PUBLISHED.clear(view / BLOCK);
    }
    Beside::Done
}

/// A faulting store of the title's leaves `block` as it is: whether it may be
/// left out (until that has been so often, since the block was taken, that
/// the faults cost more than opening it).
pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    let mut g = guards();
    if open(&mut g, at, at + 1) != 0 {
        g.opened(at / BLOCK);
    }
}

/// An asking made blocks of `pages` clean and noted them in the journal.
fn publish(pages: &[usize]) {
    // (`VICTORY_GUARD_SHARDS`: each stripe's pages with that stripe held.)
    if stripes::on() {
        stripes::publish(pages);
        return;
    }
    let g = guards();
    for &page in pages {
        publish_one(&g, page);
    }
}

/// [`publish`] of one block, `g` held for it.
fn publish_one(g: &Guards, page: usize) {
    // (Pages of it opened by faults, `pages::PARTLY`: as for `BESIDE`.)
    if (g.clean.contains(page) || g.held.contains(page)) && !unsettled(page, page + 1) && !pages::PARTLY.any(page, page + 1) {
        PUBLISHED.set(page);
        // (Put there since, or opened by a fault since: whoever did
        // clears the bit after this is set, or its own bit is found
        // here. So for a kernel write that took no lock and cleared the
        // bit before this set it: its slot, `KERNEL_NOW`.)
        if BESIDE.any(page, page + 1)
            || unsettled(page, page + 1)
            || KERNEL_NOW.any(page, page + 1)
            || pages::PARTLY.any(page, page + 1)
        {
            PUBLISHED.clear(page);
        }
    }
}

/// Whether placeholders are known for what they are (`VICTORY_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
fn placeholder(block: usize) -> bool {
    /// `MEMORY_REGION_INFORMATION` (ntddk).
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    let mut region = Region::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

/// The title's placeholder reservations (`victory-hle` xmem's 64 KiB-page
/// reservations): start to end. Inside one there are only views of physical
/// pages and holes, never memory the kernel watches, so asking the kernel
/// what was written there is always refused: 350 such askings a frame, about
/// 1 ms of the submitting thread's (list items C6 and the review's H-1). An
/// entry goes at any free of or allocation in its range (dropping one only
/// costs the asking again).
static PLACEHOLDERS: RwLock<BTreeMap<usize, usize>> = RwLock::new(BTreeMap::new());

/// Whether [`PLACEHOLDERS`] answers for the kernel
/// (`VICTORY_PLACEHOLDER_LIST=0`: the kernel is asked, as before).
/// Diagnostics: `VICTORY_AB=<s>,VICTORY_PLACEHOLDER_LIST`.
fn placeholder_list() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PLACEHOLDER_LIST") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PLACEHOLDER_LIST").is_none_or(|v| v != "0"))
}

/// Whether `[start, end)` lies wholly in one placeholder reservation.
fn in_placeholder(start: usize, end: usize) -> bool {
    if !placeholder_list() {
        return false;
    }
    let list = PLACEHOLDERS.read().unwrap_or_else(|e| e.into_inner());
    list.range(..=start).next_back().is_some_and(|(_, &e)| end <= e)
}

/// The runtime reserved `[at, at + len)` for the title as a placeholder.
pub fn title_memory_placeholder(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let mut list = PLACEHOLDERS.write().unwrap_or_else(|e| e.into_inner());
    forget_placeholders(&mut list, at, len);
    list.insert(at, at.saturating_add(len));
}

/// Drops the placeholder reservations that overlap `[at, at + len)` (`len` 0:
/// the one that holds `at`).
fn forget_placeholders(list: &mut BTreeMap<usize, usize>, at: usize, len: usize) {
    let end = at.saturating_add(len.max(1));
    let gone: Vec<usize> = list.range(..end).filter(|&(_, &e)| e > at).map(|(&s, _)| s).collect();
    for s in gone {
        list.remove(&s);
    }
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    // Refusals of ranges it lies over are asked again (`VICTORY_REFUSED_KEEP`).
    refused::given(at, len);
    if len != 0 && PLACEHOLDERS.read().unwrap_or_else(|e| e.into_inner()).range(..at.saturating_add(len)).next_back().is_some_and(|(_, &e)| e > at) {
        forget_placeholders(&mut PLACEHOLDERS.write().unwrap_or_else(|e| e.into_inner()), at, len);
    }
    if len == 0 || !known_holes() {
        return;
    }
    let g = guards();
    let blocks: Vec<usize> = g.held.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.held.remove(block);
        PUBLISHED.clear(block);
    }
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocks: Vec<usize> = {
        let g = guards();
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let g = guards();
            if g.held.remove(block) {
                PUBLISHED.clear(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        address = format_args!("{:#x}", block * BLOCK),
                        "a placeholder of the title's was filled with nobody telling (VICTORY_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// Whether every block of `[start, end)` is view memory read-only by our
/// hand ([`guarded`]: any of them): asking [`writes`] with `guarded` then
/// guards nothing that was not.
pub(crate) fn guarded_all(start: usize, end: usize) -> bool {
    PROTECTED.all(start / BLOCK, end.div_ceil(BLOCK))
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
fn published(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.) (`pages::PARTLY` too: a fault clears `PUBLISHED`
    // before it opens a page, but the bit says so at no cost.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last) && !pages::PARTLY.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written; nanoseconds in the refused ones; askings
/// answered as refused from the list of placeholder reservations.
#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 15] = [const { std::sync::atomic::AtomicU64::new(0) }; 15];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 15] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock, the wait for it counted.
fn guards_timed() -> std::sync::RwLockWriteGuard<'static, Guards> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is.
///
/// Changed through a shared reference, a word at a time and atomically:
/// holders of different stripes of the guards (`VICTORY_GUARD_SHARDS`,
/// `stripes`) change one set at once, each its own words (a word, 64
/// blocks, is one stripe's). With the switch off one holder changes it at a
/// time, as before. Its pieces, of 4 GiB, are made when first needed and let
/// go with the set; which there are is a bit each, so that a walk from a
/// block onwards (as [`title_memory_freed`]'s) goes past those that are not
/// in some 500 words, not 32,768 pieces.
struct Blocks {
    bits: Bits,
    /// The pieces made, a bit each.
    made: [std::sync::atomic::AtomicU64; Bits::PIECES / 64],
    /// How many blocks there are.
    count: std::sync::atomic::AtomicUsize,
}

impl Blocks {
    /// The blocks of a piece.
    const IN_PIECE: usize = Bits::WORDS * 64;
    /// Past the last block there can be: 128 TiB, what a process has.
    const END: usize = Bits::PIECES * Blocks::IN_PIECE;

    const fn new() -> Blocks {
        Blocks {
            bits: Bits::new(),
            made: [const { std::sync::atomic::AtomicU64::new(0) }; Bits::PIECES / 64],
            count: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The pieces of `[from, to)` that were made, in order.
    fn pieces(&self, from: usize, to: usize) -> impl Iterator<Item = usize> + '_ {
        (from / 64..to.div_ceil(64)).flat_map(move |word| {
            BitsOf(self.made[word].load(std::sync::atomic::Ordering::Acquire) & in_word(word * 64, from, to))
                .map(move |bit| word * 64 + bit)
        })
    }

    fn word(&self, word: usize) -> u64 {
        self.bits.word(word)
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Whether it was not there. (Never so of a block past [`Blocks::END`],
    /// which has no bit.)
    fn insert(&self, block: usize) -> bool {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        let new = !self.bits.swap_on(block);
        if new {
            self.count.fetch_add(1, Relaxed);
            // (After the piece is made: whoever finds the bit finds it.)
            let (word, bit) = (block / Blocks::IN_PIECE / 64, 1 << (block / Blocks::IN_PIECE % 64));
            if self.made[word].load(Relaxed) & bit == 0 {
                self.made[word].fetch_or(bit, Release);
            }
        }
        new
    }

    /// Whether it was there.
    fn remove(&self, block: usize) -> bool {
        let was = self.bits.take(block);
        if was {
            self.count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
        was
    }

    fn insert_all(&self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// Those of `range`, in order.
    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block has a bit past the end.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .min(Blocks::END);
        let first = first.min(last);
        self.pieces(first / Blocks::IN_PIECE, last.div_ceil(Blocks::IN_PIECE))
            .filter_map(move |piece| self.bits.piece(piece * Bits::WORDS).map(|words| (piece, words)))
            .flat_map(move |(piece, words)| {
                let base = piece * Blocks::IN_PIECE;
                let from = first.max(base) - base;
                let to = last.min(base + Blocks::IN_PIECE).saturating_sub(base);
                let words = if from < to { &words[from / 64..to.div_ceil(64)] } else { &[][..] };
                words.iter().enumerate().flat_map(move |(k, bits)| {
                    let at = (from / 64 + k) * 64;
                    BitsOf(bits.load(std::sync::atomic::Ordering::SeqCst) & in_word(at, from, to)).map(move |bit| base + at + bit)
                })
            })
    }

    fn len(&self) -> usize {
        self.count.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for Blocks {
    fn drop(&mut self) {
        // (Only a test's set is ever dropped: the guards' are in a static.)
        for place in &mut self.bits.0 {
            let piece = *place.get_mut();
            if !piece.is_null() {
                // SAFETY: a piece made by `Bits::swap_on` with `Box::into_raw`,
                // and no reference to it outlives the set.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
    }
}

/// Of the 64 blocks from `at` on, those in `[from, to)`, a bit each.
fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

/// The bits of a word that are set, by number.
struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`VICTORY_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
fn open_one_view() -> bool {
    crate::toggled!("VICTORY_OPEN_ONE_VIEW")
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`VICTORY_GUARD_REST=<microseconds>`, 3,000 unless
/// given; `0`: not at all, as before).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("VICTORY_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("VICTORY_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
    /// [`guard_hot`], for this thread's faults.
    static HOT_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// How long a block the title writes again and again is left open
/// (`VICTORY_GUARD_HOT=<milliseconds>`; off unless given, 50 when only
/// `VICTORY_AB` names it, which turns it on and off while the title runs): a
/// block that a write fault opens within that time after its last rest ended
/// rests that long.
///
/// Ported from trustno1-coder/VIctory-NVIDIA
/// 71fb27233d6684f456c5611c58ea3292491b6ebf (readmet3xt-lab): there nearly
/// every block a frame made read-only was written again and faulted, 321 to
/// 1,017 blocks made read-only and 323 to 331 guard faults a frame in play
/// (logs coolfox-20261126-155824 and -172435), each fault a change of
/// protection on a title thread and each guarding one on ours, with the
/// guards' lock held. Our [`rest`] (`VICTORY_GUARD_REST`, 3 ms, on) caught
/// 220 of 586 faults a frame (run faults-1); a block written once a frame,
/// 49 ms here, comes back after any rest of 3 ms and faults every frame.
/// This one lasts past a frame for the blocks that come back.
///
/// A block that rests counts as written at every asking, as for [`rest`],
/// so nothing is missed: it is copied at each refresh that takes it while it
/// rests (and its other views are not clean), with no fault and no change of
/// protection. What it costs is those copies: compare bytes copied a frame
/// and the guards' faults a frame with it on and off.
fn guard_hot() -> Option<std::time::Duration> {
    #[cfg(test)]
    {
        let keep = HOT_IN_TEST.get();
        (!keep.is_zero()).then_some(keep)
    }
    #[cfg(not(test))]
    {
        // (The switch's bit looked up once: this is asked in write faults.)
        static HOT: std::sync::OnceLock<(std::time::Duration, Option<u32>)> = std::sync::OnceLock::new();
        let &(keep, _bit) = HOT.get_or_init(|| {
            let ms = std::env::var("VICTORY_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|ms| *ms > 0.0);
            #[cfg(feature = "diagnostics")]
            let bit = crate::ab::bit("VICTORY_GUARD_HOT");
            #[cfg(not(feature = "diagnostics"))]
            let bit = None;
            let ms = ms.or(bit.map(|_| 50.0)).unwrap_or(0.0);
            (std::time::Duration::from_secs_f64(ms.min(1e6) / 1000.0), bit)
        });
        #[cfg(feature = "diagnostics")]
        if _bit.is_some_and(|bit| !crate::ab::on(bit)) {
            return None;
        }
        (!keep.is_zero()).then_some(keep)
    }
}

/// Diagnostics: blocks opened again soon enough after a rest to rest longer
/// ([`guard_hot`]), since the last line ([`hot_log`]).
#[cfg(feature = "diagnostics")]
static GUARDS_HOT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Guards {
    /// Blocks we made read-only.
    protected: Blocks,
    /// Of those, the ones not written since a copy took them.
    clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    foreign: Blocks,
    /// Blocks (first, past the last) the kernel writes now
    /// ([`kernel_writing`]), and blocks the runtime has unmapped in a change
    /// not yet done ([`title_memory_unmapping`]). Not in the sets above, and
    /// left as they are by [`guard`], which reports them written.
    kernel: Vec<(usize, usize)>,
    changing: Vec<(usize, usize)>,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.)
    aliased: Blocks,
    // (The blocks opened by a write fault, when, and how long they rest,
    // are kept by stripe: `stripes::recent`.)
}

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        self.kernel.iter().chain(&self.changing).any(|&(first, last)| (first..last).contains(&block))
            || KERNEL_NOW.any(block, block + 1)
    }

    /// Whether `block` is left open for now: the title has just written it.
    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        stripes::recent(block).get(&block).is_some_and(|&(at, hot)| at.elapsed() < rest.max(hot))
    }

    /// A write fault opened `block`.
    fn opened(&self, block: usize) {
        self.opened_at(block, std::time::Instant::now(), guard_hot());
    }

    /// A write fault opened `block` at `at` (one that took no lock is noted
    /// when it is settled, [`settle`]); `hot`, as the faulting thread found
    /// [`guard_hot`]. Kept by stripe (`stripes::recent`): blocks opened by a
    /// write fault, when ([`rest`]), and how long they rest for being written
    /// again and again ([`guard_hot`]; zero if not).
    fn opened_at(&self, block: usize, at: std::time::Instant, hot: Option<std::time::Duration>) {
        // (A stripe's share of the 8,192 kept before it was by stripe, four
        // times over: one stripe can be busier than the others.)
        const MANY: usize = 1 << 9;
        let mut opened = stripes::recent(block);
        if opened.len() >= MANY {
            opened.retain(|_, (at, hot)| at.elapsed() < (*hot).max(std::time::Duration::from_millis(50)));
            if opened.len() >= MANY {
                opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        // Opened again within that time after its last rest ended: it rests
        // that long now.
        let hot = hot
            .filter(|&keep| {
                opened.get(&block).is_some_and(|&(before, rested)| at.saturating_duration_since(before) < rested.max(rest()) + keep)
            })
            .unwrap_or_default();
        #[cfg(feature = "diagnostics")]
        if !hot.is_zero() {
            GUARDS_HOT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        opened.insert(block, (at, hot));
    }

    /// `block`'s page is guarded together with its other views ([`ALIASED`]
    /// first).
    fn alias(&self, block: usize) {
        ALIASED.set(block);
        self.aliased.insert(block);
    }

    fn unalias(&self, block: usize) {
        if self.aliased.remove(block) {
            ALIASED.clear(block);
        }
    }
}

/// The guards' notes, behind their lock: a gate taken alone (written) by
/// every holder as before, and with `VICTORY_GUARD_SHARDS` shared (read) by
/// holders of a few stripes of the notes, each stripe's own lock taken too
/// (`stripes`). Either way no two holders change one block's notes at once.
static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: Blocks::new(),
    clean: Blocks::new(),
    absent: Blocks::new(),
    held: Blocks::new(),
    foreign: Blocks::new(),
    kernel: Vec::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
});

/// The guards' lock, alone, with what faults opened without it settled
/// first ([`settle`]), however it was had (at once, spinning or asleep).
fn guards() -> std::sync::RwLockWriteGuard<'static, Guards> {
    let mut g = match GUARDS.try_write() {
        Ok(g) => g,
        // (Held by this, whoever panicked with it: not to be asked for again.)
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => waited(3, take_guards),
    };
    settle(&mut g);
    g
}

/// How long a thread that finds the guards' lock held stays awake asking
/// for it again before it sleeps for it (`VICTORY_GUARD_SPIN`, microseconds;
/// 200 unless given; 0: sleeps at once, as before).
///
/// The lock is held a few microseconds at a time, about 6 ms of a 42 ms
/// frame in all, yet the title's write faults waited 33 ms a frame for it
/// together, one of them 7 ms (RTX 5080, 9900X, the prologue, 26 Nov):
/// a thread put to sleep for it is woken when it is free, and with every
/// processor busy a woken thread runs only milliseconds later, while the
/// others queue behind it. Such pauses of the title's threads also widen
/// the title's own races: the game ended outdoors on one (a room number
/// read after the interior it belonged to had changed).
///
/// Measured in one run turn by turn (`VICTORY_AB=8,VICTORY_GUARD_SPIN`, 156
/// s each way): the faults' wait 30.3 -> 10.6 ms a frame, frames about 1 ms
/// shorter in 11 of 12 pairs. The longest waits (13 ms, a holder that was
/// not running) stay.
fn guard_spin() -> u64 {
    const DEFAULT: u64 = 200;
    static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let us = *US.get_or_init(|| std::env::var("VICTORY_GUARD_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(DEFAULT));
    #[cfg(feature = "diagnostics")]
    let us = match crate::ab::pick("VICTORY_GUARD_SPIN") {
        Some(true) if us == 0 => DEFAULT,
        Some(true) => us,
        Some(false) => 0,
        None => us,
    };
    us
}

/// The guards' lock after a first try failed: asked for awake for
/// [`guard_spin`], then waited for asleep.
///
/// With `VICTORY_SPIN_LESS` (`crate::spins`): awake only as long as the
/// spins before took to get it ([`crate::spins::Adapt`], at most
/// [`guard_spin`] or `VICTORY_SPIN_US`). The spin is what paid here: most
/// holds are a few microseconds, and a waiter woken from sleep on a busy
/// machine runs milliseconds later, so the spin stays where it ends the
/// wait. What it cuts is the whole 200 us spun for a holder that is not
/// running (the 13 ms waits above), on the title's faulting threads among
/// others.
fn take_guards() -> std::sync::RwLockWriteGuard<'static, Guards> {
    if crate::spins::less() {
        return take_guards_learnt();
    }
    let most = guard_spin();
    if most > 0 {
        let began = std::time::Instant::now();
        loop {
            for _ in 0..32 {
                std::hint::spin_loop();
            }
            if let Ok(g) = GUARDS.try_write() {
                #[cfg(feature = "diagnostics")]
                crate::spins::spun(crate::spins::Site::Guards, began.elapsed().as_nanos() as u64, true);
                return g;
            }
            if began.elapsed().as_micros() as u64 >= most {
                break;
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::spins::spun(crate::spins::Site::Guards, began.elapsed().as_nanos() as u64, false);
    }
    #[cfg(feature = "diagnostics")]
    let asleep = std::time::Instant::now();
    let g = GUARDS.write().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    crate::spins::parked(crate::spins::Site::Guards, asleep.elapsed().as_nanos() as u64);
    g
}

/// [`take_guards`] with `VICTORY_SPIN_LESS`.
fn take_guards_learnt() -> std::sync::RwLockWriteGuard<'static, Guards> {
    use crate::spins::{Adapt, Site};
    static LEARNT: Adapt = Adapt::new();
    let most = LEARNT.limit_us(crate::spins::most_us(guard_spin()));
    if most > 0 {
        let began = std::time::Instant::now();
        loop {
            for _ in 0..32 {
                std::hint::spin_loop();
            }
            if let Ok(g) = GUARDS.try_write() {
                let ns = began.elapsed().as_nanos() as u64;
                LEARNT.spun(ns, true);
                crate::spins::spun(Site::Guards, ns, true);
                return g;
            }
            if began.elapsed().as_micros() as u64 >= most {
                break;
            }
        }
        let ns = began.elapsed().as_nanos() as u64;
        LEARNT.spun(ns, false);
        crate::spins::spun(Site::Guards, ns, false);
    }
    #[cfg(feature = "diagnostics")]
    let asleep = std::time::Instant::now();
    let g = GUARDS.write().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    crate::spins::parked(Site::Guards, asleep.elapsed().as_nanos() as u64);
    g
}

/// The 4 KiB pages of title memory that what shaders wrote was put into,
/// and the frame it last was: in pieces made when first needed and never let
/// go. Some 20,000 pages a frame are noted by the relay and the landing
/// threads: in a map behind one lock that was 309 waits for it and 280 looks
/// at its table in the 40 s of a profile, as many as all else of the landings'
/// notes (run faults-5).
struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

/// Of 256 MiB: the frame (its low 31 bits and one), 0 for never.
type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        // (Most are noted several times a frame: no write then.)
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    /// Whether `page` was noted in a frame from `since` on, up to `now`.
    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        // SAFETY: null, or a piece, which is never freed.
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

/// A page's number, spread.
#[derive(Default)]
struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// What shaders wrote is about to go into title memory at `[at, at + len)`.
pub(crate) fn landing(at: usize, len: usize) {
    {
        let frame = crate::frame::current();
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    writing(at, len);
}


/// What shaders wrote went into title memory through another view of the
/// same pages (`crate::inplace::beside`): `pages` (of 4 KiB, by number)
/// hold some of it, all of them in `spans` (address, bytes).
///
/// Nothing faulted and no guard was opened. A guarded block stays read-only,
/// clean, and known by its bit ([`PUBLISHED`]), all of which say that the
/// title wrote nothing there: our write is an entry of the journal, which
/// every answer about the block comes from, the quick ones and the guards'
/// alike (a block whose guard is off they report anyway). So neither the
/// guards' lock nor a protection is touched here, or by the next refresh.
/// Noted after the bytes are in, never before: a copy that read the block
/// before they were did so with the number of an asking made before that,
/// which is under the one given here, and takes it again; noted before, a
/// copy could read the older bytes with a number above the note's.
///
/// Returns the note's number, and for each 64 KiB block noted the number of
/// the block's last write before (0: none is known).
pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    // The same pages at other addresses: copies of the memory there have not
    // what was put in either.
    let elsewhere: Vec<(usize, Vec<usize>)> = spans.iter().flat_map(|&(at, len)| elsewhere(at, len)).collect();
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut j = journal_mut();
        let now = next_asking();
        noted = now;
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        for (block, parts) in blocks {
            before.push((block, j.note(block, parts, now)));
        }
        for (_, others) in &elsewhere {
            for other in others {
                j.note(other / PAGE, WHOLE, now);
            }
        }
    }
    for &(at, len) in spans {
        // A placed texture there changes with no descriptor written.
        crate::descriptor::host::remapped(at, len);
    }
    for other in elsewhere.into_iter().flat_map(|(_, others)| others) {
        crate::descriptor::host::remapped(other, BLOCK);
    }
    (noted, before)
}

/// Whether every write of the title's to 64 KiB block `block` so far is in
/// the journal ([`PUBLISHED`]).
pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

/// Whether shaders' writes went into a page of `[at, at + len)` in the last
/// `frames` frames.
pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

/// Whether every block of `[at, at + len)` is view memory written since a
/// host copy last took it: guarded then, and the guard is off. (Written by
/// the title, or by us putting a flight's shader writes into it, if not
/// beside the guard, [`landed_beside`].) Not for
/// blocks no copy ever took, which were never guarded: the caller's range
/// lies in a copy a flight was given, which took all of it. (Nor for blocks
/// read-only by way of another view of their page: whether they were written
/// since is not known.)
pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let g = guards();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

/// Whether [`guard`] keeps the guards' lock from its first look at the
/// range to its guarding, when none of the range's blocks is a hole to ask
/// Windows about (`VICTORY_KEEP_GUARD_LOCK=1`, or `VICTORY_SWEEP_LOW=1`;
/// off by default: let go and taken again, as before; with `VICTORY_AB`
/// naming it, on and off while the title runs). Tests choose per thread
/// ([`KEEP_GUARD_LOCK_IN_TEST`]; the switch unless set).
///
/// The lock was let go only so that Windows is asked with it not held; with
/// nothing to ask, letting it go gave the title's faults a moment to take it
/// and made this wait for it again behind them. Here a run logged the
/// guards' lock at 175 spins (4.75 ms) a frame plus 2.8 parks (1.34 ms),
/// 4.0 ms a frame waiting for the guards. Faults that open blocks meanwhile
/// take no lock (`VICTORY_FAULT_UNLOCKED`), and what they open is left as it
/// is here and settled by the next holder ([`OPENING`]), as before.
///
/// From trustno1-coder/VIctory-NVIDIA#653 by Blitzball996 (50bef02a), where
/// it is a switch to compare (the patch gives no numbers).
fn keep_guard_lock() -> bool {
    #[cfg(test)]
    {
        KEEP_GUARD_LOCK_IN_TEST.get().unwrap_or_else(keep_guard_lock_switch)
    }
    #[cfg(not(test))]
    {
        keep_guard_lock_switch()
    }
}

/// [`keep_guard_lock`]'s switch.
fn keep_guard_lock_switch() -> bool {
    crate::asked!("VICTORY_KEEP_GUARD_LOCK") || crate::switch::sweep_low()
}

#[cfg(test)]
thread_local! {
    /// [`keep_guard_lock`], for what this thread asks: `None` follows the
    /// switch.
    static KEEP_GUARD_LOCK_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// How often this thread's [`guard`] let the lock go between its look
    /// and its guarding.
    static GUARD_RETAKES_IN_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`guard_parts`], the blocks alone.
#[cfg(test)]
fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    guard_parts(start, end).map(|written| written.into_iter().map(|(block, _)| block).collect())
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded, guarding them again before the caller copies
/// them; with each block the parts of it written, a bit each 4 KiB ([`WHOLE`]
/// but for blocks write faults opened by the page, `VICTORY_GUARD_PAGES`,
/// [`pages`]). `None` if the memory is not a view.
///
/// Diagnostics: with `VICTORY_FLUSH_VERIFY` what it found is compared with
/// the title's write-backs since (`crate::flushes`, plan item M2).
fn guard_parts(start: usize, end: usize) -> Option<Vec<(usize, u16)>> {
    // (What it makes read-only is counted by the class the range begins in,
    // `crate::classes::shut_by`.)
    #[cfg(feature = "diagnostics")]
    let _range = crate::classes::range(start);
    let written = guard_blocks(start, end);
    #[cfg(feature = "diagnostics")]
    if let Some(written) = &written {
        let blocks: Vec<usize> = written.iter().map(|&(block, _)| block).collect();
        crate::flushes::asked(start / BLOCK, end.div_ceil(BLOCK), &blocks);
    }
    written
}

/// [`guard_parts`].
fn guard_blocks(start: usize, end: usize) -> Option<Vec<(usize, u16)>> {
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `VICTORY_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (`VICTORY_GUARD_SHARDS`: a stripe at a time, `stripes::guard_blocks`.)
    let striped = stripes::on();
    let known = !*ASK.get_or_init(|| std::env::var_os("VICTORY_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1)
            || if striped {
                let g = stripes::take_timed(stripes::bit(first));
                g.protected.contains(first) || g.absent.contains(first)
            } else {
                let g = guards_timed();
                g.protected.contains(first) || g.absent.contains(first)
            });
    if !known && !is_view(start, end) {
        return None;
    }
    install();
    if striped {
        return Some(stripes::guard_blocks(first, last));
    }
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let mut g = guards_timed();
    // (Pages opened by faults, `pages::PARTLY`, are told and guarded again
    // below.)
    if g.clean.range(first..last).count() == last - first
        && !BESIDE.any(first, last)
        && !unsettled(first, last)
        && !pages::PARTLY.any(first, last)
    {
        // Nothing written, mapped or new since the range was last taken.
        #[cfg(feature = "diagnostics")]
        tally(3, 1);
        return Some(Vec::new());
    }
    let unsure: Vec<usize> = g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect();
    let mut came: Vec<(usize, bool)> = Vec::new();
    // (`VICTORY_KEEP_GUARD_LOCK`: with nothing to ask Windows, the lock is
    // kept.)
    if !unsure.is_empty() || !keep_guard_lock() {
        drop(g);
        #[cfg(test)]
        GUARD_RETAKES_IN_TEST.set(GUARD_RETAKES_IN_TEST.get() + 1);
        let mut uncommitted_until = first;
        for block in unsure {
            // One question for the blocks of a region.
            if block >= uncommitted_until {
                uncommitted_until = uncommitted_end(block);
                #[cfg(feature = "diagnostics")]
                tally(9, 1);
            }
            if block >= uncommitted_until {
                // The hole may have been given up, and its address be the
                // title's heap's, or code's, now: not ours to guard.
                came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
            }
        }
        g = guards_timed();
    }
    let rest = rest();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = (g.clean.word(word) & !BESIDE.word(word) & !pages::PARTLY.word(word) | g.absent.word(word))
            & !OPENING.word(word)
            & !TOLD.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    // The parts of each told: all of it, but for blocks a fault opened by
    // the page.
    let mut parts = vec![WHOLE; written.len()];
    let mut run: Option<(usize, usize)> = None;
    for (k, &block) in written.iter().enumerate() {
        if let Some((from, to)) = run
            && to != block
        {
            protect(&g, from, to);
            run = None;
            // Faults of the title's wait for the lock: each block is done on
            // its own, and looked at anew below.
            drop(g);
            g = guards_timed();
        }
        // Opened by a fault that took no lock, or another view of such a
        // block's page, and not settled yet: told as written, and left as it
        // is (`OPENING`).
        if unsettled(block, block + 1) {
            if let Some((from, to)) = run.take() {
                protect(&g, from, to);
            }
            continue;
        }
        // Pages of it opened by write faults (`VICTORY_GUARD_PAGES`,
        // [`pages::asked`]): told by those pages alone, or whole and left as
        // it is while they are open, or as any other.
        if pages::PARTLY.any(block, block + 1) {
            if g.protected.contains(block)
                && let Some((from, to)) = run.take()
            {
                protect(&g, from, to);
            }
            match pages::asked(&g, block, rest) {
                pages::Asked::Parts(mask) => {
                    parts[k] = mask;
                    continue;
                }
                pages::Asked::Whole => continue,
                pages::Asked::AsAny => {}
            }
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            if let Some((from, to)) = run.take() {
                protect(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            if cover(&g, block, block + 1) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written.into_iter().zip(parts).collect())
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `VICTORY_GUARD_HOLES=0` looks at the first address only, as before.
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("VICTORY_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `VICTORY_VIEW_GUARD=0` leaves the other views as they are, as before.
fn protect(g: &Guards, from: usize, to: usize) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to);
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`VICTORY_VIEW_GUARD`).
fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_GUARD").is_none_or(|v| v != "0"))
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
fn cover(g: &Guards, from: usize, to: usize) -> bool {
    cover_pages(g, elsewhere(from * BLOCK, (to - from) * BLOCK))
}

/// [`cover`] of the pages `pages` (as [`elsewhere`] gives them), `g` held for
/// their blocks and for every other view of them.
fn cover_pages(g: &Guards, pages: Vec<(usize, Vec<usize>)>) -> bool {
    let batched = batch();
    let mut all = true;
    // (`VICTORY_GUARD_BATCH`: other views whose change is made once all are
    // looked at, with the block whose page they show.)
    let mut later: Vec<(usize, usize)> = Vec::new();
    for (page, others) in pages {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.alias(block);
        let mut covered = true;
        for other in others {
            if !batched {
                covered &= protect_alias(g, other / BLOCK);
                continue;
            }
            match alias_ahead(g, other / BLOCK) {
                Some(read_only) => covered &= read_only,
                None => later.push((other / BLOCK, block)),
            }
        }
        if !covered {
            all = false;
            g.clean.remove(block);
        }
    }
    if later.is_empty() {
        return all;
    }
    // One change a run of neighbours in one view; a run whose change fails,
    // block by block, as before.
    let mut blocks: Vec<usize> = later.iter().map(|&(other, _)| other).collect();
    blocks.sort_unstable();
    blocks.dedup();
    let mut view: Option<(usize, usize)> = None;
    let runs = widen::runs(&blocks, |a, b| {
        if !view.is_some_and(|(first, last)| (first..last).contains(&a)) {
            view = crate::inplace::view_at(a * BLOCK, false).map(|(at, end)| (at / BLOCK, end / BLOCK));
        }
        view.is_some_and(|(first, last)| (first..last).contains(&a) && (first..last).contains(&b))
    });
    let mut failed: Vec<usize> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut calls = 0u64;
    for (first, last) in runs {
        #[cfg(feature = "diagnostics")]
        {
            calls += 1;
        }
        if alias_change(g, first, last) {
            continue;
        }
        if last - first == 1 {
            failed.push(first);
            continue;
        }
        for block in first..last {
            #[cfg(feature = "diagnostics")]
            {
                calls += 1;
            }
            if !alias_change(g, block, block + 1) {
                failed.push(block);
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    protects(9, (blocks.len() as u64).saturating_sub(calls));
    for (other, block) in later {
        if failed.binary_search(&other).is_ok() {
            all = false;
            g.clean.remove(block);
        }
    }
    all
}

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
fn protect_alias(g: &Guards, block: usize) -> bool {
    match alias_ahead(g, block) {
        Some(read_only) => read_only,
        None => alias_change(g, block, block + 1),
    }
}

/// [`protect_alias`] up to its change of protection: `Some` (whether the
/// block is read-only) if no change is to be made, `None` if it is, with
/// its [`PROTECTED`] bit set ahead of it ([`alias_change`]).
fn alias_ahead(g: &Guards, block: usize) -> Option<bool> {
    g.alias(block);
    // (After its `ALIASED` bit: a fault that did not see that one is seen
    // here.) Being opened: writable, whatever the notes say.
    if OPENING.any(block, block + 1) {
        return Some(false);
    }
    // Pages of it opened by write faults (`VICTORY_GUARD_PAGES`; after its
    // `ALIASED` bit too, see `pages`): writable, whatever the notes say. Of a
    // block guarded no more, what they noted is no longer so.
    if pages::PARTLY.any(block, block + 1) {
        if g.protected.contains(block) {
            return Some(false);
        }
        pages::forget(block);
    }
    if g.protected.contains(block) {
        return Some(true);
    }
    if g.left_alone(block) {
        return Some(false);
    }
    // A view in the runtime's books alone ([`use_soft_views`]): nothing
    // writes through it before it is made a mapping of the host's, which
    // tells it and every other view of its page as written first
    // ([`title_memory_making_real`]). Guarded in the books, with no call to
    // the host, which has a placeholder there and would refuse: the view
    // guarded with it would then never be clean, and be copied again at
    // every asking (upstream run xw-lazy: 2.4 to 3.4 GB of copies a frame,
    // 2 fps, without this).
    if soft_block(block) {
        PROTECTED.set(block);
        // (After the bit: a read that took no lock and did not see it is
        // seen here, [`KERNEL_NOW`].)
        if KERNEL_NOW.any(block, block + 1) {
            PROTECTED.clear(block);
            return Some(false);
        }
        SHUT.clear(block);
        g.protected.insert(block);
        SOFT_GUARDS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Some(true);
    }
    if g.rests(block, rest()) {
        return Some(false);
    }
    // Ahead of the protection (and `SHUT` until it is made).
    PROTECTED.set(block);
    // The kernel writes it, and took no lock: as when it is left alone
    // (after the bit, [`KERNEL_NOW`]).
    if KERNEL_NOW.any(block, block + 1) {
        PROTECTED.clear(block);
        return Some(false);
    }
    SHUT.clear(block);
    None
}

/// The change of protection [`alias_ahead`] left to be made, for blocks
/// `[first, last)` of one view: read-only, and noted protected (and
/// [`SHUT`]); whether they are so now. Not: their [`PROTECTED`] bits cleared.
fn alias_change(g: &Guards, first: usize, last: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    // (Set again for a block tried again alone after its run's change failed.)
    (first..last).for_each(|block| PROTECTED.set(block));
    // The kernel writes some of them, and took no lock (after the bits,
    // [`KERNEL_NOW`]): as when they are left alone.
    if KERNEL_NOW.any(first, last) {
        (first..last).for_each(|block| PROTECTED.clear(block));
        return false;
    }
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((first * BLOCK) as *const _, (last - first) * BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        let ns = started.elapsed().as_nanos() as u64;
        tally(5, (last - first) as u64);
        tally(8, ns);
        protects(7, 1);
        protects(10, ns);
        crate::classes::add_at(first * BLOCK, crate::classes::Count::Shuts, 1);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        for block in first..last {
            g.protected.insert(block);
            SHUT.set(block);
            #[cfg(feature = "diagnostics")]
            crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        }
        #[cfg(feature = "diagnostics")]
        {
            protects(8, (last - first) as u64);
            let class = crate::classes::of(first * BLOCK);
            crate::classes::add(class, crate::classes::Count::Shut, (last - first) as u64);
            crate::classes::shut_by(class, (last - first) as u64, true);
        }
        return true;
    }
    if done {
        // Not for us to guard: as it was (as `protect_here` does for a run).
        // SAFETY: as above.
        unsafe { VirtualProtect((first * BLOCK) as *const _, (last - first) * BLOCK, old, &mut old) };
    }
    #[cfg(feature = "diagnostics")]
    protects(15, 1);
    (first..last).for_each(|block| PROTECTED.clear(block));
    false
}

/// [`protect`] for one range, without the other views of its pages.
fn protect_here(g: &Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            let ns = started.elapsed().as_nanos() as u64;
            tally(5, (to - from) as u64);
            tally(8, ns);
            protects(7, 1);
            protects(10, ns);
            protects(if done { 8 } else { 15 }, if done { (to - from) as u64 } else { 1 });
            let class = crate::classes::of(from * BLOCK);
            crate::classes::add(class, crate::classes::Count::Shuts, 1);
            if done {
                crate::classes::add(class, crate::classes::Count::Shut, (to - from) as u64);
                crate::classes::shut_by(class, (to - from) as u64, false);
            }
        }
        // Read-only by our hand, and nothing opened them since (`SHUT`).
        if done {
            (from..to).for_each(|block| SHUT.set(block));
        }
        done
    };
    let note = |g: &Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
    };
    // Ahead of the protection (`PROTECTED`; `SHUT` until it is made).
    (from..to).for_each(|block| {
        PROTECTED.set(block);
        SHUT.clear(block);
    });
    // The kernel writes some of them, and took no lock (seen after the bits,
    // [`KERNEL_NOW`]): those are left as they are, neither guarded nor
    // clean, and told as written at the next asking, as blocks left alone.
    let kernel = KERNEL_NOW.any(from, to);
    // Views in the runtime's books alone ([`use_soft_views`]) are guarded
    // there: the host has a placeholder at their addresses, would refuse,
    // and the block would count as not there (left out of its copies).
    // Nothing writes through one before it is made real, which tells it as
    // written first ([`title_memory_making_real`]).
    let soft = soft_runs(from * BLOCK, (to - from) * BLOCK);
    let in_books = |block: usize| soft.iter().any(|&(at, n)| at <= block * BLOCK && (block + 1) * BLOCK <= at + n);
    let one_by_one = |g: &Guards, from: usize, to: usize| {
        let mut uncommitted_until = from;
        for block in from..to {
            if kernel && KERNEL_NOW.any(block, block + 1) {
                PROTECTED.clear(block);
                continue;
            }
            if in_books(block) {
                note(g, block, block + 1);
                SOFT_GUARDS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                continue;
            }
            // (Not one question a block of a region that is not there.)
            if block >= uncommitted_until && set(block, block + 1) {
                note(g, block, block + 1);
                continue;
            }
            PROTECTED.clear(block);
            if block >= uncommitted_until {
                uncommitted_until = uncommitted_end(block);
                #[cfg(feature = "diagnostics")]
                tally(9, 1);
            }
            if block < uncommitted_until {
                g.absent.insert(block);
                if known_holes() && placeholder(block) {
                    g.held.insert(block);
                }
            }
        }
    };
    // A run over views the census knows every block of
    // (`VICTORY_GUARD_BATCH`): one change a view, where one for the run
    // would fail and the blocks be done one by one.
    if soft.is_empty() && !kernel && to - from > 1 && batch() {
        let pieces = widen::pieces(from, to, |block| {
            crate::inplace::view_at(block * BLOCK, false).filter(|&(at, _)| at <= block * BLOCK).map(|(_, end)| end / BLOCK)
        });
        if pieces.len() > 1 && pieces.iter().all(|&(_, _, known)| known) {
            // (Before: the change of the run, failed, and one a block.)
            #[cfg(feature = "diagnostics")]
            let mut saved = 1 + (to - from) as i64;
            for (first, last, _) in pieces {
                #[cfg(feature = "diagnostics")]
                {
                    saved -= 1;
                }
                if set(first, last) {
                    note(g, first, last);
                    continue;
                }
                one_by_one(g, first, last);
                #[cfg(feature = "diagnostics")]
                {
                    saved -= (last - first) as i64;
                }
            }
            #[cfg(feature = "diagnostics")]
            protects(9, saved.max(0) as u64);
            return;
        }
    }
    if soft.is_empty() && !kernel && set(from, to) {
        note(g, from, to);
        return;
    }
    one_by_one(g, from, to);
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
fn open(g: &mut Guards, start: usize, end: usize) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.unalias(block);
            for other in crate::inplace::pages_of(block * BLOCK) {
                let other = other / BLOCK;
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    PUBLISHED.clear(other);
                    continue;
                }
                g.unalias(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// Gives write access back to `blocks`, guarded ones.
fn unguard(g: &mut Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        SHUT.clear(block);
    }
    for &block in blocks {
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !matches!(old, PAGE_READONLY | PAGE_READWRITE)
            {
                // Not what we left there: the address is other memory's
                // (code's, say), which keeps its protection.
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
        PROTECTED.clear(block);
        // Opened whole: what faults noted of its pages goes (`pages`).
        pages::forget(block);
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
        protects(11, blocks.len() as u64);
        protects(12, blocks.len() as u64);
        crate::classes::add_at(blocks[0] * BLOCK, crate::classes::Count::Unguarded, blocks.len() as u64);
    }
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    // The length is the title's (`fread`'s size times count, saturated).
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let mut g = guards_timed();
        let opened = open(&mut g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    // A placed texture there changes with no descriptor written.
    crate::descriptor::host::remapped(at, len);
}

// Kernel writes without the guards' lock (`VICTORY_IO_UNLOCKED`).
//
// `ReadFile` and `fread` into title memory (victory-hle `files`), and the
// raw DirectStorage reads, tell us first ([`kernel_writing`]), and both that
// call and the drop of what it returns took the guards' lock: twice a read,
// on the title's I/O threads. That lock is the one our submitting thread and
// its helpers hold while they guard a submission's memory ([`guard`]): one
// hold is the scan of a range's words and one run's protection change
// (`VirtualProtect` over the run, and over every other view of its pages,
// [`cover`]), the lock let go between runs; [`open`] of a read into guarded
// memory holds it for a protection change a block; the runtime's mapping
// changes ([`title_memory_changed`], [`views_mapped`]) for their ranges. By
// the measurements in [`guard_spin`]'s note it is held a few microseconds at
// a time, about 6 ms of a 42 ms frame in all, and waited for longest (7 to
// 13 ms) when its holder is not running: with some 8.7 of 8 cores busy
// (docs/CPU-WORK-2.md), a holder put aside holds it for a time slice. A read
// stood behind that, twice.
//
// A read into memory none of whose blocks is guarded (read-only by our
// hand, [`PROTECTED`]) or guarded with other views of its pages
// ([`ALIASED`]) has nothing to open: what the lock gave it was only that no
// guard is taken of its blocks until it is done (`Guards::kernel`). Here
// that is a slot of [`KERNEL_NOW`] instead, which whoever guards a block
// looks at after the block's `PROTECTED` bit is set and before its
// protection changes ([`protect_here`], [`protect_alias`]); the read sets
// its slot before it looks at the bits: of the two, one sees the other (both
// in one order of all SeqCst operations), and it goes the locked way, or the
// block is left as it is and told as written, as one in `Guards::kernel` is.
// What else the locked way did, the range's blocks forgotten as known holes
// (`Guards::absent`, `held`), is done by the next holder of the lock
// ([`settle`]), before anything else, as for write faults that take no
// lock; their `PUBLISHED` bits are cleared before the read, and [`publish`]
// takes back one it sets in a slot's range.

/// Blocks (first, past the last) the kernel writes now, taken without the
/// guards' lock ([`kernel_writing`]).
static KERNEL_NOW: Slots = Slots::new();

/// A few ranges of blocks, each in a slot of its own, that any thread can
/// take, give back and look at without a lock: a bit a slot in `used`, and
/// the range packed as `first << 32 | last` (0: none). Block numbers fit 31
/// bits (`Bits::PIECES`, 128 TiB of 64 KiB blocks).
struct Slots {
    used: std::sync::atomic::AtomicU32,
    ranges: [std::sync::atomic::AtomicU64; Slots::COUNT],
}

impl Slots {
    /// More than the threads that read at once (the title's few, and the
    /// storage workers); a read that finds none free goes the locked way.
    const COUNT: usize = 32;

    const fn new() -> Slots {
        Slots { used: std::sync::atomic::AtomicU32::new(0), ranges: [const { std::sync::atomic::AtomicU64::new(0) }; Slots::COUNT] }
    }

    /// `[first, last)` packed, if it is a range a slot can hold.
    fn pack(first: usize, last: usize) -> Option<u64> {
        (first < last && last <= u32::MAX as usize).then_some((first as u64) << 32 | last as u64)
    }

    /// Takes a free slot for `[first, last)`: which, or `None` (none free, or
    /// no range a slot can hold). The range is in it when this returns.
    fn take(&self, first: usize, last: usize) -> Option<usize> {
        use std::sync::atomic::Ordering::SeqCst;
        let range = Slots::pack(first, last)?;
        let mut used = self.used.load(SeqCst);
        loop {
            let slot = (!used).trailing_zeros() as usize;
            if slot >= Slots::COUNT {
                return None;
            }
            match self.used.compare_exchange_weak(used, used | 1 << slot, SeqCst, SeqCst) {
                Ok(_) => {
                    self.ranges[slot].store(range, SeqCst);
                    return Some(slot);
                }
                Err(now) => used = now,
            }
        }
    }

    /// Gives back a slot [`Slots::take`] gave.
    fn give(&self, slot: usize) {
        use std::sync::atomic::Ordering::SeqCst;
        self.ranges[slot].store(0, SeqCst);
        self.used.fetch_and(!(1 << slot), SeqCst);
    }

    /// Whether a slot's range has a block of `[first, last)`. One load while
    /// no slot is taken. (A slot being taken or given back may be seen with
    /// no range, or with that of its last taker: who relies on this looks
    /// after a store the taker looks at after its own, as [`KERNEL_NOW`]
    /// says.)
    fn any(&self, first: usize, last: usize) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let mut used = self.used.load(SeqCst);
        while used != 0 {
            let slot = used.trailing_zeros() as usize;
            used &= used - 1;
            let range = self.ranges[slot].load(SeqCst);
            let (from, to) = ((range >> 32) as usize, (range & u64::from(u32::MAX)) as usize);
            if range != 0 && from < last && first < to {
                return true;
            }
        }
        false
    }
}

/// Ranges of blocks read into without the guards' lock whose known holes
/// the next holder of the lock forgets ([`settle`]), and how many.
static KERNEL_OPENED: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
static KERNEL_TO_SETTLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the kernel's writes into title memory nothing guards take no
/// guards' lock ([`KERNEL_NOW`]; `VICTORY_IO_UNLOCKED=1`, off unless set;
/// diagnostics builds switch it while the title runs by `VICTORY_AB`: each
/// read remembers the way it took, and the guards look at the slots either
/// way). Tests choose per thread ([`IO_UNLOCKED_IN_TEST`]).
fn io_unlocked() -> bool {
    #[cfg(test)]
    {
        IO_UNLOCKED_IN_TEST.get().unwrap_or_else(|| crate::asked!("VICTORY_IO_UNLOCKED"))
    }
    #[cfg(not(test))]
    {
        crate::asked!("VICTORY_IO_UNLOCKED")
    }
}

#[cfg(test)]
thread_local! {
    /// [`io_unlocked`], for this thread's reads: `None` follows the switch.
    static IO_UNLOCKED_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Diagnostics, since the last line: kernel writes taken without the
/// guards' lock, their bytes, and those that went the locked way after all
/// (guarded or aliased blocks found, or no slot free).
#[cfg(feature = "diagnostics")]
static IO_UNLOCKED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`IO_UNLOCKED`], taken, and whether the switch is on now.
#[cfg(feature = "diagnostics")]
pub(crate) fn io_unlocked_counts() -> ([u64; 3], bool) {
    (std::array::from_fn(|i| IO_UNLOCKED[i].swap(0, std::sync::atomic::Ordering::Relaxed)), io_unlocked())
}

/// [`kernel_writing`] without the guards' lock: what it returns, if the
/// range has no guarded or aliased block and a slot was free.
fn kernel_writing_unlocked(at: usize, len: usize, first: usize, last: usize) -> Option<KernelWrite> {
    // (Past 4 GiB, a range is the title's `fread` asking for more than a
    // file can hold: the bits' walk is the locked way's.)
    if len == 0 || last - first > 1 << 16 {
        return None;
    }
    #[cfg(feature = "diagnostics")]
    let fell = || IO_UNLOCKED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(slot) = KERNEL_NOW.take(first, last) else {
        #[cfg(feature = "diagnostics")]
        fell();
        return None;
    };
    // After the slot is set (`KERNEL_NOW`). A block being opened by a fault
    // that took no lock is `PROTECTED` still, and so is another view a fault
    // told as written ([`TOLD`]).
    if PROTECTED.any(first, last) || ALIASED.any(first, last) {
        KERNEL_NOW.give(slot);
        #[cfg(feature = "diagnostics")]
        fell();
        return None;
    }
    // Before the read: whoever notes one published after this looks at the
    // slot ([`publish`]).
    PUBLISHED.clear_all(first, last);
    {
        let mut opened = KERNEL_OPENED.lock().unwrap_or_else(|e| e.into_inner());
        opened.push((first, last));
        KERNEL_TO_SETTLE.store(opened.len(), std::sync::atomic::Ordering::SeqCst);
    }
    #[cfg(feature = "diagnostics")]
    {
        IO_UNLOCKED[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        IO_UNLOCKED[1].fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed);
    }
    crate::descriptor::host::remapped(at, len);
    Some(KernelWrite(first, last, Some(slot)))
}

/// [`settle`]'s part for the reads taken without the lock
/// ([`kernel_writing_unlocked`]): what the locked way does under it.
fn settle_kernel(g: &mut Guards) {
    use std::sync::atomic::Ordering::SeqCst;
    if KERNEL_TO_SETTLE.load(SeqCst) == 0 {
        return;
    }
    let opened = {
        let mut opened = KERNEL_OPENED.lock().unwrap_or_else(|e| e.into_inner());
        KERNEL_TO_SETTLE.store(0, SeqCst);
        std::mem::take(&mut *opened)
    };
    for (first, last) in opened {
        forget_absent(g, first, last);
    }
}

/// Nothing known of the holes of `[first, last)` stands: the kernel writes
/// there.
fn forget_absent(g: &mut Guards, first: usize, last: usize) {
    let absent: Vec<usize> = g.absent.range(first..last).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]): its blocks, and the slot of
/// [`KERNEL_NOW`] it holds if it took no lock.
pub struct KernelWrite(usize, usize, Option<usize>);

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    // The kernel's write does not fault into the handler that makes a view
    // in the runtime's books alone real ([`SoftViews`]): made so first.
    materialize(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    // Nothing guarded there: no lock (`VICTORY_IO_UNLOCKED`, [`KERNEL_NOW`]).
    if light()
        && io_unlocked()
        && let Some(writing) = kernel_writing_unlocked(at, len, first, last)
    {
        return writing;
    }
    {
        let mut g = guards_timed();
        open(&mut g, at, at.saturating_add(len));
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            forget_absent(&mut g, first, last);
            g.kernel.push((first, last));
        }
    }
    crate::descriptor::host::remapped(at, len);
    KernelWrite(first, if len == 0 { first } else { last }, None)
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        if let Some(slot) = self.2 {
            // Its blocks may be guarded again, and are told as written at the
            // next asking (none of them is clean: none was guarded).
            KERNEL_NOW.give(slot);
            return;
        }
        if self.0 == self.1 {
            return;
        }
        let mut g = guards();
        if let Some(i) = g.kernel.iter().position(|&r| r == (self.0, self.1)) {
            g.kernel.swap_remove(i);
        }
    }
}

/// What `VICTORY_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Upstream's c75fdba does the same for its trackers (its `Writing` marks
/// the pages once more when dropped; page destinations are reported at
/// each address showing them). Here it is counted always and acted on as
/// [`page_writes`] says. Called without the runtime's page-table lock;
/// takes the guards' lock, then, alone, the lock of the ranges kept for
/// the texture pass.
pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    let mode = page_writes();
    let end = at.saturating_add(len);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            return;
        }
    }
    // With the switch, a write under no guarded block takes no lock: a block
    // is in `PROTECTED` before it is guarded and while it is. (The fence: the
    // write's bytes are out before the bits are read, as the lock's taking
    // had them.)
    let locked = !(written_unguarded() && light()) || {
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        PROTECTED.any(at / BLOCK, end.div_ceil(BLOCK))
    };
    if locked {
        #[cfg(test)]
        WRITTEN_LOCKED_IN_TEST.set(WRITTEN_LOCKED_IN_TEST.get() + 1);
        let mut g = guards();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&mut g, at, end);
        }
    }
    // A placed texture there changed with no descriptor written.
    crate::descriptor::host::page_written(at, len);
}

/// Whether [`title_memory_written`] looks at [`PROTECTED`]'s bits before it
/// takes the guards' lock, and takes none for a write under no guarded block
/// (`VICTORY_WRITTEN_UNGUARDED=1`, or `VICTORY_SWEEP_LOW=1`; off by default;
/// with `VICTORY_AB` naming it, on and off while the title runs). Tests
/// choose per thread ([`WRITTEN_UNGUARDED_IN_TEST`]; the switch unless set).
///
/// DirectStorage's writes into physical pages are told here at every address
/// showing them, and seldom lie under a guard; each took the guards' lock,
/// which a run here logged at 175 spins (4.75 ms) a frame. What is done under
/// the lock for such a write is nothing ([`WRITTEN`]'s third count stays as
/// it was). The allocations' half of the source ([`title_memory_allocated`])
/// is not taken: there is no lock-free set of the blocks held here.
///
/// From crossducking/RAZDA4A-XEN 77d7fd44 (watch.rs).
fn written_unguarded() -> bool {
    #[cfg(test)]
    {
        WRITTEN_UNGUARDED_IN_TEST.get().unwrap_or_else(written_unguarded_switch)
    }
    #[cfg(not(test))]
    {
        written_unguarded_switch()
    }
}

/// [`written_unguarded`]'s switch.
fn written_unguarded_switch() -> bool {
    crate::asked!("VICTORY_WRITTEN_UNGUARDED") || crate::switch::sweep_low()
}

#[cfg(test)]
thread_local! {
    /// [`written_unguarded`], for this thread's writes: `None` follows the
    /// switch.
    static WRITTEN_UNGUARDED_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// How often this thread's [`title_memory_written`] took the guards' lock.
    static WRITTEN_LOCKED_IN_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    if !view_guard() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    if !ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        return;
    }
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    let mut g = guards();
    let blocks: Vec<usize> =
        ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
    #[cfg(feature = "diagnostics")]
    ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
    unguard(&mut g, &blocks);
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    let mut g = guards();
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        PUBLISHED.clear(other / BLOCK);
    }
    open(&mut g, at, at.saturating_add(len));
    for other in others {
        open(&mut g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]): the lock, and with texture reads by range
/// ([`scoped_remap`]) its range's leave.
pub struct Remapping(
    #[allow(dead_code)] std::sync::RwLockWriteGuard<'static, ()>,
    #[allow(dead_code)] Option<scoped::Permit<'static>>,
);

mod scoped;

/// Reads of texture memory and changes of mapping by range
/// ([`scoped::Gate`]).
static GATE: scoped::Gate = scoped::Gate::new();

/// Whether the texture refreshes read title memory in place under a leave
/// for their own memory's range, which waits only for a change of mapping
/// that overlaps it, instead of the one lock for all of title memory
/// (`VICTORY_TEXTURE_SCOPED_REMAP=1`; off by default; also by `VICTORY_AB`).
/// A change of mapping waits for the texture reads its range overlaps; the
/// runtime gives the range of what it unmaps for a moment (whole views:
/// `xmem.rs` `remapping_extent`), and a change of unknown range overlaps
/// every read. Every other read in place takes the one lock as before, and
/// every change still takes it alone.
///
/// The changes take part from the first such read on, and stay so
/// ([`GATE_ARMED`]), so the switch can change while the title runs.
///
/// stellarr-studio/kelvaroq patch 0037 (`TEXTURE_SCOPED_REMAP`;
/// GPL-3.0-or-later), its gate; their arming of aliases under the global
/// read is not needed here (the guards are set before the read is taken).
/// Theirs, a synthetic texture hashed and detiled while a remap waited:
/// 4,803 -> 1,069 us (the number given for their patches 0004 and 0037). To
/// check in the title: no access violation in `Staging::refresh_now` while
/// the world streams in (runs 71 and 74 had them without any lock), and
/// `texture refreshes by range` on the frame line.
pub(crate) fn scoped_remap() -> bool {
    crate::asked!("VICTORY_TEXTURE_SCOPED_REMAP")
}

/// Whether the changes of mapping take part in [`GATE`]: 0 not yet, 1 a
/// reader asked for it, 2 the changes that began before that are over (a
/// reader took [`MAPPING`] once after the 1). A change asks after it has
/// [`MAPPING`], so one that missed the 1 is over before any read by range.
static GATE_ARMED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Since the last frame line: texture reads by range, and those of them that
/// went on while a change of another range was under way (or waited for).
pub(crate) static SCOPED_READS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// For a texture's refresh: leave to read `[start, end)` in place, as
/// [`title_memory_reading`] (with `wait`) or [`title_memory_reading_now`]
/// give it; by range with [`scoped_remap`]. Rounded out to whole blocks of
/// the write watch.
pub(crate) fn texture_reading(start: usize, end: usize, wait: bool) -> Option<Reading> {
    if !scoped_remap() {
        return if wait { Some(title_memory_reading()) } else { title_memory_reading_now() };
    }
    range_reading(start, end, wait)
}

/// [`texture_reading`] by range.
fn range_reading(start: usize, end: usize, wait: bool) -> Option<Reading> {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    if GATE_ARMED.load(SeqCst) != 2 {
        GATE_ARMED.compare_exchange(0, 1, SeqCst, SeqCst).ok();
        // Changes from here on see the 1; those under way are waited for.
        if wait {
            drop(MAPPING.read().unwrap_or_else(|e| e.into_inner()));
        } else if matches!(MAPPING.try_read(), Err(std::sync::TryLockError::WouldBlock)) {
            return None;
        }
        GATE_ARMED.store(2, SeqCst);
    }
    let range = start / BLOCK * BLOCK..end.checked_next_multiple_of(BLOCK).unwrap_or(usize::MAX);
    let range = if range.start < range.end { range } else { scoped::ALL };
    let (permit, beside) = GATE.read(range, wait)?;
    SCOPED_READS[0].fetch_add(1, Relaxed);
    if beside {
        SCOPED_READS[1].fetch_add(1, Relaxed);
    }
    Some(Reading(None, Some(permit)))
}

/// [`title_memory_remapping`], of a change that unmaps for its moment no
/// title memory outside what `range` gives (`None`: not known). Asked only
/// with texture reads by range ([`scoped_remap`]).
pub fn title_memory_remapping_in(range: impl FnOnce() -> Option<std::ops::Range<usize>>) -> Remapping {
    // For the title's own threads ([`came_back`]).
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let changing = MAPPING.write().unwrap_or_else(|e| e.into_inner());
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    // Asked with the lock held ([`GATE_ARMED`]). The texture reads by range
    // hold no lock a change takes, so this wait ends.
    let scope = (GATE_ARMED.load(std::sync::atomic::Ordering::SeqCst) != 0)
        .then(|| GATE.change(range().filter(|r| r.start < r.end).unwrap_or(scoped::ALL)));
    Remapping(changing, scope)
}

impl Drop for Remapping {
    fn drop(&mut self) {
        // The change is done: what is there now may be guarded.
        if CHANGING.replace((false, false)).1 {
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // (`VICTORY_SPIN_LESS`: those asleep for its end, [`change_parked`].)
        if CHANGE_PARKED.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            crate::spins::wake_all(&CHANGES);
            crate::spins::woke(crate::spins::Site::Change);
        }
    }
}

/// How often the runtime began or ended a change of what title memory
/// shows: odd while one is under way.
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Threads asleep on [`CHANGES`] for a change's end ([`change_parked`]).
static CHANGE_PARKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What the waits for a change's end have taken to end awake
/// (`VICTORY_SPIN_LESS`).
static CHANGE_LEARNT: crate::spins::Adapt = crate::spins::Adapt::new();

/// The most a wait for a change's end spins with `VICTORY_SPIN_LESS`, us: a
/// change unmaps and maps again (about 93 and 45 us, `docs/hle-hot-calls.md`),
/// so most end within a spin this long.
const CHANGE_SPIN_US: u64 = 150;

/// With `VICTORY_SPIN_LESS`: waits until no change is under way, or `most`
/// has passed since `began`; awake as long as [`CHANGE_LEARNT`] says, then
/// asleep on [`CHANGES`] until the change's end wakes it (`WaitOnAddress`),
/// in place of `change_over`'s 2 ms awake and `change_done`'s rounds of
/// `Sleep(0)` and `Sleep(1)`. The latency it adds is the wake's: on a busy
/// machine it can be milliseconds, as `Sleep(1)`'s is. [`changes`], at the end.
fn change_parked(began: std::time::Instant, most: std::time::Duration) -> u64 {
    use crate::spins::Site;
    use std::sync::atomic::Ordering::SeqCst;
    let now = changes();
    if now.is_multiple_of(2) {
        return now;
    }
    let spin = CHANGE_LEARNT.limit_us(crate::spins::most_us(CHANGE_SPIN_US)).min(most.as_micros() as u64);
    let (got, ns) = crate::spins::spin_until(spin, || changes() != now);
    CHANGE_LEARNT.spun(ns, got);
    crate::spins::spun(Site::Change, ns, got);
    if got {
        // (Odd again: the next change began behind it. Not done, as a
        // `change_done` that returned now would say: parked as below.)
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
    }
    #[cfg(feature = "diagnostics")]
    let asleep = std::time::Instant::now();
    CHANGE_PARKED.fetch_add(1, SeqCst);
    loop {
        let now = changes();
        let left = most.saturating_sub(began.elapsed());
        if now.is_multiple_of(2) || left.is_zero() {
            CHANGE_PARKED.fetch_sub(1, SeqCst);
            #[cfg(feature = "diagnostics")]
            crate::spins::parked(Site::Change, asleep.elapsed().as_nanos() as u64);
            return now;
        }
        // (At least a millisecond: the wait's unit. The change's end wakes it.)
        crate::spins::park(&CHANGES, now, left.as_millis().clamp(1, u128::from(u32::MAX - 1)) as u32);
    }
}

thread_local! {
    /// This thread holds [`Remapping`]; and put blocks in
    /// [`Guards::changing`].
    static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// For [`again_after_change`]: to be asked before what may fail.
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Returns when the change of a mapping that is under way, if one is, is
/// over (or has been going on for 2 ms): pages it took away for its moment
/// are back. Another may have begun.
pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    if crate::spins::less() {
        change_parked(started, std::time::Duration::from_millis(2));
        return;
    }
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::spins::spun(crate::spins::Site::Change, started.elapsed().as_nanos() as u64, changes() != now);
}

/// [`changes`], when no change is under way (or one has been for a second).
fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    // (For the frame line: the wait, polls and sleeps of 1 ms among it.)
    #[cfg(feature = "diagnostics")]
    let mut first: Option<std::time::Instant> = None;
    #[cfg(feature = "diagnostics")]
    let counted = |first: Option<std::time::Instant>, got: bool| {
        if let Some(first) = first {
            crate::spins::spun(crate::spins::Site::Change, first.elapsed().as_nanos() as u64, got);
        }
    };
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            #[cfg(feature = "diagnostics")]
            counted(first, true);
            return now;
        }
        if tries == 0 && crate::spins::less() {
            return change_parked(std::time::Instant::now(), std::time::Duration::from_secs(1));
        }
        #[cfg(feature = "diagnostics")]
        first.get_or_insert_with(std::time::Instant::now);
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            #[cfg(feature = "diagnostics")]
            counted(first, false);
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// What a title write fault's wait for another thread's open of its block
/// (`VICTORY_FAULT_UNLOCKED`) has taken to end awake (`VICTORY_SPIN_LESS`).
static OPEN_LEARNT: crate::spins::Adapt = crate::spins::Adapt::new();

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for,
/// unless page mappings made aside are on their way
/// (`VICTORY_PAGE_MAP_ASIDE`): after them.
fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open(&mut guards(), at, at + 1) != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) || (crate::queue::pages_settled_for_fault() && there()) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
pub fn title_memory_remapping() -> Remapping {
    title_memory_remapping_in(|| None)
}

/// What a read of title memory in place holds ([`title_memory_reading`]):
/// the lock, or a texture read's leave for its range ([`texture_reading`]).
pub struct Reading(
    #[allow(dead_code)] Option<std::sync::RwLockReadGuard<'static, ()>>,
    #[allow(dead_code)] Option<scoped::Permit<'static>>,
);

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    Reading(Some(MAPPING.read().unwrap_or_else(|e| e.into_inner())), None)
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(Some(guard), None)),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(Some(e.into_inner()), None)),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
pub fn title_memory_remapped(at: usize, len: usize) {
    crate::texback::remapped(at, len);
    open(&mut title_memory_changed(at, len), at, at.saturating_add(len));
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    unmapping(at, len, false);
}

/// The runtime keeps the view at `[at, at + len)` where the title maps the
/// same pages at the same address again (`VICTORY_MAP_SAME_SKIP` in
/// `victory-hle`'s `xmem`): no unmap, no map. Told as
/// [`title_memory_unmapping`] of it is, and its guarded blocks are given write
/// access back under the same lock, as a new view's would have it; how many
/// (protection changes made in place of the unmap and the map).
/// [`title_memory_remapped`] and `title_memory_view` follow, as for a new view.
pub fn title_memory_kept(at: usize, len: usize) -> usize {
    unmapping(at, len, true)
}

/// [`title_memory_unmapping`]; `kept`: [`title_memory_kept`].
fn unmapping(at: usize, len: usize, kept: bool) -> usize {
    crate::texback::remapped(at, len);
    let mut g = title_memory_changed(at, len);
    if CHANGING.get().0 && len != 0 {
        CHANGING.set((true, true));
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        match g.changing.last_mut() {
            Some(before) if before.1 == first => before.1 = last,
            _ => g.changing.push((first, last)),
        }
    }
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    if kept {
        // The view stays: what is guarded of it is opened (the same notes go
        // as below, and the protection with them).
        unguard(&mut g, &blocks);
        return blocks.len();
    }
    for &block in &blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
        SHUT.clear(block);
        // (What faults noted of its pages, `pages`.)
        pages::forget(block);
    }
    blocks.len()
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    // The lengths the builder's calls named there (`VICTORY_RT_NATIVE`; none
    // without): the next structure at the address is sized by its own call.
    if crate::extents::active() {
        let end = if len != 0 { at.saturating_add(len) } else { allocation_end(at, at) };
        crate::extents::forget(at as u64, end as u64);
    }
    forget_placeholders(&mut PLACEHOLDERS.write().unwrap_or_else(|e| e.into_inner()), at, len);
    // (`VICTORY_WATCH_HOT`: the next memory there begins with no streaks.)
    if hot_kept() {
        hot_forget(at, if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) });
    }
    let mut g = guards();
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).collect();
    for block in foreign {
        g.foreign.remove(block);
    }
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&mut g, at, end * BLOCK);
}

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
fn title_memory_changed(at: usize, len: usize) -> std::sync::RwLockWriteGuard<'static, Guards> {
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    crate::descriptor::host::remapped(at, len);
    // What was hot there was another memory's (`VICTORY_WATCH_HOT`).
    hot_forget(at, len);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone(at, len);
    // And nothing stays in place over it.
    crate::inplace::title_memory_freeing(at, len);
    let g = guards();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    // Nothing of the range is known any more: told as written at the next
    // asking anyway. (A bit left would keep a hole mapped there from being
    // known by its bits; faults that take no lock set many.)
    BESIDE.clear_all(range.start, range.end);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).collect();
    for block in foreign {
        g.foreign.remove(block);
    }
    let aliased: Vec<usize> = g.aliased.range(range.clone()).collect();
    for block in aliased {
        g.unalias(block);
    }
    // What the title wrote again and again there was another page
    // ([`guard_hot`]).
    if guard_hot().is_some() || cfg!(test) {
        stripes::forget_hot(range);
    }
    g
}

// Views the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS=copies`
// in `victory-hle`'s `xmem`): ported from trustno1-coder/VIctory-NVIDIA
// fb838e82 (27 Nov 2026), adapted. There a view made real was opened under
// the guards' lock, from the fault handler, with the runtime's lock on its
// views held: here the handler takes neither ([`title_memory_making_real`]),
// since this tree's threads touch title memory with locks of theirs held
// that the runtime's mapping calls also take (the guards', the copies'
// tables, the in-place census).

/// What the runtime gives for the views it keeps in its books alone
/// (`xmem`, `VICTORY_SOFT_VIEWS`): title memory it tells of as mapped
/// ([`title_memory_remapped`], `title_memory_view`) where the host has a
/// placeholder of the view's own and no view, until something touches it.
///
/// With these the GPU side leaves such a view as it is where it can: it
/// reads its bytes from the pages ([`SoftViews::read`], `crate::host`'s
/// reads; a texture all or partly in such views is read through a copy),
/// takes it for committed (`crate::texture::committed`) and guards it in
/// the books ([`protect_here`], [`protect_alias`]: no protection change, no
/// question to the host). Whatever else touches one makes it a mapping of
/// the host's first: a fault, the title's or ours (the handler below), and
/// what that handler does not see ([`materialize`]: our writes through the
/// kernel, the kernel's writes the runtime announces).
pub struct SoftViews {
    /// `(address, bytes)`: makes every such view that overlaps the range a
    /// mapping of the host's; whether there was one.
    pub materialize: fn(usize, usize) -> bool,
    /// The same for an access that faulted: `(address, the code's address)`;
    /// whether the access is to be made again.
    pub fault: fn(usize, usize) -> bool,
    /// `(address, to, bytes)`: if such a view holds `address`, copies its
    /// bytes from there on to `to`, to the view's end at most, and says
    /// `(true, bytes copied)`; else `(false, n)`: the next `n` bytes (up to
    /// `bytes`) are in no such view, and are read as other memory is.
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    /// `(address, bytes)`: the parts of the range such views show, in
    /// order, those that touch as one: `(address, bytes)`.
    pub runs: fn(usize, usize) -> Vec<(usize, usize)>,
}

static SOFT_VIEWS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

/// The runtime keeps views in its books alone ([`SoftViews`]); called once,
/// before the first such view, and never undone (the switch is read once).
pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_VIEWS.set(hooks);
    // The handler that makes them real comes first of all.
    install();
}

pub(crate) fn soft() -> Option<&'static SoftViews> {
    SOFT_VIEWS.get()
}

/// The parts of `[at, at + len)` that views in the runtime's books alone
/// show ([`SoftViews::runs`]); none without such views.
pub(crate) fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    match soft() {
        Some(soft) if len != 0 => (soft.runs)(at, len),
        _ => Vec::new(),
    }
}

/// Whether a view in the runtime's books alone shows all of `block`.
fn soft_block(block: usize) -> bool {
    soft().is_some() && soft_runs(block * BLOCK, BLOCK) == [(block * BLOCK, BLOCK)]
}

/// Makes the views in the runtime's books alone that overlap
/// `[at, at + len)` mappings of the host's, ahead of a touch the fault
/// handler does not see (the kernel's); whether there were any. Nothing
/// without such views.
pub(crate) fn materialize(at: usize, len: usize) -> bool {
    soft().is_some_and(|soft| (soft.materialize)(at, len.max(1)))
}

/// Since the start: blocks of views in the runtime's books alone guarded
/// there ([`protect_here`]), such blocks guarded there as another view of a
/// page that is guarded ([`protect_alias`]), and such views told as made
/// real ([`title_memory_making_real`]).
static SOFT_GUARDS: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`SOFT_GUARDS`], for the runtime's line about its views.
pub fn soft_view_guards() -> [u64; 3] {
    [0, 1, 2].map(|i| SOFT_GUARDS[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// The runtime is about to make a view it has in its books alone a mapping
/// of the host's, read-write, at `[at, at + len)` ([`SoftViews`]); `others`:
/// the other addresses that show its pages, now. From then on the title
/// writes through it without a fault, so it and every other view of its
/// pages count as written at the next asking.
///
/// As a write fault that takes no lock does it ([`open_unlocked`], whose
/// [`OPENING`] says why nothing is missed), but for the protection, which
/// the mapping sets: the block is marked being opened, it and the other
/// views told as written and their [`PUBLISHED`] bits cleared, all before
/// the view is there; the guards' notes are brought up to date by the next
/// holder of their lock ([`settle`]). Takes no lock but that of those notes'
/// list: it is called from the fault handler, on a thread that may hold any
/// of ours. The runtime holds its own lock on such views from before this
/// until the view is mapped: a guard that asks whether the block is such a
/// view ([`soft_block`]) waits for that, and then guards a view of the
/// host's as any other.
pub fn title_memory_making_real(at: usize, len: usize, others: &[usize]) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    let others: Vec<usize> = others.iter().map(|&other| other / BLOCK).filter(|other| !(first..last).contains(other)).collect();
    for block in first..last {
        // (Set already: an opening of the block not settled yet, which
        // settles with this one; told as written until then either way.)
        OPENING.swap_on(block);
        SHUT.clear(block);
    }
    for &other in &others {
        TOLD.set(other);
        BESIDE.set(other);
    }
    for block in first..last {
        BESIDE.set(block);
    }
    for &other in &others {
        PUBLISHED.clear(other);
    }
    for block in first..last {
        PUBLISHED.clear(block);
        put_count(block).store(0, Relaxed);
    }
    let now = std::time::Instant::now();
    let hot = guard_hot();
    for block in first..last {
        // (The other views with the first block: they are cleared at its
        // settling. `took`: no fault's change of protection came between.)
        let others = if block == first { others.clone() } else { Vec::new() };
        stripes::push(Opened { block, at: now, others, hot, took: true });
    }
    SOFT_GUARDS[2].fetch_add(1, Relaxed);
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        #[cfg(feature = "diagnostics")]
        let entered = std::time::Instant::now();
        let _fault = crate::timeline::span("a fault looked at");
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        // A view the runtime keeps in its books alone ([`SoftViews`]): made
        // a mapping of the host's now, and the access is made again (any
        // access, the title's or ours; counted by whose code it was: the
        // title's own touch of a view is what the books cannot spare it).
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && let Some(soft) = soft()
            && (soft.fault)(r.ExceptionInformation[1], r.ExceptionAddress as usize)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        let block = at / BLOCK;
        // (Counted and timed when the handler is done with it: `fault_line`.)
        #[cfg(feature = "diagnostics")]
        let _timed =
            (ours.is_none() && PROTECTED.any(block, block + 1)).then(|| FaultTimed(entered, at, ALIASED.any(block, block + 1)));
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // The 4 KiB page written alone (`VICTORY_GUARD_PAGES`, ported from
        // SandBar-developer), with no lock of the guards': the rest of the
        // block stays guarded. Else, or if it cannot be, the block the whole
        // way, as before.
        if pages::on() && PROTECTED.any(block, block + 1) && pages::open(at) {
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
            }
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // Without the guards' lock (`VICTORY_FAULT_UNLOCKED`, upstream
        // 3f55056 by readmet3xt-lab): the protection and the bits here, the
        // guards' notes by the next holder of the lock ([`settle`]).
        if unlocked() && PROTECTED.any(block, block + 1) {
            if open_unlocked(block) {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // Another thread is opening it so: writable in a few
            // microseconds, with no lock waited for. (`VICTORY_SPIN_LESS`:
            // awake as long as such waits took lately, [`OPEN_LEARNT`]; an
            // opener that is not running is then waited for through the
            // lock, which it does not hold.)
            let learnt = crate::spins::less();
            let most = if learnt { OPEN_LEARNT.limit_us(crate::spins::most_us(100)) } else { 100 };
            let began = std::time::Instant::now();
            // (`VICTORY_OPEN_DONE`: the opener's bit says when, and Windows
            // is not asked, [`open_by_bits`]; not for our own copies'.)
            let bits = ours.is_none() && open_done();
            while OPENING.any(block, block + 1) && (began.elapsed().as_micros() as u64) < most {
                let open = match bits.then(|| open_by_bits(block, at)).flatten() {
                    Some(open) => open,
                    None => writable(at),
                };
                if open {
                    let ns = began.elapsed().as_nanos() as u64;
                    if learnt {
                        OPEN_LEARNT.spun(ns, true);
                    }
                    crate::spins::spun(crate::spins::Site::Open, ns, true);
                    #[cfg(feature = "diagnostics")]
                    crate::faultbook::note(crate::faultbook::What::Open, block, began.elapsed().as_nanos() as usize, 0);
                    return EXCEPTION_CONTINUE_EXECUTION;
                }
                for _ in 0..64 {
                    std::hint::spin_loop();
                }
            }
            // (Its opener done meanwhile: what was waited for came.)
            let (ns, ended) = (began.elapsed().as_nanos() as u64, !OPENING.any(block, block + 1));
            if learnt {
                OPEN_LEARNT.spun(ns, ended);
            }
            crate::spins::spun(crate::spins::Site::Open, ns, ended);
            #[cfg(feature = "diagnostics")]
            FAULTS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        for n in 0..3 {
            // Guarded no more: opened, and settled, since this thread
            // faulted. With `VICTORY_OPEN_DONE` the write is made again,
            // once, before Windows is asked ([`again`]).
            if !PROTECTED.any(block, block + 1)
                && ((n == 0 && ours.is_none() && open_done() && again(at, 1)) || writable(at))
            {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            let mut g = guards();
            #[cfg(feature = "diagnostics")]
            let waited = began.elapsed();
            let opened = open(&mut g, at, at + 1);
            if opened != 0 {
                g.opened(block);
                drop(g);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = (began.elapsed() - waited).as_nanos() as u64;
                    FAULTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[1].fetch_add(ns as u64, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[2].fetch_add(held, std::sync::atomic::Ordering::Relaxed);
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// The protection of the one page `at` lies in, where the system has that
/// page in memory (`None`: it has not, or would not say).
///
/// `VirtualQuery` answers for the whole run of alike pages around an address
/// and walks to the end of it to say how long it is: for a view of hundreds
/// of megabytes whose blocks are all read-only, hundreds of microseconds with
/// the address space held against every change of protection. A write fault
/// on a block another thread is opening asks so in its wait ([`writable`]).
/// This asks about one page and walks nothing (`QueryWorkingSetEx`).
/// `VICTORY_PAGE_ASK=0`: the region, as before.
///
/// From KyleS98's VIctory-Neo, 0fb1e38e by Kyle Soderlund: there 170 to 185
/// region questions a frame, 15.5 to 17.3 ms of the title's threads' time,
/// became 2.8 to 3.3 ms (prologue's cell, RTX 3090 Ti, Ryzen 9 9950X3D).
fn page_protection(at: usize) -> Option<u32> {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if !crate::toggled!("VICTORY_PAGE_ASK") {
        return None;
    }
    // SAFETY: plain data, the address asked about in it.
    let mut info: PSAPI_WORKING_SET_EX_INFORMATION = unsafe { std::mem::zeroed() };
    info.VirtualAddress = at as *mut _;
    // SAFETY: our own process; an array of one record of that size.
    let ok = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), std::ptr::from_mut(&mut info).cast(), size_of_val(&info) as u32) } != 0;
    // SAFETY: every form of the answer is these bits.
    let flags = unsafe { info.VirtualAttributes.Flags };
    // Bit 0: the page is in memory; bits 4 to 14: its protection then.
    (ok && flags & 1 != 0).then_some(((flags >> 4) & 0x7ff) as u32)
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    if let Some(protection) = page_protection(at) {
        return protection == PAGE_READWRITE;
    }
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

#[cfg(test)]
mod page_ask_tests {
    use super::{page_protection, writable};
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READONLY, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    /// The one page's answer is the region's: read-write, then read-only
    /// after a change of protection; a page never touched (not in memory)
    /// has none, and [`writable`] asks about the region then. (With
    /// `VICTORY_PAGE_ASK=0` no page is asked about, and the region answers.)
    #[test]
    fn one_page_is_answered_for_as_its_region_is() {
        const PAGE: usize = 4096;
        let on = crate::toggled!("VICTORY_PAGE_ASK");
        // SAFETY: four fresh pages of our own.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        assert_ne!(at, 0);
        // SAFETY: the first page of ours.
        unsafe { (at as *mut u8).write_volatile(1) };
        assert_eq!(page_protection(at), on.then_some(PAGE_READWRITE));
        assert!(writable(at));
        assert_eq!(page_protection(at + 3 * PAGE), None);
        assert!(writable(at + 3 * PAGE));
        let mut old = 0;
        // SAFETY: our pages.
        assert_ne!(unsafe { VirtualProtect(at as *const _, 4 * PAGE, PAGE_READONLY, &mut old) }, 0);
        assert_eq!(page_protection(at), on.then_some(PAGE_READONLY));
        assert!(!writable(at) && !writable(at + 3 * PAGE));
        // SAFETY: ours, nothing refers to it.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    /// With `VICTORY_REFRESH_SKIP`: whether the asking holds a range, by the
    /// sorted ranges ([`Ahead`]) and by those [`ask_rest`] adds ([`Added`]),
    /// is what the walk over all of them says, for ranges inside, across,
    /// at the ends of and between them, nested and of one page.
    #[test]
    fn a_range_is_held_exactly_when_the_walk_finds_it() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut below = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as usize % n
        };
        for round in 0..400 {
            let ranges: Vec<(usize, usize)> = (0..below(40))
                .map(|_| {
                    let a = below(300);
                    (a, a + 1 + below(if round % 2 == 0 { 8 } else { 120 }))
                })
                .collect();
            let walk = |first: usize, last: usize| ranges.iter().any(|&(a, b)| a <= first && last <= b);
            let mut ahead = Ahead::new();
            SKIP_IN_TEST.store(2, std::sync::atomic::Ordering::Relaxed);
            ahead.set(ranges.clone());
            SKIP_IN_TEST.store(0, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(ahead.sorted.len(), ranges.len());
            let mut added = Added::default();
            ranges.iter().for_each(|&(a, b)| added.add(a, b));
            for first in 0..440 {
                for last in first + 1..(first + 140).min(450) {
                    let held = walk(first, last);
                    assert_eq!(ahead.holds(first, last), held, "{ranges:?}: [{first}, {last})");
                    assert_eq!(added.holds(first, last), held, "added {ranges:?}: [{first}, {last})");
                }
            }
            // Taken and set again (as `ask_rest` does), with what it added.
            let mut all = ahead.take();
            assert!(ahead.is_empty() && !ahead.holds(0, 1));
            all.extend(added.by_first.iter().map(|(&a, &b)| (a, b)));
            SKIP_IN_TEST.store(2, std::sync::atomic::Ordering::Relaxed);
            ahead.set(all);
            SKIP_IN_TEST.store(0, std::sync::atomic::Ordering::Relaxed);
            for first in (0..440).step_by(7) {
                for last in first + 1..(first + 140).min(450) {
                    assert_eq!(ahead.holds(first, last), walk(first, last));
                }
            }
            ahead.clear();
            assert!(!ahead.holds(0, 1));
        }
    }

    #[test]
    fn the_parts_of_a_page_written_since_it_was_taken() {
        let mut j = Journal {
            written: BTreeMap::new(),
            parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
            ahead: Ahead::new(),
            ahead_asked: 0,
            kept: false,
        };
        assert_eq!(j.parts_since(7, 0), WHOLE);
        assert_eq!(j.note(7, WHOLE, 3), 0);
        // Parts 0 and 5 at 4, part 5 again at 6: at 2 the whole page is due.
        assert_eq!(j.note(7, 0b10_0001, 4), 3);
        assert_eq!(j.note(7, 0b10_0000, 6), 4);
        assert_eq!(j.parts_since(7, 2), WHOLE);
        assert_eq!(j.parts_since(7, 3), 0b10_0001);
        assert_eq!(j.parts_since(7, 4), 0b10_0000);
        assert_eq!(j.parts_since(7, 5), 0b10_0000);
        assert_eq!(j.parts_since(7, 6), 0);
        // Written whole: all of it, whoever took it before.
        assert_eq!(j.note(7, WHOLE, 8), 6);
        assert_eq!(j.parts_since(7, 7), WHOLE);
        // A page never written before: what was not named was never written.
        assert_eq!(j.note(9, 0b100, 9), 0);
        assert_eq!(j.parts_since(9, 5), 0b100);
    }
}

/// A runtime that keeps views in its books alone, for tests
/// ([`use_soft_views`]; one set of hooks for the whole test process, which
/// see nothing while [`test_books::IN_BOOKS`] has nothing of theirs).
#[cfg(test)]
pub(crate) mod test_books {
    /// What that runtime keeps in its books alone: address, bytes, and
    /// where their pages are (0: nowhere, never read); apart from each other.
    pub(crate) static IN_BOOKS: std::sync::Mutex<Vec<(usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

    /// Its hooks: the views are [`IN_BOOKS`], read from their pages; it
    /// makes none real itself.
    pub(crate) fn books() {
        super::use_soft_views(super::SoftViews {
            materialize: |_, _| false,
            fault: |_, _| false,
            read: |at, to, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let readable = |view: &&(usize, usize, usize)| view.2 != 0 && (view.0..view.0 + view.1).contains(&at);
                if let Some(&(base, bytes, pages)) = views.iter().find(readable) {
                    let n = (base + bytes - at).min(len);
                    // SAFETY: the test's pages hold the view's bytes, and
                    // its `to` as many as it asked for.
                    unsafe { std::ptr::copy_nonoverlapping((pages + (at - base)) as *const u8, to, n) };
                    return (true, n);
                }
                let next = views.iter().filter(|view| view.2 != 0).map(|view| view.0).filter(|&base| base > at).min();
                (false, next.map_or(len, |next| (next - at).min(len)))
            },
            runs: |at, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let mut runs: Vec<(usize, usize)> = views
                    .iter()
                    .map(|&(base, bytes, _)| (base.max(at), (base + bytes).min(at + len)))
                    .filter(|&(from, to)| from < to)
                    .map(|(from, to)| (from, to - from))
                    .collect();
                runs.sort_unstable();
                runs
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    #[test]
    fn written_pages_are_reported_to_every_asker() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        // The journal may hold pages of another test's memory that was here.
        let (none, before) = writes(start, end, false).expect("watched");
        assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        let (now, after) = writes(start, end, false).expect("watched");
        let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
        assert_eq!(new(after), [(p / PAGE + 1, now)]);
        // Another asker after the kernel's bit was cleared still sees it.
        let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
        assert!(later > now);
        assert_eq!(new(again), [(p / PAGE + 1, now)]);
        let mut plain = vec![0u8; PAGE];
        assert!(
            writes(
                plain.as_mut_ptr() as usize,
                plain.as_ptr() as usize + PAGE,
                true
            )
            .is_none()
        );
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// `VICTORY_WATCH_RESERVATION`: Windows tells a reservation's end and
    /// that it is private (a view is not); one pass over ranges of one
    /// reservation, close and far apart, notes what each had written.
    #[test]
    fn an_asking_by_reservation_notes_what_each_range_had_written() {
        let bytes = 256 * PAGE;
        // SAFETY: a fresh write-watched reservation, freed at the end; the
        // islands are committed before they are written.
        let p = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
        assert_ne!(p, 0);
        let islands = [0, 2, 140, 255].map(|i| p + i * PAGE);
        for at in islands {
            // SAFETY: inside the reservation; then a committed page of ours.
            unsafe {
                assert_eq!(VirtualAlloc(at as *const _, PAGE, MEM_COMMIT, PAGE_READWRITE) as usize, at);
                ((at + 8) as *mut u8).write_volatile(1);
            }
        }
        assert_eq!(reservation(p / PAGE + 3), Some(((p + bytes) / PAGE, true)));
        let before = asking_now();
        ask_reservations(&islands.map(|at| (at, at + PAGE)), 0);
        for at in islands {
            // (Answered from the standing asking, or by the kernel if another
            // test ended it: the page was noted either way.)
            let (_, written) = writes(at, at + PAGE, false).expect("watched");
            assert!(written.iter().any(|&(page, n)| page == at / PAGE && n > before), "{at:#x}: {written:?}");
        }
        // `VICTORY_REFRESH_SCRATCH`'s buffer: emptied first, then what
        // `writes` gives.
        let mut pages = vec![(0, 0); 3];
        let now = writes_into(islands[2], islands[2] + PAGE, false, &mut pages).expect("watched");
        assert!(pages.iter().all(|&(page, n)| page == islands[2] / PAGE && before < n && n <= now), "{pages:?}");
        assert_eq!(with_writes(islands[2], islands[2] + PAGE, false, |_, pages| pages.len()), Some(1));
        ask_once_end();
        // SAFETY: our reservation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
        let (section, one, two) = two_views(PAGE);
        assert!(reservation(one / PAGE).is_some_and(|(_, private)| !private));
        drop_views(section, &[one, two], PAGE);
    }

    /// A kernel read into a guarded view block fails; opened first, it
    /// lands and the block counts as written.
    #[test]
    fn kernel_reads_into_guarded_blocks_after_opening() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        assert!(guard(view, view + 2 * BLOCK).is_some()); // now read-only
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        // `ReadFile` inside: the kernel writes the view.
        let read = |file: &mut std::fs::File| {
            file.rewind().unwrap();
            // SAFETY: 13 bytes of our view, nothing else refers to them.
            let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
            file.read(into).is_ok_and(|n| n == 13)
        };
        assert!(
            !read(&mut file),
            "the kernel does not fault into our handler"
        );
        writing(view + 100, 13);
        assert!(read(&mut file));
        // SAFETY: the bytes just read.
        let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
        assert_eq!(landed, b"from the disk");
        assert_eq!(
            guard(view, view + 2 * BLOCK),
            Some((view / PAGE..view / PAGE + 1).collect())
        );
        // Before the view goes, as the runtime does: the address may be
        // another test's the moment it is free.
        title_memory_unmapping(view, 2 * BLOCK);
        // SAFETY: our view.
        unsafe {
            UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                },
            )
        };
    }

    /// A placeholder of `blocks` blocks, each its own.
    fn placeholder(blocks: usize) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder, split.
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            for block in 0..blocks - 1 {
                assert_ne!(
                    VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                    0
                );
            }
            p
        }
    }

    /// Private memory of `protect` in place of the placeholder of one block.
    fn private_at(at: usize, protect: u32) {
        use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
        // SAFETY: our placeholder.
        let got = unsafe {
            VirtualAlloc2(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                at as *const _,
                BLOCK,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    fn protection(at: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data the query fills in.
        unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.Protect
        }
    }

    /// A refresh between the opening of a kernel read's destination and the
    /// read itself leaves it open: the read lands, and is seen.
    #[test]
    fn a_refresh_leaves_open_what_the_kernel_is_writing() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        assert!(writes(at, at + 2 * BLOCK, true).is_some());
        assert!(published(at, at + 2 * BLOCK) || !light());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        file.rewind().unwrap();
        let writing = kernel_writing(at + 100, 13);
        // The refresh: the block being written is new to it every time, and
        // stays open; the other is as it was.
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
            let (now, found) = writes(at, at + BLOCK, true).expect("a view");
            assert!(found.contains(&(at / PAGE, now)));
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        // SAFETY: 13 bytes of our view, nothing else refers to them.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
        assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
        assert_eq!(into, b"from the disk");
        drop(writing);
        // Seen by the next refresh, and guarded again.
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// A hole the kernel is to write is no known hole meanwhile, nor is one
    /// the runtime has begun to change; after that it is again.
    #[test]
    fn what_is_left_alone_is_no_known_hole() {
        let p = placeholder(3);
        let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
        let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
        ask();
        let holes = known_holes();
        assert!((0..3).all(known) == holes);
        let writing = kernel_writing(p + BLOCK + 5, 100);
        for _ in 0..2 {
            assert!(known(0) == holes && !known(1) && known(2) == holes);
            let (now, written) = ask();
            assert!(written.contains(&(p / PAGE + 1, now)));
            assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
        }
        assert!(!guards().held.contains(p / BLOCK + 1));
        drop(writing);
        ask();
        assert!((0..3).all(known) == holes);
        {
            let _changing = title_memory_remapping();
            title_memory_unmapping(p, BLOCK);
            ask();
            assert!(!known(0) && !guards().held.contains(p / BLOCK));
        }
        ask();
        assert!((0..3).all(known) == holes);
        title_memory_freed(p, BLOCK);
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// The slots of the kernel's writes that take no lock (`KERNEL_NOW`):
    /// taken, looked at and given back with no lock, and as many at once as
    /// there are slots.
    #[test]
    fn kernel_slots_are_taken_and_given_back() {
        let slots = Slots::new();
        assert!(!slots.any(0, usize::MAX));
        assert_eq!(Slots::pack(5, 5), None);
        assert_eq!(Slots::pack(1, u32::MAX as usize + 1), None);
        assert_eq!(slots.take(7, 7), None);
        let a = slots.take(10, 20).expect("a slot");
        let b = slots.take(0, 1).expect("a slot");
        assert_ne!(a, b);
        assert!(slots.any(19, 30) && slots.any(0, 11) && slots.any(15, 16));
        assert!(!slots.any(20, 30) && !slots.any(1, 10));
        slots.give(a);
        assert!(!slots.any(10, 20) && slots.any(0, 1));
        let all: Vec<usize> = (0..Slots::COUNT - 1).map(|i| slots.take(100 + i, 101 + i).expect("a slot")).collect();
        assert_eq!(slots.take(500, 501), None, "every slot is taken");
        assert!((0..Slots::COUNT - 1).all(|i| slots.any(100 + i, 101 + i)));
        slots.give(all[3]);
        assert_eq!(slots.take(500, 501), Some(all[3]));
        assert!(slots.any(500, 501) && !slots.any(103, 104));
    }

    /// The same from many threads: no slot is had by two at once, and what
    /// one holds is seen by the others.
    #[test]
    fn kernel_slots_are_had_by_one_at_a_time() {
        static SLOTS: Slots = Slots::new();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                std::thread::spawn(move || {
                    for round in 0..2_000 {
                        let first = 1_000 * t + round % 500;
                        if let Some(slot) = SLOTS.take(first, first + 1) {
                            assert!(SLOTS.any(first, first + 1));
                            SLOTS.give(slot);
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(SLOTS.used.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(!SLOTS.any(0, usize::MAX));
    }

    /// A kernel read into view memory nothing guards takes no guards' lock
    /// (`VICTORY_IO_UNLOCKED`): it is told and done while another thread
    /// holds the lock; a refresh meanwhile tells its block as written and
    /// leaves it open, and the first after it guards it again. One into a
    /// guarded block goes the locked way, which opens it, as before.
    #[test]
    fn a_kernel_read_into_what_nothing_guards_takes_no_lock() {
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * BLOCK) as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        // The second block guarded, the first not.
        assert!(guard(at + BLOCK, at + 2 * BLOCK).is_some());
        assert!(!writable(at + BLOCK) && writable(at));
        let file = |text: &[u8]| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(text).unwrap();
            file.rewind().unwrap();
            file
        };
        // With the guards' lock held here, on another thread.
        let (to, from) = std::sync::mpsc::channel();
        {
            let _held = guards();
            let into = at + 100;
            std::thread::spawn(move || {
                IO_UNLOCKED_IN_TEST.set(Some(true));
                let writing = kernel_writing(into, 13);
                let unlocked = writing.2.is_some();
                // SAFETY: 13 bytes of our view, nothing else refers to them.
                let into = unsafe { std::slice::from_raw_parts_mut(into as *mut u8, 13) };
                let read = file(b"from the disk").read(into).ok();
                drop(writing);
                to.send((unlocked, read)).unwrap();
            });
            assert_eq!(from.recv_timeout(std::time::Duration::from_secs(20)), Ok((true, Some(13))), "done without the lock");
        }
        // SAFETY: as above.
        assert_eq!(unsafe { std::slice::from_raw_parts((at + 100) as *const u8, 13) }, b"from the disk");
        IO_UNLOCKED_IN_TEST.set(Some(true));
        let writing = kernel_writing(at + 200, 13);
        assert!(writing.2.is_some());
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()), "the kernel may be writing it");
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        // SAFETY: as above.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 200) as *mut u8, 13) };
        assert_eq!(file(b"and once more").read(into).expect("the kernel's write lands"), 13);
        drop(writing);
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        // Guarded now: the locked way, which opens it.
        let writing = kernel_writing(at + 300, 13);
        assert!(writing.2.is_none() && writable(at));
        // SAFETY: as above.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 300) as *mut u8, 13) };
        assert_eq!(file(b"guarded first").read(into).expect("the kernel's write lands"), 13);
        drop(writing);
        IO_UNLOCKED_IN_TEST.set(None);
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// The tests of the kernel's writes, with those into what nothing guards
    /// taking no lock (`VICTORY_IO_UNLOCKED`): every asking says what it
    /// said. (A hole the kernel is to write takes no lock; a guarded block,
    /// the locked way.)
    #[test]
    fn kernel_reads_that_take_no_lock_tell_the_same() {
        IO_UNLOCKED_IN_TEST.set(Some(true));
        a_refresh_leaves_open_what_the_kernel_is_writing();
        what_is_left_alone_is_no_known_hole();
        IO_UNLOCKED_IN_TEST.set(None);
    }

    /// A refresh during a change of mapping guards nothing the runtime has
    /// begun to unmap: no note of it stays behind.
    #[test]
    fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of a block, mapped read-write.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        assert!(writes(at, at + BLOCK, true).is_some());
        let changing = title_memory_remapping();
        title_memory_unmapping(at, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        {
            let g = guards();
            assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
        }
        assert!(!published(at, at + BLOCK));
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
        drop(changing);
        assert!(!guards().left_alone(at / BLOCK));
    }

    /// Memory at an address where blocks were guarded or absent is not
    /// taken for them: code stays code, private memory is not guarded.
    #[test]
    fn other_memory_at_a_guarded_address_keeps_its_protection() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let p = placeholder(3);
        // SAFETY: a section's block in place of the first placeholder.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                p as *const _,
                0,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p);
        // One block guarded, two absent.
        assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
        // Not told of what comes: the view goes, code is there; and private
        // memory in the holes.
        // SAFETY: our view.
        assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
        private_at(p, PAGE_EXECUTE_READ);
        private_at(p + BLOCK, PAGE_READWRITE);
        private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
        // (The runtime's allocations it tells of, or the holes stay known.)
        title_memory_allocated(p + BLOCK, 2 * BLOCK);
        let as_made = || {
            assert_eq!(protection(p), PAGE_EXECUTE_READ);
            assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
            assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
        };
        let holes = [p / PAGE + 1, p / PAGE + 2];
        for _ in 0..2 {
            let written = guard(p, p + 3 * BLOCK).expect("as a view");
            assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
            as_made();
            let g = guards();
            assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
        }
        writing(p, BLOCK);
        as_made();
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our allocations.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// Memory the title frees leaves no note of its blocks, whether it names
    /// its length or the allocation.
    #[test]
    fn freed_memory_leaves_no_notes() {
        let p = placeholder(3);
        let noted = |block: usize| {
            let g = guards();
            let block = p / BLOCK + block;
            g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
        };
        assert!(guard(p, p + 3 * BLOCK).is_some());
        assert!(noted(0) && noted(1) && noted(2));
        // The middle allocation.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(0) && !noted(1) && noted(2));
        title_memory_freed(p, BLOCK);
        assert!(!noted(0) && noted(2));
        // Nothing noted there: nothing to do, and nothing beside it.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(2));
        title_memory_freed(p + 2 * BLOCK, 0);
        assert!(!noted(2));
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A write between another thread's asking about a range and the second
    /// part of a submission's one asking is later than what that thread
    /// copied.
    #[test]
    fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        // One range: `ask_ahead` leaves it.
        let ranges = [(p, p + 4 * PAGE)];
        ask_ahead(&ranges);
        let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_rest(&ranges, 0);
        let last = journal().written.get(&(p / PAGE + 1)).copied();
        ask_once_end();
        assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// `VICTORY_WATCH_RUN_TOLD`: a step of ours that told where it wrote
    /// leaves the submission's asking standing, and what it wrote counts as
    /// written after a copy taken before it, whether the asking stood or
    /// another test ended it meanwhile; one that told nothing ends it.
    #[test]
    fn a_step_that_told_where_it_wrote_keeps_the_asking_and_is_seen() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        for keeps in [true, false] {
            RUN_KEEPS_HERE.set(Some(keeps));
            let ranges = [(p, p + 4 * PAGE)];
            ask_once(&ranges);
            let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
            run_begins();
            // SAFETY: committed pages of ours, as the step's copy writes.
            unsafe { ((p + 2 * PAGE + 8) as *mut u64).write_volatile(7) };
            run_wrote(p + 2 * PAGE + 8, 8);
            run_done();
            let (_, written) = writes(p, p + 4 * PAGE, false).expect("watched");
            assert!(
                written.iter().any(|&(page, n)| page == p / PAGE + 2 && n > copied),
                "keeps {keeps}: {written:?} after {copied}"
            );
            // Nothing told: the asking ends (unless another test's stands
            // again by now: then its number is newer than ours).
            ask_once(&ranges);
            let stood = ASKED.load(std::sync::atomic::Ordering::SeqCst);
            run_begins();
            run_done();
            assert!(!asking_stands() || journal().ahead_asked > stood);
            ask_once_end();
        }
        RUN_KEEPS_HERE.set(None);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The runtime maps a view and then tells us; a copy's refresh on another
    /// thread can guard it in between. Told, it is the title's to write: a
    /// block left read-only and forgotten would be an access violation in
    /// title code.
    #[test]
    fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write; the
        // view holds it.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
            CloseHandle(section);
            view
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        // The refresh, then the runtime's word.
        assert!(guard(at, at + 2 * BLOCK).is_some());
        assert!(!writable(at) && !writable(at + BLOCK));
        title_memory_remapped(at, 2 * BLOCK);
        assert!(writable(at) && writable(at + BLOCK));
        // SAFETY: inside the view; a fault would end the process.
        unsafe { ((at + 8) as *mut u8).write_volatile(1) };
        // Looked at again as new, and guarded again.
        assert_eq!(
            guard(at, at + 2 * BLOCK),
            Some((at / PAGE..at / PAGE + 2).collect())
        );
        assert!(!writable(at));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn writes_in_partly_committed_view_blocks_are_reported() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            SEC_RESERVE, UnmapViewOfFile,
        };

        const SIZE: usize = 3 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                // SAFETY: our view is still mapped.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: a new reserved pagefile section. The view holds its own
        // reference after we close the handle, including on assertion failure.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        let commit = |at: usize, len| {
            // SAFETY: these pages belong to our reserved view.
            let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at);
        };
        let early = start + BLOCK + 3 * KERNEL_PAGE;
        let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
        commit(start, BLOCK);
        commit(early, KERNEL_PAGE);
        let refresh = || guard(start, start + SIZE).unwrap();
        assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
        // The last block is still entirely reserved.
        assert!(!refresh().contains(&(late / PAGE)));

        commit(late, KERNEL_PAGE); // Ordinary commit, without a runtime mapping notification.
        for at in [early, late] {
            assert!(writable(at));
            // SAFETY: each address is inside its committed read-write page.
            unsafe { (at as *mut u8).write_volatile(1) };
        }
        assert_eq!(refresh(), [early / PAGE, late / PAGE]);
    }

    /// A range of view memory whose first block is not mapped is a view
    /// all the same: its blocks are reported once, then the ones written
    /// or mapped since.
    #[test]
    fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of three; the middle block is mapped first.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (3 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        // Nothing mapped at all: a view with every block absent.
        assert!(is_view(p, p + 3 * BLOCK));
        let middle = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        // The range begins in the placeholder, its middle block is a view.
        assert!(is_view(p, p + 3 * BLOCK));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
        // SAFETY: inside the mapped middle block.
        unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        let first = map(0);
        title_memory_remapped(p, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        // Memory of ours that is no view stays none.
        let mut local = [0u8; 16];
        let at = local.as_mut_ptr() as usize;
        assert!(!is_view(at, at + local.len()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// Blocks of a placeholder between views are reported once, then not
    /// again (they cannot be guarded) until the runtime maps them.
    #[test]
    fn unmapped_blocks_are_reported_once_until_mapped() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of two; block 0 shows the section's first block, as the
        // runtime maps physical pages.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let first = map(0);
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(
            guard(p, p + 3 * BLOCK),
            Some(Vec::new()),
            "nothing written since"
        );
        let second = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// A pagefile section mapped twice: two views of the same physical
    /// pages, the second left for the test; the section handle, the two
    /// addresses.
    ///
    /// Mapped as the runtime maps title memory: under a change of mapping
    /// ([`title_memory_remapping`]), and told ([`title_memory_remapped`])
    /// before the view is. Mapped any time, a view could land at an address
    /// another test had just unmapped inside its own change, while the
    /// guards still noted it as being changed (`Guards::changing`, until that
    /// change ends): the many askers' thread unmaps a 64 KiB view of its own
    /// 300 times a call, after `title_memory_unmapping` and before its
    /// `Remapping` is dropped, which then waits for the guards' lock that its
    /// eight askers hold most of the time. A view of [`BLOCK`] here is often
    /// put in that hole. Its block is then left alone ([`Guards::left_alone`]):
    /// the first `guard` of the other view guards it but cannot cover this
    /// one ([`protect_alias`]), so it is not clean, and the second `guard`
    /// says the page written where the test expects nothing
    /// (`what_the_kernel_writes_through_is_not_guarded_for_another_view`,
    /// 1-3 in 100 runs of the module, never with one test thread). A change
    /// holds its lock until its notes are gone, so a view mapped under one
    /// comes after.
    fn two_views(bytes: usize) -> (usize, usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
        };
        let _changing = title_memory_remapping();
        // SAFETY: a fresh pagefile section, mapped twice; the views keep
        // the section alive and the handle is closed by the caller.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert_ne!(one, 0);
            assert_ne!(two, 0);
            for view in [one, two] {
                title_memory_remapped(view, bytes);
                crate::inplace::title_memory_view(view, bytes, section as usize, 0);
            }
            (section as usize, one, two)
        }
    }

    /// The section of [`two_views`] is closed and its views unmapped; the
    /// guard is told they are gone first.
    fn drop_views(section: usize, views: &[usize], bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &view in views {
            title_memory_remapped(view, bytes);
            // SAFETY: a view of the section mapped by `two_views`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                })
            };
        }
        // SAFETY: the section's last reference.
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    /// The title wrote the pages of a guarded texture through another view
    /// of them: the fault at that view is the guard's to see, and the
    /// guarded view's next check reports the pages written.
    #[test]
    fn a_write_through_another_view_is_reported_at_the_guarded_one() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        // The first check takes it in (and every view of its pages).
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        // Writing through the other view faults into the handler, which
        // opens that view and the guarded one: the next check sees it.
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// The same with the guards taken by stripe (`VICTORY_GUARD_SHARDS`):
    /// the other view is read-only before the guarded one is clean, whether
    /// it lies in the same stripe or in another ([`stripes`]), and with the
    /// switch off again all is as it was.
    #[test]
    fn by_stripe_a_write_through_another_view_is_reported_at_the_guarded_one() {
        const SIZE: usize = 2 * BLOCK;
        stripes::ON_IN_TEST.set(Some(true));
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert!(!writable(other) && !writable(other + BLOCK), "every view read-only");
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert!(!writable(other + BLOCK), "read-only again");
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        stripes::ON_IN_TEST.set(Some(false));
        // SAFETY: as above.
        unsafe { ((other + 8) as *mut u8).write(2) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        stripes::ON_IN_TEST.set(None);
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A view of guarded pages is mapped anew: it is writable, so the
    /// guarded view checks its pages again (and guards the new view).
    #[test]
    fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        title_memory_remapped(other, SIZE);
        crate::inplace::title_memory_view(other, SIZE, section, 0);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    use super::test_books::{IN_BOOKS, books};

    /// A view the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`): a
    /// placeholder to the host. It is guarded in the books, on its own and
    /// as another view of a guarded page, so that both it and that view come
    /// clean; a write told of at it, or through the other view, is reported
    /// at both; and made a view of the host's (told first, then mapped), it
    /// and the other view count as written, and it is guarded as any view
    /// from then on. (Port of fb838e82's test, trustno1-coder/VIctory-NVIDIA,
    /// to this tree's lock-free telling.)
    #[test]
    fn a_view_in_the_books_alone_is_guarded_there() {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER,
            MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const SIZE: usize = 2 * BLOCK;
        books();
        // SAFETY: a fresh placeholder of two blocks, and a pagefile section
        // of two with one view of the host's.
        let (soft, section, real) = unsafe {
            let soft = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                SIZE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(soft, 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let real = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
            assert_ne!(real, 0);
            (soft, section, real)
        };
        // As the runtime tells of them: the one in the books first known as
        // such, then told of as mapped.
        IN_BOOKS.lock().unwrap().push((soft, SIZE, 0));
        title_memory_remapped(soft, SIZE);
        crate::inplace::title_memory_view(soft, SIZE, section as usize, 0);
        title_memory_remapped(real, SIZE);
        crate::inplace::title_memory_view(real, SIZE, section as usize, 0);
        let blocks = |at: usize| vec![at / BLOCK, at / BLOCK + 1];
        let block = |at: usize, k: usize| vec![at / BLOCK + k];
        let none = Some(Vec::new());
        // Guarded in the books: told once, then clean, with the host never
        // asked to protect the placeholder (which it refuses).
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(guards().absent.range(soft / BLOCK..soft / BLOCK + 2).next().is_none(), "there, as far as the title goes");
        // The view of the host's comes clean beside it.
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(!writable(real));
        // A write through the view of the host's: reported at both.
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((real + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 1)));
        assert_eq!(guard(real, real + SIZE), Some(block(real, 1)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert_eq!(guard(real, real + SIZE), none);
        // A write the runtime tells of at the view in its books (bytes
        // DirectStorage put into the pages): reported at both.
        writing(soft, BLOCK);
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        // Something touched it: the runtime tells, then maps it read-write.
        // Both views count as written, whatever was written. (The guards'
        // lock held: another test's thread that took it in between would
        // settle the blocks before they are looked at.)
        {
            let _g = guards();
            title_memory_making_real(soft, SIZE, &[real, real + BLOCK]);
            assert!(unsettled(soft / BLOCK, soft / BLOCK + 2) && !published(soft, soft + SIZE));
        }
        // SAFETY: the placeholder takes a view of the section.
        let view = unsafe {
            MapViewOfFile3(section, GetCurrentProcess(), soft as *const _, 0, SIZE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0)
        };
        assert_eq!(view.Value as usize, soft);
        IN_BOOKS.lock().unwrap().retain(|view| view.0 != soft);
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(real, real + SIZE), none);
        // A view as any other now: read-only by our hand, and a write
        // through it faults and is reported at both.
        assert!(!writable(soft));
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((soft + 8) as *mut u8).write_volatile(2) };
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        // SAFETY: the bytes went into the section's page.
        assert_eq!(unsafe { ((real + 8) as *const u8).read_volatile() }, 2);
        for at in [soft, real] {
            title_memory_remapped(at, SIZE);
            // SAFETY: our views.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        // SAFETY: the section's last reference.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    }

    /// A write of the runtime's own, told at one view of the pages
    /// (`writing`): the other views' next checks report the pages written.
    #[test]
    fn a_write_told_at_one_view_is_reported_at_the_others() {
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        writing(other + BLOCK, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        // Half a page and the next: both blocks, not just the first's.
        writing(other + BLOCK / 2, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// Both views of the pages are checked, each for a copy of its own
    /// (the title shows one physical page at several addresses, and each
    /// address has its host copy): a write through either is reported at
    /// both, whichever is checked first. Guarding the pages for the first
    /// view's check must not note the second view clean, or its copy would
    /// keep the bytes from before the write.
    #[test]
    fn a_write_is_reported_at_every_checked_view() {
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
        // SAFETY: the first view, as above.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
        drop_views(section, &[one, two], SIZE);
    }

    /// A write opens the view it goes through and no other: the others stay
    /// read-only, are told as written, and take writes of their own.
    #[test]
    fn a_write_opens_the_view_it_goes_through() {
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert!(writable(two) && writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        // Written at the view that was left as it was, after the other.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // Of a page that was told at one view, a kernel write to the other
        // finds it open.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(!writable(one));
        writing(one, 8);
        assert!(writable(one));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block the title has just written is not made read-only, and is told
    /// as written at each asking, at every view of it, until it has rested.
    #[test]
    fn a_block_just_written_rests() {
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        rests(true);
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
            assert!(writable(two), "no fault for the next write");
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
            unsafe { ((two + 8) as *mut u8).write(1) };
        }
        rests(false);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block written again soon after it rested ([`guard_hot`]) rests
    /// longer: no fault for its writes meanwhile, told as written at each
    /// asking, at every view, and guarded again when that is over
    /// (trustno1-coder/VIctory-NVIDIA 71fb272's test).
    #[test]
    fn a_block_written_again_and_again_rests_longer() {
        const KEEP: std::time::Duration = std::time::Duration::from_millis(300);
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        HOT_IN_TEST.set(KEEP);
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // (Not opened lately as far as the guards know: another test's
        // memory may have been at the address.)
        {
            let _held = guards();
            stripes::recent(two / BLOCK).remove(&(two / BLOCK));
        }
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        // The first time: guarded again at the next asking (no rest here).
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(!writable(two));
        // Written again: it rests.
        unsafe { ((two + 8) as *mut u8).write(2) };
        for _ in 0..3 {
            assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
            assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "the other view is not clean while it rests");
            assert!(writable(two) && !writable(one), "no fault for the next write");
            unsafe { ((two + 8) as *mut u8).write(3) };
        }
        std::thread::sleep(KEEP + std::time::Duration::from_millis(50));
        HOT_IN_TEST.set(std::time::Duration::ZERO);
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What is put in beside a guard is told at every view, once, and the
    /// block stays read-only; until it has had its share.
    #[test]
    fn what_the_title_puts_in_beside_a_guard_is_told() {
        let (section, one, two) = two_views(BLOCK);
        crate::title_memory_section(section, BLOCK as u64, true);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
        put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
        let put = |byte: u8| loop {
            // SAFETY: a byte of the section's only page.
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
            // (Other tests hold changes of mapping.)
            if done != Beside::Cannot {
                return done;
            }
        };
        for round in 1..4 {
            assert_eq!(put(round), Beside::Done);
            // SAFETY: the view the title reads it by.
            assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
            assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
            for view in [two, one] {
                assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
                assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
            }
        }
        for _ in 0..crate::titlewrite::MOST {
            assert_eq!(put(9), Beside::Done);
        }
        assert_eq!(put(9), Beside::Full);
        // A refresh between gives it its share again.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(put(9), Beside::Done);
        // Opened by a fault, it is told by that.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        // SAFETY: a view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
        crate::title_memory_section_gone(section);
    }

    /// Stores that fault, and copies, as the title makes them: what is there
    /// after, the block's guard and what the next asking says.
    #[test]
    fn stores_and_copies_of_the_title_leave_the_guard() {
        use std::sync::atomic::{AtomicU32, Ordering};
        unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: by the caller.
            unsafe { std::ptr::copy(from, to, n) };
            to
        }
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
        assert_eq!(guard(one, one + SIZE), Some(pages(one)));
        assert_eq!(guard(two, two + SIZE), Some(pages(two)));
        let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
        crate::titlewrite::ON_IN_TEST.set(true);
        let copy = if copy == real as *const () as usize {
            crate::titlewrite::copy_for_test(real as *const () as usize)
        } else {
            copy
        };
        // SAFETY: of that signature.
        let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
        // No change of mapping meanwhile but the other tests' moments of it:
        // a store that meets one opens the block, as before.
        let mut kept = 0;
        let quiet = || {
            while title_memory_reading_now().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for round in 1..200u32 {
            quiet();
            // SAFETY (all): words of the view.
            unsafe { ((one + 64) as *mut u32).write_volatile(round) };
            let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
            assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
            let bytes = vec![round as u8; 3000 + round as usize];
            // Over the end of the first block.
            assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
            let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
            assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
            kept += usize::from(!writable(one) && !writable(two));
            for view in [one, two] {
                assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
                assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
            }
        }
        assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
        // What is there already is not written: nothing to tell.
        for k in 0..10 {
            // SAFETY (all): as above.
            unsafe { ((one + 64) as *mut u32).write_volatile(198) };
            let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
            unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
            assert!(!writable(one) && !writable(two), "{k}");
        }
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        // Many stores to a block: it is opened.
        quiet();
        for k in 0..20 {
            unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
        }
        assert!(writable(one));
        crate::titlewrite::ON_IN_TEST.set(false);
        drop_views(section, &[one, two], SIZE);
        crate::title_memory_section_gone(section);
    }

    /// Of a page taken before, what is taken again is the kernel's pages
    /// written since; where they are not known, all of it.
    #[test]
    fn what_is_taken_again_is_what_was_written() {
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = track(p, 4 * PAGE, false).expect("watched");
        // (Other tests' memory was here.)
        (0..4).for_each(|page| write(page * PAGE + 5));
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
        assert!(tracked.take(p, p + 4 * PAGE).is_empty());
        write(PAGE + 5000);
        write(PAGE + 8192);
        write(PAGE + 65535);
        write(2 * PAGE);
        assert_eq!(
            tracked.take(p, p + 4 * PAGE),
            [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
        );
        write(2 * PAGE + 70);
        // Two askings' writes are in what is taken after both.
        assert!(writes(p, p + 4 * PAGE, false).is_some());
        write(2 * PAGE + 9000);
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The frames pages were last landed in.
    #[test]
    fn landed_pages_are_known_by_their_frame() {
        static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
        let landed = &LANDED;
        for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
            assert!(!landed.since(page, 0, 100));
            landed.note(page, 100);
            assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
            assert!(!landed.since(page, 101, 110));
            landed.note(page, 0x1_0000_0005);
            assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
            assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
        }
        landed.note(usize::MAX / 4096, 1);
        assert!(!landed.since(usize::MAX / 4096, 0, 1));
    }

    /// The set of blocks against another of the same.
    #[test]
    fn blocks_are_a_set() {
        let (set, mut other) = (Blocks::new(), std::collections::BTreeSet::new());
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..40_000 {
            // About the ends of pieces and words.
            let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            if next(3) == 0 {
                assert_eq!(set.remove(block), other.remove(&block));
            } else {
                assert_eq!(set.insert(block), other.insert(block));
            }
            assert_eq!(set.contains(block), other.contains(&block));
            if round % 64 == 0 {
                let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
                let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
                assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
                assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
                assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
                assert_eq!(set.len(), other.len());
            }
        }
        assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
    }

    /// What is known of a block by its bit is so at every view of its page:
    /// the write through one takes the bits of all.
    #[test]
    fn bits_go_at_every_view() {
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
        for at in [one, two, one, two] {
            ask(at);
        }
        assert!(published(one, one + SIZE) && published(two, two + SIZE));
        let (before, _) = ask(two);
        // SAFETY: the first view, opened by the handler.
        unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
        assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
        let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
        assert!(told(two) > before && told(one) > before);
        drop_views(section, &[one, two], SIZE);
    }

    /// While the kernel writes through one view, the same page at another
    /// is told as written at every asking, and the first is not guarded.
    #[test]
    fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        let writing = kernel_writing(two, 100);
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
            assert!(writable(two));
        }
        assert!(!written_since_taken(one, 8), "by whom is not known");
        drop(writing);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // SAFETY: opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What shaders wrote, put in past the guards and told at one view, is
    /// told at the others, whose copies have not got it; and so is what we
    /// wrote while a submission's one asking stands.
    #[test]
    fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
        let (section, one, two) = two_views(BLOCK);
        writes(two, two + BLOCK, true).expect("a view");
        let (before, _) = writes(two, two + BLOCK, true).expect("a view");
        assert!(published(two, two + BLOCK));
        landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
        let (_, told) = writes(two, two + BLOCK, true).expect("a view");
        assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
        assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A view is cut in two by the runtime: until that is done, its pages
    /// count as written wherever else they are shown.
    #[test]
    fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
        const SIZE: usize = 3 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        let changing = title_memory_remapping();
        title_memory_splitting(two, SIZE);
        title_memory_unmapping(two, SIZE);
        for _ in 0..2 {
            assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
        }
        // The first and last page stay mapped.
        for k in [0, 2] {
            title_memory_remapped(two + k * BLOCK, BLOCK);
            crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
        }
        drop(changing);
        assert_eq!(guard(one, one + SIZE), Some(pages));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
        drop_views(section, &[one, two], SIZE);
    }

    /// A page shown in more than `MANY_VIEWS` views is guarded at each by
    /// itself: the others stay writable, and nothing looks through them all.
    #[test]
    fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
        let (section, one, two) = two_views(BLOCK);
        let filler = one + (1 << 45);
        for n in 0..MANY_VIEWS {
            crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        assert!(writable(two), "another view of it is left alone");
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        title_memory_remapped(filler, MANY_VIEWS * BLOCK);
        drop_views(section, &[one, two], BLOCK);
    }

    /// A write or mapping that runs past the end of the address space (a
    /// title's `fread` with a huge count) covers up to the end; the sum used
    /// to overflow. Up there no test has guarded blocks.
    #[test]
    fn ranges_past_the_address_space_end_do_not_overflow() {
        let top = usize::MAX - 16;
        writing(top, PAGE);
        title_memory_remapped(top, usize::MAX);
    }

    // The tests of write faults that take no lock: from trustno1-coder/VIctory-NVIDIA
    // 3f55056 (readmet3xt-lab), and `a_late_fault_leaves_the_guard_taken_since`
    // from its pull request 834 (GRG-DA; the fix is Machad3x's, issue 817).

    /// The tests above whose writes fault, with faults that take no lock
    /// (`VICTORY_FAULT_UNLOCKED`): every asking says what it said. (Not
    /// `what_the_kernel_writes_through_is_not_guarded_for_another_view` nor
    /// `a_range_that_begins_in_an_unmapped_block_is_guarded`: run this late,
    /// while the tests of many askers change mappings, their first asking
    /// meets another test's change at an address used again now and then:
    /// upstream 4 and 1 of 100 runs failed so, and with every fault under the
    /// lock 2 and 0.)
    #[test]
    fn faults_that_take_no_lock_tell_the_same() {
        UNLOCKED_IN_TEST.set(Some(true));
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        what_the_title_puts_in_beside_a_guard_is_told();
        stores_and_copies_of_the_title_leave_the_guard();
        bits_go_at_every_view();
        a_page_of_many_views_is_guarded_one_view_at_a_time();
        UNLOCKED_IN_TEST.set(None);
    }

    // Wider opens and fewer re-guards (`VICTORY_GUARD_OPEN_KB`,
    // `VICTORY_GUARD_ADAPT`, `VICTORY_GUARD_BATCH`).

    /// A placeholder of `blocks` blocks, a pagefile section's pages mapped
    /// over all of it in views that end at each of `cuts(address)` (blocks
    /// from its start, in order), each told as the runtime tells its views;
    /// the address, the section and the views, for [`drop_placed`].
    fn placed(blocks: usize, cuts: impl Fn(usize) -> Vec<usize>) -> (usize, usize, Vec<usize>) {
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MapViewOfFile3,
            PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let _changing = title_memory_remapping();
        // SAFETY: a fresh placeholder and a fresh pagefile section, the one
        // cut where the views go and each piece replaced by its view.
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (blocks * BLOCK) as u32, std::ptr::null());
            assert!(!section.is_null());
            let mut views = Vec::new();
            let mut from = 0;
            for end in cuts(p).into_iter().chain([blocks]) {
                let (at, len) = (p + from * BLOCK, (end - from) * BLOCK);
                // (Fails, as it may, for the last piece: the placeholder's all.)
                VirtualFree(at as *mut _, len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
                let view = MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    at as *const _,
                    (from * BLOCK) as u64,
                    len,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                );
                assert_eq!(view.Value as usize, at);
                title_memory_remapped(at, len);
                crate::inplace::title_memory_view(at, len, section as usize, (from * BLOCK) as u64);
                views.push(at);
                from = end;
            }
            (p, section as usize, views)
        }
    }

    /// What [`placed`] made, gone; the guards told first.
    fn drop_placed(p: usize, blocks: usize, section: usize, views: &[usize]) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        title_memory_remapped(p, blocks * BLOCK);
        for &view in views {
            // SAFETY: a view `placed` mapped.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
        }
        // SAFETY: the section's last reference.
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    /// A write fault on block `block` of the title's, with no lock taken and
    /// faults this wide (`width` blocks, [`adapt`] if `adapting`).
    fn fault_at(block: usize, width: usize, adapting: bool) {
        UNLOCKED_IN_TEST.set(Some(true));
        WIDTH_IN_TEST.set(width);
        ADAPT_IN_TEST.set(adapting);
        // SAFETY: a guarded view's, opened by the handler.
        unsafe { ((block * BLOCK + 8) as *mut u8).write_volatile(1) };
        ADAPT_IN_TEST.set(false);
        WIDTH_IN_TEST.set(1);
        UNLOCKED_IN_TEST.set(None);
    }

    /// The first block of a group of four in [`placed`]'s twelve.
    fn group_in(p: usize) -> usize {
        (p / BLOCK).next_multiple_of(4)
    }

    /// A fault opens its block's group of four with it: each written by our
    /// count, each told as written, then guarded again in one asking.
    #[test]
    fn a_wider_open_opens_the_group_and_tells_it_written() {
        let (p, section, views) = placed(12, |_| Vec::new());
        let a = group_in(p);
        let (start, end) = (a * BLOCK, (a + 8) * BLOCK);
        assert_eq!(guard(start, end), Some((a..a + 8).collect()));
        assert_eq!(guard(start, end), Some(Vec::new()));
        assert!(SHUT.all(a, a + 8), "read-only by our hand");
        fault_at(a + 1, 4, false);
        for block in a..a + 8 {
            assert_eq!(writable(block * BLOCK), block < a + 4, "block {}", block - a);
        }
        for block in a..a + 4 {
            assert!(!published(block * BLOCK, (block + 1) * BLOCK) && !SHUT.any(block, block + 1), "block {}", block - a);
        }
        assert_eq!(guard(start, end), Some((a..a + 4).collect()), "the group counts as written");
        assert!(!unsettled(a, a + 8));
        assert!((a..a + 8).all(|block| !writable(block * BLOCK)) && SHUT.all(a, a + 8), "guarded again");
        assert_eq!(guard(start, end), Some(Vec::new()));
        drop_placed(p, 12, section, &views);
    }

    /// The reach ends at a block that is not guarded (opened by our own
    /// write) and at the end of a view: one change cannot cover two.
    #[test]
    fn a_wider_open_stops_at_an_open_block_and_a_view_end() {
        let (p, section, views) = placed(12, |_| Vec::new());
        let a = group_in(p);
        let (start, end) = (a * BLOCK, (a + 8) * BLOCK);
        guard(start, end);
        writing((a + 3) * BLOCK, 1);
        fault_at(a + 1, 4, false);
        assert!((a..a + 4).all(|block| writable(block * BLOCK)));
        assert!(!writable((a + 4) * BLOCK));
        assert_eq!(guard(start, end), Some((a..a + 4).collect()));
        drop_placed(p, 12, section, &views);
        // Views that end in the group's middle.
        let (p, section, views) = placed(12, |p| vec![group_in(p) + 2 - p / BLOCK]);
        let a = group_in(p);
        let (start, end) = (a * BLOCK, (a + 8) * BLOCK);
        guard(start, end);
        fault_at(a + 3, 4, false);
        assert_eq!((a..a + 5).map(|block| writable(block * BLOCK)).collect::<Vec<_>>(), [false, false, true, true, false]);
        assert_eq!(guard(start, end), Some(vec![a + 2, a + 3]));
        drop_placed(p, 12, section, &views);
    }

    /// A block whose page has other views is opened alone, its neighbours
    /// too: what opens such a block tells the others (`ALIASED`).
    #[test]
    fn a_block_with_other_views_is_not_opened_wider() {
        let (section, one, two) = two_views(4 * BLOCK);
        let first = one / BLOCK;
        guard(one, one + 4 * BLOCK);
        fault_at(first + 1, 4, false);
        assert_eq!((0..4).map(|k| writable(one + k * BLOCK)).collect::<Vec<_>>(), [false, true, false, false]);
        assert!(!writable(two + BLOCK), "the other view is told, not opened");
        drop_views(section, &[one, two], 4 * BLOCK);
    }

    /// A title's copy going through memory in order: the width doubles as
    /// its faults follow each other, and most blocks are open before it
    /// gets to them. Every block it wrote is told as written.
    #[test]
    fn faults_in_order_widen_the_open() {
        const N: usize = 40;
        let (p, section, views) = placed(N, |_| Vec::new());
        let first = p / BLOCK;
        let (start, end) = (first * BLOCK, (first + N) * BLOCK);
        guard(start, end);
        let mut open_before = 0;
        for block in first..first + 32 {
            if writable(block * BLOCK) {
                open_before += 1;
            }
            fault_at(block, 1, true);
        }
        assert!(open_before >= 16, "{open_before} of 32 blocks opened ahead");
        let told = guard(start, end).expect("a view");
        assert!((first..first + 32).all(|block| told.contains(&block)), "{told:?}");
        drop_placed(p, N, section, &views);
    }

    /// Runs over several views are guarded a view at a time
    /// (`VICTORY_GUARD_BATCH`): every block read-only, written blocks told.
    #[test]
    fn a_run_over_views_is_guarded_a_view_at_a_time() {
        BATCH_IN_TEST.set(true);
        let (p, section, views) = placed(8, |_| vec![2, 3, 6]);
        let first = p / BLOCK;
        let (start, end) = (first * BLOCK, (first + 8) * BLOCK);
        assert_eq!(guard(start, end), Some((first..first + 8).collect()));
        assert!((first..first + 8).all(|block| !writable(block * BLOCK)) && SHUT.all(first, first + 8));
        assert_eq!(guard(start, end), Some(Vec::new()));
        fault_at(first + 2, 1, false);
        fault_at(first + 5, 1, false);
        assert_eq!(guard(start, end), Some(vec![first + 2, first + 5]));
        assert_eq!(guard(start, end), Some(Vec::new()));
        drop_placed(p, 8, section, &views);
        BATCH_IN_TEST.set(false);
    }

    /// The tests of other views with their changes batched: every asking
    /// says what it said.
    #[test]
    fn batched_guards_tell_the_same() {
        BATCH_IN_TEST.set(true);
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_view_mapped_beside_a_guarded_one_makes_it_check_again();
        bits_go_at_every_view();
        BATCH_IN_TEST.set(false);
    }

    /// A fault that takes no lock opens the view it came through, and tells
    /// the page's other views as written: by their bits at once, and at
    /// every asking until the next holder of the guards' lock has settled
    /// it, which leaves no bit of it behind. Neither view is guarded again
    /// before that.
    #[test]
    fn a_fault_that_takes_no_lock_is_settled_by_the_next_holder() {
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK));
        UNLOCKED_IN_TEST.set(Some(true));
        // SAFETY: a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        UNLOCKED_IN_TEST.set(None);
        assert!(writable(two) && !writable(one));
        assert!(!published(one, one + BLOCK) && !published(two, two + BLOCK));
        {
            // Settled by whoever took the lock first: this, or another
            // test's thread.
            let g = guards();
            assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
            assert!(!g.protected.contains(block(two)) && !g.clean.contains(block(two)) && !g.clean.contains(block(one)));
            assert!(g.protected.contains(block(one)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// With `VICTORY_WRITTEN_UNGUARDED` a write told under no guarded block
    /// takes no guards' lock; one under a guard takes it and opens the block,
    /// as without the switch.
    #[test]
    fn a_write_told_under_no_guard_takes_no_lock_with_the_switch() {
        if !light() {
            return;
        }
        let taken = || WRITTEN_LOCKED_IN_TEST.get();
        // Memory nobody guards.
        let plain = vec![0u8; 2 * BLOCK];
        let at = plain.as_ptr() as usize;
        let before = taken();
        WRITTEN_UNGUARDED_IN_TEST.set(Some(false));
        title_memory_written(at, BLOCK, true);
        assert_eq!(taken(), before + 1);
        WRITTEN_UNGUARDED_IN_TEST.set(Some(true));
        title_memory_written(at, BLOCK, true);
        assert_eq!(taken(), before + 1);
        // A guarded view: the lock, and the block open.
        let (section, one, two) = two_views(BLOCK);
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert!(!writable(one));
        title_memory_written(one + 8, 4, true);
        assert_eq!(taken(), before + 2);
        assert!(writable(one));
        WRITTEN_UNGUARDED_IN_TEST.set(None);
        drop_views(section, &[one, two], BLOCK);
    }

    /// What the holders of the lock do with a block a fault is opening
    /// without it, before that is settled: it is told as written and left as
    /// it is, and another view of its page is not counted read-only for it,
    /// nor noted clean or published. Settled, all is as after a fault.
    #[test]
    fn an_unsettled_block_is_told_and_left_alone() {
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        // As the fault does it, up to where it changes the protection.
        assert!(!OPENING.swap_on(block(two)));
        for view in [one, two] {
            BESIDE.set(block(view));
            PUBLISHED.clear(block(view));
        }
        TOLD.set(block(one));
        for _ in 0..2 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
            assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
            assert!(writes(one, one + BLOCK, true).is_some() && !published(one, one + BLOCK));
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK));
            assert!(!writable(two) && !writable(one), "nothing changed");
        }
        assert!(!protect_alias(&guards(), block(two)), "being opened: no guard for another view");
        // The rest of the fault: the view is writable, and the next holder of
        // the lock settles it.
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe { windows_sys::Win32::System::Memory::VirtualProtect(two as *const _, BLOCK, PAGE_READWRITE, &mut old) };
        stripes::push(Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None, took: true });
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A late entry of a fault that found the block already writable must not
    /// undo a guard taken since: the block stays read-only with its PROTECTED
    /// bit and clean notes, and the title's next write still faults into the
    /// handler and is reported at the next asking. The other view the fault
    /// told as written keeps its guard notes too. (Upstream issue 817: without
    /// `took` the next write here was an access violation nobody took.)
    #[test]
    fn a_late_fault_leaves_the_guard_taken_since() {
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(one) && !writable(two));
        {
            let g = guards();
            assert!(g.protected.contains(block(one)) && g.protected.contains(block(two)));
            assert!(g.clean.contains(block(one)) && g.clean.contains(block(two)));
        }
        assert!(PROTECTED.any(block(one), block(one) + 1) && PROTECTED.any(block(two), block(two) + 1));
        assert!(!OPENING.any(block(two), block(two) + 1) && !unsettled(block(two), block(two) + 1));

        // The entry of a fault that found the block already writable, settled
        // after this guard was taken: its own VirtualProtect did not change
        // the protection, so the memory is still read-only. As `open_unlocked`
        // does, tell the other view as written and mark both views beside a
        // guard, clearing PUBLISHED, before queuing the entry.
        assert!(!OPENING.swap_on(block(two)));
        TOLD.set(block(one));
        BESIDE.set(block(one));
        BESIDE.set(block(two));
        PUBLISHED.clear(block(one));
        PUBLISHED.clear(block(two));
        stripes::push_holding(
            Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None, took: false },
            || {
                // Still holding the queue: another test's thread that takes the
                // guards' lock meanwhile settles it, but only after these.
                assert!(unsettled(block(one), block(one) + 1));
                assert!(unsettled(block(two), block(two) + 1));
                assert!(!writable(two));
            },
        );
        {
            // Whoever takes the lock next settles it: only this entry's bits
            // go; the guard taken since keeps its notes at both views.
            let g = guards();
            assert!(g.protected.contains(block(two)) && g.clean.contains(block(two)));
            assert!(g.protected.contains(block(one)) && g.clean.contains(block(one)));
            assert!(PROTECTED.any(block(two), block(two) + 1) && PROTECTED.any(block(one), block(one) + 1));
            assert!(!TOLD.any(block(one), block(one) + 1));
            assert!(!unsettled(block(one), block(one) + 1));
            assert!(!OPENING.any(block(two), block(two) + 1) && !unsettled(block(two), block(two) + 1));
        }
        assert!(!writable(one) && !writable(two), "the guard taken since is still there");

        // The block is still ours: a genuine fault opens it, and the next
        // asking reports it once and then nothing.
        UNLOCKED_IN_TEST.set(Some(true));
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((two + 16) as *mut u8).write(2) };
        UNLOCKED_IN_TEST.set(None);
        assert!(writable(two));
        {
            let g = guards();
            assert!(!g.protected.contains(block(two)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// Threads write the same guarded blocks at once, through both views of
    /// their pages, most with faults that take no lock: one opens a block, the
    /// others go on behind it, and the asking at each view after the writes
    /// tells them.
    #[test]
    fn faults_at_once_on_one_block_all_go_on() {
        faults_at_once_go_on(false);
    }

    /// As [`faults_at_once_on_one_block_all_go_on`], the faults that wait
    /// for another's opening going on by its bit (`VICTORY_OPEN_DONE`).
    #[test]
    fn faults_at_once_on_one_block_go_on_by_the_bit() {
        faults_at_once_go_on(true);
    }

    fn faults_at_once_go_on(bits: bool) {
        const THREADS: usize = 8;
        const ROUNDS: usize = 100;
        let (section, one, two) = two_views(2 * BLOCK);
        let barrier = std::sync::Barrier::new(THREADS + 1);
        let mut missed = None;
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let barrier = &barrier;
                s.spawn(move || {
                    UNLOCKED_IN_TEST.set(Some(t % 4 != 3));
                    OPEN_DONE_IN_TEST.set(Some(bits));
                    for round in 0..ROUNDS {
                        barrier.wait();
                        let view = if (round + t) % 3 == 0 { two } else { one };
                        // SAFETY: a word of a view, this thread's own.
                        unsafe { ((view + round % 2 * BLOCK + t * 8) as *mut u64).write_volatile(round as u64) };
                        barrier.wait();
                    }
                });
            }
            let mut last = [[0u64; 2]; 2];
            for round in 0..ROUNDS {
                barrier.wait();
                barrier.wait();
                let k = round % 2;
                for (v, view) in [one, two].into_iter().enumerate() {
                    let (now, written) = writes(view, view + 2 * BLOCK, true).expect("a view");
                    let number = written.iter().find(|w| w.0 == view / PAGE + k).map_or(0, |w| w.1);
                    // (Not asserted here: the writers would wait at the
                    // barrier for good.)
                    if number <= last[v][k] && missed.is_none() {
                        missed = Some(format!("round {round}, view {v}: {number} is not after {}", last[v][k]));
                    }
                    last[v] = [now; 2];
                }
            }
        });
        assert_eq!(missed, None);
        drop_views(section, &[one, two], 2 * BLOCK);
    }

    /// `VICTORY_OPEN_DONE`: a fault's opening without the lock sets the
    /// block's bit after its change of protection, and the next holder of the
    /// lock clears it with the opening's; a fault waiting for it goes on by
    /// the bit, [`AGAIN_MOST`] times in a row at one address, and then asks.
    /// (The lock held: no other test's thread settles the opening meanwhile.)
    #[test]
    fn an_opened_block_goes_by_its_bit_until_settled() {
        let (p, section, views) = placed(4, |_| Vec::new());
        let b = p / BLOCK;
        let (start, end) = (b * BLOCK, (b + 1) * BLOCK);
        assert_eq!(guard(start, end), Some(vec![b]));
        assert!(!writable(start) && !OPEN_DONE.any(b, b + 1));
        let at = start + 8;
        {
            let g = guards();
            assert_eq!(open_by_bits(b, at), Some(false), "nothing opened: waited for, not asked");
            assert!(open_unlocked(b));
            assert!(OPENING.any(b, b + 1) && OPEN_DONE.any(b, b + 1) && writable(at));
            assert!(!OPEN_DONE.any(b + 1, b + 4), "only what the change covered");
            for n in 0..AGAIN_MOST {
                assert_eq!(open_by_bits(b, at), Some(true), "time {n}");
            }
            assert_eq!(open_by_bits(b, at), None, "then Windows is asked");
            assert_eq!(open_by_bits(b, at + 8), Some(true), "another address counts anew");
            drop(g);
        }
        drop(guards());
        assert!(!OPENING.any(b, b + 1) && !OPEN_DONE.any(b, b + 1), "settled");
        assert_eq!(open_by_bits(b, at), Some(false));
        assert_eq!(guard(start, end), Some(vec![b]), "told as written");
        assert!(!writable(at), "guarded again");
        assert_eq!(guard(start, end), Some(Vec::new()));
        drop_placed(p, 4, section, &views);
    }

    /// A wider open sets the bit of each block its change covered, and none
    /// beyond; each is writable while its bit is set (only this test guards
    /// them), never set without its `OPENING` bit, and gone once settled.
    #[test]
    fn a_wider_open_sets_the_bit_of_each_block_it_opened() {
        let (p, section, views) = placed(12, |_| Vec::new());
        let a = group_in(p);
        let (start, end) = (a * BLOCK, (a + 8) * BLOCK);
        assert_eq!(guard(start, end), Some((a..a + 8).collect()));
        assert_eq!(guard(start, end), Some(Vec::new()));
        fault_at(a + 1, 4, false);
        for block in a..a + 8 {
            // (`OPENING`'s first: settling clears `OPEN_DONE`'s first.)
            let opening = OPENING.any(block, block + 1);
            let done = OPEN_DONE.any(block, block + 1);
            assert!(!done || opening, "block {}", block - a);
            assert!(!done || block < a + 4, "block {}", block - a);
            assert_eq!(writable(block * BLOCK), block < a + 4, "block {}", block - a);
        }
        drop(guards());
        assert!(!OPEN_DONE.any(a, a + 8) && !unsettled(a, a + 8));
        assert_eq!(guard(start, end), Some((a..a + 4).collect()));
        assert_eq!(guard(start, end), Some(Vec::new()));
        drop_placed(p, 12, section, &views);
    }

    /// The writes and askings of [`faults_that_take_no_lock_tell_the_same`],
    /// with faults that wait for another's opening going on by its bit.
    #[test]
    fn faults_that_go_by_the_bit_tell_the_same() {
        UNLOCKED_IN_TEST.set(Some(true));
        OPEN_DONE_IN_TEST.set(Some(true));
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        what_the_title_puts_in_beside_a_guard_is_told();
        stores_and_copies_of_the_title_leave_the_guard();
        bits_go_at_every_view();
        a_page_of_many_views_is_guarded_one_view_at_a_time();
        OPEN_DONE_IN_TEST.set(None);
        UNLOCKED_IN_TEST.set(None);
    }

    /// [`again`]: at most `most` times in a row at one address within a
    /// millisecond of each other; counted anew after a pause, at another
    /// address, and on each thread apart. (Upstream #1908's test.)
    #[test]
    fn a_write_is_made_again_a_few_times_at_most() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let (a, b) = (0x1000_0000usize, 0x1000_1000usize);
        assert!(again_at(a, 2, t0));
        assert!(again_at(a, 2, t0 + Duration::from_micros(200)));
        assert!(!again_at(a, 2, t0 + Duration::from_micros(400)));
        assert!(again_at(a, 2, t0 + Duration::from_millis(2)), "after a pause");
        assert!(again_at(b, 1, t0 + Duration::from_millis(2)), "another address");
        assert!(!again_at(b, 1, t0 + Duration::from_millis(2)));
        std::thread::spawn(move || {
            assert!(again_at(b, 1, t0 + Duration::from_millis(2)));
            assert!(!again_at(b, 1, t0 + Duration::from_millis(2)));
        })
        .join()
        .expect("another thread's count");
        assert!(!again_at(b, 1, t0 + Duration::from_millis(2)));
    }

    /// `VICTORY_KEEP_GUARD_LOCK`: with no hole in the range to ask Windows
    /// about, the asking keeps the guards' lock from its look to its
    /// guarding, and tells and guards the same as with it let go.
    #[test]
    fn an_asking_with_nothing_to_ask_windows_keeps_the_lock() {
        let (p, section, views) = placed(4, |_| Vec::new());
        let b = p / BLOCK;
        let (start, end) = (b * BLOCK, (b + 4) * BLOCK);
        for keep in [true, false, true] {
            KEEP_GUARD_LOCK_IN_TEST.set(Some(keep));
            // All written (by faults, after the first time round).
            for block in b..b + 4 {
                // SAFETY: a view's, opened by the handler if guarded.
                unsafe { ((block * BLOCK + 16) as *mut u8).write_volatile(2) };
            }
            let before = GUARD_RETAKES_IN_TEST.get();
            assert_eq!(guard(start, end), Some((b..b + 4).collect()), "keep {keep}");
            assert_eq!(GUARD_RETAKES_IN_TEST.get() - before, usize::from(!keep), "keep {keep}");
            assert!((b..b + 4).all(|block| !writable(block * BLOCK)), "guarded, keep {keep}");
            // Clean: no second look either way.
            assert_eq!(guard(start, end), Some(Vec::new()));
            assert_eq!(GUARD_RETAKES_IN_TEST.get() - before, usize::from(!keep));
            // Written, by a fault with or without the lock.
            UNLOCKED_IN_TEST.set(Some(keep));
            // SAFETY: a guarded view's, opened by the handler.
            unsafe { ((start + BLOCK + 8) as *mut u8).write_volatile(1) };
            UNLOCKED_IN_TEST.set(None);
            assert_eq!(guard(start, end), Some(vec![b + 1]), "keep {keep}");
            assert_eq!(guard(start, end), Some(Vec::new()));
        }
        KEEP_GUARD_LOCK_IN_TEST.set(None);
        drop_placed(p, 4, section, &views);
    }

    /// The askings of other tests, the lock kept where nothing is to be
    /// asked of Windows; holes among them are asked about as before.
    #[test]
    fn askings_with_the_lock_kept_tell_the_same() {
        KEEP_GUARD_LOCK_IN_TEST.set(Some(true));
        a_range_that_begins_in_an_unmapped_block_is_guarded();
        unmapped_blocks_are_reported_once_until_mapped();
        what_is_left_alone_is_no_known_hole();
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_block_just_written_rests();
        an_unsettled_block_is_told_and_left_alone();
        a_fault_that_takes_no_lock_is_settled_by_the_next_holder();
        a_wider_open_opens_the_group_and_tells_it_written();
        KEEP_GUARD_LOCK_IN_TEST.set(None);
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::{title_memory_reading, title_memory_remapping};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A change of mapping waits for a read in place that is under way, and
    /// a read in place waits for a change of mapping.
    #[test]
    fn reads_in_place_and_remappings_wait_for_each_other() {
        // A reader holds; the change does not begin until it lets go.
        let changed = Arc::new(AtomicBool::new(false));
        let reading = title_memory_reading();
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping();
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
        // A change holds; the read does not begin until it is done.
        let read = Arc::new(AtomicBool::new(false));
        let changing = title_memory_remapping();
        let (began, wait) = mpsc::channel();
        let reader = {
            let read = read.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _reading = title_memory_reading();
                read.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
        drop(changing);
        reader.join().unwrap();
        assert!(read.load(Ordering::SeqCst));
    }

    /// Texture reads by range (`VICTORY_TEXTURE_SCOPED_REMAP`): a change of
    /// another range goes on beside a read, one that overlaps the read's
    /// blocks waits for it, and while it waits a read beside it begins and
    /// one of its range does not. (Ignored: while it holds a read, a change
    /// of unknown range in a test beside it would wait for the read, and
    /// this test's change for that one: `--ignored --test-threads=1`.)
    #[test]
    #[ignore = "run alone"]
    fn texture_reads_by_range_wait_only_for_changes_they_overlap() {
        use super::{range_reading, title_memory_remapping_in};
        const B: usize = super::BLOCK;
        // Ranges only: nothing there is read.
        let at = 0x7000_0000_0000usize;
        let reading = range_reading(at + 5, at + B + 5, true).unwrap();
        let beside = std::thread::spawn(move || drop(title_memory_remapping_in(|| Some(at + 3 * B..at + 4 * B))));
        beside.join().unwrap();
        let changed = Arc::new(AtomicBool::new(false));
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping_in(|| Some(at + B..at + 2 * B));
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the change began under a read of its range");
        assert!(range_reading(at + 5 * B, at + 6 * B, false).is_some(), "a read beside the change waited");
        assert!(range_reading(at + B + 7, at + B + 8, false).is_none(), "a read of the change's range began");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod many_askers_tests {
    use super::{PAGE, writes};
    use windows_sys::Win32::System::Memory::*;

    /// Threads that write pages and ask about overlapping ranges at the same
    /// time: whoever wrote a page before asking is told of that write (by
    /// its own asking or by one that took the kernel's answer before it).
    #[test]
    fn no_write_is_lost_between_askers() {
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const THREADS: usize = 8;
        // SAFETY: a reservation of our own, freed at the end.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..4000 {
                        let page = next(PAGES);
                        let from = page - next(page.min(12) + 1);
                        let to = page + 1 + next((PAGES - page).min(12));
                        // SAFETY: committed memory of ours; what the racing
                        // writers leave in it does not matter.
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// The same of view memory, which is guarded: what its bits answer
    /// misses no write either, however often blocks are opened and guarded
    /// again between.
    #[test]
    fn no_write_to_views_is_lost_between_askers() {
        writes_to_views_are_not_lost::<1>(0, 0);
    }

    /// The same with blocks that rest after a write ([`super::rest`]).
    #[test]
    fn no_write_to_resting_views_is_lost_between_askers() {
        writes_to_views_are_not_lost::<1>(50, 0);
        writes_to_views_are_not_lost::<3>(50, 0);
    }

    /// The same of pages shown at three addresses, each of which has copies
    /// of its own: a write through any of them, or put past the guards, is
    /// told at all. A fourth view comes and goes meanwhile, and is written
    /// too. (The first assertion fails within a few rounds if a guard holds
    /// for one address only, `VICTORY_VIEW_GUARD=0`.)
    #[test]
    fn no_write_through_another_view_is_lost_between_askers() {
        writes_to_views_are_not_lost::<3>(0, 0);
    }

    /// The same with write faults that take no lock (`VICTORY_FAULT_UNLOCKED`,
    /// from trustno1-coder/VIctory-NVIDIA 3f55056): on every thread, and on
    /// half of them while the others take it, of one view and of three,
    /// resting and not.
    #[test]
    fn no_write_is_lost_when_faults_take_no_lock() {
        const ALL: u32 = u32::MAX;
        const HALF: u32 = 0x5555_5555;
        writes_to_views_are_not_lost::<1>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, HALF);
        writes_to_views_are_not_lost::<1>(50, HALF);
        writes_to_views_are_not_lost::<3>(50, ALL);
    }

    /// `VICTORY_FAULT_UNLOCKED` is on unless it is `0` (adapted from
    /// trustno1-coder/VIctory-NVIDIA pull request 516, henriazz10: there a
    /// function of the variable's value, here `crate::toggled!`, read once a
    /// process, so `0` is asked of a process of its own).
    #[test]
    fn unlocked_defaults_on_unless_zero() {
        if std::env::var_os("VICTORY_FAULT_UNLOCKED").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(super::unlocked_switch(), "on when not set");
        }
        let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
            .args(["--exact", "watch::many_askers_tests::unlocked_is_off_at_zero", "--ignored", "--test-threads=1"])
            .env("VICTORY_FAULT_UNLOCKED", "0")
            .env_remove("VICTORY_AB")
            .output()
            .expect("the test binary runs");
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
    }

    /// Run alone by [`unlocked_defaults_on_unless_zero`], with the switch `0`.
    #[test]
    #[ignore = "run by unlocked_defaults_on_unless_zero with VICTORY_FAULT_UNLOCKED=0"]
    fn unlocked_is_off_at_zero() {
        assert_eq!(std::env::var_os("VICTORY_FAULT_UNLOCKED").as_deref(), Some(std::ffi::OsStr::new("0")));
        assert!(!super::unlocked_switch());
    }

    /// The same with write faults that open the page written alone
    /// (`VICTORY_GUARD_PAGES`, ported from SandBar-developer), each write to a
    /// 4 KiB part of its block chosen at random, and that part told too: of
    /// one view and of three (whose pages go the whole way), resting and not,
    /// the faults taking the guards' lock or not.
    #[test]
    fn no_write_is_lost_when_faults_open_one_page() {
        const ALL: u32 = u32::MAX;
        const HALF: u32 = 0x5555_5555;
        writes_to_views_are_not_lost_in::<1>(0, 0, true);
        writes_to_views_are_not_lost_in::<1>(0, ALL, true);
        writes_to_views_are_not_lost_in::<1>(50, HALF, true);
        writes_to_views_are_not_lost_in::<3>(0, HALF, true);
        writes_to_views_are_not_lost_in::<3>(50, ALL, true);
    }

    fn writes_to_views_are_not_lost<const VIEWS: usize>(rest: u64, unlocked: u32) {
        writes_to_views_are_not_lost_in::<VIEWS>(rest, unlocked, false);
    }

    /// `unlocked`: a bit for each writing thread whose faults take no lock;
    /// the one that maps a view and writes it has the top bit. `by_page`: the
    /// faults open the page written alone (`VICTORY_GUARD_PAGES`), and the
    /// threads write any 4 KiB part of a block (not only its first), and
    /// check that the part is told.
    fn writes_to_views_are_not_lost_in<const VIEWS: usize>(rest: u64, unlocked: u32, by_page: bool) {
        let rest = std::time::Duration::from_micros(rest);
        const PAGES: usize = 12;
        const THREADS: usize = 8;
        // SAFETY: views of a section of our own.
        let (section, all): (usize, [usize; VIEWS]) = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            crate::title_memory_section(section as usize, (PAGES * PAGE) as u64, true);
            let all = std::array::from_fn(|_| {
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
                assert!(at != 0 && at.is_multiple_of(PAGE));
                super::title_memory_remapped(at, PAGES * PAGE);
                crate::title_memory_view(at, PAGES * PAGE, section as usize, 0);
                at
            });
            (section as usize, all)
        };
        let by_bits = std::sync::atomic::AtomicUsize::new(0);
        let past = std::sync::atomic::AtomicUsize::new(0);
        let title_beside = std::sync::atomic::AtomicUsize::new(0);
        let opened_by_page = super::pages::OPENED_IN_TEST.load(std::sync::atomic::Ordering::Relaxed);
        std::thread::scope(|s| {
            if VIEWS > 1 {
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(Some(unlocked >> 31 != 0));
                    super::pages::ON_IN_TEST.set(Some(by_page));
                    let mut last = [0u64; VIEWS];
                    for round in 0..300usize {
                        let (page, asked) = (round * 5 % PAGES, round % VIEWS);
                        // SAFETY (all): a view of one page of the section,
                        // this thread's alone.
                        let one = unsafe {
                            MapViewOfFile(section as _, FILE_MAP_WRITE, 0, (page * PAGE) as u32, PAGE).Value as usize
                        };
                        assert_ne!(one, 0);
                        super::title_memory_remapped(one, PAGE);
                        crate::title_memory_view(one, PAGE, section, (page * PAGE) as u64);
                        unsafe { ((one + THREADS * 8) as *mut u64).write_volatile(round as u64) };
                        let (now, written) =
                            writes(all[asked] + page * PAGE, all[asked] + (page + 1) * PAGE, true).expect("a view");
                        let number = written.first().map_or(0, |w| w.1);
                        assert!(number > last[asked], "page {page}, through a new view: {number} is not after {}", last[asked]);
                        last[asked] = now.max(last[asked]);
                        {
                            let _changing = super::title_memory_remapping();
                            super::title_memory_unmapping(one, PAGE);
                            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: one as *mut _ }) };
                        }
                        last = [last[asked]; VIEWS];
                    }
                });
            }
            for t in 0..THREADS {
                let (by_bits, past, title_beside) = (&by_bits, &past, &title_beside);
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(Some(unlocked >> t & 1 != 0));
                    super::pages::ON_IN_TEST.set(Some(by_page));
                    let mut last = [[0u64; PAGES]; VIEWS];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        // Written through one view, asked about at another.
                        let (through, asked) = (all[next(VIEWS)], next(VIEWS));
                        #[allow(unused_assignments)]
                        let mut how = 0;
                        let (at, last) = (all[asked], &mut last[asked]);
                        // Of a page taken before, the part written is told
                        // too (taken for the first time, it is taken whole).
                        let told = |part: usize, taken: u64| {
                            taken == 0 || super::parts_written(&[(at / PAGE + page, taken)])[0] >> part & 1 != 0
                        };
                        #[allow(unused_assignments)]
                        let mut part = 0;
                        if next(4) != 0 {
                            // As in the test above, or after a word of ours,
                            // or past the guard. (By the page: in any part of
                            // the block.)
                            part = if by_page { next(super::PARTS) } else { 0 };
                            let word = through + page * PAGE + part * super::KERNEL_PAGE + t * 8;
                            // SAFETY (both): as above.
                            // (Waited for: other tests hold changes of mapping.)
                            // (Some as a copy of the title's, or a store of it, does.)
                            if next(3) == 0
                                && super::put_beside(word / PAGE, 1, |delta| unsafe {
                                    (word.wrapping_add(delta) as *mut u64).write_volatile(3);
                                }) == super::Beside::Done
                            {
                                title_beside.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                                let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                                assert!(number > last[page], "page {page}, beside: {number} is not after {}", last[page]);
                                assert!(told(part, last[page]), "page {page}, beside: part {part} not told");
                                for l in &mut last[from..to] {
                                    *l = now;
                                }
                                continue;
                            }
                            let reading = (next(3) == 0).then(super::title_memory_reading);
                            how = usize::from(reading.is_some());
                            let beside = reading.as_ref().and_then(|_| crate::inplace::beside(word, 8));
                            if let Some(to) = beside {
                                unsafe { (to as *mut u64).write_volatile(2) };
                                super::landed_beside(&[word / 4096], &[(word, 8)]);
                                past.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                assert_eq!(unsafe { (word as *const u64).read_volatile() }, 2, "put elsewhere");
                            } else {
                                how += 2;
                                if next(4) == 0 {
                                    super::writing(word, 8);
                                    how += 4;
                                }
                                unsafe { (word as *mut u64).write_volatile(1) };
                            }
                        } else {
                            // Nothing written: what is asked counts as before.
                            by_bits.fetch_add(
                                usize::from(super::published(at + from * PAGE, at + to * PAGE)),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let (now, _) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                            continue;
                        }
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(
                            number > last[page],
                            "{VIEWS} views, page {page}, through {:x} ({how}), asked at {:x}: {number} is not after {}",
                            through / PAGE + page,
                            at / PAGE + page,
                            last[page]
                        );
                        assert!(told(part, last[page]), "{VIEWS} views, page {page} ({how}): part {part} not told");
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        assert!(past.into_inner() > 0, "nothing was put past the guards");
        assert!(title_beside.into_inner() > 0, "nothing of the title's was put in beside the guards");
        if by_page && VIEWS == 1 {
            let opened = super::pages::OPENED_IN_TEST.load(std::sync::atomic::Ordering::Relaxed) - opened_by_page;
            assert!(opened > 0, "no fault opened a page alone");
        }
        // (The view stays: at its address other tests' memory would be told
        // of these writes.)
    }

    /// A range of a placeholder with views in it is known whole, its holes
    /// among it, until something is mapped into one, unmapped from it or
    /// allocated there. A hole that is no placeholder's is asked about.
    #[test]
    fn holes_are_known_until_the_runtime_tells() {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 8;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section)
        };
        let map = |block: usize| unsafe {
            let to = at + block * PAGE;
            VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                to as *const _,
                (block * PAGE) as u64,
                PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, to);
            super::title_memory_remapped(to, PAGE);
        };
        map(1);
        map(5);
        assert!(super::placeholder(at / PAGE) && super::placeholder(at / PAGE + 7) && !super::placeholder(at / PAGE + 5));
        let end = at + BLOCKS * PAGE;
        let ask = |since: u64| -> (u64, Vec<usize>) {
            let (now, written) = writes(at, end, true).expect("a view");
            (now, written.into_iter().filter(|w| w.1 > since).map(|w| w.0 - at / PAGE).collect())
        };
        let (first, all) = ask(0);
        assert_eq!(all, (0..BLOCKS).collect::<Vec<_>>());
        assert!(super::published(at, end), "with its holes");
        // Written; mapped into; unmapped.
        unsafe { ((at + 5 * PAGE) as *mut u8).write_volatile(1) };
        assert!(!super::published(at, end));
        let (second, all) = ask(first);
        assert_eq!(all, [5]);
        map(2);
        assert!(!super::published(at, end));
        let (third, all) = ask(second);
        assert_eq!(all, [2]);
        unsafe { ((at + 2 * PAGE) as *mut u8).write_volatile(1) };
        let (fourth, all) = ask(third);
        assert_eq!(all, [2]);
        super::title_memory_unmapping(at + 5 * PAGE, PAGE);
        unsafe {
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + 5 * PAGE) as *mut _ };
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER);
        }
        let (fifth, all) = ask(fourth);
        assert_eq!(all, [5]);
        assert!(super::published(at, end));
        // Told of memory there, though there is none: asked about again.
        super::title_memory_allocated(at, PAGE);
        assert!(!super::published(at, end));
        let (_, all) = ask(fifth);
        assert_eq!(all, []);
        // A reservation of the ordinary kind is no placeholder.
        let plain = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(!super::placeholder(plain / PAGE));
        super::look_at_holes();
        assert!(!super::published(at, end), "block 0 stays asked about");
        assert!(super::published(at + PAGE, end), "the others are as they were");
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// Pages mapped into a placeholder, written and unmapped again, each by a
    /// thread of its own as the runtime does it, while others ask about all
    /// of it: what was written, and that a page came or went, is told to
    /// whoever asks after it, and blocks are known by their bits meanwhile.
    #[test]
    fn no_mapping_is_lost_between_askers() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 12;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            for block in 0..BLOCKS - 1 {
                VirtualFree((at + block * PAGE) as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section as usize)
        };
        let end = at + BLOCKS * PAGE;
        let (stop, by_bits) = (AtomicBool::new(false), AtomicUsize::new(0));
        let number = |written: &[(usize, u64)], block: usize| written.iter().find(|w| w.0 == at / PAGE + block).map_or(0, |w| w.1);
        std::thread::scope(|s| {
            let mappers: Vec<_> = (0..4usize)
                .map(|t| {
                    let number = &number;
                    s.spawn(move || {
                        for round in 0..120 {
                            let block = t * 3 + round % 3;
                            let to = at + block * PAGE;
                            let (before, _) = writes(at, end, true).expect("a view");
                            unsafe {
                                let view = MapViewOfFile3(
                                    section as _,
                                    GetCurrentProcess(),
                                    to as *const _,
                                    (block * PAGE) as u64,
                                    PAGE,
                                    MEM_REPLACE_PLACEHOLDER,
                                    PAGE_READWRITE,
                                    std::ptr::null_mut(),
                                    0,
                                );
                                assert_eq!(view.Value as usize, to);
                                super::title_memory_remapped(to, PAGE);
                                (to as *mut u8).write_volatile(round as u8);
                            }
                            let (mapped, written) = writes(at, end, true).expect("a view");
                            assert!(number(&written, block) > before, "mapped and written: not told");
                            unsafe { ((to + 9) as *mut u8).write_volatile(round as u8) };
                            let (again, written) = writes(to, to + PAGE, true).expect("a view");
                            assert!(number(&written, block) > mapped, "written again: not told");
                            super::title_memory_unmapping(to, PAGE);
                            unsafe {
                                let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: to as *mut _ };
                                assert_ne!(UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER), 0);
                            }
                            let _ = again;
                        }
                    })
                })
                .collect();
            for t in 0..3usize {
                let (stop, by_bits) = (&stop, &by_bits);
                s.spawn(move || {
                    let mut k = t;
                    while !stop.load(Ordering::Relaxed) {
                        k = (k * 5 + 3) % 64;
                        let (from, to) = (at + k % 6 * PAGE, end - k / 8 % 5 * PAGE);
                        by_bits.fetch_add(usize::from(super::published(from, to)), Ordering::Relaxed);
                        assert!(writes(from, to, true).is_some());
                    }
                });
            }
            let failed = mappers.into_iter().map(|m| m.join()).filter(Result::is_err).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        // All unmapped: known whole, and nothing but holes.
        writes(at, end, true).expect("a view");
        assert!(super::published(at, end));
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// The two tests around, with write faults that take no lock (upstream
    /// 3f55056).
    #[test]
    fn bits_and_holes_with_faults_that_take_no_lock() {
        super::UNLOCKED_IN_TEST.set(Some(true));
        bits_go_with_the_guard();
        holes_are_known_until_the_runtime_tells();
        super::UNLOCKED_IN_TEST.set(None);
    }

    /// The two tests around, the guards' lock kept where no hole is to be
    /// asked about (`VICTORY_KEEP_GUARD_LOCK`).
    #[test]
    fn bits_and_holes_with_the_guards_lock_kept() {
        super::KEEP_GUARD_LOCK_IN_TEST.set(Some(true));
        bits_go_with_the_guard();
        holes_are_known_until_the_runtime_tells();
        super::KEEP_GUARD_LOCK_IN_TEST.set(None);
    }

    /// A block's bit goes with everything that makes it the title's to write,
    /// or forgets it.
    #[test]
    fn bits_go_with_the_guard() {
        // SAFETY: a view of a section of our own, which stays.
        let at = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * PAGE) as u32, std::ptr::null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize
        };
        let end = at + 2 * PAGE;
        let takes: [&dyn Fn(); 4] = [
            &|| super::title_memory_remapped(at, PAGE),
            // SAFETY: the view.
            &|| unsafe { ((at + 8) as *mut u8).write_volatile(1) },
            &|| super::writing(at, 1),
            // (Told again, as of a view mapped there next: it is read-only.)
            &|| {
                super::title_memory_unmapping(at, PAGE);
                assert!(!super::published(at, end), "forgotten");
                super::title_memory_remapped(at, PAGE);
                let mut old = 0;
                // SAFETY: the view.
                unsafe { VirtualProtect(at as *const _, PAGE, PAGE_READWRITE, &mut old) };
            },
        ];
        for (i, take) in takes.iter().enumerate() {
            writes(at, end, true).expect("a view");
            assert!(super::published(at, end), "{i}");
            take();
            assert!(!super::published(at, end), "{i}");
            assert!(super::published(at + PAGE, end), "{i}: the other block");
        }
        super::title_memory_unmapping(at, 2 * PAGE);
    }

    /// A range's bits are all of its blocks', whatever lies beside them.
    #[test]
    fn bits_of_ranges() {
        static BITS: super::Bits = super::Bits::new();
        let blocks = [0usize, 1, 63, 64, 65, 127, 128, 200, 65535, 65536, 65537, 1 << 20, (1 << 31) - 1];
        for &b in &blocks {
            assert!(!BITS.all(b, b + 1));
            BITS.set(b);
            assert!(BITS.all(b, b + 1));
        }
        assert!(BITS.all(0, 2) && BITS.all(63, 66) && BITS.all(127, 129) && BITS.all(65535, 65538));
        assert!(!BITS.all(0, 3) && !BITS.all(62, 64) && !BITS.all(65534, 65536) && !BITS.all(5, 5));
        for b in 300..700 {
            BITS.set(b);
        }
        assert!(BITS.all(300, 700) && !BITS.all(299, 700) && !BITS.all(300, 701));
        BITS.clear(511);
        assert!(!BITS.all(300, 700) && BITS.all(300, 511) && BITS.all(512, 700));
        assert!(!BITS.all(1 << 40, (1 << 40) + 1), "outside the address space");
        // Cleared by ranges, whatever lies beside them; to the end of all.
        BITS.clear_all(310, 400);
        assert!(!BITS.any(310, 400) && BITS.all(300, 310) && BITS.all(400, 511) && BITS.all(512, 700));
        BITS.clear_all(65535, 65536);
        assert!(!BITS.any(65535, 65536) && BITS.all(65536, 65538));
        BITS.clear_all(0, usize::MAX);
        assert!(!BITS.any(0, 1 << 31));
        assert!(!BITS.swap_on(70) && BITS.swap_on(70) && BITS.all(70, 71));
    }
}
