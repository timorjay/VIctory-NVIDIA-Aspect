//! Diagnostics: the title's page mapping calls over memory that flights in
//! the air declared their shaders write.
//!
//! A page mapping call of a queue (`crate::queue`'s `copy_page_mappings`)
//! maps pool pages at the batches' addresses, or unmaps them, when it is
//! made (or, with `VICTORY_PAGE_MAP_ASIDE`, by a thread of ours soon after),
//! whatever is in the air. A flight's copy-back goes to title memory by
//! address when it lands: where a flight still in the air declared it writes
//! a range that is remapped meanwhile, what its shaders wrote over the old
//! pages would land in the new ones. On the console the call comes after the
//! queue's earlier work unless its flags ask not to wait for it (bit 1).
//!
//! Counted at the call, per frame ([`line`]): calls, the calls with bit 1 and
//! the flags seen, pages of 64 KiB mapped or unmapped, and of those the
//! pages that the declared writes of flights not landed touch, with the
//! bytes under them, the calls with any, the pages under the calling queue's
//! own flights, and the pages in calls with bit 1. The first calls of a run
//! with any are logged one by one, with the flights.

use super::{Order, finished, with};

/// Bytes per mapped page.
const PAGE: u64 = 64 << 10;

/// The individual calls logged in a run.
const LOGGED: u64 = 16;

/// Since the last frame line ([`line`]).
#[derive(Default)]
pub(super) struct Remaps {
    calls: u64,
    /// Calls with flags bit 1, and all flags seen.
    skip: u64,
    flags: u32,
    pages: u64,
    /// Calls with pages under flights, those pages, the bytes under them.
    over_calls: u64,
    over_pages: u64,
    over_bytes: u64,
    /// Of those pages: under the calling queue's own flights; in calls with
    /// bit 1.
    own_pages: u64,
    skip_pages: u64,
    logged: u64,
}

/// `ranges` in order, joined where they overlap or touch, none empty.
fn join(ranges: &mut Vec<(usize, usize)>) {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for &(from, to) in ranges.iter() {
        match out.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => out.push((from, to)),
        }
    }
    *ranges = out;
}

/// Of `spans` (address, bytes): the pages that `ranges` (in order, joined)
/// touch, and the bytes under them.
fn over(spans: &[(u64, u64)], ranges: &[(usize, usize)]) -> (u64, u64) {
    let (mut pages, mut bytes) = (0, 0);
    for &(at, len) in spans {
        let (from, to) = (at as usize, at.saturating_add(len) as usize);
        // The first page of the span not counted yet.
        let mut next = 0;
        let i = ranges.partition_point(|r| r.1 <= from);
        for r in ranges[i..].iter().take_while(|r| r.0 < to) {
            let (lo, hi) = (r.0.max(from) as u64, r.1.min(to) as u64);
            bytes += hi - lo;
            let (first, last) = ((lo / PAGE).max(next), (hi - 1) / PAGE);
            if last >= first {
                pages += last - first + 1;
                next = last + 1;
            }
        }
    }
    (pages, bytes)
}

/// The title queue at `q` maps or unmaps `spans` (address, bytes) of pages
/// with `flags`, now.
pub(crate) fn remapped(q: usize, spans: &[(u64, u64)], flags: u32) {
    let finished = finished();
    with(|o| {
        let calling = o.index(q);
        let (mut air, mut own) = (Vec::new(), Vec::new());
        for f in o.in_air(finished) {
            air.extend_from_slice(&f.written);
            if f.queue.is_some() && f.queue == calling {
                own.extend_from_slice(&f.written);
            }
        }
        join(&mut air);
        join(&mut own);
        let (pages, bytes) = over(spans, &air);
        let (own_pages, _) = over(spans, &own);
        let skip = flags & 2 != 0;
        if pages > 0 && o.remaps.logged < LOGGED {
            o.remaps.logged += 1;
            log_call(o, calling, spans, flags, finished, (pages, bytes));
        }
        let r = &mut o.remaps;
        r.calls += 1;
        r.skip += u64::from(skip);
        r.flags |= flags;
        r.pages += spans.iter().map(|s| s.1.div_ceil(PAGE)).sum::<u64>();
        r.over_calls += u64::from(pages > 0);
        r.over_pages += pages;
        r.over_bytes += bytes;
        r.own_pages += own_pages;
        if skip {
            r.skip_pages += pages;
        }
    });
}

/// One call with `over` (pages, bytes) under flights not landed, logged.
fn log_call(o: &Order, calling: Option<usize>, spans: &[(u64, u64)], flags: u32, finished: u64, over: (u64, u64)) {
    let flights: Vec<String> = o
        .in_air(finished)
        .filter(|f| {
            f.written.iter().any(|r| spans.iter().any(|s| r.0 < s.0.saturating_add(s.1) as usize && (s.0 as usize) < r.1))
        })
        .map(|f| format!("{} of {}", f.number, o.name(f.queue)))
        .collect();
    tracing::info!(
        "a page mapping call over shader writes declared by flights not landed: {} pages of {} under them ({} bytes), from \
         {:#x}, of {}, flags {flags:#x}; the flights: {}",
        over.0,
        spans.iter().map(|s| s.1.div_ceil(PAGE)).sum::<u64>(),
        over.1,
        spans.first().map_or(0, |s| s.0),
        o.name(calling),
        flights.join(", "),
    );
}

/// For the frame-rate line, if the title made any page mapping call.
pub(super) fn line(o: &mut Order, frames: f64) {
    let r = std::mem::take(&mut o.remaps);
    o.remaps.logged = r.logged;
    if r.calls == 0 {
        return;
    }
    let per = |n: u64| n as f64 / frames;
    tracing::info!(
        "page mapping calls per frame: {:.2} ({:.2} with flags bit 1, not waiting for earlier work; flags seen {:#x}), {:.1} \
         pages of 64 KiB mapped or unmapped; under shader writes declared by flights not landed: {:.2} pages, {:.1} KiB, in \
         {:.2} calls ({:.2} pages under the calling queue's own flights, {:.2} in calls with bit 1)",
        per(r.calls),
        per(r.skip),
        r.flags,
        per(r.pages),
        per(r.over_pages),
        per(r.over_bytes) / 1024.0,
        per(r.over_calls),
        per(r.own_pages),
        per(r.skip_pages),
    );
}

#[cfg(test)]
mod tests {
    use super::{PAGE, join, over};

    #[test]
    fn ranges_join_in_order() {
        let mut r = vec![(50, 60), (10, 20), (15, 30), (30, 40), (70, 70)];
        join(&mut r);
        assert_eq!(r, vec![(10, 40), (50, 60)]);
    }

    /// Pages are counted once each, however many ranges touch them; bytes
    /// are those under the ranges within the span.
    #[test]
    fn pages_under_ranges_count_once() {
        let p = PAGE as usize;
        // Two pages at 4p; ranges touching the first page twice and the
        // second once, and one beyond the span.
        let ranges = vec![(4 * p + 16, 4 * p + 32), (4 * p + 64, 5 * p + 8), (9 * p, 10 * p)];
        assert_eq!(over(&[(4 * PAGE, 2 * PAGE)], &ranges), (2, 16 + (p as u64 - 64) + 8));
        // Nothing under it.
        assert_eq!(over(&[(6 * PAGE, 2 * PAGE)], &ranges), (0, 0));
        // A range covering the whole span and more.
        assert_eq!(over(&[(9 * PAGE, PAGE)], &[(8 * p, 11 * p)]), (1, PAGE));
        assert_eq!(over(&[], &ranges), (0, 0));
    }
}
