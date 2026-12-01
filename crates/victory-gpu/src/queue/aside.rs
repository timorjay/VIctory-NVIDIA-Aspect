//! The title's page mappings made aside (`VICTORY_PAGE_MAP_ASIDE=1`; off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs).
//!
//! The title's `CopyPageMappingsBatchX` returns at once and a thread of ours
//! (`victory-page-maps`) maps the pages, batch after batch, in the order they
//! were asked for. Until a batch is done its pages show what they showed
//! before, so everything that could see them waits for it:
//!
//! - the queue the batch was given to stands behind it (`super::pages_behind`:
//!   in the line of [`super::behind`], or in what the queue holds), so a
//!   signal the title makes on that queue after the call, and every later
//!   submission of it, comes after the pages are there, as the console's queue
//!   does a page mapping in turn with its work;
//! - every submission made while a batch is on its way, of whatever queue,
//!   stands behind the last batch asked for (`super::execute`): no list reads
//!   pages still being mapped (title memory is copied at submission,
//!   `crate::host::copy_mapped`);
//! - a present that runs what queues still stand at does not run past a
//!   batch: it waits for it ([`until`]);
//! - the title's own mapping calls (`XMemMapPhysicalPages`, its scatter, its
//!   `VirtualAlloc` at an address and `VirtualFree` of a size) wait for the
//!   batches asked for before them that map over or from their pages
//!   ([`settled_over`]; `VICTORY_PAGE_WAIT_ALL=1`: for all of them), and
//!   `XMemFreePhysicalPages` and the `VirtualFree` of a whole allocation for
//!   all of them ([`settled`]): a batch maps the pool pages it was asked for,
//!   and the title's later mapping or unmapping of those pages comes after
//!   it (a change of other pages commutes with the batch);
//! - a batch that would map over the pool it maps from is mapped in the
//!   title's call, after those on their way;
//! - with the switch off, a call maps in the title's call as before, after the
//!   batches still on their way (switched off since);
//! - a fault on title memory that is not there waits for the batches on their
//!   way, as long as they move on (`crate::watch`).
//!
//! Why: while the camera turns the title streams textures and asks for about
//! 1,100 page unmaps and 1,100 maps a second, each waiting for the address
//! space's lock; its main thread waited 3-40 ms inside this call in slow
//! frames. Some launches enter a slow state of that lock (an unmap 1-3 ms
//! instead of 0.01 ms); aside cuts what that costs the title's main thread.
//!
//! Source: Biskwit/VIctory-reloaded (GPL-3.0, as this), commits ba4528a (the
//! mechanism), e4a238d (the title's mappings ordered after it), 8184782 and
//! 412ee35 (they wait for the batches over or from their pages alone), by
//! Biskwit; on by default there since 8b99a1f, off here. Measured there,
//! moving: 21.9 -> 25.1 fps, p95 85.8 -> 52.3 ms, frames over 100 ms 51 ->
//! 14; still 27.1 -> 28.1 fps. What differs: there only the batch's own queue
//! stood behind it, and only with submissions prepared by a thread of ours
//! (`VICTORY_ASYNC_SUBMIT=1`); here every submission made while a batch is on
//! its way stands behind it, also where queues hold what waits (the
//! launcher's settings), and a present never forces a queue past a batch.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Ranges of a batch: `(to, from, bytes)`, `from` 0 unmaps.
type Ranges = Vec<(u64, u64, u64)>;

/// Batches to map, by number.
static BATCHES: Mutex<VecDeque<(u64, Ranges)>> = Mutex::new(VecDeque::new());
static MORE: Condvar = Condvar::new();
/// The last batch asked for, and the last one mapped (batches are numbered
/// from 1 in the order asked for and mapped in that order).
static ASKED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
/// What each batch on its way maps over and from, by number: sorted, joined
/// `[start, end)` ranges ([`settled_over`]). Put in under [`BATCHES`]' lock,
/// in the order of the numbers; taken out when the batch is done.
static TOUCHED: Mutex<VecDeque<(u64, Vec<(u64, u64)>)>> = Mutex::new(VecDeque::new());

