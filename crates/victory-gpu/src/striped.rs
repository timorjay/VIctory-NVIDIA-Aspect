//! Counters many threads add to at every draw, kept in slots of their own
//! cache line and summed when read (list review RC-4). One `AtomicU64`
//! counted from the title's five recording threads at every draw had its
//! cache line pass between their cores some 5,500 times a frame.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

const SLOTS: usize = 16;

#[repr(align(64))]
struct Slot(AtomicU64);

/// A counter in [`SLOTS`] slots, one a thread (by its turn of first use).
pub(crate) struct Striped([Slot; SLOTS]);

impl Striped {
    pub(crate) const fn new() -> Striped {
        Striped([const { Slot(AtomicU64::new(0)) }; SLOTS])
    }

    pub(crate) fn add(&self, n: u64) {
        self.0[slot()].0.fetch_add(n, Relaxed);
    }

    /// The sum of the slots.
    pub(crate) fn load(&self) -> u64 {
        self.0.iter().map(|s| s.0.load(Relaxed)).sum()
    }

    /// The sum, and the slots back to 0.
    pub(crate) fn take(&self) -> u64 {
        self.0.iter().map(|s| s.0.swap(0, Relaxed)).sum()
    }
}

/// This thread's slot.
pub(crate) fn slot() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local! {
        static SLOT: usize = NEXT.fetch_add(1, Relaxed) % SLOTS;
    }
    SLOT.with(|s| *s)
}

#[cfg(test)]
mod tests {
    #[test]
    fn counts_from_many_threads_add_up() {
        static C: super::Striped = super::Striped::new();
        let threads: Vec<_> = (0..20).map(|_| std::thread::spawn(|| (0..1000).for_each(|_| C.add(1)))).collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(C.load(), 20_000);
        assert_eq!(C.take(), 20_000);
        assert_eq!(C.load(), 0);
    }
}
