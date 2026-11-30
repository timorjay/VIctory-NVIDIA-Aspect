//! A late submission's one asking ([`super::ask_once`]) begun on a thread kept
//! for it as soon as the submission holds the lock, beside the planning of
//! the steps done on the card and the look at the flights in the air, and
//! waited for where it was made before (`VICTORY_ASK_FIRST=1`; off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs: each
//! submission decides; only with `VICTORY_ASK_ONCE`, on by default).
//!
//! Ported from readmet3xt-lab/foxhound 1af17abf (from
//! trustno1-coder/VIctory-NVIDIA edbf86e8 by 1mosce, GPL-3.0). Its reasons
//! there: the asking is the kernel resetting the pages found written, 4 to 5
//! ms a frame on the thread a frame waits for, and it reads nothing the steps
//! before it make (4.3 to 5.4 ms of asking, 5.8 to 18.5 ms of planning ahead
//! of it, a frame). Measured with the rest of the submitting-thread set
//! (`VICTORY_SUBMIT_SPLIT`, `VICTORY_OFF_LINE`) on an RTX 5080: +4-6 %
//! (Leslie-d-a/VIctory-NVIDIA-HWRT), not alone.
//!
//! What changes: the asking is made a few hundred microseconds earlier in the
//! submission. Memory the title's other threads write in that time is seen by
//! the next submission's asking, as what they write while the refreshes run
//! is already; what this submission's lists read was written before they were
//! submitted. What does not change: after a wait for flights or a settle
//! (what they landed is title memory written) the asking is made again,
//! whole, where it was made before; and the ranges it did not cover (the list
//! of steps done on the card, made after it was begun) are asked there
//! ([`ask_more`]). An asking that ended meanwhile (title memory written by us,
//! [`super::ask_once_end`]) is made again whole.
//!
//! `VICTORY_ASK_HIGHEST=1` (off by default; with `VICTORY_AB` naming it, on
//! and off while the title runs, read at each asking): that thread runs at
//! the highest priority, not above normal. From readmet3xt-lab/foxhound pull
//! request #93 (open, 78ae3845): with the helpers and the title's threads on
//! every core the woken thread waited about 150 us a job before it ran, 2.5
//! to 3.0 ms a frame; at the highest priority the submitting thread waited
//! 5.93 -> 3.11 ms a frame for it, the frame median about 1.3 ms less (21 of
//! 25 paired windows; RTX 4070 + Ryzen 5 5600X).

use super::*;

/// Whether a late submission's asking is begun first ([`ask_first`]).
pub(crate) fn first() -> bool {
    once() && crate::asked!("VICTORY_ASK_FIRST")
}

/// Whether the asking thread runs at the highest priority.
fn highest() -> bool {
    crate::asked!("VICTORY_ASK_HIGHEST")
}

/// A submission's one asking, begun by [`ask_first`]: whether it is made.
pub(crate) struct AskedFirst(std::sync::Arc<(Mutex<bool>, Condvar)>);

