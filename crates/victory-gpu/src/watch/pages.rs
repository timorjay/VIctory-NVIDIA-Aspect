//! Guards by the 4 KiB page (`VICTORY_GUARD_PAGES=1`; off by default; with
//! `VICTORY_AB` naming it, on and off while the title runs).
//!
//! Ported from SandBar-developer (GPL-3.0 as this repository), adapted to
//! this tree's faults without the guards' lock ([`OPENING`]), its wider opens
//! ([`SHUT`]) and its stripes (`super::stripes`).
//!
//! A write fault knows the address written, but opened the whole 64 KiB
//! block: writes to its other fifteen pages went unseen until the block was
//! guarded again, and the refresh that took it copied all of it. Upstream, of
//! 38 MB a frame copied again for guarded blocks, 11 MB lay on 4 KiB pages
//! that had changed (RTX 3080, Series S profile). The kernel's askings name
//! the 4 KiB parts written already (`VICTORY_PAGE_PARTS`, on), and the
//! refresh copies those (`crate::shadow`'s `by_parts`); the guards named
//! whole blocks. Here the frame's chain of waits runs through the
//! submission's refreshes on the title's thread: fewer bytes refreshed is a
//! direct cut.
//!
//! With the switch a fault on a guarded block opens only the page it wrote
//! ([`open`]); the block stays guarded for its other pages, a write to one of
//! those faults and opens that one too, and the asking that takes the block
//! tells the journal those pages alone and guards them again ([`close`],
//! from `super::guard_blocks`).
//!
//! Not so for a block whose page is guarded together with its other views
//! ([`ALIASED`]), one a fault is opening whole ([`OPENING`]), or another view
//! of such a block's page ([`TOLD`]): those go the whole way, as before. A
//! block of which more than [`MOST`] pages are opened between two askings is
//! opened whole: the title is filling it, and a fault a page would cost more
//! than the copy. Pages opened less than `VICTORY_GUARD_REST` ago are left
//! open and told at each asking meanwhile, as a block that rests
//! (`VICTORY_GUARD_HOT` is not looked at for them).
//!
//! Why no write is missed: a page of a guarded block is made writable only by
//! [`open`], which notes it in the block's entry ([`OPEN`]), sets the block's
//! [`PARTLY`] bit and clears its [`PUBLISHED`] one before the change; an
//! asking makes the pages of an entry read-only and then takes the entry and
//! the bit, in one hold of the entry's lock ([`close`]). So while a block is
//! guarded every page of it that is writable is in its entry, and the asking
//! that finds the entry tells those pages as written; a write to any other
//! page faults. Whoever relies on the guards' notes of a block (clean,
//! protected) looks at `PARTLY` too: the asking (which tells the pages, or
//! the block whole), who notes it published ([`super::publish_one`]), who
//! answers by the bits ([`super::published`]), and a guard that counts the
//! block read-only for another view of its page ([`super::alias_ahead`],
//! which counts it not so). A fault that opens a block whole without the
//! guards' lock ([`super::open_unlocked`], and its wider opens) sets
//! `OPENING`'s bit and then looks at `PARTLY`'s, and goes the locked way if it
//! is set; [`open`] sets `PARTLY`'s and then looks at `OPENING`'s: of the two
//! one sees the other, so no block is opened whole beside an entry the
//! guards' lock does not see (the locked way lets the entry go,
//! [`forget`]). The same between `ALIASED`'s bit and `PARTLY`'s. Whatever
//! opens a block whole under the lock, or forgets it, lets the entry go
//! after its `PROTECTED` bit is cleared ([`forget`]); the block is told
//! whole then anyway.
//!
//! What it costs: a fault and a change of protection for each page first
//! written between two askings (up to [`MOST`]), where the block had one; and
//! at the asking a change back for each run of them. How to measure: the
//! page line (faults by the page, blocks opened whole, pages told and the
//! bytes a refresh took again of guarded blocks, and of those the bytes on
//! pages written) beside the write faults' line, "copies ... MB" of the
//! frame line and the submitting thread's refreshes.

use super::*;