thread_local! {
    /// This is the thread that maps the batches: it never waits for them.
    static MAPPER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What waited for batches on their way ([`until`]).
#[derive(Clone, Copy)]
pub(super) enum Wait {
    /// A fault on title memory that was not there.
    Fault,
    /// A mapping call of the title's own.
    TitleMap,
    /// A page-mapping copy made in the title's call.
    AtOnce,
    /// A queue forced past what it stood at (at a present).
    Queue,
}

/// Since the last line: per [`Wait`] the waits and their microseconds; then
/// batches, ranges, the most batches on their way, waits given up (no batch
/// was done for [`STILL`]), and the title's mapping calls that found batches
/// on their way ([`settled_over`]).
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];
const BATCHES_SENT: usize = 8;
const RANGES: usize = 9;
const DEEPEST: usize = 10;
const GAVE_UP: usize = 11;
const LOOKED: usize = 12;

/// A wait gives up when no batch was done for this long.
const STILL: Duration = Duration::from_secs(2);

/// Whether the title's page-mapping copies are made aside: the switch, and
/// the thread (started at the first call that asks).
///
/// Read at each call: switched off, a call first waits for the batches still
/// on their way and then maps in the title's call as before; everything that
/// stands behind a batch (queues, submissions, the title's own mapping calls)
/// looks at the batches themselves, not at the switch.
pub(super) fn wanted() -> bool {
    crate::asked!("VICTORY_PAGE_MAP_ASIDE") && started()
}

/// `VICTORY_PAGE_WAIT_ALL=1` (off; with `VICTORY_AB` naming it, on and off
/// while the title runs): a mapping call of the title's own waits for every
/// batch on its way, not only for those over or from its pages
/// ([`settled_over`]).
fn wait_all() -> bool {
    crate::asked!("VICTORY_PAGE_WAIT_ALL")
}

/// Starts the thread, once: whether there is one.
fn started() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| match std::thread::Builder::new().name("victory-page-maps".into()).spawn(work) {
        Ok(_) => {
            tracing::info!("the title's page mappings are made by a thread of ours (VICTORY_PAGE_MAP_ASIDE=1)");
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "no thread to make page mappings aside: they are made in the title's call");
            false
        }
    })
}

/// Runs `ranges` with the runtime's mapper: whether it did them all.
fn run(ranges: &[(u64, u64, u64)]) -> bool {
    match (crate::resource::many_page_mapper(), crate::resource::page_mapper()) {
        (Some(many), _) => many(ranges),
        (None, Some(map)) => ranges.iter().all(|&(to, from, len)| map(to, from, len)),
        (None, None) => false,
    }
}

fn work() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    MAPPER.set(true);
    let mut said = Instant::now();
    loop {
        let (number, ranges) = {
            let mut batches = super::lock(&BATCHES);
            loop {
                match batches.pop_front() {
                    Some(batch) => break batch,
                    None => batches = MORE.wait(batches).unwrap_or_else(|e| e.into_inner()),
                }
            }
        };
        let ok = {
            #[cfg(test)]
            let _held = super::lock(&tests::HOLD);
            let _mapping = crate::timeline::span("page mappings made aside");
            // (A batch that panicked is done all the same: everything that
            // stands behind it would wait for it for good.)
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&ranges))).unwrap_or(false)
        };
        if !ok {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("a page mapping failed (VICTORY_PAGE_MAP_ASIDE)"));
        }
        // Before the queues are looked at (`super::pages_moved`, which takes
        // the lock `super::pages_behind` reads this under).
        DONE.store(number, Ordering::SeqCst);
        super::pages_moved();
        // What it touched is no batch on its way's any more (also when no
        // mapping call of the title's looks for a while).
        {
            let mut touched = super::lock(&TOUCHED);
            while touched.front().is_some_and(|&(n, _)| n <= number) {
                touched.pop_front();
            }
        }
        if said.elapsed() >= Duration::from_secs(5) {
            line(said.elapsed());
            said = Instant::now();
        }
    }
}

/// What was done and waited for since the last line.
fn line(over: Duration) {
    let s: [u64; 13] = std::array::from_fn(|i| STATS[i].swap(0, Ordering::Relaxed));
    let ms = |i: usize| s[i] as f64 / 1e3;
    tracing::info!(
        "page mappings made aside in the last {:.1} s (VICTORY_PAGE_MAP_ASIDE=1): {} batches, {} ranges, at most {} on their \
         way; waited for them: {} faults {:.1} ms, {} title mapping calls {:.1} ms (of {} that found batches on their way), \
         {} copies made at once {:.1} ms, {} queues at a present {:.1} ms; {} waits given up",
        over.as_secs_f64(),
        s[BATCHES_SENT],
        s[RANGES],
        s[DEEPEST],
        s[0],
        ms(1),
        s[2],
        ms(3),
        s[LOOKED],
        s[4],
        ms(5),
        s[6],
        ms(7),
        s[GAVE_UP]
    );
}