impl AskedFirst {
    /// Until that asking is made (or has given up: [`ask_more`] finds out).
    fn wait(self) {
        let done = &*self.0;
        let mut made = done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*made {
            made = done.1.wait(made).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// [`ask_once`] of `ranges`, begun on the thread kept for it; here and now if
/// there is no such thread. The calling thread's mark of its submission
/// (`VICTORY_ASK_SHARED`) goes with it.
pub(crate) fn ask_first(ranges: Vec<(usize, usize)>) -> AskedFirst {
    type Job = Box<dyn FnOnce() + Send>;
    static THREAD: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    let done = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
    let told = done.clone();
    let mark = ASK_MARK.replace(0);
    let job: Job = Box::new(move || {
        // (However it ends, the submission that waits goes on: where no
        // asking stands it makes its own.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ASK_MARK.set(mark);
            ask_once(&ranges);
        }));
        *told.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        told.1.notify_all();
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("victory-ask".into())
            .spawn(move || {
                use windows_sys::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
                };
                crate::cores::keep_helper_on_fast_cores("victory-ask");
                // (The submitting thread waits for it: above normal, as that
                // thread is, or the highest with `VICTORY_ASK_HIGHEST`.)
                let mut given = None;
                for job in jobs {
                    let want = if highest() { THREAD_PRIORITY_HIGHEST } else { THREAD_PRIORITY_ABOVE_NORMAL };
                    if given != Some(want) {
                        // SAFETY: this thread's own priority.
                        unsafe { SetThreadPriority(GetCurrentThread(), want) };
                        given = Some(want);
                    }
                    job();
                }
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    COUNTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
    AskedFirst(done)
}

/// Where a submission made its asking before: waits for the one begun by
/// [`ask_first`], then asks about all of `ranges` again if `again` (flights
/// landed or were settled since it was begun), else what of them it does not
/// hold ([`ask_more`]).
pub(crate) fn asked_first(first: AskedFirst, ranges: &[(usize, usize)], again: bool) {
    let began = std::time::Instant::now();
    {
        let _waiting = crate::timeline::span("submit: waiting for the asking begun first (VICTORY_ASK_FIRST)");
        first.wait();
    }
    COUNTS[3].fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    if again {
        COUNTS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ask_once(ranges);
    } else if ask_more(ranges) {
        COUNTS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// After [`ask_first`] was waited for: asks about what of `ranges` the asking
/// that stands does not hold, and it stands on; all of them, as [`ask_once`]
/// does, if none stands (the first found nothing to hold, gave up, or was
/// ended since). Whether anything was asked.
pub(crate) fn ask_more(ranges: &[(usize, usize)]) -> bool {
    if !once() {
        return false;
    }
    // (Outside the journal's lock: `published` has locks of its own.)
    let wanted: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|&&(start, end)| start < end && !published(start, end))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    let all_held = {
        let j = journal();
        if !j.kept {
            None
        } else {
            Some(missing(&wanted, |first, last| j.ahead.holds(first, last)).is_none())
        }
    };
    match all_held {
        None => {
            ask_once(ranges);
            true
        }
        Some(true) => false,
        Some(false) => {
            ask_rest(ranges, 0);
            true
        }
    }
}

/// The first of `wanted` (page ranges) that `holds` does not hold.
fn missing(wanted: &[(usize, usize)], holds: impl Fn(usize, usize) -> bool) -> Option<(usize, usize)> {
    wanted.iter().copied().find(|&(first, last)| !holds(first, last))
}

/// Since the last frame line: askings begun first; those made again whole;
/// those that asked for more; nanoseconds the submitting thread waited for
/// them.
static COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// For the frame-rate line (`crate::host`'s `split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [begun, again, more, waited] =
        std::array::from_fn(|i| COUNTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64);
    if begun == 0.0 && !crate::asked!("VICTORY_ASK_FIRST") {
        return;
    }
    let frames = frames.max(1.0);
    tracing::info!(
        "the submissions' askings begun beside their first steps, per frame (VICTORY_ASK_FIRST): {:.1}, {:.1} made again whole \
         after flights were waited for or settled, {:.1} asked for more where it was made before, {:.2} ms the submitting thread \
         waited for them (VICTORY_ASK_HIGHEST is {})",
        begun / frames,
        again / frames,
        more / frames,
        waited / 1e6 / frames,
        if highest() { "on" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is held is left out; the first range not held is named.
    #[test]
    fn the_first_range_not_held_is_missing() {
        let held = [(10, 20), (30, 40)];
        let holds = |first: usize, last: usize| held.iter().any(|&(a, b)| a <= first && last <= b);
        assert_eq!(missing(&[(10, 12), (31, 40)], holds), None);
        assert_eq!(missing(&[(10, 12), (19, 21), (35, 36)], holds), Some((19, 21)));
        assert_eq!(missing(&[], holds), None);
    }

    /// An asking begun on the thread kept for it is made when it has been
    /// waited for, and a range it did not hold is asked about afterwards.
    /// (Other tests end the asking that stands at any time: what is looked at
    /// here is what the askings noted, which stays.) After foxhound 1af17abf's
    /// test.
    #[test]
    fn an_asking_begun_first_is_made_and_more_is_asked_for() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        if !once() {
            return;
        }
        let fresh = || {
            // SAFETY: a fresh write-watched allocation, freed at the end.
            let p = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) } as usize;
            assert_ne!(p, 0);
            p
        };
        let (p, q) = (fresh(), fresh());
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_first(vec![(p, p + 4 * PAGE)]).wait();
        assert!(journal().written.contains_key(&(p / PAGE + 1)), "the first asking did not note the page written");
        // SAFETY: committed pages of ours.
        unsafe { ((q + 2 * PAGE) as *mut u8).write_volatile(1) };
        assert!(ask_more(&[(p, p + 4 * PAGE), (q, q + 4 * PAGE)]), "a range nobody held was not asked about");
        assert!(journal().written.contains_key(&(q / PAGE + 2)), "the asking for more did not note the page written");
        ask_once_end();
        // An empty asking is waited for like any other.
        ask_first(Vec::new()).wait();
        ask_once_end();
        // SAFETY: our allocations.
        unsafe {
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
            VirtualFree(q as *mut _, 0, MEM_RELEASE);
        }
    }
}
