//! Our threads' spinning and polling: where a thread of ours (or a title
//! thread inside our code) waits awake, cut to a bounded spin that then
//! parks (`VICTORY_SPIN_LESS`, off unless asked for), and counted for the
//! frame-rate line. The audit of every such place: `docs/spin-audit.md`.
//!
//! Why (round 7 of the CPU work): about 8.7 of the Ryzen 7 7700's 8 cores are
//! busy, and the title's own threads are nearly as long as our submitting
//! thread, so a microsecond a thread spins is taken from one that has work.
//! Helper priority showed it (+0.68 ms a frame), as did `VICTORY_PASSES_HOT`
//! (+0.79) and `VICTORY_WIDE_PROBE_US` (+1.02), which keep helpers awake. But
//! a waiter that sleeps is woken 50 us or more after its word comes, and
//! with every processor busy milliseconds after: `VICTORY_GUARD_SPIN`'s 200 us
//! took the faults' wait for the guards' lock from 30.3 to 10.6 ms a frame.
//! So a site's spin is kept where its wait is usually over within
//! microseconds, and cut where it is not: [`Adapt`] learns which, per site.
//!
//! - `VICTORY_SPIN_LESS`: each site below spins at most what [`Adapt`] has
//!   learnt its waits take (twice the recent mean of the spins that got what
//!   they waited for, and 5 us; 5 us once three in four ran out; the whole
//!   spin until one has ended a wait, and every 16th wait, so that the mean
//!   can grow again), then parks. Can
//!   change while the title runs (`VICTORY_AB`).
//! - `VICTORY_SPIN_US=<us>`: with it, the most a waiter spins at any site
//!   (unset: each site's own, given there). With `VICTORY_AB` naming it: its
//!   value (20 if none is given) and unset, phase by phase.
//!
//! The sites, and what parking is at each:
//! - [`Site::Guards`]: the guards' lock (`watch::take_guards`), asked for by
//!   the title's write faults, the submitting thread's asking and refreshes,
//!   the relay's and the landings' notes. Parking: the lock's own sleep.
//! - [`Site::Change`]: a change of mapping under way (`watch::change_over`,
//!   up to 2 ms awake; `watch::change_done`, then `Sleep(0)` and `Sleep(1)`
//!   up to 1 s), waited for by texture fills, landings, puts and title
//!   faults. Parking: `WaitOnAddress` on the count of changes, woken by the
//!   change's end (`WakeByAddressAll`, only while one is parked).
//! - [`Site::Open`]: a title write fault whose block another thread is
//!   opening without the lock (`VICTORY_FAULT_UNLOCKED`, up to 100 us awake).
//!   Parking: the way through the lock.
//! - The card-awake thread (`VICTORY_CARD_AWAKE=1`, the launcher's): about 500
//!   sends a second, each a wake of the thread; with the switch, lists of four
//!   dispatches, about 125.
//! - GameInput's poll thread (victory-hle): every 8 ms some 244
//!   `GetAsyncKeyState` calls; counted here, and `VICTORY_INPUT_POLL_MS` there.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// Where a thread waits awake.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Site {
    Guards = 0,
    Change = 1,
    Open = 2,
}

#[cfg(feature = "diagnostics")]
const SITES: usize = 3;

/// `VICTORY_SPIN_LESS`: the sites spin as [`Adapt`] has learnt, then park.
pub(crate) fn less() -> bool {
    crate::asked!("VICTORY_SPIN_LESS")
}

/// `VICTORY_SPIN_US`, as it is now ([`most_us`]).
fn spin_us() -> Option<u64> {
    static US: OnceLock<Option<u64>> = OnceLock::new();
    let us = *US.get_or_init(|| std::env::var("VICTORY_SPIN_US").ok().and_then(|v| v.trim().parse().ok()));
    #[cfg(feature = "diagnostics")]
    let us = match crate::ab::pick("VICTORY_SPIN_US") {
        Some(true) => Some(us.unwrap_or(20)),
        Some(false) => None,
        None => us,
    };
    us
}

