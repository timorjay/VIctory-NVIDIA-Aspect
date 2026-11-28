//! Copies whose card side lies in card memory the CPU maps
//! (`VICTORY_REBAR_COPIES_MB=<MiB>`; 0, the default: none).
//!
//! After stellarr-studio/kelvaroq (GPL-3.0-or-later), patch 0039
//! (`0039-rebar-copies.patch`, on fxceless/victory-fork f85101b), ported by
//! hand. There the copies shaders only read (the windows outside buffers,
//! 3.3 GB of them in a gameplay view, and the buffers the title made without
//! unordered access) lie in one buffer of a GPU upload heap (resizable BAR):
//! the CPU writes the title's bytes straight into it at the refresh, shaders
//! read it at the card's speed, and nothing is sent up before the
//! submission. Before it, the card was busy 80-93% of the prologue's heavy
//! frames reading those copies across the bus (RTX 5080, 4K, documentation
//! of patches 0038-0040). The CPU never reads that memory: about 30 MB/s,
//! measured there.
//!
//! This tree has the windows' half already (`VICTORY_WINDOWS_BAR_MB`). This
//! module adds the title buffers made without unordered access that are too
//! small to be copies in the card's own memory (`card_limits`' least size),
//! and, with `VICTORY_REBAR_WINDOWS=1`, windows outside buffers.
//!
//! What differs from the source, so that the CPU never reads such memory: a
//! copy here is a copy in the card's memory ([`super::cards`]) like any
//! other, two sides, the CPU's in the PC's memory (`Card::staging`, what the
//! copy's `data` maps) and the card's in the upload heap (`Shadow::buffer`).
//! Everything that reads a copy on the CPU reads the CPU's side, and what
//! shaders write (a title copy done on the card into such a buffer, or a
//! writable buffer placed over it, whose views find the innermost copy) is
//! found by the card's compare and fetched into the PC's memory by the card,
//! as for every copy in the card's memory. What is new is the send: while no
//! shader was ever declared to write the copy, a run its CPU side takes from
//! title memory is also written straight into the card's side
//! ([`through`]) and does not go up with the next submission. Once one is
//! (`Shadow::written`, set when the first list that writes it is recorded,
//! before that list's submission is prepared), every run goes up in the
//! queue's order, as for any copy in the card's memory: the card's compare,
//! the relay's merge (`Shadow::card_merge_relay`, which leaves out what is
//! still to go up), the lazy compare's forced pieces and the masks under
//! flights' writes all rest on that order.
//!
//! The same as for a copy with one side in the PC's memory (every copy below
//! `card_limits`' least size): a run written straight in changes what
//! submissions already in the air read there, which is title memory they do
//! not read while the title writes it.
//!
//! What it costs: the PC's memory a copy below that size takes today (its CPU
//! side), plus its bytes of the card's budget; and a refresh writes each run
//! twice, into the PC's memory and across the bus (streaming stores), where a
//! copy with one side took one write. What it saves: shaders read the copy at
//! the card's speed, not over the bus, and, against a copy in the card's own
//! memory (`VICTORY_CARD_BUFFERS_MIN_KB`), nothing to send. `VICTORY_WINDOWS_BAR_MB`'s
//! windows have one side only, so a shader declared to write one would have
//! its snapshot and copy-back read card memory; that is counted and said
//! (`MAPPED_WRITTEN`), not changed.
//!
//! Placement is read once (`VICTORY_REBAR_COPIES_MB`): a copy is placed when it
//! is made and keeps its place. Whether runs are written straight in is
//! [`queued`], read once too. On a system without GPU upload
//! heaps (Windows 10 19044) nothing is placed there and every copy is made as
//! before.

use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

/// The most bytes of copies' card sides in card memory the CPU maps
/// (`VICTORY_REBAR_COPIES_MB`; 0, the default: none). Read once.
pub(crate) fn most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let mb = std::env::var("VICTORY_REBAR_COPIES_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0).min(1 << 20);
        if mb > 0 {
            tracing::info!(
                mb,
                windows = windows(),
                "copies of title buffers made without unordered access, below the size of copies in the card's own memory, have their \
                 card side in card memory the CPU maps (VICTORY_REBAR_COPIES_MB; VICTORY_REBAR_WINDOWS for windows outside buffers)"
            );
        }
        mb << 20
    })
}

/// Whether windows outside buffers are placed there too
/// (`VICTORY_REBAR_WINDOWS=1`, with [`most`]; off by default). Read once.
/// `VICTORY_WINDOWS_BAR_MB` comes first: a window it takes has one side.
pub(crate) fn windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REBAR_WINDOWS").is_some_and(|v| v == "1"))
}

/// Whether the runs of such copies go up in the next submission as for any
/// copy in the card's memory, and not straight into the card's side
/// (`VICTORY_REBAR_QUEUED=1`; off by default). Read once, not flipped by
/// `VICTORY_AB`: a run that went by the queue is copied on the card when that
/// submission's sends run, after the next submission's refreshes may have
/// written the same bytes straight in, newer; the send would put the older
/// ones back. With the switch fixed, a copy's runs take one way or, once a
/// shader is declared to write it, the queue for good.
pub(crate) fn queued() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_REBAR_QUEUED").is_some_and(|v| v == "1"))
}

