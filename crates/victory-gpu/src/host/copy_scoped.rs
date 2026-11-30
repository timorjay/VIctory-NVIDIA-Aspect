//! A title write among a submission's steps forgets only the copies refreshed
//! ahead that it touches (`VICTORY_COPY_SCOPED`, [`on`]).
//!
//! The copies a submission refreshes are brought up to date ahead of its steps
//! ([`super::Batch::refresh_front`], [`super::Batch::refresh_ahead`]); a
//! refresh step that falls inside what a copy was refreshed ahead over is then
//! left out ([`super::Batch::add`]). A step that writes title memory (a
//! title's buffer copy, `Step::Copy`; a copy at its place, `Step::Placed`)
//! forgot every one of them ([`super::Batch::title_written`]), so every
//! refresh behind it was gathered, asked about and flushed again (each flush a
//! wake and wait of the helper threads), for copies whose bytes it cannot have
//! changed. With the switch such a step forgets only the copies whose range
//! touches the bytes it writes `[at, at + len)`, or a 64 KiB page the title
//! shows at another address too ([`crate::inplace::other_views`]: a write
//! through one view is a write through all). Where that is not known (a page
//! shown in too many views, or more than [`MOST`] such pages) it forgets all
//! of them, as before. A step that runs our code (`Step::Run`) writes where is
//! not known, and still forgets all of them.
//!
//! Why the copies kept are right: what a kept copy holds over its range is
//! the title's bytes there as its refresh ahead read them (the flush before
//! the write waits for that refresh: [`super::Batch::flush`]), and the write
//! changed none of those bytes, so a refresh of that range behind the write
//! would copy the same bytes. Only while the submission's one asking stands
//! ([`crate::watch::once`], [`crate::watch::asking_stands`]): then what a
//! refresh finds is that asking and what our own writes told it
//! ([`crate::watch::wrote`]), and it says nothing new outside them. Otherwise
//! (the asking ended, by a step of ours or otherwise) every title write
//! forgets all of them, as before. Each write decides on its own, so the
//! switch may change between two writes of a submission: forgetting all is
//! always allowed, and forgetting the touched ones is enough.
//!
//! Port of another fork (by ubiquitarianism, GPL-3.0),
//! "a title write forgets only the copies refreshed ahead it touches"
//! (`COPY_SCOPED`): RX 6800, from a new game, the frame -2.2 ms
//! (+-1.0) median, -2.5 (+-1.2) mean, ~13 scoped forgettings a frame kept
//! ~1,600 copies. Not measured here yet. `VICTORY_TITLE_RANGE` does this
//! already for a title's buffer copy (and keeps the untouched pending
//! refreshes too): with it on, it decides for those, and this switch only for
//! copies at their place.

use super::{Batch, ByCopy, join_ranges, touches};
#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering};

/// Whether a title write at a known place forgets only the copies refreshed
/// ahead that it touches (`VICTORY_COPY_SCOPED`; on by default, `=0` off; with
/// `VICTORY_AB` naming it, on and off while the title runs, decided at each
/// write). Only while the submission's one asking stands (module text).
pub(super) fn on() -> bool {
    switched() && crate::watch::once() && crate::watch::asking_stands()
}

/// The switch alone (`VICTORY_COPY_SCOPED`).
fn switched() -> bool {
    crate::toggled!("VICTORY_COPY_SCOPED")
}

/// The most 64 KiB pages at other addresses a write may show at before it
/// forgets all the copies refreshed ahead (as another fork's `written_places`).
const MOST: usize = 256;

