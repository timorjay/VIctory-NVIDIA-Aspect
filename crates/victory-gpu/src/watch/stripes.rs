//! The guards' notes by stripe (`VICTORY_GUARD_SHARDS=1`; off by default; with
//! `VICTORY_AB` naming it, on and off while the title runs).
//!
//! Ported from Androtim (GPL-3.0 as this repository).
//! There the guards' one lock became 64 locks, one for each stripe of the
//! address space: 64 blocks (4 MiB, one word of [`Blocks`]) of every 256 MiB,
//! `(block >> 6) & 63`, each padded to a cache line; a taking of several
//! stripes takes them in order, the lowest first; faults opened without the
//! lock are settled by whoever holds their stripe, and those whose other views
//! lie in other stripes in a list of their own, with all of their stripes
//! held. Its measurements (RTX 4060 Ti, 1440p): waits for the guards 35-52
//! ms a frame -> 1.8-3.2 ms, 10.9 -> 14.3-17.4 fps at matched draws.
//!
//! Here (test spot, run windows0-20261201-230432) the guards were waited for
//! 223 times a frame, 7.67 ms of all threads, with no write fault among the
//! waiters (they open blocks without the lock, `VICTORY_FAULT_UNLOCKED`; one
//! a frame goes the locked way). Who takes the lock: the askings' guards
//! ([`super::guard_blocks`], 190 view ranges a frame looked at block by
//! block, 400 to 500 changes of protection a frame made under the lock; the
//! asking line has 4.3 ms a frame waiting for the guards there) and their
//! notes ([`super::publish`]), on the submitting thread and the helpers it
//! hands copies' refreshes to (`victory-wide-*`); our own writes into
//! guarded memory (the relay's and the landings', [`super::writing`]); the
//! title's file reads ([`super::kernel_writing`]); the runtime's mapping
//! changes, on the title's threads. A recording of the frame's chain of
//! waits (critpath-20261201-233616) puts the submitting thread's refreshes,
//! `GetWriteWatch` and `VirtualProtect` on the frame's critical path. The
//! stripes are for the first two: they are the many, and they hold the lock
//! the longest.
//!
//! What this tree does differently from the original:
//! - The switch decides only how each new taking of the guards goes; the
//!   notes are laid out the same either way, so it can be flipped while the
//!   title runs. The guards' lock is a gate ([`GUARDS`], read-write): taken
//!   alone (written) by every taking with the switch off, exactly as the one
//!   lock was, and always by what is seldom and touches any stripe (our own
//!   writes and the kernel's, [`super::writing`], [`super::kernel_writing`];
//!   the runtime's mapping changes; the locked way of a fault; the holes'
//!   looks). With the switch on, the askings' guards and notes share it
//!   (read) and take their stripes' locks too ([`take`]). Whoever holds it
//!   alone has every stripe; a holder of some stripes changes those alone.
//!   The notes' sets ([`Blocks`]) are atomic words for that; the blocks a
//!   fault opened lately are kept by stripe ([`recent`]).
//! - The asking's guard holds a stripe while it looks at one word of its
//!   range and guards that word's blocks, and takes it again after each
//!   run's change of protection, as it let go of the one lock before. The
//!   holes of the range are asked about with nothing held
//!   (`VICTORY_KEEP_GUARD_LOCK` has nothing to keep here).
//! - A page whose other views lie in other stripes is not clean until it is
//!   covered with every stripe of its views held ([`cover_across`]), once
//!   the range's words are done; its views are looked up again then.
//!   (`VICTORY_GUARD_BATCH` groups such a page's changes with no other's.)
//! - Faults are settled as before by whoever takes the guards alone (every
//!   list), and with the switch on by the holder of their stripe; those
//!   across stripes ([`ACROSS`]) by one thread at a time, before it takes its
//!   own stripes. The kernel's reads without the lock (`VICTORY_IO_UNLOCKED`)
//!   are settled with the guards alone, as before.
//!
//! The order of the locks: [`SETTLING`], then the guards (alone or shared),
//! then stripes, the lowest first; the lists and [`recent`] under any of
//! those. Nothing takes the guards again while it holds them in any way.
//!
//! What an asking sees changes in one way: with the one lock held over its
//! look, the whole range was looked at at one moment; here each word at its
//! own. A write the title makes while the asking runs is told by this asking
//! or the next, as a write made just after an asking always was; one made
//! before the asking began is told by it.
//!
//! What it costs: an atomic change a block for the notes, a few takings of
//! the shared gate a range (one a word), and for a page across stripes a
//! second taking. How to measure: the waits line ("guards' stripes", "the
//! guards shared", and the takings and the settlings and covers across
//! stripes after them) against "guards" with the switch off, the asking line
//! ("waiting for the guards"), and the frame.

