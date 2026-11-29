//! The descriptor copies of one fresh table, gathered and written with one
//! `CopyDescriptors` call (`VICTORY_TABLE_COPY_ONE`, [`on`]).
//!
//! `HostHeap::make_listed` copied each slot of a fresh table from the
//! descriptor this thread made for the recording (`ListViews`) with a
//! `CopyDescriptorsSimple` of its own, and its raw twin with another: some
//! thirty slots for each of the title's culling and lighting dispatches,
//! thousands of tables a frame on the recording threads (docs/bind-audit.md,
//! "Not done"). Here the copies of a table are noted as ranges, destination
//! and source apart (slots next to one another make one range), and written
//! together when the table is made: the same descriptors into the same
//! slots. Everything else `make_listed` does for a slot (its twin flag, the
//! resource it keeps, `keep_ref`) is done at once, as before; only the copy
//! waits, until the end of the table, before anything reads those slots (the
//! card reads them when the list runs).
//!
//! The sources stay as they are until then: a recording's views are made
//! once in slots of their own and only emptied when the thread makes views
//! for another recording, and that writes the gathered copies first
//! ([`flush`] from `ListViews::of`).

use std::cell::RefCell;

/// Whether a fresh table's descriptor copies are gathered into one call
/// (`VICTORY_TABLE_COPY_ONE`; on by default, `=0` off; with `VICTORY_AB`
/// naming it, on and off while the title runs: read once a table). Counted
/// on the frame line ([`line`]).
///
/// Measured in the title (RTX 5070, Ryzen 7 7700, Series S 1080p, in-run
/// A/B against draws a frame): frame -2.61 +- 0.53 ms (with two other
/// switches in the run) and -1.79 +- 1.22 ms (with one), CPU lower in both;
/// main's own version of the same gathering, -1.21 +- 0.54 and -0.68 +-
/// 0.45 ms. The copies are the recording threads' (`make_listed`), which
/// set the frame here.
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_TABLE_COPY_ONE")
}

/// Descriptor ranges by their first descriptor's CPU address: starts, and
/// descriptors each.
#[derive(Default)]
pub(super) struct Ranges {
    pub(super) starts: Vec<usize>,
    pub(super) sizes: Vec<u32>,
}

impl Ranges {
    /// One more descriptor at `at`, `step` bytes past the one before it if it
    /// continues the last range.
    pub(super) fn push(&mut self, at: usize, step: usize) {
        if let (Some(&start), Some(size)) = (self.starts.last(), self.sizes.last_mut())
            && start + *size as usize * step == at
        {
            *size += 1;
            return;
        }
        self.starts.push(at);
        self.sizes.push(1);
    }

    fn clear(&mut self) {
        self.starts.clear();
        self.sizes.clear();
    }

    fn append(&mut self, other: &Ranges) {
        self.starts.extend_from_slice(&other.starts);
        self.sizes.extend_from_slice(&other.sizes);
    }
}

/// The copies of the table being made: slots and their sources, raw twins
/// and theirs (apart, so that each makes runs), in the order noted.
#[derive(Default)]
pub(super) struct Gather {
    /// Whether a table gathers now ([`Table`]).
    pub(super) open: bool,
    pub(super) step: usize,
    pub(super) to: Ranges,
    pub(super) from: Ranges,
    twin_to: Ranges,
    twin_from: Ranges,
    /// Descriptors noted.
    pub(super) count: u32,
}

impl Gather {
    /// The descriptor at `from` goes to `to`; its raw twin's, if any, (to,
    /// from) as well.
    pub(super) fn add(&mut self, to: usize, from: usize, twin: Option<(usize, usize)>) {
        self.to.push(to, self.step);
        self.from.push(from, self.step);
        self.count += 1;
        if let Some((to, from)) = twin {
            self.twin_to.push(to, self.step);
            self.twin_from.push(from, self.step);
            self.count += 1;
        }
    }

    /// `write` of the ranges, destination and source (the twins' after the
    /// slots' in both, so the descriptors pair as noted), and how many
    /// descriptors, if there are any; empty again then.
    pub(super) fn take(&mut self, write: impl FnOnce(&Ranges, &Ranges, u32)) {
        if self.count == 0 {
            return;
        }
        self.to.append(&self.twin_to);
        self.from.append(&self.twin_from);
        write(&self.to, &self.from, self.count);
        self.to.clear();
        self.from.clear();
        self.twin_to.clear();
        self.twin_from.clear();
        self.count = 0;
    }
}

thread_local! {
    pub(super) static GATHER: RefCell<Gather> = RefCell::new(Gather::default());
}

/// Since the last frame line: tables whose copies were written in one call,
/// descriptors so copied (each was a `CopyDescriptorsSimple`), destination
/// ranges, and gathers written before their table was done (the thread made
/// views for another recording).
pub(crate) static COUNTS: [crate::striped::Striped; 4] = [const { crate::striped::Striped::new() }; 4];

/// Gathers the copies of a fresh table while it lives (with [`on`]), and
/// writes them when dropped: made before the table's slots are, dropped
/// after them.
pub(crate) struct Table(bool);

