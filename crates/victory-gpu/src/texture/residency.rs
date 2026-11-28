//! How much of a texture's memory is mapped, by 64 KiB block, with the
//! blocks asked about in batches ([`super::batched_residency`]).
//!
//! Ported from stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0002
//! (`native/kelvaroq-render/src/residency.rs`), adapted: the probe is given
//! the pages to ask about and answers for each, so that one question to the
//! kernel answers up to [`MAX_BATCH`] blocks, where [`super::mapped_bytes`]
//! put one question per block. The answers are those of the block-by-block
//! walk: the same page of each block is asked about (the one holding the
//! first byte of the range in that block), and with neither end mapped the
//! answer is none without a look at the blocks between.

/// The console's page, the unit the title maps its memory in.
pub(super) const BLOCK: usize = 64 << 10;
/// The kernel's page.
const PAGE: usize = 4096;
/// The most blocks asked about in one question.
pub(super) const MAX_BATCH: usize = 256;

/// Bytes of `[start, start + len)` whose block is mapped, one page asked
/// of each block: `probe` gets the pages' addresses (at most [`MAX_BATCH`])
/// and sets, for each, whether it is there.
pub(super) fn block_bytes(start: usize, len: usize, mut probe: impl FnMut(&[usize], &mut [bool])) -> u64 {
    let end = start.saturating_add(len);
    if start == end {
        return 0;
    }
    let mut asked = [0usize; MAX_BATCH];
    let mut there = [false; MAX_BATCH];
    let mut block = start & !(BLOCK - 1);
    let mut total = 0;
    while block < end {
        let mut n = 0;
        while n < MAX_BATCH && block < end {
            asked[n] = block.max(start) & !(PAGE - 1);
            n += 1;
            block = block.saturating_add(BLOCK);
        }
        there[..n].fill(false);
        probe(&asked[..n], &mut there[..n]);
        for (&at, &mapped) in asked[..n].iter().zip(&there[..n]) {
            if mapped {
                let base = at & !(BLOCK - 1);
                total += (base.saturating_add(BLOCK).min(end) - base.max(start)) as u64;
            }
        }
    }
    total
}

/// [`super::mapped_bytes`]' walk by block: none if neither the first nor
/// the last page is there; else the bytes of the blocks that are. The
/// first page's answer is also its block's (the walk asked about it
/// twice), and the last page is asked about only if the first is not
/// there. A measure of how much has arrived, not a promise that every byte
/// of it can be read.
pub(super) fn mapped_bytes(start: usize, len: usize, mut probe: impl FnMut(&[usize], &mut [bool])) -> u64 {
    let end = start.saturating_add(len);
    if start == end {
        return 0;
    }
    let first_end = (start | (BLOCK - 1)).saturating_add(1).min(end);
    let mut there = [false];
    probe(&[start & !(PAGE - 1)], &mut there);
    let first = if there[0] { (first_end - start) as u64 } else { 0 };
    if first_end == end {
        return first;
    }
    if !there[0] {
        probe(&[(end - 1) & !(PAGE - 1)], &mut there);
        if !there[0] {
            return 0;
        }
    }
    first + block_bytes(first_end, end - first_end, probe)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What [`super::super::mapped_bytes`] answered block by block: the
    /// ends first, then each block's page on its own.
    fn walk(start: usize, len: usize, there: impl Fn(usize) -> bool) -> u64 {
        let end = start + len;
        if len == 0 || (!there(start & !(PAGE - 1)) && !there((end - 1) & !(PAGE - 1))) {
            return 0;
        }
        let mut total = 0;
        let mut block = start & !(BLOCK - 1);
        while block < end {
            let (lo, hi) = (block.max(start), (block + BLOCK).min(end));
            if there(lo & !(PAGE - 1)) {
                total += (hi - lo) as u64;
            }
            block += BLOCK;
        }
        total
    }

    /// Every pattern of three blocks mapped or not, for ranges inside one
    /// block, across two and across three: the walk's answer, and the
    /// first page asked about once.
    #[test]
    fn batches_answer_as_the_walk_did() {
        let start = 13 * PAGE + 7;
        for len in [0, 47, BLOCK - start, BLOCK + 11, 2 * BLOCK + PAGE] {
            for mask in 0u32..8 {
                let there = |at: usize| mask & (1 << (at / BLOCK)) != 0;
                let mut seen = Vec::new();
                let got = mapped_bytes(start, len, |asked, out| {
                    seen.extend_from_slice(asked);
                    for (&at, out) in asked.iter().zip(out) {
                        *out = there(at);
                    }
                });
                assert_eq!(got, walk(start, len, there), "len {len}, mask {mask:03b}");
                assert_eq!(seen.iter().filter(|&&at| at == start - 7).count(), usize::from(len != 0));
            }
        }
    }

    /// Ranges of more blocks than one batch: both ends cut, holes kept
    /// across batches, and the pages asked about those of the walk.
    #[test]
    fn long_ranges_go_in_batches() {
        let start = BLOCK + 3 * PAGE + 19;
        let end = (MAX_BATCH + 7) * BLOCK + 71;
        let there = |at: usize| (at / BLOCK) % 5 != 2;
        let mut batches = Vec::new();
        let mut seen = Vec::new();
        let got = block_bytes(start, end - start, |asked, out| {
            batches.push(asked.len());
            seen.extend_from_slice(asked);
            for (&at, out) in asked.iter().zip(out) {
                *out = there(at);
            }
        });
        let (first, last) = (start / BLOCK, (end - 1) / BLOCK);
        assert_eq!(got, walk(start, end - start, there));
        assert_eq!(batches, [MAX_BATCH, last - first + 1 - MAX_BATCH]);
        assert_eq!(seen[0], start - 19);
        assert_eq!(seen[1..], ((first + 1)..=last).map(|b| b * BLOCK).collect::<Vec<_>>());
        assert_eq!(mapped_bytes(start, end - start, |asked, out| {
            for (&at, out) in asked.iter().zip(out) {
                *out = there(at);
            }
        }), got);
    }

    /// No bytes ask nothing; a range at the top of the address space is
    /// cut there.
    #[test]
    fn empty_and_top_ranges() {
        assert_eq!(block_bytes(17, 0, |_, _| panic!("asked")), 0);
        assert_eq!(mapped_bytes(17, 0, |_, _| panic!("asked")), 0);
        assert_eq!(block_bytes(usize::MAX, 1, |_, _| panic!("asked")), 0);
        assert_eq!(
            block_bytes(usize::MAX - 17, 128, |asked, out| {
                assert_eq!(asked, &[usize::MAX & !(PAGE - 1)]);
                out[0] = true;
            }),
            17
        );
    }
}