/// The most a waiter at a site whose own most is `own` microseconds spins:
/// `VICTORY_SPIN_US` if it is given, else `own`. A site that spins not at all
/// (`own` 0, as `VICTORY_GUARD_SPIN=0` asks) is left so.
pub(crate) fn most_us(own: u64) -> u64 {
    if own == 0 { 0 } else { spin_us().unwrap_or(own) }
}

/// The least a learnt spin lasts, microseconds.
const FLOOR_US: u64 = 5;
/// Every so many waits, the whole spin (so that a mean learnt in a bad
/// moment can grow again).
const PROBE: u32 = 16;
/// Of 256: so many of the last spins ran out, and the waits are taken for
/// ones a spin does not end ([`FLOOR_US`] only).
const OUT_MOSTLY: u32 = 192;

/// How long a site's waits take, learnt from the spins before: what a waiter
/// spins before it parks. After the adaptive mutexes of glibc
/// (`PTHREAD_MUTEX_ADAPTIVE_NP`: at most twice the mean of the spins before,
/// plus a little), with the spins that ran out counted apart: those only make
/// a spin longer there, and here a holder that is not running (the 13 ms
/// waits of `VICTORY_GUARD_SPIN`'s note) is what to give up on early.
pub(crate) struct Adapt {
    /// The mean (1/8 of each new one) of the spins that got what they waited
    /// for, nanoseconds; 0: none yet.
    ok: AtomicU64,
    /// Of 256, the mean (1/8 of each) of the spins that ran out.
    out: AtomicU32,
    /// Waits asked about so far ([`PROBE`]).
    waits: AtomicU32,
}

impl Adapt {
    pub(crate) const fn new() -> Adapt {
        Adapt { ok: AtomicU64::new(0), out: AtomicU32::new(0), waits: AtomicU32::new(0) }
    }

    /// Microseconds to spin, at most `most`.
    pub(crate) fn limit_us(&self, most: u64) -> u64 {
        if most == 0 {
            return 0;
        }
        let n = self.waits.fetch_add(1, Relaxed);
        let (ok, out) = (self.ok.load(Relaxed), self.out.load(Relaxed));
        if out >= OUT_MOSTLY && !n.is_multiple_of(PROBE) {
            return FLOOR_US.min(most);
        }
        // (None ended by a spin yet, or the 16th: the whole spin.)
        if ok == 0 || n.is_multiple_of(PROBE) {
            return most;
        }
        (2 * ok.div_ceil(1000) + FLOOR_US).min(most)
    }

    /// A spin of `ns` nanoseconds ended; `got`: with what it waited for.
    pub(crate) fn spun(&self, ns: u64, got: bool) {
        if got {
            let ns = ns.max(1);
            let _ = self.ok.fetch_update(Relaxed, Relaxed, |a| Some(if a == 0 { ns } else { a - a / 8 + ns / 8 }.max(1)));
        }
        let _ = self.out.fetch_update(Relaxed, Relaxed, |o| Some(o - o / 8 + if got { 0 } else { 32 }));
    }
}

/// Spins until `there`, at most `us` microseconds: whether it came, and the
/// nanoseconds spun.
pub(crate) fn spin_until(us: u64, there: impl Fn() -> bool) -> (bool, u64) {
    let began = std::time::Instant::now();
    loop {
        if there() {
            return (true, began.elapsed().as_nanos() as u64);
        }
        let ns = began.elapsed().as_nanos() as u64;
        if ns >= us * 1000 {
            return (false, ns);
        }
        for _ in 0..32 {
            std::hint::spin_loop();
        }
    }
}

