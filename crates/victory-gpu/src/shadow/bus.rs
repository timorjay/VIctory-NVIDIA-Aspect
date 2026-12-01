//! Diagnostics: the host copies the card reads that lie in the PC's memory,
//! where every read a shader or the input stage does crosses the bus.
//!
//! In the player's session of 1 Dec the card used 4.6 GB of the PC's memory
//! ("shared"), most of it the copies of title memory: windows outside
//! buffers (3.6 GB, custom heap, write-back, `D3D12_MEMORY_POOL_L0`,
//! `Host::shared_buffer`), the CPU sides of the copies in the card's memory
//! (about 1 GB, read only by the sends' copies) and the lists' scratch
//! (upload heap, constants filled at submission). Draws read the windows
//! directly: vertices, indices, constants and root views the title takes from
//! its own allocator. The card does not keep such reads in its L2 (El1xr
//! feedcard: the same 64 KiB read 16 times 25x slower than from video memory;
//! `docs/cpu-research/06-direct-host-memory.md`), so a range read by many
//! draws crosses the bus each time, at the bus's latency, whatever the
//! resolution: a card busy all the time at a fraction of its power, as the
//! resolution check of 1 Dec found.
//!
//! What this counts, per frame, by kind (windows, title buffers) and by where
//! the buffer shaders read lies (the PC's memory, the card's):
//!
//! - the refreshes lists declare (every range a draw or dispatch reads: vertex
//!   and index buffers, constants, root and table views, indirect arguments),
//!   once a list, and their bytes. A root view asks to its copy's end, so the
//!   bytes are an upper bound of what is read;
//! - the copies read in the frame, each once however many lists read it, and
//!   their bytes: the PC's memory the frame's draws read from at most.
//!
//! And at each line, of the windows alive in the PC's memory and on the
//! card: those read in the line's frames, and those read in nine frames of
//! ten or more ("hot"), with their bytes and the bytes between the lowest and
//! highest address asked of them. The hot windows' bytes in the PC's memory
//! are what `VICTORY_CARD_WINDOWS_MB` would need to take the frame's reads
//! off the bus.
//!
//! Where a buffer lies is asked of the buffer once
//! (`ID3D12Resource::GetHeapProperties`): an upload or read-back heap, or a
//! custom heap in `D3D12_MEMORY_POOL_L0`, is the PC's memory; a default heap,
//! a GPU upload heap or `D3D12_MEMORY_POOL_L1` the card's. Title memory used
//! in place (`crate::inplace`) is the PC's too.
//!
//! What this does not see: the lists' scratch the copystat line counts as
//! title copies (constants filled into upload memory, read once a draw), and
//! how much of a bound range a shader actually reads. The bus's own count is
//! the card's: `nvidia-smi dmon -s t` gives the bytes it received over PCIe
//! a second (`rxpci`), which this line's numbers can be held against.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_HEAP_TYPE_READBACK, D3D12_HEAP_TYPE_UPLOAD, D3D12_MEMORY_POOL_L0,
    ID3D12Resource,
};

use super::Shadow;

/// Of a copy: where its buffer lies, once asked, and the frames it was
/// read in.
#[derive(Default)]
pub(super) struct Seen {
    /// Whether the buffer shaders read lies in the PC's memory.
    over_bus: OnceLock<bool>,
    /// The frame it was last read in, plus one (0: never).
    frame: AtomicU64,
    /// Frames it was read in since the last line (of a window; a title
    /// buffer's is not looked at).
    frames: AtomicU32,
}

/// Whether `buffer` lies in the PC's memory: an upload or read-back heap, or
/// a custom heap in the PC's memory pool (`D3D12_MEMORY_POOL_L0`, what
/// `Host::shared_buffer` and heaps opened on title memory are). A buffer
/// whose heap cannot be asked (a reserved one) is counted as the card's.
fn in_pc_memory(buffer: &ID3D12Resource) -> bool {
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: fills our structure; the flags are not asked for.
    if unsafe { buffer.GetHeapProperties(Some(&raw mut heap), None) }.is_err() {
        return false;
    }
    pc_heap(&heap)
}

/// [`in_pc_memory`] by the heap's properties.
fn pc_heap(heap: &D3D12_HEAP_PROPERTIES) -> bool {
    match heap.Type {
        D3D12_HEAP_TYPE_UPLOAD | D3D12_HEAP_TYPE_READBACK => true,
        D3D12_HEAP_TYPE_CUSTOM => heap.MemoryPoolPreference == D3D12_MEMORY_POOL_L0,
        _ => false,
    }
}

impl Shadow {
    /// Whether the buffer shaders read lies in the PC's memory, asked once.
    fn over_bus(&self) -> bool {
        *self.bus.over_bus.get_or_init(|| in_pc_memory(&self.buffer))
    }
}

/// Since the last line, per kind (windows, title buffers) and place (the
/// PC's memory, the card's), four each: refreshes, their bytes, copies read
/// in a frame (once a frame each), their bytes.
static READS: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// The first of [`READS`]' four counters of a copy.
fn slot(window: bool, over_bus: bool) -> usize {
    (usize::from(!window) * 2 + usize::from(!over_bus)) * 4
}