use super::*;
use std::sync::MutexGuard;
use std::sync::atomic::Ordering::SeqCst;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Stripes of the guards' notes.
const STRIPES: usize = 64;

/// Whether the askings take the guards by stripe (`VICTORY_GUARD_SHARDS`).
/// Tests choose per thread ([`ON_IN_TEST`]; the switch unless set).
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
    crate::asked!("VICTORY_GUARD_SHARDS")
}

#[cfg(test)]
thread_local! {
    /// [`on`], for what this thread asks: `None` follows the switch.
    pub(super) static ON_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// The stripe of `block`'s notes: which 4 MiB of every 256 MiB.
pub(super) fn of(block: usize) -> usize {
    block / 64 % STRIPES
}

/// [`of`], a bit.
pub(super) fn bit(block: usize) -> u64 {
    1 << of(block)
}

/// The stripes of blocks `[first, last)`, a bit each.
pub(super) fn mask(first: usize, last: usize) -> u64 {
    let (from, to) = (first / 64, last.div_ceil(64));
    // (An empty range, inside one word or not, names no stripe.)
    if first >= last || from >= to {
        0
    } else if to - from >= STRIPES {
        u64::MAX
    } else {
        (from..to).fold(0, |mask, word| mask | 1 << (word % STRIPES))
    }
}

/// The blocks of a stripe opened by a write fault, when, and how long they
/// rest ([`Guards::opened_at`]).
pub(super) type Recent = std::collections::HashMap<usize, (std::time::Instant, std::time::Duration), std::hash::BuildHasherDefault<PageHash>>;

/// A stripe: its lock, its faults to settle, its blocks opened lately. A
/// cache line or more of its own, as in the original.
#[repr(align(64))]
struct Stripe {
    /// Held by whoever looks at or changes the stripe's notes with the guards
    /// shared.
    lock: Mutex<()>,
    /// Faults whose block and other views lie in the stripe, to settle, and
    /// how many.
    opened: Mutex<Vec<Opened>>,
    to_settle: AtomicUsize,
    recent: Mutex<Recent>,
}

impl Stripe {
    const fn new() -> Stripe {
        Stripe {
            lock: Mutex::new(()),
            opened: Mutex::new(Vec::new()),
            to_settle: AtomicUsize::new(0),
            recent: Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())),
        }
    }
}

static STRIPE: [Stripe; STRIPES] = [const { Stripe::new() }; STRIPES];

/// Faults with other views in other stripes than their block's, to settle,
/// and how many.
static ACROSS: Mutex<Vec<Opened>> = Mutex::new(Vec::new());
static ACROSS_TO_SETTLE: AtomicUsize = AtomicUsize::new(0);

/// Held by the one thread that settles [`ACROSS`] with the guards shared.
static SETTLING: Mutex<()> = Mutex::new(());

fn lock<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// A fault's opening, to be settled ([`settle`]): in its block's stripe's
/// list, or, with other views in other stripes, in [`ACROSS`].
pub(super) fn push(opened: Opened) {
    push_holding(opened, || {});
}

