//! Cheaper refresh checks: whether a host copy's refresh would copy nothing,
//! told without the copy's and the journal's locks where that is known
//! (research 2026-11-28, `docs/cpu-research.md`; reports 07, 15 and 17).
//!
//! - Write stamps ([`stamps_armed`], `VICTORY_REFRESH_STAMPS`): every note of
//!   the write watch's journal counts a page up ([`noted`]); a copy keeps the
//!   range a look last found up to date, with the count it was found at
//!   ([`Stamp`]). A refresh inside that range whose pages no note came for
//!   since, of memory the journal is whole for now, copies nothing.
//! - Batched looks ([`batched`], `VICTORY_NOTHING_NEW_BATCH`): up to 32
//!   copies looked at under one read of the journal.
//!
//! The counters of these and of the other refresh switches of the same
//! round (`VICTORY_TITLE_RANGE`, `VICTORY_DECLARE_ACROSS_LISTS`,
//! `VICTORY_BATCH_DECLARED`, `VICTORY_SEND_COPIED_FIND`) are printed in one
//! line of their own ([`line`]).

use std::sync::atomic::{AtomicU64, Ordering};

/// Whether copies keep write stamps and the journal's notes count pages up
/// (`VICTORY_REFRESH_STAMPS=1` or `=check`, or named by `VICTORY_AB`; off by
/// default). Read once: a stamp holds only while every note is counted, so
/// the counting cannot stop while the title runs. Whether refreshes are left
/// out by their stamps is [`stamps_skip`], which `VICTORY_AB` flips.
pub(crate) fn stamps_armed() -> bool {
    #[cfg(test)]
    if FORCED.load(Ordering::Relaxed) {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        let named = crate::ab::bit("VICTORY_REFRESH_STAMPS").is_some();
        #[cfg(not(feature = "diagnostics"))]
        let named = false;
        named || std::env::var_os("VICTORY_REFRESH_STAMPS").is_some_and(|v| v != "0")
    })
}

