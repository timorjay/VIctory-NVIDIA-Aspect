//! The host copies the view heap's buffer views read, made and brought up
//! to date while the title shows its loading screen, before the first pass
//! over the heap's buffer views needs them (`VICTORY_HEAP_WARM=1`; off by
//! default; also by `VICTORY_AB`).
//!
//! The first world frame's pass over the heap's buffer views
//! (`crate::draw::heap_buffer_pass`) makes the host copies of tens of
//! thousands of views, and the list it runs in then refreshes all of them:
//! El1xr's first world frame took 1.5-2.5 s, of which that pass made 59,422
//! views over 5,274 copies (1,850 MB) in 604 ms, 425 of them making copies,
//! and the submission refreshed the 1,850 MB in 490-508 ms. On the loading
//! screen before it the processor was mostly idle for 10-17 s.
//!
//! With the switch, a bind of a view heap (`crate::draw::State::set_heaps`)
//! offers the heap, at most once a second, to a thread of its own,
//! `victory-heap-warm`, until the real pass first runs
//! (`crate::draw::HEAP_BUFFER_PASSES`; from then on that pass brings the
//! copies in itself). The thread:
//! - looks at the heap's buffer slots, 256 at a time, as the pass does but
//!   read-only (`crate::descriptor::view`, not `HostHeap::mirror`: no slot
//!   is written), and asks each view for its host copy
//!   (`crate::descriptor::host::buffer_copy`, which makes it if it is not
//!   there: the copy the pass would make);
//! - refreshes each copy's span of those views (`Shadow::update`, the
//!   refresh a submission makes, pending shader writes left out as there),
//!   in pieces of [`PIECE`], each under the submission lock, so that none
//!   runs while a submission prepares (between its refreshes, snapshots,
//!   compares and copy-back). Copies in place, and copies of memory that is
//!   not write-watched (copied whole at every refresh anyway), are left.
//!
//! What the title sees is as it was: the real pass still makes every slot
//! and asks for every refresh, which then finds most pages as they were.
//! The looks run below normal priority, as El1xr's; the refreshes at normal
//! priority, because they hold the submission lock that a submission of
//! the loading screen may wait for (at most one piece).
//!
//! Ported from kylepelham/El1xr 0d40ef1ab4fc (`heap_warm.rs`,
//! `shadow_warm.rs`). El1xr measured the first world frame at 614 ms instead
//! of 1048 (second pair of runs; 781 against 702 in the first), batch
//! 5N/O, RTX 5090 / Ryzen 9 9950X3D. Only the first world frame gains:
//! nothing of a frame in the world changes.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64};

pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_HEAP_WARM")
}

/// The most of a copy refreshed under one hold of the submission lock.
const PIECE: u64 = 4 << 20;

/// Milliseconds between the starts of two passes, at least.
const EVERY_MS: u64 = 1000;

/// When the last pass began ([`now_ms`] plus one; 0: none yet).
static LAST: AtomicU64 = AtomicU64::new(0);
/// A pass is running.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Since the start: passes, views looked at, copies refreshed, bytes they
/// copied, microseconds of the passes, passes cut short.
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// The real pass over the heap's buffer views has run: it brings the copies
/// in from now on.
fn over() -> bool {
    crate::draw::HEAP_BUFFER_PASSES.load(Ordering::Relaxed) > 0
}

/// Whether a pass may begin at `now` after one began at `last` (as
/// [`LAST`] holds it).
fn due(last: u64, now: u64) -> bool {
    last == 0 || now + 1 >= last + EVERY_MS
}

/// A bind set `heap` (a title view heap; 0: none) as its view heap.
pub(crate) fn offer(heap: usize) {
    if heap == 0 || !on() || over() {
        return;
    }
    let now = now_ms();
    if !due(LAST.load(Ordering::Relaxed), now) || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    LAST.store(now + 1, Ordering::Relaxed);
    let made = std::thread::Builder::new().name("victory-heap-warm".into()).spawn(move || {
        priority(false);
        let _warm = crate::timeline::span("the view heap's buffer copies brought in early");
        // (However it ends, the next offer may begin a pass.)
        let _ = std::panic::catch_unwind(|| pass(heap));
        BUSY.store(false, Ordering::Release);
    });
    if let Err(e) = made {
        tracing::warn!(error = %e, "no thread to bring the view heap's buffer copies in early");
        BUSY.store(false, Ordering::Release);
    }
}

/// The calling thread's priority: normal, or below normal.
fn priority(normal: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    // SAFETY: the calling thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), if normal { THREAD_PRIORITY_NORMAL } else { THREAD_PRIORITY_BELOW_NORMAL }) };
}

/// Whether to stop where the pass is.
fn stop() -> bool {
    !on() || over()
}

fn pass(at: usize) {
    let began = std::time::Instant::now();
    let Some(slots) = crate::descriptor::with_heap(at, |heap| heap.host().map(|host| host.buffer_slots())).flatten() else {
        return;
    };
    // Per copy, the span its views cover.
    let mut spans: ByCopy<(std::sync::Arc<crate::shadow::Shadow>, u64, u64)> = Default::default();
    let (mut views, mut cut) = (0u64, false);
    for piece in slots.chunks(256) {
        if stop() {
            cut = true;
            break;
        }
        // The heap is held only for a piece: a title thread that makes or
        // drops a heap waits for one piece at most.
        let found = crate::descriptor::with_heap(at, |heap| {
            piece
                .iter()
                .filter_map(|&i| crate::descriptor::host::buffer_copy(&crate::descriptor::view(heap.handle(i)?)?))
                .collect::<Vec<_>>()
        });
        let Some(found) = found else {
            cut = true;
            break;
        };
        for (shadow, from, len) in found {
            views += 1;
            let span = spans.entry(std::sync::Arc::as_ptr(&shadow) as usize).or_insert_with(|| (shadow.clone(), from, from + len));
            span.1 = span.1.min(from);
            span.2 = span.2.max(from + len);
        }
    }
    let (mut copies, mut bytes) = (0u64, 0u64);
    if !cut && let Some(host) = host() {
        priority(true);
        'copies: for (shadow, from, to) in spans.into_values() {
            if shadow.in_place() || shadow.unwatched() {
                continue;
            }
            copies += 1;
            let mut at = from;
            while at < to {
                if stop() {
                    cut = true;
                    break 'copies;
                }
                let end = (at + PIECE).min(to);
                let _held = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
                bytes += shadow.update(at as usize, (end - at) as usize) as u64;
                at = end;
            }
        }
        priority(false);
    }
    let us = began.elapsed().as_micros() as u64;
    for (i, n) in [1, views, copies, bytes, us, u64::from(cut)].into_iter().enumerate() {
        STATS[i].fetch_add(n, Ordering::Relaxed);
    }
    let passes = STATS[0].load(Ordering::Relaxed);
    if passes <= 4 || passes.is_multiple_of(8) || cut {
        tracing::info!(
            passes,
            views,
            copies,
            mb = bytes as f64 / (1 << 20) as f64,
            ms = us as f64 / 1e3,
            cut,
            "the view heap's buffer copies brought in before the heap's first pass (VICTORY_HEAP_WARM)"
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_pass_begins_at_most_once_a_second() {
        use super::due;
        assert!(due(0, 0));
        assert!(due(0, 5));
        // `LAST` holds the start plus one.
        assert!(!due(101, 500));
        assert!(!due(101, 1099));
        assert!(due(101, 1100));
    }
}
