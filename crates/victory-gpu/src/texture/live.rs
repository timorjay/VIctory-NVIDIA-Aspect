//! The title's textures in use, by where their memory starts: where a mesh's
//! vertex stream read through a root view ends (`shadow/streams.rs`,
//! `VICTORY_STREAM_BOUND`). The title streams a model's vertices in beside
//! its textures, one after the other, so the next texture above a stream's
//! address is the end of the stream.
//!
//! In use: a staging buffer was made for it ([`super::staging`]) and the title
//! has not released it ([`super::forget`]); the sweep that lets a staging
//! buffer go leaves the texture here. A texture the index lacks (never
//! uploaded, or made before the index) only lets a stream run further, to
//! the next one it holds; a texture released is taken out at once, so its
//! memory never ends a stream after the title gave it to something else.
//!
//! Ported from SandBar-developer (GPL-3.0 as this repository), whose index
//! is one mutex every lookup takes; here a read-write lock the recording
//! threads share, taken for writing only when a texture comes or goes (the
//! two are looked at under the shared lock first).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;

struct Index {
    /// (start, resource), in order of start.
    by_start: BTreeSet<(u64, usize)>,
    /// Each resource's start.
    starts: BTreeMap<usize, u64>,
}

static LIVE: RwLock<Index> = RwLock::new(Index {
    by_start: BTreeSet::new(),
    starts: BTreeMap::new(),
});

/// A staging buffer was made for `resource`, whose memory starts at `start`.
pub(super) fn add(resource: usize, start: u64) {
    // (Made again after the sweep let it go, at the same place: nothing new.)
    if LIVE.read().unwrap_or_else(|e| e.into_inner()).starts.get(&resource) == Some(&start) {
        return;
    }
    let mut live = LIVE.write().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = live.starts.insert(resource, start) {
        live.by_start.remove(&(old, resource));
    }
    live.by_start.insert((start, resource));
}

/// The title released `resource`.
pub(super) fn remove(resource: usize) {
    if !LIVE.read().unwrap_or_else(|e| e.into_inner()).starts.contains_key(&resource) {
        return;
    }
    let mut live = LIVE.write().unwrap_or_else(|e| e.into_inner());
    if let Some(start) = live.starts.remove(&resource) {
        live.by_start.remove(&(start, resource));
    }
}

/// Where the first texture in use whose memory starts above `address` and
/// below `limit` starts.
pub(crate) fn next_after(address: u64, limit: u64) -> Option<u64> {
    next_in(&LIVE.read().unwrap_or_else(|e| e.into_inner()).by_start, address, limit)
}

/// Textures in use now.
#[cfg(feature = "diagnostics")]
pub(crate) fn count() -> usize {
    LIVE.read().unwrap_or_else(|e| e.into_inner()).starts.len()
}

/// [`next_after`] in `set`. A texture that starts at `address` itself
/// (memory read both as a stream and sampled) does not end the stream.
fn next_in(set: &BTreeSet<(u64, usize)>, address: u64, limit: u64) -> Option<u64> {
    set.range((address.saturating_add(1), 0)..)
        .next()
        .map(|&(start, _)| start)
        .filter(|&start| start < limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The next texture above an address, below a limit.
    #[test]
    fn the_next_texture_above_an_address_ends_its_stream() {
        let set: BTreeSet<(u64, usize)> = [(0x1000, 1), (0x5000, 2), (0x5000, 3), (0x9000, 4)].into();
        assert_eq!(next_in(&set, 0x2000, 0x10000), Some(0x5000));
        assert_eq!(next_in(&set, 0x1000, 0x10000), Some(0x5000));
        assert_eq!(next_in(&set, 0x5000, 0x10000), Some(0x9000));
        assert_eq!(next_in(&set, 0x5000, 0x9000), None, "not at the limit");
        assert_eq!(next_in(&set, 0x9000, u64::MAX), None);
        assert_eq!(next_in(&set, u64::MAX, u64::MAX), None);
    }

    /// A texture made again elsewhere moves; one released goes.
    #[test]
    fn textures_come_move_and_go() {
        // (Resources far from any a test elsewhere could add.)
        let (a, b) = (usize::MAX - 2, usize::MAX - 1);
        let base = 0xffff_0000_0000_0000u64;
        add(a, base + 0x1_0000);
        add(b, base + 0x3_0000);
        assert_eq!(next_after(base, base + 0x10_0000), Some(base + 0x1_0000));
        add(a, base + 0x5_0000);
        assert_eq!(next_after(base, base + 0x10_0000), Some(base + 0x3_0000));
        remove(b);
        assert_eq!(next_after(base, base + 0x10_0000), Some(base + 0x5_0000));
        remove(a);
        remove(a);
        assert_eq!(next_after(base, base + 0x10_0000), None);
    }
}