/// Since the last frame line: title writes that forgot only the copies they
/// touch, the copies they kept, those they forgot, and title writes that
/// forgot all of them with the switch on (the place not known).
#[cfg(feature = "diagnostics")]
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The title memory a write of `[at, at + len)` may change, in order and
/// joined: those bytes, and each 64 KiB page at another address that shows
/// one of their pages; `None` if that is not known or more than [`MOST`]
/// pages (then any).
pub(super) fn written_places(at: usize, len: usize) -> Option<Vec<(usize, usize)>> {
    let end = at.checked_add(len)?;
    let others = crate::inplace::other_views(at, end)?;
    if others.len() > MOST {
        return None;
    }
    Some(places(at, end, &others))
}

/// `[at, end)` and the whole pages at `others`, in order and joined.
fn places(at: usize, end: usize, others: &[usize]) -> Vec<(usize, usize)> {
    if others.is_empty() {
        return if at < end { vec![(at, end)] } else { Vec::new() };
    }
    let mut places = Vec::with_capacity(1 + others.len());
    join_ranges(&mut places, std::iter::once((at, end)).chain(others.iter().map(|&o| (o, o.saturating_add(crate::watch::PAGE)))));
    places
}

/// Of `ahead` (copy, its range refreshed ahead), the copies whose range
/// touches `places` (in order, joined) are forgotten; all of them if `places`
/// is `None`.
fn forget(ahead: &mut ByCopy<(usize, usize)>, places: Option<&[(usize, usize)]>) {
    match places {
        Some(places) => ahead.retain(|_, &mut (from, to)| !touches(places, from, to)),
        None => ahead.clear(),
    }
}

impl Batch {
    /// Before a step that writes title memory `[at, at + len)` and nothing
    /// else (a title's buffer copy, a copy at its place): as
    /// [`Batch::title_written`], with the copies refreshed ahead forgotten by
    /// [`Batch::forget_ahead_at`].
    pub(super) fn title_written_scoped(&mut self, at: usize, len: usize) {
        self.flush();
        self.forget_ahead_at(at, len);
        self.last_ahead = (0, 0, 0);
        self.declared_since.clear();
        self.textures.clear();
    }

    /// The copies refreshed ahead after a title write of `[at, at + len)`:
    /// with [`on`] only those it touches are forgotten, otherwise all of them
    /// (as before). (The caller lets `last_ahead` go.)
    pub(super) fn forget_ahead_at(&mut self, at: usize, len: usize) {
        // (Nothing to forget: the switch not even asked, as before.)
        if self.ahead.is_empty() {
            return;
        }
        self.forget_ahead_as(at, len, on());
    }

    /// [`Batch::forget_ahead_at`] with the switch's answer given.
    fn forget_ahead_as(&mut self, at: usize, len: usize, scoped: bool) {
        if !scoped {
            self.ahead.clear();
            return;
        }
        let places = written_places(at, len);
        #[cfg(feature = "diagnostics")]
        let before = self.ahead.len();
        forget(&mut self.ahead, places.as_deref());
        #[cfg(feature = "diagnostics")]
        {
            let kept = self.ahead.len();
            let counted = if places.is_some() { [1, kept, before - kept, 0] } else { [0, 0, 0, 1] };
            for (count, n) in COUNTS.iter().zip(counted) {
                count.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
    }
}

/// The frame line's count of [`on`]'s title writes.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [scoped, kept, forgot, all] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if scoped + all == 0.0 {
        return;
    }
    tracing::info!(
        "title writes of the steps per frame (VICTORY_COPY_SCOPED {}): {scoped:.0} forgot only the copies refreshed ahead \
         they touch ({kept:.0} copies kept, {forgot:.0} forgotten); {all:.0} forgot all of them (a page shown at too many \
         places)",
        if switched() { "on" } else { "off" }
    );
}

#[cfg(test)]
mod tests {
    use super::{Batch, ByCopy, forget, places};
    use std::collections::BTreeMap;

    const PAGE: usize = crate::watch::PAGE;

    /// Title memory of the model: two views of one section, the second
    /// showing its last two pages again (writes through either change both).
    const VIEW_A: usize = 0x10_0000_0000;
    const VIEW_B: usize = 0x20_0000_0000;
    const PAGES: usize = 4;
    const SHOWN_TWICE: usize = 2;