/// Whether a write fault on a guarded block opens only the 4 KiB page it
/// wrote (`VICTORY_GUARD_PAGES`). Tests choose per thread ([`ON_IN_TEST`];
/// the switch unless set).
pub(super) fn on() -> bool {
    #[cfg(test)]
    {
        ON_IN_TEST.get().unwrap_or_else(switch)
    }
    #[cfg(not(test))]
    {
        switch()
    }
}

/// [`on`]'s switch.
fn switch() -> bool {
    crate::asked!("VICTORY_GUARD_PAGES")
}

#[cfg(test)]
thread_local! {
    /// [`on`], for this thread's faults: `None` follows the switch.
    pub(super) static ON_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Pages of one block opened by faults between two askings past which the
/// block is opened whole.
const MOST: u32 = 8;

/// The blocks with pages opened by write faults ([`open`]) that no asking
/// has guarded again since. Set and cleared together with the block's entry
/// in [`OPEN`], with its lock held (set ahead of the entry, by the fault).
/// Such a block is guarded in the guards' notes (and [`PROTECTED`]) for its
/// other pages, and may be noted clean; it is not so for the pages in its
/// entry, so who relies on those notes looks at this bit too.
pub(super) static PARTLY: Bits = Bits::new();

/// The pages of a block opened by write faults, a bit each ([`WHOLE`]: opened
/// whole past [`MOST`]), and when the last of them was.
type Open = std::collections::HashMap<usize, (u16, std::time::Instant), std::hash::BuildHasherDefault<PageHash>>;

/// The entries, in shards by block number, each behind a lock of its own, so
/// that faults on blocks apart do not wait for each other. A fault and the
/// asking that guards the pages again change an entry, and the pages'
/// protection with it, only with its shard's lock held. Taken under the
/// guards (by an asking, or whoever forgets an entry) or alone (a fault); no
/// lock is taken under one.
static OPEN: [Mutex<Open>; 64] = [const { Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())) }; 64];

fn entries(block: usize) -> std::sync::MutexGuard<'static, Open> {
    OPEN[block % OPEN.len()].lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens for a write fault at `at` the 4 KiB page of the guarded block it
/// lies in ([`on`]), noted in the block's entry before it is writable;
/// whether it is writable now. `false`: nothing was changed, and the fault
/// goes the block's way, as before (the block is guarded no more, is being
/// opened whole, its page is guarded together with other views, or the
/// protection could not be changed). Takes no lock but the entry's: it is
/// called from the fault handler, on a thread that may hold any of ours.
pub(super) fn open(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let block = at / BLOCK;
    let bit = 1u16 << (at % BLOCK / KERNEL_PAGE);
    let mut entries = entries(block);
    // (Looked at again with the lock held: one guarded no more goes the
    // block's way, which finds it so.)
    if !PROTECTED.any(block, block + 1) {
        return false;
    }
    let had = entries.get(&block).copied();
    // Before the looks below: of this and a fault that opens the block whole
    // without the guards' lock (`OPENING`'s bit, then this one), or a guard
    // that counts the block read-only for another view (`ALIASED`'s bit,
    // then this one), one sees the other.
    PARTLY.set(block);
    if OPENING.any(block, block + 1) || TOLD.any(block, block + 1) || ALIASED.any(block, block + 1) {
        if had.is_none() {
            PARTLY.clear(block);
        }
        #[cfg(feature = "diagnostics")]
        count(WHOLE_WAY, 1);
        return false;
    }
    let mask = had.map_or(0, |(mask, _)| mask) | bit;
    let whole = mask.count_ones() > MOST;
    let mask = if whole { WHOLE } else { mask };
    entries.insert(block, (mask, std::time::Instant::now()));
    // Told as written before the page can be.
    PUBLISHED.clear(block);
    let (from, len) = if whole { (block * BLOCK, BLOCK) } else { (at / KERNEL_PAGE * KERNEL_PAGE, KERNEL_PAGE) };
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let mut old = 0;
    // SAFETY: a page (or all) of a block we made read-only; only its
    // protection changes.
    let mut done = unsafe { VirtualProtect(from as *const _, len, PAGE_READWRITE, &mut old) } != 0;
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // Not what we left there (as in `unguard`): other memory's, which
        // keeps its protection.
        // SAFETY: as above.
        unsafe { VirtualProtect(from as *const _, len, old, &mut old) };
        done = false;
    }
    #[cfg(feature = "diagnostics")]
    tally(8, started.elapsed().as_nanos() as u64);
    if !done {
        // Nothing made writable: the entry as it was.
        match had {
            Some(entry) => {
                entries.insert(block, entry);
            }
            None => {
                entries.remove(&block);
                PARTLY.clear(block);
            }
        }
        return false;
    }
    #[cfg(feature = "diagnostics")]
    count(if whole { OPENED_WHOLE } else { OPENED_ONE }, 1);
    #[cfg(test)]
    OPENED_IN_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// [`open`]'s openings, for tests that must know the page's way was taken.