/// Tests that need the stamps whatever the environment says.
#[cfg(test)]
pub(crate) static FORCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VICTORY_REFRESH_STAMPS=check`: every look ([`crate::shadow::Shadow::nothing_new`])
/// asks the stamp and the journal both, goes by the journal, and counts the
/// looks where the stamp said "nothing new" and the journal did not. No
/// refresh is left out by a stamp. Read once.
pub(crate) fn stamps_checking() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REFRESH_STAMPS").is_some_and(|v| v == "check"))
}

/// Whether refreshes that their copies' stamps say are fresh are left out
/// now, with no lock taken (`VICTORY_REFRESH_STAMPS=1`; off by default; in the
/// phases of `VICTORY_AB` that have it on).
///
/// Port of the idea of Biskwit/VIctory-reloaded `VICTORY_REFRESH_STAMPS` ("of
/// some 10,500 refreshes a frame about 9,000 copied nothing; 36.9 -> 36.4 and
/// 38.1 -> 37.6 ms a frame over 2 launches; a check compared about 1.7
/// million skipped refreshes with title memory and none differed"), with the
/// counters of fpPS4's `vm_track` (red-prig/fpPS4 `sys/vm/vm_tracking_map.pas`)
/// instead of Biskwit's index of copies by page: a note counts its page up in
/// a table of counters, and a copy compares those of its pages with the one
/// it was found up to date at. A refresh is left out exactly where
/// [`crate::shadow::Shadow::nothing_new`] would say "nothing new" at the
/// moment the stamp was asked:
/// - the stamp's range holds the refresh's, and was found with nothing new
///   (the journal had no write the copy had not taken) after every note
///   counted up to its count, under the journal's lock;
/// - no page of the refresh was counted up since. Every write the journal
///   learns (the kernel's answers, the guards', our own writes of title memory
///   [`crate::watch::wrote`], shaders' writes put in beside a guard) is a
///   note, and every note is counted, before it is in. A copy's notes of what
///   it took only grow;
/// - the journal is whole for the refresh's range now, asked as the look asks
///   it ([`crate::watch::held_now`]): the submission's standing asking holds
///   it, or its blocks are known by their bits. Asked first, then the
///   counters, so the answer is the look's at that moment;
/// - nothing shaders write lies in the range (`pending_any` down).
///
/// What could make a look say "something new" with no note: a copy's
/// "taken whole" range replaced by another (`Shadow::ranged`, two kept). The
/// copy holds the bytes all the same (nothing wrote them since), so the stamp
/// leaving it out is no stale copy; `=check` counts such looks as differing.
/// To check in the title: `=check` (the line's "differing" count), then `=1`
/// with `VICTORY_REFRESH_CHECK=1`.
pub(crate) fn stamps_skip() -> bool {
    if !stamps_armed() || stamps_checking() {
        return false;
    }
    #[cfg(test)]
    if FORCED.load(Ordering::Relaxed) {
        return true;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_REFRESH_STAMPS") {
        return on;
    }
    true
}

/// Whether up to 32 copies' looks are made under one read of the journal,
/// and a look at a one-page range is a look-up (`VICTORY_NOTHING_NEW_BATCH=1`;
/// off by default; also by `VICTORY_AB`). With it `Batch::add` remembers the
/// last copy it was given (most come several times on end), and a flush
/// gathers no ranges to ask about while the submission's asking stands.
///
/// Ports of trustno1-coder/VIctory-NVIDIA pull requests 1373 (qlfu: "batch
/// nothing_new refresh checks under one JournalRead lock"; Ryzen 7 5700X, RTX
/// 4070 Ti, 1440p: submitting thread 52.45 -> 50.16 ms a frame, mean fps
/// 18.54 -> 19.17) and 1278 (qlfu: single-page look-up, one-entry caches in
/// `Batch::add`, no gathering while the asking stands; with its single-pass
/// asking, not ported here: preparing 46.95 -> 41.75 ms, median fps 15.65 ->
/// 17.75). A batch says "nothing new" only where the look one by one would;
/// it may say "look" where that would not (pages taken at different askings),
/// and the copy is then looked at one by one.
pub(crate) fn batched() -> bool {
    crate::asked!("VICTORY_NOTHING_NEW_BATCH")
}

/// Pages of 64 KiB counted by their number modulo this: two that share a
/// counter count each other's notes too, which only says "something new"
/// more often.
const PAGES: usize = 1 << 16;
/// Pages to a region (2 MiB): its counter is the highest of its pages', so a
/// range of quiet regions is told so in a load per region.
const REGION: usize = 32;
const REGIONS: usize = 1 << 12;

/// The count of notes so far ([`noted`]).
static NOTES: AtomicU64 = AtomicU64::new(0);
/// Per page (modulo [`PAGES`]), the count at its last note.
static BY_PAGE: [AtomicU64; PAGES] = [const { AtomicU64::new(0) }; PAGES];
/// Per region (modulo [`REGIONS`]), the count at its last note.
static BY_REGION: [AtomicU64; REGIONS] = [const { AtomicU64::new(0) }; REGIONS];

/// The journal notes a write of `page` (64 KiB): called under its write
/// lock, before the note is in. Nothing without [`stamps_armed`].
pub(crate) fn noted(page: usize) {
    if !stamps_armed() {
        return;
    }
    let n = NOTES.fetch_add(1, Ordering::SeqCst) + 1;
    BY_PAGE[page % PAGES].fetch_max(n, Ordering::SeqCst);
    BY_REGION[page / REGION % REGIONS].fetch_max(n, Ordering::SeqCst);
}

/// The count of notes now: taken before the journal is read for a look whose
/// "nothing new" is to stamp the copy. A note counted later has a higher
/// count; one counted earlier is in the journal the look reads.
pub(crate) fn notes() -> u64 {
    NOTES.load(Ordering::SeqCst)
}

/// Whether no page of `[first, last)` (64 KiB page numbers) was noted after
/// count `since`.
pub(crate) fn quiet(first: usize, last: usize, since: u64) -> bool {
    let mut page = first;
    while page < last {
        let region = page / REGION;
        let past = ((region + 1) * REGION).min(last);
        if BY_REGION[region % REGIONS].load(Ordering::SeqCst) > since
            && (page..past).any(|p| BY_PAGE[p % PAGES].load(Ordering::SeqCst) > since)
        {
            return false;
        }
        page = past;
    }
    true
}

/// The most bytes a stamp holds: bigger ranges (the title's 174 MB heap) are
/// written somewhere nearly always, and their pages are many to look at.
pub(crate) const STAMP_MOST: usize = 64 << 20;

/// What of a host copy (offsets `[from, to)`) a look found with nothing new,
/// and the count of notes it was found at ([`notes`]): packed `from << 32 |
/// to`, 0 for none. Written by one thread at a time (a writer marks it
/// [`Stamp::BUSY`] first, puts the count in, then the range), read by any
/// with no lock: a reader takes the range, the count, and the range again,
/// and trusts them only if the range did not change. (A writer that put the
/// same range back put a count that holds for it.)
#[derive(Default)]
pub(crate) struct Stamp {
    word: AtomicU64,
    at: AtomicU64,
}

