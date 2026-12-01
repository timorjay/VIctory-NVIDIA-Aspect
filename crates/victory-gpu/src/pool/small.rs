//! Small upload and shared buffers: what making them costs (diagnostics).
//!
//! [`crate::host::Host::upload_buffer`] and
//! [`crate::host::Host::shared_buffer`] each make a committed resource: an
//! allocation, `MakeResident` and a wait for it, a mapping, and for a shared
//! one a wait until the card has the new memory ([`crate::host::mapped`]).
//! They are asked for on the thread that needs the buffer: the title's
//! recording threads (`HostList::upload`: texture uploads, list copies) and
//! the submitting thread. Counted here per kind, by size, with the time spent
//! making them, for the frame-rate line (plan item 7a: the pool that places
//! them in blocks made once is judged by these).

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Buffers in the upload heap (write-combined for the CPU).
pub(crate) const UPLOAD: usize = 0;
/// Buffers in the PC's memory that the CPU maps write-back and shaders write.
pub(crate) const SHARED: usize = 1;

/// Size classes of the counts: up to 64 KiB, 256 KiB, 1 MiB, 4 MiB, more.
#[cfg(any(test, feature = "diagnostics"))]
const SIZES: usize = 5;

/// The size class of a buffer of `size` bytes ([`SIZES`]).
#[cfg(any(test, feature = "diagnostics"))]
fn size_class(size: u64) -> usize {
    if size <= 64 << 10 {
        0
    } else if size <= 256 << 10 {
        1
    } else if size <= 1 << 20 {
        2
    } else if size <= 4 << 20 {
        3
    } else {
        4
    }
}

/// Since the last frame-rate line, per kind ([`UPLOAD`], [`SHARED`]):
/// buffers made by size class ([`size_class`]).
#[cfg(feature = "diagnostics")]
static MADE: [[AtomicU64; SIZES]; 2] = [const { [const { AtomicU64::new(0) }; SIZES] }; 2];

/// Since the last line, per kind: bytes asked for, nanoseconds making them
/// (all threads), the longest single making in nanoseconds.
#[cfg(feature = "diagnostics")]
static COST: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// One buffer being made, of a kind and size: counted, with the time until
/// it is dropped, in diagnostics builds (nothing otherwise).
pub(crate) struct Making {
    #[cfg(feature = "diagnostics")]
    kind: usize,
    #[cfg(feature = "diagnostics")]
    size: u64,
    #[cfg(feature = "diagnostics")]
    started: std::time::Instant,
}

impl Making {
    /// A buffer of `kind` ([`UPLOAD`], [`SHARED`]) and `size` bytes begins
    /// to be made.
    #[inline]
    pub(crate) fn new(kind: usize, size: u64) -> Making {
        #[cfg(feature = "diagnostics")]
        {
            Making { kind, size, started: std::time::Instant::now() }
        }
        #[cfg(not(feature = "diagnostics"))]
        {
            let _ = (kind, size);
            Making {}
        }
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Making {
    fn drop(&mut self) {
        let ns = self.started.elapsed().as_nanos() as u64;
        let kind = self.kind.min(1);
        MADE[kind][size_class(self.size)].fetch_add(1, Relaxed);
        COST[kind][0].fetch_add(self.size, Relaxed);
        COST[kind][1].fetch_add(ns, Relaxed);
        COST[kind][2].fetch_max(ns, Relaxed);
    }
}

/// The frame-rate line's part about upload and shared buffers made, per
/// frame; nothing while none was made.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let made: Vec<Vec<u64>> = MADE.iter().map(|k| k.iter().map(|n| n.swap(0, Relaxed)).collect()).collect();
    let cost: Vec<Vec<u64>> = COST.iter().map(|k| k.iter().map(|n| n.swap(0, Relaxed)).collect()).collect();
    if made.iter().flatten().all(|&n| n == 0) {
        return;
    }
    let frames = frames.max(1e-9);
    let f = |n: u64| n as f64 / frames;
    let kind = |k: usize| {
        let m = &made[k];
        let c = &cost[k];
        format!(
            "{:.1} ({:.1}/{:.1}/{:.1}/{:.1}/{:.1} of up to 64 KiB/256 KiB/1 MiB/4 MiB/more), {:.2} MB, {:.2} ms making them (the longest {} us since the last line)",
            f(m.iter().sum::<u64>()),
            f(m[0]),
            f(m[1]),
            f(m[2]),
            f(m[3]),
            f(m[4]),
            f(c[0]) / 1e6,
            f(c[1]) / 1e6,
            c[2] / 1000,
        )
    };
    tracing::info!(
        "host buffers made per frame, all threads (Host::upload_buffer, Host::shared_buffer; plan item 7a): upload {}; shared {}",
        kind(UPLOAD),
        kind(SHARED),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buffer is counted in the smallest class that holds it.
    #[test]
    fn sizes_go_to_the_smallest_class_that_holds_them() {
        assert_eq!(size_class(0), 0);
        assert_eq!(size_class(64 << 10), 0);
        assert_eq!(size_class((64 << 10) + 1), 1);
        assert_eq!(size_class(256 << 10), 1);
        assert_eq!(size_class(1 << 20), 2);
        assert_eq!(size_class(4 << 20), 3);
        assert_eq!(size_class((4 << 20) + 1), 4);
        assert_eq!(size_class(u64::MAX), SIZES - 1);
    }
}
