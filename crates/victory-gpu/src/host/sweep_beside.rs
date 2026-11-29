//! The sweep's settle on a thread of ours (`VICTORY_SWEEP_BESIDE=1`; off by
//! default; also by `VICTORY_AB`).
//!
//! With the present sent ahead ([`super::late_free_present`]) nothing brings a
//! moment with nothing in the air, so once every 1.5 s [`super::Host::submit`]
//! made one for the sweep ([`super::sweep`]): it settled every flight, on the
//! thread that prepares, which with the launcher's settings is the title's own
//! thread inside `ExecuteCommandLists` (docs/async-submit-audit.md, item a-3:
//! "not on this thread ... nothing says the title must wait for it"). With the
//! switch that submission only asks `victory-sweep` for the sweep and goes on
//! preparing behind the flights, as every other submission does.
//!
//! What the sweep needs, and how the thread keeps it:
//! - What it lets go of is named by no list. Lists in preparation hold the
//!   submission lock, sent lists are flights, and a landed flight's lists name
//!   nothing the sweep looks at any more. The thread holds the submission lock
//!   while it sweeps, so no submission is being prepared, and sweeps only when
//!   nothing is in the air ([`super::flying`]), as the title's thread did.
//! - Nothing runs on the card while it runs: the same two conditions. Every
//!   submission of ours goes to the card under the submission lock (presents
//!   too, `Host::execute_own`), so none is sent while the thread holds it.
//!
//! So that the title's next submission waits for the lock as little as it
//! can, the thread first waits without the lock until what was in the air
//! when it was asked has landed ([`landed`]; the relay lands flights without
//! the submission lock). Then it takes the lock: with nothing in the air it
//! sweeps at once. If new flights went up meanwhile it lets go of the lock and
//! waits again, at most [`TRIES`] times; the last time it settles under the
//! lock (relay: waits for the landings; without the relay it settles the
//! flights itself, as `victory-late-wait` does when the card has run them),
//! which is what the title's thread did, but on this thread. A title
//! submission that arrives while the lock is held waits for it as for any
//! other submission's; the frame line says for how long the lock was held.
//!
//! Not `victory-late-wait`: it looks at what queues hold
//! (`VICTORY_RELEASE_BESIDE`) and hands landed lists to the reaper, and a
//! queue whose wait is met would stand while it waited for landings here.

use super::*;

/// Whether the sweep's settle is done on `victory-sweep`
/// (`VICTORY_SWEEP_BESIDE=1`; with `VICTORY_AB` naming it, on and off while
/// the title runs: a sweep asked for while it was on is done all the same).
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_SWEEP_BESIDE")
}

/// The times the thread looks whether new flights went up after it waited
/// for those in the air; the last settles under the lock.
const TRIES: u32 = 3;

/// The longest one wait without the lock lasts (ms): flights that do not
/// land by then are settled under the lock.
const WAIT_MS: u64 = 100;

/// Since the last frame line: sweeps asked for; done with nothing in the air
/// when the lock was taken; done after a settle under the lock; microseconds
/// waited without the lock; microseconds the lock was held (settle and
/// sweep); of those, microseconds settling.
static STATS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];
const ASKED: usize = 0;
const AT_REST: usize = 1;
const SETTLED: usize = 2;
const WAITED_US: usize = 3;
const HELD_US: usize = 4;
const SETTLE_US: usize = 5;

/// A sweep asked for and not begun yet.
static WANTED: Mutex<bool> = Mutex::new(false);
static WAKE: std::sync::Condvar = std::sync::Condvar::new();

/// Asks `victory-sweep` (made at the first call) for the sweep, with the
/// switch on: whether it was asked. Without the switch or the thread the
/// caller settles and sweeps itself, as before. The caller may hold the
/// submission lock: this does not wait.
pub(super) fn ask() -> bool {
    if !on() || !thread_up() {
        return false;
    }
    *WANTED.lock().unwrap_or_else(|e| e.into_inner()) = true;
    WAKE.notify_one();
    STATS[ASKED].fetch_add(1, Ordering::Relaxed);
    true
}

fn thread_up() -> bool {
    static UP: OnceLock<bool> = OnceLock::new();
    *UP.get_or_init(|| match std::thread::Builder::new().name("victory-sweep".into()).spawn(serve) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(error = %e, "no thread for the sweep: its settle stays on the submitting thread (VICTORY_SWEEP_BESIDE)");
            false
        }
    })
}

