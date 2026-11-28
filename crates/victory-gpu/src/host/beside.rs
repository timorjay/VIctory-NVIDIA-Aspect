//! A submission's last flush on a thread of its own, while the submitting
//! thread records the lists' preludes (`VICTORY_FLUSH_BESIDE=1`; off by
//! default; also by `VICTORY_AB`).
//!
//! Without it each list's prelude is recorded right after the list's steps,
//! and the last flush (`Batch::flush`: the textures due, then the copies'
//! refreshes, spread over the helpers) follows the last list's. With it the
//! steps of all lists run first, as before; then the flush goes to
//! `victory-flush-beside`, which spreads it over the helpers as the
//! submitting thread did, and the submitting thread records every prelude
//! meanwhile, in the lists' order, then waits for the flush. Nothing after
//! the flush (snapshots, the card's plan, sending) begins before it is done.
//!
//! Why the order of the two does not matter: a prelude reads its own
//! list's texture states and twin uses (closed lists: nothing records into
//! them at submission) and the textures' real states and twins' sides, which
//! only preludes change (`HostList::prelude`, `HostTexture::state`,
//! `Twin::behind`). The steps and the flush touch none of them: they write
//! title memory, host copies of buffers and textures' staging memory, which
//! a prelude neither reads nor records from. The preludes are still recorded
//! one after the other in the lists' order, because a texture's real state
//! passes from one list's prelude to the next.
//!
//! Ported from kylepelham/El1xr 4c9f4e9b311b (`VICTORY_FLUSH_BESIDE`,
//! `host_flush_beside.rs`). El1xr records its preludes after its last flush
//! and leaves the textures and fills to the submitting thread, because its
//! preludes record texture uploads from staging memory; ours do not, so the
//! whole flush goes beside. El1xr measured batch_flush 7.88 -> 6.23 ms and
//! prep -0.85 ms a frame (batch 5J/K, RTX 5090 / Ryzen 9 9950X3D). The gain
//! is at most the shorter of the preludes and the flush.

use super::*;
#[cfg(feature = "diagnostics")]
use std::sync::atomic::AtomicU64;

pub(super) fn on() -> bool {
    crate::asked!("VICTORY_FLUSH_BESIDE")
}

/// Since the last frame line (diagnostics): flushes done beside, and
/// microseconds the submitting thread recorded preludes meanwhile, then
/// waited for the flush.
#[cfg(feature = "diagnostics")]
static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

type Flushed = std::thread::Result<Batch>;
type Job = Box<dyn FnOnce() + Send>;

/// `batch.flush()` on the thread for it while `meanwhile` runs here; the
/// batch comes back flushed. With less than two things to flush, or without
/// the thread: `meanwhile`, then the flush, here (the order without the
/// switch). A panic of the flush is raised again here.
pub(super) fn flush(mut batch: Batch, meanwhile: impl FnOnce()) -> Batch {
    if batch.refreshes.len() + batch.due.len() < 2 {
        meanwhile();
        batch.flush();
        return batch;
    }
    let (tell, told) = std::sync::mpsc::sync_channel::<Flushed>(1);
    let job: Job = Box::new(move || {
        let _flush = crate::timeline::span("beside: the last refreshes");
        // Its waits for the helpers are the submission's, as they were.
        let _waits = crate::shadow::Counted::here();
        let flushed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            batch.flush();
            batch
        }));
        let _ = tell.send(flushed);
    });
    let inline = give(job).err();
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    meanwhile();
    #[cfg(feature = "diagnostics")]
    let recorded = std::time::Instant::now();
    if let Some(job) = inline {
        job();
    }
    let flushed = {
        let _waiting = crate::timeline::span("submit: waiting for the last refreshes beside");
        told.recv()
    };
    #[cfg(feature = "diagnostics")]
    {
        STATS[0].fetch_add(1, Ordering::Relaxed);
        STATS[1].fetch_add((recorded - began).as_micros() as u64, Ordering::Relaxed);
        STATS[2].fetch_add(recorded.elapsed().as_micros() as u64, Ordering::Relaxed);
    }
    match flushed {
        Ok(Ok(batch)) => batch,
        Ok(Err(panic)) => std::panic::resume_unwind(panic),
        Err(_) => fail(format_args!("the submission's last refreshes were lost on their thread")),
    }
}

/// Hands `job` to `victory-flush-beside` (made at the first); the job back
/// if there is no such thread.
fn give(job: Job) -> Result<(), Job> {
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = OnceLock::new();
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        match std::thread::Builder::new().name("victory-flush-beside".into()).spawn(move || {
            crate::cores::keep_on_fast_cores("victory-flush-beside");
            // (Each job catches its own panic: the thread outlives it.) The
            // submitting thread waits for each (`VICTORY_HELPER_PRIORITY`).
            jobs.into_iter().for_each(|job| {
                crate::cores::helper_priority_now();
                job()
            });
        }) {
            Ok(_) => Some(Mutex::new(send)),
            Err(e) => {
                tracing::warn!(error = %e, "no thread for the last refreshes beside the preludes: they stay on the submitting thread");
                None
            }
        }
    });
    match thread {
        Some(send) => send.lock().unwrap_or_else(|e| e.into_inner()).send(job).map_err(|e| e.0),
        None => Err(job),
    }
}

/// Since the last frame line (diagnostics): preludes reset with their list
/// (`reset_aside`), and preludes a submission found open so.
#[cfg(feature = "diagnostics")]
pub(super) static PRELUDES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The line of what this module and its neighbours moved (diagnostics),
/// for the frame line.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let s = STATS.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64);
    let p = PRELUDES.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64);
    let r = ring::settles().map(|n| n as f64);
    let on_off = |on: bool| if on { "on" } else { "off" };
    tracing::info!(
        "the submitting thread's preludes and compare results per frame: {:.1} last flushes beside the preludes, {:.2} ms \
         recording preludes meanwhile, {:.2} ms waiting for the flush after them (VICTORY_FLUSH_BESIDE is {}); {:.1} preludes \
         reset with their list, {:.1} found open at submission (VICTORY_RESET_ASIDE is {}); {:.2} settles of flights because \
         the compare's result area was {} taken, {:.2} ms (VICTORY_RESULT_RING is {})",
        s[0] / frames,
        s[1] / 1e3 / frames,
        s[2] / 1e3 / frames,
        on_off(on()),
        p[0] / frames,
        p[1] / frames,
        on_off(reset_aside()),
        r[0] / frames,
        if ring::on() { "three quarters" } else { "half" },
        r[1] / 1e3 / frames,
        on_off(ring::on()),
    );
}