impl Table {
    pub(crate) fn begin() -> Table {
        if !on() {
            return Table(false);
        }
        GATHER.with_borrow_mut(|g| {
            if g.open {
                // (Not one before it left open: written first.)
                write(g);
            }
            g.open = true;
        });
        Table(true)
    }
}

impl Drop for Table {
    fn drop(&mut self) {
        if self.0 {
            GATHER.with_borrow_mut(|g| {
                write(g);
                g.open = false;
            });
            COUNTS[0].add(1);
        }
    }
}

/// Whether the copy of a slot of a fresh table (and of its raw twin) was
/// noted, to be written with the table's others: only while a [`Table`] is
/// open on this thread.
pub(super) fn gathered(step: usize, to: usize, from: usize, twin: Option<(usize, usize)>) -> bool {
    GATHER.with_borrow_mut(|g| {
        if !g.open {
            return false;
        }
        g.step = step;
        g.add(to, from, twin);
        true
    })
}

/// Writes what this thread gathered, if anything: before the sources may
/// change.
pub(super) fn flush() {
    GATHER.with_borrow_mut(|g| {
        if g.count != 0 {
            COUNTS[3].add(1);
            write(g);
        }
    });
}

fn write(g: &mut Gather) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV};
    g.take(|to, from, count| {
        let Some(host) = crate::host::host() else { return };
        COUNTS[1].add(u64::from(count));
        COUNTS[2].add(to.starts.len() as u64);
        // A handle is its address alone.
        const _: () = assert!(size_of::<D3D12_CPU_DESCRIPTOR_HANDLE>() == size_of::<usize>());
        // SAFETY: slots of our heap (alive while the table is made) and of
        // this thread's heap for the recording, in ranges that hold the same
        // number of descriptors (`Gather::add` notes one on each side).
        unsafe {
            host.device.CopyDescriptors(
                to.starts.len() as u32,
                to.starts.as_ptr().cast::<D3D12_CPU_DESCRIPTOR_HANDLE>(),
                Some(to.sizes.as_ptr()),
                from.starts.len() as u32,
                from.starts.as_ptr().cast::<D3D12_CPU_DESCRIPTOR_HANDLE>(),
                Some(from.sizes.as_ptr()),
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            )
        };
    });
}

/// For the frame-rate line (`split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let [tables, copied, ranges, early] = std::array::from_fn(|i| COUNTS[i].take() as f64 / frames);
    if tables + copied == 0.0 {
        return;
    }
    tracing::info!(
        "descriptor copies of fresh tables per frame (VICTORY_TABLE_COPY_ONE {}): {copied:.0} descriptors in one \
         CopyDescriptors call a table for {tables:.0} tables (one CopyDescriptorsSimple each before), {ranges:.0} \
         destination ranges; {early:.0} written before their table was done",
        if on() { "on" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::{Gather, Ranges};

    #[test]
    fn descriptors_next_to_one_another_make_one_range() {
        let mut r = Ranges::default();
        for at in [100, 132, 164, 500, 532, 100] {
            r.push(at, 32);
        }
        assert_eq!(r.starts, [100, 500, 100]);
        assert_eq!(r.sizes, [3, 2, 1]);
    }

    /// The descriptors the ranges pair, one by one.
    fn pairs(to: &Ranges, from: &Ranges, step: usize) -> Vec<(usize, usize)> {
        let flat = |r: &Ranges| -> Vec<usize> {
            r.starts.iter().zip(&r.sizes).flat_map(|(&s, &n)| (0..n as usize).map(move |i| s + i * step)).collect()
        };
        let (to, from) = (flat(to), flat(from));
        assert_eq!(to.len(), from.len());
        to.into_iter().zip(from).collect()
    }

    #[test]
    fn every_slot_and_twin_gets_the_descriptor_it_was_noted_with() {
        let step = 32;
        let mut g = Gather { open: true, step, ..Gather::default() };
        // Slots 10.. of a heap at 0x10000 from views at 0x90000 (twins
        // beside them), and their twins at 0x80000; one slot has none.
        let mut want = Vec::new();
        for (k, view) in [0usize, 2, 4, 9, 11].into_iter().enumerate() {
            let to = 0x10000 + (10 + k) * step;
            let from = 0x90000 + view * step;
            let twin = (k != 3).then(|| (0x80000 + (10 + k) * step, from + step));
            want.push((to, from));
            g.add(to, from, twin);
            want.extend(twin);
        }
        let mut written = None;
        g.take(|to, from, count| {
            assert_eq!(count as usize, want.len());
            // The slots make one range on their side.
            assert_eq!((to.starts[0], to.sizes[0]), (0x10000 + 10 * step, 5));
            written = Some(pairs(to, from, step));
        });
        let mut written = written.unwrap();
        written.sort_unstable();
        want.sort_unstable();
        assert_eq!(written, want);
        // Empty again: nothing more is written.
        g.take(|_, _, _| panic!("written twice"));
    }
}