/// [`push`], with `then` done while the list is held.
pub(super) fn push_holding(opened: Opened, then: impl FnOnce()) {
    let stripe = of(opened.block);
    let (list, count) = if opened.others.iter().any(|&other| of(other) != stripe) {
        (&ACROSS, &ACROSS_TO_SETTLE)
    } else {
        (&STRIPE[stripe].opened, &STRIPE[stripe].to_settle)
    };
    let mut list = lock(list);
    list.push(opened);
    count.store(list.len(), SeqCst);
    TO_SETTLE.fetch_add(1, SeqCst);
    then();
}

/// What a list holds, taken.
fn take_list(list: &Mutex<Vec<Opened>>, count: &AtomicUsize) -> Vec<Opened> {
    if count.load(SeqCst) == 0 {
        return Vec::new();
    }
    let mut list = lock(list);
    count.store(0, SeqCst);
    TO_SETTLE.fetch_sub(list.len(), SeqCst);
    std::mem::take(&mut *list)
}

/// [`settle`] with the guards alone: every list.
pub(super) fn settle_all(g: &Guards) {
    for stripe in &STRIPE {
        for opened in take_list(&stripe.opened, &stripe.to_settle) {
            settle_one(g, opened);
        }
    }
    for opened in take_list(&ACROSS, &ACROSS_TO_SETTLE) {
        settle_one(g, opened);
    }
}

/// The faults of stripe `s` settled, `g` shared with the stripes of `held`
/// held; those whose other views lie in a stripe not held go to [`ACROSS`].
fn settle_stripe(g: &Guards, s: usize, held: u64) {
    let stripe = &STRIPE[s];
    for mut opened in take_list(&stripe.opened, &stripe.to_settle) {
        late_others(g, &mut opened);
        if opened.others.iter().any(|&other| bit(other) & !held != 0) {
            push(opened);
            continue;
        }
        settle_one(g, opened);
    }
}

/// The faults of [`ACROSS`] settled, each with the stripes of its block and
/// of its other views held: by one thread at a time (another that finds it
/// at it goes on; what comes meanwhile is the next taking's).
fn settle_across() {
    if ACROSS_TO_SETTLE.load(SeqCst) == 0 {
        return;
    }
    let _one = match SETTLING.try_lock() {
        Ok(one) => one,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    // (A few rounds: the stripes' own settling sends some here meanwhile.)
    for _ in 0..4 {
        let list = take_list(&ACROSS, &ACROSS_TO_SETTLE);
        if list.is_empty() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        COUNTS[2].fetch_add(list.len() as u64, Relaxed);
        for mut opened in list {
            let mut mask = opened.others.iter().fold(bit(opened.block), |mask, &other| mask | bit(other));
            loop {
                let g = take_only(mask);
                late_others(&g, &mut opened);
                let need = opened.others.iter().fold(mask, |mask, &other| mask | bit(other));
                if need != mask {
                    drop(g);
                    mask = need;
                    continue;
                }
                settle_one(&g, opened);
                break;
            }
        }
    }
}

/// The guards shared and some stripes held ([`take`]).
pub(super) struct Held {
    // (Let go first, then the guards.)
    _stripes: Vec<MutexGuard<'static, ()>>,
    guards: std::sync::RwLockReadGuard<'static, Guards>,
}

impl std::ops::Deref for Held {
    type Target = Guards;
    fn deref(&self) -> &Guards {
        &self.guards
    }
}

/// The guards shared, with the stripes of `mask` held, and what faults opened
/// in them settled first. The stripes are taken in order, the lowest first:
/// two takings that share stripes wait for one another, never in a ring.
/// Never by a thread that holds the guards in any way.
pub(super) fn take(mask: u64) -> Held {
    // Those across stripes: with all of theirs held, before these.
    settle_across();
    // The kernel's reads that took no lock (`VICTORY_IO_UNLOCKED`) lie in any
    // stripes: settled with the guards alone, as before.
    if KERNEL_TO_SETTLE.load(SeqCst) != 0 {
        drop(guards());
    }
    take_only(mask)
}

/// [`take`], the wait counted with the guards' ([`guards_timed`]).
pub(super) fn take_timed(mask: u64) -> Held {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let held = take(mask);
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    held
}

/// [`take`] but for the faults across stripes and the kernel's reads.
fn take_only(mask: u64) -> Held {
    #[cfg(feature = "diagnostics")]
    {
        COUNTS[0].fetch_add(1, Relaxed);
        COUNTS[1].fetch_add(u64::from(mask.count_ones()), Relaxed);
    }
    let guards = shared();
    let stripes: Vec<MutexGuard<'static, ()>> = BitsOf(mask).map(lock_stripe).collect();
    for s in BitsOf(mask) {
        settle_stripe(&guards, s, mask);
    }
    Held { _stripes: stripes, guards }
}

/// After a first try failed: asked for again awake for [`guard_spin`], as the
/// guards alone are ([`take_guards`]), then waited for asleep.
fn spin<T>(mut again: impl FnMut() -> Option<T>, asleep: impl FnOnce() -> T) -> T {
    let most = guard_spin();
    if most > 0 {
        let began = std::time::Instant::now();
        loop {
            for _ in 0..32 {
                std::hint::spin_loop();
            }
            if let Some(got) = again() {
                return got;
            }
            if began.elapsed().as_micros() as u64 >= most {
                break;
            }
        }
    }
    asleep()
}

/// The guards shared.
fn shared() -> std::sync::RwLockReadGuard<'static, Guards> {
    match GUARDS.try_read() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            waited(5, || spin(|| GUARDS.try_read().ok(), || GUARDS.read().unwrap_or_else(|e| e.into_inner())))
        }
    }
}

