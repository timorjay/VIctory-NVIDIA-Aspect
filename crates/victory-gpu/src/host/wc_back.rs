//! The steps of a submission that read title memory on the CPU where what
//! shaders wrote was left on the card (`crate::wc`, `VICTORY_WC_NO_BACK`):
//! counted (`VICTORY_WC_READS`), and with `VICTORY_WC_BACK_ON_READ` brought
//! back into title memory before the steps run (`crate::wc::back_on_read`).
//!
//! Those ranges are never declared, so no flight's list of what it writes
//! holds them, and nothing of [`late_blocked`] waits for them: a title
//! buffer copy, a fill of upload memory, a texture's memory or vertices
//! expanded take the title's older bytes at once. The look here is the one
//! [`blocked_by`] makes, against the book of what is left instead.

use std::sync::Arc;

use super::*;
use crate::shadow::Shadow;
use crate::wc::Read;

/// Fetched and merged a page at a time: a read is cut to whole pages of
/// title memory (so is what is struck from the book).
const PAGE: usize = 4096;

/// Diagnostics (plan item M5, `VICTORY_CACHED_READS`): the steps of `runs`
/// that read title memory on the CPU where big declared ranges of cached
/// GPU-noncoherent memory came back lately (`crate::wc::class`), counted
/// as [`Host::wc_reads`] counts those that land on what is left on the
/// card. Nothing waits and nothing is fetched. Refreshes of other copies
/// are not looked at: what came back is in title memory, and the book does
/// not say which copy it came from.
#[cfg(feature = "diagnostics")]
pub(super) fn cached_reads(runs: &[&HostList]) {
    if !crate::wc::class::reads_counted() {
        return;
    }
    let Some(flat) = crate::wc::class::back_flat() else {
        return;
    };
    for list in runs {
        let deferred = list.deferred();
        for (i, step) in deferred.copies.iter().enumerate() {
            let (read, from, to) = match step {
                &Step::Copy(_, src, len) => (Read::Copy, src, src + len),
                &Step::Fill(_, src, len, _) if !deferred.direct.kept(i) => (Read::Fill, src, src + len),
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    (Read::Texture, at, at + len)
                }
                Step::Placed(p) if p.source_on_cpu() => (Read::Placed, p.src, p.src + p.len),
                &Step::Host(_, (from, to)) if from < to => (Read::Host, from, to),
                _ => continue,
            };
            crate::wc::class::seen_in(&flat, read, from, to);
        }
    }
}

