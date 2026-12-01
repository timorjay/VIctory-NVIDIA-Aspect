//! Title memory by its class, as the console protection the title asked for
//! says how each processor reaches it, and what the guards cost in each class
//! (plan item M2, docs/PERF-SWEEP-PLAN.md section 8; counted in diagnostics
//! builds).
//!
//! The guards ([`crate::watch`]) learn what the title's CPU wrote in view
//! memory by a write fault on a read-only block, a change of protection that
//! opens it, and a change that makes it read-only again once a copy has taken
//! it. M2 asks whether, in cached GPU-noncoherent memory (`0x2004`), the
//! title's own write-backs of its cache lines could tell the same, as Cemu's
//! buffer cache learns the guest's writes from its `DCFlushRange` calls
//! (`LatteBufferCache_notifyDCFlush`; docs/cpu-research/07-dirty-tracking.md).
//! The first question is how much of the guards' work lies in that class at
//! all. One frame line, per class: write faults of the title's code and their
//! time in the handler, openings without the guards' lock (changes, blocks),
//! changes making blocks read-only (changes, blocks), and blocks opened under
//! the lock.
//!
//! How to read it: if most faults and changes are in "cached non-coherent",
//! flush-driven tracking there could save most of the guards' cost (faults
//! about 7.2 ms, changes 6.8 ms a frame on 1 Dec); if they are in "coherent"
//! or "write-combined", it cannot, since the title owes no write-back there.
//!
//! Each change over a run of blocks is counted in the class of the run's
//! first block. Memory the title did not ask for through `XMemVirtualAlloc`
//! (or freed since) is "unknown". Counters are [`crate::striped::Striped`]:
//! the faults come from all the title's threads. The class of an address is
//! looked up under a read lock only when this thread's last answer no longer
//! covers it or the map changed since (allocations are rare).

use std::collections::BTreeMap;

/// A class of title memory, by the console protection word's bits for how
/// the CPU and the GPU reach it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// Not asked for through `XMemVirtualAlloc`, or freed since.
    Unknown,
    /// No GPU access bit: the CPU's alone (`0x4`).
    Cpu,
    /// Cached by the CPU, written by the GPU, not coherent (`0x2004`): on
    /// the console the GPU sees the CPU's writes once their lines are
    /// written back.
    Noncoherent,
    /// Cached and coherent (`0x22004`).
    Coherent,
    /// Write-combined (`0x2404`): the CPU's writes bypass its caches.
    WriteCombined,
    /// Uncached (`0x200`).
    Uncached,
    /// The GPU reaches it without writing it (`0x1004`, `0x1404`, `0x8404`).
    GpuReadOnly,
}

/// The console's protection bits for how the GPU reaches memory: no access,
/// read-only, read-write, execute, execute-read, execute-read-write.
const GPU_ANY: u32 = 0x800 | 0x1000 | 0x2000 | 0x4000 | 0x8000 | 0x1_0000;
/// Of those, the ones that let it write.
const GPU_WRITE: u32 = 0x2000 | 0x1_0000;
/// The CPU's uncached and write-combined bits.
const UNCACHED: u32 = 0x200;
const WRITE_COMBINE: u32 = 0x400;
/// Coherent between the CPU and the GPU (`0x22004`).
const COHERENT: u32 = 0x2_0000;

/// The class of memory the title asked for with `protect` (the console's
/// bits, before the host's are kept).
pub(crate) fn of_protection(protect: u32) -> Class {
    if protect & GPU_ANY == 0 {
        Class::Cpu
    } else if protect & GPU_WRITE == 0 {
        Class::GpuReadOnly
    } else if protect & WRITE_COMBINE != 0 {
        Class::WriteCombined
    } else if protect & UNCACHED != 0 {
        Class::Uncached
    } else if protect & COHERENT != 0 {
        Class::Coherent
    } else {
        Class::Noncoherent
    }
}

/// Title memory by class, as start -> (end, class); no two touch the same
/// byte, and [`Class::Unknown`] is never kept.
pub(crate) struct Ranges(BTreeMap<u64, (u64, Class)>);

impl Ranges {
    pub(crate) const fn new() -> Ranges {
        Ranges(BTreeMap::new())
    }