impl Stamp {
    const BUSY: u64 = u64::MAX;

    fn pack(from: usize, to: usize) -> u64 {
        (from as u64) << 32 | to as u64
    }

    fn unpack(word: u64) -> (usize, usize) {
        ((word >> 32) as usize, (word & 0xffff_ffff) as usize)
    }

    /// The range and its count, if there is one.
    pub(crate) fn get(&self) -> Option<(usize, usize, u64)> {
        let word = self.word.load(Ordering::SeqCst);
        if word == 0 || word == Stamp::BUSY {
            return None;
        }
        let at = self.at.load(Ordering::SeqCst);
        if self.word.load(Ordering::SeqCst) != word {
            return None;
        }
        let (from, to) = Stamp::unpack(word);
        Some((from, to, at))
    }

    /// Whether offsets `[from, to)` lie in the stamp and no page of them was
    /// noted since it was made. `base`: the title address of offset 0.
    pub(crate) fn holds(&self, base: usize, from: usize, to: usize) -> bool {
        let Some((f, t, at)) = self.get() else {
            return false;
        };
        let page = crate::watch::PAGE;
        f <= from && to <= t && quiet((base + from) / page, (base + to).div_ceil(page), at)
    }

    /// A look found offsets `[from, to)` with nothing new, the notes counted
    /// up to `at` in the journal it read. Joined to what the stamp holds if
    /// that still holds and they touch, else instead of it; the joined range
    /// with count `at`: the old part is found quiet since its own count here,
    /// after `at` was taken, so no note of it came between. Left as it is if
    /// another thread is writing it.
    pub(crate) fn set(&self, base: usize, from: usize, to: usize, at: u64) {
        if from >= to || to - from > STAMP_MOST || to > u32::MAX as usize {
            return;
        }
        let was = self.word.load(Ordering::SeqCst);
        if was == Stamp::BUSY {
            return;
        }
        let (mut f, mut t) = (from, to);
        if was != 0 {
            let (wf, wt) = Stamp::unpack(was);
            let wat = self.at.load(Ordering::SeqCst);
            let page = crate::watch::PAGE;
            if wf <= to && from <= wt && wt.max(to) - wf.min(from) <= STAMP_MOST && quiet((base + wf) / page, (base + wt).div_ceil(page), wat) {
                (f, t) = (wf.min(from), wt.max(to));
            }
        }
        if self.word.compare_exchange(was, Stamp::BUSY, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return;
        }
        self.at.store(at, Ordering::SeqCst);
        self.word.store(Stamp::pack(f, t), Ordering::SeqCst);
        count(Count::StampsSet);
    }
}

