//! What the next submissions in the line refresh, asked about (and, if
//! asked for, refreshed) beside the one being prepared, by a thread of its
//! own, `victory-warm` (`VICTORY_WARM=1`; off by default; with `VICTORY_AB`
//! naming it, on and off while the title runs). Only with
//! `VICTORY_ASYNC_SUBMIT=1`: the line's thread hands each submission over,
//! once, while it does one of the [`AHEAD`] before it
//! (`crate::queue`'s `Work::warm`).
//!
//! Ported from ReZOnGithub/VIctory-lap 3dc581ca238f8d877a8d98106e9c88f6e43dedad
//! (`warm_on`, `warm_parts`, `warm`, `warm_line`; `WARM_AHEAD` in its line),
//! GPL-3.0 as this. Lap's reason: the thread that prepares submissions set
//! the frame at the title's boat mission, and a third of what it did for each
//! was asking the kernel what the title wrote and copying it (profile bop4:
//! 6.8 and 8.9 ms of its 36 a frame), while the submission it came to had
//! been in the line some 20 ms. Asked ahead here, the submission's own asking
//! finds those pieces asked since it was queued (`VICTORY_ASK_SHARED`,
//! `crate::watch`'s marks) and leaves them out. Lap gives no frame figure of
//! its own for it.
//!
//! What differs from lap:
//! - The refreshes are off unless asked for (`VICTORY_WARM_PARTS`: 1, the
//!   asking alone; lap's 3 adds them). In this tree a refresh outside a
//!   submission runs under the submission lock (`crate::host::warm`, after
//!   El1xr), so that none comes between a submission's refreshes,
//!   snapshots, compares and copy-back; here each copy is refreshed only
//!   when that lock is free (`try_lock`), and left when a submission holds
//!   it. Lap refreshed beside the preparing thread.
//! - View memory is never refreshed here (lap's bit 4 is not ported: the
//!   title ended itself as its world came up there, runs w1, w2 and w5).
//! - Not before `VICTORY_WARM_AFTER_S` (120) seconds, as in lap (with copies
//!   refreshed while the title loaded its world, it ended itself in six runs
//!   of eight, w1 to w10).
//!
//! Nothing depends on it having run: what it asks is noted in the journal
//! as any thread's asking is, a refresh is the one a submission would make,
//! and what the title writes afterwards is found by the submission's own
//! asking. To check in the title: the frame line ([`line`]) and the
//! ASK_SHARED line's ranges left out, against a run without it, with
//! `VICTORY_REFRESH_CHECK=1`.

use super::*;
use std::sync::atomic::AtomicU64;

/// How many submissions behind the one being done are handed over (lap's
/// `WARM_AHEAD`).
pub(crate) const AHEAD: usize = 3;

pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_WARM")
}