/// Stripe `s`'s lock.
fn lock_stripe(s: usize) -> MutexGuard<'static, ()> {
    let stripe = &STRIPE[s].lock;
    match stripe.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => waited(4, || spin(|| stripe.try_lock().ok(), || lock(stripe))),
    }
}

/// The blocks of `block`'s stripe opened lately by a write fault: looked at
/// and changed by whoever holds the stripe or the guards alone.
pub(super) fn recent(block: usize) -> MutexGuard<'static, Recent> {
    lock(&STRIPE[of(block)].recent)
}

/// Those of `range` forgotten but for the ones that rest for being written
/// again and again ([`guard_hot`]).
pub(super) fn forget_hot(range: std::ops::Range<usize>) {
    for s in BitsOf(mask(range.start, range.end)) {
        lock(&STRIPE[s].recent).retain(|block, (_, hot)| hot.is_zero() || !range.contains(block));
    }
}

/// [`super::publish`] a stripe at a time.
pub(super) fn publish(pages: &[usize]) {
    let mut rest = pages;
    while let Some(&first) = rest.first() {
        let s = of(first);
        let n = rest.iter().position(|&page| of(page) != s).unwrap_or(rest.len());
        let g = take(1 << s);
        for &page in &rest[..n] {
            publish_one(&g, page);
        }
        drop(g);
        rest = &rest[n..];
    }
}

