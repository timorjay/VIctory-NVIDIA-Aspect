//! Copies that bring pieces of copies in the card's memory down, joined
//! where they follow each other (`VICTORY_RELAY_COPY_RUNS=1`; off by
//! default; with `VICTORY_AB` naming it, on and off while the title runs).
//!
//! The relay's fetch (`Host::relay_land`) and the landing of a plan
//! (`Host::card_done`) record one `CopyBufferRegion` per flagged 64 KiB
//! piece, in the order the pieces were gathered, each into the next bytes
//! of the fetch buffer: two flagged pieces side by side in one copy are
//! two copies of 64 KiB whose sources and destinations both follow each
//! other. With the switch such a run is one copy. The bytes that come down,
//! and where they land in the fetch buffer, are the same; the pieces stay
//! as they were for everything that reads them afterwards (the merges into
//! title memory, `torn`'s hashes, `upcheck`, the traffic notes): only the
//! recording is joined.
//!
//! From stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0032
//! (`contiguous-readback-copies`, `relay_copy_runs`). Not measured there in
//! the title; the gain is calls into the runtime on the landing thread and
//! copy commands for the card. Compare the landing's time with
//! `VICTORY_AB=23,VICTORY_RELAY_COPY_RUNS`; the frame line below says how
//! many copies became how many.

use std::sync::atomic::{AtomicU64, Ordering};

/// Whether adjacent copies are joined.
pub(super) fn on() -> bool {
    crate::asked!("VICTORY_RELAY_COPY_RUNS")
}

/// Since the last frame-rate line: copies asked for, copies recorded.
static STATS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The copies to record for `pieces`, each `(source, from, to, at)`: bytes
/// `[from, to)` of the source buffer `source` (any key that is equal for
/// the same buffer) into the fetch buffer at `at`. Each copy is
/// `(the first piece's index, from, to, at)`: with `join`, the pieces that
/// follow one another in both buffers (the same source, the next one's
/// `from` this one's `to`, its `at` this one's `at` plus its bytes) as one
/// copy; else one copy per piece. Order and holes are kept.
pub(super) fn runs<K: PartialEq + Copy>(pieces: impl IntoIterator<Item = (K, usize, usize, u64)>, join: bool) -> Vec<(usize, usize, usize, u64)> {
    let mut out: Vec<(usize, usize, usize, u64)> = Vec::new();
    let mut last: Option<K> = None;
    let mut asked = 0u64;
    for (i, (source, from, to, at)) in pieces.into_iter().enumerate() {
        asked += 1;
        if join
            && let (Some(key), Some(run)) = (last, out.last_mut())
            && key == source
            && run.2 == from
            && run.3.checked_add((run.2 - run.1) as u64) == Some(at)
        {
            run.2 = to;
            continue;
        }
        last = Some(source);
        out.push((i, from, to, at));
    }
    STATS[0].fetch_add(asked, Ordering::Relaxed);
    STATS[1].fetch_add(out.len() as u64, Ordering::Relaxed);
    out
}

/// For the frame-rate line (`split_line`): the copies of the fetches.
#[cfg(feature = "diagnostics")]
pub(super) fn line(frames: f64) {
    let [asked, made] = [0, 1].map(|i| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if asked > 0.0 {
        tracing::info!(
            "copies bringing pieces of the card's memory down per frame: {asked:.0} pieces in {made:.0} copies (VICTORY_RELAY_COPY_RUNS is {})",
            if on() { "on" } else { "off" },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::runs;

    /// The bytes come down where they did, one copy per piece or joined:
    /// adjacent pieces of one source to adjacent places are one copy;
    /// another source, a hole in either buffer, or a step back are not.
    #[test]
    fn joined_copies_bring_the_same_bytes_down() {
        let sources = [[1u8, 2, 3, 4, 5, 6, 7, 8], [11, 12, 13, 14, 15, 16, 17, 18]];
        let pieces = [
            (0usize, 0, 2, 0u64),
            (0, 2, 4, 2),
            (1, 4, 6, 4),
            (1, 6, 7, 8),
            (1, 0, 2, 9),
            (0, 3, 5, 0),
        ];
        for (join, calls) in [(false, 6), (true, 5)] {
            let mut bytes = [0xff; 11];
            let copies = runs(pieces, join);
            for &(i, from, to, at) in &copies {
                let at = at as usize;
                bytes[at..at + to - from].copy_from_slice(&sources[pieces[i].0][from..to]);
            }
            assert_eq!(copies.len(), calls);
            assert_eq!(bytes, [4, 5, 3, 4, 15, 16, 0xff, 0xff, 17, 11, 12]);
        }
        // The first two joined, from the first piece on.
        assert_eq!(runs(pieces, true)[0], (0, 0, 4, 0));
        // An end past the last byte is no run.
        assert_eq!(runs([(0, 0, 1, u64::MAX), (0, 1, 2, 0)], true).len(), 2);
        // Three in a row are one.
        assert_eq!(runs([(7, 0, 4, 8), (7, 4, 8, 12), (7, 8, 9, 16)], true), vec![(0, 0, 9, 8)]);
        assert!(runs(std::iter::empty::<(u8, usize, usize, u64)>(), true).is_empty());
    }
}