    /// `[from, to)` is of `class` from now on ([`Class::Unknown`]:
    /// forgotten). The ranges it overlaps keep their parts before and after.
    pub(crate) fn set(&mut self, from: u64, to: u64, class: Class) {
        if from >= to {
            return;
        }
        let hit: Vec<(u64, u64, Class)> =
            self.0.range(..to).rev().take_while(|&(_, &(end, _))| end > from).map(|(&s, &(e, c))| (s, e, c)).collect();
        for (start, end, was) in hit {
            self.0.remove(&start);
            if start < from {
                self.0.insert(start, (from, was));
            }
            if end > to {
                self.0.insert(to, (end, was));
            }
        }
        if class != Class::Unknown {
            self.0.insert(from, (to, class));
        }
    }

    /// The class of the byte at `at`, and the stretch around it that has
    /// that class as one range: its range, or for [`Class::Unknown`] the gap
    /// between the ranges before and after it.
    pub(crate) fn find(&self, at: u64) -> (u64, u64, Class) {
        use std::ops::Bound::{Excluded, Unbounded};
        match self.0.range(..=at).next_back() {
            Some((&start, &(end, class))) if at < end => (start, end, class),
            before => {
                let from = before.map_or(0, |(_, &(end, _))| end);
                let to = self.0.range((Excluded(at), Unbounded)).next().map_or(u64::MAX, |(&start, _)| start);
                (from, to, Class::Unknown)
            }
        }
    }
}

/// Whom an asking of the guards is for: a host copy of a buffer or texture
/// (the default), a shader-visible descriptor heap placed in title memory
/// (`watch`'s `Tracked`), or the pages of title memory the translated
/// shaders read by raw address (`crate::memory`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asker {
    Copy,
    Heap,
    Raw,
}

/// Why blocks were made read-only, as the frame line counts them per
/// class: for a host copy whose range begins in the same class; for one
/// whose range begins in another class (it reaches into this one); for a
/// descriptor heap; for raw-address pages; as other views of a page an
/// asking takes (`alias`); for none of these (made read-only outside an
/// asking).
const WAYS: usize = 6;

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
const WAY_NAMES: [&str; WAYS] = [
    "a copy at its address",
    "a copy begun in memory of another class",
    "a descriptor heap",
    "raw-address pages",
    "other views of a page a copy takes",
    "none known",
];