/// [`super::guard_blocks`] of blocks `[first, last)`, a view, a stripe at a
/// time: each word of the range looked at and guarded with its stripe held.
/// With each block told, its parts told (`super::pages`).
pub(super) fn guard_blocks(first: usize, last: usize) -> Vec<(usize, u16)> {
    let words = first / 64..last.div_ceil(64);
    // Whether all is clean, and the holes to ask Windows about.
    let mut clean = true;
    let mut unsure = Vec::new();
    for word in words.clone() {
        let within = in_word(word * 64, first, last);
        let g = take_timed(1 << (word % STRIPES));
        clean &= g.clean.word(word) & within == within;
        unsure.extend(BitsOf(g.absent.word(word) & !g.held.word(word) & within).map(|bit| word * 64 + bit));
    }
    // (Pages opened by faults, `pages::PARTLY`, are told and guarded again
    // below.)
    if clean && !BESIDE.any(first, last) && !unsettled(first, last) && !pages::PARTLY.any(first, last) {
        // Nothing written, mapped or new since the range was last taken.
        #[cfg(feature = "diagnostics")]
        tally(3, 1);
        return Vec::new();
    }
    // Windows asked about the holes with nothing held, as with the guards
    // alone.
    let mut came: Vec<(usize, bool)> = Vec::new();
    let mut uncommitted_until = first;
    for block in unsure {
        // One question for the blocks of a region.
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block >= uncommitted_until {
            // The hole may have been given up, and its address be the
            // title's heap's, or code's, now: not ours to guard.
            came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
        }
    }
    let rest = rest();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    let mut came = came.into_iter().peekable();
    let mut written = Vec::new();
    // The parts of each told: all of it, but for blocks a fault opened by the
    // page.
    let mut parts = Vec::new();
    // Blocks whose page has other views in other stripes ([`cover_across`]).
    let mut across = Vec::new();
    for word in words {
        let s = word % STRIPES;
        let mut g = take_timed(1 << s);
        while let Some(&(block, view)) = came.peek()
            && block < (word + 1) * 64
        {
            came.next();
            if g.absent.remove(block) && !view {
                g.foreign.insert(block);
            }
        }
        // The word's blocks that are neither clean nor known to be holes.
        let known = (g.clean.word(word) & !BESIDE.word(word) & !pages::PARTLY.word(word) | g.absent.word(word))
            & !OPENING.word(word)
            & !TOLD.word(word);
        let mut run: Option<(usize, usize)> = None;
        for block in BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit) {
            written.push(block);
            parts.push(WHOLE);
            if let Some((from, to)) = run
                && to != block
            {
                protect(&g, s, from, to, &mut across);
                run = None;
                // Others wait for the stripe: each run is done on its own,
                // and looked at anew below.
                drop(g);
                g = take_timed(1 << s);
            }
            // Opened by a fault that took no lock, or another view of such a
            // block's page, and not settled yet: told as written, and left as
            // it is (`OPENING`).
            if unsettled(block, block + 1) {
                if let Some((from, to)) = run.take() {
                    protect(&g, s, from, to, &mut across);
                }
                continue;
            }
            // Pages of it opened by write faults (`VICTORY_GUARD_PAGES`,
            // [`pages::asked`]): told by those pages alone, or whole and left
            // as it is while they are open, or as any other.
            if pages::PARTLY.any(block, block + 1) {
                if g.protected.contains(block)
                    && let Some((from, to)) = run.take()
                {
                    protect(&g, s, from, to, &mut across);
                }
                match pages::asked(&g, block, rest) {
                    pages::Asked::Parts(mask) => {
                        if let Some(told) = parts.last_mut() {
                            *told = mask;
                        }
                        continue;
                    }
                    pages::Asked::Whole => continue,
                    pages::Asked::AsAny => {}
                }
            }
            // Told as written by this, and read by the caller after.
            if BESIDE.take(block) {
                put_count(block).store(0, Relaxed);
            }
            if g.protected.contains(block) {
                // Read-only by way of another view of its page, or not clean
                // because one could not be made so. (Or clean, and bytes were
                // put in beside the guard: it stays.)
                if let Some((from, to)) = run.take() {
                    protect(&g, s, from, to, &mut across);
                }
                if g.clean.contains(block) {
                    continue;
                }
                if cover(&g, s, block, block + 1, &mut across) {
                    g.clean.insert(block);
                }
            } else if !g.foreign.contains(block) && !g.left_alone(block) && !g.rests(block, rest) {
                run = Some((run.map_or(block, |r| r.0), block + 1));
            } else if let Some((from, to)) = run.take() {
                protect(&g, s, from, to, &mut across);
            }
        }
        if let Some((from, to)) = run {
            protect(&g, s, from, to, &mut across);
        }
    }
    if !across.is_empty() {
        cover_across(across);
    }
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    written.into_iter().zip(parts).collect()
}

/// [`super::protect`] of blocks `[from, to)` of stripe `s`, `g` holding it.
fn protect(g: &Guards, s: usize, from: usize, to: usize, across: &mut Vec<usize>) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, s, from, to, across);
}