#[cfg(test)]
pub(super) static OPENED_IN_TEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The pages of guarded `block` that write faults opened ([`open`]), a bit
/// each: guarded again and let go, unless the last of them was opened less
/// than `rest` ago (then left open, and told again at the next asking). With
/// them, whether pages of it are left writable (resting, or a change that
/// failed, which the next asking makes again). `(0, false)`: none. With the
/// guards held for the block (alone, or its stripe), of a block they hold
/// guarded.
fn close(block: usize, rest: std::time::Duration) -> (u16, bool) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let mut entries = entries(block);
    let Some(&(mask, at)) = entries.get(&block) else {
        // (Its bit goes with the entry, under this lock: none is left.)
        PARTLY.clear(block);
        return (0, false);
    };
    if at.elapsed() < rest {
        return (mask, true);
    }
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let mut done = true;
    for (first, past) in runs(mask) {
        let (from, len) = (block * BLOCK + first * KERNEL_PAGE, (past - first) * KERNEL_PAGE);
        let mut old = 0;
        // SAFETY: pages of a block we guard; only their protection changes.
        let set = unsafe { VirtualProtect(from as *const _, len, PAGE_READONLY, &mut old) } != 0;
        let ours = matches!(old, PAGE_READONLY | PAGE_READWRITE);
        if set && !ours {
            // Not ours (as in `protect_here`): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect(from as *const _, len, old, &mut old) };
        }
        done &= set && ours;
        #[cfg(feature = "diagnostics")]
        count(CLOSES, 1);
    }
    #[cfg(feature = "diagnostics")]
    tally(8, started.elapsed().as_nanos() as u64);
    // Left as they are if one could not be guarded: told again at the next
    // asking, which tries again.
    if done {
        entries.remove(&block);
        PARTLY.clear(block);
    }
    (mask, !done)
}

/// What an asking does with a block of its range that has its [`PARTLY`]
/// bit ([`asked`]).
pub(super) enum Asked {
    /// Told as written by these parts alone (a bit each 4 KiB), and nothing
    /// else is done with it.
    Parts(u16),
    /// Told as written whole, and left as it is: pages of it are writable
    /// still, so it is not covered for another view of its page nor noted
    /// clean (its `BESIDE` bit is taken).
    Whole,
    /// As any other block (its pages guarded again, or its notes let go for
    /// one guarded no more).
    AsAny,
}

/// An asking found `block`'s [`PARTLY`] bit, with the guards held for it (`g`,
/// alone or its stripe; a run before it is guarded already) and blocks that
/// rest for `rest`. Of a block they hold guarded, its other pages are
/// read-only, so the pages in its entry are what was written: those are
/// told, and guarded again unless they rest ([`close`]), if the block is
/// clean and nothing was put in beside its guard (else it is told whole). Of
/// one guarded no more, the notes are let go.
pub(super) fn asked(g: &Guards, block: usize, rest: std::time::Duration) -> Asked {
    if !g.protected.contains(block) {
        forget(block);
        return Asked::AsAny;
    }
    let (mask, open) = close(block, rest);
    if mask != 0 && g.clean.contains(block) && !BESIDE.any(block, block + 1) {
        #[cfg(feature = "diagnostics")]
        {
            count(TOLD_BLOCKS, 1);
            count(TOLD_PAGES, u64::from(mask.count_ones()));
        }
        return Asked::Parts(mask);
    }
    if open {
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        return Asked::Whole;
    }
    Asked::AsAny
}