/// Whether no page `ranges` map over (`to`, bytes) lies in the pool
/// `[pool, pool + bytes)` they map from: the pages come from the pool when
/// the thread maps them, not when they were asked for.
pub(super) fn clear_of(ranges: &[(u64, u64, u64)], pool: u64, bytes: u64) -> bool {
    ranges.iter().all(|&(to, _, len)| to.saturating_add(len) <= pool || to >= pool.saturating_add(bytes))
}

/// Hands `ranges` (`to`, `from`, bytes; `from` 0 unmaps) to the thread: the
/// number of the batch, which [`mapped`] answers for.
pub(super) fn send(ranges: Ranges) -> u64 {
    STATS[RANGES].fetch_add(ranges.len() as u64, Ordering::Relaxed);
    STATS[BATCHES_SENT].fetch_add(1, Ordering::Relaxed);
    let touched = touched(&ranges);
    let mut batches = super::lock(&BATCHES);
    // (Under the lock: numbers in the order of the line, and of what they
    // touch.)
    let number = ASKED.fetch_add(1, Ordering::SeqCst) + 1;
    super::lock(&TOUCHED).push_back((number, touched));
    batches.push_back((number, ranges));
    STATS[DEEPEST].fetch_max(batches.len() as u64, Ordering::Relaxed);
    drop(batches);
    MORE.notify_one();
    number
}

/// Whether batch `number` is mapped (and every one before it).
pub(super) fn mapped(number: u64) -> bool {
    DONE.load(Ordering::SeqCst) >= number
}

/// The last batch asked for, if it is not mapped yet.
pub(super) fn pending() -> Option<u64> {
    let asked = ASKED.load(Ordering::SeqCst);
    (DONE.load(Ordering::SeqCst) < asked).then_some(asked)
}

/// Waits until the batches asked for so far are mapped (not on the thread
/// itself; given up once none was done for [`STILL`]): whether any was on
/// its way. Allocates nothing and takes no lock: called from the fault
/// handler.
pub(super) fn settled(why: Wait) -> bool {
    until(ASKED.load(Ordering::SeqCst), why)
}

/// The pages `ranges` map over and from: sorted, joined `[start, end)`.
fn touched(ranges: &[(u64, u64, u64)]) -> Vec<(u64, u64)> {
    let mut all: Vec<(u64, u64)> = ranges
        .iter()
        .flat_map(|&(to, from, len)| {
            [Some((to, to.saturating_add(len))), (from != 0).then_some((from, from.saturating_add(len)))]
        })
        .flatten()
        .collect();
    all.sort_unstable();
    let mut joined: Vec<(u64, u64)> = Vec::with_capacity(all.len());
    for (start, end) in all {
        match joined.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => joined.push((start, end)),
        }
    }
    joined
}

/// Whether sorted, joined `pages` hold any of `[start, end)`.
fn overlaps(pages: &[(u64, u64)], start: u64, end: u64) -> bool {
    let i = pages.partition_point(|&(_, e)| e <= start);
    pages.get(i).is_some_and(|&(s, _)| s < end)
}

/// A mapping call of the title's own over `spans` (`[start, end)`): waits
/// until the last batch on its way that maps over or from any of them is
/// mapped (and every one before it), and for none other: the batch maps the
/// pool page it was asked for, and the title's change of a page it maps
/// over comes after it; a change of other pages commutes with it. A title
/// that waits for the copy's fence before it uses those pages again never
/// meets one. Whether it waited.
pub(super) fn settled_over(spans: &[(u64, u64)]) -> bool {
    if DONE.load(Ordering::SeqCst) >= ASKED.load(Ordering::SeqCst) || MAPPER.get() {
        return false;
    }
    STATS[LOOKED].fetch_add(1, Ordering::Relaxed);
    if wait_all() {
        return settled(Wait::TitleMap);
    }
    let last = {
        let touched = super::lock(&TOUCHED);
        touched
            .iter()
            .rev()
            .find(|(_, pages)| spans.iter().any(|&(start, end)| overlaps(pages, start, end)))
            .map(|&(number, _)| number)
    };
    last.is_some_and(|last| until(last, Wait::TitleMap))
}