/// [`super::cover`] of blocks `[from, to)` of stripe `s`, `g` holding it,
/// for the pages whose other views lie in it too. A page with another view
/// in another stripe is not clean until [`cover_across`] has covered it:
/// its block goes to `across`.
fn cover(g: &Guards, s: usize, from: usize, to: usize, across: &mut Vec<usize>) -> bool {
    let (here, there): (Vec<_>, Vec<_>) = elsewhere(from * BLOCK, (to - from) * BLOCK)
        .into_iter()
        .partition(|(_, others)| others.iter().all(|&other| of(other / BLOCK) == s));
    let mut all = cover_pages(g, here);
    for (page, _) in there {
        let block = page / BLOCK;
        if g.protected.contains(block) {
            g.clean.remove(block);
            across.push(block);
            all = false;
        }
    }
    all
}

/// Blocks made read-only, and not clean, whose pages have other views in
/// other stripes: covered with every stripe of those held (their views looked
/// up again, with those held), and noted clean if every view is read-only
/// and the block is still guarded and not being opened.
fn cover_across(mut blocks: Vec<usize>) {
    blocks.sort_unstable();
    blocks.dedup();
    #[cfg(feature = "diagnostics")]
    COUNTS[3].fetch_add(blocks.len() as u64, Relaxed);
    let mut mask = blocks.iter().fold(0, |mask, &block| mask | bit(block));
    loop {
        let g = take_timed(mask);
        // (Not one with pages opened by faults since, `pages::PARTLY`: told
        // whole again at the next asking, which covers it then.)
        let views: Vec<(usize, Vec<usize>)> = blocks
            .iter()
            .filter(|&&block| g.protected.contains(block) && !unsettled(block, block + 1) && !pages::PARTLY.any(block, block + 1))
            .flat_map(|&block| elsewhere(block * BLOCK, BLOCK))
            .collect();
        let need = views.iter().flat_map(|(_, others)| others).fold(mask, |mask, &other| mask | bit(other / BLOCK));
        if need != mask {
            drop(g);
            mask = need;
            continue;
        }
        for (page, others) in views {
            let block = page / BLOCK;
            if cover_pages(&g, vec![(page, others)])
                && g.protected.contains(block)
                && !unsettled(block, block + 1)
                && !pages::PARTLY.any(block, block + 1)
            {
                g.clean.insert(block);
            }
        }
        return;
    }
}