/// `block` is guarded no more (opened whole, unmapped), its [`PROTECTED`] bit
/// cleared: what faults noted of its pages ([`open`]) is let go; it is told
/// whole at the next asking, as any block opened so. (A fault that looked at
/// that bit just before it was cleared may still note a page, after this:
/// the bit it leaves is let go by the next asking that finds it, or by a
/// guard of another view, which find the block not guarded, and is only
/// ever a block told as written once more.)
pub(super) fn forget(block: usize) {
    if PARTLY.any(block, block + 1) {
        entries(block).remove(&block);
        PARTLY.clear(block);
    }
}

/// The runs of `parts` (a bit each 4 KiB of a block), in address order:
/// first and past the last.
fn runs(parts: u16) -> impl Iterator<Item = (usize, usize)> {
    // (Widened, so that a run that ends at the last part clears as any.)
    let mut left = u32::from(parts);
    std::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        let first = left.trailing_zeros();
        let end = first + (left >> first).trailing_ones();
        left &= u32::MAX << end;
        Some((first as usize, end as usize))
    })
}

/// Diagnostics, since the last line ([`line`]): write faults that opened one
/// page, blocks opened whole by them past [`MOST`] pages, faults on guarded
/// blocks that went the block's way with the switch on; blocks askings told
/// by their pages and the pages; changes making such pages read-only again;
/// bytes refreshes took again of guarded blocks, and of those the bytes on
/// the 4 KiB parts the journal has as written ([`taken`]).
#[cfg(feature = "diagnostics")]
static COUNTS: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

#[cfg(feature = "diagnostics")]
const OPENED_ONE: usize = 0;
#[cfg(feature = "diagnostics")]
const OPENED_WHOLE: usize = 1;
#[cfg(feature = "diagnostics")]
const WHOLE_WAY: usize = 2;
#[cfg(feature = "diagnostics")]
const TOLD_BLOCKS: usize = 3;
#[cfg(feature = "diagnostics")]
const TOLD_PAGES: usize = 4;
#[cfg(feature = "diagnostics")]
const CLOSES: usize = 5;
#[cfg(feature = "diagnostics")]
const TAKEN: usize = 6;
#[cfg(feature = "diagnostics")]
const ON_PARTS: usize = 7;