/// Waits as [`settled`] does until batch `asked` is mapped: whether it was
/// on its way.
pub(super) fn until(asked: u64, why: Wait) -> bool {
    let mut done = DONE.load(Ordering::SeqCst);
    if done >= asked || MAPPER.get() {
        return false;
    }
    let began = Instant::now();
    let mut moved = began;
    let mut spins = 0u32;
    while done < asked {
        if moved.elapsed() >= STILL {
            STATS[GAVE_UP].fetch_add(1, Ordering::Relaxed);
            // (Not from the fault handler, which may have interrupted a
            // thread inside the log: counted there, in the 5 s line.)
            if !matches!(why, Wait::Fault) {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| {
                    tracing::warn!(
                        done,
                        asked,
                        "a wait for page mappings made aside gave up: none was done for 2 s (VICTORY_PAGE_MAP_ASIDE)"
                    );
                });
            }
            break;
        }
        spins += 1;
        if spins < 1000 {
            std::thread::yield_now();
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
        let now = DONE.load(Ordering::SeqCst);
        if now != done {
            (done, moved) = (now, Instant::now());
        }
    }
    let i = why as usize * 2;
    STATS[i].fetch_add(1, Ordering::Relaxed);
    STATS[i + 1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Held by the thread while it maps a batch: a test that holds it keeps
    /// a batch on its way.
    pub(super) static HOLD: Mutex<()> = Mutex::new(());

    /// One test of the thread at a time: they share it and its hold.
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    const P: u64 = 64 << 10;

    /// Batches get numbers in turn, and a wait for the last of them returns
    /// once it, and every one before it, is mapped.
    #[test]
    fn batches_are_numbered_in_turn_and_waited_for() {
        let _one = one_at_a_time();
        assert!(started());
        let numbers: Vec<u64> = (0..3).map(|_| send(Vec::new())).collect();
        assert!(numbers.windows(2).all(|w| w[1] == w[0] + 1));
        until(numbers[2], Wait::Queue);
        assert!(mapped(numbers[0]) && mapped(numbers[2]));
        assert!(!mapped(u64::MAX));
        // Nothing on its way: nothing to wait for.
        assert!(!until(numbers[2], Wait::Queue));
    }

    /// A mapping call of the title's own waits for a batch on its way over
    /// or from its pages, and not for one elsewhere.
    #[test]
    fn a_title_mapping_call_waits_for_the_batches_over_its_pages() {
        let _one = one_at_a_time();
        assert!(started());
        let held = HOLD.lock().unwrap_or_else(|e| e.into_inner());
        let number = send(vec![(10 * P, P, P)]);
        assert!(pending().is_some_and(|asked| asked >= number));
        // Elsewhere: at once.
        assert!(!settled_over(&[(30 * P, 31 * P)]));
        // From the pool page the batch maps: after it.
        let pool = std::thread::spawn(|| settled_over(&[(P, 2 * P)]));
        // Over the page the batch maps: after it.
        let over = std::thread::spawn(|| settled_over(&[(10 * P + 1, 10 * P + 2)]));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!pool.is_finished() && !over.is_finished(), "a call over a batch's pages went ahead of it");
        drop(held);
        assert!(pool.join().unwrap() && over.join().unwrap());
        assert!(mapped(number));
    }

    /// What a batch maps over and from, joined; and what meets it.
    #[test]
    fn a_batch_touches_the_pages_it_maps_over_and_from() {
        let pages = touched(&[(10 * P, P, 2 * P), (12 * P, 3 * P, P), (20 * P, 0, P)]);
        assert_eq!(pages, [(P, 4 * P), (10 * P, 13 * P), (20 * P, 21 * P)]);
        assert!(overlaps(&pages, 3 * P, 4 * P));
        assert!(overlaps(&pages, 12 * P + 1, 12 * P + 2));
        assert!(overlaps(&pages, 0, 30 * P));
        assert!(!overlaps(&pages, 4 * P, 10 * P));
        assert!(!overlaps(&pages, 13 * P, 20 * P));
        assert!(!overlaps(&pages, 21 * P, 22 * P));
    }

    /// A batch that maps over its own pool does not go aside.
    #[test]
    fn a_batch_over_its_own_pool_is_not_sent_aside() {
        let pool = 0x10_0000_0000;
        assert!(clear_of(&[(pool - P, pool, P), (pool + 4 * P, pool + P, 2 * P)], pool, 4 * P));
        assert!(!clear_of(&[(pool + 3 * P, pool, P)], pool, 4 * P));
        assert!(!clear_of(&[(pool - P, pool, 2 * P)], pool, 4 * P));
    }
}
