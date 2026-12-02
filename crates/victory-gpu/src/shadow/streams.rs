//! Root views a mesh program reads its vertex streams through, bounded at
//! the next texture in use (`VICTORY_STREAM_BOUND`).
//!
//! A root view has no length, so its window is asked for without one
//! ([`super::find`] with a length of 1) and keeps the whole 4 MiB cell from
//! the ask on whatever `VICTORY_WINDOW_KB` says: the finer grid saved nothing
//! here. Upstream the 6 MB windows were mesh programs' vertex streams through
//! root views (354 mesh programs, all root views in slots 2 and 3), and the
//! title streams a model's vertices in beside its textures: a stream ends at
//! the next texture, half of them within 85 KB, all of them within 692 MB
//! against 2.8 GB of windows. With an index of the textures in use
//! (`crate::texture::live`) a stream's ask gets a length, to the next
//! texture, and its window is cut on the finer grid like any ask with one.
//!
//! Ported from SandBar-developer (GPL-3.0 as this repository): there, with
//! `VICTORY_WINDOW_KB=256` and `VICTORY_WINDOW_TAILS=1`, 24.7-25.6 fps against
//! 22.7-23.9, about 1 GB less video memory (RTX 3080, Series S).

use std::sync::Arc;

use super::{Shadow, WINDOW};

/// Whether a root shader resource view's ask is bounded at the next texture
/// in use (`VICTORY_STREAM_BOUND=1`; off by default; with `VICTORY_AB` naming
/// it, on and off while the title runs: each list keeps the copy its slot
/// was made with and brings that one up to date, and the memo of answers is
/// keyed by the window an ask names, so a stream asked for both ways only
/// lies in two windows for a while). Pays only with a grid finer than the
/// cell (`VICTORY_WINDOW_KB`): on the 4 MiB grid an ask with a length inside
/// the cell names the whole cell all the same.
pub(crate) fn on() -> bool {
    crate::asked!("VICTORY_STREAM_BOUND")
}

/// [`super::find`] for a root shader resource view at `address` (a mesh's
/// vertex stream, as a rule), which gives no length: with [`on`], an ask of
/// [`stream_len`] bytes when a texture in use starts after the address
/// within its cell and [`super::reach`] and the address is in no title
/// buffer; else, as before, an ask without a length. Counted for the frame
/// line ([`line`]).
pub(crate) fn find_stream(address: u64) -> Option<Arc<Shadow>> {
    stream(address, true)
}

/// [`find_stream`] for a look at the copy a root view was bound to (the
/// bytes its view begins early by, `draw.rs`): the same answer, not counted
/// as an ask again. (Asked without a length there, it made the cell's whole
/// window beside the stream's.)
pub(crate) fn find_stream_again(address: u64) -> Option<Arc<Shadow>> {
    stream(address, false)
}

fn stream(address: u64, count: bool) -> Option<Arc<Shadow>> {
    #[cfg(feature = "diagnostics")]
    let tally = |at: usize, n: u64| {
        if count {
            ASKS[at].add(n);
        }
    };
    #[cfg(not(feature = "diagnostics"))]
    let _ = count;
    #[cfg(feature = "diagnostics")]
    tally(ASKED, 1);
    if !on() {
        return asking(UNBOUNDED, || super::find(address, 1));
    }
    let limit = (address & !(WINDOW - 1)).checked_add(WINDOW + super::reach());
    let len = limit.and_then(|limit| stream_len(address, limit, crate::texture::live::next_after));
    let Some(len) = len else {
        #[cfg(feature = "diagnostics")]
        tally(NO_TEXTURE, 1);
        return asking(UNBOUNDED, || super::find(address, 1));
    };
    // A stream inside a title buffer reads the buffer's copy, as an ask
    // without a length finds it (asked with a length that runs past the
    // buffer's end, it would find a window instead).
    if super::in_buffer(address, 1).is_some() {
        #[cfg(feature = "diagnostics")]
        tally(IN_BUFFER, 1);
        return super::find(address, 1);
    }
    #[cfg(feature = "diagnostics")]
    {
        tally(STREAMS_BOUNDED, 1);
        tally(BOUNDED_BYTES, len);
        tally(UNBOUNDED_BYTES, limit.unwrap_or(address) - address);
    }
    asking(BOUNDED, || super::find(address, len))
}

/// The length a stream at `address` is asked for with: up to the next
/// texture `next(address, limit)` finds below `limit` (the end of the
/// address's cell and the reach), 64 KiB at least but not past `limit`;
/// `None` with no texture there.
fn stream_len(address: u64, limit: u64, next: impl Fn(u64, u64) -> Option<u64>) -> Option<u64> {
    let next = next(address, limit)?;
    Some((next - address).max(64 << 10).min(limit - address))
}