#[cfg(feature = "diagnostics")]
fn count(what: usize, n: u64) {
    COUNTS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// A refresh of `[from, to)` of a copy of guarded memory takes again the
/// pages `pages` (page number, the asking it took it at), of each the parts
/// `parts` the journal has as written since: their bytes in the range, and
/// of those the bytes on those parts (what it copies). With the switch off a
/// guarded block's parts are all of it, and the two are the same.
#[cfg(feature = "diagnostics")]
pub(super) fn taken(pages: &[(usize, u64)], parts: &[u16], from: usize, to: usize) {
    let (mut whole, mut on_parts) = (0u64, 0u64);
    for (&(page, _), &mask) in pages.iter().zip(parts) {
        let (a, b) = ((page * BLOCK).max(from), ((page + 1) * BLOCK).min(to));
        if a >= b {
            continue;
        }
        whole += (b - a) as u64;
        for (first, past) in runs(mask) {
            let (c, d) = ((page * BLOCK + first * KERNEL_PAGE).max(a), (page * BLOCK + past * KERNEL_PAGE).min(b));
            if c < d {
                on_parts += (d - c) as u64;
            }
        }
    }
    count(TAKEN, whole);
    count(ON_PARTS, on_parts);
}

/// The page line, per frame: while the switch is on, or named by
/// `VICTORY_AB` (then in its phases off too: the bytes taken again are
/// counted either way, and with the switch off they are the comparison), or
/// pages were opened or told since.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let n: [f64; 8] = std::array::from_fn(|i| COUNTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    if !on() && crate::ab::bit("VICTORY_GUARD_PAGES").is_none() && n[..TAKEN].iter().all(|&n| n == 0.0) {
        return;
    }
    let mb = |bytes: f64| bytes / f64::from(1 << 20);
    tracing::info!(
        "guards by the 4 KiB page per frame (VICTORY_GUARD_PAGES is {}): {:.0} write faults opened one page, {:.1} blocks opened \
         whole past {MOST} pages, {:.1} faults went the block's way (being opened, or shown elsewhere too); askings told {:.0} \
         blocks by their pages, {:.0} pages ({:.2} MB of {:.2} MB the blocks hold), {:.0} changes back to read-only; refreshes \
         took again {:.2} MB of guarded blocks, {:.2} MB of it on 4 KiB pages written (the same with the switch off)",
        if on() { "on" } else { "off" },
        n[OPENED_ONE],
        n[OPENED_WHOLE],
        n[WHOLE_WAY],
        n[TOLD_BLOCKS],
        n[TOLD_PAGES],
        mb(n[TOLD_PAGES] * KERNEL_PAGE as f64),
        mb(n[TOLD_BLOCKS] * BLOCK as f64),
        n[CLOSES],
        mb(n[TAKEN]),
        mb(n[ON_PARTS]),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering::Relaxed;

    /// The runs of a block's parts, in order, each once.
    #[test]
    fn runs_are_the_parts_in_order() {
        assert_eq!(runs(0).collect::<Vec<_>>(), Vec::new());
        assert_eq!(runs(1).collect::<Vec<_>>(), vec![(0, 1)]);
        assert_eq!(runs(0b1011_0000_0000_0110).collect::<Vec<_>>(), vec![(1, 3), (12, 14), (15, 16)]);
        assert_eq!(runs(WHOLE).collect::<Vec<_>>(), vec![(0, 16)]);
    }

    /// A pagefile section of `bytes` mapped once (no other view of its
    /// pages), as the runtime maps title memory, and guarded whole by a
    /// first asking; the section and the view.
    fn one_view_guarded(bytes: usize) -> (usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
        let (section, view) = {
            let _changing = title_memory_remapping();
            // SAFETY: a fresh pagefile section, mapped once; `drop_view` lets
            // both go.
            let (section, view) = unsafe {
                let section = CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, bytes as u32, std::ptr::null());
                assert!(!section.is_null());
                (section as usize, MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize)
            };
            assert_ne!(view, 0);
            title_memory_remapped(view, bytes);
            crate::inplace::title_memory_view(view, bytes, section, 0);
            (section, view)
        };
        let all: Vec<(usize, u16)> = (view / BLOCK..(view + bytes) / BLOCK).map(|block| (block, WHOLE)).collect();
        assert_eq!(guard_parts(view, view + bytes), Some(all));
        assert_eq!(guard_parts(view, view + bytes), Some(Vec::new()), "nothing written yet");
        (section, view)
    }

    /// The view of [`one_view_guarded`] unmapped and its section closed; the
    /// guards are told first.
    fn drop_view(section: usize, view: usize, bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        title_memory_remapped(view, bytes);
        // SAFETY: the view mapped by `one_view_guarded`, and its section's
        // last reference.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ });
            CloseHandle(section as *mut std::ffi::c_void);
        }
    }

    /// A write to one 4 KiB page of a guarded block opens that page alone,
    /// and the next asking tells that page and guards it again; pages of two
    /// blocks, each block with its own. A page written again after the
    /// asking that guarded it faults and is told again.
    #[test]
    fn a_guard_fault_opens_and_tells_the_page_written() {
        ON_IN_TEST.set(Some(true));
        const SIZE: usize = 2 * BLOCK;
        let (section, view) = one_view_guarded(SIZE);
        let (first, second) = (view / BLOCK, view / BLOCK + 1);
        let at = |block: usize, page: usize| block * BLOCK + page * KERNEL_PAGE;
        let opened = OPENED_IN_TEST.load(Relaxed);
        // SAFETY (all): pages of our view, opened by the handler.
        unsafe { ((at(second, 3) + 8) as *mut u64).write_volatile(1) };
        assert!(OPENED_IN_TEST.load(Relaxed) > opened, "the page's way");
        assert!(writable(at(second, 3)), "the page written");
        assert!(!writable(at(second, 2)) && !writable(at(second, 4)) && !writable(at(first, 3)), "nothing else");
        assert!(!published(view, view + SIZE));
        assert_eq!(guard_parts(view, view + SIZE), Some(vec![(second, 1 << 3)]));
        assert!(!writable(at(second, 3)), "guarded again");
        assert_eq!(guard_parts(view, view + SIZE), Some(Vec::new()));
        unsafe { (at(first, 0) as *mut u8).write_volatile(1) };
        unsafe { ((at(first, 15) + 4095) as *mut u8).write_volatile(1) };
        unsafe { (at(second, 7) as *mut u8).write_volatile(1) };
        unsafe { (at(first, 0) as *mut u8).write_volatile(2) };
        assert_eq!(guard_parts(view, view + SIZE), Some(vec![(first, 1 | 1 << 15), (second, 1 << 7)]));
        assert!(!writable(at(first, 0)) && !writable(at(first, 15)) && !writable(at(second, 7)));
        assert_eq!(guard_parts(view, view + SIZE), Some(Vec::new()));
        unsafe { (at(first, 0) as *mut u8).write_volatile(3) };
        assert_eq!(guard_parts(view, view + SIZE), Some(vec![(first, 1)]), "written again after the asking");
        // SAFETY: as above.
        assert_eq!(unsafe { (at(first, 0) as *const u8).read_volatile() }, 3);
        ON_IN_TEST.set(None);
        drop_view(section, view, SIZE);
    }

    /// Pages that rest stay open and are told at each asking; one written
    /// meanwhile is told with them. Past [`MOST`] pages the block is opened
    /// whole and told whole. A write of ours opens it whole under the lock:
    /// what faults noted goes, and it is told whole.
    #[test]
    fn pages_rest_and_a_filled_block_is_opened_whole() {
        ON_IN_TEST.set(Some(true));
        let (section, view) = one_view_guarded(BLOCK);
        let block = view / BLOCK;
        let at = |page: usize| view + page * KERNEL_PAGE;
        // SAFETY (all): pages of our view, opened by the handler.
        let write = |page: usize, value: u64| unsafe { ((at(page) + 16) as *mut u64).write_volatile(value) };
        REST_IN_TEST.set(std::time::Duration::from_secs(3600));
        write(5, 5);
        for _ in 0..2 {
            assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 5)]));
            assert!(writable(at(5)) && !writable(at(6)));
        }
        write(6, 6);
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 5 | 1 << 6)]));
        REST_IN_TEST.set(std::time::Duration::ZERO);
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 5 | 1 << 6)]));
        assert!(!writable(at(5)) && !writable(at(6)));
        assert_eq!(guard_parts(view, view + BLOCK), Some(Vec::new()));
        for page in 0..=MOST as usize {
            write(page, page as u64);
        }
        assert!((0..PARTS).all(|page| writable(at(page))), "opened whole");
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, WHOLE)]));
        assert!((0..PARTS).all(|page| !writable(at(page))));
        assert_eq!(guard_parts(view, view + BLOCK), Some(Vec::new()));
        write(1, 1);
        writing(at(12), 8);
        assert!(writable(at(12)) && !PARTLY.any(block, block + 1), "opened whole, the pages let go");
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, WHOLE)]));
        assert_eq!(guard_parts(view, view + BLOCK), Some(Vec::new()));
        ON_IN_TEST.set(None);
        drop_view(section, view, BLOCK);
    }

    /// The same with the guards taken by stripe (`VICTORY_GUARD_SHARDS`),
    /// and the switch turned off while pages are open: the next fault opens
    /// the block whole the locked way, and it is told whole.
    #[test]
    fn by_stripe_and_switched_off_no_page_is_lost() {
        ON_IN_TEST.set(Some(true));
        stripes::ON_IN_TEST.set(Some(true));
        const SIZE: usize = 2 * BLOCK;
        let (section, view) = one_view_guarded(SIZE);
        let second = view / BLOCK + 1;
        let at = |page: usize| second * BLOCK + page * KERNEL_PAGE;
        // SAFETY (all): pages of our view, opened by the handler.
        unsafe { (at(9) as *mut u8).write_volatile(1) };
        assert_eq!(guard_parts(view, view + SIZE), Some(vec![(second, 1 << 9)]));
        assert!(!writable(at(9)));
        unsafe { (at(2) as *mut u8).write_volatile(1) };
        ON_IN_TEST.set(Some(false));
        unsafe { (at(4) as *mut u8).write_volatile(1) };
        assert!(writable(at(6)) && !PARTLY.any(second, second + 1), "opened whole, the pages let go");
        assert_eq!(guard_parts(view, view + SIZE), Some(vec![(second, WHOLE)]));
        assert_eq!(guard_parts(view, view + SIZE), Some(Vec::new()));
        stripes::ON_IN_TEST.set(None);
        ON_IN_TEST.set(None);
        drop_view(section, view, SIZE);
    }
}