/// What [`line`] says, counted since the last line.
#[derive(Clone, Copy)]
pub(crate) enum Count {
    /// Refreshes left out by their stamps before a flush ([`stamps_skip`]).
    StampedOut,
    /// Looks answered by the stamp ([`stamps_skip`]).
    StampedLooks,
    /// Stamps set or widened.
    StampsSet,
    /// With `=check`: looks where the stamp said "nothing new".
    CheckedStamped,
    /// ... and the journal did not.
    CheckedDiffering,
    /// Batches of looks under one read of the journal ([`batched`]).
    Batches,
    /// Looks in them answered there.
    BatchedLooks,
    /// Looks in them left to the look one by one.
    BatchedAlone,
    /// Title copies of a submission's steps (`VICTORY_TITLE_RANGE`).
    TitleCopies,
    /// ... done as before (a page shown at too many addresses).
    TitleWhole,
    /// Pending refreshes done before such a copy, as they overlapped it.
    TitleFlushed,
    /// ... and those left pending.
    TitleKept,
    /// Ranges declared written to a copy again in a submission, left out
    /// (`VICTORY_DECLARE_ACROSS_LISTS`).
    DeclaredAgain,
    /// Submissions whose declared ranges the steps gathered, not a walk of
    /// their lists (`VICTORY_BATCH_DECLARED`).
    DeclaredTaken,
    /// Title buffer copies looked for among the card's copies by start
    /// (`VICTORY_SEND_COPIED_FIND`).
    SendFound,
    /// ... and the copies found holding them.
    SendCopies,
}

const COUNTS: usize = 16;
static COUNTED: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

pub(crate) fn count(what: Count) {
    count_n(what, 1);
}

pub(crate) fn count_n(what: Count, n: u64) {
    if n > 0 {
        COUNTED[what as usize].fetch_add(n, Ordering::Relaxed);
    }
}

/// The counters' line, per frame (from `split_line`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    let c: Vec<f64> = COUNTED.iter().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "refresh checks per frame: {:.0} refreshes left out by their stamps before a flush, {:.0} looks answered by stamps, {:.0} \
         stamps set (VICTORY_REFRESH_STAMPS is {}; with =check {:.0} looks stamped, {:.0} of them differing from the journal); {:.0} \
         batches of looks under one read of the journal, {:.0} looks answered in them, {:.0} left to one by one \
         (VICTORY_NOTHING_NEW_BATCH); {:.0} title copies among the steps, {:.0} of them as before, {:.0} pending refreshes done \
         before them, {:.0} left pending (VICTORY_TITLE_RANGE); {:.0} declarations again left out (VICTORY_DECLARE_ACROSS_LISTS); \
         {:.1} submissions' declared ranges gathered by the steps (VICTORY_BATCH_DECLARED); {:.0} title copies looked for among \
         the card's copies by start, {:.0} copies found (VICTORY_SEND_COPIED_FIND)",
        c[Count::StampedOut as usize],
        c[Count::StampedLooks as usize],
        c[Count::StampsSet as usize],
        if stamps_checking() {
            "check"
        } else if stamps_skip() {
            "on"
        } else {
            "off"
        },
        c[Count::CheckedStamped as usize],
        c[Count::CheckedDiffering as usize],
        c[Count::Batches as usize],
        c[Count::BatchedLooks as usize],
        c[Count::BatchedAlone as usize],
        c[Count::TitleCopies as usize],
        c[Count::TitleWhole as usize],
        c[Count::TitleFlushed as usize],
        c[Count::TitleKept as usize],
        c[Count::DeclaredAgain as usize],
        c[Count::DeclaredTaken as usize],
        c[Count::SendFound as usize],
        c[Count::SendCopies as usize],
    );
}