/// Bytes of card sides there, alive.
pub(super) static BYTES: AtomicU64 = AtomicU64::new(0);

/// Since the start: copies placed there, those turned down for room or
/// budget, and the times no buffer could be made there (no GPU upload heap).
/// Since the last line: bytes and runs written straight in, runs that went
/// up by the queue because shaders were declared to write the copy.
pub(super) static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// `VICTORY_WINDOWS_BAR_MB`'s windows (one side, in card memory the CPU
/// maps) that a shader was declared to write: their snapshot and copy-back
/// read that memory.
pub(super) static MAPPED_WRITTEN: AtomicU64 = AtomicU64::new(0);

/// A buffer of `size` bytes in card memory the CPU maps, for the card side
/// of a copy, if there is room: under [`most`], with a fifth of the card's
/// budget still free afterwards (as `VICTORY_WINDOWS_BAR_MB`'s windows).
/// Counted in [`BYTES`] when made; the copy gives them back when it goes.
pub(super) fn card_side(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let most = most();
    if most == 0 || size == 0 {
        return None;
    }
    let host = crate::host::host()?;
    if !host.card_ready() || !host.mapped_card_memory() {
        return None;
    }
    let budget = host.video_memory().map(|[budget, used, ..]| (budget, used));
    let alive = BYTES.fetch_add(size, Ordering::Relaxed);
    if !fits(size, alive, most, budget) {
        BYTES.fetch_sub(size, Ordering::Relaxed);
        STATS[1].fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Shaders may write it (a title copy on the card, a writable buffer placed
    // over it): unordered access, as the card's own copies have.
    match host.mapped_card_buffer(size, true) {
        Some(made) => {
            STATS[0].fetch_add(1, Ordering::Relaxed);
            Some(made)
        }
        None => {
            BYTES.fetch_sub(size, Ordering::Relaxed);
            STATS[2].fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

/// Whether a card side of `size` bytes fits: under `most` with `alive`
/// bytes there already, and with a fifth of the card's `budget` free after
/// it, `used` of it in use (unknown: no such limit).
fn fits(size: u64, alive: u64, most: u64, budget: Option<(u64, u64)>) -> bool {
    alive.checked_add(size).is_some_and(|n| n <= most) && budget.is_none_or(|(budget, used)| used.saturating_add(size) <= budget / 10 * 8)
}

/// Writes `runs` of the CPU's side `data` into the card's side `bar`, both
/// maps of the copy at its offsets, by streaming stores (the card's side is
/// write-combined, and never read here).
///
/// # Safety
/// The runs lie inside both maps, which do not overlap; nothing else writes
/// either there now (the parts of a refresh lie apart).
pub(super) unsafe fn through(data: *const u8, bar: *mut u8, runs: &[(usize, usize)]) {
    let mut bytes = 0;
    for &(a, b) in runs {
        // SAFETY: the caller's.
        unsafe { crate::safecopy::stream_copy(bar.add(a), data.add(a), b - a) };
        bytes += b - a;
    }
    // Out of this thread's buffers before the submission that reads them is
    // put on the queue.
    crate::safecopy::stream_fence();
    STATS[3].fetch_add(bytes as u64, Ordering::Relaxed);
    STATS[4].fetch_add(runs.len() as u64, Ordering::Relaxed);
}

/// The frame line, while [`most`] is set.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    if most() == 0 {
        return;
    }
    let take = |i: usize| STATS[i].swap(0, Ordering::Relaxed) as f64 / frames;
    let (bytes, runs, written) = (take(3), take(4), take(5));
    tracing::info!(
        "copies with their card side in card memory the CPU maps (VICTORY_REBAR_COPIES_MB={}): {} placed since the start, {} MB alive, \
         {} turned down for room, {} not made (no GPU upload heap: Windows 10 19044 has none); per frame {:.2} MB in {:.0} runs \
         written straight in, {:.0} runs sent by the queue for copies shaders were declared to write (VICTORY_REBAR_QUEUED is {})",
        most() >> 20,
        STATS[0].load(Ordering::Relaxed),
        BYTES.load(Ordering::Relaxed) >> 20,
        STATS[1].load(Ordering::Relaxed),
        STATS[2].load(Ordering::Relaxed),
        bytes / (1 << 20) as f64,
        runs,
        written,
        if queued() { "on: every run goes by the queue" } else { "off" },
    );
}

#[cfg(test)]
mod tests {
    use super::fits;

    /// A card side fits under the bytes asked for and while a fifth of the
    /// card's budget stays free; with the budget unknown only the first
    /// counts.
    #[test]
    fn a_card_side_fits_under_the_most_and_a_fifth_of_the_budget_free() {
        const MB: u64 = 1 << 20;
        assert!(fits(MB, 0, MB, None));
        assert!(!fits(MB, 1, MB, None));
        assert!(fits(MB, 9 * MB, 10 * MB, Some((10_000 * MB, 7_999 * MB))));
        assert!(!fits(MB, 9 * MB, 10 * MB, Some((10_000 * MB, 8_000 * MB))));
        assert!(fits(64 << 10, 0, u64::MAX, Some((10_000 * MB, 0))));
        assert!(!fits(1, u64::MAX, u64::MAX, None));
    }
}