/// Diagnostics, since the last line: takings of the guards shared, the
/// stripes they held, faults settled with several stripes held ([`ACROSS`]),
/// and blocks covered with several stripes held ([`cover_across`]).
#[cfg(feature = "diagnostics")]
static COUNTS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// [`COUNTS`], taken, for the waits line: per frame.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) -> String {
    let [takes, stripes, across, covers] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed) as f64 / frames);
    format!(
        "VICTORY_GUARD_SHARDS {}: {takes:.0} takings of {stripes:.0} stripes, {across:.1} faults settled and {covers:.1} blocks \
         covered across stripes",
        if on() { "on" } else { "off" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stripe is a word of blocks (4 MiB) in every 64 (256 MiB), and a
    /// range's stripes are its words', around past the 64th.
    #[test]
    fn stripes_follow_the_words() {
        assert_eq!([of(0), of(63), of(64), of(64 * 64), of(64 * 64 + 64), of(63 * 64 + 5)], [0, 0, 1, 0, 1, 63]);
        assert_eq!(bit(64 * 64 * 7 + 64 * 3 + 9), 1 << 3);
        assert_eq!(mask(5, 5), 0);
        assert_eq!(mask(0, 1), 1);
        assert_eq!(mask(60, 70), 0b11);
        assert_eq!(mask(63 * 64, 65 * 64), 1 << 63 | 1);
        assert_eq!(mask(64 * 64 + 1, 64 * 64 + 2), 1);
        assert_eq!(mask(10, 10 + 64 * 64), u64::MAX);
        assert_eq!(BitsOf(1 << 40 | 1 << 2 | 1 << 17).collect::<Vec<_>>(), vec![2, 17, 40], "the lowest first");
    }

    /// Takings of other stripes go on together; one of the same stripe, or
    /// the guards alone, waits.
    #[test]
    fn takings_of_other_stripes_go_on_together() {
        use std::time::Duration;
        // (Stripe 5's own lock held here, not the guards: no other thread's
        // taking of those, or another test's of the guards alone, waits for
        // this one while it waits for them.)
        let five = lock_stripe(5);
        let (tell, told) = std::sync::mpsc::channel();
        let other = {
            let tell = tell.clone();
            std::thread::spawn(move || {
                drop(take_only(1 << 6 | 1 << 7));
                tell.send(6).unwrap();
            })
        };
        assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(6), "another stripe is not waited for");
        other.join().unwrap();
        let same = std::thread::spawn(move || {
            drop(take_only(1 << 3 | 1 << 5));
            tell.send(5).unwrap();
        });
        assert!(told.recv_timeout(Duration::from_millis(200)).is_err(), "the same stripe waits");
        drop(five);
        assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(5));
        same.join().unwrap();
        let held = take(1 << 5);
        assert!(GUARDS.try_write().is_err(), "the guards alone wait for a holder of stripes");
        drop(held);
    }

    /// Takings of the same stripes in any order of asking never wait in a
    /// ring: each takes them the lowest first.
    #[test]
    fn takings_of_many_stripes_never_wait_in_a_ring() {
        let (tell, told) = std::sync::mpsc::channel();
        let threads: Vec<_> = [1u64 << 40 | 1 << 1, 1 << 1 | 1 << 2 | 1 << 40, 1 << 2 | 1 << 40]
            .into_iter()
            .map(|mask| {
                let tell = tell.clone();
                std::thread::spawn(move || {
                    for _ in 0..2_000 {
                        drop(take(mask));
                    }
                    tell.send(()).unwrap();
                })
            })
            .collect();
        for _ in 0..threads.len() {
            told.recv_timeout(std::time::Duration::from_secs(30)).expect("no ring of waits");
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }

    /// Blocks far from any test's memory (64 TiB on), in stripes `stripe`.
    fn far(stripe: usize, n: usize) -> usize {
        (1 << 30) + n * 64 * STRIPES + stripe * 64
    }

    /// A fault whose other view lies in another stripe is settled with both
    /// stripes held: the other view's clean note and the block's guard go,
    /// and both are settled. One in a stripe alone, by the holder of it.
    #[test]
    fn faults_are_settled_by_their_stripes() {
        let (block, other, alone) = (far(0, 0), far(5, 1), far(9, 2));
        assert_eq!([of(block), of(other), of(alone)], [0, 5, 9]);
        {
            let g = guards();
            for b in [block, other, alone] {
                g.protected.insert(b);
                g.clean.insert(b);
            }
        }
        // As a fault that took no lock leaves them (`open_unlocked`).
        for b in [block, alone] {
            assert!(!OPENING.swap_on(b));
        }
        TOLD.set(other);
        let at = std::time::Instant::now();
        push(Opened { block, at, others: vec![other], hot: None, took: true });
        push(Opened { block: alone, at, others: Vec::new(), hot: None, took: true });
        // (Or settled meanwhile by another test's taking of the guards.)
        drop(take(bit(alone)));
        assert!(!OPENING.any(alone, alone + 1), "settled by its stripe's holder");
        // (Another test's thread may be settling those across stripes: it
        // takes this one too, a moment later.)
        for _ in 0..1000 {
            drop(take(bit(block)));
            if !OPENING.any(block, block + 1) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(!OPENING.any(block, block + 1) && !TOLD.any(other, other + 1), "settled across stripes");
        let g = take(bit(block) | bit(other) | bit(alone));
        assert!(!g.protected.contains(block) && !g.clean.contains(block) && !g.protected.contains(alone));
        assert!(!g.clean.contains(other) && g.protected.contains(other), "the other view is told as written, and still guarded");
        drop(g);
        guards().protected.remove(other);
    }
}