/// Which parts run (`VICTORY_WARM_PARTS`; 1 unless set; read once): 1 the
/// asking, 2 the refreshes.
fn parts() -> u32 {
    static PARTS: OnceLock<u32> = OnceLock::new();
    *PARTS.get_or_init(|| std::env::var("VICTORY_WARM_PARTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1))
}

/// Not before the process has run so long (`VICTORY_WARM_AFTER_S`, 120
/// unless set; read once), counted from the first submission handed over.
fn ready() -> bool {
    static BEGAN: OnceLock<std::time::Instant> = OnceLock::new();
    static AFTER: OnceLock<u64> = OnceLock::new();
    let after = *AFTER.get_or_init(|| std::env::var("VICTORY_WARM_AFTER_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(120));
    BEGAN.get_or_init(std::time::Instant::now).elapsed().as_secs() >= after
}

/// Between two submissions handed over, everything handed over lately is
/// asked again so often (`VICTORY_WARM_EVERY_MS`, 3 unless set, 0: not;
/// read once): the preparing thread is some 14 submissions behind the title
/// (lap's run w8: without it a megabyte a frame was left to take ahead of
/// it, of 34).
fn every_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| std::env::var("VICTORY_WARM_EVERY_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(3))
}

/// Copies and their spans (from, to).
type Warming = Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>;

/// Since the last frame line: submissions handed over, rounds again between
/// them, copies looked at, copies refreshed, bytes, microseconds, copies left
/// because a submission held the lock.
static WARMED: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// The thread's line.
struct WarmLine(Mutex<std::sync::mpsc::Sender<Warming>>);

/// Each copy once, with the span of all its ranges in `spans`.
fn by_copy<S>(spans: impl Iterator<Item = (std::sync::Arc<S>, usize, usize)>) -> Vec<(std::sync::Arc<S>, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    let mut all: Vec<(std::sync::Arc<S>, usize, usize)> = Vec::new();
    for (shadow, from, to) in spans {
        match at.get(&(std::sync::Arc::as_ptr(&shadow) as usize)) {
            Some(&i) => {
                let s = &mut all[i];
                (s.1, s.2) = (s.1.min(from), s.2.max(to));
            }
            None => {
                at.insert(std::sync::Arc::as_ptr(&shadow) as usize, all.len());
                all.push((shadow, from, to));
            }
        }
    }
    all
}

/// What `lists`, a submission in the line, refreshes goes to the thread.
pub(crate) fn warm<'a>(lists: impl Iterator<Item = &'a HostList>) {
    if !on() || !ready() {
        return;
    }
    let mut spans = Vec::new();
    for list in lists {
        for step in &list.deferred().copies {
            if let Step::Refresh(shadow, address, len) = step {
                spans.push((shadow.clone(), *address, *address + *len));
            }
        }
    }
    let all = by_copy(spans.into_iter());
    if all.is_empty() {
        return;
    }
    static LINE: OnceLock<Option<WarmLine>> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Warming>();
        let made = std::thread::Builder::new().name("victory-warm".into()).spawn(move || serve(rx));
        made.is_ok().then(|| WarmLine(Mutex::new(tx)))
    });
    if let Some(line) = line {
        WARMED[0].fetch_add(1, Ordering::Relaxed);
        let _ = line.0.lock().unwrap_or_else(|e| e.into_inner()).send(all);
    }
}

fn serve(rx: std::sync::mpsc::Receiver<Warming>) {
    crate::cores::keep_helper_on_fast_cores("victory-warm");
    let every = every_ms();
    let mut recent: std::collections::VecDeque<Warming> = std::collections::VecDeque::new();
    let mut last_given = std::time::Instant::now();
    loop {
        // (Not again once nothing came for 200 ms: the title is not in a
        // frame.)
        let again = every != 0 && !recent.is_empty() && last_given.elapsed().as_millis() <= 200;
        let given = if again {
            match rx.recv_timeout(std::time::Duration::from_millis(every)) {
                Ok(spans) => Some(spans),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(spans) => Some(spans),
                Err(_) => return,
            }
        };
        if !on() {
            recent.clear();
            continue;
        }
        let spans = match given {
            Some(spans) => {
                last_given = std::time::Instant::now();
                recent.push_back(spans.clone());
                if recent.len() > 4 {
                    recent.pop_front();
                }
                spans
            }
            None => {
                WARMED[1].fetch_add(1, Ordering::Relaxed);
                by_copy(recent.iter().flatten().cloned())
            }
        };
        round(&spans);
    }
}

/// One asking for what lies close together, then each copy from the journal.
fn round(spans: &Warming) {
    let began = std::time::Instant::now();
    let _warming = crate::timeline::span("warming: the next submissions' copies (VICTORY_WARM)");
    if parts() & 1 != 0 {
        let ranges: Vec<(usize, usize)> = spans.iter().filter(|s| s.0.asked_ahead()).map(|s| (s.1, s.2)).collect();
        crate::watch::warm_ask(&ranges);
    }
    let (mut refreshed, mut bytes, mut busy) = (0u64, 0u64, 0u64);
    if parts() & 2 != 0
        && let Some(host) = host()
    {
        for (shadow, from, to) in spans {
            // Only copies of plain write-watched memory this thread just
            // asked about: never view memory, which a refresh guards.
            if !shadow.plainly_watched() || !crate::watch::warm_holds(*from, *to) || shadow.nothing_new(*from, *to - *from) {
                continue;
            }
            // Never between a submission's refreshes and its copy-back.
            let Ok(_held) = host.submitted.try_lock() else {
                busy += 1;
                continue;
            };
            bytes += shadow.update(*from, *to - *from) as u64;
            refreshed += 1;
        }
    }
    crate::watch::warm_done();
    for (i, n) in [(2, spans.len() as u64), (3, refreshed), (4, bytes), (5, began.elapsed().as_micros() as u64), (6, busy)] {
        WARMED[i].fetch_add(n, Ordering::Relaxed);
    }
}

/// For the frame line ([`split_line`]): this, the wanted pieces' line
/// (`crate::watch::wanted_line`) and the waits made shorter by the switches
/// of `crate::queue` and [`fence_waits`].
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    crate::watch::wanted_line(frames);
    crate::queue::beside_line(frames);
    let of = |i: usize| WARMED[i].swap(0, Ordering::Relaxed) as f64 / frames;
    let n: [f64; 7] = std::array::from_fn(of);
    if n[0] > 0.0 || on() {
        tracing::info!(
            "warming per frame (VICTORY_WARM is {}, VICTORY_WARM_PARTS {}): {:.1} submissions handed over, {:.1} rounds again \
             between them, {:.0} copies looked at, {:.0} refreshed, {:.2} MB, {:.2} ms of its thread, {:.1} copies left as a \
             submission held the lock",
            if on() { "on" } else { "off" },
            parts(),
            n[0],
            n[1],
            n[2],
            n[3],
            n[4] / 1e6,
            n[5] / 1e3,
            n[6],
        );
    }
    let f: [f64; 3] = std::array::from_fn(|i| FENCE_WAITS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if f[0] > 0.0 || fence_exact() {
        tracing::info!(
            "blocking fence waits of the title per frame (VICTORY_FENCE_WAIT_EXACT is {}): {:.2}, {:.2} of them until their own \
             value only, {:.2} ms",
            if fence_exact() { "on" } else { "off" },
            f[0],
            f[1],
            f[2] / 1e3,
        );
    }
}

/// Whether a title thread that blocks on a fence without an event waits only
/// until the fence has its value, not until everything in the air has landed
/// (`VICTORY_FENCE_WAIT_EXACT=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs). Only with the relay
/// (`VICTORY_RELAY`): without it flights are settled together.
///
/// Off, the wait is a settle of everything (`WHY_FENCE`): the title's thread
/// waits for the card to finish and the relay to land every flight sent,
/// those behind the fence's signal too. The signal is in the line of what
/// lands ([`Late::Signal`]), behind the flights given before it and before
/// those after it: it is set when those before it have landed, their
/// copy-back, read-backs and bottom-of-pipe writes done, in order
/// ([`landable`]). So once the fence has its value, all the title can expect
/// of it is in title memory, as after the settle; what lands afterwards it
/// did not wait for. What queues hold behind a fence wait, and the line of
/// `VICTORY_ASYNC_SUBMIT`, are looked at first, as before
/// (`crate::queue::before_sync`, `crate::queue::release_held`), so a signal
/// still held is sent. If the fence does not get there, everything is waited
/// for, as before. An audit item of `docs/async-submit-audit.md`; measured
/// nowhere yet.
pub(crate) fn fence_exact() -> bool {
    crate::asked!("VICTORY_FENCE_WAIT_EXACT")
}

/// Since the last frame line: blocking fence waits, those that waited for
/// their own value only ([`fence_exact`]), and their microseconds.
static FENCE_WAITS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title blocks on `reached` (a fence's value is there): waits for it,
/// with [`fence_exact`], else for everything in the air.
pub(crate) fn fence_waits(reached: impl Fn() -> bool) {
    let began = std::time::Instant::now();
    FENCE_WAITS[0].fetch_add(1, Ordering::Relaxed);
    let exact = fence_exact() && relay();
    if exact && !reached() {
        FENCE_WAITS[1].fetch_add(1, Ordering::Relaxed);
        relay_wait(WHY_FENCE, |line| reached() || (line.line.is_empty() && !line.settling));
    }
    // (Off: everything, whatever the fence says, as before.)
    if !exact || !reached() {
        settle_for_fence();
    }
    FENCE_WAITS[2].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    /// Each copy once, its span all its ranges'.
    #[test]
    fn spans_are_joined_by_copy() {
        let (a, b) = (std::sync::Arc::new(1u32), std::sync::Arc::new(2u32));
        let all = super::by_copy([(a.clone(), 0x2000, 0x3000), (b.clone(), 0x40000, 0x41000), (a.clone(), 0x1000, 0x1800)].into_iter());
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].1, all[0].2), (0x1000, 0x3000));
        assert_eq!((all[1].1, all[1].2), (0x40000, 0x41000));
        assert!(std::sync::Arc::ptr_eq(&all[0].0, &a) && std::sync::Arc::ptr_eq(&all[1].0, &b));
    }
}