/// Sleeps while `word` holds `value`, at most `ms` milliseconds
/// (`WaitOnAddress`): it may return early, so the caller looks again. Who
/// changes the word calls [`wake_all`] after the change if anyone may be
/// parked: a wake between the caller's look and its sleep is not lost (the
/// word is compared when the sleep is entered).
pub(crate) fn park(word: &AtomicU64, value: u64, ms: u32) {
    use windows_sys::Win32::System::Threading::WaitOnAddress;
    // SAFETY: an 8-byte word that lives as long as the process (callers pass
    // statics), and a value of the same size on this stack.
    unsafe { WaitOnAddress(std::ptr::from_ref(word).cast(), std::ptr::from_ref(&value).cast(), 8, ms) };
}

/// Wakes every thread parked on `word` ([`park`]).
pub(crate) fn wake_all(word: &AtomicU64) {
    use windows_sys::Win32::System::Threading::WakeByAddressAll;
    // SAFETY: the address of a live word.
    unsafe { WakeByAddressAll(std::ptr::from_ref(word).cast()) };
}

/// Per site since the last line: spins, nanoseconds spun, spins that got
/// what they waited for, parks, nanoseconds parked, wakes sent to parked
/// waiters.
#[cfg(feature = "diagnostics")]
static COUNTS: [[AtomicU64; 6]; SITES] = [const { [const { AtomicU64::new(0) }; 6] }; SITES];