/// The [`WAYS`] index of blocks of `class` made read-only by an asking for
/// `who` of a range beginning in memory of class `range` (`None`: outside an
/// asking), or (`alias`) as other views of a page an asking takes.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
fn way(who: Asker, range: Option<Class>, class: Class, alias: bool) -> usize {
    match (alias, who, range) {
        (true, _, _) => 4,
        (false, _, None) => 5,
        (false, Asker::Heap, Some(_)) => 2,
        (false, Asker::Raw, Some(_)) => 3,
        (false, Asker::Copy, Some(range)) => usize::from(range != class),
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) use counted::{CLASSES, Count, add, add_at, asked, asker, forget, line, name, of, range, shut_by};

#[cfg(feature = "diagnostics")]
mod counted {
    use super::{Asker, Class, Ranges, WAY_NAMES, WAYS, of_protection, way};
    use crate::striped::Striped;
    use std::cell::Cell;
    use std::sync::RwLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// How many classes there are.
    pub(crate) const CLASSES: usize = 7;

    /// The classes' names in the frame line, by [`Class`] as `usize`.
    const NAMES: [&str; CLASSES] =
        ["unknown", "CPU-only", "cached non-coherent", "coherent", "write-combined", "uncached", "GPU read-only"];

    /// The name of the class `class as usize` is `i` of, for other frame
    /// lines (`crate::flushes`).
    pub(crate) fn name(i: usize) -> &'static str {
        NAMES.get(i).copied().unwrap_or("?")
    }

    /// The title's memory by class.
    static RANGES: RwLock<Ranges> = RwLock::new(Ranges::new());

    /// Changes of [`RANGES`] so far: a thread's last answer ([`LAST`]) holds
    /// until the next.
    static CHANGES: AtomicU64 = AtomicU64::new(1);

    thread_local! {
        /// This thread's last answer: [`CHANGES`] when it was found, the
        /// stretch it covers, its class.
        static LAST: Cell<(u64, u64, u64, Class)> = const { Cell::new((0, 0, 0, Class::Unknown)) };
    }

    /// The title asked for `[at, at + len)` with the console protection
    /// `protect` (a reservation, a commit, or a part of a split placeholder).
    pub(crate) fn asked(at: usize, len: usize, protect: u32) {
        let from = at as u64;
        let to = from.saturating_add(len as u64);
        RANGES.write().unwrap_or_else(|e| e.into_inner()).set(from, to, of_protection(protect));
        CHANGES.fetch_add(1, Ordering::Release);
    }

    /// `[from, to)` was freed or decommitted.
    pub(crate) fn forget(from: u64, to: u64) {
        RANGES.write().unwrap_or_else(|e| e.into_inner()).set(from, to, Class::Unknown);
        CHANGES.fetch_add(1, Ordering::Release);
    }

    /// The class of the title's memory at `at`.
    pub(crate) fn of(at: usize) -> Class {
        let at = at as u64;
        // (Read before the map: a change after it makes the answer kept
        // here look old at the next question, never new.)
        let now = CHANGES.load(Ordering::Acquire);
        let (seen, from, to, class) = LAST.with(Cell::get);
        if seen == now && from <= at && at < to {
            return class;
        }
        let (from, to, class) = RANGES.read().unwrap_or_else(|e| e.into_inner()).find(at);
        LAST.with(|last| last.set((now, from, to, class)));
        class
    }

    /// What is counted, per class, since the last line.
    #[derive(Clone, Copy)]
    pub(crate) enum Count {
        /// Write faults of the title's code on guarded blocks.
        Faults,
        /// Their nanoseconds in the handler.
        FaultNs,
        /// Changes of protection opening blocks for a fault without the
        /// guards' lock, and the blocks they opened.
        Opens,
        Opened,
        /// Changes making blocks read-only, and the blocks made so.
        Shuts,
        Shut,
        /// Blocks opened under the guards' lock (faults that went that way,
        /// and our own writes).
        Unguarded,
        /// Of the faults, those on a block whose page the title shows at
        /// other addresses too, guarded together with them
        /// (`watch`'s `ALIASED`).
        AliasFaults,
    }

    const COUNTS: usize = 8;

    static COUNTERS: [[Striped; COUNTS]; CLASSES] = [const { [const { Striped::new() }; COUNTS] }; CLASSES];

    /// Blocks made read-only, by class and by [`way`].
    static SHUT_BY: [[Striped; WAYS]; CLASSES] = [const { [const { Striped::new() }; WAYS] }; CLASSES];

    thread_local! {
        /// Who this thread's asking of the guards is for, and the class of
        /// the range it asks about (`None`: not inside an asking).
        static ASKER: Cell<(Asker, Option<Class>)> = const { Cell::new((Asker::Copy, None)) };
    }

    /// While it lives, this thread's askings are for `who` ([`asker`]).
    pub(crate) struct Asking((Asker, Option<Class>));

    impl Drop for Asking {
        fn drop(&mut self) {
            ASKER.set(self.0);
        }
    }

    /// This thread asks the guards for `who` until what it returns is
    /// dropped.
    pub(crate) fn asker(who: Asker) -> Asking {
        let was = ASKER.get();
        ASKER.set((who, was.1));
        Asking(was)
    }

    /// This thread asks the guards about a range that begins at `start`
    /// until what it returns is dropped.
    pub(crate) fn range(start: usize) -> Asking {
        let was = ASKER.get();
        ASKER.set((was.0, Some(of(start))));
        Asking(was)
    }

    /// `blocks` blocks of `class` were made read-only: for this thread's
    /// asking, or (`alias`) as other views of a page an asking takes.
    pub(crate) fn shut_by(class: Class, blocks: u64, alias: bool) {
        let (who, range) = ASKER.get();
        SHUT_BY[class as usize][way(who, range, class, alias)].add(blocks);
    }

    pub(crate) fn add(class: Class, what: Count, n: u64) {
        COUNTERS[class as usize][what as usize].add(n);
    }

    /// [`add`] in the class of the memory at `at`.
    pub(crate) fn add_at(at: usize, what: Count, n: u64) {
        add(of(at), what, n);
    }

    /// The counts since the last line, per frame, for each class that has
    /// any.
    pub(crate) fn line(frames: f64) {
        let per = |n: u64| n as f64 / frames.max(1.0);
        let mut parts = Vec::new();
        for (i, name) in NAMES.iter().enumerate() {
            let c: [u64; COUNTS] = std::array::from_fn(|k| COUNTERS[i][k].take());
            let by: [u64; WAYS] = std::array::from_fn(|k| SHUT_BY[i][k].take());
            if c.iter().chain(&by).all(|&n| n == 0) {
                continue;
            }
            let ways = by
                .iter()
                .zip(WAY_NAMES)
                .filter(|(n, _)| **n != 0)
                .map(|(&n, way)| format!("{way} {:.0}", per(n)))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(format!(
                "{name}: {:.0} faults ({:.0} of them on pages shown elsewhere too), {:.2} ms in the handler, {:.0} \
                 opened without the lock ({:.0} blocks), {:.0} made read-only ({:.0} blocks; for {}), {:.0} blocks \
                 opened under the lock",
                per(c[Count::Faults as usize]),
                per(c[Count::AliasFaults as usize]),
                per(c[Count::FaultNs as usize]) / 1e6,
                per(c[Count::Opens as usize]),
                per(c[Count::Opened as usize]),
                per(c[Count::Shuts as usize]),
                per(c[Count::Shut as usize]),
                if ways.is_empty() { "nothing" } else { ways.as_str() },
                per(c[Count::Unguarded as usize]),
            ));
        }
        if parts.is_empty() {
            return;
        }
        tracing::info!("the guards per frame by memory class (plan item M2): {}", parts.join("; "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn why_blocks_were_made_read_only() {
        let cpu = Class::Cpu;
        // A copy over CPU-only memory, or one reaching into it from a GPU class.
        assert_eq!(way(Asker::Copy, Some(cpu), cpu, false), 0);
        assert_eq!(way(Asker::Copy, Some(Class::Noncoherent), cpu, false), 1);
        assert_eq!(way(Asker::Copy, Some(Class::Unknown), cpu, false), 1);
        // A descriptor heap, raw-address pages, whatever class the range begins in.
        assert_eq!(way(Asker::Heap, Some(cpu), cpu, false), 2);
        assert_eq!(way(Asker::Raw, Some(Class::Coherent), cpu, false), 3);
        // Other views of a page taken, for any asker; and outside an asking.
        assert_eq!(way(Asker::Raw, Some(cpu), cpu, true), 4);
        assert_eq!(way(Asker::Copy, None, cpu, true), 4);
        assert_eq!(way(Asker::Copy, None, cpu, false), 5);
    }

    #[test]
    fn protections_by_class() {
        for (protect, class) in [
            (0x4, Class::Cpu),
            (0x404, Class::Cpu),
            (0x2004, Class::Noncoherent),
            (0x1_0004, Class::Noncoherent),
            (0x22004, Class::Coherent),
            (0x2404, Class::WriteCombined),
            (0x2204, Class::Uncached),
            (0x1004, Class::GpuReadOnly),
            (0x1404, Class::GpuReadOnly),
            (0x8404, Class::GpuReadOnly),
            (0x801, Class::GpuReadOnly),
        ] {
            assert_eq!(of_protection(protect), class, "{protect:#x}");
        }
    }

    #[test]
    fn ranges_are_cut_and_found() {
        let mut r = Ranges::new();
        assert_eq!(r.find(0x1000), (0, u64::MAX, Class::Unknown));
        r.set(0x1000, 0x5000, Class::Noncoherent);
        assert_eq!(r.find(0x1000), (0x1000, 0x5000, Class::Noncoherent));
        assert_eq!(r.find(0x4fff), (0x1000, 0x5000, Class::Noncoherent));
        assert_eq!(r.find(0x5000), (0x5000, u64::MAX, Class::Unknown));
        assert_eq!(r.find(0xfff), (0, 0x1000, Class::Unknown));
        // A commit inside it with another protection splits it in three.
        r.set(0x2000, 0x3000, Class::WriteCombined);
        assert_eq!(r.find(0x1fff), (0x1000, 0x2000, Class::Noncoherent));
        assert_eq!(r.find(0x2000), (0x2000, 0x3000, Class::WriteCombined));
        assert_eq!(r.find(0x3000), (0x3000, 0x5000, Class::Noncoherent));
        // Freed over two of them: a gap between what is left.
        r.set(0x2800, 0x4000, Class::Unknown);
        assert_eq!(r.find(0x2000), (0x2000, 0x2800, Class::WriteCombined));
        assert_eq!(r.find(0x3000), (0x2800, 0x4000, Class::Unknown));
        assert_eq!(r.find(0x4000), (0x4000, 0x5000, Class::Noncoherent));
        // Empty ranges change nothing; a range over all replaces all.
        r.set(0x4000, 0x4000, Class::Cpu);
        assert_eq!(r.find(0x4000).2, Class::Noncoherent);
        r.set(0, 0x10000, Class::Coherent);
        assert_eq!(r.find(0x2000), (0, 0x10000, Class::Coherent));
        assert_eq!(r.0.len(), 1);
        // At the very end of the address space.
        r.set(u64::MAX - 0x10, u64::MAX, Class::Cpu);
        assert_eq!(r.find(u64::MAX - 1), (u64::MAX - 0x10, u64::MAX, Class::Cpu));
        assert_eq!(r.find(u64::MAX), (u64::MAX, u64::MAX, Class::Unknown));
    }
}