impl Host {
    /// Before the steps of `runs` are done, with the submission lock held
    /// (`submitted` its value): the reads among them that land on what is
    /// left on the card are counted, and with [`crate::wc::back_on_read`]
    /// the flights in the air are settled and those pages fetched and merged
    /// into title memory. Whether flights were settled.
    pub(super) fn wc_reads(&self, submitted: &mut u64, runs: &[&HostList]) -> bool {
        if !crate::wc::reads_counted() {
            return false;
        }
        let Some(flat) = crate::wc::left_flat() else {
            return false;
        };
        let back = crate::wc::back_on_read();
        // What is read, by title address (joined below).
        let mut read: Vec<(usize, usize)> = Vec::new();
        let note = |kind: Read, from: usize, to: usize, read: &mut Vec<(usize, usize)>| {
            if crate::wc::touches(&flat, from, to) {
                crate::wc::seen(kind, crate::wc::left_bytes(&flat, from, to));
                read.push((from, to));
            }
        };
        // Refreshes of other host copies over what is left: per copy, the
        // span of what is refreshed (a flush brings that much up to date).
        let mut spans: ByCopy<(Arc<Shadow>, usize, usize)> = ByCopy::default();
        for list in runs {
            let deferred = list.deferred();
            for (i, step) in deferred.copies.iter().enumerate() {
                match step {
                    &Step::Copy(_, src, len) => note(Read::Copy, src, src + len, &mut read),
                    // (Not one shown on its host copy: `direct`.)
                    &Step::Fill(_, src, len, _) if !deferred.direct.kept(i) => note(Read::Fill, src, src + len, &mut read),
                    Step::Texture(staging) => {
                        let (at, len) = staging.memory();
                        note(Read::Texture, at, at + len, &mut read);
                    }
                    Step::Placed(p) if p.source_on_cpu() => note(Read::Placed, p.src, p.src + p.len, &mut read),
                    &Step::Host(_, (from, to)) if from < to => note(Read::Host, from, to, &mut read),
                    Step::Refresh(shadow, address, len) if crate::wc::touches(&flat, *address, *address + *len) => {
                        let span = spans.entry(Arc::as_ptr(shadow) as usize).or_insert_with(|| (shadow.clone(), *address, *address + *len));
                        (span.1, span.2) = (span.1.min(*address), span.2.max(*address + *len));
                    }
                    _ => {}
                }
            }
        }
        // Of a refresh, only what other copies left counts: what the copy
        // itself left is in its card side, which the refresh brings the
        // title's newer pages to (the risk `crate::wc` names "mixed pages").
        let mut wanted: Vec<(Arc<Shadow>, usize, usize)> = Vec::new();
        for (shadow, from, to) in spans.into_values() {
            let others: Vec<(Arc<Shadow>, usize, usize)> =
                crate::wc::left_in(from, to).into_iter().filter(|(s, ..)| s.id() != shadow.id()).collect();
            if !others.is_empty() {
                crate::wc::seen(Read::Refresh, others.iter().map(|(_, a, b)| (b - a) as u64).sum());
                wanted.extend(others);
            }
        }
        if !back || (read.is_empty() && wanted.is_empty()) {
            return false;
        }
        read.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::with_capacity(read.len());
        for (from, to) in read {
            let (from, to) = (from / PAGE * PAGE, to.div_ceil(PAGE) * PAGE);
            match joined.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => joined.push((from, to)),
            }
        }
        for (from, to) in joined {
            wanted.extend(crate::wc::left_in(from, to));
        }
        // (The copies of what was read let go since.)
        if wanted.is_empty() {
            return false;
        }
        let waiting = std::time::Instant::now();
        // What the flights in the air write is on the card's side once they
        // have run, and the merge below writes the CPU's side, which a
        // flight's landing writes too.
        self.settle(submitted, WHY_READ);
        let (pages, written) = self.fetch_left(submitted, wanted);
        crate::wc::fetched(pages, written, waiting.elapsed().as_micros() as u64);
        true
    }

    /// Fetches `wanted` (copies in the card's memory and title ranges of
    /// them left on the card), cut to whole pages and to each copy, from
    /// the copies' card side, with one wait for the card, and merges what
    /// differs from the CPU's side into title memory as the relay's landing
    /// does (`Shadow::card_merge_relay`: but for what the CPU's side holds
    /// that has not gone up yet). Nothing may be in the air. The ranges
    /// fetched are struck from the book. Returns the pages fetched and the
    /// bytes written to title memory.
    fn fetch_left(&self, submitted: &mut u64, wanted: Vec<(Arc<Shadow>, usize, usize)>) -> (u64, u64) {
        // The copy, the offsets in it, where the bytes come down.
        let mut pieces: Vec<(Arc<Shadow>, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        for (shadow, from, to) in wanted {
            let (start, len) = shadow.span();
            let (start, len) = (start as usize, len as usize);
            if !shadow.carded() || from >= to {
                continue;
            }
            let (lo, hi) = ((from / PAGE * PAGE).max(start) - start, (to.div_ceil(PAGE) * PAGE).min(start + len) - start);
            if lo >= hi {
                continue;
            }
            // (Pieces of one copy that touch were joined in the book.)
            pieces.push((shadow, lo, hi, total));
            total += (hi - lo) as u64;
        }
        if pieces.is_empty() {
            return (0, 0);
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return (0, 0);
        };
        if let Some(size) = fetch_room(work.fetched.as_ref().map(|f| f.2), total, &mut work.fetched_big, now_ms()) {
            work.fetched = None;
            work.fetched = self.shared_buffer(size).map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((fetched, data, _)) = &work.fetched else {
            tracing::warn!(total, "no memory to fetch what shaders left on the card (VICTORY_WC_BACK_ON_READ)");
            return (0, 0);
        };
        let (allocator, list) = &work.fetch;
        // SAFETY: the list's last run was waited for (as `card_back`'s); live
        // buffers; the fence and event are ours, under the submission lock.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(allocator, None)?;
                for (shadow, lo, hi, at, ..) in &pieces {
                    list.CopyBufferRegion(fetched, *at, &shadow.buffer, *lo as u64, (hi - lo) as u64);
                }
                list.Close()?;
                // In the order of the queue, as the relay's fetches: every
                // send of title bytes so far is ahead of this fetch.
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                sender::drain();
                card_time::execute(&self.queue, card_time::FETCH, &[Some(list.cast()?)]);
                let after = *order;
                drop(order);
                self.card_sent();
                *submitted += 1;
                self.queue.Signal(&self.fence, *submitted)?;
                self.fence.SetEventOnCompletion(*submitted, self.event)?;
                let was_working = working(false);
                let waiting = std::time::Instant::now();
                WaitForSingleObject(self.event, INFINITE);
                stood(waiting);
                working(was_working);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => {
                tracing::warn!(error = %e, "what shaders left on the card could not be fetched (VICTORY_WC_BACK_ON_READ)");
                return (0, 0);
            }
        };
        let (mut pages, mut written) = (0u64, 0u64);
        let mut title = Vec::new();
        for (shadow, lo, hi, at) in &pieces {
            // SAFETY: the mapping of the fetched bytes, `total` of them; the
            // copy into it has run.
            let gpu = unsafe { std::slice::from_raw_parts((*data + *at as usize) as *const u8, hi - lo) };
            // A page at a time, as the merge reads and puts title memory.
            let mut o = 0;
            while o < gpu.len() {
                let n = PAGE.min(gpu.len() - o);
                written += shadow.card_merge_relay(lo + o, &gpu[o..o + n], after, &mut title) as u64;
                o += n;
            }
            pages += (hi - lo).div_ceil(PAGE) as u64;
            // What was fetched of the copy: the pages that hold the range.
            let start = shadow.span().0 as usize;
            crate::wc::brought_back(shadow.id(), start + lo, start + hi);
        }
        COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
        (pages, written)
    }
}