/// The card-awake thread's sends and their dispatches, GameInput's polls and
/// their nanoseconds, since the last line.
#[cfg(feature = "diagnostics")]
static ROUNDS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A spin at `site` of `ns` nanoseconds ended (`got`: with what it waited for).
#[inline]
pub(crate) fn spun(site: Site, ns: u64, got: bool) {
    #[cfg(feature = "diagnostics")]
    {
        let c = &COUNTS[site as usize];
        c[0].fetch_add(1, Relaxed);
        c[1].fetch_add(ns, Relaxed);
        if got {
            c[2].fetch_add(1, Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (site, ns, got);
}

/// A waiter at `site` slept `ns` nanoseconds.
#[cfg(feature = "diagnostics")]
#[inline]
pub(crate) fn parked(site: Site, ns: u64) {
    COUNTS[site as usize][3].fetch_add(1, Relaxed);
    COUNTS[site as usize][4].fetch_add(ns, Relaxed);
}

/// Parked waiters at `site` were woken.
#[inline]
pub(crate) fn woke(site: Site) {
    #[cfg(feature = "diagnostics")]
    COUNTS[site as usize][5].fetch_add(1, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = site;
}

/// The card-awake thread sent a list of `dispatches` dispatches.
#[inline]
pub(crate) fn awake_sent(dispatches: u64) {
    #[cfg(feature = "diagnostics")]
    {
        ROUNDS[0].fetch_add(1, Relaxed);
        ROUNDS[1].fetch_add(dispatches, Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = dispatches;
}

/// victory-hle: GameInput's poll thread read the host's input once, in `ns`
/// nanoseconds; `ms`, the time between its polls now.
#[cfg(feature = "diagnostics")]
pub fn input_polled(ns: u64, ms: u64) {
    ROUNDS[2].fetch_add(1, Relaxed);
    ROUNDS[3].fetch_add(ns, Relaxed);
    INPUT_MS.store(ms, Relaxed);
}

/// The poll thread's time between polls, as it last said.
#[cfg(feature = "diagnostics")]
static INPUT_MS: AtomicU64 = AtomicU64::new(0);

/// For the frame-rate line (`crate::host`'s `split_line`): each site's spins
/// and parks, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let frames = frames.max(1e-9);
    let c: Vec<[f64; 6]> = COUNTS.iter().map(|c| std::array::from_fn(|i| c[i].swap(0, Relaxed) as f64 / frames)).collect();
    let r: [f64; 4] = std::array::from_fn(|i| ROUNDS[i].swap(0, Relaxed) as f64 / frames);
    let site = |c: &[f64; 6]| {
        format!(
            "{:.1} spins {:.0} us ({:.1} got what they waited for), {:.1} parks {:.2} ms, {:.1} wakes",
            c[0],
            c[1] / 1e3,
            c[2],
            c[3],
            c[4] / 1e6,
            c[5]
        )
    };
    tracing::info!(
        "waiting awake per frame (VICTORY_SPIN_LESS is {}, VICTORY_SPIN_US {}): the guards' lock {}; changes of mapping {}; faults \
         waiting for another thread's open {}; the card kept awake: {:.1} sends of {:.1} dispatches; GameInput: {:.1} polls, {:.2} ms \
         of them (every {} ms, VICTORY_INPUT_POLL_MS)",
        if less() { "on" } else { "off" },
        spin_us().map_or_else(|| "unset".to_string(), |us| us.to_string()),
        site(&c[Site::Guards as usize]),
        site(&c[Site::Change as usize]),
        site(&c[Site::Open as usize]),
        r[0],
        if r[0] > 0.0 { r[1] / r[0] } else { 0.0 },
        r[2],
        r[3] / 1e6,
        INPUT_MS.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unknown: the whole spin. Waits that end within microseconds: a short
    /// spin, never under the floor. Waits a spin never ends: the floor, with
    /// the whole spin every 16th time.
    #[test]
    fn a_spin_is_as_long_as_the_waits_it_ended() {
        let a = Adapt::new();
        assert_eq!(a.limit_us(200), 200);
        for _ in 0..64 {
            a.spun(3_000, true);
        }
        let limits: Vec<u64> = (0..PROBE).map(|_| a.limit_us(200)).collect();
        assert_eq!(limits.iter().filter(|&&l| l == 200).count(), 1);
        assert!(limits.iter().all(|&l| l == 200 || l == 2 * 3 + FLOOR_US), "{limits:?}");
        for _ in 0..64 {
            a.spun(200_000, false);
        }
        let limits: Vec<u64> = (0..PROBE).map(|_| a.limit_us(200)).collect();
        assert_eq!(limits.iter().filter(|&&l| l == FLOOR_US).count(), PROBE as usize - 1);
        // Never more than asked for.
        assert_eq!(a.limit_us(2), 2);
        assert_eq!(a.limit_us(0), 0);
    }

    /// The waits get short again: the spin follows within some tens.
    #[test]
    fn a_spin_comes_back_when_the_waits_do() {
        let a = Adapt::new();
        for _ in 0..64 {
            a.spun(200_000, false);
        }
        for _ in 0..24 {
            a.spun(10_000, true);
        }
        let l = (0..PROBE).map(|_| a.limit_us(200)).min().unwrap();
        assert_eq!(l, 2 * 10 + FLOOR_US);
    }

    /// A word changed by another thread ends a park at once when it wakes
    /// the parked; a park on a word that does not change ends by its time.
    #[test]
    fn a_park_ends_at_its_wake_or_its_time() {
        static WORD: AtomicU64 = AtomicU64::new(1);
        static PARKED: AtomicU32 = AtomicU32::new(0);
        let began = std::time::Instant::now();
        park(&WORD, 1, 20);
        assert!(began.elapsed().as_millis() >= 10);
        // A value it does not hold: at once.
        let began = std::time::Instant::now();
        park(&WORD, 7, 5_000);
        assert!(began.elapsed().as_millis() < 1_000);
        let changer = std::thread::spawn(|| {
            while PARKED.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            WORD.store(2, std::sync::atomic::Ordering::SeqCst);
            wake_all(&WORD);
        });
        let began = std::time::Instant::now();
        PARKED.store(1, std::sync::atomic::Ordering::SeqCst);
        while WORD.load(std::sync::atomic::Ordering::SeqCst) == 1 {
            park(&WORD, 1, 10_000);
        }
        assert!(began.elapsed().as_millis() < 5_000);
        changer.join().unwrap();
    }

    #[test]
    fn a_spin_ends_when_its_word_comes_or_its_time_is_up() {
        let (got, ns) = spin_until(1_000, || true);
        assert!(got && ns < 1_000_000);
        let (got, ns) = spin_until(50, || false);
        assert!(!got && ns >= 50_000);
    }
}