// What a stream's ask was, while it is under way: the windows it makes are
// counted by it ([`made`]).
const BOUNDED: usize = 1;
const UNBOUNDED: usize = 2;

#[cfg(feature = "diagnostics")]
thread_local! {
    static ASKING: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// `find` run as a stream's ask of kind `kind` ([`BOUNDED`], [`UNBOUNDED`]).
fn asking(kind: usize, find: impl FnOnce() -> Option<Arc<Shadow>>) -> Option<Arc<Shadow>> {
    #[cfg(feature = "diagnostics")]
    {
        ASKING.set(kind);
        let found = find();
        ASKING.set(0);
        found
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = kind;
        find()
    }
}

// The counts since the last frame line ([`ASKS`]): streams asked for, those
// bounded, those with no texture after them within the cell and the reach,
// those in title buffers, the bounded ones' bytes, and the bytes they would
// have read to the cell's end and the reach.
#[cfg(feature = "diagnostics")]
const ASKED: usize = 0;
#[cfg(feature = "diagnostics")]
const STREAMS_BOUNDED: usize = 1;
#[cfg(feature = "diagnostics")]
const NO_TEXTURE: usize = 2;
#[cfg(feature = "diagnostics")]
const IN_BUFFER: usize = 3;
#[cfg(feature = "diagnostics")]
const BOUNDED_BYTES: usize = 4;
#[cfg(feature = "diagnostics")]
const UNBOUNDED_BYTES: usize = 5;

/// Indexed by the constants above.
#[cfg(feature = "diagnostics")]
static ASKS: [crate::striped::Striped; 6] = [const { crate::striped::Striped::new() }; 6];

/// Windows made for streams' asks since the last frame line: bounded ones
/// and their bytes, others and theirs.
#[cfg(feature = "diagnostics")]
static MADE: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A window of `len` bytes was made (`loose`): counted if a stream's ask on
/// this thread made it.
#[cfg(feature = "diagnostics")]
pub(super) fn made(len: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    let at = match ASKING.get() {
        BOUNDED => 0,
        UNBOUNDED => 2,
        _ => return,
    };
    MADE[at].fetch_add(1, Relaxed);
    MADE[at + 1].fetch_add(len, Relaxed);
}

/// The frame line's: root views' streams asked for per frame over `frames`,
/// how many were bounded, the windows made for them. Nothing while none
/// was asked for.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let asks: [u64; 6] = std::array::from_fn(|i| ASKS[i].take());
    let made: [u64; 4] = std::array::from_fn(|i| MADE[i].swap(0, Relaxed));
    if asks[ASKED] == 0 {
        return;
    }
    let per = |n: u64| n as f64 / frames;
    let mb = |n: u64| n as f64 / 1e6 / frames;
    tracing::info!(
        "root views' streams per frame (VICTORY_STREAM_BOUND is {}): {:.0} asked, {:.0} ended at the next texture (reading \
         {:.1} MB against {:.1} MB to their cell's end and reach), {:.0} in title buffers, {:.0} with no texture after them \
         there; windows made for them {:.1} ({:.1} MB) bounded, {:.1} ({:.1} MB) not; {} textures in use indexed",
        if on() { "on" } else { "off" },
        per(asks[ASKED]),
        per(asks[STREAMS_BOUNDED]),
        mb(asks[BOUNDED_BYTES]),
        mb(asks[UNBOUNDED_BYTES]),
        per(asks[IN_BUFFER]),
        per(asks[NO_TEXTURE]),
        per(made[0]),
        mb(made[1]),
        per(made[2]),
        mb(made[3]),
        crate::texture::live::count(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream reaches to the next texture, 64 KiB at least and never past
    /// its cell and reach; with no texture there, it is asked for without a
    /// length.
    #[test]
    fn a_stream_reaches_to_the_next_texture() {
        let reach = 2 << 20;
        let at = 5 * WINDOW + 0x3000;
        let limit = 6 * WINDOW + reach;
        let next = |n: Option<u64>| {
            move |a: u64, l: u64| {
                assert_eq!((a, l), (at, limit));
                n
            }
        };
        assert_eq!(stream_len(at, limit, next(Some(at + 0x2_0000))), Some(0x2_0000));
        assert_eq!(stream_len(at, limit, next(Some(at + 0x100))), Some(64 << 10), "64 KiB at least");
        assert_eq!(stream_len(at, limit, next(None)), None);
        // (64 KiB at least, but not past the limit.)
        let near = 6 * WINDOW - 0x1000;
        assert_eq!(stream_len(near, 6 * WINDOW, |_, l| Some(l - 0x800)), Some(0x1000));
    }
}