    /// The section's byte under `address`, if a view shows one there.
    fn backing(address: usize) -> Option<usize> {
        if (VIEW_A..VIEW_A + PAGES * PAGE).contains(&address) {
            Some(address - VIEW_A)
        } else if (VIEW_B..VIEW_B + SHOWN_TWICE * PAGE).contains(&address) {
            Some(address - VIEW_B + (PAGES - SHOWN_TWICE) * PAGE)
        } else {
            None
        }
    }

    /// The other addresses of the 64 KiB pages of `[at, end)`, as
    /// `inplace::other_views` gives them.
    fn other_views(at: usize, end: usize) -> Vec<usize> {
        let mut out = Vec::new();
        if at >= end {
            return out;
        }
        let mut page = at / PAGE * PAGE;
        while page < end {
            if let Some(byte) = backing(page) {
                let n = byte / PAGE;
                if n >= PAGES - SHOWN_TWICE {
                    let a = VIEW_A + n * PAGE;
                    let b = VIEW_B + (n - (PAGES - SHOWN_TWICE)) * PAGE;
                    out.push(if page == a { b } else { a });
                }
            }
            page += PAGE;
        }
        out
    }

    /// A copy: the title range it holds and its bytes.
    struct Held {
        from: usize,
        to: usize,
        held: Vec<u8>,
    }

    enum Step {
        /// A title write of `len` bytes of `value` at an address.
        Write(usize, usize, u8),
        /// A refresh of copy `n` over `[from, to)`.
        Refresh(usize, usize, usize),
    }

    /// The title's bytes `[from, to)` (zeros where no view shows any).
    fn read(section: &[u8], from: usize, to: usize) -> Vec<u8> {
        (from..to).map(|a| backing(a).map_or(0, |byte| section[byte])).collect()
    }

    /// The gathered refreshes done (a flush).
    fn flush(copies: &mut [Held], pending: &mut BTreeMap<usize, (usize, usize)>, section: &[u8]) {
        for (n, (from, to)) in std::mem::take(pending) {
            let c = &mut copies[n];
            let bytes = read(section, from, to);
            c.held[from - c.from..to - c.from].copy_from_slice(&bytes);
        }
    }

    /// Runs `steps` as a submission does: every copy refreshed ahead over its
    /// range, a refresh left out where its copy's range refreshed ahead
    /// still holds it, gathered otherwise and done before the next write
    /// (the flush) and at the end. Each write forgets, scoped or all. The
    /// copies' bytes at the end, and the refreshes gathered.
    fn run(copies: &[(usize, usize)], steps: &[Step], scoped: bool) -> (Vec<Vec<u8>>, usize) {
        let mut section = vec![0u8; PAGES * PAGE];
        for (i, b) in section.iter_mut().enumerate() {
            *b = (i * 7 + i / 251) as u8;
        }
        let mut copies: Vec<Held> = copies.iter().map(|&(from, to)| Held { from, to, held: read(&section, from, to) }).collect();
        let mut ahead: ByCopy<(usize, usize)> = copies.iter().enumerate().map(|(n, c)| (n, (c.from, c.to))).collect();
        let mut pending: BTreeMap<usize, (usize, usize)> = BTreeMap::new();
        let mut gathered = 0;
        for step in steps {
            match *step {
                Step::Write(at, len, value) => {
                    flush(&mut copies, &mut pending, &section);
                    let others = other_views(at, at + len);
                    if scoped {
                        forget(&mut ahead, Some(places(at, at + len, &others).as_slice()));
                    } else {
                        ahead.clear();
                    }
                    for a in at..at + len {
                        if let Some(byte) = backing(a) {
                            section[byte] = value;
                        }
                    }
                }
                Step::Refresh(n, from, to) => {
                    if ahead.get(&n).is_some_and(|&(f, t)| f <= from && to <= t) {
                        continue;
                    }
                    gathered += 1;
                    let p = pending.entry(n).or_insert((from, to));
                    *p = (p.0.min(from), p.1.max(to));
                }
            }
        }
        flush(&mut copies, &mut pending, &section);
        // The steps end with a refresh of every copy over its range: kept or
        // refreshed again, each must hold the title's bytes now.
        for c in &copies {
            assert_eq!(c.held, read(&section, c.from, c.to), "a copy kept holds what the title holds");
        }
        (copies.into_iter().map(|c| c.held).collect(), gathered)
    }