/// Keeps the items of `items` whose bit is set in the mask `keep(chunk)`
/// gives for each run of up to 32 of them, in order (`VICTORY_NOTHING_NEW_BATCH`:
/// `retain_changed` of trustno1-coder/VIctory-NVIDIA pull request 1373).
pub(crate) fn retain_by_chunks<T>(items: &mut Vec<T>, mut keep: impl FnMut(&[T]) -> u32) {
    const CHUNK: usize = 32;
    let (len, mut write, mut start) = (items.len(), 0, 0);
    while start < len {
        let end = (start + CHUNK).min(len);
        let mut mask = keep(&items[start..end]);
        while mask != 0 {
            let k = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            items.swap(write, start + k);
            write += 1;
        }
        start = end;
    }
    items.truncate(write);
}

#[cfg(test)]
mod tests {
    use super::{FORCED, Stamp, noted, notes, quiet, retain_by_chunks};
    use std::sync::atomic::Ordering;

    const PAGE: usize = 64 << 10;

    #[test]
    fn chunks_keep_their_items_in_order() {
        let mut items: Vec<u32> = (0..100).collect();
        retain_by_chunks(&mut items, |chunk| chunk.iter().enumerate().filter(|(_, v)| **v % 3 == 0).fold(0, |m, (i, _)| m | 1 << i));
        assert_eq!(items, (0..100).filter(|v| v % 3 == 0).collect::<Vec<_>>());
        let mut none: Vec<u32> = (0..40).collect();
        retain_by_chunks(&mut none, |_| 0);
        assert!(none.is_empty());
        let mut all: Vec<u32> = (0..65).collect();
        retain_by_chunks(&mut all, |chunk| if chunk.len() == 32 { u32::MAX } else { (1 << chunk.len()) - 1 });
        assert_eq!(all, (0..65).collect::<Vec<_>>());
    }

    #[test]
    fn a_stamp_holds_until_a_page_of_it_is_noted() {
        FORCED.store(true, Ordering::Relaxed);
        // (Pages far from the other tests', whose notes would count here too.)
        let base = 0x7a_0000_0000usize;
        let first = base / PAGE;
        let stamp = Stamp::default();
        assert!(!stamp.holds(base, 0, PAGE));
        stamp.set(base, 0, 4 * PAGE, notes());
        assert!(stamp.holds(base, 0, 4 * PAGE));
        assert!(stamp.holds(base, PAGE, 2 * PAGE + 10));
        assert!(!stamp.holds(base, 0, 5 * PAGE));
        // A note of a page beside it: still held.
        noted(first + 4);
        assert!(stamp.holds(base, 0, 4 * PAGE));
        // Widened by a touching look made now.
        stamp.set(base, 4 * PAGE, 6 * PAGE, notes());
        assert!(stamp.holds(base, 0, 6 * PAGE));
        // A note of its third page: not over that page, still over the
        // first two (another region would be looked at page by page too).
        noted(first + 2);
        assert!(!stamp.holds(base, 0, 6 * PAGE));
        assert!(!stamp.holds(base, 2 * PAGE + 1, 2 * PAGE + 2));
        assert!(stamp.holds(base, 0, 2 * PAGE));
        // A look of a range away from it, made now, takes its place, as the
        // stamp no longer holds whole.
        stamp.set(base, 8 * PAGE, 9 * PAGE, notes());
        assert!(!stamp.holds(base, 0, PAGE));
        assert!(stamp.holds(base, 8 * PAGE, 9 * PAGE));
        // A look made before a note does not stamp past it.
        let before = notes();
        noted(first + 10);
        stamp.set(base, 10 * PAGE, 11 * PAGE, before);
        assert!(!stamp.holds(base, 10 * PAGE, 11 * PAGE));
    }

    #[test]
    fn quiet_regions_are_passed_whole_and_busy_ones_page_by_page() {
        FORCED.store(true, Ordering::Relaxed);
        let first = 0x7b_0000_0000usize / PAGE;
        let since = notes();
        assert!(quiet(first, first + 200, since));
        noted(first + 100);
        assert!(!quiet(first, first + 200, since));
        assert!(quiet(first, first + 100, since));
        assert!(quiet(first + 101, first + 200, since));
        assert!(!quiet(first + 100, first + 101, since));
        assert!(quiet(first, first + 200, notes()));
    }
}
