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
    if FORCED.get() {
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

#[cfg(test)]
thread_local! {
    /// Tests that need the stamps whatever the environment says, on their
    /// own thread: a flag for the whole process, set and never cleared, left
    /// the stamps on for every test that ran after (as `UNLOCKED_IN_TEST` in
    /// `crate::watch`, a test chooses for itself).
    pub(crate) static FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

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
/// - nothing shaders write lies in the range (`pending_any` down);
/// - a stamp that leaned on a range taken whole (`Shadow::ranged`) holds only
///   while that range is kept ([`Stamp`]'s `needs`), and is never joined.
///
/// Two ways the stamp said "nothing new" where the journal did not, found by
/// `=check` in the title (1-5 of some 8,200 stamped looks a frame, in 320 of
/// 361 frame lines) and reproduced by a model of both (the tests below):
/// 1. A refresh whose range ends inside a page notes neither end page in
///    `copied`, only the range in `ranged`, which keeps two (the last and the
///    longest). A refresh of another range of the copy replaces them: the
///    journal no longer knows the end pages taken, and says "something new"
///    for the range; its stamp, which no note touched, still held.
/// 2. A stamp joined two touching looks' ranges. Where each leaned on its
///    own range in `ranged`, a look across the two is held by no kept range,
///    and the page where they meet is noted by neither: the journal said
///    "something new", the joined stamp held.
///
/// In neither was the copy stale (it held every byte of both ranges, and
/// nothing wrote them since: the model checks the bytes too); the stamp knew
/// more than the journal. Missed because the reasoning was about notes only
/// ("every write is a note, a copy's notes only grow"): `ranged`, which can
/// forget, was named as the one exception and left to `=check`, and the join
/// was argued for the notes of its two parts, not for what the journal's
/// look at a range across them leans on. Now a stamp holds no more than the
/// journal would, so `=check` counts a real disagreement only.
///
/// To check in the title: `=check` (the line's "differing" count, and of the
/// check's own line, those the stamp still held after the journal's look,
/// which must be 0), then `=1` with `VICTORY_REFRESH_CHECK=1`.
pub(crate) fn stamps_skip() -> bool {
    if !stamps_armed() || stamps_checking() {
        return false;
    }
    #[cfg(test)]
    if FORCED.get() {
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
/// the count of notes it was found at ([`notes`]), and what of the copy's
/// `ranged` it leaned on (`needs`: 0 none, else the copy's count of dropped
/// ranges then, `Shadow::ranged_moved`). Written by one thread at a time,
/// read by any with no lock, as a sequence lock: `seq` is odd while a writer
/// puts the fields in, and a reader trusts what it read only if `seq` was
/// even and the same before and after. (It compared the range before and
/// after, which held for two fields, a writer that put the same range back
/// putting a count that holds for it; with `needs` a reader could take one
/// writer's count with another's `needs`.)
#[derive(Default)]
pub(crate) struct Stamp {
    seq: AtomicU64,
    /// `from << 32 | to`, 0 for none.
    word: AtomicU64,
    at: AtomicU64,
    needs: AtomicU64,
}

impl Stamp {
    fn pack(from: usize, to: usize) -> u64 {
        (from as u64) << 32 | to as u64
    }

    fn unpack(word: u64) -> (usize, usize) {
        ((word >> 32) as usize, (word & 0xffff_ffff) as usize)
    }

    /// The fields as one writer left them, and `seq` then; `None` while one
    /// writes.
    fn read(&self) -> Option<(u64, u64, u64, u64)> {
        let seq = self.seq.load(Ordering::SeqCst);
        if seq & 1 != 0 {
            return None;
        }
        let (word, at, needs) = (self.word.load(Ordering::SeqCst), self.at.load(Ordering::SeqCst), self.needs.load(Ordering::SeqCst));
        (self.seq.load(Ordering::SeqCst) == seq).then_some((seq, word, at, needs))
    }

    /// The range, its count and what it leans on, if there is one.
    pub(crate) fn get(&self) -> Option<(usize, usize, u64, u64)> {
        let (_, word, at, needs) = self.read().filter(|r| r.1 != 0)?;
        let (from, to) = Stamp::unpack(word);
        Some((from, to, at, needs))
    }

    /// Whether offsets `[from, to)` lie in the stamp, no page of them was
    /// noted since it was made, and the range taken whole it leaned on is
    /// kept still (`moved`: the copy's count of dropped ranges now). `base`:
    /// the title address of offset 0.
    pub(crate) fn holds(&self, base: usize, from: usize, to: usize, moved: u64) -> bool {
        let Some((f, t, at, needs)) = self.get() else {
            return false;
        };
        let page = crate::watch::PAGE;
        f <= from && to <= t && (needs == 0 || needs == moved) && quiet((base + from) / page, (base + to).div_ceil(page), at)
    }

    /// A look found offsets `[from, to)` with nothing new, the notes counted
    /// up to `at` in the journal it read; `needs`, what of `ranged` it leaned
    /// on ([`needs_range`]: the copy's `moved` then, else 0). Left as it is if
    /// what it holds holds the range still, or another thread is writing it.
    /// Joined to what it holds if that still holds and they touch, and
    /// neither leaned on `ranged` (pages taken whole by `copied` alone: a look
    /// at any range of the two is answered by those notes, as here); else
    /// instead of it. The joined range has count `at`: the old part is found
    /// quiet since its own count here, after `at` was taken, so no note of it
    /// came between.
    pub(crate) fn set(&self, base: usize, from: usize, to: usize, at: u64, needs: u64, moved: u64) {
        if from >= to || to - from > STAMP_MOST || to > u32::MAX as usize {
            return;
        }
        let Some((seq, was, wat, wneeds)) = self.read() else {
            return;
        };
        let (mut f, mut t) = (from, to);
        if was != 0 {
            let (wf, wt) = Stamp::unpack(was);
            let page = crate::watch::PAGE;
            let stands = (wneeds == 0 || wneeds == moved) && quiet((base + wf) / page, (base + wt).div_ceil(page), wat);
            if stands && wf <= from && to <= wt {
                return;
            }
            if stands && needs == 0 && wneeds == 0 && wf <= to && from <= wt && wt.max(to) - wf.min(from) <= STAMP_MOST {
                (f, t) = (wf.min(from), wt.max(to));
            }
        }
        if self.seq.compare_exchange(seq, seq + 1, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return;
        }
        self.at.store(at, Ordering::SeqCst);
        self.needs.store(needs, Ordering::SeqCst);
        self.word.store(Stamp::pack(f, t), Ordering::SeqCst);
        self.seq.store(seq + 2, Ordering::SeqCst);
        count(Count::StampsSet);
    }
}

/// Whether a look that found nothing new leaned on the copy's range taken
/// whole (`ranged`, the asking after which one that holds the look's range
/// was taken whole): a page of the look's (`taken`, the askings after which
/// `copied` notes each was taken) was taken before it, or never. If not,
/// every page is noted taken after its last write, and the look's answer
/// holds whatever `ranged` keeps later.
pub(crate) fn needs_range(taken: &[u64], ranged: u64) -> bool {
    ranged != 0 && taken.iter().any(|&at| at < ranged)
}

/// Whether a range taken whole of `was` (a copy's `ranged`) is gone from
/// `now` with no range of `now` holding it as late: a stamp that leaned on it
/// no longer says what the journal does (`Shadow::ranged_moved` is counted
/// up, before `now` is put in).
pub(crate) fn ranged_dropped(was: &[(usize, usize, u64); 2], now: &[(usize, usize, u64); 2]) -> bool {
    was.iter().filter(|e| e.2 != 0).any(|e| !now.iter().any(|k| k.0 <= e.0 && e.1 <= k.1 && k.2 >= e.2))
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
    /// With `=check`: looks where the stamp said "nothing new", the journal
    /// did not, and the stamp still held after the journal's look. The others
    /// of `CheckedDiffering` met a change between the two looks (a guard's
    /// fault, a note, the asking's end), which each answered as of its moment.
    CheckedHeld,
}

const COUNTS: usize = 17;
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
    if stamps_checking() {
        check_line(&c);
    }
}

/// With `VICTORY_REFRESH_STAMPS=check`: how the differing looks of [`line`]
/// split, per frame.
#[cfg(feature = "diagnostics")]
fn check_line(c: &[f64]) {
    let differing = c[Count::CheckedDiffering as usize];
    let held = c[Count::CheckedHeld as usize];
    tracing::info!(
        "refresh stamps checked per frame (VICTORY_REFRESH_STAMPS=check): {:.0} looks stamped, {:.2} differing from the journal, \
         {:.2} of them with the stamp still holding after the journal's look (a stamp that says more than the journal: must be 0), \
         {:.2} with something changed between the two looks",
        c[Count::CheckedStamped as usize],
        differing,
        held,
        differing - held,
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
    use super::{FORCED, Stamp, needs_range, noted, notes, quiet, ranged_dropped, retain_by_chunks};
    use std::collections::BTreeMap;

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
        FORCED.set(true);
        // (Pages far from the other tests', whose notes would count here too.)
        let base = 0x7a_0000_0000usize;
        let first = base / PAGE;
        let stamp = Stamp::default();
        let set = |from: usize, to: usize, at: u64| stamp.set(base, from, to, at, 0, 1);
        let holds = |from: usize, to: usize| stamp.holds(base, from, to, 1);
        assert!(!holds(0, PAGE));
        set(0, 4 * PAGE, notes());
        assert!(holds(0, 4 * PAGE));
        assert!(holds(PAGE, 2 * PAGE + 10));
        assert!(!holds(0, 5 * PAGE));
        // A note of a page beside it: still held.
        noted(first + 4);
        assert!(holds(0, 4 * PAGE));
        // Widened by a touching look made now.
        set(4 * PAGE, 6 * PAGE, notes());
        assert!(holds(0, 6 * PAGE));
        // A note of its third page: not over that page, still over the
        // first two (another region would be looked at page by page too).
        noted(first + 2);
        assert!(!holds(0, 6 * PAGE));
        assert!(!holds(2 * PAGE + 1, 2 * PAGE + 2));
        assert!(holds(0, 2 * PAGE));
        // A look of a range away from it, made now, takes its place, as the
        // stamp no longer holds whole.
        set(8 * PAGE, 9 * PAGE, notes());
        assert!(!holds(0, PAGE));
        assert!(holds(8 * PAGE, 9 * PAGE));
        // A look made before a note does not stamp past it.
        let before = notes();
        noted(first + 10);
        set(10 * PAGE, 11 * PAGE, before);
        assert!(!holds(10 * PAGE, 11 * PAGE));
        FORCED.set(false);
    }

    #[test]
    fn quiet_regions_are_passed_whole_and_busy_ones_page_by_page() {
        FORCED.set(true);
        let first = 0x7b_0000_0000usize / PAGE;
        let since = notes();
        assert!(quiet(first, first + 200, since));
        noted(first + 100);
        assert!(!quiet(first, first + 200, since));
        assert!(quiet(first, first + 100, since));
        assert!(quiet(first + 101, first + 200, since));
        assert!(!quiet(first + 100, first + 101, since));
        assert!(quiet(first, first + 200, notes()));
        FORCED.set(false);
    }

    /// A stamp that leaned on a range taken whole holds while the copy keeps
    /// that range, is never joined, and gives way to one that did not lean.
    #[test]
    fn a_stamp_on_a_range_taken_whole_holds_while_that_range_is_kept() {
        FORCED.set(true);
        let base = 0x7c_4000_0000usize;
        let stamp = Stamp::default();
        stamp.set(base, 0, 2 * PAGE + 9, notes(), 5, 5);
        assert!(stamp.holds(base, 0, 2 * PAGE + 9, 5) && stamp.holds(base, 10, 20, 5));
        assert!(!stamp.holds(base, 0, PAGE, 6), "the range it leaned on was dropped");
        // Not joined to a touching look of whole pages; that one takes its place.
        stamp.set(base, 2 * PAGE + 9, 4 * PAGE, notes(), 0, 5);
        assert!(!stamp.holds(base, 0, 4 * PAGE, 5) && !stamp.holds(base, 0, PAGE, 5));
        assert!(stamp.holds(base, 2 * PAGE + 9, 4 * PAGE, 9), "whole pages: held whatever `ranged` keeps");
        // A look inside what it holds leaves it as it is.
        stamp.set(base, 3 * PAGE, 3 * PAGE + 5, notes(), 5, 5);
        assert!(stamp.holds(base, 2 * PAGE + 9, 4 * PAGE, 9));
        FORCED.set(false);
    }

    #[test]
    fn a_look_leans_on_its_range_where_a_page_was_taken_before_it() {
        assert!(!needs_range(&[3, 4], 0));
        assert!(!needs_range(&[3, 4], 3));
        assert!(needs_range(&[3, 4], 4));
        assert!(needs_range(&[0, 9], 2), "a page never taken");
        let r = |f, t, n| (f, t, n);
        assert!(!ranged_dropped(&[r(0, 0, 0); 2], &[r(1, 2, 3), r(1, 2, 3)]));
        assert!(!ranged_dropped(&[r(10, 20, 5), r(0, 100, 5)], &[r(30, 40, 6), r(0, 100, 5)]), "the longest still holds the last");
        assert!(ranged_dropped(&[r(10, 20, 5), r(0, 15, 4)], &[r(30, 40, 6), r(0, 15, 4)]));
        assert!(!ranged_dropped(&[r(10, 20, 5), r(0, 100, 4)], &[r(30, 40, 6), r(0, 200, 6)]));
        assert!(ranged_dropped(&[r(10, 20, 5), r(10, 20, 5)], &[r(10, 20, 4), r(0, 5, 4)]), "held, but as of an earlier asking");
    }

    /// A host copy and the journal as `Shadow::nothing_new` (with
    /// `VICTORY_REFRESH_STAMPS=check`), `crate::watch::nothing_new` (the
    /// submission's asking standing) and `Shadow::copy_stale` (its notes and
    /// `ranged`, `VICTORY_LIGHT_REFRESH`) use them, with the stamps of this
    /// module; and the bytes, by 4 KiB: the title's version of each and the
    /// copy's. (The same model with the stamps as they were reproduces both
    /// disagreements `=check` found: see [`super::stamps_skip`].)
    struct Copy {
        start: usize,
        len: usize,
        written: BTreeMap<usize, u64>,
        asked: u64,
        copied: Vec<u64>,
        ranged: [(usize, usize, u64); 2],
        moved: u64,
        stamp: Stamp,
        title: BTreeMap<usize, u64>,
        held: BTreeMap<usize, u64>,
    }

    /// What a look found: the stamp's answer, the journal's, and whether the
    /// copy held title memory's bytes.
    struct Look {
        stamped: bool,
        same: bool,
        fresh: bool,
    }

    const UNIT: usize = 4 << 10;

    impl Copy {
        /// Begins and ends inside a page, as the heap's buffer views do.
        fn new(base: usize) -> Copy {
            let (start, len) = (base + 0x3000, 5 * PAGE + 0x5000);
            Copy {
                start,
                len,
                written: BTreeMap::new(),
                asked: 1,
                copied: vec![0; (start + len).div_ceil(PAGE) - start / PAGE],
                ranged: [(0, 0, 0); 2],
                moved: 1,
                stamp: Stamp::default(),
                title: BTreeMap::new(),
                held: BTreeMap::new(),
            }
        }

        /// The title writes `at`; an asking notes it (`Journal::note`).
        fn write(&mut self, at: usize) {
            *self.title.entry(at / UNIT).or_insert(0) += 1;
            self.asked += 1;
            noted(at / PAGE);
            self.written.insert(at / PAGE, self.asked);
        }

        fn ranged_of(&self, from: usize, to: usize) -> u64 {
            self.ranged.iter().filter(|r| r.0 <= from && to <= r.1).map(|r| r.2).max().unwrap_or(0)
        }

        fn taken(&self, from: usize, to: usize) -> &[u64] {
            &self.copied[from / PAGE - self.start / PAGE..to.div_ceil(PAGE) - self.start / PAGE]
        }

        fn look(&mut self, from: usize, to: usize) -> Look {
            let start = self.start;
            let stamped = self.stamp.holds(start, from - start, to - start, self.moved);
            let at = notes();
            let ranged = self.ranged_of(from, to);
            let taken = self.taken(from, to);
            let first = from / PAGE;
            let same = (ranged != 0 || taken.iter().all(|&at| at != 0))
                && self.written.range(first..to.div_ceil(PAGE)).all(|(&page, &write)| write <= taken[page - first].max(ranged));
            if same {
                let needs = if needs_range(taken, ranged) { self.moved } else { 0 };
                self.stamp.set(start, from - start, to - start, at, needs, self.moved);
            }
            let fresh = (from / UNIT..to.div_ceil(UNIT)).all(|u| self.title.get(&u) == self.held.get(&u));
            Look { stamped, same, fresh }
        }

        fn refresh(&mut self, from: usize, to: usize) {
            let (now, base, ranged) = (self.asked, self.start / PAGE, self.ranged_of(from, to));
            let (start, end) = (self.start, self.start + self.len);
            for page in from / PAGE..=(to - 1) / PAGE {
                let write = self.written.get(&page).copied().unwrap_or(0);
                if self.copied[page - base].max(ranged) == 0 || write > self.copied[page - base].max(ranged) {
                    if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
                        self.copied[page - base] = now;
                    }
                    for u in (page * PAGE).max(from) / UNIT..((page + 1) * PAGE).min(to).div_ceil(UNIT) {
                        let v = self.title.get(&u).copied();
                        match v {
                            Some(v) => self.held.insert(u, v),
                            None => self.held.remove(&u),
                        };
                    }
                }
            }
            let mut next = self.ranged;
            next[0] = (from, to, now);
            if to - from >= next[1].1 - next[1].0 {
                next[1] = (from, to, now);
            }
            if ranged_dropped(&self.ranged, &next) {
                self.moved += 1;
            }
            self.ranged = next;
        }

        fn look_and_refresh(&mut self, from: usize, to: usize) -> Look {
            let look = self.look(from, to);
            if !look.same {
                self.refresh(from, to);
            }
            look
        }
    }

    /// `=check`'s first disagreement: a range taken whole that a stamp leaned
    /// on is replaced in `ranged`. (With the stamps as they were, the stamp
    /// held here and the journal did not.)
    #[test]
    fn a_stamp_goes_with_the_range_taken_whole_it_leaned_on() {
        FORCED.set(true);
        let mut copy = Copy::new(0x7c_8000_0000);
        let s = copy.start;
        let a = (s, s + 2 * PAGE + 0x1000);
        assert!(!copy.look_and_refresh(a.0, a.1).same);
        assert!(copy.look(a.0, a.1).same, "taken whole, by its range");
        // Written beyond it, and a range as long, apart from it, refreshed.
        copy.write(s + 4 * PAGE + 0x100);
        let b = (s + 2 * PAGE + 0x2000, s + 5 * PAGE + 0x4000);
        assert!(!copy.look_and_refresh(b.0, b.1).same);
        let look = copy.look(a.0, a.1);
        assert!(look.fresh && !look.same, "held, and not known so by the journal");
        assert!(!look.stamped, "nor by the stamp");
        FORCED.set(false);
    }

    /// `=check`'s second: a stamp joined from two looks that each leaned on
    /// its own range taken whole. (Before, joined, it held across them.)
    #[test]
    fn stamps_that_leaned_on_their_ranges_are_not_joined() {
        FORCED.set(true);
        let mut copy = Copy::new(0x7c_9000_0000);
        let s = copy.start;
        let mid = s + 2 * PAGE + 0x8000;
        for (from, to) in [(s + 0x1000, mid), (mid, s + 4 * PAGE)] {
            assert!(!copy.look_and_refresh(from, to).same);
            assert!(copy.look(from, to).same);
        }
        let look = copy.look(mid - 0x100, mid + 0x100);
        assert!(look.fresh && !look.same && !look.stamped);
        FORCED.set(false);
    }

    /// Random looks, refreshes and writes: the stamp says "nothing new" only
    /// where the journal says so too, and neither where the copy does not
    /// hold title memory's bytes. (With the stamps as they were: 83 of
    /// 15,810 stamped looks differed, none stale; now 0 of 12,095.)
    #[test]
    fn a_stamp_says_nothing_new_only_where_the_journal_does() {
        FORCED.set(true);
        let mut stamped = 0;
        for round in 0..200u64 {
            let mut copy = Copy::new(0x7c_a000_0000 + (round as usize % 8) * 16 * PAGE);
            let mut seed = round * 7919 + 1;
            let mut next = |n: usize| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) as usize % n
            };
            for _ in 0..400 {
                let at = copy.start + next(copy.len);
                if next(8) == 0 {
                    copy.write(at);
                    continue;
                }
                let to = (at + 1 + next(3 * PAGE)).min(copy.start + copy.len);
                let look = copy.look_and_refresh(at, to);
                stamped += u64::from(look.stamped);
                assert!(!look.stamped || look.same, "round {round}: the stamp says more than the journal");
                assert!(!(look.stamped || look.same) || look.fresh, "round {round}: stale");
            }
        }
        assert!(stamped > 1000, "{stamped}");
        FORCED.set(false);
    }
}