fn serve() {
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let event = unsafe { CreateEventW(None, false, false, None) }.ok();
    loop {
        {
            let mut wanted = WANTED.lock().unwrap_or_else(|e| e.into_inner());
            while !*wanted {
                wanted = WAKE.wait(wanted).unwrap_or_else(|e| e.into_inner());
            }
            *wanted = false;
        }
        let _sweeping = crate::timeline::span("sweep: a moment with nothing in the air, beside");
        sweep_at_rest(host, event);
    }
}

/// Waits, without the submission lock, at most [`WAIT_MS`], until what is in
/// the air now has landed: with the relay, until the newest submission begun
/// has finished or nothing is in the air; without it, until the card has run
/// the newest flight sent (the settle under the lock then copies back).
fn landed(host: &Host, event: Option<HANDLE>) {
    let began = std::time::Instant::now();
    let limit = std::time::Duration::from_millis(WAIT_MS);
    if relay() {
        let newest = STARTED.load(Ordering::Acquire);
        let mut line = line();
        while !(FINISHED.load(Ordering::Acquire) >= newest || line.line.is_empty() && !line.settling) {
            let Some(left) = limit.checked_sub(began.elapsed()) else {
                break;
            };
            line = LINE_LANDED.wait_timeout(line, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    } else if let Some(event) = event {
        let target = line().target;
        // SAFETY: the host's fence (free-threaded) and our event.
        unsafe {
            if host.fence.GetCompletedValue() < target && host.fence.SetEventOnCompletion(target, event).is_ok() {
                WaitForSingleObject(event, WAIT_MS as u32);
            }
        }
    }
    STATS[WAITED_US].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
}

fn sweep_at_rest(host: &Host, event: Option<HANDLE>) {
    for attempt in 1..=TRIES {
        landed(host, event);
        let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
        let held = std::time::Instant::now();
        let at_rest = !flying();
        if !at_rest && attempt < TRIES && relay() {
            // Flights went up meanwhile: the lock goes back to the title.
            drop(submitted);
            continue;
        }
        if !at_rest {
            let _settling = crate::timeline::span("sweep: settling flights beside");
            if relay() {
                // As [`Host::settle`] does with the relay, without counting
                // it among the submitting thread's settles.
                let mut line = line();
                while !(line.line.is_empty() && !line.settling) {
                    line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
                }
            } else {
                host.settle(&mut submitted, WHY_SYNC);
            }
            STATS[SETTLE_US].fetch_add(held.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        STATS[if at_rest { AT_REST } else { SETTLED }].fetch_add(1, Ordering::Relaxed);
        if upcheck::on() {
            upcheck::at_rest(host);
        }
        sweep();
        drop(submitted);
        STATS[HELD_US].fetch_add(held.elapsed().as_micros() as u64, Ordering::Relaxed);
        break;
    }
    // Lists landed by a settle here go back, as after `victory-late-wait`'s.
    land();
}

/// For the frame line ([`split_line`]).
#[cfg(feature = "diagnostics")]
pub(super) fn frame_line(frames: f64) {
    let s: Vec<u64> = STATS.iter().map(|n| n.swap(0, Ordering::Relaxed)).collect();
    if s[ASKED] == 0 && s[AT_REST] + s[SETTLED] == 0 && !on() {
        return;
    }
    let ms = |us: u64| us as f64 / 1e3 / frames;
    tracing::info!(
        "the sweep beside per frame (VICTORY_SWEEP_BESIDE is {}): {:.2} asked for, {:.2} settles moved off the submitting \
         thread ({:.2} found nothing in the air, {:.2} settled under the lock), {:.2} ms off the submitting thread: {:.2} ms \
         waited without the lock, {:.2} ms with it held ({:.2} ms settling; a title submission meanwhile waits for the lock)",
        if on() { "on" } else { "off" },
        s[ASKED] as f64 / frames,
        (s[AT_REST] + s[SETTLED]) as f64 / frames,
        s[AT_REST] as f64 / frames,
        s[SETTLED] as f64 / frames,
        ms(s[WAITED_US] + s[HELD_US]),
        ms(s[WAITED_US]),
        ms(s[HELD_US]),
        ms(s[SETTLE_US]),
    );
}