/// A list's submission brings `len` bytes of `shadow` up to date for its
/// draws (`HostList::run_deferred`, on the thread that prepares it).
pub(crate) fn refreshed(shadow: &Shadow, len: usize) {
    let at = slot(shadow.window, shadow.over_bus());
    READS[at].fetch_add(1, Relaxed);
    READS[at + 1].fetch_add(len as u64, Relaxed);
    let frame = crate::frame::current() + 1;
    // (Read first: most refreshes find the copy read in this frame already.)
    if shadow.bus.frame.load(Relaxed) != frame && shadow.bus.frame.swap(frame, Relaxed) != frame {
        shadow.bus.frames.fetch_add(1, Relaxed);
        READS[at + 2].fetch_add(1, Relaxed);
        READS[at + 3].fetch_add(shadow.len, Relaxed);
    }
}

/// Of windows in one place: alive, read in the line's frames, read in nine
/// frames of ten or more; each a count, the bytes, and the bytes between the
/// lowest and highest address asked of them.
#[derive(Default)]
struct Census([[u64; 3]; 3]);

impl Census {
    fn add(&mut self, class: usize, len: u64, asked: u64) {
        let c = &mut self.0[class];
        c[0] += 1;
        c[1] += len;
        c[2] += asked;
    }

    fn text(&self) -> String {
        let mb = |b: u64| b >> 20;
        let [alive, read, often] = &self.0;
        format!(
            "{} alive {} MB ({} MB asked), {} read {} MB ({} MB asked), {} hot {} MB ({} MB asked)",
            alive[0],
            mb(alive[1]),
            mb(alive[2]),
            read[0],
            mb(read[1]),
            mb(read[2]),
            often[0],
            mb(often[1]),
            mb(often[2])
        )
    }
}

/// Whether a copy read in `seen` of `frames` frames is hot: nine of ten or
/// more.
fn hot(seen: u64, frames: u64) -> bool {
    seen > 0 && seen * 10 >= frames * 9
}

/// The line, with the copystat lines: `frames` presented since the last.
pub(crate) fn line(frames: f64) {
    let per = |i: usize| READS[i].swap(0, Relaxed) as f64 / frames;
    let mb = |b: f64| b / f64::from(1u32 << 20);
    let part = |window: bool, over_bus: bool| {
        let at = slot(window, over_bus);
        let [n, bytes, copies, copy_bytes] = [0, 1, 2, 3].map(|i| per(at + i));
        format!("{n:.0} refreshes {:.0} MB, {copies:.0} copies {:.0} MB", mb(bytes), mb(copy_bytes))
    };
    let (windows_pc, windows_card) = (part(true, true), part(true, false));
    let (buffers_pc, buffers_card) = (part(false, true), part(false, false));
    // The windows alive, by place. (Under the shared lock: recording threads
    // take it too, and wait only for a window made or let go.)
    let whole = frames.round().max(1.0) as u64;
    let mut census = [Census::default(), Census::default()];
    {
        let map = super::LOOSE.read().unwrap_or_else(|e| e.into_inner());
        for shadow in map.values() {
            let seen = u64::from(shadow.bus.frames.swap(0, Relaxed));
            let (lo, hi) = (shadow.asked[0].load(Relaxed), shadow.asked[1].load(Relaxed));
            let asked = hi.saturating_sub(lo).min(shadow.len);
            let c = &mut census[usize::from(!shadow.over_bus())];
            c.add(0, shadow.len, asked);
            if seen > 0 {
                c.add(1, shadow.len, asked);
            }
            if hot(seen, whole) {
                c.add(2, shadow.len, asked);
            }
        }
    }
    tracing::info!(
        "the card's reads of host copies per frame: windows in the PC's memory {windows_pc}; windows on the card \
         {windows_card}; title buffers in the PC's memory {buffers_pc}; title buffers on the card {buffers_card}. Windows \
         over {whole} frames (hot: read in nine of ten): in the PC's memory {}; on the card {}",
        census[0].text(),
        census[1].text()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_MEMORY_POOL_L1,
    };

    /// Upload, read-back and custom heaps in the PC's pool are the PC's
    /// memory; default, GPU upload and custom heaps in the card's pool are
    /// not.
    #[test]
    fn heaps_in_the_pcs_memory_are_told_apart() {
        let of = |kind, pool| D3D12_HEAP_PROPERTIES {
            Type: kind,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: pool,
            ..Default::default()
        };
        assert!(pc_heap(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }));
        assert!(pc_heap(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() }));
        assert!(pc_heap(&of(D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0)));
        assert!(!pc_heap(&of(D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L1)));
        assert!(!pc_heap(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }));
        assert!(!pc_heap(&D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_GPU_UPLOAD, ..Default::default() }));
    }

    /// Each kind and place has four counters of its own.
    #[test]
    fn the_counters_do_not_overlap() {
        let mut at: Vec<usize> = [(true, true), (true, false), (false, true), (false, false)]
            .iter()
            .map(|&(window, over)| slot(window, over))
            .collect();
        at.sort_unstable();
        assert_eq!(at, [0, 4, 8, 12]);
    }

    /// Hot is nine frames of ten or more, and never a copy not read.
    #[test]
    fn hot_is_nine_frames_of_ten() {
        assert!(hot(9, 10));
        assert!(hot(10, 10));
        assert!(!hot(8, 10));
        assert!(hot(1, 1));
        assert!(!hot(0, 0));
        assert!(hot(115, 127));
        assert!(!hot(114, 127));
    }
}