    /// `VICTORY_COPY_SCOPED`: on the same writes, the copies hold the same
    /// bytes with the switch as without it, and fewer refreshes are gathered
    /// again. Writes inside one copy, across two, at a copy's edge, through the
    /// other view of a page shown twice, and of no bytes.
    #[test]
    fn scoped_and_unscoped_copies_hold_the_same_bytes() {
        let copies = [
            (VIEW_A, VIEW_A + 4000),
            (VIEW_A + 4000, VIEW_A + 9000),
            (VIEW_A + PAGE + 100, VIEW_A + PAGE + 300),
            (VIEW_A + 2 * PAGE + 10, VIEW_A + 2 * PAGE + 50),
            (VIEW_B + PAGE + 64, VIEW_B + PAGE + 128),
            (VIEW_A + 3 * PAGE + 8, VIEW_A + 3 * PAGE + 16),
        ];
        let every = |steps: &mut Vec<Step>| {
            for (n, &(from, to)) in copies.iter().enumerate() {
                steps.push(Step::Refresh(n, from, to));
                steps.push(Step::Refresh(n, from + 1, to - 1));
            }
        };
        let mut steps = Vec::new();
        every(&mut steps);
        for (at, len, value) in [
            (VIEW_A + 100, 16, 1u8),
            (VIEW_A + 3990, 20, 2),
            (VIEW_A + 9000, 8, 3),
            (VIEW_A + PAGE + 300, 4, 4),
            (VIEW_B + 30, 8, 5),
            (VIEW_B + PAGE + 2, 2, 6),
            (VIEW_A + 3 * PAGE + 100, 8, 7),
            (VIEW_A + PAGE + 299, 0, 8),
            (VIEW_A + 3 * PAGE + 12, 1, 9),
        ] {
            steps.push(Step::Write(at, len, value));
            every(&mut steps);
        }
        // And a run of writes from a fixed sequence over the whole memory.
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        for i in 0..200 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let at = if (x & 1) == 0 { VIEW_A + (x >> 8) as usize % (PAGES * PAGE) } else { VIEW_B + (x >> 8) as usize % (SHOWN_TWICE * PAGE) };
            let len = (x >> 40) as usize % 300;
            steps.push(Step::Write(at, len, i as u8));
            let n = (x >> 20) as usize % copies.len();
            let (from, to) = copies[n];
            steps.push(Step::Refresh(n, from, to));
        }
        every(&mut steps);
        let (unscoped, all) = run(&copies, &steps, false);
        let (scoped, fewer) = run(&copies, &steps, true);
        assert_eq!(scoped, unscoped);
        assert!(fewer < all, "scoped gathers fewer refreshes ({fewer} against {all})");
    }

    /// The places of a write: its bytes, and whole pages at the other views.
    #[test]
    fn a_write_places_its_bytes_and_its_other_views() {
        assert_eq!(places(10, 20, &[]), [(10, 20)]);
        assert!(places(10, 10, &[]).is_empty());
        let p = places(VIEW_A + 3 * PAGE + 8, VIEW_A + 3 * PAGE + 16, &[VIEW_B + PAGE]);
        assert_eq!(p, [(VIEW_A + 3 * PAGE + 8, VIEW_A + 3 * PAGE + 16), (VIEW_B + PAGE, VIEW_B + 2 * PAGE)]);
        // Joined where they touch.
        assert_eq!(places(PAGE - 4, PAGE, &[PAGE]), [(PAGE - 4, 2 * PAGE)]);
    }

    /// The batch: with the switch's answer no, every copy refreshed ahead is
    /// forgotten, as before; yes, only those whose range the write touches.
    /// (No title views here: `inplace::other_views` finds none.)
    #[test]
    fn the_batch_forgets_all_or_only_what_the_write_touches() {
        let base = 0x30_0000_0000usize;
        let ranges = [(1, (base, base + 0x1000)), (2, (base + 0x1000, base + 0x2000)), (3, (base + 0x2000, base + 0x3000))];
        let fill = |batch: &mut Batch| {
            batch.ahead.clear();
            batch.ahead.extend(ranges);
        };
        let kept = |batch: &Batch| {
            let mut keys: Vec<usize> = batch.ahead.keys().copied().collect();
            keys.sort_unstable();
            keys
        };
        let mut batch = Batch::default();
        fill(&mut batch);
        batch.forget_ahead_as(base + 0x1800, 0x10, false);
        assert!(batch.ahead.is_empty());
        // Inside the second: the first and third kept.
        fill(&mut batch);
        batch.forget_ahead_as(base + 0x1800, 0x10, true);
        assert_eq!(kept(&batch), [1, 3]);
        // Ending where the first begins, beginning where the third ends:
        // nothing touched.
        fill(&mut batch);
        batch.forget_ahead_as(base - 0x10, 0x10, true);
        batch.forget_ahead_as(base + 0x3000, 0x10, true);
        assert_eq!(kept(&batch), [1, 2, 3]);
        // Across the line of the first and second; of no bytes.
        batch.forget_ahead_as(base + 0xfff, 2, true);
        batch.forget_ahead_as(base + 0x2800, 0, true);
        assert_eq!(kept(&batch), [3]);
        // The whole of `title_written_scoped`: the textures due again and the
        // look-up of `ahead` let go, as `title_written`; of the copies, all
        // forgotten or (with an asking of another test standing) the touched.
        fill(&mut batch);
        batch.last_ahead = (1, base, base + 0x1000);
        batch.textures.insert(7, (base, base + 0x10));
        batch.title_written_scoped(base + 0x1800, 0x10);
        assert!(batch.ahead.is_empty() || kept(&batch) == [1, 3]);
        assert_eq!(batch.last_ahead, (0, 0, 0));
        assert!(batch.textures.is_empty());
    }

    /// A page the title shows at two addresses, written through one, forgets
    /// a copy refreshed ahead at the other (`inplace::other_views`).
    #[test]
    fn a_write_forgets_copies_of_its_pages_at_another_view() {
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE};
        const LEN: usize = 2 * PAGE;
        // SAFETY: a section of our own, shown twice (never given back).
        let (one, two) = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, LEN as u32, std::ptr::null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, LEN).Value as usize;
            assert!(one != 0 && two != 0);
            crate::title_memory_section(section as usize, LEN as u64, true);
            for at in [one, two] {
                crate::title_memory_remapped(at, LEN);
                crate::title_memory_view(at, LEN, section as usize, 0);
            }
            (one, two)
        };
        let places = super::written_places(one + PAGE + 8, 8).expect("two views only");
        assert!(super::touches(&places, two + PAGE, two + PAGE + 1), "the page at the other view");
        assert!(!super::touches(&places, two, two + PAGE), "not the other page there");
        let mut batch = Batch::default();
        batch.ahead.insert(1, (two + PAGE + 4000, two + PAGE + 5000));
        batch.ahead.insert(2, (two, two + 100));
        batch.forget_ahead_as(one + PAGE + 8, 8, true);
        assert_eq!(batch.ahead.keys().copied().collect::<Vec<_>>(), [2]);
    }
}
